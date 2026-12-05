# Upgrading BESS Management Dashboard

Keep a copy of the previous executable or image tag and record the existing startup arguments,
working directory and environment. Back up the configuration directory and the data directory
before replacing the build. **Run only one dashboard against the same state or live scheduler
targets.** Two instances can both write schedules, and a state file coordinates tasks within
one process only.

## Back up before stopping the old build

- Run `bess-dashboard paths` with the same path settings and working directory as the deployment.
  Keep a private copy of the config directory, including sidecars and any deployment environment
  file. Include any state or database files configured outside the data directory.
- With SQLite, run `bess-dashboard backup --to ./backup/history-before-upgrade.db` with the
  deployment's config and data paths. Create the backup directory first and use a new destination
  per upgrade. The command makes a consistent SQLite snapshot while the dashboard is running.
  If the old executable predates this command, stop it cleanly and preserve the entire data
  directory, including any SQLite sidecar files.
- With InfluxDB 1.x, run the following on the InfluxDB host with its backup listener reachable
  and a private destination directory. Substitute the configured database for `bess`. For an
  external InfluxDB installation, use its own backup tooling and connection details.
  [InfluxDB 1.x backup reference](https://docs.influxdata.com/influxdb/v1/tools/influxd/backup/)

  ```sh
  influxd backup -portable -db bess ./backup/influx-before-upgrade
  ```

After stopping the old dashboard, copy the data directory. Preserve permissions and include the
old scheduler state wherever it was stored. Keep the pre-upgrade backups separate from the files
the new build will write.

## Linux systemd installer

1. Take the backups above. For dashboard commands use
   `--config /etc/bess-dashboard/config.toml --data-dir /var/lib/bess-dashboard`. Save the current
   unit, any drop-ins and any separate environment files. Stop with
   `sudo systemctl stop bess-dashboard` and take the stopped data copy.
2. From the new release archive, run the following with the service's environment, including
   values from its `EnvironmentFile` and any overrides. Use the same extra startup flags the unit
   uses, if any.

   ```sh
   ./bess-dashboard --config /etc/bess-dashboard/config.toml --data-dir /var/lib/bess-dashboard check-config
   ```

3. On success, run `sudo bash packaging/linux/install.sh` from the archive. The installer
   replaces the binary and unit and starts the service. Run the
   [verification checks](#verify-the-upgrade) and read `journalctl -u bess-dashboard`.
4. To roll back, stop the service, then restore the previous configuration, required state
   and drop-ins before running the previous release installer. If you maintain a custom base unit,
   restore that unit and the previous executable from backup, reload systemd and start the service.
   Reconcile schedules as described in [Rollback](#rollback).

## Windows service installer

1. Take the same backups using the service's config and data paths. In an elevated PowerShell
   session, stop with `Stop-Service bess-dashboard`, wait until it has stopped, and take the stopped
   copy of `$env:ProgramData\bess-dashboard`. Save the previous executable and service settings,
   including the environment.
2. From the new release directory, validate with the variables the service receives. For the
   standard installer layout, use the following.

   ```powershell
   .\bess-dashboard.exe --config "$env:ProgramData\bess-dashboard\config.toml" --data-dir "$env:ProgramData\bess-dashboard" check-config
   ```

3. Run `.\packaging\windows\install.ps1` in elevated PowerShell 7.4 or newer. It swaps in the
   binary and starts the service. Check `Get-Service bess-dashboard` and
   [verify over HTTP](#verify-the-upgrade).
4. To roll back, stop the service, restore the pre-upgrade configuration and required state,
   then run the previous release installer and verify again.

## Docker Compose

1. Work from the same deployment directory and keep the same Compose project and volumes. Back
   up `./config`, `.env`, the Compose file and any overrides. If you use SQLite, take and copy out
   the snapshot. With the bundled InfluxDB profile, run the InfluxDB 1.x backup inside the
   `influx` service and copy it out. Use fresh destinations and create the local backup
   directories first.

   ```sh
   docker compose exec dashboard bess-dashboard backup --to /data/history-before-upgrade.db
   docker compose cp dashboard:/data/history-before-upgrade.db ./backup/
   ```

   ```sh
   docker compose --profile influx exec influx influxd backup -portable -db bess /tmp/bess-influx-before-upgrade
   docker compose --profile influx cp influx:/tmp/bess-influx-before-upgrade ./backup/
   ```

2. Run `docker compose stop dashboard`. Back up the stopped `bess-data` volume, including
   automation state. For example, copy `/data` from the stopped container to a private backup
   directory with `docker compose cp dashboard:/data/. ./backup/data/`.
3. Set `BESS_IMAGE` in the deployment environment to the new release tag. With the old dashboard
   stopped, pull, validate and recreate the dashboard service.

   ```sh
   docker compose pull dashboard
   docker compose run --rm --no-deps dashboard check-config
   docker compose up -d --no-build --force-recreate dashboard
   docker compose logs dashboard
   ```

   Continue to the next command only if the previous one succeeds. If the deployment intentionally
   has no config and runs in demo mode, there is no file for `check-config` to validate.
4. Run the [verification checks](#verify-the-upgrade). To roll back, stop the dashboard, restore the
   previous Compose settings and `BESS_IMAGE`, and restore state while the volume is offline if
   needed. Pull and recreate with the previous tag. Keep the volume when recreating the service.
   [SQLite restore steps](install/docker.md#restore-sqlite)

## Plain binary

1. Take the backups under the same account, environment and working directory as the running
   process. Stop it cleanly and take the stopped data copy. Retain the old executable.
2. Replace the executable. Run `bess-dashboard check-config` with the same path and bind
   overrides you use for startup. Start with `bess-dashboard run` only after validation passes.
3. [Verify the upgrade](#verify-the-upgrade). To roll back, stop the new process, restore the
   previous executable and configuration and any required state, validate with that executable
   if it supports `check-config`, and start it from the original working directory.

## What persists

| Location | Contents |
| --- | --- |
| Config directory shown by `bess-dashboard paths` | The main TOML, typically `config.toml`, plus `users.toml` for access settings and identities and backend-owned `site-secrets.toml` for Octopus keys. Keep a separate backup of the service or Compose environment if it lives elsewhere. |
| Data directory shown by `bess-dashboard paths` | SQLite `history.db` by default and automation state such as `octopus-state.json`. Relative `history.path` and provider `state_path` resolve under this directory, with the legacy path exception below. Back up custom absolute paths separately. SQLite also holds access audit data when it is the active history backend. |
| InfluxDB | History and access audit data when using the Influx backend. Back up the database in InfluxDB. |
| Logs | Application diagnostics go to stderr. systemd collects them in the journal and Compose exposes them through its container logs. Capture stderr for a standalone process. `paths` prints a `logs` path under the data directory, but the dashboard itself does not write logs there. |

Automation state records events and booking decisions, scheduler write receipts and observations,
and money-breaker trips. The current JSON reader supplies defaults for missing fields marked
with Serde defaults, including the ledger, breaker maps and event flags. Optional fields such as
an event's receipt can be absent. These structs accept unknown object fields. An older build
using the same permissive deserialization can skip fields added to those objects, and can drop
them when it writes the file back. This covers additive fields only. Required fields, field types
and enum values still have to match the reader. Keep the original state for rollback.
[State reader and schema](../backend/src/app/mod.rs)

## Legacy configuration

If you already have an explicit `[auth]` table, put any administrator ranges it needs in
`admin_cidrs`. An empty list in an explicit table stays empty even if `[tailnet]` is present.

| Legacy form | Effect in this build | Modern form |
| --- | --- | --- |
| `[ollama]` | Supplies Ollama settings if `[narrative]` is absent. The legacy `enabled` defaults to `true`. | Use `[narrative]` with `provider = "ollama"`, the same URL and model, an explicit `enabled`, `timeout_secs = 45` and `max_tokens = 220` to retain the legacy defaults. |
| `[history]` with `url`, `db` or `enabled` and no `backend` | Selects InfluxDB, except `enabled = false` disables history. With none of these keys, the default is SQLite. | Set `backend = "influx"` and keep the Influx URL and database name (default `bess`), or set `backend = "none"` if previously disabled. Remove the legacy `enabled` switch. |
| `[tailnet]` in the main TOML or `users.toml` | Selects network mode when neither file has `[auth]`. The main file's legacy table takes precedence. If `admin_cidr` is omitted or invalid, it uses the default range in the [configuration reference](configuration.md#main-config). Configuring `[cf_access]` in either file enables loopback-proxy trust for this mapping. With no Access settings, proxy trust stays off. | Set `[auth]` with `mode = "network"`, `admin_cidrs` holding the legacy range, and `trust_loopback_proxy = true` only for a trusted loopback Access proxy. An explicit `[auth]` controls all three settings. |
| `[site.octopus]` | Still accepted. The Octopus setup API also uses this form. Each site can have only one energy provider. | Use `[[site.energy_provider]]` with `type = "octopus"` and the same fields. Move a nested `[site.octopus.actions]` table to `[site.energy_provider.actions]` if configured. Remove the old provider table when converting. |
| `state_path = "config/octopus-state.json"` or another `config/octopus-state*.json` path | Strips the leading `config/` and resolves the remaining path under `--data-dir`. When the destination is absent, the dashboard attempts a one-time copy from the legacy location. | Use `state_path = "octopus-state.json"` or the corresponding data-relative filename. Set `--data-dir` to the directory that already holds the file if you want one copy and a simpler rollback. This also changes the base for relative SQLite paths. |
| Inverter row with no `source`, legacy `[[peripheral]]` rows | A source-less inverter is readable by the config loader, but has no inverter poll task. Peripheral rows are preserved on load and save and do not have live poll tasks. | Add a supported `[inverter.source]` where you want telemetry. Use `[[battery]]` only for an independently sourced battery attached to its inverter. There is no live equivalent for a legacy peripheral row. |
| MQTT mapping without `pointer` | Parses the payload as a bare number. | Keep `pointer` omitted for numeric payloads. Use a JSON pointer for fields inside JSON payloads. |

For a legacy relative state path, the copy tries the configured path relative to the original
working directory and then the corresponding location beside the main config. For a bare
`octopus-state*` filename it also tries the working directory's `config/` subdirectory. It
keeps the source and does not replace an existing destination. Preserve the effective path and
working directory if you plan to return to a build that used a working-directory-relative path.
[State path and import code](../backend/src/app/mod.rs)

There is no automatic InfluxDB-to-SQLite history migration. Keep `backend = "influx"` to keep
using that history, or start SQLite with a fresh history database.

## Environment variables

Keep the service's secret values and path overrides. The CLI uses `BESS_CONFIG` and
`BESS_CONFIG_DIR` for config selection, `BESS_DATA_DIR` for data and `BESS_BIND` for the listener.
Compose uses `BESS_IMAGE` for the release image. See the full
[environment variables reference](configuration.md#environment-variables).

## Verify the upgrade

1. Request `GET /api/health` and confirm `{"status":"ok"}`, or run `bess-dashboard healthcheck`
   with the deployment's bind and path settings from the same host or container as the server.
   For Compose use `docker compose exec dashboard bess-dashboard healthcheck`. Check
   `GET /api/instance` for `demo`, `auth_mode` and `open_access_warning`. Review
   `GET /api/me` from each normal access path to confirm the expected `role`, `email`,
   `sites` and `ingress`.
2. Open the site's **History** tab and confirm there are data points from both before and after
   the cutover. The API equivalent is `GET /api/history?site=site-a&fields=battery_soc_pct` with `from_ms` and
   `to_ms` spanning the change, using a site and field that already have history. Check for
   `SQLite history` or `InfluxDB history` in the startup logs and review errors such as
   `SQLite history batch failed` or `influx write failed`.
3. Look for `Dashboard listening` and the expected poll tasks. A successful import logs
   `Copied legacy Octopus state`. A normal read of existing state is silent. A site task starts
   with `hot-reload: starting Octopus poll task`, and a failed state read logs
   `Octopus state unavailable; event loop disabled for this site`. Check the site's
   **Automation** tab or `GET /api/plants/site-a/octopus/events` for retained state still
   relevant to current events. Review any `energy provider unavailable` warnings and compare
   inverter scheduler groups with the pre-upgrade state.
   [API reference](api/openapi.yaml)

## Rollback

Stop the new build and confirm it has exited before restoring or starting anything. If it ran
with live control, review the actual inverter groups and provider bookings first. Restoring
a disk backup does not undo remote changes. Keep a private copy of the post-upgrade state so
new receipts are available when reconciling any groups written by the new build. Restore
the previous configuration, startup environment and required on-disk state while stopped.
For SQLite use the [restore procedure](install/docker.md#restore-sqlite) when restoring a
snapshot into a Compose volume. Restore InfluxDB from its own backup if it needs to be rolled
back. Start the previous release and repeat the access, history and scheduler checks.
