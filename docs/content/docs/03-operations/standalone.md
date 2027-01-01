---
title: Standalone (single image)
weight: 30
description: "First run and upgrade for buz-standalone (Manager + Runner in one container, amd64 + arm64)"
---

# Standalone image — first run & upgrade

`buz-standalone` packs **Manager + Runner** in one container. It is intended for
**dev / lab / single-VM demos** (amd64 + arm64). Production split deploy continues
to use `buz-manager` + `buz-runner` with normal `register_token` registration.

| Item | Value |
|------|--------|
| Image | `schiplat/buz-standalone` |
| Arch | **linux/amd64** + **linux/arm64** (multi-arch image) |
| Tags | `latest`, `vX.Y.Z`, `X.Y.Z`, plus `-amd64` / `-arm64` suffixes |
| Auth mode | Manager `[standalone]` on — loopback tokenless register for `standalone-runner` |
| Compose template | [`deploy/standalone/docker-compose.yml`](https://github.com/schiplat/buz/blob/master/deploy/standalone/docker-compose.yml) |

---

## How it works

```text
┌─ container (buz) ─────────────────────────────────┐
│  entrypoint.sh (BUZ_MODE=all)                     │
│    ├─ buz-manager  :8080                          │
│    └─ buz-runner  → http://127.0.0.1:8080         │
│         (no register_token; name=standalone-runner)│
└───────────────────────────────────────────────────┘
         ▲
         │ host :8080 → container :8080
```

1. Manager boots with `[standalone] enabled = true` and
   `auto_approve = ["standalone-runner"]` (creates that runner row if missing).
2. Entrypoint waits until Manager listens on `:8080`, then starts Runner.
3. Runner registers over **loopback** without a token. Non-loopback register is
   rejected (external machines cannot join this Manager as runners).

**Do not** use this image if you need remote runners or multi-host production.

---

## Prerequisites

- Linux **amd64** or **arm64** host (Docker Desktop on Intel or Apple Silicon Mac, x86_64 VM, Graviton, arm64 cloud VM, …)
- Docker (or `sudo docker`) with compose v2 recommended
- Outbound access to Docker Hub (or a pre-pulled image)
- `docker login` only if you hit Docker Hub rate limits (public image needs no login):

```bash
docker login
# or: sudo docker login …
```

---

## First run (recommended: Compose)

### 1. Create a deploy directory

```bash
sudo mkdir -p /opt/buz-standalone
sudo chown "$(id -u):$(id -g)" /opt/buz-standalone
cd /opt/buz-standalone

mkdir -p data pipelines workspace logs state
# Container runs as uid 10001 (USER buz)
sudo chown -R 10001:10001 data pipelines workspace logs state
```

### 2. Persist the JWT secret

Losing `BUZ_JWT_SECRET` makes previously stored Secrets / Host credentials
undecryptable. Generate once and keep it next to Compose:

```bash
# .env is read automatically by docker compose
cat > .env <<EOF
BUZ_JWT_SECRET=$(openssl rand -hex 32)
IMAGE_TAG=latest
EOF
chmod 600 .env
```

### 3. Write Compose file

Copy from the repo, or create `docker-compose.yml`:

```yaml
# /opt/buz-standalone/docker-compose.yml
services:
  buz:
    image: schiplat/buz-standalone:${IMAGE_TAG:-latest}
    container_name: buz
    restart: unless-stopped
    ports:
      - "${BUZ_PORT:-8080}:8080"
    environment:
      BUZ_JWT_SECRET: ${BUZ_JWT_SECRET}
      # Optional: BUZ_MODE=all|manager|runner  (default all)
    volumes:
      - ./data:/app/buz/data
      - ./pipelines:/app/buz/pipelines
      - ./workspace:/app/buz/workspace
      - ./logs:/app/buz/logs
      - ./state:/app/buz/state
```

A checked-in copy lives at `deploy/standalone/docker-compose.yml`. The existing
`./pipelines:/app/buz/pipelines` mount also supplies the default plugin index at
`./pipelines/plugins`; put plugin YAML specs there to resolve Pipeline `uses:`
references. Standalone does not need a separate mirror mount or sync service.

### 4. Pull and start

```bash
# If your user cannot talk to the daemon:
#   export DOCKER='sudo docker'
#   alias docker='sudo docker'   # or prefix each command

docker compose pull
docker compose up -d
docker compose ps
docker compose logs -f --tail=100
```

Healthy signs in logs:

- `STANDALONE DEV MODE enabled …`
- `standalone auto_approve: created authorized runner` (first boot) or `already exists`
- `standalone: Manager is accepting connections on :8080`
- `registered with Manager` / `runner registered` (Runner)

### 5. Bootstrap the admin UI

1. Open `http://<host>:8080` → redirected to **`/setup`**
2. Create the first platform admin
3. Sign in → **Runners** — `standalone-runner` should appear **online**
   (if still offline, wait a few seconds or `docker compose restart`)
4. **Pipelines** — on 2.1.15+ a fresh install already lists the **Hello Buz**
   sample; triggering it is the quickest end-to-end smoke check

You do **not** need Runners → New Runner or a `register_token` for the
built-in co-located runner.

### 6. Smoke check

```bash
curl -fsS "http://127.0.0.1:8080/health"
docker compose logs --tail=50 | grep -E 'registered|STANDALONE|ERROR' || true
```

---

## First run (plain `docker run`)

Prepare the bind-mounted directories first; the container runs as uid 10001:

```bash
mkdir -p /opt/buz-standalone/{data,pipelines,workspace,logs,state}
sudo chown -R 10001:10001 /opt/buz-standalone/{data,pipelines,workspace,logs,state}
```

```bash
export BUZ_JWT_SECRET="$(openssl rand -hex 32)"
# Save this value — required on every restart/upgrade
echo "BUZ_JWT_SECRET=${BUZ_JWT_SECRET}" >> /opt/buz-standalone/.env

docker pull schiplat/buz-standalone:latest

docker run -d --name buz --restart unless-stopped \
  -p 8080:8080 \
  -e BUZ_JWT_SECRET \
  -v /opt/buz-standalone/data:/app/buz/data \
  -v /opt/buz-standalone/pipelines:/app/buz/pipelines \
  -v /opt/buz-standalone/workspace:/app/buz/workspace \
  -v /opt/buz-standalone/logs:/app/buz/logs \
  -v /opt/buz-standalone/state:/app/buz/state \
  schiplat/buz-standalone:latest
```

Then complete `/setup` as above.

---

## Upgrade

Goal: new image, **same data volumes**, **same `BUZ_JWT_SECRET`**.

> A build that includes the v8 team-binding normalization migrates the
> database on first start (drops `owner_group`, renames `team_shared` to
> `share_with_team`, scopes names per team). Back up the data volume first;
> there is no down migration. See
> [Deployment → v8 upgrade notes](./deployment.md#upgrading-across-the-v8-team-binding-normalization).

### Compose (preferred)

```bash
cd /opt/buz-standalone

# Pin a release tag when you want a fixed version (recommended):
#   echo 'IMAGE_TAG=v1.7.3' >> .env
#   # or: IMAGE_TAG=v1.7.3 docker compose up -d

docker compose pull
docker compose up -d

docker compose ps
docker compose logs --tail=80
curl -fsS "http://127.0.0.1:8080/health"
```

Compose recreates the container when the image digest changes; named/bind
volumes under `./data` etc. are kept, including `./state` for the Runner JWT.

### Plain Docker

```bash
cd /opt/buz-standalone
set -a && source .env && set +a   # reload BUZ_JWT_SECRET

docker pull schiplat/buz-standalone:${IMAGE_TAG:-latest}

docker stop buz
docker rm buz

docker run -d --name buz --restart unless-stopped \
  -p 8080:8080 \
  -e BUZ_JWT_SECRET \
  -v /opt/buz-standalone/data:/app/buz/data \
  -v /opt/buz-standalone/pipelines:/app/buz/pipelines \
  -v /opt/buz-standalone/workspace:/app/buz/workspace \
  -v /opt/buz-standalone/logs:/app/buz/logs \
  -v /opt/buz-standalone/state:/app/buz/state \
  schiplat/buz-standalone:${IMAGE_TAG:-latest}
```

### After upgrade checklist

| Check | Command / UI |
|-------|----------------|
| Health | `curl -fsS http://127.0.0.1:8080/health` |
| Runner online | UI → Runners → `standalone-runner` |
| Secrets still decrypt | Open an existing Secret / Host — if JWT secret changed, re-enter values |
| Job history | UI → Jobs (stored under `./data`) |

### Rollback

```bash
# Compose: set IMAGE_TAG to the previous tag, then:
docker compose pull
docker compose up -d

# Or docker run with an explicit older tag, same volumes + same BUZ_JWT_SECRET
```

---

## Configuration reference

### Environment

| Variable | Required | Meaning |
|----------|----------|---------|
| `BUZ_JWT_SECRET` | **Yes** | Signs sessions; also the fallback wrapper for data keys when `BUZ_MASTER_KEY` is unset; must stay stable across upgrades |
| `BUZ_MASTER_KEY` | No | Recommended: wraps the data keys that seal secrets at rest ([Encryption at Rest](/docs/01-architecture/platform/encryption-at-rest/)); back it up with `./data` |
| `BUZ_MODE` | No | `all` (default) / `manager` / `runner` |
| `BUZ_PORT` | No | Host port in Compose example (default `8080`) |
| `IMAGE_TAG` | No | Image tag for Compose (default `latest`) |
| `BUZ_ALLOW_INSECURE_JWT` | No | Allow weak JWT for labs only — never in shared environments |

### Volumes

| Host path (example) | Container | Contents |
|---------------------|-----------|----------|
| `./data` | `/app/buz/data` | SQLite DB, encrypted secrets |
| `./pipelines` | `/app/buz/pipelines` | YAML scan dir |
| `./workspace` | `/app/buz/workspace` | Runner job workspaces |
| `./logs` | `/app/buz/logs` | Runner file logs (also check `docker logs`) |
| `./state` | `/app/buz/state` | Durable Runner JWT credential cache |

Bind mounts must be writable by **uid 10001** (`chown -R 10001:10001 …`).

### Image defaults (inside the image)

- Manager: `deploy/conf/manager.standalone.toml` → `/app/buz/conf/manager.toml`
  - `[standalone] enabled = true`
  - `auto_approve = ["standalone-runner"]`
- Runner: `deploy/conf/runner.standalone.toml` → `/app/buz/conf/runner.toml`
  - `name = "standalone-runner"`
  - `manager_url = "http://127.0.0.1:8080"`
  - `standalone = true`
  - `register_token = ""` (tokenless loopback register)

Config key reference: [Configuration — Standalone mode](/docs/03-operations/configuration/#standalone-mode).

To override configs, bind-mount your own files over those paths (advanced).

---

## Troubleshooting

**Runner restart loop / not online**

```bash
docker compose logs --tail=100
# Expect loopback register; should NOT see "Cannot reach Buz Manager"
# Should NOT see "register_token is required"
```

Restart once after Manager finished migrations:

```bash
docker compose restart
```

**`refusing to start: auth.jwt_secret is missing`**

`BUZ_JWT_SECRET` was not passed into the container. Fix `.env` / `-e` and recreate.

**`the configured master_key cannot unwrap data key 'dk_…'`**

`BUZ_MASTER_KEY` (or `[crypto] master_key`) changed or was lost. Restore the
master key the database's data keys were wrapped with — without it every
stored secret is unrecoverable (see
[Encryption at Rest](/docs/01-architecture/platform/encryption-at-rest/)).

**Secrets garbage after upgrade**

Pre-envelope data — values stored before the `buzenc:v2:` format. The
dashboard shows a banner and the Encryption page lists the affected surfaces;
convert them once with `scripts/legacy/migrate-crypto-v2.py` (see
[Encryption at Rest → Legacy data](/docs/01-architecture/platform/encryption-at-rest/#legacy-data-pre-envelope)).
Without a `[crypto] master_key`, the old data is also tied to the old
`BUZ_JWT_SECRET`; restore that secret from backup `.env` for the migration,
then set a master key.

**Pull TLS timeout to Docker Hub**

```bash
# Retry later, or use a machine that already has the image:
docker images | grep buz-standalone
# Compose still needs the tag present locally if pull fails
```

**Need a second / remote Runner**

Standalone Manager **rejects non-loopback** registration. Use the normal
two-image deploy (`buz-manager` + `buz-runner`) instead — see
[Deployment](/docs/03-operations/deployment/).

**Host sleep → runner shows offline**

When the physical host (or hypervisor) suspends, the whole VM — and the
standalone container inside it — freezes. The runner stops heartbeating, so the
Manager marks it `offline` after `heartbeat_timeout_seconds` (default 90s).

Recovery (manual, no code change needed):

1. Wake the host. The container's processes are still alive (suspend ≠ kill),
   so the runner resumes heartbeating and flips back to `online` on its own
   within ~30s. **Wait ~60s first — no action needed.**
2. If it stays offline after ~60s, the container was stopped (the host was
   powered off/rebooted, not suspended). Bring it back manually:

```bash
ssh <vm>
cd /opt/buz-standalone        # your deploy dir
docker compose ps             # confirm state: running vs exited
docker compose up -d          # or: docker compose restart buz
docker compose logs --tail=50 | grep -E 'registered|ERROR'
```

The Runners page should show `online` again within a few seconds.

**Wrong architecture**

Image is published multi-arch (linux/amd64 + linux/arm64); `docker pull` picks
the matching platform automatically.

---

## Security notes (dev-only)

- `[standalone]` is for **same-container / loopback** pairing only.
- Publishing `:8080` on a public IP exposes the Manager UI — protect with VPN,
  firewall, or reverse-proxy auth.
- Do not enable Manager standalone mode on a production multi-runner control plane.
