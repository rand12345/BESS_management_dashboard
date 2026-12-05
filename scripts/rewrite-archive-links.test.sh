#!/usr/bin/env bash
set -euo pipefail

script_dir=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
rewrite=$script_dir/rewrite-archive-links.sh
scratch=$(mktemp -d "${TMPDIR:-/tmp}/archive-links-test.XXXXXXXX")
trap 'rm -rf -- "$scratch"' EXIT

export GITHUB_REPOSITORY=example/repo GITHUB_REF_NAME=v0.0.0
base=https://github.com/$GITHUB_REPOSITORY
blob=$base/blob/$GITHUB_REF_NAME
tree=$base/tree/$GITHUB_REF_NAME
mkdir -p "$scratch/stage/packaging/linux" "$scratch/stage/config/examples"
cd -- "$scratch/stage"
touch CHANGELOG.md LICENSE-MIT .env.example packaging/linux/install.sh
cat > README.md <<'EOF'
[Upgrade guide](../docs/upgrading.md)
[Rollback](../docs/upgrading.md#rollback)
[Root-relative guide](/docs/upgrading.md)
[Documentation directory](../docs)
[Project README](../README.md)
[Site](https://example.org/guide#install)
[Email](mailto:dev@example.org)
[On this page](#install)
[Changes](../CHANGELOG.md#unreleased)
[License](<../LICENSE-MIT> "MIT license")
[Configs](../config/examples/)
[Environment](../.env.example)
[Installer][linux]
[linux]: linux/install.sh

`[Example](../unchanged.md)`
```
[Example](../unchanged.md)
```
EOF
cp README.md packaging/README.md

for readme in README.md packaging/README.md; do
    case $readme in
        README.md) root='' installer=packaging/linux/install.sh ;;
        *) root=../ installer=linux/install.sh ;;
    esac
    cat > "$scratch/expected" <<EOF
[Upgrade guide]($blob/docs/upgrading.md)
[Rollback]($blob/docs/upgrading.md#rollback)
[Root-relative guide]($blob/docs/upgrading.md)
[Documentation directory]($tree/docs)
[Project README]($blob/README.md)
[Site](https://example.org/guide#install)
[Email](mailto:dev@example.org)
[On this page](#install)
[Changes](${root}CHANGELOG.md#unreleased)
[License](<${root}LICENSE-MIT> "MIT license")
[Configs](${root}config/examples/)
[Environment](${root}.env.example)
[Installer][linux]
[linux]: $installer

\`[Example](../unchanged.md)\`
\`\`\`
[Example](../unchanged.md)
\`\`\`
EOF
    bash "$rewrite" "$readme" packaging "$base"
    diff -u "$scratch/expected" "$readme"
    bash "$rewrite" --check "$readme"
done

touch "$scratch/outside.md"
for link in missing.md ../outside.md; do
    printf '[Broken](%s)\n' "$link" > broken.md
    result=0
    output=$(bash "$rewrite" --check broken.md 2>&1) || result=$?
    [[ $result == 1 && $output == "broken.md: broken archive link: $link" ]]
done
printf 'Archive link rewrite self-test passed.\n'
