---
title: Pipeline Parameter Scopes
weight: 30
description: "Pipeline YAML parameters only — top level / step / config block / template / runtime env, with each key's scope stated explicitly. Config-file (TOML) parameters live in Operations."
aliases:
  - /docs/01-architecture/authoring/pipeline-parameter-scopes/
---

# Pipeline Parameter Scopes

This page covers **pipeline authoring** parameters only — everything written in pipeline YAML or injected at step runtime. Four nested scopes:

```text
1. Pipeline       top-level YAML                → effect: one pipeline
2. Step           steps[] of a pipeline         → effect: one step
3. config block   steps[].config                → effect: one step's app-config files
4. Runtime env    BUZ_* / INPUT_*               → effect: injected per step
```

Every key is stated as three facts: **where it is declared** → **what it takes effect on** → **status**.

> The configuration **files** (`manager.toml` / `runner.toml`) are a different scope family — see [Config File Scopes](/docs/03-operations/config-file-scopes/).

## 1. Pipeline — top-level YAML

Scope: **one pipeline, all its steps**.

| Key | Takes effect on | Status |
|---|---|---|
| `name` / `description` / `team` | Identity; `team` scopes secrets and hosts | current |
| `on.manual` | Trigger dialog → `INPUT_*` | current |
| `on.webhook` (`secret:`) | HMAC-verified webhook trigger | current |
| `on.git` / `on.cron` | VCS / schedule triggers | current |
| `secrets` | Team-secret allowlist for this pipeline | current |
| `notify` | Channels; default events `success`, `failure` | current |

## 2. Step — `steps[]`

Scope: **one step**. `engine:` selects the executor; engine-specific keys are rejected elsewhere.

### 2.1 All engines

| Key | Takes effect on | Status |
|---|---|---|
| `name` | Display / logs | current |
| `run` | The script | current |
| `dir` (alias `work_dir`) | Working directory: runner host (shell) / container (docker) / remote (ssh) | current |
| `env` | Step process env; values may use `${secrets.X}` / `${vars.X}` | current |
| `timeout` | This step only | current |
| `continue-on-error` | Whether failure stops the pipeline | current |
| `secrets` | Narrows the pipeline allowlist for this step | current |
| `uses` + `with` | Template reference → §2.4 | current |
| `config` | App-config files → §3 | current |

### 2.2 `engine: docker` only

| Key | Takes effect on | Status |
|---|---|---|
| `image` | Container image | current |
| `volumes` / `privileged` | Mounts / DinD | current |

### 2.3 `engine: ssh` only

| Key | Takes effect on | Status |
|---|---|---|
| `host` | Manager-resolved target list | current |
| `host_labels` | Target hosts by label | current |
| `hosts_strategy` | `chain` (default) / `parallel` fan-out | current |

### 2.4 Template steps (`uses:`) — who owns which key

| Owner | Keys | Takes effect on |
|---|---|---|
| **Template spec** | `run`, `image`, typed `inputs`, default `engine` | every call site of that template version |
| **Call site `engine:` override** | template-declared `engines` list (e.g. `[shell, ssh]`); incompatible override fails at claim time | this step only |
| **Call site** (kept through expansion) | `name`, `env`, `timeout`, `continue-on-error`, `secrets`, `host*`, `dir`, `volumes`, `privileged` | this step only |
| **`with`** | → `INPUT_<UPPER_SNAKE>` step env; validated against declared inputs | this step only |

## 3. App-config files — `buz/config-fetch` + `buz/env-render`

Scope: **the steps that run the plugins**. There is no longer a step-level
`config:` block (removed in v2.1.4). A fetch step places files in the
workspace; a render step (`buz/env-render@1.1.1`) rewrites env files in place.

| What | Declared in | Takes effect on | Notes |
|---|---|---|---|
| `dest` | `buz/config-fetch` `with:` | unpack target in the workspace | relative to the step's working dir |
| `dest_dir` / `template` / `output` | `buz/env-render` `with:` | rendered file path | `template`/`output` are relative to `dest_dir` |
| `values_prefix` | `buz/env-render` `with:` | which env vars carry values | default `BUZV_`; template keeps `${secrets.X}` |
| `mode` | `buz/env-render` `with:` | output file mode | `0600` default |
| `on_missing` | `buz/env-render` `with:` | missing-reference policy | `fail` (default) / `warn` / `blank` |
| `backup_keep` | `buz/env-render` `with:` | rotated backups (`output.bak.1` = newest) | default 3, `0` disables |

Rules: render maps secrets through the call site's `env:` (masked channel); the
plugin's `with:` never carries raw secret values. Both plugins run on the
engines their spec declares (`shell` in the job workspace, `ssh` into an
absolute directory per target host). Migration:
[Migrating from the kernel `config:` block](./migration-config-block.md).

## 4. Runtime environment — `BUZ_*` / `INPUT_*`

Scope: **injected per step**, read-only for the author. Declared by the Runner (never by the user).

| Var | Injected when | Visible in | Status |
|---|---|---|---|
| `BUZ_JOB_URL` + job metadata | every step | all engines; notify deep links | current |
| `DOCKER_CONFIG` | Runner-injected (`per_job` isolation) | job-scoped Docker CLI config dir — do not set manually | current |
| `INPUT_*` | `with:` values and manual-trigger inputs | masked when the template input declares `masking: true` | current |


## A complete example

One pipeline touching every scope in this page:

```yaml
# ── Scope 1: pipeline top level ──────────────────────────────────────
name: app-deploy
description: Build, push, and deploy the app
team: default

on:
  manual:
    inputs:
      image_tag:
        description: Image tag to build
        required: true
        default: "1.0.0"
        type: string
        pattern: "^[A-Za-z0-9._-]+$"

secrets:                          # team-secret allowlist for this pipeline
  - REGISTRY_PASSWORD
  - CONFIG_BUNDLE_URL
  - FEISHU_WEBHOOK

notify:
  - type: feishu
    webhook: ${secrets.FEISHU_WEBHOOK}
    # on: [success, failure]      # default

steps:
  # ── Scope 2.4: template step — credentials via with, masked ────────
  - name: Registry login
    uses: buz/docker-login@1.0.0
    with:
      registry: registry.example.com
      username: deploy
      password: ${secrets.REGISTRY_PASSWORD}

  # ── Scope 2.1: shell step — reuses the login above via DOCKER_CONFIG
  - name: Build and push
    engine: shell
    dir: app                      # relative → inside the job workspace
    run: |
      docker build -t "registry.example.com/app:${INPUT_IMAGE_TAG}" .
      docker push "registry.example.com/app:${INPUT_IMAGE_TAG}"

  # ── Scope 2.4 + 3: delivery (template) then render (env-render) ────
  - name: Fetch config bundle
    uses: buz/config-fetch@1.1.0
    with:
      url: ${secrets.CONFIG_BUNDLE_URL}   # presigned OSS / S3 / MinIO / R2 URL
      dest: config

  - name: Render env
    uses: buz/env-render@1.1.1
    env:
      BUZV_APP_SECRET: ${secrets.APP_SECRET}
    with:
      dest_dir: config
      template: app.env.example
      output: app.env
      mode: "0600"
      on_missing: fail
    run: |
      set -a
      . config/app.env          # Scope 4: rendered by the previous line's step
      set +a
      ./deploy.sh

  # ── Scope 2.3: ssh step — host resolved from Infrastructure → Hosts ─
  - name: Restart service on target
    engine: ssh
    host: web-01
    dir: /opt/app
    run: docker compose up -d
```

What crosses scopes here: `${secrets.*}` are pipeline-scope references resolved at claim time; `INPUT_IMAGE_TAG` is a manual-trigger input (scope 1) surfaced as step env (scope 4); the login step's credentials live in the Runner's job-scoped `DOCKER_CONFIG` (a Runner-machine setting — see [Config File Scopes](/docs/03-operations/config-file-scopes/)) and are consumed by the later shell step; the render step (scope 3) maps `APP_SECRET` through its own `env:` and writes `config/app.env`, which the deploy step sources from the workspace.

## Deprecations at a glance

| Item | Scope today | Replacement | Plan |
|---|---|---|---|
| `registry_secret` step field, `BUZ_REGISTRY_*` ssh env | removed (v3) | `buz/docker-login` / `buz/docker-logout` plugin steps | done |
| `config.source` / `config.key_path` (OSS delivery) | removed (v3) | `buz/config-fetch` plugin step | done |
| Nested `config:` block (`dest` / `render[]`), `$BUZ_CONFIG_DIR`, `$BUZ_ENV_CHANGED*` | removed (v2.1.4) | `buz/env-render@1.1.1` plugin step | done |
| `registry` / `aliyun_oss_auth` secret kinds | stored rows behave as `generic` | plain `generic` secrets | done |

Registry auth (step `registry_secret` and the `BUZ_REGISTRY_*` ssh env) was
**removed in v3** — use the `buz/docker-login` plugin template (Runner host) or
an inline `engine: ssh` login step (target hosts).
