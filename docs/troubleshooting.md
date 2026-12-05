# Troubleshooting

Start with the symptom and compare the message to the service log or HTTP response from the
same connection. Commands that inspect the configuration must run with the deployment's
working directory, arguments and environment. Redact identifying details before sharing logs.

## Startup and configuration

| Symptom | Cause | Fix |
| --- | --- | --- |
| `` DEMO MODE — run `bess-dashboard init` to create a configuration `` | Startup found no configuration at the resolved path and had no explicit `--config` or `BESS_CONFIG`. | Run `bess-dashboard paths` in the deployment context. Put the intended file at the reported config path or pass its path explicitly. Use `init` for a new deployment. |
| `check-config` fails with `Reading …`, or startup returns a file I/O error | The file is missing or unreadable. An explicit missing config makes startup fail. `check-config` always needs a main file, including when startup would use demo. | Compare the path printed by `paths` with the mounted file or service arguments and check the service account's permissions. Run `bess-dashboard --config ./config/config.toml --data-dir ./data check-config`. `Configuration OK` verifies local settings. Test upstream connectivity and the listener after starting the service. |
| `Missing environment variables:` | A secret reference in the main file or a sidecar has no matching environment value when validation runs. | Supply the variables to the service and run validation under that same environment. See [environment variables](configuration.md#environment-variables). |
| Startup exits with a system address-in-use error before `Dashboard listening` | Another process already owns the listener address and port. | Check for an existing dashboard or another service. Stop the duplicate or select a free port with the server bind setting or `BESS_BIND`, and align the proxy or Compose publication. |
| `[ollama] is deprecated.`, `Deprecated [tailnet] mapping selected network mode.` or `Deprecated [tailnet] mapping enabled loopback-proxy trust because [cf_access] is configured.` | Compatibility parsing selected a legacy table. | Use the corresponding `[narrative]` or `[auth]` settings in the [legacy configuration table](upgrading.md#legacy-configuration). Validate and restart. |

[Startup and warnings](../backend/src/main.rs), [paths and validation](../backend/src/cli.rs),
[TOML loader](../backend/src/adapters/toml_config.rs), [legacy auth](../backend/src/adapters/auth.rs),
[listener](../backend/src/adapters/ws_api.rs).

### Edits and restart

| Change | When it takes effect |
| --- | --- |
| Edit the main TOML or `users.toml` on disk | Restart. Both are loaded at startup, and neither has a file watcher. |
| Save topology or integration settings through a supported dashboard editor | On success, the API saves the change, updates the running configuration and reconciles affected tasks. Reconnect an existing WebSocket to receive updated topology. |
| Save **Users & access** in Admin | The API writes `users.toml` and replaces the live allow-list. The new list applies to subsequent HTTP auth and WebSocket handshakes. Reconnect a WebSocket to pick up a changed scope. Optional Cloudflare policy sync runs after the local save. |
| Change service environment, bind, history or narrative settings by hand | Restart with the deployment's updated settings. Recreate the Compose container for changes to its environment. |

[Edit and rollback procedure](operations.md#validate-and-roll-back-an-edit),
[startup loads](../backend/src/main.rs), [supervisor](../backend/src/app/mod.rs),
[allow-list save](../backend/src/adapters/admin.rs), [WebSocket scope](../backend/src/adapters/ws_api.rs).

## Access and sign-in

| Symptom | Cause | Fix |
| --- | --- | --- |
| `Network access mode has no admin_cidrs. Nobody can administer this instance.` | Network mode has an empty effective administrator list. | Configure the intended trusted direct peer ranges in `[auth]`, validate and restart. Confirm `admin_network` on `GET /api/me`. |
| Read-only when admin was expected | The backend classifies the immediate TCP peer. A proxy or container network can change that peer. Access identity cannot grant admin in network mode. | Request `GET /api/me` from the failing connection. Test through the intended direct admin network. Keep the public proxy path scoped to Access identity. |
| `loopback` with zero sites | With loopback proxy trust enabled, a connection without an accepted identity gets zero sites. A recognised account can also have an empty site list. | Use the authorised ingress. Check the Access application, dashboard Users & access list and the account's site scope. |
| Access redirects to sign-in or returns 403 | The edge session may have expired or the Access application may deny the account. A dashboard 403 can separately come from a role or Origin guard. | Sign in again through Access, then check `GET /api/me`. If the edge still denies access, check its application policy. If the dashboard responds, use its status and body to identify the guard. |
| `cloudflare access jwt rejected:` | The origin could not verify the assertion. Messages include `jwt header has no kid`, `fetching jwks:` and `jwt rejected:`. | Check that the proxy sends the assertion over trusted loopback, that team domain and audience match the Access application, and that the dashboard can reach its signing-key endpoint. Check the session expiry and host clock. |
| 421 `misdirected request` or `rejected HTTP Host` | The incoming Host is missing, invalid or outside the accepted hosts. | Preserve the intended Host at the proxy and add the required host to `BESS_ALLOWED_HOSTS`. |
| 403 `origin forbidden` on a mutation or WebSocket upgrade | A supplied Origin failed validation or more than one Origin was supplied. | Check the browser's Origin and the proxy's Host handling. Add the expected origin to `BESS_ALLOWED_ORIGINS` if needed. |
| `cloudflare access sync failed after saving users.toml:` | The local allow-list save succeeded, but Cloudflare policy sync failed. | Check the sync settings and credentials, then check the effective Cloudflare allow policy. |

[Access setup and ingress](operations.md), [environment reference](configuration.md#environment-variables),
[roles](../backend/src/adapters/auth.rs), [JWT verification](../backend/src/adapters/cf_access.rs),
[request middleware](../backend/src/adapters/ws_api.rs), [Host and Origin guards](../backend/src/adapters/http_guard.rs),
[allow-list sync](../backend/src/adapters/admin.rs).

## Devices and live data

| Symptom | Cause | Fix |
| --- | --- | --- |
| `read failed:` followed by `next retry in` on a Modbus poller, or the poller stops updating | TCP connection or register read failed or is stalled. Decode errors can also indicate a wrong map. | Check network reachability from the dashboard, the device's numeric address and port, unit ID and register map. `Invalid Modbus TCP address` indicates the driver could not parse its socket address. |
| An `mqtt` warning, missing readings or `no fresh MQTT telemetry` | The broker connection failed, or mapped fields have received no valid values within `stale_after_secs`. Expired fields are omitted and the source reports offline when no fields are fresh. | Check reachability, credentials and topic publication from the dashboard network. Check each field's update cadence and JSON pointer. A topic without a pointer expects a bare number. |
| `FoxESS API-key reference is unset or empty`, `FoxESS API error`, or a cloud read timeout | A credential failed to resolve, the cloud rejected the request, or it did not respond. | Check the service environment and the device and account association. Check egress and compare the provider's error with its status. |
| Header says Live but a device is old or offline | Live describes the socket. A poll can fail and publish an offline snapshot, or stop producing snapshots during retries. The age display measures snapshot time. | Check the site's **Devices** view, poller errors and cadence. For MQTT, also confirm that the underlying topics are still publishing. |
| A container on macOS cannot reach a LAN device | The dashboard runs in a Linux VM with its own network route. Container loopback refers to the container. | Test reachability through the chosen runtime and use a LAN address reachable from the VM. See [macOS device connectivity](install/macos-docker.md#connecting-to-devices-and-ollama). |

[Polling and retry](../backend/src/app/mod.rs), [Modbus](../backend/src/adapters/modbus.rs),
[MQTT](../backend/src/adapters/mqtt.rs), [FoxESS](../backend/src/adapters/foxess.rs),
[snapshot age](../frontend/src/snapshotAge.ts), [device display](../frontend/src/components/DeviceTable.tsx).

## Scheduling

### Automation decisions and containment

| Symptom or decision | Cause | Fix |
| --- | --- | --- |
| The event is visible and automation is in dry run | Ordinary automated scheduler mutations are simulated. With auto-join enabled an eligible account operation can still be sent. Manual edits and receipt-bound emergency containment follow their own paths. | Check the separate inverter control and auto-booking settings in Automation. Review [event admission](plugins/energy-provider.md#schedule-admission) before enabling live writes. |
| `event is not on the inverter-local current date`, `event has expired or crosses inverter-local midnight` or `event window crosses inverter-local midnight` | A dateless inverter group could execute at the wrong time. | Check the configured inverter timezone and clock. Allow future-day planning to wait for the event day. Leave expired and cross-midnight events unapplied. |
| `event window is empty or inverted`, `scheduler group has invalid time bounds`, `scheduler group is not wholly inside its event window` or `scheduler group extends outside complete event minutes or the import cap` | The event or derived period fails window validation, inclusive-minute conversion, or the configured cap. | Check the provider's date and time bounds and the site's cap and policy. Check the event's reported intended action. |
| `unknown inverter timezone`, `invalid event start` or `invalid event end` | The timezone or an event timestamp could not be resolved. | Correct the timezone or investigate the provider's event timestamps. |
| `ForceCharge requires an upstream-confirmed import incentive` or `TURN_DOWN may never use ForceCharge` | Upstream confirmation is missing or the event is a demand turn-down. The mapper can also report `TURN_DOWN saving sessions cannot force-charge`. | Wait for upstream confirmation for a qualifying import incentive. Configure a safe action for demand turn-down. |
| `ForceDischarge requires discharge power and discharge floor SOC policy` | The policy is missing required discharge limits. The write guard also checks that proposed power and floor match valid configured values. | Check the site's policy and hardware limits before selecting discharge. |
| `scheduler write skipped` or `FoxESS scheduler write conflicts with an existing group` | No target was available, or the proposed group conflicts with the current scheduler. | Check control support and the existing inverter periods. Preserve unrelated groups. |
| **Booking details** shows a provider message and code, or the log says `Octopus poll completed with standing refusal` | Octopus rejected the join or booking. Test fixtures include `OE-1308` with `Account ineligible to join Saving Sessions event.` and `OE-1310` with `Insufficient tokens to book Weekend Happy Hour event`. | Read the provider's reason and check account eligibility, capacity or token balance. Coded refusals are saved and retried with backoff while eligible. Transport failures follow the poll retry path. |
| `scheduler watchdog needs retry` | The watchdog found a cleanup failure while checking for ledger-owned groups that are unsafe outside their event. It may remove such groups even during dry run. Modified, ambiguous and differently owned groups are protected by receipt matching. | Check inverter connectivity and current groups. Compare them with the recorded receipt before intervening. Keep the state file while investigating. |
| `money breaker needs retry`, `money breaker meter read failed` or **Tripped** in **Money protection** | The breaker monitors attributed paid import over a rolling 24 hours. Above 0.25 kWh it saves the trip, blocks new automated writes and attempts cleanup of owned groups. The tile shows the trip time when available. Read and cleanup failures can be retried. | Investigate paid import, the meter and the live schedule. Check the reason in **Diagnostics**. Once the cause is resolved, an admin with write access can use **Reset breaker** in Automation. Restart preserves a saved trip. Reset re-arms future eligible events and preserves terminal cleanup decisions. |

[Event mapper](../backend/src/domain/flex.rs), [planner, guard, backoff and containment](../backend/src/app/mod.rs),
[provider refusals](../backend/src/adapters/octopus.rs), [booking details](../frontend/src/components/AutomationView.tsx).

### Manual scheduler errors

| HTTP symptom | Cause | Fix |
| --- | --- | --- |
| 400 with `was not found; the schedule may have changed` | The originally selected group no longer matches the current schedule. | Reload the scheduler and edit the current group. |
| 400 with `matched more than once; refusing an ambiguous edit` or `matched more than once; refusing an ambiguous deletion` | The change cannot uniquely identify which group to edit. | Review the duplicate groups at the device before retrying. |
| 400 with `scheduler group overlaps existing`, `maxGroupCount`, `is empty or crosses midnight` or `start must be before end; midnight-crossing groups are not supported` | The change would overlap, exceed device capacity, or use or encounter a period that cannot be safely represented. Work mode, numeric ranges and incompatible state-of-charge settings also produce 400. | Reload and inspect the current groups. Enter a valid non-overlapping period and check force power and state-of-charge values against the field limits. |
| 403 `insufficient role`, 403 `shadow instances are read-only`, or 403 `Demo mode is read-only. Run bess-dashboard init to configure the server.` | The role or deployment mode prevents the mutation. | Check ingress and scope. Use the configured live deployment for intentional writes. |
| 409 on settings or 501 on a write with `plant has no controllable inverter` | No registered scheduler adapter is available for the site. | Check the site's source type and supported scheduler adapters. |
| 502 from schedule settings or 503 from a write | An upstream read, write or verification failed. | Re-read the live scheduler before retrying. A verification error can follow a dispatched write. Inspect the API error or ask an admin to check the details. |

[REST handlers](../backend/src/adapters/rest_api.rs), [demo guard](../backend/src/adapters/ws_api.rs),
[FoxESS planning and read-back](../backend/src/adapters/foxess.rs), [adapter selection](plugins/scheduler-control.md#selection-and-api).

## History and reports

| Symptom | Cause | Fix |
| --- | --- | --- |
| `SQLite history batch failed` with a lock error, or `SQLite history queue full. Samples may be dropped.` | SQLite could not write the batch, or the writer queue was full. Another process or unsuitable storage can interfere with WAL locking. | Check the logged error and storage. Run only one dashboard against the state, keep SQLite on storage with working WAL locks, and use the online backup command for a running database. |
| `Backup requires SQLite history` or a restore still shows old history | The selected backend may be legacy InfluxDB, or the restored file may be outside the configured SQLite path. | Use `bess-dashboard paths` and check the selected backend. For SQLite, take an online backup and restore while the dashboard is stopped. See [backup and rollback](upgrading.md) and [Docker restore](install/docker.md#restore-sqlite). |
| `influx write failed:` or history disappears when switching to SQLite | The InfluxDB service is unreachable, or the two backends use separate storage. | Check the configured InfluxDB URL and database and use InfluxDB backup tooling for that backend. The dashboard has no automatic InfluxDB-to-SQLite migration. |
| 501 `history store is not configured` | The deployment has no active history backend. | Check the selected history backend and restart after any config file edit. |
| Report figures show but the narrative is unavailable | Narration is disabled, tariff evidence is insufficient for a cost prompt, or the provider failed. A provider failure logs `narrative unavailable for`, then details such as `narrative provider request failed`, `narrative provider timed out` or `narrative provider returned HTTP`. | Check the provider URL and connectivity from the dashboard, timeout, credential and model ID. A model unavailable on the upstream can appear as an HTTP error. Validate and restart after edits. See [LLM providers](plugins/llm-provider.md). |

[SQLite writer](../backend/src/adapters/sqlite/mod.rs), [backup command](../backend/src/cli.rs),
[Influx writer](../backend/src/adapters/influx.rs), [report handler](../backend/src/adapters/rest_api.rs),
[narrator transport](../backend/src/adapters/narrative_http.rs).

## Service logs and browser cache

| Symptom | Cause | Fix |
| --- | --- | --- |
| Linux systemd service fails to start | The service manager records stdout and stderr in the journal. | Run `systemctl status bess-dashboard` and `journalctl -u bess-dashboard -b`. Check the unit's arguments and environment. |
| Windows service starts and stops or returns a service error | The service host reports status to Service Control Manager. Application tracing goes to stderr and the installer sets up no log file. | Check `Get-Service bess-dashboard` and Windows Event Viewer under **Windows Logs → System** for Service Control Manager events. For application detail, stop the service and use the `run` command in a console with the service's config, data path and environment to capture stderr. |
| The printed log directory is empty | `paths` reports a log path, while the application sends traces to stderr. | Use the service journal, `docker compose logs dashboard` or the process's captured stderr. |
| Installed app still shows the previous UI after upgrade | The service worker can have a waiting update, or the browser may still serve the cached shell. | Choose **Reload** in **New version available**. If the old UI persists after confirming the server upgrade, close dashboard tabs and the installed window, reopen the origin, and clear its service-worker/site data if needed. Sign in again after clearing site data. |

[Linux unit](../packaging/linux/bess-dashboard.service), [Windows installer](../packaging/windows/install.ps1),
[service host](../backend/src/windows_service_host.rs), [logging](../backend/src/main.rs),
[PWA registration](../frontend/src/pwa.ts), [cache policy](../frontend/vite.config.ts).
