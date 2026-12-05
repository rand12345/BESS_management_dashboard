# Configuration

See the [operations guide](operations.md) for editing and access, and the
[upgrade guide](upgrading.md) for backups, legacy settings and rollback.

Run `bess-dashboard init` for the simulated config and environment template, and `bess-dashboard
check-config --config /path/to/config.toml` before running a new configuration. The CLI checks
active TOML strings for `${ENV_VAR}` references, so set each referenced variable in the process
environment. The application resolves references in fields that explicitly support them. Relative
SQLite and Octopus state paths are under the data directory. Relative UI paths are under the config
directory. [CLI](../backend/src/cli.rs), [startup](../backend/src/main.rs), [example
configs](../config/examples/).

The CLI selects the configuration in this order: the explicit `--config` / `BESS_CONFIG` path, a
working-directory `config.toml`, `config.toml` in `BESS_CONFIG_DIR`, Docker’s `/config/config.toml`,
then the OS config directory. `--data-dir` /
`BESS_DATA_DIR` overrides the Docker or OS data directory. `--bind` / `BESS_BIND` overrides the file
listener. The [CLI](../backend/src/cli.rs) prints the resolved locations with `paths`.

Run `bess-dashboard backup --to backup.db` with the same config and data directory settings as
the running instance to snapshot SQLite history. It refuses to overwrite the destination unless
you pass `--force`. See the [Docker backup and restore guide](install/docker.md#back-up-sqlite).

The example LLM and auth files are fragments. Copy their tables into a full config such as
`minimal-sim.toml`, replacing any existing table of the same name. Copy `users.toml.example` to
`users.toml` beside the main config when using RBAC. Keep credentials in environment variables and
runtime files out of version control. [Examples](../config/examples/), [overlay
tests](../backend/tests/example_configs.rs).

 - [Main config](#main-config) - [Sites and devices](#sites-and-devices) - [Source tables and model
maps](#source-tables-and-model-maps) - [Energy integrations](#energy-integrations) -
[Alerts](#alerts) - [Sidecar files](#sidecar-files) - [Environment variables](#environment-variables)

## Main config

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `server` | table | default listener and cadence | Process HTTP, WebSocket and UI settings. |
| `server.ws_addr` | socket-address string | `127.0.0.1:8080` | Listen address, can be an environment reference. |
| `server.poll_ms` | positive integer | 1000 | Default source delay in milliseconds after a read. |
| `server.ui_dir` | path string | unset | Optional external UI directory. Falls back to `BESS_STATIC_DIR`, then to the embedded build if enabled. |
| `history` | table | SQLite defaults | History storage settings. |
| `history.backend` | `sqlite`, `influx`, `none` | `sqlite` | Explicit selection takes precedence. When any legacy setting is present, the implicit backend is Influx unless legacy `enabled` is false. |
| `history.path` | path string | `history.db` | SQLite database path. |
| `history.retention_days` | positive integer | 400 | SQLite retention in days. |
| `history.url` | HTTP(S) URL string | required for Influx | Influx endpoint. Supports an environment reference. |
| `history.db` | string | `bess` for Influx | Database name. Supports an environment reference. |
| `history.enabled` | boolean | unset | Legacy switch used for implicit backend selection. |
| `narrative` | table | absent | Optional report narrator. |
| `narrative.enabled` | boolean | false | Allows generation when a report requests it. |
| `narrative.provider` | `ollama`, `openai_compatible`, `anthropic` | `ollama` | Registered narrator implementation. |
| `narrative.url` | HTTP(S) base URL string | Ollama `http://127.0.0.1:11434`, Anthropic `https://api.anthropic.com` | Required for enabled OpenAI-compatible providers. Keep credentials, query strings and fragments out of this field. |
| `narrative.model` | string | unset | Provider model ID, required when enabled. |
| `narrative.api_key` | environment-reference string | unset | Optional bearer credential for Ollama or OpenAI-compatible providers. Anthropic needs a resolved key to start. |
| `narrative.timeout_secs` | positive integer | 60 | Whole-request deadline in seconds. |
| `narrative.max_tokens` | positive integer | 800 | Maximum generated tokens requested. |
| `ollama` | table | absent | Deprecated compatibility table, overridden by `narrative`. Uses 45 seconds and 220 tokens. |
| `ollama.url` | HTTP(S) base URL string | required | Legacy Ollama base URL. |
| `ollama.model` | string | required | Legacy model ID. |
| `ollama.enabled` | boolean | true | Legacy enable switch. |
| `auth` | table | absent | Optional main auth settings. The main table takes precedence over the sidecar table. |
| `auth.mode` | `open`, `network` | `open` | Open grants all requests admin access. Network applies CIDR and trusted proxy rules. |
| `auth.admin_cidrs` | array of IPv4 CIDR strings | empty | Direct peers from these ranges can administer the dashboard. Loopback is classified separately. |
| `auth.trust_loopback_proxy` | boolean | false | Allow authentication from a trusted loopback proxy in network mode. |
| `tailnet` | table | absent | Deprecated alias in the main config or `users.toml`. Used only when neither file has an explicit `[auth]` table. Selects network mode and enables loopback proxy trust when `[cf_access]` is configured in either file. |
| `tailnet.admin_cidr` | IPv4 CIDR string | `100.64.0.0/10` when the range is omitted or invalid | Converted to a single `auth.admin_cidrs` entry when the legacy mapping is used. |
| `notify` | table | absent | Process-wide owner notifications used for automation. |
| `notify.webhook_url` | environment-reference string | required | Destination URL, resolved at runtime. |
| `notify.format` | `json`, `ntfy` | `json` | Structured JSON or ntfy plain text. |
| `notify.enabled` | boolean | false | Enable owner notification delivery. |

[Root TOML DTOs](../backend/src/adapters/toml_config.rs), [defaults and
validation](../backend/src/ports/mod.rs), [auth behavior](../backend/src/adapters/auth.rs),
[notifications](../backend/src/domain/alerts.rs).

## Sites and devices

A name shown inside angle brackets denotes a map key. `site`, `inverter`, `battery` and `peripheral`
are arrays of tables. All foreign keys must resolve when loading. A battery under an orphan inverter
omits `battery.site`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `site` | array of tables | empty | Site definitions. |
| `site.id` | string | required | Site ID for references and API paths. |
| `site.name` | string | required | Display label. |
| `site.meta` | table | empty metadata | Optional site metadata. |
| `site.meta.country` | string | empty | Display country. |
| `site.meta.city` | string | empty | Display city. |
| `site.meta.commissioned` | string | empty | Authored commissioning date. |
| `site.meta.system_size_kwp` | number | 0 | Installed PV capacity in kWp. |
| `inverter` | array of tables | empty | Topology and source per inverter. |
| `inverter.site` | string | unset | Owning site. Omit to keep the inverter unassigned. |
| `inverter.id` | string | required | Inverter identifier. |
| `inverter.name` | string | required | Display label. |
| `inverter.manufacturer` | string | required | Manufacturer metadata. |
| `inverter.model` | string | required | Display model. |
| `inverter.source` | source table | unset | Source settings. A legacy source-less inverter does not poll. |
| `battery` | array of tables | empty | Independently sourced BMS devices. |
| `battery.site` | string | unset | Parent inverter’s site if assigned. |
| `battery.inverter` | string | required | Parent inverter ID. |
| `battery.id` | string | required | Battery identifier. |
| `battery.name` | string | required | Display label. |
| `battery.manufacturer` | string | required | Manufacturer metadata. |
| `battery.model` | string | required | Display model. |
| `battery.source` | source table | required | Battery source settings. |
| `peripheral` | array of tables | empty | Legacy site-level entries preserved on load and save. |
| `peripheral.site` | string | required | Owning site ID. |
| `peripheral.id` | string | required | Peripheral identifier. |
| `peripheral.name` | string | required | Display label. |
| `peripheral.manufacturer` | string | required | Manufacturer metadata. |
| `peripheral.model` | string | required | Display model. |
| `peripheral.kind` | `meter`, `datalogger` | required | Legacy category. |
| `peripheral.source` | source table | unset | Retained source settings for a legacy entry. |

[Flat TOML rows](../backend/src/adapters/toml_config.rs), [topology and source
variants](../backend/src/domain/site.rs), [live units](../backend/src/app/mod.rs).

### Source tables and model maps

Prefix `source.*` below with `inverter.`, `battery.` or `peripheral.`. A configured source requires
the fields for its selected type. `simulated` takes only `type`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `source.type` | string | required | `simulated`, `foxess_cloud`, `modbus_tcp` or `mqtt`. |
| `source.device_sn` | string | required for FoxESS | FoxESS Cloud device serial. |
| `source.api_key` | environment-reference string | required for FoxESS | FoxESS authentication key. |
| `source.poll_ms` | integer | 60000 effective | FoxESS-specific delay, floored at 60,000 ms. |
| `source.pv_source` | `strings`, `meter2` | `strings` | Choose PV strings or the second meter for PV normalization. |
| `source.host` | string | required for Modbus and MQTT | Use an IP literal for Modbus, with brackets for IPv6. MQTT accepts a broker hostname or address. |
| `source.port` | unsigned 16-bit integer | required for Modbus and MQTT | Device or broker TCP port. |
| `source.unit` | unsigned 8-bit integer | 1 | Modbus unit identifier. |
| `source.map` | string | required for Modbus and MQTT | Named model map to decode. |
| `source.base_topic` | string | required for MQTT | Prefix before the per-field topic suffix. |
| `source.stale_after_secs` | positive integer | Three poll intervals, with a 30-second minimum | For MQTT, maximum age of each mapped field measured from the last successfully decoded message received for that field. The poll interval comes from `server.poll_ms`. Expired fields are omitted. The source reports offline when no fresh fields remain. |
| `source.username` | environment-reference string | unset | MQTT broker username, applied when both credentials are present. |
| `source.password` | environment-reference string | unset | MQTT broker password. |
| `models` | map from name to table | empty | Model decoders selected by source `map`. |
| `models.<name>.registers` | array of tables | empty | Holding-register mappings. |
| `models.<name>.registers.field` | string | required | Destination telemetry key. |
| `models.<name>.registers.address` | unsigned 16-bit integer | required | First holding register. |
| `models.<name>.registers.kind` | `u16`, `i16`, `u32`, `i32` | `u16` | Register width and signedness. |
| `models.<name>.registers.scale` | number | 1 | Unit and sign multiplier. |
| `models.<name>.topics` | array of tables | empty | MQTT payload mappings. |
| `models.<name>.topics.field` | string | required | Destination telemetry key. |
| `models.<name>.topics.topic` | string | required | Topic suffix relative to `base_topic`. |
| `models.<name>.topics.pointer` | RFC 6901 pointer string | unset | Extract from JSON. Omit to parse the payload as a number or map a categorical string. |
| `models.<name>.topics.agg` | `value`, `min`, `max`, `max_abs`, `count_truthy`, `any_truthy` | `value` | Scalar or array reduction. `max_abs` preserves sign. |
| `models.<name>.topics.times` | RFC 6901 pointer string | unset | Multiply by another numeric value before scale. |
| `models.<name>.topics.scale` | number | 1 | Multiply numeric readings. |
| `models.<name>.topics.offset` | number | 0 | Add after scaling. |
| `models.<name>.topics.map` | map from string to number | empty | Categorical lookup, bypassing numeric scale and offset. |
| `models.<name>.topics.default` | number | unset | Fallback for a category absent from the lookup. |

[Model schemas](../backend/src/ports/mod.rs), [sources](../backend/src/domain/site.rs), [register
decode](../backend/src/adapters/modbus.rs), [topic decode](../backend/src/adapters/mqtt.rs).

### Energy integrations

Each site can configure one energy provider. Use `[[site.energy_provider]]` with a registered
`type`, or use the supported `[site.octopus]` alias for Octopus. With `type = "octopus"`, add the
Octopus-specific settings below to the same array entry. `check-config` rejects duplicate providers
and unknown types, and warns if the site lacks a controllable inverter. [Config
loader](../backend/src/adapters/toml_config.rs), [provider
registry](../backend/src/adapters/registry.rs), [CLI](../backend/src/cli.rs), [generic
example](../config/examples/energy-provider-generic.toml).

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `site.energy_provider` | array of tables | absent | At most one registered energy provider. |
| `site.energy_provider.type` | string | required | Registered provider name, for example `octopus`. |
| `site.energy_provider.poll_ms` | integer | 900000 effective | Poll delay, floored at 15 minutes. |
| `site.energy_provider.state_path` | path string | `octopus-state.json` | Durable automation state relative to the data directory. |
| `site.energy_provider.auto_join` | boolean | false | Allows participation mutations supported by the provider. |
| `site.energy_provider.dry_run` | boolean | true | Suppresses ordinary automatic schedule mutations. |
| `site.energy_provider.charge_power_w` | number | unset | Force-charge power in watts. |
| `site.energy_provider.discharge_power_w` | number | unset | Force-discharge power in watts. |
| `site.energy_provider.free_import_cap_kwh` | number | 16 | Limits generic import incentive charge duration when power is specified. |
| `site.energy_provider.target_soc_pct` | number | unset | Charging target SoC. |
| `site.energy_provider.discharge_floor_soc_pct` | number | unset | Discharge floor SoC, required with positive power. |
| `site.energy_provider.timezone` | IANA zone string | `Europe/London` | Inverter timezone used for schedule admission. |
| `site.energy_provider.actions` | table | defaults below | Per-kind action overrides. |
| `site.energy_provider.actions.import_incentive` | action | `force_charge` | Requires upstream confirmation. |
| `site.energy_provider.actions.export_incentive` | action | `no_action` | Observe exports by default. |
| `site.energy_provider.actions.demand_turn_down` | action | `no_action` | Force-charge is refused. |
| `site.energy_provider.actions.demand_turn_up` | action | `no_action` | Observe demand increases by default. |
| `site.octopus` | table | absent | Alias for the Octopus provider and its automation policy. |
| `site.octopus.api_key` | environment-reference string | required | Empty string selects only a backend-managed key. A stored key has precedence. |
| `site.octopus.account_number` | string | required | Octopus account identifier, can be an environment reference. |
| `site.octopus.supply_point` | string | required | Import MPAN, can be an environment reference. |
| `site.octopus.include_dev_events` | boolean | false | Include development events in the listing. |
| `site.octopus.poll_ms` | integer | 900000 effective | Octopus poll delay, floored at 15 minutes. |
| `site.octopus.state_path` | path string | `octopus-state.json` | Durable automation state for the site, relative to the data directory. |
| `site.octopus.free_electricity_campaign_slug` | string | `free_electricity` | Campaign selector. |
| `site.octopus.free_electricity_events_operation` | GraphQL identifier | `customerFlexibilityCampaignEvents` | Operation for Free Electricity discovery. |
| `site.octopus.saving_sessions_operation` | GraphQL identifier | `savingSessions` | Operation for finding Saving Sessions and account booking data. |
| `site.octopus.join_saving_sessions_event_operation` | GraphQL identifier | `joinSavingSessionsEvent` | Operation for joining an event. |
| `site.octopus.book_saving_sessions_weekend_happy_hour_event_operation` | GraphQL identifier | `bookSavingSessionsWeekendHappyHourEvent` | Operation for booking a Happy Hour. |
| `site.octopus.auto_join` | boolean | false | Allows live account mutations. Keep false during a dry run. |
| `site.octopus.max_happy_hours_per_weekend` | unsigned integer | 2 | Maximum Happy Hour bookings per local ISO week. |
| `site.octopus.dry_run` | boolean | true | Suppresses automatic FoxESS writes. Account joins and bookings have their own switch. |
| `site.octopus.charge_power_w` | number | unset | Configured force-charge power in watts. |
| `site.octopus.discharge_power_w` | number | unset | Force-discharge power in watts. |
| `site.octopus.free_import_cap_kwh` | number | 16 | Planned cap applied to Happy Hour force-charge duration when power is specified. |
| `site.octopus.target_soc_pct` | number | unset | Target SoC for charging. |
| `site.octopus.discharge_floor_soc_pct` | number | unset | Minimum SoC for discharge. Required with discharge power for force-discharge. |
| `site.octopus.timezone` | IANA zone string | `Europe/London` | Timezone for scheduler and event-day gates. |
| `site.octopus.actions` | table | defaults below | Actions are `no_action`, `self_use`, `feedin`, `backup`, `force_charge` or `force_discharge`. Live admission imposes additional safety rules. |
| `site.octopus.actions.free_electricity` | action | `force_charge` | Free Electricity policy. |
| `site.octopus.actions.saving_session_turn_down` | action | `no_action` | Turn-down policy. Force-charge is refused. |
| `site.octopus.actions.saving_session_turn_up` | action | `force_charge` | Turn-up intent. The live force-charge guard still applies. |
| `site.octopus.actions.weekend_happy_hour` | action | `force_charge` | Happy Hour policy. A current upstream booking is required before writing. |
| `site.energy_provider.actions.free_electricity` | action | `force_charge` | Free Electricity policy. |
| `site.energy_provider.actions.saving_session_turn_down` | action | `no_action` | Turn-down policy. Force-charge is refused. |
| `site.energy_provider.actions.saving_session_turn_up` | action | `force_charge` | Turn-up intent. The live force-charge guard still applies. |
| `site.energy_provider.actions.weekend_happy_hour` | action | `force_charge` | Happy Hour policy. A current upstream booking is required before writing. |
| `site.octopus.actions.import_incentive` | action | `force_charge` | Requires upstream confirmation. |
| `site.octopus.actions.export_incentive` | action | `no_action` | Observe exports by default. |
| `site.octopus.actions.demand_turn_down` | action | `no_action` | Force-charge is refused. |
| `site.octopus.actions.demand_turn_up` | action | `no_action` | Observe demand increases by default. |
| `site.tariff` | table | absent | Optional report off-peak classification override. Fallback windows, when used, are `23:30-05:30` London time. |
| `site.tariff.offpeak` | array of `HH:MM-HH:MM` strings | required in table | At most four windows with distinct endpoints. An end earlier than start crosses midnight. |
| `site.vpp` | table | absent | Axle VPP mapping and policy metadata. The event endpoint is read-only. |
| `site.vpp.foxess_device_sn` | string | required | Associated FoxESS serial. |
| `site.vpp.foxess_api_key` | environment-reference string | required | Associated FoxESS credential reference. |
| `site.vpp.axle_api_key` | environment-reference string | required | Axle account credential reference. |
| `site.vpp.charge_power_w` | nonnegative number | required | Charge power limit in watts. |
| `site.vpp.discharge_power_w` | nonnegative number | required | Discharge power limit in watts. |
| `site.vpp.min_soc_pct` | number from 0 to 100 | required | Lower SoC bound. |
| `site.vpp.max_soc_pct` | number from 0 to 100 | required | Upper SoC bound, at least the minimum. |
| `site.vpp.remove_event_after_use` | boolean | false | Stored removal policy metadata. The read-only event handler does not remove events. |

[Flex configuration](../backend/src/domain/flex.rs), [VPP settings](../backend/src/domain/site.rs),
[tariff configuration](../backend/src/domain/cost.rs), [interlocks](plugins/energy-provider.md).

### Alerts

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `alerts` | table | defaults below | Thresholds used by the live evaluator. |
| `alerts.cell_over_voltage_mv` | number | 4200 | High cell voltage threshold in mV. |
| `alerts.cell_critical_over_voltage_mv` | number | 4300 | Critical high voltage in mV. |
| `alerts.cell_under_voltage_mv` | number | 2800 | Low voltage threshold in mV. |
| `alerts.cell_critical_under_voltage_mv` | number | 2500 | Critical low voltage in mV. |
| `alerts.cell_voltage_deviation_mv` | number | 100 | Maximum cell voltage spread in mV. |
| `alerts.over_temperature_c` | number | 50 | High temperature threshold in °C. |
| `alerts.under_temperature_c` | number | -25 | Low temperature threshold in °C. |
| `alerts.soh_low_pct` | number | 25 | Low state-of-health threshold in percent. |
| `alerts.balancing_active_cells` | number | 1 | Count at which balancing is flagged. |
| `alerts.charge_limit_reached_w` | number | 0 | Available charge power at or below which the limit is flagged. |
| `alerts.discharge_limit_reached_w` | number | 0 | Available discharge power at or below which the limit is flagged. |
| `alerts.battery_empty_soc_pct` | number | 0 | Empty SoC threshold in percent. |
| `alerts.battery_full_soc_pct` | number | 100 | Full SoC threshold in percent. |
| `alerts.stale_after_ms` | integer | 300000 | Time without usable data before staleness. |
| `site.alert_rules` | array of tables | empty | Editable rule definitions. Rule-trigger evaluation and delivery are stubbed. |
| `site.alert_rules.id` | string | required | Rule ID. |
| `site.alert_rules.name` | string | required | Display label. |
| `site.alert_rules.enabled` | boolean | true | Stored rule enable state. |
| `site.alert_rules.trigger` | table | required | Trigger definition. |
| `site.alert_rules.trigger.type` | `soc_low`, `offline`, `fault` | required | Trigger discriminator. |
| `site.alert_rules.trigger.pct` | number | required for `soc_low` | Battery SoC threshold. |
| `site.alert_rules.trigger.minutes` | unsigned integer | required for `offline` | Offline duration. |
| `site.alert_rules.channels` | array of tables | empty | Destination channel definitions. |
| `site.alert_rules.channels.type` | `whats_app`, `email`, `webhook` | required | Channel discriminator. |
| `site.alert_rules.channels.number` | E.164 string | required for `whats_app` | Destination phone number. |
| `site.alert_rules.channels.address` | string | required for `email` | Destination email. |
| `site.alert_rules.channels.url` | HTTP(S) URL string | required for `webhook` | Destination URL. |

[Alerts and thresholds](../backend/src/domain/alert_codes.rs), [rule
schemas](../backend/src/domain/alerts.rs).

## Sidecar files

`users.toml` can also carry the same `auth` and deprecated `tailnet` tables shown above. A missing
sidecar is supported. Put `[cf_access]` in the main config or the sidecar. The main table takes
precedence. The Admin editor writes `[[users]]` to the sidecar and applies those changes live.
Edit the auth and verification settings in the file and restart. In network mode a trusted
loopback proxy can use Cloudflare Access identity,
and admin CIDRs grant administrators independently of email. `site-secrets.toml` is owned by the
backend and written atomically during Octopus credential edits. [Auth
config](../backend/src/adapters/auth.rs), [Access
verification](../backend/src/adapters/cf_access.rs), [secret
store](../backend/src/adapters/site_secrets.rs).

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `cf_access` | table | absent | Optional Cloudflare Access identity verification. |
| `cf_access.team_domain` | hostname string | required | Cloudflare Access team domain for JWT validation. |
| `cf_access.aud` | string | required | Allowed JWT audience. |
| `cf_access.account_id` | string | unset | Cloudflare account ID for optional policy synchronization. |
| `cf_access.app_id` | string | unset | Access application ID for synchronization. |
| `cf_access.trust_unverified_headers` | boolean | false | Development-only trust of the unverified email header via the trusted loopback path. |
| `users` | array of tables | empty | Role and site scope per email. |
| `users.email` | string | required | Identity used for lookup. |
| `users.role` | `site_owner`, `read_only`, `admin` | required | An `admin` identity row cannot grant administrator permissions. |
| `users.sites` | array of strings | empty | Site scope. `*` selects all sites when present. |
| `sites` | map in `site-secrets.toml` | empty | Backend-owned Octopus credentials keyed by site ID. |
| `sites.<id>.octopus_api_key` | string | required for a stored site entry | Backend-managed credential, written through the scoped Octopus setup or key API. |

When optional Cloudflare sync is enabled, `CF_API_EMAIL` and `CF_API_KEY` provide the credentials.
[Cloudflare sync adapter](../backend/src/adapters/cf_access_admin.rs).

## Environment variables

| Variable | Description |
| --- | --- |
| `BESS_CONFIG` | Explicit main TOML path, equivalent to `--config`. |
| `BESS_CONFIG_DIR` | Directory searched for `config.toml` after the working-directory file. |
| `BESS_DATA_DIR` | Data directory override, equivalent to `--data-dir`. |
| `BESS_BIND` | Listener override, equivalent to `--bind`. |
| `BESS_IMAGE` | Release image used by the Compose dashboard service. |
| `BESS_PORT` | Host loopback port for Compose. Defaults to 8080. |
| `BESS_UID`, `BESS_GID` | Dashboard service UID and GID in Compose. Both default to 65532. |
| `CF_API_EMAIL`, `CF_API_KEY` | Optional Cloudflare Access allow-list synchronization credentials. |
| `RUST_LOG` | Application log filter. Defaults to info. |
| `BESS_ALLOWED_HOSTS` | Comma-separated list of additional hostnames allowed in the HTTP `Host` header. |
| `BESS_ALLOWED_ORIGINS` | Comma-separated list of additional browser origins allowed for cross-origin requests. |
| `BESS_SHADOW` | Set to `1` to enable shadow mode and separate history by instance tag. |
| `BESS_STATIC_DIR` | External UI directory used when `server.ui_dir` is unset. |
| `BESS_HISTORY_URL` | InfluxDB URL queried by `bess-decision-diff`. Defaults to `http://127.0.0.1:8086`. |
| `BESS_HISTORY_DB` | InfluxDB database queried by `bess-decision-diff`. Defaults to `bess`. |
| `BESS_SIM_CONFIG` | TOML configuration file for `bess-sim`. Defaults to the bundled fixture. |
| `BESS_SIM_SITE` | Site ID to simulate. Required when the simulator configuration contains multiple Octopus sites. |
| `BESS_SIM_CAPACITY_KWH` | Positive battery capacity in kWh for the simulator’s seeded soak runs. Defaults to `48`. |

[Shadow settings](../backend/src/ports/mod.rs), [HTTP policy](../backend/src/adapters/http_guard.rs).
