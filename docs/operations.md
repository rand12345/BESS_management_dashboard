# Configuration and access for operators

Use this guide to find the configuration, choose an editor and confirm your access. The
[configuration reference](configuration.md) lists TOML keys and defaults. The
[upgrade guide](upgrading.md) covers preserving existing data when replacing the build.

## Where the files live

Use `bess-dashboard paths` with the same working directory and path overrides as the
running process. `users.toml` and `site-secrets.toml` live beside the selected main TOML.
Relative SQLite and provider state paths use the data directory, with an
[exception for legacy state paths](upgrading.md#legacy-configuration).

| Installation | Config and data | Environment and diagnostics |
| --- | --- | --- |
| Docker Compose | Edit the host's `./config/config.toml` and `./config/users.toml`. The bind mount is `/config` in the container. The `bess-data` named volume is mounted at `/data`. The service UID and GID default to 65532. Give that account write access to the config directory for UI/API edits and to the volume for data. | Put values in a private `.env` beside `docker-compose.yml`. Compose passes it through `env_file`. After changes to `.env`, recreate the container with `docker compose up -d --force-recreate dashboard`. Read `docker compose logs dashboard`. |
| Linux systemd installer | Binary `/usr/local/bin/bess-dashboard`, service `bess-dashboard.service`, config `/etc/bess-dashboard/config.toml`, data and working directory `/var/lib/bess-dashboard`. The service runs as `bess:bess`. Preserve its access when editing or restoring files. | Put values in `/etc/bess-dashboard/.env`, the unit's optional `EnvironmentFile`. Apply changes with `sudo systemctl restart bess-dashboard`. Read `journalctl -u bess-dashboard`. |
| Windows service installer | Binary `%ProgramFiles%\bess-dashboard\bess-dashboard.exe`. Config `%ProgramData%\bess-dashboard\config.toml`, with data and sidecars in that same directory. Service name `bess-dashboard`, account `NT AUTHORITY\LocalService`. Preserve the installer-managed directory permissions. | Provide values in the Windows service process environment. The installer does not configure them for you. A variable set in your current PowerShell session is available to a CLI command launched from it. The installer does not load a `.env` file into the service. Apply new service values by restarting with `Restart-Service bess-dashboard` in elevated PowerShell. The application writes diagnostics to stderr. For startup diagnostics, stop the service and capture stderr from a foreground run with the same paths and environment. |
| Native per-user or plain binary | Run `bess-dashboard paths` under the launching account. A working-directory `config.toml` can override OS defaults. The Linux `--user` installer puts the binary in `~/.local/bin`, with config under `${XDG_CONFIG_HOME:-$HOME/.config}/bess-dashboard` and data under `${XDG_DATA_HOME:-$HOME/.local/share}/bess-dashboard`. | Set values in the launching shell or process manager and restart with that environment. A standalone run does not load `.env` by itself. Capture stderr for diagnostics. |

[Compose file](../docker-compose.yml), [Linux installer](../packaging/linux/install.sh),
[systemd unit](../packaging/linux/bess-dashboard.service), [Windows installer](../packaging/windows/install.ps1)

For Windows service-scoped values, edit the `Environment` multi-string (`REG_MULTI_SZ`)
value under `HKLM\SYSTEM\CurrentControlSet\Services\bess-dashboard` as an administrator.
Keep existing entries and add one `NAME=value` string per variable. Restart the service.

Use `docker compose exec dashboard bess-dashboard paths` to check the container paths. The
image has a direct executable entrypoint, so you can also use
`docker compose run --rm --no-deps dashboard check-config` to validate a mounted config.
Use `docker compose cp` for files in the volume, for example
`docker compose cp dashboard:/data/history-before-upgrade.db ./backup/` after making the
SQLite snapshot. Edit the config bind mount directly on the host. [Docker backup procedure](install/docker.md#back-up-sqlite)

## What to edit and when it takes effect

The service reads the main TOML and auth sidecar at startup. It has no file watcher. Use a
restart to apply manual file edits, including sections that are also editable through the UI.
A live API save can rewrite its TOML from the in-memory settings, so coordinate file edits
with UI users. The supervisor reconciles the affected telemetry and provider poll tasks after
API changes. Process-wide adapters and listener settings are built at startup.
[Startup](../backend/src/main.rs), [supervisor](../backend/src/app/mod.rs)

| Surface | File or API | Edited by | Role needed | Applies on |
| --- | --- | --- | --- | --- |
| Sites, names, metadata and inverters | Main TOML `[[site]]` / `[[inverter]]`, plant and source routes below | File or Admin UI/API | Filesystem operator or dashboard admin | Restart for file edits. API updates live and reconciles poll tasks. |
| Battery sources, orphan devices and legacy peripherals | Main TOML `[[battery]]`, inverter rows without a site, and `[[peripheral]]` | File. Plant creation API also accepts inverter and battery entries. | Filesystem operator or admin for plant creation | Restart for file edits. Plant creation applies live. |
| Model maps for Modbus registers or MQTT topics | Main TOML `[models]`, model API | File or Admin UI/API | Filesystem operator or admin | Restart for file edits. API saves restart poll tasks that use a changed map. |
| Energy integrations and policy | Main TOML `[[site.energy_provider]]`, `[site.octopus]` or `[site.vpp]`. Octopus and VPP edit routes below. | File, Octopus tab, Admin VPP UI or API | Filesystem operator, scoped owner/admin for Octopus, admin for VPP writes | Restart for file edits. API changes apply live. |
| Site tariff | Main TOML `[site.tariff]` | File | Filesystem operator | Restart |
| BMS alert thresholds, site alert rules and automation notifications | Main TOML `[alerts]`, site `alert_rules`, and `[notify]`. Alert-rules API and editor below. | File or Admin UI/API for site rules | Filesystem operator or admin for rule writes | Restart for file edits. Rule saves persist live. The UI's configured rule channels have no delivery implementation. |
| History and reporting | Main TOML `[history]` and `[narrative]` | File. CLI can back up SQLite. | Filesystem operator | Restart for backend, path, retention or narrator changes |
| Server | Main TOML `[server]` and process overrides | File, environment or CLI flags | Filesystem or service operator | Restart for bind, polling defaults or external UI directory |
| Access mode, CIDRs and Cloudflare settings | Main TOML or `users.toml` for `[auth]` and `[cf_access]`. Main tables take precedence. | File | Filesystem operator | Restart |
| User emails, roles and sites | `users.toml` `[[users]]` or `PUT /api/admin/users` | File or Admin UI/API | Filesystem operator or admin | Restart for file edits. API replaces the live user set for new requests. Reconnect existing clients to apply scope changes. |
| Octopus key stored by the app | Backend-owned `site-secrets.toml` | Octopus tab or API | Scoped owner or admin | Live. The affected provider tasks reload. |
| Environment and secret references | Service environment and `${VAR}` values in supported TOML fields | File, shell or service settings | Filesystem or service operator | Restart. Recreate the Compose container if its environment changed. |
| Provider state, including scheduler receipts and the money breaker | Configured `state_path`, default `octopus-state.json`. Breaker reset route below. | Runtime. Reset the breaker via UI/API. | Admin for UI reset. Scoped owner or admin for API reset. | Live reset persists to state. Restore a state backup only with the dashboard stopped. |

Use the exact `${VAR}` form in fields that support environment references. The CLI scans active
TOML strings for missing references, and supported fields resolve whole-string references at
runtime. For an Octopus key saved in the app, the stored key takes precedence over the TOML
credential. **Never hand-edit automation state.** To re-arm a money breaker, resolve the cause,
review the scheduler groups and use the reset action. Deleting the state file erases booking
and scheduler ownership evidence. [Environment variables](configuration.md#environment-variables),
[Octopus credentials](configuration.md#sidecar-files)

## UI and API edits

For site-scoped APIs below, **owner** means a `site_owner` with access to that plant. A
`read_only` user cannot write. The Admin screen is available at `/?view=admin` to
administrators. API paths below use `site-a` and `inverter-a` as example IDs.

| Edit | UI | API | Write access and effect |
| --- | --- | --- | --- |
| Add, rename or delete a plant | Admin → Plants → Add plant, Edit or Delete | `POST /api/plants`, `POST /api/plants/site-a`, `DELETE /api/plants/site-a` | Admin. Persists topology or metadata in the main TOML. Deleting stops the site's poll tasks. |
| Inverter source | Admin → Inverter sources → Edit source | `GET` / `PUT /api/inverters/inverter-a/source` | Admin for both. Writes the source to the main TOML and reconciles the poll task. |
| Model map | Admin → Device models | `GET /api/models`, `PUT` / `DELETE /api/models/example-model` | Admin for all. Writes model maps to the main TOML. |
| Alert rules | Admin → Alert options → Alerts | `GET` / `PUT /api/plants/site-a/alert-rules` | Owner or admin can read the rule list. Admin can replace the list in the main TOML. |
| VPP mapping | Admin → FoxESS Cloud + Axle VPP → VPP | `GET` / `PUT /api/plants/site-a/vpp` | Scoped readers can view redacted settings. Admin can write the site VPP settings to the main TOML. |
| Octopus policy | Site → Octopus → Auto-booking or Live inverter control | `PUT /api/plants/site-a/octopus/policy` | Owner or admin. Writes both `auto_join` and `dry_run` to the main TOML. |
| Octopus settings | Site → Octopus. Edit account number, supply point, test events or polling interval. | `GET /api/plants/site-a/octopus/integration`, `PUT /api/plants/site-a/octopus/settings` | Scoped readers can view integration status. Owner or admin can save `account_number`, `supply_point`, `include_dev_events` or `poll_ms` in the main TOML. |
| Octopus key | Site → Octopus. Edit the key or select the server key. | `PUT` / `DELETE /api/plants/site-a/octopus/api-key` | Owner or admin. Stores or removes the override in `site-secrets.toml`. The server key is the configured TOML credential or reference. |
| Octopus integration | Site → Octopus → Connect Octopus or Disconnect | `POST` / `DELETE /api/plants/site-a/octopus` | Owner or admin. Adds or removes the Octopus configuration in the main TOML and sets or clears its stored key. Connect validates the key and starts with `dry_run = true` and `auto_join = false`. |
| FoxESS scheduler groups and flag | Site → Automation → Mode scheduler, Add group or edit/delete a group | `GET /api/plants/site-a/foxess-settings`, `POST /api/plants/site-a/foxess-scheduler/flag`, `PUT` / `DELETE /api/plants/site-a/foxess-scheduler/groups` | Scoped readers can view settings. Owner or admin can write the supported inverter's remote scheduler, subject to interlocks. These are manual live actions even if unattended automation is in dry run. |
| Money-breaker reset | Site → Automation → Money protection → Reset breaker when tripped | `POST /api/plants/site-a/money-breaker/reset` | Admin button in the UI. Owner or admin via API. Clears the persisted trip for that site. |
| Users and sign-ins | Admin → Users & access or Sign-ins | `GET` / `PUT /api/admin/users`, `GET /api/admin/sign-ins` | Admin only. User saves rewrite `users.toml`, including the effective auth and Access settings if present. The editor changes the user list. Sign-ins is a read-only view backed by the active history store. |

The Admin user editor can add, edit and remove access rows. It accepts `site_owner` and
`read_only`. To change the CIDRs, proxy trust, team domain or audience, use the file and
restart. In network mode, setting both `account_id` and `app_id` in `[cf_access]` and providing
`CF_API_EMAIL` and `CF_API_KEY` enables optional Cloudflare allow-list synchronization on a
user save. Check the sync result separately from the local save. For a direct file edit,
maintain the Cloudflare allow policy separately. [Admin handlers](../backend/src/adapters/admin.rs),
[REST operations](api/openapi.yaml)

## How to get access

### Open mode and SSH

The default `open` mode grants admin access to every reachable client. The native listener
defaults to `127.0.0.1:8080`, and the supplied Compose file publishes to host loopback. Keep
the listener private in open mode. Exposing it grants clients access to configuration and
live inverter controls. A configuration-free demo reports open access but blocks writes.

For headless administration of a native open-mode instance bound to server loopback, use a
local SSH forward and open <http://127.0.0.1:8080> on your workstation.

```sh
ssh -L 8080:127.0.0.1:8080 server.example.com
```

For network-mode admin, use a direct IPv4 VPN, tailnet or LAN connection from an address
included in `admin_cidrs`, and bind the dashboard to an address reachable from that network.
A standard SSH forward to server loopback arrives as a loopback peer and cannot grant
network-mode admin access.

### Network mode and Cloudflare Access

Set `[auth] mode = "network"` and set `admin_cidrs` to the trusted **TCP peer** IPv4 ranges.
For example, `["192.0.2.5/32", "198.51.100.0/24"]` illustrates one VPN peer and an
administrative LAN subnet. Substitute your actual addresses. Every peer in those ranges has
fleet-wide admin access. Other non-loopback peers have anonymous fleet-wide read-only access.
Loopback is classified separately and cannot match an admin CIDR. With loopback proxy trust
enabled, an unauthenticated loopback request has an empty site scope. With trust disabled,
loopback receives anonymous fleet-wide read-only access. Limit reachability when you need
to keep fleet data private. [Ingress classifier and auth policy](../backend/src/adapters/auth.rs),
[HTTP middleware](../backend/src/adapters/ws_api.rs)

For named owners and viewers, run a trusted Cloudflare Access reverse proxy that reaches
the dashboard from loopback, and restrict direct access to the origin. Set
`trust_loopback_proxy = true` in the effective `[auth]` table. Define `[cf_access]` with the
team hostname and application audience and leave `trust_unverified_headers` off. For a
public hostname such as `dashboard.example.com`, add it to `BESS_ALLOWED_HOSTS` if the proxy
passes it as the HTTP Host header. Add each person's email to the Cloudflare Access allow
policy and to `users.toml` using the structure below.

```toml
[cf_access]
team_domain = "team.example.com"
aud = "example-audience"

[[users]]
email = "owner@example.com"
role = "site_owner"
sites = ["site-a"]

[[users]]
email = "viewer@example.com"
role = "read_only"
sites = ["site-a"]
```

Use the actual Cloudflare-issued team hostname and audience in deployment. The middleware
checks `Cf-Access-Jwt-Assertion` on trusted loopback and uses a case-insensitive email match.
`sites = ["*"]` grants access to all sites at the user's role. An identity row cannot grant
admin. A missing or rejected identity on the trusted proxy path has no site access.
[Cloudflare verifier](../backend/src/adapters/cf_access.rs), [user configuration](configuration.md#sidecar-files)

### Docker networking

Inside the container, the default listener is `0.0.0.0:8080`. A request to the published
host loopback port can reach the container from a Docker bridge or forwarding address, as
with Docker Desktop. On other setups, such as Linux forwarding that preserves the source
address, the peer can be the client. The dashboard classifies the address visible inside the
container. Forwarded IP headers never affect `admin_cidrs`.

Check `GET /api/me` through the exact route you intend to use. If the admin path preserves
an authorized client's IPv4 address, use that peer's CIDR. If you use the bridge gateway as
the admin peer, use its exact IPv4 address with a `/32` only if you trust every connection
that can appear from that address. A gateway CIDR can grant admin to multiple clients
behind the same forwarding path. For Cloudflare
Access with bridge networking, put the trusted proxy in the dashboard's network namespace
with `network_mode: "service:dashboard"` on the proxy service, and have it connect to
`127.0.0.1:8080` there. A separate bridge container or a host proxy
using the published port typically reaches the dashboard as a non-loopback peer, so the
dashboard does not process its Access JWT as a trusted proxy request.
[Docker port publishing](https://docs.docker.com/engine/network/port-publishing/),
[Compose networking](https://docs.docker.com/reference/compose-file/workload-spec/), [Compose defaults](../docker-compose.yml)

### Check your access

Request `GET /api/me` from the same browser or client path you will use to operate the
dashboard. It reports `role`, `email`, `sites` and `ingress`. `sites: ["*"]` means fleet-wide
scope and `sites: []` means no site scope. Ingress values are `loopback`, `admin_network` and
`other`. A read-only role with fleet scope still cannot save changes.

## Validate and roll back an edit

1. Keep a private copy of the files you will change, including any sidecars and environment
   settings. Use the [backup steps](upgrading.md#back-up-before-stopping-the-old-build) if
   the edit affects storage or scheduling.
2. Validate manual edits with `bess-dashboard check-config` under the deployment's environment
   and path overrides. The following command checks a config at an explicit path.

   ```sh
   bess-dashboard --config ./config/config.toml --data-dir ./data check-config
   ```

   A successful check validates the local configuration. Verify provider connectivity and
   live permissions on the running service.
3. Restart after file edits, or recreate a Compose container whose environment changed.
   Confirm `GET /api/health`, `GET /api/me`, and the edited settings or data from the usual
   access path. Review service logs for startup and provider errors. API saves apply live.
4. If the check fails, correct the edit or restore the copy before restarting. If a live
   edit fails after deployment, restore the previous file values and restart. For an inverter
   or provider change, check the actual remote state as well as the local files.
