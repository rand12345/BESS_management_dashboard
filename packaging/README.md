# Native installation

Download the archive for your operating system and architecture from the repository’s Releases page and extract it. Verify it against the same release’s `SHA256SUMS` before installing. Linux installers require Bash and the standard GNU utilities. Windows service installation requires an elevated PowerShell 7.4 or newer.

## Linux

```sh
sudo bash packaging/linux/install.sh
systemctl status bess-dashboard
```

The system installer puts the binary in `/usr/local/bin`, configuration in `/etc/bess-dashboard`, and history in `/var/lib/bess-dashboard`. It starts a systemd service under the `bess` account. Put environment values in `/etc/bess-dashboard/.env` and restart the service after changes. Diagnostics are available with `journalctl -u bess-dashboard`.

For a manual install without systemd, pass `--no-systemd`. The installer lays out the same files. Start the program yourself as `bess` with the config and data paths above. For a personal install, run `bash packaging/linux/install.sh --user`. The binary goes to `~/.local/bin`. Configuration and data use your XDG directories, and you run `bess-dashboard run` yourself.

To upgrade, extract the new archive and run its installer with the same options. The installer preserves configuration, environment files, and history. To remove the binary and unit, run the installer with `--uninstall` and the same scope flags. Add `--purge` to remove the configuration and data directories as well. The dedicated system account is retained.

## Windows

```powershell
.\packaging\windows\install.ps1
Get-Service bess-dashboard
```

The binary goes to `%ProgramFiles%\bess-dashboard`. Keep `config.toml` and the SQLite files in `%ProgramData%\bess-dashboard`. The installer starts an automatic Windows service under the built-in LocalService account, with access to that directory. Make any environment variables required by the configuration available to the service process before restarting it.

To upgrade, extract the latest Windows archive and run its installer. Installation preserves existing configuration and history. Run `.\packaging\windows\install.ps1 -Uninstall` to remove the service and executable. The data directory is retained.

## Upgrading

Follow the [upgrade guide](../docs/upgrading.md) to back up, validate, verify and roll back an
existing installation.

## Release validation

Release, installer-test and Docker builds remap source paths to `/build`, `/cargo` and `/rustup` with `scripts/release-rustflags.sh`, and CI checks their binaries with `scripts/check-binary-paths.sh`.

The release workflow runs the extracted Linux ARM64 archive on GitHub’s standard `ubuntu-24.04-arm` runner. Set the repository variable `BESS_ARM_RUNNER` to `qemu` if that runner is unavailable for your repository.

Set the `IMAGE_NAME` GitHub Actions repository variable in forks and staging repositories to avoid colliding with the main `bess-dashboard` package. GHCR packages published by the workflow are private by default. After the first release of an image intended for public use, a maintainer must set its visibility to Public in the GitHub package settings so `docker pull` works anonymously.

In a fork or staging repository with a self-hosted runner, set `CI_LINUX_RUNNER` to a JSON runner selector such as `["self-hosted","ci"]` to route the Linux CI and release jobs there, including the ARM64 release smoke test. Only push events (including `v*` release tags) and workflow dispatches by actors other than `dependabot[bot]` can use the override. Pull requests use GitHub-hosted runners. Set `CI_WINDOWS` to `false` to omit the Windows CI and release matrix legs and the Windows release archive. Leave both variables unset to use the default GitHub-hosted matrix.
