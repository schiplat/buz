# AGENTS.md — local dev workflow

Toolchain is pinned by `rust-toolchain.toml` (CI passes the same version
explicitly). This file is the local-verification contract: every gate below
mirrors `.github/workflows/ci.yml` — run it locally before pushing, or know
exactly which side covers it. The 2026-12-31 CI failure pair (a
postgres-feature-gated assertion and a `.vue` syntax error) both came from
gaps on this list, not from CI.

## Cargo discipline (macOS, see KNOWN_ISSUES "Tooling")

- Run cargo strictly **one command at a time**; concurrent builds serialize
  on the build lock and look hung.
- Redirect build/test output to a **file**, never a pipe (`… > log 2>&1`) —
  piped output gets swallowed by `tail`/`grep` and a stuck build is invisible.
- `cargo nextest` hangs on this machine (KNOWN_ISSUES); local suites use
  `cargo test`. `timeout` is not installed — use
  `perl -e 'alarm N; exec @ARGV' -- cmd` to bound probes.
- Never `pkill -9 rustup` while a toolchain install/recovery is mid-run; it
  leaves the toolchain half-installed and the next command restarts recovery.

## Verification gates (mirrors ci.yml)

| Gate | Command | Notes |
|---|---|---|
| fmt | `cargo fmt --all -- --check` | |
| clippy | `cargo clippy --workspace --all-targets -- -D warnings` | |
| Full SQLite suite | `cargo test --all --no-fail-fast` | ~172 binaries / 1160+ tests, includes doc-tests; 10–50 min, budget for it |
| PG-feature clippy | `cargo clippy -p manager --features postgres --all-targets -- -D warnings` | Catches feature-gated code, e.g. the `migrate_pg` chain assertion |
| PG pure tests (no server) | `cargo test -p manager --features postgres --lib --test store_sql_validation_test --test pg_sql_compile_test` | Inline `#[cfg(feature = "postgres")]` tests run here |
| PG server tests | `pg_smoke / pg_journey / schema_parity / sqlite_to_pg_migration / pg_concurrency / BUZ_TEST_DB=pg matrix` | **CI-only** — needs the postgres:14 service; this machine has no docker. Local green never implies these; do not claim PG coverage without them |
| SSH fan-out e2e | `BUZ_SSH_E2E=1` on Linux + sshd | **CI-only** (skipped locally by design, see the test header) |
| Dashboard build | `(cd dashboard && npm run build)` | Runs `vue-tsc` **typecheck + vite** — rerun after ANY `.vue`/`.ts` edit |
| Dashboard tests | `(cd dashboard && npm test)` | vitest does **not** typecheck and only compiles files its tests import — a page with no direct test import can hold a syntax error that only the build catches |
| npm audit | `(cd dashboard && npm audit --omit=dev --audit-level=high)` | **Release-gate only** — CI does not run it, the release preflight does (the v2.1.22 tag failed here on an axios high advisory that CI never saw). Run before tagging |
| Legacy migration script tests | `python3 -I scripts/legacy/tests/test_migrate_crypto_v2.py` | Needs `cryptography` (system python on this Mac lacks it — use the venv, e.g. `/tmp/bp-venv/bin/python3 -I …`). Any change to `crypto/format.rs`, `crypto/aead.rs::kdf` or `crypto/status.rs::ENCRYPTED_COLUMNS` must keep `scripts/legacy/migrate-crypto-v2.py` and its fixtures (`crates/manager/tests/fixtures/legacy_migration_fixture.json`, `scripts/legacy/tests/rust_vectors.json`) green |

Ordering rules learned from misses:

1. Any `.vue`/`.ts` edit → `npm run build` (not just `npm test`) before push.
2. Any migration / `PG_MIGRATIONS` / store SQL change → the PG-feature clippy
   and `--features postgres` tests, not just the SQLite suite.
3. Prefer the CI-failed command verbatim when re-verifying a fix.
