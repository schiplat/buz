---
title: Key Rotation
weight: 70
description: Rotating data keys from the dashboard, the JWT secret, and the master key
---

Encryption at rest has **two** keys with different jobs (see
[Encryption at Rest](/docs/01-architecture/platform/encryption-at-rest/)):

| Key | What it protects | Where it lives | How it is rotated |
|---|---|---|---|
| **Data keys** (DEK) | Every stored secret, credential and token | `crypto_keys` rows, wrapped | Dashboard → **Access → Encryption** (online) |
| **Master key** (KEK) | Wraps the data keys | The config file only | Config change — back it up, read below |
| **JWT secret** | Signs login / runner tokens | `auth.jwt_secret` / `BUZ_JWT_SECRET` | Config change + restart |

`buz-manager rotate-jwt-key` no longer exists: stored values are no longer
tied to the JWT secret when a master key is configured, and data keys rotate
online from the dashboard.

## Rotating data keys (routine)

**Access → Encryption → Rotate data key**, or
`POST /api/v1/admin/crypto/rotate`. Platform admins only.

- Generates a new data key of the **same cipher** and re-seals every stored
  value (all eight surfaces plus masking trigger inputs) under it, in one
  transaction that re-opens every rewritten value before commit.
- Online — the Manager keeps serving; no logout, no runner re-registration.
- SQLite gets a `VACUUM INTO` snapshot beside the database first
  (`<db>.pre-crypto-migrate-<stamp>-<rand>`); on Postgres take a `pg_dump`
  yourself.
- The previous key becomes `retired` and stays on record so values sealed
  during the switch still open. Nothing deletes retired keys.
- Recorded in the admin audit log as `crypto.rotate`.

**Switching cipher** (AES-256-GCM ⇄ SM4-GCM 国密) is the same operation on
the same page — **Switch to SM4-GCM · 国密** / **Switch to AES-256-GCM**
(`POST /api/v1/admin/crypto/migrate`). It generates a new key of the other
algorithm and re-seals every value under it; `crypto.migrate` in the audit
log. No restart, no logout. The master key is **not** changed and never
leaves the config file.

Pre-envelope values (stored before the `buzenc:v2:` format) are left in
place by both operations — convert them first with the one-off script; see
[Encryption at Rest → Legacy data](/docs/01-architecture/platform/encryption-at-rest/#legacy-data-pre-envelope).

## Rotating `auth.jwt_secret`

The JWT secret only signs tokens. Change `auth.jwt_secret` (or
`BUZ_JWT_SECRET`) and restart.

> **Set a `[crypto] master_key` before relying on this.** The JWT secret is
> the *fallback* KEK when no master key is configured: changing it then
> makes every stored value unreadable. With a master key set, stored values
> are unaffected. The dashboard flags the fallback posture on the
> Encryption page, and the startup log prints a hint.

What breaks on purpose (sessions only):

- **Login sessions**: all user JWTs were signed by the old key — every user
  signs in again.
- **Runner credentials**: re-issue each runner's register token via
  `POST /api/v1/runners/:id/register-token/reissue`, update the Runner's
  `register_token` (or `BUZ_REGISTER_TOKEN`), and delete its token cache —
  or let offline runners re-register next time they start.

## The master key

The master key wraps the data keys. It is **not** editable from the web
backend by design: no API receives it, no page shows it. Losing it means
every stored value is unrecoverable, so **back it up with the database**.

Setting a master key for the first time is safe and needs no downtime
beyond the restart: on startup the Manager unwraps data keys still wrapped
under the old `jwt_secret`-derived KEK, re-wraps them under the master key,
and logs how many were healed. If the configured key cannot unwrap the
active data key, the Manager **refuses to start**
(`the configured master_key cannot unwrap data key 'dk_…'`) — the database
and the config do not belong together.

**Changing the master key in place is not supported in this release** —
there is no re-wrap old-KEK → new-KEK step, and data keys are wrapped with
the configured KEK only. Keep the existing master key backed up alongside
the database; rotating the master key itself is a tracked follow-up in
`KNOWN_ISSUES.md`.
