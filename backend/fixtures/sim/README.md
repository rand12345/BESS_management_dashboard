# Simulation fixtures

| File | Replay input |
|---|---|
| `site-a-telemetry-5min.csv` | Five-minute telemetry means and cumulative grid energy |
| `site-a-scheduler-observed.jsonl` | Scheduler changes, including external removal and restoration of groups |
| `octopus-saving-sessions.json` | Saving Sessions events used for booking and scheduler replay |
| `octopus-state-legacy.json` | Durable state with a dry-run decision that predates the `decided_dry_run` field |
| `octopus-joined-results.json` | Settled events with status, energy deltas, baseline consumption and rewards |
| `sites.toml.fixture` | Synthetic simulator policy and devices for offline runs |

The calibration uses a battery capacity estimate near 48 kWh and observed charge,
discharge and grid import limits of 10.5, 11 and 17 kW, respectively. Replay
economics use 6.57 p/kWh during the 23:30–05:30 local tariff window, 29.84 p/kWh
outside it and a standing charge of 66.38 p/day.

The simulator injects FoxESS error 41203 (operation timeout), 41935 (device
offline) and HTTP 504 (gateway timeout). The separate scheduler-overlap error
comes from the adapter's own pre-write validation.

The simulator uses the bundled fixture configuration by default. Set
`BESS_SIM_CONFIG` to explicitly select a different configuration file. Set
`BESS_SIM_SITE` to the site ID when that configuration contains multiple Octopus
policies.
