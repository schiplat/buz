# Known Issues & Deferred Work

Known limitations, deferred designs, and tooling quirks. Items here are
deliberate decisions with context, not bugs to fix silently.

## Tooling

### Rust build cache (Swatinem/rust-cache) removed

One cache entry (~500 MB) was measured against the org free-plan storage
quota (500 MB total for artifacts + packages + cache) and dropped
(`b213018`). Revisit when the repo moves to a paid plan or the quota
changes; until then CI pays full cold-compile time (~10 min release,
~8 min test). The Rust toolchain itself is pinned via `rust-toolchain.toml`.

### cargo-nextest hangs on macOS dev machines

`cargo nextest run` stalls at the test binaries' `--list` enumeration phase
(0% CPU, observed 2026-11-02, even for a 2-test binary). CI runs nextest on
Linux successfully; local gates use `cargo test --all` (see AGENTS.md).
Re-verify after nextest/rustc upgrades.

### Intermittent child-process startup hangs — dyld confirmed (macOS, 2026-11-05/06)

Beyond the nextest hang above, plain `cargo test` / `cargo fmt` was observed
(2026-11-05) intermittently hanging with child processes stuck at startup:
rustc at 0% CPU with a tiny (~18 MB) footprint for 30+ minutes, never
producing diagnostics. Killing everything (`pkill -9 -f cargo; pkill -9 -f
rustc`) and rerunning the same command completes normally. Two related
quirks: a cargo run killed mid-build can leave an orphan process holding the
`target/debug/.cargo-lock` (later runs then sit at 0% CPU "waiting"), and
running two cargo builds concurrently (e.g. `-p manager` and `-p shared`
tests) serializes on that lock and looks hung. Local practice: run cargo
strictly one at a time, prefer direct file-redirected background runs over
pipes (piped output is swallowed by `tail`/`grep` so a stuck build is
invisible), and check `ps aux | grep cargo` for orphans before assuming a
hang.

2026-11-06 update — root cause identified by sampling during a hang
window: the stuck child sits at `_dyld_start` (the macOS dynamic
linker entry) indefinitely, 0% CPU, before any of its own code runs.
It hits rustc invocations, test binaries, and cargo itself at random;
a `manager` test run needed a watchdog wrapper (kill + restart on 120s
of zero CPU-time progress) to get through — ten consecutive attempts
hung before a healthy window appeared, then a full pass completed
(manager 2350/0). The host had 68 days uptime when first observed;
a reboot is the likely reset for whatever degrades dyld's startup
path. During a hang window nothing local helps — detect and retry.

### macOS system-proxy probe stalls the first reqwest client build (2026-11-05)

The first `reqwest::Client::build()` in a process blocks 9–17s on this
Mac: hyper-util's macOS proxy matcher opens a SystemConfiguration store
(`SCDynamicStoreCreateWithOptions` → `_SC_getApplicationBundleID` →
`dispatch_once_callout`), and that one-time init takes 10s+ here —
measured by sampling the blocked thread. Refined by probes: TLS init is
~0.5 ms, `scutil --proxy` shows no proxy configured at all, restarting
configd (`killall configd`) does **not** help, and Python's
`urllib.request.getproxies()` — same SystemConfiguration path from a
system binary — answers in 7 ms. So the SC framework is healthy and
the stall is specific to unregistered dev binaries under
`target/debug/deps/` resolving their bundle ID via LaunchServices —
the same pathology family as the rustc startup hangs above. Repeat
builds are ~100 µs (the matcher caches globally per process), and a
`.no_proxy()` build never pays the tax because it skips the SC store
entirely.

Impact: every manager integration-test binary that saves a pipeline or
syncs plugins builds a client once, so ~25 binaries each ran 10–17s
longer than their test bodies warrant; the full local suite spent
~8.4 of its 8.6 minutes of test execution in binaries >5s, most of it
this tax. CI (Linux) was never affected — Linux proxy detection reads
environment variables only.

Fix: `BUZ_HTTP_NO_SYSTEM_PROXY=1` (set in `.cargo/config.toml [env]`
and in the CI workflow env) makes all manager clients skip the OS
probe and honor proxy environment variables explicitly
(`http_proxy`/`https_proxy`/`all_proxy`/`no_proxy`, parsed in
`http_util::client_builder`). Trade-off: deployments that rely on
OS-level proxy settings (macOS/Windows system proxies) must switch to
environment variables when the flag is set. Linux deployments are
semantically identical either way. HTTP clients are also reused
instead of rebuilt per request (`4a4b1fe`).

### Fake-process pid files: poll for a parseable pid, not for existence

Tests that start a fake process and read its pid from a file it writes
(`docker_test`, `ssh_fanout_e2e_test`) must retry the **read+parse**, not
just `Path::exists()`. A shell redirect (`echo $$ > file`) creates the file
before writing it, and a daemonizing process (sshd) may write the file well
after its parent exits — both windows show an empty or partial file. Under
a fully parallel `cargo test --all` the window is wide enough to hit: this
surfaced as `dropping_pull_future_kills_child` panicking on
`ParseIntError { kind: Empty }` (fixed 2026-12-06). Use a deadline-bounded
loop that breaks only on a successful parse.

### Dashboard `ws` advisory — patched in the lockfile (2026-12-06)

GHSA-37g9-w4hg-h9qr (automatic pong responses are unbounded → memory
exhaustion) affects `ws >=8.0.0 <8.23.0`. In the dashboard it arrives only
through `jsdom@26.1.0 → ws ^8.18.0`, i.e. **dev-only, vitest environment**;
`npm audit --omit=dev` was already clean, so this never gated a release.
`package-lock.json` now pins `ws` 8.23.1 and full `npm audit` is 0. Same
edit refreshed the lockfile header `version`, which had drifted to `3.0.0`
while `package.json` was on the 2.x line.

## Deferred designs (roadmap, by priority)

### 0a. Kernel retirement — **done (2.1.2, lease fix in 2.1.3)**

Phase 3 of `registry-auth-dual-track.md` / `object-store-config-source.md`
shipped: `registry_secret`, `config.source`/`config.key_path` (OSS
deliver), the secret kinds `registry`/`aliyun_oss_auth`, the Manager
signed-URL attachment, and the clock-skew guards are removed. YAML
`deny_unknown_fields` rejects the retired keys; `buz-manager
scan-deprecated` reports pre-upgrade usage; DB columns stay (inert,
retained for legacy data). Legacy secret kinds normalize to `generic`.

### 0b. settings_test parallel flake — closed (2026-12-06)

`settings_test::update_persists_applies_and_reset_falls_back` failed
once inside a full `cargo test --all` run ("override must reach the
resolver") while passing consistently in isolation. `policy_from_settings()`
reads process-global state that parallel tests may reset — a
test-isolation defect, not a product bug.

Closed by a binary-local `tokio::sync::Mutex` (`settings_test.rs:17`
`SETTINGS_GLOBAL`) that serialises every test in that file; the flake has
not recurred and repeated full runs are green. Residual exposure: another
binary calling `apply_runtime_overrides` concurrently could still clobber
the slot — accepted, since the settings API is the only production writer
and the process-global is a deliberate hot-swap channel
(see `services/plugin_resolver.rs`).

### 0. Test-suite speed — measured, closed (2026-11-05)

Baseline (`RUSTFLAGS="-D warnings" cargo test --all`, cold cache):
132 binaries, 995 tests, all green in ~50 min wall — of which only
8.6 min is test execution; the rest is the CI-equivalent full
recompile. Follow-ups decided:

- Template-DB harness **done** (`d994b21`): migrations run once per
  process into a file-backed template, boots clone it in milliseconds
  (17-test `ops_sandbox` binary: 1.21s total).
- Long-poll test aggregation **not needed**: the poll helpers send no
  `Prefer: wait` header, so the runner poll answers immediately; the
  slow binaries were paying the proxy probe above, not long polls.
- Repo split (manager/runner) **not needed**: its motivation was test
  time, which the harness + measurements above resolved.

Current shape (2026-12-13): **172 binaries, 1160 tests**, all green in a
single `cargo test --all --no-fail-fast` run — the baseline above is kept
for the decision record, not as a current figure.

### 1. Scheduler starvation control — **done (2.0.3)**

`backfill` now stops overtaking a pending job once it has waited
`scheduler_starvation_seconds` (default 600s, `0` disables). See the
"Starvation aging" note in `sandbox-host-configuration.md`.

### 2. Grants approval flow — **done (2.1.0)**

Grant/revoke now route through the same pending-changes + approval
mechanism as host-config changes, with blast radius (pipelines referencing
the profile, queued jobs affected) shown at approval time.

The two approval switches (`sandbox_config_require_approval` /
`grants_require_approval`) were UI-less and default-off until 2026-11-06,
when a single platform-admin "Require approvals" toggle shipped in the
sandbox-hosts page header. The UI writes both keys together — display is
ON when either key is on, and switching off writes both off (which can
silently overwrite an intentional API-side split; considered acceptable).
The API keeps them independently settable.

### 3. Pipeline-scoped resource grants — **recorded, deferred (2026-11-04)**

Grants are team-level ("this team may run `gpu-8x` anywhere"). A later
option is per-pipeline restriction within an authorized team
(`pipeline_resource_grants`, checked after `ensure_team_may_use` at
trigger). Deliberately not scheduled — revisit on demand.

### 3b. Secrets declaration — GHA-alignment split — **closed (2026-12-06)**

Original findings from migrating a production deploy pipeline to plugin
steps (`buz/config-fetch` / `buz/docker-login` / `buz/docker-logout`).
All three are now settled:

1. **`with:` scanning — done.** `collect_effective_secret_names`
   (`shared/src/pipeline_yaml.rs`) covers the `step.with` branch through
   `collect_secrets_names`, so save-time validation, claim-time binding
   and the "which pipelines use secret X" audit all see uses-based
   references. Locked by
   `collect_effective_secret_names_from_uses_with_inputs`.
2. **Top-level list requirement — moot.** It existed because
   `config.render` read references out of external template files that no
   YAML scan can see. With render now a plugin step, the references are
   mapped at the call site (`env: <prefix><NAME>: ${secrets.NAME}`) and
   the plugin declares nothing outside its own step env.
3. **Render extraction — shipped.** `buz/env-render` (buz-plugins, now
   1.1.1) replaces the kernel `config.render` block: same fail/warn/blank
   policies, output mode and backup rotation, dual engine (shell in the
   job workspace, `ssh` into an absolute directory per target host),
   POSIX sh with no GNU tool dependency. The `${secrets.X}` template
   syntax was kept, so published config bundles stay valid for
   re-deploy/rollback of historical tags. On the core side
   `render_env_secrets` no longer exists; `Step.config` survives only as a
   capture field feeding `reject_removed_config_block`'s migration error
   ("use the `buz/env-render` plugin step"), and `buz-manager
   scan-deprecated` lists affected pipelines.

### 4. Pre-provisioned `BUZ_RUNNER_ID` — **done (2.1.0)**

`BUZ_RUNNER_ID` pins a registration to a pre-declared runner row for
IaC / batch registration; the row is claimed only by that secret.

### 5. SSH engine passes step env in the remote command string — **fixed (2026-12-30)**

`build_ssh_env_command` (runner `client/poll/mod.rs`) used to export step env —
including claim-time-expanded `${secrets.*}` values — as `export K='v'`
statements prepended to the command string sent to the target host, so during
the step secret values sat in the remote process's argv (`ps` on the target
host shows them to root and the owning user). The `buz/docker-login` (ssh,
registry password) deploy flow was the prominent case. The entry also used to
claim the local engines were unaffected: that held only for the shell engine
(`Command::env` populates the process environment, which argv-inspecting
cannot read) — the **docker engine built `-e K=V` CLI arguments**, the same
exposure on the runner host where `ps` output is readable by every local user.

Both channels are fixed:

- **Docker engine**: steps pass env through a job-scoped 0600 `--env-file`
  under the job workspace, removed when the container exits and swept at job
  end; only values containing an embedded newline — inexpressible in the
  env-file format — still travel via `-e`.
- **SSH engine**: `build_ssh_env_command` now returns the command plus an env
  script that rides the exec channel's **stdin**; the remote shell sources it
  with `eval "$(cat)"`. The command string carries only infrastructure
  (`set -e`, the `DOCKER_CONFIG` mkdir — a path, not a secret), so remote
  `ps` shows no values. `INPUT_*`/`BUZ_*` contracts are unchanged, and the
  transient-error retry re-feeds stdin, so a reconnected host cannot run the
  command with an empty env.
- The SSH private key temp file is a 0600 guard-deleted file scoped to the
  key parse, closing a world-readable window (and a leak on early exit).

SECURITY.md documents the residual boundary: the remote/target host still
receives the secrets in the remote shell's environment — it is a trust
boundary the pipeline author controls; same-user inspection of a running
process's memory/environ is an increment on that boundary, not a new one. The
"compute locally, transfer the artifact" pattern (Runner-side render/prep +
`buz/scp`) remains the recommended authoring style for secrets-bearing work.

### 6. Optimization backlog from the 2026-12 audit sweep — **open, prioritized**

A code audit (2026-12-30/31) produced an optimization backlog; the first
three sweeps shipped (branch `hardening/optimization-sweeps`: secrets off
argv, guarded transitions, scheduler/store hot-path sweeps, indexes,
serving/dashboard quick wins). What remains, in the order it should be
picked up:

**Needs no product decision — straight technical work:**

- **Runner log chunks upload one HTTP POST per line** (`step_log::
  stream_chunks` → `client/logs.rs upload_chunk`). The largest remaining
  runner-side cost: a chatty step pays one request + an ownership SELECT +
  an INSERT per line. Sketch: manager gains a batch endpoint (same
  ownership check, per-chunk indices preassigned by the runner's
  StreamBudget, single-chunk endpoint kept for compatibility); the runner
  coalesces ~8KB / 16 lines / 200ms linger. Do it together with the next
  item.
- **Engine log channels are unbounded** (`mpsc::unbounded_channel` in
  shell/docker) — a slow Manager with chatty output grows memory without
  bound. A bounded channel only makes sense once batching (above) removes
  the per-line request cost that the drain policy protects.
- **System-initiated cancellations write no audit rows** — approval
  timeout, queue timeout, runner-lost orphan failures, and the
  revoked-grant failure at claim (`api/runners.rs`) all deliberately skip
  `record_in`. Admin-visible timeout cancels are prime audit material for
  a control plane; the four sites need transition-specific before/after
  payloads like the operator paths.
- **SSH output is buffered, not streamed** (`ssh.rs drain_channel`
  accumulates all stdout/stderr; `merge_ssh_host_outputs` concatenates
  hosts). Also `from_utf8_lossy` per chunk there can mangle a multi-byte
  character split across chunks — the same bug shape the shell/docker
  engines just fixed in their pipe readers.
- **`connect_all` fan-out is unbounded when `hosts_max_parallel` is unset**
  (`engine/ssh.rs` `join_all`); the effective width of 5 applies only in
  the execution path (`effective_hosts_parallel_width`), not at connect.
- **DAG topological sort is wave-scan O(n³)** (`dag.rs DagPlan::build`,
  `Vec::contains`); the save-time validator already has a proper DFS.
- Small dedupes: the capabilities check is duplicated verbatim in
  `pipeline_yaml.rs` (~976/~1068); the guarded terminal-transition UPDATE
  string appears 4× (cancel_queued_job / cancel_approval_timeout / reject /
  fail_pending_job).

**Needs its own batch (correctness-sensitive, design first):**

- **Claim-loop per-candidate transaction churn** (`api/runners.rs`
  poll_once): each candidate opens BEGIN IMMEDIATE + lock_runner_tx +
  claim_candidate_tx + the slot decide, then rolls back and writes a
  dispatch-reason row per skip — dozens of write transactions per poll on a
  busy host. The eligibility gates that can move outside the transaction
  (labels are already evaluated there) are the safe half; the slot-budget
  restructure must not weaken the `reconcile_running_slots_tx` guard that
  closed the Postgres write skew (see the slot-budget note below) — dual
  backend concurrency tests are a prerequisite.
- **Runner row is read twice per poll iteration** (dispatch_gate in
  poll_once + long_poll_gate in poll_with_wait) and heartbeat is 3-5
  queries per runner per 30s. Merging was evaluated and deferred: the
  second gate re-checks state after a wake (its staleness is the point),
  and folding pending_commands into the heartbeat UPDATE could delay a
  restart command by one heartbeat cycle.
- **Platform settings are read per poll with no cache** (`effective()`
  loads all rows per call, twice per poll). A TTL cache was considered and
  rejected for now — this area is flake-sensitive (see 0b above), and the
  settings API is not the only writer (`sandbox_defaults` writes
  directly), so invalidation needs a design that covers all writers first.

**Needs a maintainer decision:**

- **Jobs list ships 200 full snapshots** (`list_jobs` selects and JSON-
  parses `snapshot` + `step_statuses` per row) — and the dashboard list
  pages (Jobs / PipelineDetail / Overview) consume none of it (only
  JobDetail does, via the single-job endpoint). Dropping the field from
  the list response is a public-API breaking change; the low-drama shape
  is `?include=snapshot` defaulting to off.
- **WS auth uses token-in-query** (`api/logs.rs` stream endpoints) —
  appears in proxy/access logs. The standard fix is a short-lived one-time
  ticket endpoint; a design change, not a sweep item.
- **Secret encryption key no longer shares fate with the JWT secret —
  closed (2027-01-01).** The Manager now uses envelope encryption:
  `crypto_keys` rows hold the data keys (`buzenc:v2:<alg>:<key_id>:…`),
  wrapped by an independent `[crypto] master_key` / `BUZ_MASTER_KEY`
  (`HMAC(secret, "buz-kek-v1")` over SHA-256 or SM3), with AES-256-GCM and
  SM4-GCM (国密) switchable online from **Access → Encryption**. Setting a
  master key on an existing install re-wraps the data keys on the next
  start; without one the wrapper stays the old `jwt_secret` derivation, so
  existing deployments start unchanged. `rotate-jwt-key` was removed — data
  keys rotate from the dashboard; the JWT secret is plain config. **Not yet
  supported: changing the master key in place** (no old-KEK → new-KEK
  re-wrap) — keep it backed up with the database; also worth picking up:
  an HSM/KMS-backed master key.
- **Legacy pre-envelope data is not loaded — one-off script, then delete
  (2027-01-01).** Values written before `buzenc:v2:` (raw AES base64 under
  `SHA-256(jwt_secret)`, `buzenc:v1:` masking inputs) are refused with clear
  errors, counted on the Encryption page and warned at startup; the
  Manager starts normally. Conversion is a deliberate one-time script
  (`scripts/legacy/migrate-crypto-v2.py`, SQLite + Postgres, tests in
  `scripts/legacy/tests/`), not a binary command and not in the engine.
  Once every supported instance has run it, drop the script together with
  `scripts/legacy/`, the `legacy_format` API flags and the dashboard
  banner; the surface list in `crypto/status.rs` and the script's
  `ENCRYPTED_COLUMNS` must stay in sync until then.
- **Plugin pool never mirrors removals; "latest-only" has no upgrade path**
  (`services/plugin_pool.rs` `sync_source_inner` / `upsert_plugin_meta` only
  upsert). A version deleted upstream lingers in `plugin_pool` forever — an
  enabled one keeps resolving. Verified 2027-01-01: no engine change is
  needed. The official catalog keeps its superseded versions, auto-enable
  only ever enables the newest compatible one and the rest sit staged and
  inert, so nothing is removed today; the multi-version machinery also
  serves community sources and the staged → "update available" upgrade flow.
  A delete-based retirement was prototyped and dropped: should versions ever
  be retired upstream, the retirement must be an **upgrade** (the retired
  row's enable verdict moves to the plugin's newest compatible version and
  the pipelines pinning it are re-saved), never a removal that leaves the
  plugin with nothing enabled.
- **CI coverage** — no llvm-cov/tarpaulin anywhere; adding it consumes
  Actions minutes on the free plan (the same quota that removed
  rust-cache, see Tooling above). A nightly or workflow_dispatch-only job
  would sidestep the per-PR cost.
- **Dashboard maintainability** — seven SFCs over 1000 lines
  (SandboxHostList 2791, PipelineDetail 2765, JobDetail 1871, Runners
  1606, PipelineYamlEditorDialog 1215, People 1169, SsoSettings 1064);
  ~114 `any`s across ~20 files; 14 pages hand-roll their tables with no
  shared DataTable; tests use a bespoke mount helper instead of
  @vue/test-utils. Each is a standalone refactor batch, not sweep work.
- Minor builds/infra: workspace-wide `tokio` `full` feature (compile time),
  edition 2021→2024 migration, `buz-plugins/tests/test_scripts.py` is the
  last Python in a repo whose generators moved to Rust, and i18n (no
  vue-i18n; bilingual UI would be from-scratch — a feature, not an
  optimization).

## Slot-budget gate: write skew under Postgres — RESOLVED (2026-11-14)

- **Found by**: the BUZ_TEST_DB=pg fixture matrix (`slot_scheduling_test`,
  8/8 failures). Not reachable on SQLite.
- **Symptom**: two concurrent pollers each claimed a 4-slot job on a 4-slot
  host (budget oversold to 8); fifo/backfill rules and starvation aging all
  became unreliable.
- **Root cause**: the claim transaction re-read the running-slot SUM inside
  `begin_immediate()`. SQLite's writer lock serialised that read; Postgres
  opens a plain deferred transaction, so two claimants both observed the
  pre-claim sum and both passed — a classic write skew.
- **Fix (guarded counter row)**: `sandbox_hosts.running_slots` is a derived
  occupancy cache. Every claim decision first runs
  `ops_sandbox::reconcile_running_slots_tx`, a two-step sequence inside the
  claim transaction: (1) `SELECT … FOR UPDATE` on the host row (`Sql::Dual` —
  Postgres-only syntax; SQLite relies on the writer lock) which serialises
  concurrent claimants and anchors the freshness of the following snapshot;
  (2) a guarded reconcile UPDATE recomputing `running_slots` from the
  running-jobs sum (refresh-on-read — job completion frees slots at the next
  candidate's decide, no decrement bookkeeping to miss). The occupancy half
  of the gate then reads the reconciled counter.
- **Why two steps**: a single `UPDATE … SET col = (subquery)` whose row lock
  waits does not re-evaluate the target-list subquery after the wait
  (EvalPlanQual keeps the old snapshot) — the write would carry a stale sum,
  exactly the oversell.
- SUM aggregates in shared statements are `CAST(… AS BIGINT)` (Postgres
  evaluates SUM as NUMERIC, which the i64 decode cascade cannot read); the
  portability lint enforces this.

