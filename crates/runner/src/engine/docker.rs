//! Docker engine — run step `run:` inside an ephemeral container on the runner host.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use super::shell::ReadGuard;
use crate::config::{DockerMountPolicy, RunnerSection};

/// Fixed mount point / working directory inside the container (design).
pub const CONTAINER_WORKSPACE: &str = "/buz/workspace";

/// Env entries forwarded into the container, after the docker-socket filter.
/// When the authorized local socket is mounted, caller-selected `DOCKER_HOST`
/// / `DOCKER_CONTEXT` are dropped so the in-container CLI uses the socket;
/// every remaining key is duplicated under the shell engine's `INPUT_*`
/// convention for trigger-style vars.
fn docker_env_entries(
    env: &HashMap<String, String>,
    docker_socket_path: Option<&Path>,
) -> Vec<(String, String)> {
    let mut entries = Vec::with_capacity(env.len() * 2);
    for (k, v) in env {
        if docker_socket_path.is_some() && matches!(k.as_str(), "DOCKER_HOST" | "DOCKER_CONTEXT") {
            continue;
        }
        entries.push((k.clone(), v.clone()));
        let input_key = shared::protocol::input_env_key(k);
        if !env.contains_key(&input_key) {
            entries.push((input_key, v.clone()));
        }
    }
    entries
}

/// Write the container env to `path` in docker `--env-file` format (one
/// `KEY=VALUE` per line, values literal, no quote processing), created 0600 on
/// unix. Values containing an embedded newline cannot be represented in the
/// env-file format — the args builder forwards those via `-e` instead, so
/// neither side may drop or duplicate them.
pub fn write_docker_env_file(
    path: &Path,
    env: &HashMap<String, String>,
    docker_socket_path: Option<&Path>,
) -> std::io::Result<()> {
    use std::io::Write;

    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Mode applies at create time — no readable-by-others window.
        options.mode(0o600);
    }
    let mut file = options.open(path)?;

    for (k, v) in docker_env_entries(env, docker_socket_path) {
        if v.contains('\n') {
            continue;
        }
        writeln!(file, "{k}={v}")?;
    }
    file.flush()?;
    Ok(())
}

/// Build `docker run` argv (without the `docker` binary name).
///
/// Workspace model (GitHub Actions style):
/// - The runner's `runner_workspace_dir` is **always** bind-mounted as `CONTAINER_WORKSPACE`.
/// - `container_work_dir` is an optional path **inside** the container (relative to workspace).
///   When set, `--workdir` points to `CONTAINER_WORKSPACE/<container_work_dir>`.
///   When absent, `--workdir` defaults to `CONTAINER_WORKSPACE`.
///
/// Order: global flags → volumes → env → image → shell + script.
///
/// Convenience wrapper over [`build_docker_run_args_with_socket`] using the
/// default socket path and no env file (the integration tests exercise this
/// shape).
pub fn build_docker_run_args(
    image: &str,
    runner_workspace_dir: &str,
    command: &str,
    env: &HashMap<String, String>,
    volumes: &[String],
    container_work_dir: Option<&str>,
    privileged: bool,
) -> Vec<String> {
    build_docker_run_args_with_socket(
        image,
        runner_workspace_dir,
        command,
        env,
        volumes,
        container_work_dir,
        privileged,
        None,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)] // docker run surface: image, workdir, cmd, env, volumes, socket
pub fn build_docker_run_args_with_socket(
    image: &str,
    runner_workspace_dir: &str,
    command: &str,
    env: &HashMap<String, String>,
    volumes: &[String],
    container_work_dir: Option<&str>,
    privileged: bool,
    docker_socket_path: Option<&Path>,
    container_name: Option<&str>,
    env_file: Option<&Path>,
) -> Vec<String> {
    let mut args = vec!["run".into(), "--rm".into()];

    if let Some(name) = container_name {
        args.push("--name".into());
        args.push(name.into());
    }
    if privileged {
        args.push("--privileged".into());
    }

    args.push("-v".into());
    args.push(format!("{runner_workspace_dir}:{CONTAINER_WORKSPACE}"));
    args.push("-w".into());

    let wd = match container_work_dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(rel) => format!("{CONTAINER_WORKSPACE}/{rel}"),
        None => CONTAINER_WORKSPACE.into(),
    };
    args.push(wd);

    match env_file {
        Some(file) => {
            // Step env — including claim-time `${secrets.*}` expansions — must
            // not sit in argv: `ps` on the runner host exposes command lines to
            // every local user, while /proc/PID/environ is owner-only. The
            // 0600 env file carries the values; only newline-containing
            // entries (inexpressible in the env-file format) fall back to -e.
            args.push("--env-file".into());
            args.push(file.to_string_lossy().into_owned());
            for (k, v) in docker_env_entries(env, docker_socket_path) {
                if v.contains('\n') {
                    args.push("-e".into());
                    args.push(format!("{k}={v}"));
                }
            }
        }
        None => {
            for (k, v) in docker_env_entries(env, docker_socket_path) {
                args.push("-e".into());
                args.push(format!("{k}={v}"));
            }
        }
    }

    // User-defined volumes (host:container bind mounts)
    for vol in volumes {
        let v = vol.trim();
        if !v.is_empty() {
            if docker_socket_path.is_some() && is_socket_volume(v) {
                continue;
            }
            args.push("-v".into());
            args.push(v.to_string());
        }
    }
    if let Some(socket_path) = docker_socket_path {
        args.push("-v".into());
        args.push(format!("{}:/var/run/docker.sock", socket_path.display()));
    }

    args.push(image.into());
    args.push("sh".into());
    // `-e` (errexit) only — NOT a login shell. `-l` resets PATH from
    // /etc/profile, which drops the PATH the official build images set for
    // this user: `go`, `rustc` and friends stop resolving (observed with
    // buz/setup-go and buz/setup-rust). Containers do not need a login
    // shell — nothing sources a user profile here.
    args.push("-ec".into());
    args.push(command.into());
    args
}

/// Validate that a Docker step requests only Runner-authorized local resources.
/// This check is independent of Manager's mutable engine policy and must run
/// before any host-side prepare/login action.
pub fn validate_step_policy(
    runner: &RunnerSection,
    capabilities: &[String],
    volumes: &[String],
    privileged: bool,
) -> anyhow::Result<Option<std::path::PathBuf>> {
    let mut socket_path = None;
    let mut wants_socket = false;
    for capability in capabilities {
        match capability.as_str() {
            "docker-socket" if !wants_socket => wants_socket = true,
            "docker-socket" => anyhow::bail!("duplicate Docker capability 'docker-socket'"),
            other => anyhow::bail!("unsupported Docker capability {other:?}"),
        }
    }
    if wants_socket {
        if !runner.docker_socket_allowed {
            anyhow::bail!("docker-socket capability denied by local Runner policy");
        }
        socket_path = Some(validate_socket_path(&runner.docker_socket_path)?);
    }
    let mut explicit_socket_volume = false;
    for volume in volumes {
        if is_socket_volume(volume) {
            if runner.docker_mount_policy == DockerMountPolicy::Strict {
                anyhow::bail!("explicit Docker socket mounts are forbidden by strict local Runner policy; the locked capability injects the socket automatically");
            }
            let allowed_legacy =
                volume.trim() == format!("{}:/var/run/docker.sock", runner.docker_socket_path);
            if !runner.docker_socket_allowed || !allowed_legacy {
                anyhow::bail!(
                    "Docker socket volume must exactly match the locally authorized socket"
                );
            }
            if explicit_socket_volume {
                anyhow::bail!("duplicate Docker socket volume is not allowed");
            }
            explicit_socket_volume = true;
            socket_path = Some(validate_socket_path(&runner.docker_socket_path)?);
            if !capabilities.iter().any(|c| c == "docker-socket") {
                tracing::warn!("legacy explicit Docker socket volume accepted under local authorization; declare capabilities: [docker-socket] to migrate");
            }
            continue;
        }
        if runner.docker_mount_policy == DockerMountPolicy::Strict {
            anyhow::bail!(
                "explicit Docker volume {volume:?} is forbidden by strict local Runner policy"
            );
        }
    }
    if runner.docker_mount_policy == DockerMountPolicy::Strict && privileged {
        anyhow::bail!("privileged Docker containers are forbidden by strict local Runner policy");
    }
    Ok(socket_path)
}

fn is_socket_volume(volume: &str) -> bool {
    let mut parts = volume.trim().split(':');
    let source = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    source.ends_with("docker.sock") || target.ends_with("docker.sock")
}

fn validate_socket_path(path: &str) -> anyhow::Result<std::path::PathBuf> {
    let p = Path::new(path);
    if !p.is_absolute()
        || p.components().any(|c| {
            !matches!(
                c,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
        || path.trim().is_empty()
        || path.contains(':')
        || path.contains(',')
    {
        anyhow::bail!("docker_socket_path must be an absolute, simple Unix socket path");
    }
    let metadata = std::fs::symlink_metadata(p)
        .map_err(|e| anyhow::anyhow!("cannot inspect docker_socket_path {path:?}: {e}"))?;
    if metadata.file_type().is_symlink() {
        anyhow::bail!("docker_socket_path must not be a symlink");
    }
    // Keep an operator-owned socket's parent path stable and mount the canonical
    // target, never a symlink alias supplied by configuration.
    let canonical = std::fs::canonicalize(p)
        .map_err(|e| anyhow::anyhow!("cannot resolve docker_socket_path {path:?}: {e}"))?;
    let metadata = std::fs::metadata(&canonical)
        .map_err(|e| anyhow::anyhow!("cannot inspect docker_socket_path {path:?}: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if !metadata.file_type().is_socket() {
            anyhow::bail!("docker_socket_path {path:?} is not a Unix domain socket");
        }
    }
    #[cfg(not(unix))]
    anyhow::bail!("docker-socket capability is supported only on Unix runners");
    Ok(canonical)
}

/// Preconditions before spawning docker.
pub fn preflight(docker_enabled: bool, image: &str) -> anyhow::Result<()> {
    if !docker_enabled {
        anyhow::bail!(
            "Docker engine is disabled on this runner \
             (enable docker_enabled in Manager UI → Runners). \
             Refusing to fall back to shell engine."
        );
    }
    let image = image.trim();
    if image.is_empty() {
        anyhow::bail!("Docker step is missing required 'image' field");
    }
    Ok(())
}

/// Pull one image into the Runner's Docker daemon. Output is discarded to
/// avoid forwarding registry/CLI details into logs. Dropping this future kills
/// the child, which lets job cancellation stop outstanding prefetch work.
pub async fn pull_image(image: &str, docker_config_dir: Option<&str>) -> anyhow::Result<()> {
    pull_image_with_program_and_timeout(
        std::path::Path::new("docker"),
        image,
        docker_config_dir,
        Duration::from_secs(120),
    )
    .await
}

pub async fn pull_image_with_program_and_timeout(
    program: &Path,
    image: &str,
    docker_config_dir: Option<&str>,
    timeout: Duration,
) -> anyhow::Result<()> {
    let image = image.trim();
    if image.is_empty() {
        anyhow::bail!("cannot prefetch an empty Docker image reference");
    }

    let mut command = Command::new(program);
    command
        .arg("pull")
        .arg(image)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(dir) = docker_config_dir {
        command.env("DOCKER_CONFIG", dir);
    }
    let mut child = command
        .spawn()
        .map_err(|e| anyhow::anyhow!("failed to spawn docker pull: {e}"))?;

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => anyhow::bail!(
            "docker pull exited with status {}",
            status.code().unwrap_or(-1)
        ),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => {
            let _ = child.kill().await;
            anyhow::bail!("docker pull timed out after {}s", timeout.as_secs());
        }
    }
}

pub async fn stop_container(name: &str, docker_config_dir: Option<&str>) {
    if name.trim().is_empty() {
        return;
    }
    let mut command = Command::new("docker");
    if let Some(dir) = docker_config_dir {
        command.env("DOCKER_CONFIG", dir);
    }
    match tokio::time::timeout(
        Duration::from_secs(15),
        command
            .args(["rm", "--force", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
    )
    .await
    {
        Ok(Ok(status)) if status.success() => {}
        Ok(Ok(status)) => tracing::warn!(
            "Docker cleanup for container {name:?} exited {}",
            status.code().unwrap_or(-1)
        ),
        Ok(Err(error)) => tracing::warn!("Docker cleanup for container {name:?} failed: {error}"),
        Err(_) => tracing::warn!("Docker cleanup for container {name:?} timed out"),
    }
}

/// Spawn `docker run` with streaming stdout/stderr (same shape as shell engine).
///
/// `runner_workspace_dir` — the runner's own work directory (e.g. `/tmp/buz-runner`).
/// It is always bind-mounted into the container at `CONTAINER_WORKSPACE`.
///
/// `container_work_dir` — optional subdirectory inside the container workspace
/// to use as the working directory (e.g. `frontend` → `--workdir /buz/workspace/frontend`).
///
/// `privileged` — when true, adds `--privileged` to the container (required for Docker-in-Docker).
///
/// `docker_config_dir` — when set, the Docker CLI (image pull / push auth)
/// reads credentials from this job-scoped config dir (`DOCKER_CONFIG`) instead
/// of the host-global `~/.docker/config.json`. Container env is unaffected.
/// Convenience wrapper over [`execute_streaming_with_socket`] using the
/// default socket path (the e2e test exercises this shape).
#[allow(clippy::too_many_arguments)] // docker run surface: image/workdir/cmd/env/volumes/workdir/privileged + config scope
pub async fn execute_streaming(
    image: &str,
    runner_workspace_dir: &Path,
    command: &str,
    env: &HashMap<String, String>,
    volumes: &[String],
    container_work_dir: Option<&str>,
    privileged: bool,
    docker_config_dir: Option<&str>,
) -> anyhow::Result<(Child, mpsc::UnboundedReceiver<String>, ReadGuard)> {
    execute_streaming_with_socket(
        image,
        runner_workspace_dir,
        command,
        env,
        volumes,
        container_work_dir,
        privileged,
        docker_config_dir,
        None,
        None,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_streaming_with_socket(
    image: &str,
    runner_workspace_dir: &Path,
    command: &str,
    env: &HashMap<String, String>,
    volumes: &[String],
    container_work_dir: Option<&str>,
    privileged: bool,
    docker_config_dir: Option<&str>,
    docker_socket_path: Option<&Path>,
    container_name: Option<&str>,
    env_file: Option<&Path>,
) -> anyhow::Result<(Child, mpsc::UnboundedReceiver<String>, ReadGuard)> {
    std::fs::create_dir_all(runner_workspace_dir).map_err(|e| {
        anyhow::anyhow!(
            "failed to create docker workspace {}: {e}",
            runner_workspace_dir.display()
        )
    })?;

    if let Some(file) = env_file {
        // Fail the step rather than degrade to `-e` argv: a file write failure
        // would otherwise silently reintroduce the argv exposure.
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                anyhow::anyhow!("failed to create env-file dir {}: {e}", parent.display())
            })?;
        }
        write_docker_env_file(file, env, docker_socket_path).map_err(|e| {
            anyhow::anyhow!(
                "failed to write docker env file {}: {e} — refusing to pass step env on the command line",
                file.display()
            )
        })?;
    }

    let runner_wd_str = runner_workspace_dir.to_string_lossy();
    let args = build_docker_run_args_with_socket(
        image,
        &runner_wd_str,
        command,
        env,
        volumes,
        container_work_dir,
        privileged,
        docker_socket_path,
        container_name,
        env_file,
    );
    let mut cmd = Command::new("docker");
    cmd.args(&args);
    if let Some(dir) = docker_config_dir {
        cmd.env("DOCKER_CONFIG", dir);
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    #[cfg(unix)]
    {
        // Own process group + kill-on-drop: the `docker run` CLI dies with its
        // tree on cancel/timeout (container workloads are handled separately
        // by `stop_container`). Mirrors the shell engine.
        cmd.process_group(0);
        cmd.kill_on_drop(true);
    }

    let mut child = cmd.spawn().map_err(|e| {
        anyhow::anyhow!(
            "failed to spawn docker (is the Docker CLI installed and daemon running?): {e}"
        )
    })?;

    let (tx, rx) = mpsc::unbounded_channel();
    let child_stdout = child.stdout.take();
    let child_stderr = child.stderr.take();

    let tx_out = tx.clone();
    let stdout_handle = tokio::spawn(async move {
        if let Some(stdout) = child_stdout {
            super::shell::forward_lines(stdout, tx_out).await;
        }
    });

    let tx_err = tx.clone();
    let stderr_handle = tokio::spawn(async move {
        if let Some(stderr) = child_stderr {
            super::shell::forward_lines(stderr, tx_err).await;
        }
    });

    let guard = ReadGuard::new(tx, stdout_handle, stderr_handle);

    Ok((child, rx, guard))
}
