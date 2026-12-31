# Plugin verification library

One reusable sample per **official marketplace plugin** (`buz/*`, 30 entries) —
the minimal real usage that a self-contained runner can exercise, plus the
notes about where an external dependency stops the run. Unlike the
top-level `example/pipelines/*.yml` (feature demos), these exist to
**verify each plugin end to end** on a live manager+runner stack.

`manifest.json` is the machine-readable companion: `expect` classifies the
outcome (`pass` = should fully succeed on a self-contained box;
`boundary` = expected to fail AT the external dependency, e.g. a real
registry rejecting dummy credentials, a cluster being unreachable, an IM
webhook refusing a fake token) and `note` records what was actually
observed when the library was first run.

## Using it

Import the directory with the manager CLI (it only reads top-level files of
its `--dir`, so this subdirectory does not pollute `example/pipelines`
imports):

```sh
buz-manager pipeline import --dir example/pipelines/verify
```

The masking inputs (`${secrets.BUZ_VERIFY_*}`) require these team secrets
(create them with dummy values — none is a real credential):

| secret | value used for verification |
|---|---|
| `BUZ_VERIFY_PASSWORD` | any string (registry login is expected to fail auth) |
| `BUZ_VERIFY_WEBHOOK` | any DingTalk/Feishu/WeCom-shaped URL |
| `BUZ_VERIFY_SLACK_WEBHOOK` | any `https://hooks.slack.com/services/…` URL |
| `BUZ_VERIFY_NOTIFY_URL` | a local HTTP sink that answers 200 |
| `BUZ_VERIFY_CONFIG_URL` | a local `.tar.gz` URL (config-fetch unpacks it) |
| `BUZ_VERIFY_KUBECONFIG` | any kubeconfig-shaped text |
| `BUZ_VERIFY_OSS_AK` / `_SK` | any strings |
| `BUZ_VERIFY_S3_AK` / `_SK` / `_KEY` | any strings |
| `BUZ_VERIFY_SSH_KEY` | an ssh private key whose public half is in the runner's `authorized_keys` |

Some samples also expect a local environment (documented in `manifest.json`):
`docker` pushes to a local registry at `127.0.0.1:5500`; `docker-compose`
takes a `target` input naming a registered host; `ssh-wait` connects to
`127.0.0.1:22`; `k8s-apply` / `helm-upgrade` / `docker-login` etc. reach an
external service and are **expected** to fail at it (boundary).

## Known findings carried in the notes

- `buz/oss-download@1.0.0` — the template's run block requires `INPUT_KEY`
  ("key is required") but its declared inputs carry `object` only; the
  sample therefore cannot pass its own guard. Tracked in `manifest.json`.
- Every `verify-*` sample was executed against Buz 2.1.22 on a self-hosted
  stack; results are in `manifest.json` (`expect` + `note`).
