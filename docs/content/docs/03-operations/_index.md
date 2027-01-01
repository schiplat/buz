---
title: Operations
weight: 4
description: "Configuration, deployment, and operations guides"
---

{{< cards >}}
  {{< card link="configuration/" title="Configuration" subtitle="manager.toml / runner.toml" >}}
  {{< card link="config-file-scopes/" title="Config File Scopes" subtitle="manager.toml / runner.toml parameter scopes" >}}
  {{< card link="deployment/" title="Deployment" subtitle="Install Manager and Runner" >}}
  {{< card link="standalone/" title="Standalone" subtitle="Single-image first run & upgrade (arm64)" >}}
  {{< card link="sandbox-host/" title="Sandbox Host Installation" subtitle="Optional sandboxd tiers: prerequisites, enrollment, doctor" >}}
  {{< card link="tls/" title="HTTPS" subtitle="Manager TLS, Runner client, reverse proxy, commands" >}}
  {{< card link="key-rotation/" title="Key Rotation" subtitle="Data keys, JWT secret, master key" >}}
  {{< card link="storage-cluster/" title="Storage & Cluster Mode" subtitle="SQLite vs Postgres, migration runbook" >}}
  {{< card link="cli-reference/" title="CLI Reference" subtitle="Operator subcommands" >}}
  {{< card link="runner-restart/" title="Runner Restart" subtitle="Remotely restart a Runner from the UI" >}}
  {{< card link="runner-reprobe/" title="Runner Capability Re-probe" subtitle="On-demand sandbox capability re-probe and its lifecycle" >}}
  {{< card link="shell-completions/" title="Shell Completions" subtitle="Tab completion for the Buz CLIs" >}}
{{< /cards >}}

Local first run: [Quick Start](/docs/00-quick-start/). Production detail: [Deployment](/docs/03-operations/deployment/).

Runner strategy (concurrency, engines, cleanup) is configured in the UI — see [Runner Policy](/docs/01-architecture/execution/runner-policy/).

First admin is created at **`/setup`** on a fresh database (not from config).
