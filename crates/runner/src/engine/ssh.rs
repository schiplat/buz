use std::sync::Arc;
use std::time::Duration;

use crate::config::SshHostKeyPolicy;
use russh::client;
use russh::client::AuthResult;
use russh::keys::agent::client::AgentClient;
use russh::keys::agent::AgentIdentity;
use russh::keys::check_known_hosts_path;
use russh::keys::key::PrivateKeyWithHashAlg;
use russh::keys::load_secret_key;
use russh::keys::HashAlg;
use russh::keys::{ssh_key, PublicKeyOrCertificate};
use russh::ChannelMsg;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;

/// Result of an SSH command execution.
#[derive(Debug)]
pub struct SshOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: u32,
}

/// A 0600 temp file holding secret key material, removed on drop.
///
/// The file exists only inside the scope that parses it: a parse or auth
/// failure — or an early process exit — cannot leave the key behind, and no
/// world-readable file is ever created (`fs::write` defaults to 0644).
struct SecretTempFile {
    path: std::path::PathBuf,
}

impl SecretTempFile {
    fn write(data: &[u8]) -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("buz_ssh_key_{}", uuid::Uuid::new_v4()));
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Mode applies at create time — no readable window.
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        {
            use std::io::Write;
            file.write_all(data)?;
        }
        Ok(Self { path })
    }

    fn path_str(&self) -> std::borrow::Cow<'_, str> {
        self.path.to_string_lossy()
    }
}

impl Drop for SecretTempFile {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_file(&self.path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    "Failed to remove SSH key temp file {}: {e}",
                    self.path.display()
                );
            }
        }
    }
}

/// Connection parameters for an SSH remote host.
#[derive(Clone)]
pub struct SshConnectionParams {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub credential_type: String,
    /// Resolved credential value (private key or password).
    /// - For "vault" type: used as the password directly.
    /// - For "key_path" type: written to a temp file and used as the key path.
    /// - For "agent" type: unused (auth uses the runner's SSH agent via `SSH_AUTH_SOCK`).
    pub credential_value: Option<String>,
    /// Optional passphrase for encrypted private keys.
    pub credential_passphrase: Option<String>,
    /// Host-key verification policy (from runner config).
    pub host_key_policy: crate::config::SshHostKeyPolicy,
    /// Optional path to known_hosts (None → ~/.ssh/known_hosts when policy requires it).
    pub known_hosts_path: Option<String>,
}

/// Connect attempts for transient network failures (reset / refused / timeout).
const SSH_CONNECT_MAX_ATTEMPTS: u32 = 4;
/// Backoff between connect attempts (ms), indexed by `attempt - 1`.
const SSH_CONNECT_BACKOFF_MS: &[u64] = &[400, 1_000, 2_000];

/// True when an error looks like a transient **transport** failure worth retrying.
///
/// Does **not** match command-level timeouts (`SSH command timed out after …`) —
/// those must not reconnect-and-rerun a long `run` block.
pub fn is_transient_ssh_error(err: &anyhow::Error) -> bool {
    let s = format!("{err:#}").to_ascii_lowercase();
    if s.contains("ssh command timed out") {
        return false;
    }
    s.contains("connection reset")
        || s.contains("connection refused")
        || s.contains("broken pipe")
        || s.contains("network is unreachable")
        || s.contains("host is unreachable")
        || s.contains("temporarily unavailable")
        || s.contains("connection aborted")
        || s.contains("connection timed out")
        || s.contains("os error 104") // ECONNRESET
        || s.contains("os error 111") // ECONNREFUSED
        || s.contains("os error 110") // ETIMEDOUT
        || s.contains("os error 101") // ENETUNREACH
        || s.contains("os error 54") // macOS ECONNRESET
        || s.contains("os error 61") // macOS ECONNREFUSED
}

/// Authenticated SSH connection that can run multiple exec channels.
///
/// One session per host for a pipeline SSH step (prepare + run) avoids reconnect
/// storms that trip fail2ban / MaxStartups. Connect retries cover transient resets.
pub struct SshSession {
    handle: client::Handle<HostKeyHandler>,
    addr: String,
    conn: SshConnectionParams,
}

impl SshSession {
    /// Connect and authenticate, retrying transient transport errors.
    pub async fn connect(conn: &SshConnectionParams) -> anyhow::Result<Self> {
        let mut last_err: Option<anyhow::Error> = None;
        for attempt in 0..SSH_CONNECT_MAX_ATTEMPTS {
            if attempt > 0 {
                let delay = SSH_CONNECT_BACKOFF_MS
                    .get((attempt as usize).saturating_sub(1))
                    .copied()
                    .unwrap_or(2_000);
                tracing::warn!(
                    attempt = attempt + 1,
                    max = SSH_CONNECT_MAX_ATTEMPTS,
                    delay_ms = delay,
                    host = %conn.host,
                    port = conn.port,
                    "SSH connect retry after transient failure"
                );
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            match connect_authenticated(conn).await {
                Ok(session) => {
                    if attempt > 0 {
                        tracing::info!(
                            attempt = attempt + 1,
                            host = %conn.host,
                            port = conn.port,
                            "SSH connect succeeded after retry"
                        );
                    }
                    return Ok(session);
                }
                Err(e) if is_transient_ssh_error(&e) && attempt + 1 < SSH_CONNECT_MAX_ATTEMPTS => {
                    tracing::warn!(
                        error = %e,
                        host = %conn.host,
                        port = conn.port,
                        "SSH connect failed (transient)"
                    );
                    last_err = Some(e);
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("SSH connect failed")))
    }

    pub fn host_label(&self) -> &str {
        &self.conn.host
    }

    /// Safe log target: `user@host:port` (no credentials).
    pub fn target_label(&self) -> String {
        format_ssh_target(&self.conn)
    }

    /// Run a remote command on a new session channel (keeps the TCP session open).
    pub async fn exec(
        &mut self,
        command: &str,
        stdin: Option<&[u8]>,
        cmd_timeout: Option<Duration>,
    ) -> anyhow::Result<SshOutput> {
        let default_timeout = cmd_timeout.unwrap_or(Duration::from_secs(300));
        match timeout(default_timeout, self.exec_inner(command, stdin)).await {
            Ok(Ok(out)) => Ok(out),
            Ok(Err(e)) if is_transient_ssh_error(&e) => {
                // Session may have died; reconnect once and retry the command.
                tracing::warn!(
                    error = %e,
                    addr = %self.addr,
                    "SSH channel failed (transient) — reconnecting session"
                );
                let conn = self.conn.clone();
                *self = SshSession::connect(&conn).await?;
                match timeout(default_timeout, self.exec_inner(command, stdin)).await {
                    Ok(inner) => inner,
                    Err(_) => {
                        anyhow::bail!("SSH command timed out after {}s", default_timeout.as_secs())
                    }
                }
            }
            Ok(Err(e)) => Err(e),
            Err(_) => {
                anyhow::bail!("SSH command timed out after {}s", default_timeout.as_secs())
            }
        }
    }

    async fn exec_inner(
        &mut self,
        command: &str,
        stdin: Option<&[u8]>,
    ) -> anyhow::Result<SshOutput> {
        let mut channel = self
            .handle
            .channel_open_session()
            .await
            .map_err(|e| anyhow::anyhow!("failed to open SSH session channel: {e}"))?;

        channel
            .exec(true, command)
            .await
            .map_err(|e| anyhow::anyhow!("SSH exec failed: {e}"))?;

        if let Some(data) = stdin {
            const STDIN_CHUNK: usize = 16 * 1024;
            let mut offset = 0;
            while offset < data.len() {
                let end = (offset + STDIN_CHUNK).min(data.len());
                channel
                    .data_bytes(data[offset..end].to_vec())
                    .await
                    .map_err(|e| anyhow::anyhow!("SSH stdin write failed: {e}"))?;
                offset = end;
            }
            channel
                .eof()
                .await
                .map_err(|e| anyhow::anyhow!("SSH stdin eof failed: {e}"))?;
        }

        Ok(drain_channel(&mut channel, &self.addr).await)
    }
}

/// Safe SSH target string for job logs: `user@host:port`.
pub fn format_ssh_target(conn: &SshConnectionParams) -> String {
    format!("{}@{}:{}", conn.username, conn.host, conn.port)
}

/// Open one authenticated session per host (connect retries included).
///
/// When `parallel` is true (`hosts_strategy: parallel`), hosts connect
/// concurrently via `join_all`. When false (default `chain`), connect
/// one-by-one. Failures wait for all attempts to finish (wait-all), then return
/// the first error so half-open sessions are dropped together. Dropping this
/// future (e.g. job cancel via `select!`) aborts in-flight connects.
pub async fn connect_all(
    conns: &[SshConnectionParams],
    parallel: bool,
    max_parallel: Option<usize>,
) -> anyhow::Result<Vec<SshSession>> {
    if conns.is_empty() {
        return Ok(Vec::new());
    }
    if conns.len() == 1 || !parallel {
        let mut out = Vec::with_capacity(conns.len());
        let mut first_err: Option<anyhow::Error> = None;
        for conn in conns {
            match SshSession::connect(conn).await {
                Ok(s) => out.push(s),
                Err(e) => {
                    let err = e.context(format!(
                        "SSH connection to {}:{} failed",
                        conn.host, conn.port
                    ));
                    tracing::error!(
                        host = %conn.host,
                        port = conn.port,
                        error = %err,
                        "SSH connect failed"
                    );
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        return Ok(out);
    }

    let futs = conns
        .iter()
        .cloned()
        .enumerate()
        .map(|(idx, conn)| async move {
            let result = SshSession::connect(&conn).await;
            (idx, conn.host, conn.port, result)
        });
    let results = match max_parallel {
        Some(w) if w > 0 && w < conns.len() => {
            use futures_util::StreamExt;
            futures_util::stream::iter(futs)
                .buffer_unordered(w)
                .collect::<Vec<_>>()
                .await
        }
        _ => futures_util::future::join_all(futs).await,
    };

    let mut indexed: Vec<(usize, SshSession)> = Vec::with_capacity(conns.len());
    let mut first_err: Option<anyhow::Error> = None;
    for (idx, host, port, result) in results {
        match result {
            Ok(session) => indexed.push((idx, session)),
            Err(e) => {
                let err = e.context(format!("SSH connection to {host}:{port} failed"));
                tracing::error!(host = %host, port, index = idx, error = %err, "SSH connect failed");
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }

    if let Some(err) = first_err {
        return Err(err);
    }
    indexed.sort_by_key(|(i, _)| *i);
    Ok(indexed.into_iter().map(|(_, s)| s).collect())
}

/// Probe remote working directory (`pwd`) on each session in parallel.
///
/// Returns `(target_label, workspace)` pairs in session order. Empty workspace
/// string when `pwd` fails (banner still shows the SSH target).
pub async fn probe_workspaces(
    sessions: &mut Vec<SshSession>,
    cmd_timeout: Option<Duration>,
) -> Vec<(String, String)> {
    if sessions.is_empty() {
        return Vec::new();
    }
    let timeout = cmd_timeout.or(Some(Duration::from_secs(15)));
    let owned = std::mem::take(sessions);
    let futs = owned
        .into_iter()
        .enumerate()
        .map(|(idx, mut session)| async move {
            let target = session.target_label();
            let workspace = match session.exec("pwd", None, timeout).await {
                Ok(out) if out.exit_code == 0 => out.stdout.trim().to_string(),
                Ok(out) => {
                    tracing::warn!(
                        target = %target,
                        exit = out.exit_code,
                        "SSH pwd probe failed"
                    );
                    String::new()
                }
                Err(e) => {
                    tracing::warn!(target = %target, error = %e, "SSH pwd probe error");
                    String::new()
                }
            };
            (idx, session, target, workspace)
        });
    let results = futures_util::future::join_all(futs).await;
    let mut indexed: Vec<(usize, SshSession, String, String)> = results;
    indexed.sort_by_key(|(i, _, _, _)| *i);
    let mut out = Vec::with_capacity(indexed.len());
    for (_, session, target, workspace) in indexed {
        out.push((target, workspace));
        sessions.push(session);
    }
    out
}

/// One-shot helper: connect (with retries) → exec → drop session.
///
/// Pipeline SSH steps should prefer a reused [`SshSession`] via [`connect_all`];
/// this remains for ad-hoc single commands outside the step path.
#[allow(dead_code)]
pub async fn execute(
    command: &str,
    conn: &SshConnectionParams,
    cmd_timeout: Option<Duration>,
) -> anyhow::Result<SshOutput> {
    let mut session = SshSession::connect(conn).await?;
    session.exec(command, None, cmd_timeout).await
}

/// One-shot helper with stdin (same lifecycle as [`execute`]).
#[allow(dead_code)]
pub async fn execute_with_stdin(
    command: &str,
    stdin: &[u8],
    conn: &SshConnectionParams,
    cmd_timeout: Option<Duration>,
) -> anyhow::Result<SshOutput> {
    let mut session = SshSession::connect(conn).await?;
    session.exec(command, Some(stdin), cmd_timeout).await
}

/// Drain stdout/stderr until the channel closes. Do **not** stop on `Eof` alone —
/// `ExitStatus` often arrives after `Eof`; breaking early yields a false failure
/// with empty stderr (common for silent commands like uploads).
async fn drain_channel(channel: &mut russh::Channel<client::Msg>, addr: &str) -> SshOutput {
    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut exit_code: Option<u32> = None;

    loop {
        let Some(msg) = channel.wait().await else {
            break;
        };
        match msg {
            ChannelMsg::Data { ref data } => {
                stdout.push_str(&String::from_utf8_lossy(data));
            }
            ChannelMsg::ExtendedData { ref data, .. } => {
                stderr.push_str(&String::from_utf8_lossy(data));
            }
            ChannelMsg::ExitStatus {
                exit_status: status,
            } => {
                exit_code = Some(status);
            }
            // Keep waiting for ExitStatus / channel close.
            ChannelMsg::Eof | ChannelMsg::Close => {}
            _ => {}
        }
    }

    let exit_code = exit_code.unwrap_or_else(|| {
        tracing::warn!(
            "SSH channel for {addr} closed without an exit status — treating as failure"
        );
        1
    });

    SshOutput {
        stdout,
        stderr,
        exit_code,
    }
}

/// One TCP connect + authenticate (no command). Used by [`SshSession::connect`].
async fn connect_authenticated(conn: &SshConnectionParams) -> anyhow::Result<SshSession> {
    let config = client::Config::default();
    let config = Arc::new(config);

    let addr = format!("{}:{}", conn.host, conn.port);

    tracing::info!(
        "SSH connecting to {}@{} (credential_type={}, credential_value_len={})",
        conn.username,
        addr,
        conn.credential_type,
        conn.credential_value.as_ref().map(|v| v.len()).unwrap_or(0),
    );

    let mut handle = client::connect(
        config,
        &addr,
        HostKeyHandler {
            host: conn.host.clone(),
            port: conn.port,
            policy: conn.host_key_policy.clone(),
            known_hosts_path: conn.known_hosts_path.clone(),
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!("SSH connection to {addr} failed: {e}"))?;

    let authenticated = match conn.credential_type.as_str() {
        "key_path" => {
            let key_data = conn.credential_value.as_deref().ok_or_else(|| {
                anyhow::anyhow!(
                    "SSH step requires a key, but no credential is configured for host '{}'.\n\
                     → Go to Manager UI → Infrastructure → Hosts → edit this host → paste your private key in the textarea.",
                    conn.host
                )
            })?;

            // Log length only — key material never enters logs, even truncated.
            tracing::debug!(
                "SSH key for {}@{}: {} bytes",
                conn.username,
                addr,
                key_data.len()
            );

            // The file is only needed while the key is parsed — scope it so
            // deletion happens right after loading, on every exit path.
            let key_pair = {
                let key_file = SecretTempFile::write(key_data.as_bytes()).map_err(|e| {
                    anyhow::anyhow!("failed to write SSH key temp file: {e}")
                })?;
                load_secret_key(key_file.path_str().as_ref(), conn.credential_passphrase.as_deref())
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "failed to parse SSH private key for host '{}': {e}\n\
                             → Make sure you pasted a valid private key (not a public key) in the Host form.\n\
                             → If your key requires a passphrase, enter it in the 'Key Passphrase' field.",
                            conn.host
                        )
                    })?
            };

            let key_alg = key_pair.algorithm();
            let key_type_name = key_type_display(&key_alg);
            tracing::info!(
                "SSH key loaded — type={key_type_name}, SHA256 fingerprint: {}",
                key_pair.fingerprint(HashAlg::Sha256)
            );

            authenticate_with_private_key(&mut handle, &conn.username, &key_pair, &addr)
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "SSH key authentication rejected for {}@{}: {e}\n\
                         → Key type: {key_type_name}\n\
                         → The key was loaded but the server refused it.\n\
                         → Check that the public key matches ~/.ssh/authorized_keys on the target server.\n\
                         → On the target server, run: cat ~/.ssh/authorized_keys",
                        conn.username, addr
                    )
                })?
        }
        "vault" => {
            let password = conn.credential_value.as_deref().ok_or_else(|| {
                anyhow::anyhow!(
                    "SSH step requires a password, but no credential is configured for host '{}'.\n\
                     → Go to Manager UI → Infrastructure → Hosts → edit this host → paste the password in the textarea.",
                    conn.host
                )
            })?;
            handle
                .authenticate_password(&conn.username, password)
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "SSH password authentication rejected for {}@{}: {e}\n\
                         → The password was provided but the server refused it. Check the password or try key-based auth.",
                        conn.username, addr
                    )
                })?
        }
        "agent" => authenticate_with_agent(&mut handle, &conn.username, &addr)
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "SSH agent authentication failed for {}@{}: {e}\n\
                     → Ensure the runner process has SSH_AUTH_SOCK set and keys loaded (ssh-add -l).\n\
                     → On the target server, confirm the matching public key is in ~/.ssh/authorized_keys.",
                    conn.username, addr
                )
            })?,
        other => anyhow::bail!("unsupported credential type: {other}"),
    };

    if !authenticated.success() {
        anyhow::bail!(
            "SSH server rejected authentication for {}@{} — credential type '{}' was not accepted by the remote host.",
            conn.username,
            addr,
            conn.credential_type
        );
    }

    tracing::info!("SSH authenticated to {}@{}", conn.username, addr);

    Ok(SshSession {
        handle,
        addr,
        conn: conn.clone(),
    })
}

/// Human-readable name for a key algorithm.
pub fn key_type_display(alg: &ssh_key::Algorithm) -> &'static str {
    let cloned = alg.clone();
    if cloned.is_rsa() {
        return "RSA";
    }
    let cloned = alg.clone();
    if cloned.is_ed25519() {
        return "Ed25519";
    }
    let cloned = alg.clone();
    if cloned.is_ecdsa() {
        return "ECDSA";
    }
    "unknown"
}

/// Generic private-key authentication that works for any key type.
///
/// # RSA fallback chain
///
/// RSA keys need a signature hash algorithm (`rsa-sha2-512`, `rsa-sha2-256`,
/// or legacy `ssh-rsa`). This function negotiates the best one and falls back
/// if the server rejects it:
///
/// 1. Server-preferred hash (via `server-sig-algs` extension, RFC 8308)
/// 2. `rsa-sha2-512`
/// 3. `rsa-sha2-256`
/// 4. Legacy `ssh-rsa` (SHA-1, last resort)
///
/// # Non-RSA keys
///
/// Ed25519 and ECDSA keys don't involve hash negotiation — authentication
/// is attempted once directly.
async fn authenticate_with_private_key(
    handle: &mut russh::client::Handle<HostKeyHandler>,
    username: &str,
    key: &russh::keys::PrivateKey,
    addr: &str,
) -> anyhow::Result<AuthResult> {
    let alg = key.algorithm();
    let is_rsa = alg.clone().is_rsa();

    if !is_rsa {
        // Ed25519, ECDSA, etc. — no hash negotiation needed
        tracing::info!(
            "SSH authenticating with {key_type} (no hash negotiation)",
            key_type = key_type_display(&alg),
        );
        let key_with_hash = PrivateKeyWithHashAlg::new(Arc::new(key.clone()), None);
        return handle
            .authenticate_publickey(username, key_with_hash)
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "{key_type} authentication failed: {e}",
                    key_type = key_type_display(&alg)
                )
            });
    }

    // ---- RSA: build a fallback hash chain ----

    // 1. Ask the server which hash it prefers (RFC 8308)
    let server_pref = handle.best_supported_rsa_hash().await;
    let preferred = match &server_pref {
        Ok(Some(Some(hash))) => {
            tracing::info!("SSH server prefers {:?} for RSA signatures", hash);
            Some(*hash)
        }
        Ok(Some(None)) => {
            tracing::warn!("SSH server explicitly does NOT support rsa-sha2-*; will try anyway then fall back to ssh-rsa");
            None
        }
        Ok(None) | Err(_) => {
            tracing::info!(
                "SSH server did not advertise server-sig-algs, will try all RSA hash types"
            );
            None
        }
    };

    // 2. Build a deduplicated fallback chain
    let fallback_chain = build_rsa_fallback_chain(preferred);

    // 3. Try each candidate in order
    for (attempt, hash_alg) in fallback_chain.iter().enumerate() {
        let label = match hash_alg {
            Some(HashAlg::Sha512) => "rsa-sha2-512",
            Some(HashAlg::Sha256) => "rsa-sha2-256",
            None => "ssh-rsa (SHA-1, legacy)",
            _ => "other",
        };

        tracing::info!("SSH RSA auth attempt {}: trying {}", attempt + 1, label,);

        let key_with_hash = PrivateKeyWithHashAlg::new(Arc::new(key.clone()), *hash_alg);

        match handle.authenticate_publickey(username, key_with_hash).await {
            Ok(result) if result.success() => {
                tracing::info!("SSH RSA auth succeeded with {label}");
                return Ok(result);
            }
            Ok(result) => {
                // partial_success or explicit failure — server may allow another attempt
                tracing::debug!("SSH RSA auth {label} returned {:?}, trying next", result);
            }
            Err(e) => {
                tracing::debug!("SSH RSA auth {label} failed with error: {e}, trying next");
            }
        }
    }

    // All candidates exhausted
    anyhow::bail!(
        "all RSA signature algorithms were rejected by {addr}.\n\
         → Tried: {chain}\n\
         → The server may have disabled RSA authentication entirely.\n\
         → Check /etc/ssh/sshd_config on the target: ensure PubkeyAcceptedKeyTypes includes rsa-sha2-512 and/or rsa-sha2-256.\n\
         → Alternatively, use an Ed25519 key (recommended): ssh-keygen -t ed25519",
        chain = fallback_chain.iter()
            .map(hash_label)
            .collect::<Vec<_>>()
            .join(" → ")
    )
}

/// Build a deduplicated fallback chain for RSA hash algorithms.
///
/// If the server gave a preferred hash, that goes first.
/// Then we try Sha512, Sha256, and finally None (legacy ssh-rsa).
pub fn build_rsa_fallback_chain(preferred: Option<HashAlg>) -> Vec<Option<HashAlg>> {
    let all: &[Option<HashAlg>] = &[
        Some(HashAlg::Sha512),
        Some(HashAlg::Sha256),
        None, // legacy ssh-rsa
    ];

    let mut chain: Vec<Option<HashAlg>> = Vec::with_capacity(4);

    // Server-preferred goes first
    if let Some(pref) = preferred {
        chain.push(Some(pref));
    }

    // Append remaining candidates, skipping duplicates
    for candidate in all {
        if !chain.contains(candidate) {
            chain.push(*candidate);
        }
    }

    chain
}

/// Human-readable label for an RSA hash algorithm.
pub fn hash_label(hash_alg: &Option<HashAlg>) -> &'static str {
    match hash_alg {
        Some(HashAlg::Sha512) => "rsa-sha2-512",
        Some(HashAlg::Sha256) => "rsa-sha2-256",
        Some(_) => "other",
        None => "ssh-rsa",
    }
}

/// Label for an SSH agent identity in logs / errors.
pub fn format_agent_identity_label(index: usize, comment: &str) -> String {
    if comment.is_empty() {
        format!("#{}", index + 1)
    } else {
        comment.to_string()
    }
}

/// Authenticate via the local SSH agent (`SSH_AUTH_SOCK` on Unix / OpenSSH on Windows).
async fn authenticate_with_agent(
    handle: &mut russh::client::Handle<HostKeyHandler>,
    username: &str,
    addr: &str,
) -> anyhow::Result<AuthResult> {
    #[cfg(unix)]
    {
        let mut agent = AgentClient::connect_env().await.map_err(|e| {
            anyhow::anyhow!(
                "cannot connect to SSH agent: {e}\n\
                 → Set SSH_AUTH_SOCK (e.g. start ssh-agent and export the socket path).\n\
                 → Then load keys with: ssh-add ~/.ssh/id_ed25519"
            )
        })?;
        return authenticate_with_agent_client(handle, username, addr, &mut agent).await;
    }

    #[cfg(windows)]
    {
        if let Ok(sock) = std::env::var("SSH_AUTH_SOCK") {
            match AgentClient::connect_named_pipe(&sock).await {
                Ok(mut agent) => {
                    return authenticate_with_agent_client(handle, username, addr, &mut agent)
                        .await;
                }
                Err(e) => {
                    tracing::debug!(
                        "SSH_AUTH_SOCK named pipe '{sock}' unavailable ({e}), trying Pageant"
                    );
                }
            }
        }
        let mut agent = AgentClient::connect_pageant().await.map_err(|e| {
            anyhow::anyhow!(
                "cannot connect to SSH agent (Pageant / named pipe): {e}\n\
                 → Start Pageant or Windows OpenSSH Authentication Agent, and load keys with ssh-add."
            )
        })?;
        return authenticate_with_agent_client(handle, username, addr, &mut agent).await;
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (handle, username, addr);
        anyhow::bail!("SSH agent authentication is not supported on this platform");
    }
}

/// Try each identity offered by the agent until one succeeds.
async fn authenticate_with_agent_client<R>(
    handle: &mut russh::client::Handle<HostKeyHandler>,
    username: &str,
    addr: &str,
    agent: &mut AgentClient<R>,
) -> anyhow::Result<AuthResult>
where
    R: AsyncRead + AsyncWrite + Unpin + Send,
{
    let identities = agent
        .request_identities()
        .await
        .map_err(|e| anyhow::anyhow!("failed to list identities from SSH agent: {e}"))?;

    if identities.is_empty() {
        anyhow::bail!(
            "SSH agent has no identities loaded.\n\
             → Run: ssh-add -l\n\
             → Add a key: ssh-add ~/.ssh/id_ed25519"
        );
    }

    tracing::info!(
        "SSH agent connected — {} identities available for {}@{}",
        identities.len(),
        username,
        addr
    );

    let mut last_detail = String::from("no identities were accepted");

    for (idx, identity) in identities.into_iter().enumerate() {
        let label = format_agent_identity_label(idx, identity.comment());

        let result = match identity {
            AgentIdentity::PublicKey { key, .. } => {
                let key_type = key_type_display(&key.algorithm());
                tracing::info!(
                    "SSH agent auth attempt {}: public key ({key_type}, {label})",
                    idx + 1
                );
                authenticate_pubkey_via_agent(handle, username, key, agent).await
            }
            AgentIdentity::Certificate { certificate, .. } => {
                let key_type = key_type_display(&certificate.public_key().algorithm());
                tracing::info!(
                    "SSH agent auth attempt {}: certificate ({key_type}, {label})",
                    idx + 1
                );
                authenticate_cert_via_agent(handle, username, certificate, agent).await
            }
        };

        match result {
            Ok(auth) if auth.success() => {
                tracing::info!("SSH agent auth succeeded with identity {label}");
                return Ok(auth);
            }
            Ok(auth) => {
                last_detail = format!("identity {label} rejected by server ({auth:?})");
                tracing::debug!("{last_detail}");
            }
            Err(e) => {
                last_detail = format!("identity {label} failed: {e}");
                tracing::debug!("{last_detail}");
            }
        }
    }

    anyhow::bail!(
        "all SSH agent identities were rejected by {addr}.\n\
         → Last attempt: {last_detail}\n\
         → Confirm the matching public key is in ~/.ssh/authorized_keys on the target."
    )
}

/// Public-key auth via agent signer, with RSA hash fallback when needed.
async fn authenticate_pubkey_via_agent<R>(
    handle: &mut russh::client::Handle<HostKeyHandler>,
    username: &str,
    key: ssh_key::PublicKey,
    agent: &mut AgentClient<R>,
) -> anyhow::Result<AuthResult>
where
    R: AsyncRead + AsyncWrite + Unpin + Send,
{
    let is_rsa = key.algorithm().is_rsa();

    if !is_rsa {
        return handle
            .authenticate_publickey_with(username, key, None, agent)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"));
    }

    let preferred = preferred_rsa_hash(handle).await;
    let chain = build_rsa_fallback_chain(preferred);

    for hash_alg in &chain {
        match handle
            .authenticate_publickey_with(username, key.clone(), *hash_alg, agent)
            .await
        {
            Ok(result) if result.success() => {
                tracing::info!("SSH agent RSA auth succeeded with {}", hash_label(hash_alg));
                return Ok(result);
            }
            Ok(result) => {
                tracing::debug!(
                    "SSH agent RSA {} returned {:?}, trying next",
                    hash_label(hash_alg),
                    result
                );
            }
            Err(e) => {
                tracing::debug!(
                    "SSH agent RSA {} error: {e}, trying next",
                    hash_label(hash_alg)
                );
            }
        }
    }

    anyhow::bail!(
        "agent RSA key rejected for all hash algorithms ({})",
        chain.iter().map(hash_label).collect::<Vec<_>>().join(" → ")
    )
}

/// Certificate auth via agent signer, with RSA hash fallback when needed.
async fn authenticate_cert_via_agent<R>(
    handle: &mut russh::client::Handle<HostKeyHandler>,
    username: &str,
    cert: ssh_key::Certificate,
    agent: &mut AgentClient<R>,
) -> anyhow::Result<AuthResult>
where
    R: AsyncRead + AsyncWrite + Unpin + Send,
{
    let is_rsa = cert.public_key().algorithm().is_rsa();

    if !is_rsa {
        return handle
            .authenticate_certificate_with(username, cert, None, agent)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"));
    }

    let preferred = preferred_rsa_hash(handle).await;
    let chain = build_rsa_fallback_chain(preferred);

    for hash_alg in &chain {
        match handle
            .authenticate_certificate_with(username, cert.clone(), *hash_alg, agent)
            .await
        {
            Ok(result) if result.success() => {
                tracing::info!(
                    "SSH agent RSA certificate auth succeeded with {}",
                    hash_label(hash_alg)
                );
                return Ok(result);
            }
            Ok(result) => {
                tracing::debug!(
                    "SSH agent RSA cert {} returned {:?}, trying next",
                    hash_label(hash_alg),
                    result
                );
            }
            Err(e) => {
                tracing::debug!(
                    "SSH agent RSA cert {} error: {e}, trying next",
                    hash_label(hash_alg)
                );
            }
        }
    }

    anyhow::bail!(
        "agent RSA certificate rejected for all hash algorithms ({})",
        chain.iter().map(hash_label).collect::<Vec<_>>().join(" → ")
    )
}

/// Best RSA signature hash advertised by the server (if any).
async fn preferred_rsa_hash(handle: &mut russh::client::Handle<HostKeyHandler>) -> Option<HashAlg> {
    match handle.best_supported_rsa_hash().await {
        Ok(Some(Some(hash))) => {
            tracing::info!("SSH server prefers {:?} for RSA signatures", hash);
            Some(hash)
        }
        Ok(Some(None)) => {
            tracing::warn!(
                "SSH server explicitly does NOT support rsa-sha2-*; will try anyway then fall back to ssh-rsa"
            );
            None
        }
        Ok(None) | Err(_) => {
            tracing::info!(
                "SSH server did not advertise server-sig-algs, will try all RSA hash types"
            );
            None
        }
    }
}

/// SSH server host-key verification.
struct HostKeyHandler {
    host: String,
    port: u16,
    policy: SshHostKeyPolicy,
    known_hosts_path: Option<String>,
}

impl client::Handler for HostKeyHandler {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // russh 0.65 hands the handler a key-or-certificate; reduce to the
        // public key this policy verifies (known_hosts holds plain keys).
        let public_key = server_public_key.public_key();
        match self.policy {
            SshHostKeyPolicy::Insecure => {
                tracing::warn!(
                    "SSH host key check disabled (policy=insecure) for {}:{}; accepting {}",
                    self.host,
                    self.port,
                    public_key.fingerprint(HashAlg::Sha256),
                );
                Ok(true)
            }
            SshHostKeyPolicy::KnownHosts => verify_against_known_hosts(
                &self.host,
                self.port,
                &public_key,
                self.known_hosts_path.as_deref(),
            ),
        }
    }
}

/// Verify `server_public_key` against an OpenSSH known_hosts file.
pub fn verify_against_known_hosts(
    host: &str,
    port: u16,
    server_public_key: &ssh_key::PublicKey,
    known_hosts_path: Option<&str>,
) -> anyhow::Result<bool> {
    let path = resolve_known_hosts_path(known_hosts_path)?;
    // russh compares PublicKey with PartialEq, which includes the comment field.
    // known_hosts parsing yields empty comments, so strip before check to avoid
    // false "host key changed" when the presented key carries a label.
    let mut key_for_check = server_public_key.clone();
    key_for_check.set_comment("");
    match check_known_hosts_path(host, port, &key_for_check, &path) {
        Ok(true) => {
            tracing::info!(
                "SSH host key OK for {host}:{port} ({})",
                server_public_key.fingerprint(HashAlg::Sha256)
            );
            Ok(true)
        }
        Ok(false) => anyhow::bail!(
            "SSH host key for {host}:{port} was not found in {}\n\
             → Fingerprint: {}\n\
             → Add the host with: ssh-keyscan -p {port} {host} >> {}\n\
             → Or set SSH host key policy to \"insecure\" in Manager UI → Runners (lab only)",
            path.display(),
            server_public_key.fingerprint(HashAlg::Sha256),
            path.display(),
        ),
        Err(russh::keys::Error::KeyChanged { line }) => anyhow::bail!(
            "SSH HOST KEY CHANGED for {host}:{port} (known_hosts line {line})\n\
             → Fingerprint now: {}\n\
             → File: {}\n\
             → This may indicate a MITM attack or a reinstalled server. Investigate before updating known_hosts.",
            server_public_key.fingerprint(HashAlg::Sha256),
            path.display(),
        ),
        Err(e) => anyhow::bail!("failed to read known_hosts {}: {e}", path.display()),
    }
}

pub fn resolve_known_hosts_path(configured: Option<&str>) -> anyhow::Result<std::path::PathBuf> {
    if let Some(p) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(std::path::PathBuf::from(p));
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map_err(|_| {
            anyhow::anyhow!("HOME/USERPROFILE not set; set engine.ssh_known_hosts_path explicitly")
        })?;
    Ok(std::path::PathBuf::from(home)
        .join(".ssh")
        .join("known_hosts"))
}

#[cfg(test)]
mod secret_temp_file_tests {
    use super::SecretTempFile;

    #[test]
    fn write_creates_owner_only_file_and_drop_removes_it() {
        let file = SecretTempFile::write(b"-----BEGIN OPENSSH PRIVATE KEY-----\n")
            .expect("write temp key file");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file.path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "key temp file must be owner-only");
        }
        assert!(file.path.exists());
        assert!(file
            .path
            .to_string_lossy()
            .starts_with(std::env::temp_dir().to_string_lossy().as_ref()));

        let path = file.path.clone();
        drop(file);
        assert!(!path.exists(), "drop must remove the key file");
    }

    #[test]
    fn distinct_paths_and_drop_tolerates_missing_file() {
        // Unique names: two writes never share a path (no clobbering).
        let a = SecretTempFile::write(b"a").unwrap();
        let b = SecretTempFile::write(b"b").unwrap();
        assert_ne!(a.path, b.path);

        // A file already gone behind the guard's back must not warn/panic.
        let b_path = b.path.clone();
        std::fs::remove_file(&a.path).unwrap();
        drop(a);
        drop(b);
        assert!(!b_path.exists());
    }
}
