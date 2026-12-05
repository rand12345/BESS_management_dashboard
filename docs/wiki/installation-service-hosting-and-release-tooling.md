# Installation, service hosting and release tooling

The release workflow builds the frontend once and embeds it in the native platform archives
and container image. The container build can reuse those assets through its UI stage.
Archive staging pairs each executable with the platform installer and rewrites README
links at the release tag. [Release workflow](../../.github/workflows/release.yml),
[Dockerfile](../../Dockerfile), [archive link rewriter](../../scripts/rewrite-archive-links.sh).

The Linux installer configures a systemd unit that starts the regular runtime. The Windows
installer registers the `service run` entry point. The Windows service adapter reports
status to the service manager and passes its stop signal to the common runtime. Compose
passes runtime settings and mounts config and data around the same dashboard entry point.
[Linux installer](../../packaging/linux/install.sh), [unit](../../packaging/linux/bess-dashboard.service),
[Windows installer](../../packaging/windows/install.ps1), [service host](../../backend/src/windows_service_host.rs),
[Compose](../../docker-compose.yml).

Smoke scripts start or exercise a demo and verify the embedded UI and HTTP boundary.
The installer test covers native Linux package lifecycle in a container. CI tests the
binary-path guard and archive link rewrite before those checks are used in release.
[Unix smoke](../../scripts/smoke.sh), [Windows smoke](../../scripts/smoke.ps1),
[installer test](../../packaging/linux/test-install.sh), [CI](../../.github/workflows/ci.yml).
For procedures see [releasing](../releasing.md), [installing from a package](../../packaging/README.md)
and [upgrading](../upgrading.md).
