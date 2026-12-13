---
title: Admin Audit Logs
weight: 70
description: "Platform-admin operation audit — redacted before/after snapshots"
aliases:
  - /docs/01-architecture/admin-audit-logs/
---

## Overview

Successful JWT mutations write best-effort rows to `audit_logs`. Platform admins can list and inspect them under **Access → Audit logs** (`/audit-logs`). Sensitive fields are redacted before insert; audit write failures never fail the primary API.

## Recorded actions (current)

| Action | Resource |
|--------|----------|
| `auth.login` | user (never password) |
| `auth.setup` | system — first platform admin |
| `auth.change_password` | self |
| `auth.oidc_login` / `auth.oidc_provision` | SSO sign-in + JIT-provisioned account |
| `auth.oidc_backchannel_logout` | system — provider logout token revoked the account's sessions |
| `auth.oidc_identity_approve` / `auth.oidc_identity_reject` | pending identity queue (platform admin) |
| `branding.update` / `branding.reset` | instance logo (mime + size only — never the image bytes) |
| `setting.update` / `setting.reset` | platform settings: session policy (`session_ttl_hours`, `session_idle_minutes`), plugin index knobs, SSO config (`auth.oidc`) |
| `secret.*` / `variable.*` / `host.*` | create / update / delete (+ GitHub binds, push) |
| `user.*` / `team.*` / `team.member_*` | create / update / delete / members |
| `pipeline.*` / `pipeline.yaml_*` | create / update / delete / toggle_active / trigger / YAML authoring |
| `git_hook.*` | create / delete (no secret ciphertext) |
| `api_token.create` / `api_token.revoke` | API tokens (never plaintext) |
| `environment.*` | CRUD, overrides, host allowlist, concurrency cancel |
| `github_connection.*` / `github_repo.*` | CRUD, test, fetch |
| `runner.*` | create / update / delete / freeze / restart / reprobe / token reissue |
| `sandbox_host.*` / `resource_grant.update` | ops namespace (enroll, config approvals, rollback, budget) |
| `plugin_pool.*` / `plugin_source.*` | toggle, refresh, sources CRUD, sync, watermark reset |

**Not recorded:** Runner poll/claim/heartbeat, job log upload, health, pure GETs.

The closed action catalog lives in `crates/manager/src/audit.rs`; the
route-coverage test (`tests/audit_coverage_test.rs`) fails CI when a write
route ships without one.

## Tiered visibility

The `users.is_super_admin` flag (managed in **Access → Users**) introduces two platform-admin tiers:

| Tier | Audit log scope | API token scope |
|------|-----------------|-----------------|
| **Super admin** | Every record | Every token (list + revoke) |
| **Regular platform admin** | Only records where they are the actor | Only their own tokens |
| Non-admin user | No access | No access |

The first admin created via `/auth/setup` is a super admin. Regular platform admins keep their existing team-level privileges; they simply see a filtered audit log and their own API tokens. The super flag counts only on a platform admin (super widens platform admin, it is not a role beside it), and a super admin's account - password, flags, deletion, SSO bindings - is managed by super admins only: that is what keeps this tier meaningful. See [RBAC](/docs/01-architecture/platform/rbac/).

## Redaction

Central helper `crates/manager/src/audit.rs` recursively masks keys such as `password`, `token`, `secret`, `value`, `credential_data`, `secret_ciphertext`, `passphrase`, `password_hash`, etc. Resource-specific snapshots:

- **Secret**: metadata + `value: "***"` (never plaintext/ciphertext)
- **Host**: credential fields masked
- **User**: no `password_hash`
- **Git hook**: public hook fields only
- **Pipeline trigger**: `after.inputs` redacts keys marked `masking: true` on the pipeline's `input_defs` (values stored as `***`). Those values are also AES-GCM encrypted in `jobs.trigger_params`.
- **API token**: only `prefix` + `created_by` (never the token itself — its SHA-256 hash is stored in `api_tokens.token_hash`)

## API

```
GET /api/v1/audit-logs?page=&page_size=&action=&actor=&resource_type=&q=&from=&to=
GET /api/v1/audit-logs/export?action=&actor=&resource_type=&q=&from=&to=
```

Both require **PlatformAdmin**. The list answers `{ items, total, page, page_size }`
with redacted `before` / `after` JSON for the detail drawer.

The export answers `text/csv` (`Content-Disposition: attachment`) with the same
filters and the same visibility tier — a regular platform admin exports only
their own actions. One request is capped at the **2000 newest matching rows**;
narrow `from` / `to` to reach further back. Fields a spreadsheet would evaluate
as a formula (a leading `=`, `+`, `-`, `@`) are prefixed with an apostrophe.
The export is audited as `audit.export`, recording the filters and the row
count, so reading the trail in bulk is itself on the trail.

See also [API Reference](/docs/01-architecture/platform/api-reference/) and [Database Schema](/docs/02-development/database-schema/).
