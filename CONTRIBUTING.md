# Contributing

See the [Code of Conduct](CODE_OF_CONDUCT.md) for community standards and the [security policy](SECURITY.md) for private vulnerability reporting.

## Set up

Install stable Rust through rustup, Node.js 22, Python 3, Git, Bash, Gitleaks and ExifTool. In a checkout, install frontend dependencies and Chromium from `frontend/`.

```sh
npm ci
npx playwright install chromium
```

[AGENTS.md](AGENTS.md) has the project map and exact build, dev, lint and test commands.

Long soak tests are marked `#[ignore]`. From `backend/`, run `cargo test --release -- --ignored <name>`. The 30-day soak runs all 10 seeds by default. To select a shard, set `BESS_SOAK_SHARD=<index>/<count>`. CI uses five shards, with seeds 0 and 5 in `BESS_SOAK_SHARD=0/5`, for example.

## PII checks

From the root, run `bash scripts/install-hooks.sh` to install or update the repository’s PII hooks. You can use your own public email as your Git identity. Run `bash scripts/pii-gate.sh --tree` to check working-tree content.

`bash scripts/pii-gate.sh --history` audits all local refs. Add `--range HEAD` to check only history reachable from the current checkout, as CI does, or use `--range origin/main..HEAD` to check commits beyond the local `origin/main` ref. The PowerShell entry point (`scripts/pii-gate.ps1`) uses the same arguments and checks through Bash.

Maintainers can set `PII_DENYLIST` to a private file with one literal per line. The gate checks those literals case-insensitively in staged content and the next author and committer identities at pre-commit, in the message at commit-msg, and in historical content, commit identities and messages, and annotated tag names, identities, and messages during history scans and pre-push. To audit identities across all refs before release, run `bash scripts/pii-gate.sh --history --strict-identities` with the denylist configured. Strict mode limits email identities to `.invalid` domains and GitHub noreply addresses, including bot and web-flow identities. `PII_STRICT_IDENTITIES=1` also enables strict mode for the hooks.

## Workflow and review

1. Use the matching issue form for a bug, feature or new hardware driver. For a new integration, describe the device or service, available documentation and what you can verify. Sanitize logs and fixture captures before sharing.
2. Keep changes focused. Develop against the local simulator or sanitized fixtures. Follow the scheduler interlocks and fitted-page rules in [AGENTS.md](AGENTS.md#hard-rules).
3. Add regression tests for changed behavior. Run Rust tests and Clippy, frontend lint, type checking and Vitest, and Playwright against the release binary as documented in [AGENTS.md](AGENTS.md#build-lint-and-test). Run the PII gate and link checker and update docs, examples and the changelog where applicable.
4. Use Conventional Commits for commit subjects and PR titles. In the PR, explain the impact, link the issue if applicable, and report the checks you ran. Include sanitized before and after screenshots for visible changes when useful.
5. Maintainers review correctness, tests, privacy and any effects on live equipment. Address review comments in the PR and keep the required checks passing before merge.

## Contribution licence

The project is dual licensed under the [MIT License](LICENSE-MIT) or [Apache License 2.0](LICENSE-APACHE) at the recipient’s option. No contributor licence agreement is required. As in Apache-2.0 §5, unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in the project is under the project’s licence terms, without any additional terms or conditions.
