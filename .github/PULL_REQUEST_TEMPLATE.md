## Change

Describe the change, its impact, and any related issue.

## Verification

List the checks you ran and their results.

- [ ] Added regression tests for changed behavior and ran the relevant Rust, Vitest and Playwright suites.
- [ ] Ran the PII gate and offline link checker successfully.
- [ ] Introduced no Clippy warnings and formatted only the Rust lines I touched.
- [ ] Updated API docs and `openapi.yaml` for route changes, and `docs/configuration.md` and example configs for configuration changes, where applicable.
- [ ] Preserved scheduler interlocks, refusal semantics and the fitted-page UI contract, where applicable.
- [ ] Used a Conventional Commits title and updated the unreleased changelog for user-facing changes, where applicable.
