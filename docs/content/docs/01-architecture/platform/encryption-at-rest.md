---
title: Encryption at Rest
weight: 22
description: "Envelope encryption for secrets, credentials and tokens — AES-256-GCM or SM4-GCM (国密), data keys managed in the dashboard, master key in the config file"
---

## Overview

Everything the Manager stores that could authenticate something is sealed
before it reaches the database:

| Surface | Column |
|---|---|
| Secrets | `secrets.value` |
| GitHub connections (PATs) | `github_connections.token_ciphertext` |
| Git webhook secrets | `pipeline_git_hooks.secret_ciphertext` |
| Environment secret overrides | `environment_secret_overrides.value` |
| SSH host credentials | `hosts.credential_data`, `hosts.credential_passphrase` |
| OIDC client secret | `oidc_settings.client_secret_ciphertext` |
| Per-repo Actions secret overrides | `secret_github_binds.override_value` |
| Masking trigger inputs | sealed strings inside `jobs.trigger_params` |

Login passwords are **not** in this list on purpose: they are hashed with
Argon2id and never need to be readable.

Values are protected by **envelope encryption** — two layers, managed in two
different places:

| Layer | What it does | Where it lives | Who manages it |
|---|---|---|---|
| **Data key** (DEK) | Seals every stored value | A row in `crypto_keys`, wrapped | Dashboard → **Access → Encryption** |
| **Master key** (KEK) | Wraps the data keys | The config file only | The operator, on the server |

That split is the security boundary of the whole design:

{{< callout type="warning" >}}
**The master key never crosses into the web backend.** No API accepts it, no
page shows it, and no dashboard operation can change it. The dashboard
chooses the cipher and manages data-key lifecycle only. The master key is
set in `manager.toml` (or `BUZ_MASTER_KEY`) and changed there, on the host.
{{< /callout >}}

The practical gain: rotating data keys — or switching the cipher — is an
online, audited dashboard action, while the one secret an attacker would
need to unwrap anything stays out of the database and out of the browser.

## Ciphertext format

Every sealed value is one string:

```text
buzenc:v2:<algorithm>:<key_id>:<base64(nonce ‖ ciphertext ‖ tag)>
```

| Part | Value |
|---|---|
| `buzenc:v2:` | Format marker. Anything without it is **pre-envelope data** (see below). |
| `<algorithm>` | `aes-256-gcm` or `sm4-gcm` |
| `<key_id>` | `dk_` + 16 hex chars — the `crypto_keys.id` that sealed this value |
| payload | 12-byte nonce, then ciphertext, then the 16-byte authentication tag; standard base64 |

The header makes each value self-describing: the Manager opens a value by
looking up the named key, so values sealed under a **retired** key keep
opening after a rotation until they are re-sealed. Masking trigger inputs
store the sealed string (prefix included) in place of the plaintext inside
the `jobs.trigger_params` JSON.

## Algorithms

| Id | Cipher | Key length | Standard |
|---|---|---|---|
| `aes-256-gcm` | AES-256-GCM | 256-bit | NIST SP 800-38D |
| `sm4-gcm` | SM4-GCM (国密) | 128-bit | SM4 per GB/T 32907, GCM mode |

Both are AEAD ciphers with the same construction (12-byte nonce, 16-byte
tag). The SM4/SM3 primitives are checked against the national-standard test
vectors and the SM4-GCM composition against OpenSSL, byte for byte.
**AES-256-GCM is the default** for fresh installs and for the legacy
migration script. Switching to SM4 is a dashboard action (below).

Scope note — *国密 here means encryption at rest.* Login/runner JWTs are
still signed with HS256 and TLS is whatever your listener or reverse proxy
terminates; neither changes when you switch the at-rest cipher.

### SM4-GCM (国密) — scope and boundaries

SM4-GCM is the national-cipher option for **data at rest**. What it covers,
and what it deliberately does not, so an evaluation or a 密评 review gets an
accurate answer:

| Covered when you switch to `sm4-gcm` | Not changed by the switch |
|---|---|
| All eight stored surfaces (secrets, host credentials, tokens, overrides) | Login / runner JWTs — still HS256 |
| Masking trigger inputs in `jobs.trigger_params` | TLS — whatever your listener or reverse proxy terminates |
| The data keys themselves — wrapped with SM4-GCM under an SM3-derived KEK | Login passwords — still Argon2id (never encrypted, only hashed) |
| The SM4/SM3 primitives — verified against GB/T 32907 / GB/T 32905 vectors | SM2 signatures / certificates, GM/T TLCP transport |
| Online re-seal: one click re-encrypts everything, no restart, no logout | Master-key material stays in the config file; changing it is a config edit, not a UI action |

**No compliance claim is made.** Buz implements the SM4-GCM option and
verifies it against the published test vectors; it has not undergone a
商用密码产品检测 or 密评 assessment. Do not read this page as a certification.
Defaults are unchanged: AES-256-GCM for fresh installs, and the switch is an
explicit choice an administrator makes.

## Keys

### Master key (KEK)

Derived from the configured secret — `master_key` when set, otherwise
`jwt_secret` — as `HMAC(secret, "buz-kek-v1")` over the algorithm's own hash
(SHA-256 for AES, SM3 for SM4), truncated to the cipher's key length. Each
data key is wrapped with the cipher of its own algorithm, so an SM4 data key
is wrapped by an SM4 KEK even while the instance runs AES.

A fresh 256-bit value is all a master key needs to be:

```bash
openssl rand -hex 32
```

{{< callout type="danger" >}}
**Back the master key up with the database.** The database holds only
wrapped data keys; without the matching master key every stored value is
unrecoverable — there is no bypass. Conversely, a database backup alone is
useless to an attacker who lacks the config.
{{< /callout >}}

### Data keys

One row per key in `crypto_keys` (`id`, `algorithm`, `wrapped_key`,
`status`, `created_by`, `created_at`, `retired_at`). A partial unique index
enforces **exactly one `active` key**; every other key is `retired`. Retired
keys are never deleted — they are what keeps values sealed during a rotation
openable.

At startup the Manager loads the key ring: it unwraps every key under the
configured master key and, on a database with no key yet, creates the first
AES-256-GCM key. Two outcomes are operator-visible:

- **Self-heal (re-wrap).** When a `[crypto] master_key` is configured on an
  install that used to run without one, data keys still wrapped under the
  old `jwt_secret`-derived KEK are unwrapped with it once and re-wrapped
  under the master key. The log says how many were healed.
- **Refuses to start** if the active key cannot be unwrapped
  (`the configured master_key cannot unwrap data key 'dk_…'`). This means
  the config and the database do not belong together — restore the matching
  master key (see [Key Rotation](/docs/03-operations/key-rotation/)).

## Configuration

```toml
[crypto]
# Wraps the data keys. Recommended in production: decouples the stored
# values from the JWT secret. Env: BUZ_MASTER_KEY
master_key = "output-of-openssl-rand-hex-32"
# …or read it from a file (Docker secrets, systemd LoadCredential).
# Takes precedence over master_key when set.
# master_key_file = "/run/secrets/buz_master_key"
```

| Setting | Notes |
|---|---|
| `[crypto] master_key` | ≥ 32 chars; the same placeholder refusal as `jwt_secret` applies |
| `[crypto] master_key_file` | File holding the key; wins over the inline value |
| env `BUZ_MASTER_KEY` | Overrides both |

Without a master key the Manager derives the KEK from `auth.jwt_secret`
instead — the **fallback**. Everything works; the startup log prints a hint,
and the Encryption page flags the posture in amber. The fallback exists so
existing installations start unchanged after the upgrade; set a master key
and the Manager re-wraps the data keys on the next start.

## Dashboard — Access → Encryption

Platform admins only. The page shows the active cipher and key id, whether a
master key is configured (reported, never shown), and the pre-envelope
inventory (below).

| Action | What it does |
|---|---|
| **Switch to SM4-GCM · 国密** / **Switch to AES-256-GCM** | Generates a new data key of the other cipher and re-seals every stored value under it |
| **Rotate data key** | Generates a new key of the *current* cipher and re-seals every value |

Both run online — the Manager keeps serving — and both follow the same
procedure:

1. **Snapshot** (SQLite): `VACUUM INTO` a copy beside the database file
   (`<db>.pre-crypto-migrate-<stamp>-<rand>`) before any write.
2. **One transaction**: retire the active key, insert the new one, rewrite
   every surface (including the JSON walk over `jobs.trigger_params`), and
   **re-open every rewritten value under the new key before commit**. Any
   failure rolls back to the previous key.
3. The previous key becomes `retired` and stays on record.
4. The report (per-surface counts, skipped legacy rows, snapshot path) is
   shown on the page and written to the admin audit log
   (`crypto.migrate` / `crypto.rotate` on resource `crypto`).

Switching to the cipher already in use is refused (`422`, "already using …
— rotate for a new key of the same algorithm"). Postgres gets no automatic
snapshot — take a `pg_dump` first.

Switching or rotating **does not touch** the master key or the JWT secret,
and never logs anyone out.

{{< callout type="info" >}}
**Retired keys stay openable.** A value sealed moments before a rotation
and committed just after is still under the previous key; the Manager finds
it by key id. Re-sealing is complete only when every value names the current
key — until then, keep the retired rows. Nothing deletes them for you.
{{< /callout >}}

## Legacy data (pre-envelope)

Builds before envelope encryption stored values as raw AES-256-GCM base64
under `SHA-256(jwt_secret)` (masking inputs carried a `buzenc:v1:` prefix).
The current format is the **only** format this build reads — there is no
fallback decrypt — so such values are **not loaded**, and the instance says
so instead of guessing:

| Where | What you see |
|---|---|
| Startup | A `WARN` per affected surface with the row count and the fix; the Manager still starts normally |
| Dashboard | A dismissible banner for platform admins; the Encryption page lists every surface and count |
| Secrets page / API | A **Needs migration** badge; list/get return `value: "****"`, `reencrypt_required: true`, `legacy_format: true` |
| Job dispatch | A job that **references** an unreadable secret, environment override or masking input is failed at claim with every reason in its job log (`==> JOB NOT STARTED — stored values not loaded`). It never runs without them. |
| SSH steps | Fail with `SSH host resolution: host '…' credential is unreadable: …` |
| Git webhooks | Rejected — the stored secret cannot be verified |
| SSO sign-in | Fails with `cannot read the stored OIDC client secret: …` |
| GitHub sync / auto-fetch | The operation reports the error; scheduled fetches are skipped with an error log |

A secret that is unreadable but **not referenced** by a pipeline costs only
its log masking — jobs still run.

Fix with the one-off script `scripts/legacy/migrate-crypto-v2.py`. It
converts every pre-envelope value in place under an AES-256-GCM data key it
creates (or reuses), for SQLite and Postgres:

```bash
# 0. Stop the Manager — the script needs exclusive access to the database.
#    Dependencies: pip install cryptography   (Postgres also: pip install 'psycopg[binary]')

# 1. Plan — counts per surface, zero writes:
BUZ_JWT_SECRET='<the OLD jwt_secret>' \
  python3 scripts/legacy/migrate-crypto-v2.py --db /var/lib/buz/buz.db

# 2. Convert. SQLite: a backup copy is written next to the database first.
#    Postgres: take a pg_dump yourself, then acknowledge it with --ack-backup.
BUZ_JWT_SECRET='<the OLD jwt_secret>' \
  python3 scripts/legacy/migrate-crypto-v2.py --db /var/lib/buz/buz.db --apply

python3 scripts/legacy/migrate-crypto-v2.py --pg 'postgres://user:pass@host/buz' \
  --ack-backup --apply
```

`--jwt-secret` (or `BUZ_JWT_SECRET`) is the secret the **old** Manager ran
with — it derived the old key. Pass `--master-key` (or `BUZ_MASTER_KEY`) as
well when a `[crypto] master_key` is configured, so the data key the script
writes is wrapped the way the Manager will unwrap it. The plan only counts
(it never decrypts), so a wrong secret surfaces on the first value `--apply`
tries to open — and rolls everything back. Afterwards, switch to SM4-GCM
from the Encryption page if you want it — the Manager does that rewrite
itself.

The script is one-off: once every instance you support runs the current
format, it can be dropped together with the `legacy_format` flags and the
banner.

## API

Platform admins only.

| Method | Path | Body | Returns |
|---|---|---|---|
| GET | `/api/v1/admin/crypto` | — | `algorithm`, `active_key_id`, `kek_source` (`master_key` \| `jwt_secret_fallback`), `keys[]`, `unreadable { total, surfaces[], trigger_param_jobs }` |
| POST | `/api/v1/admin/crypto/migrate` | `{"algorithm": "sm4-gcm"}` | `MigrationReport` |
| POST | `/api/v1/admin/crypto/rotate` | — | `MigrationReport` |

`MigrationReport` is `{ from_key_id, from_algorithm, to_key_id, to_algorithm,
resealed, surfaces[], skipped_legacy, snapshot }`. The key material and the
master key never appear in any response.

## For developers

The implementation lives in `crates/manager/src/crypto/`: `aead.rs` (ciphers
+ KDF), `format.rs` (the `buzenc:v2:` header), `keys.rs` (key ring and
`CryptoError`), `status.rs` (the encrypted-surface list and the pre-envelope
inventory). The re-seal engine is `services/crypto_migrate.rs`; the
claim-time rule "a referenced secret that does not open fails the job" is
`api/runners.rs::fail_unreadable`.

`status.rs::ENCRYPTED_COLUMNS` is the single list of encrypted surfaces —
the one-off script mirrors it, and `crypto_test` pins both to the same
list. The Rust↔Python contracts are locked in both directions by fixtures:
`crates/manager/tests/fixtures/legacy_migration_fixture.json` (values the
script writes → read by the Manager) and
`scripts/legacy/tests/rust_vectors.json` (values the Manager seals → opened
by the script). Change the format, the KDF or the key-id scheme and both
fixtures must be regenerated; change the surface list and the script's
`ENCRYPTED_COLUMNS` must change with it.

## Deliberately not covered

- **JWT signing** (`HS256`) and **TLS** — see the scope note above.
- **An external KMS / HSM** for the master key — the file is the trust
  root; `master_key_file` fits Docker secrets and systemd `LoadCredential`.
- **Deleting retired keys** — no UI or API does this by design.
- **Automatic snapshots on Postgres** — take a `pg_dump` before switching.
