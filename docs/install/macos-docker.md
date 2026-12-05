# BESS Management Dashboard on macOS

There is no native macOS release binary. Run the Linux image with Docker Desktop, OrbStack or Colima. Apple Silicon uses `linux/arm64` and Intel Macs use `linux/amd64`. Docker selects the matching image.

## Start the dashboard

Install and start a runtime with Docker Compose v2.24 or newer. Confirm Docker is connected with `docker info` and `docker compose version`. [Docker Desktop](https://docs.docker.com/desktop/setup/install/mac-install/), [OrbStack](https://docs.orbstack.dev/quick-start), [Colima](https://github.com/abiosoft/colima/blob/main/docs/INSTALL.md).

From a source checkout, run `docker compose up -d --build dashboard`. To use a published release, copy [docker-compose.yml](../../docker-compose.yml) into a deployment directory and run the following there.

```sh
mkdir -p config
export BESS_IMAGE=ghcr.io/rand12345/bess-dashboard:0.1.0
docker compose pull dashboard
docker compose up -d dashboard
docker compose ps
```

Open <http://127.0.0.1:8080>. An empty `config/` starts demo mode. See [Docker configuration and permissions](docker.md#configuration) before running `docker compose run --rm dashboard init`. Put environment values in `.env` beside the Compose file and apply them with `docker compose up -d --force-recreate dashboard`.

## Connecting to devices and Ollama

The containers run inside a Linux VM. For Modbus TCP, use a numeric LAN address reachable from
that VM. The driver parses the address as a socket address. MQTT accepts a hostname resolvable
from the VM. [Modbus TCP driver](../../backend/src/adapters/modbus.rs),
[MQTT driver](../../backend/src/adapters/mqtt.rs).

On macOS, Ollama in the Compose `ollama` profile runs inside the Linux VM without access to the Mac GPU. For GPU acceleration, run Ollama natively on the Mac, or use an OpenAI-compatible server reachable from the container. For native Ollama, set the following keys in `config/config.toml` and replace the model ID with a model available on your server. [Ollama GPU support](https://docs.ollama.com/faq#how-can-i-use-ollama-with-docker).

```toml
[narrative]
enabled = true
provider = "ollama"
url = "http://host.docker.internal:11434"
model = "gemma3"
```

Allow the container to reach the server’s listening address. For an OpenAI-compatible server listening on the Mac at port 11434, use the same URL, set `provider = "openai_compatible"`, and use the server’s model ID. Adjust the URL to match your deployment. See the [LLM provider guide](../plugins/llm-provider.md).

## Back up and restore SQLite

Compose keeps `/data` in the `bess-data` named volume. **Never open the live database from the macOS host or put it on a network or shared folder.** WAL shared-memory locking can fail across the Docker Desktop VM file-sharing boundary and corrupt a bind-mounted database.

```sh
docker compose exec dashboard bess-dashboard backup --to /data/backup.db
docker compose cp dashboard:/data/backup.db ./
```

For another backup at the same destination, pass `--force`. To restore, stop the dashboard, copy the snapshot into the named volume, and start the dashboard again. Use the [Docker restore commands](docker.md#restore-sqlite). Back up `config/` and `.env` separately. Reuse the same Docker context and Compose project for upgrades to retain the data volume.
