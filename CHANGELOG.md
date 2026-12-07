# Changelog

This project follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-07

### Added

- Self-hosted binary with an embedded web UI, REST API, WebSocket telemetry and a read-only simulated demo.
- Fleet and site views with live energy flow, SQLite history, power charts and device alerts.
- FoxESS Cloud, Modbus TCP and MQTT telemetry adapters. FoxESS Cloud also supports scheduler control.
- Octopus Energy flexibility automation, read-only Axle events, and cost reports with optional Ollama, OpenAI-compatible or Anthropic narratives.
- Network-mode authorization with role and site scoping.
- Example configs, plugin registries and guides, and CLI commands for setup, validation, health and online SQLite backup.
- Linux x86-64 and ARM64 and Windows x86-64 release packaging, systemd and Windows service installers, and a multi-architecture container image.
