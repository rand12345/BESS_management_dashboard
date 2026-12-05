# Docker on Linux

Install Docker Engine and Docker Compose v2.24 or newer. From a source checkout, run `docker compose up -d --build dashboard` to build and start the image. For a published release, copy [docker-compose.yml](../../docker-compose.yml) into a deployment directory and set `BESS_IMAGE` to the release tag. The registry selects the `linux/amd64` or `linux/arm64` image for your host.

```sh
mkdir -p config
sudo chown 65532:65532 config
export BESS_IMAGE=ghcr.io/rand12345/bess-dashboard:0.1.0
docker compose pull dashboard
docker compose up -d dashboard
docker compose ps
```

Open <http://127.0.0.1:8080>. The dashboard starts in demo mode when `config/config.toml` is absent. The container runs as UID and GID 65532 by default. Grant that account access to the `config/` bind mount before using `init` or editing settings through the UI. If you override `BESS_UID` or `BESS_GID`, grant the resulting account write access to both the config bind mount and the named data volume.

## Configuration

```sh
docker compose run --rm dashboard init
docker compose run --rm dashboard check-config
docker compose up -d --force-recreate dashboard
```

Edit `config/config.toml` and put values for environment references in a private `.env` beside the Compose file. Recreate the dashboard with `docker compose up -d --force-recreate dashboard` after changes to `.env`. For Modbus TCP and MQTT, set the host to the LAN address or DNS name reachable from the container.

Use `docker compose --profile influx up -d` to also start InfluxDB 1.8.10. Set `backend = "influx"`, `url = "http://influx:8086"` and `db = "bess"` in `[history]` to use it. Use `docker compose --profile ollama up -d` to also start Ollama, then use `http://ollama:11434` as the `[narrative] url`. The bundled Ollama profile uses CPU by default. These optional services have separate named volumes.

## Network access

The dashboard listens on `0.0.0.0` inside its container so Docker can forward traffic. Compose publishes to `127.0.0.1` on the host by default. The open-access banner still appears in open auth mode because the dashboard can see the container bind address only.

Before publishing the port to a LAN, set `[auth] mode = "network"` in `config/config.toml`, configure authorized peers or trusted identity proxy access, and deploy a TLS reverse proxy for untrusted networks. Restrict `admin_cidrs` to peers that should have full admin access. See the [auth configuration](../configuration.md#sidecar-files) for peer and proxy rules.

## Back up SQLite

The named volume `bess-data` stores `/data`. Keep configuration and `.env` in a separate private backup. **Never open the live SQLite database from the host or put it on a network or shared folder.** SQLite WAL requires compatible file locking and shared memory, which fail across the Docker Desktop VM file-sharing boundary. Move an existing bind-mounted database only after shutting down its previous container, or take an online backup from the previous deployment before switching volumes.

```sh
docker compose exec dashboard bess-dashboard backup --to /data/backup.db
docker compose cp dashboard:/data/backup.db ./
```

This takes a consistent snapshot while the server is running. Use a new destination for each snapshot, or add `--force` to replace the previous container-side backup. This command applies to SQLite history.

## Restore SQLite

Run these commands from the same Compose project directory with `backup.db` present. Stop all dashboard processes using this volume. The commands restore the default `/data/history.db`. For a custom `[history] path`, substitute that path and its three SQLite sidecar names in the copy command. The temporary container writes as the dashboard’s UID and GID.

```sh
docker compose stop dashboard
docker run --rm -i --volumes-from "$(docker compose ps -aq dashboard)" \
  --user "${BESS_UID:-65532}:${BESS_GID:-65532}" busybox:1.37.0 sh -ec '
    staged=$(mktemp /data/.restore.XXXXXX)
    trap '\''rm -f "$staged"'\'' EXIT
    cat > "$staged"
    test -s "$staged"
    rm -f /data/history.db-wal /data/history.db-shm /data/history.db-journal
    mv -f "$staged" /data/history.db
  ' < ./backup.db
docker compose start dashboard
```

Start the dashboard only after the copy succeeds. Restarting a container preserves the named volume. Removing it deletes the stored history.

## Health and upgrades

```sh
docker compose exec dashboard bess-dashboard healthcheck
docker compose pull dashboard
docker compose up -d dashboard
```

Set `BESS_IMAGE` to the new release tag before pulling. Reuse the same Compose project to retain the named volume.
