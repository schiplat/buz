---
title: "Migrating from the kernel `config:` block"
weight: 110
description: "The kernel config: block was removed — render env files with the buz/env-render plugin"
aliases:
  - /docs/01-architecture/authoring/env-render/
  - /docs/01-architecture/authoring/config-block/
---

The kernel `config:` block was **removed** — a pipeline that still carries
one fails to save with a message pointing here. Render env files with the
[`buz/env-render`](https://plugins.buz.schiplat.com) plugin step.

Pin **`@1.1.1`**. `1.0.0` (a `values:` map input) and `1.1.0` (needs bash 4,
and its `on_missing` never fires) are both marked deprecated in the registry
index.

The render input is the plugin's own environment: map each secret the
template references through the call site's `env:`, and tell the plugin which
prefix to read with `values_prefix` (default `BUZV_`). Secret values therefore
travel the standard masked env channel and are declared where they are used:

```yaml
- name: Render env
  uses: buz/env-render@1.1.1
  engine: ssh
  host: $deploy_host
  env:
    BUZV_POSTGRES_PASSWORD: ${secrets.POSTGRES_PASSWORD}
  with:
    dest_dir: /opt/app
    template: env.example
    output: .env
    mode: "0600"
    on_missing: fail
    values_prefix: BUZV_
```

`values_prefix` is optional when the default `BUZV_` prefix is used. Template
files keep the `${secrets.NAME}` syntax — the plugin substitutes from the
mapped environment, so published config bundles stay valid.

`buz-manager scan-deprecated` lists pipelines still using the removed block.
Syntax details: [Secrets & Variables](./secrets-variables.md).
