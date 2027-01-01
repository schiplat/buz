---
title: Platform
weight: 30
description: "Control plane — RBAC, environments & approvals, secrets ACL, encryption at rest, API, admin audit"
---

## Who should read this

You administer the **Manager control plane**: who can use what (RBAC, secret access), what gets approved (deploy gates, ops change approvals), and what gets recorded (audit).

## Reading order

1. [Users, Teams & RBAC](./rbac/)
2. [Secrets Access Control](./secrets-access-control/) — kind, share_with_team, bindings
3. [Encryption at Rest](./encryption-at-rest/) — AES-256-GCM / SM4-GCM, data keys, master key, legacy migration
4. [Environments](./environments/) — Variable / Secret overlays at Trigger / claim
5. [Environment Approval Gates](./environment-approvals/) — protected env Trigger ACL + approvals
6. [Ops Approval Switch](./ops-approval-switch/) — two-person approval for host-config and grant changes
7. [GitHub Actions Secrets/Variables Sync](./github-actions-sync/) — push values to GitHub repos
8. [Admin Audit Logs](./admin-audit-logs/)
9. [OIDC Single Sign-On](./oidc-sso/) — any standards-compliant provider, JIT provisioning, back-channel logout
10. [Instance Branding](./branding/) — custom logo, built-in mark stays the default
11. [API Reference](./api-reference/)

Pipeline YAML fields: [Authoring → Pipeline Format](/docs/01-architecture/authoring/pipeline-format/). Usage-side secret syntax: [Secrets & Variables](/docs/01-architecture/authoring/secrets-variables/).

## Topics

{{< cards >}}
  {{< card link="rbac/" title="Users, Teams & RBAC" subtitle="Roles, team scope, hosts" >}}
  {{< card link="secrets-access-control/" title="Secrets Access Control" subtitle="kind, share_with_team, bindings" >}}
  {{< card link="encryption-at-rest/" title="Encryption at Rest" subtitle="AES-256-GCM / SM4-GCM, envelope keys, master key" >}}
  {{< card link="environments/" title="Environments" subtitle="Staging/prod overlays for Variable & Secret defaults" >}}
  {{< card link="environment-approvals/" title="Environment Approval Gates" subtitle="Protected env Trigger ACL + append-only records" >}}
  {{< card link="ops-approval-switch/" title="Ops Approval Switch" subtitle="Two-person approval for host-config changes" >}}
  {{< card link="github-actions-sync/" title="GitHub Actions Sync" subtitle="Bind secrets/vars to repos, push to Actions" >}}
  {{< card link="admin-audit-logs/" title="Admin Audit Logs" subtitle="Mutation audit + redaction" >}}
  {{< card link="oidc-sso/" title="OIDC Single Sign-On" subtitle="Any OIDC provider, JIT, back-channel logout" >}}
  {{< card link="branding/" title="Instance Branding" subtitle="Custom logo, built-in mark default" >}}
  {{< card link="api-reference/" title="API Reference" subtitle="HTTP endpoints" >}}
{{< /cards >}}
