# Energy costs, tariffs and reporting

`LedgerJob` fills half-hour `EnergySlot` rows from cumulative telemetry and reconciles them
with cached tariff rates, meter data and provider event evidence. It persists slots through
the history port. Later meter readings and event updates can trigger recomputation.
[Ledger job](../../backend/src/app/cost_ledger.rs), [cost inputs](../../backend/src/adapters/cost_octopus.rs),
[history port](../../backend/src/ports/mod.rs).

```mermaid
flowchart LR
    T["Inverter telemetry"] --> J["LedgerJob"]
    O["Octopus rates and meter import"] --> J
    E["Flexibility events"] --> J
    J --> H["HistoryStore"]
    H --> R["Plant report"]
    R --> U["ReportsPage and CSV export"]
```

`counter_slots` derives interval data from cumulative series. `price_slot` prices using
tariffs and eligible event evidence. `aggregate` computes the cost comparison and carries
coverage information so absent inputs can remain absent in the report. The REST layer combines
cost with field statistics and alert counts, then serializes JSON or CSV.
[Cost domain](../../backend/src/domain/cost.rs), [report builder](../../backend/src/adapters/rest_api.rs),
[report rendering](../../frontend/src/pages/ReportsPage.tsx).

The ledger tests cover slot reconciliation. Offline report tests use sanitized responses and
expected totals. [Ledger tests](../../backend/src/app/cost_ledger/tests.rs),
[cost report tests](../../backend/src/adapters/cost_report_tests.rs),
[fixture provenance](../../backend/tests/fixtures/PROVENANCE.md).
See [Reports and alerts](../user-guide.md#reports-and-alerts).
