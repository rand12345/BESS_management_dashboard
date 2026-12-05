# Repository instructions

Read [AGENTS.md](../AGENTS.md) before changing this repository.
Follow the scoped [backend](../backend/AGENTS.md) and [frontend](../frontend/AGENTS.md) instructions for the tree you edit.

- Keep real configs, secrets, serials, addresses, IPs and personal data out of commits. Reference secrets with `${ENV_VAR}`.
- Redact identifying values from real third-party captures and label unverified fixtures.
- Preserve scheduler dry-run defaults, interlocks and refusal semantics. Cover interlock changes with tests.
- Format only the Rust lines you touch. Keep pages and regions fitted without scrolling.
- Run the required tests and PII gate. Update API and config docs and examples with corresponding changes.
