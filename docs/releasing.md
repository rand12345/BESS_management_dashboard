# Releasing

This guide is for maintainers publishing the dashboard. Installation and rollback are covered
in the [package guide](../packaging/README.md) and [upgrade guide](upgrading.md).

## Prepare a version

1. Choose the next Semantic Versioning version. Set its core version in
   [backend/Cargo.toml](../backend/Cargo.toml) and [frontend/package.json](../frontend/package.json)
   and keep the dependency lockfiles in sync. Follow the versioned headings in
   [CHANGELOG.md](../CHANGELOG.md).
2. Add notes under the versioned changelog heading before tagging. The workflow looks up
   the full version first, then falls back to the core version for a candidate. It fails
   without non-empty notes.
3. Run [CI checks](development/testing.md#smoke-tests-and-ci) on the release commit. Push a
   candidate tag such as `v0.1.0-rc.1` to start the release workflow. GitHub marks it as a
   prerelease and the container gets only the full candidate version tag.
4. [Verify the downloaded candidate](#verify-a-candidate). Update the changelog release date
   and publish the final tag, such as `v0.1.0`, from the intended release commit. Verify the
   final artifacts from that run too.

[Version validation, release notes and tags](../.github/workflows/release.yml).

## Release outputs

| Output | Workflow behaviour |
| --- | --- |
| Linux archives | Build static musl `tar.gz` archives for x86-64 and ARM64. |
| Windows archive | Builds a Windows x86-64 MSVC ZIP unless `CI_WINDOWS` is set to `false`. |
| GitHub release | Attaches the archives and `SHA256SUMS`. Each archive contains the binary with embedded UI, examples, licenses, changelog and its platform installer. The workflow smoke-tests the extracted archives before publishing. |
| Container image | Publishes a GHCR image index for `linux/amd64` and `linux/arm64`. Stable releases update the full version, minor version and `latest` tags, and update the major tag when the major version is above zero. |

[Release workflow](../.github/workflows/release.yml), [container build](../Dockerfile).

## Path remapping and archive links

Build distributable native binaries through [release-rustflags.sh](../scripts/release-rustflags.sh).
It remaps the workspace, Cargo home and rustup home to `/build`, `/cargo` and `/rustup`. On
Windows it adds both native and mixed-separator prefixes. The workflow runs
[check-binary-paths.sh](../scripts/check-binary-paths.sh) against each binary before packaging.
The [Dockerfile](../Dockerfile) runs the same wrapper for the container build.

The workflow stages copies of the package README at the archive root and under `packaging/`.
[rewrite-archive-links.sh](../scripts/rewrite-archive-links.sh) keeps links to included files
relative to each copy and rewrites repository-only links to the release tag, retaining anchors
and query strings. It rejects broken remaining relative links. Verify changes with
`bash scripts/rewrite-archive-links.test.sh` and `bash scripts/check-binary-paths.test.sh`.
[Archive staging](../.github/workflows/release.yml).

## Verify a candidate

1. Download all archives and `SHA256SUMS` from the candidate's GitHub Release into one directory.
   For example, set `TAG` to the release tag and use
   `gh release download "$TAG" --dir ./candidate` from the repository. In that directory
   use `sha256sum -c SHA256SUMS` or `shasum -a 256 -c SHA256SUMS` before extraction.
2. Extract every archive. From the source checkout run
   `bash scripts/check-binary-paths.sh <extracted-binary>` for each Linux binary and the
   Windows `bess-dashboard.exe`. Use Git Bash on Windows if checking there. Confirm
   `--version` reports the intended version and commit, and check the archive README links.
3. Run `bash scripts/smoke.sh <extracted-binary>` for Linux on x86-64 and ARM64. Use
   a matching Linux host or the release workflow's emulation approach. Run
   `./scripts/smoke.ps1 -Binary <extracted-bess-dashboard.exe>` on Windows when that ZIP is
   part of the release. The Windows script also supports `-TestService`.
4. Set `IMAGE` to the full GHCR image reference with the candidate version tag. Inspect available
   platforms with `docker buildx imagetools inspect "$IMAGE"`, then pull and run each platform
   on a compatible runtime. Set `PLATFORM` to each of `linux/amd64` and `linux/arm64`.

   ```sh
   docker pull --platform "$PLATFORM" "$IMAGE"
   docker run -d --name bess-candidate --platform "$PLATFORM" "$IMAGE"
   ```

   When `docker ps` reports the container is healthy, run the checks below. Use
   `docker logs bess-candidate` if startup fails.

   ```sh
   docker exec bess-candidate bess-dashboard healthcheck
   docker cp bess-candidate:/usr/local/bin/bess-dashboard "./candidate/bess-dashboard-${PLATFORM##*/}"
   bash scripts/check-binary-paths.sh "./candidate/bess-dashboard-${PLATFORM##*/}"
   docker stop bess-candidate
   docker rm bess-candidate
   ```

[Release smoke matrix](../.github/workflows/release.yml), [Unix smoke](../scripts/smoke.sh),
[Windows smoke](../scripts/smoke.ps1), [container smoke](../.github/workflows/ci.yml).

## Repository variables

| Variable | Effect |
| --- | --- |
| `CI_LINUX_RUNNER` | JSON runner selector for non-Windows CI and release jobs. For example, `["self-hosted","ci"]`. The runner expressions allow the override for eligible push or dispatch events except Dependabot. Pull requests use hosted runners. The release workflow itself is triggered by tags. |
| `CI_WINDOWS` | Set to the string `false` to omit Windows CI and release matrix legs and the Windows archive. Windows legs otherwise use the hosted Windows runner. |
| `IMAGE_NAME` | Sets the GHCR package basename. The default is `bess-dashboard`. The workflows validate lowercase letters, digits and single separators. This setting does not select a runner. |
| `BESS_ARM_RUNNER` | Set to `qemu` to select the default x86-64 hosted runner for ARM64 release smoke when using the hosted matrix. The smoke job invokes emulation when needed. |

[CI runner expressions](../.github/workflows/ci.yml), [release runner expressions](../.github/workflows/release.yml).

## Container package visibility and retention

After the first publication, open the container package under the GitHub owner or organisation's
**Packages** tab. In **Package settings**, use **Danger Zone → Change visibility → Public** and
confirm the package name. This change is permanent. Check anonymous pulls for both platforms
from a client without stored registry credentials. The public repository and the container
package have separate visibility settings.

**Never delete untagged container versions wholesale.** A multi-architecture tag points to an
index whose per-platform manifests can appear as untagged versions. Deleting those versions can
break the tag with `manifest unknown`. Before pruning, inspect the image indexes for tags you
intend to keep and preserve the versions they reference by digest.

To recover a broken tag, open the Actions run for that release and re-run its `docker` image
job. It rebuilds and republishes the index and platform manifests with the original release
version. A stable job also publishes its rolling tags, so review any that a newer release now
owns and restore them from the appropriate newer run if needed. Afterward, inspect the index
and pull both platforms again. [Image publication job](../.github/workflows/release.yml).

## Private vulnerability reporting

In the public repository's GitHub **Settings**, open **Advanced Security** under **Security
and quality** and enable **Private vulnerability reporting**. Confirm **Report a vulnerability**
is available under **Security → Advisories** and that the link in [SECURITY.md](../SECURITY.md)
opens the private reporting form.
