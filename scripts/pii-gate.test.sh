#!/usr/bin/env bash
set -euo pipefail

script_dir=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
gate=$script_dir/pii-gate.sh
scratch=$(mktemp -d "${TMPDIR:-/tmp}/pii-gate-test.XXXXXXXX")
trap 'rm -rf -- "$scratch"' EXIT

unset PII_DENYLIST PII_STRICT_IDENTITIES GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_CONFIG_COUNT
unset GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_NOSYSTEM=1
cases=0

new_repo() {
    cd -- "$scratch"
    mkdir -- "$1"
    cd -- "$1"
    git init -q
    git config user.name 'Claude Code'
    git config user.email 'claude@''anthropic.invalid'
    git config commit.gpgsign false
}

# Model previously imported commit metadata without changing the Git identity.
import_commit_fixture() {
    local tree oid
    tree=$(git write-tree)
    oid=$(
        printf 'tree %s\nauthor %s <%s> 1000000000 +0000\ncommitter %s <%s> 1000000000 +0000\n\n%s\n' \
            "$tree" "${3:-Fixture}" "$1" "${4:-Fixture}" "$2" "${5:-fixture}" |
            git hash-object -w -t commit --stdin
    )
    git update-ref HEAD "$oid"
}

run_check() {
    local expected=$1 label=$2 status=0
    shift 2
    "$@" >"$scratch/result" 2>&1 || status=$?
    if [[ "$status" != "$expected" ]] || { [[ -n "$label" ]] && ! grep -Fq -- "$label" "$scratch/result"; }; then
        printf 'Unexpected result in %s (exit %s; expected %s and %s)\n' \
            "${PWD##*/}" "$status" "$expected" "$label" >&2
        cat -- "$scratch/result" >&2
        exit 1
    fi
    cases=$((cases + 1))
}

run_gate() {
    local expected=$1 label=$2
    shift 2
    run_check "$expected" "$label" bash "$gate" "$@"
}

check_violation() {
    local name=$1 sample=$2 rule=$3
    new_repo "$name"
    printf 'fixture header\n%s\n' "$sample" >fixture.toml
    git add fixture.toml
    run_gate 1 "fixture.toml:2: $rule" --staged
    if grep -Fq -- "$sample" "$scratch/result"; then
        printf 'The gate exposed a full match in %s\n' "$name" >&2
        exit 1
    fi
}

new_repo clean
printf '%s\n' 'loopback=127.0.0.1' 'bind=0.0.0.0' \
    'addresses=192.0.2.1,198.51.100.2,203.0.113.3' \
    'edge=100.63.255.255,100.128.0.0,172.15.255.255,172.32.0.0' \
    'addresses=dev@example.com,dev@example.org,dev@example.net,dev@example.invalid' >README.md
printf 'ignored.toml\n' >.gitignore
printf '%s%s\n' 'private=10.' '12.34.56' >ignored.toml
run_gate 0 'zero hits'
mkdir -p docs
printf '%s%s\n' 'admin_cidr = "100.' '64.0.0/10"' >docs/configuration.md
git add .
run_gate 0 'zero hits' --staged
import_commit_fixture 'gate@example.invalid' '123+tester@''users.noreply.github.com'
run_gate 0 'zero hits' --history

check_violation ipv4-10 "10.""12.34.56" 'private IPv4'
check_violation ipv4-172 "172.""20.1.2" 'private IPv4'
check_violation ipv4-192 "192.""168.50.2" 'private IPv4'
check_violation cgnat "100.""122.9.3" 'private IPv4'
check_violation email "test.person+gate@""mail.example.com" 'email address'
check_violation home-mac "/Users/""gate-fixture/dashboard" 'absolute home path'
check_violation home-linux "/home/""gate-fixture/dashboard" 'absolute home path'
check_violation home-windows 'C:\Users\''gate-fixture\dashboard' 'absolute home path'
check_violation tailnet "machine.tail.""ts.net" 'Tailscale hostname'
check_violation mpan "987654""3210123" 'MPAN-like number'
check_violation octopus "A-0123""ABCD" 'Octopus account number'
check_violation pem "-----BEGIN RSA ""PRIVATE KEY-----" 'PEM private key'

new_repo private-denylist
printf '%s\n\n' 'SYNTHETIC-PRIVATE-LITERAL' >"$scratch/denylist"
export PII_DENYLIST="$scratch/denylist"
printf '%s\n' 'synthetic-private-literal' >untracked.txt
run_gate 1 'untracked.txt:1: private denylist' --tree
mv untracked.txt synthetic-private-literal.txt
run_gate 1 '[redacted path]:1: sensitive file path' --tree
if grep -iq 'synthetic-private-literal' "$scratch/result"; then exit 1; fi
unset PII_DENYLIST

new_repo public-reference
public_owner=rand"12345"
printf '%s\n' "$public_owner" >"$scratch/denylist"
export PII_DENYLIST="$scratch/denylist"
printf '[Public home](https://github.com/%s/BESS_management_dashboard)\n' "$public_owner" >README.md
run_gate 0 'zero hits' --tree
printf '[Another project](https://github.com/%s/BESS_management_dashboard_other)\n' "$public_owner" >>README.md
run_gate 1 'README.md:2: private denylist' --tree
unset PII_DENYLIST

new_repo binary
printf 'prefix\000hidden=%s%s\n' '10.' '12.34.56' >blob.bin
git add blob.bin
run_gate 1 'blob.bin:1: private IPv4' --staged

new_repo staged-and-tree
printf '%s%s\n' '192.' '168.50.2' >tracked.txt
git add tracked.txt
printf 'clean file\n' >tracked.txt
run_gate 1 'tracked.txt:1: private IPv4'
run_gate 0 'zero hits' --tree
git add tracked.txt
git commit -qm clean
printf '%s%s\n' '172.' '22.0.3' >tracked.txt
run_gate 1 'tracked.txt:1: private IPv4'
run_gate 0 'zero hits' --staged
printf 'clean file\n' >tracked.txt
printf '%s%s\n' '172.' '22.0.4' >untracked.txt
run_gate 0 'zero hits'
run_gate 1 'untracked.txt:1: private IPv4' --tree

new_repo mixed-allowlist
mkdir -p docs
printf '%s%s %s%s\n' 'admin_cidr = "100.' '64.0.0/10"' 'peer = "10.' '12.34.56"' >docs/configuration.md
git add .
run_gate 1 'docs/configuration.md:1: private IPv4' --staged
[[ $(grep -c 'private IPv4' "$scratch/result") == 1 ]]

new_repo history
printf '%s%s\n' '192.' '168.50.2' >old.txt
git add old.txt
git commit -qm old
git branch archived
git switch -q --orphan clean-branch
printf 'new branch\n' >new.txt
git add new.txt
git commit -qm clean
run_gate 0 'zero hits'
run_gate 1 'old.txt:1: private IPv4' --history
run_gate 0 'zero hits' --history --range HEAD
run_gate 1 'old.txt:1: private IPv4' --history --range archived

new_repo identities
printf 'clean file\n' >data.txt
git add data.txt
import_commit_fixture '49699333+dependabot[bot]@''users.noreply.github.com' 'noreply@''github.com'
run_gate 0 'zero hits' --history
run_gate 0 'zero hits' --history --strict-identities
import_commit_fixture 'coder@''users.noreply.github.com' '123+tester@''users.noreply.github.com'
run_gate 0 'zero hits' --history --strict-identities
GIT_AUTHOR_EMAIL=alice@example.org run_gate 0 'zero hits' --staged
GIT_AUTHOR_EMAIL='alice@[192.0.2.1]' run_gate 0 'zero hits' --staged
GIT_AUTHOR_EMAIL=alice@example.org run_gate 1 'next commit:1: AUTHOR email' --staged --strict-identities
import_commit_fixture '"quoted local"@example.org' 'alice@example.org'
run_gate 0 'zero hits' --history
import_commit_fixture 'alice@example.org' 'alice@example.org'
git branch contributor
run_gate 0 'zero hits' --history
PII_STRICT_IDENTITIES=1 run_gate 1 'author email' --history
grep -Fq 'committer email' "$scratch/result"
if grep -Fq 'alice@example.org' "$scratch/result"; then exit 1; fi
run_gate 0 'zero hits' --staged --strict-identities
run_gate 0 'zero hits' --tree --strict-identities
run_gate 0 'zero hits' --tracked --strict-identities
import_commit_fixture 'not-an-email' 'claude@''anthropic.invalid'
run_gate 1 'author email' --history --range HEAD
run_gate 0 'zero hits' --history --range contributor

printf '%s\n' 'PRIVATE-FIXTURE@example.invalid' >"$scratch/denylist"
export PII_DENYLIST="$scratch/denylist"
import_commit_fixture 'private-fixture@example.invalid' 'private-fixture@example.invalid'
run_gate 1 ':2: private denylist' --history --range HEAD
run_gate 1 ':3: private denylist' --history --range HEAD --strict-identities
GIT_COMMITTER_EMAIL=private-fixture@example.invalid run_gate 1 'next commit:1: private denylist' --staged
if grep -iq 'private-fixture@example.invalid' "$scratch/result"; then exit 1; fi
unset PII_DENYLIST

new_repo commit-metadata
literal=SYNTHETIC-METADATA-LITERAL
printf '%s\n' "$literal" >"$scratch/denylist"
export PII_DENYLIST="$scratch/denylist"
public_email='123+tester@''users.noreply.github.com'
import_commit_fixture "$public_email" "$public_email" 'Alex Example' 'Casey Example'
run_gate 0 'zero hits' --history
run_gate 0 'zero hits' --history --strict-identities
import_commit_fixture "$public_email" "$public_email" "$literal" 'Casey Example'
oid=$(git rev-parse HEAD)
run_gate 1 "commit $oid:2: private denylist [***]" --history --range HEAD
GIT_AUTHOR_NAME="$literal" run_gate 1 'next commit:1: private denylist' --staged
import_commit_fixture "$public_email" "$public_email" 'Alex Example' "$literal"
oid=$(git rev-parse HEAD)
run_gate 1 "commit $oid:3: private denylist [***]" --history --strict-identities
GIT_COMMITTER_NAME="$literal" run_gate 1 'next commit:1: private denylist' --staged

import_commit_fixture "$public_email" "$public_email" Fixture Fixture "mentions ${literal}"
oid=$(git rev-parse HEAD)
run_gate 1 "commit $oid:1: private denylist [***]" --history --range HEAD
if grep -Fqi -- "$literal" "$scratch/result"; then exit 1; fi
private_ip='10.''12.34.56'
import_commit_fixture "$public_email" "$public_email" Fixture Fixture $'Clean subject\n\nPeer: '"$private_ip"
oid=$(git rev-parse HEAD)
run_gate 1 "commit $oid:3: private IPv4 [***]" --history --strict-identities
if grep -Fq -- "$private_ip" "$scratch/result"; then exit 1; fi

anthropic_trailer='Co-Authored-By: Claude <noreply@''anthropic.com>'
signoff="Signed-off-by: Alex Example <$public_email>"
invalid_trailer='Co-authored-by: Casey Example <casey@''fixture.invalid>'
import_commit_fixture "$public_email" "$public_email" Fixture Fixture \
    "$(
        printf 'Clean subject\n\n%s\n' "$anthropic_trailer" "$signoff" "$invalid_trailer"
    )"
run_gate 0 'zero hits' --history --range HEAD
import_commit_fixture "$public_email" "$public_email" Fixture Fixture \
    "Co-authored-by: $literal <$public_email>"
run_gate 1 ':1: private denylist [***]' --history --range HEAD
import_commit_fixture "$public_email" "$public_email" Fixture Fixture \
    'Co-authored-by: Alex Example <alex@''project.invalid.test>'
run_gate 1 ':1: email address [***]' --history --range HEAD
dependabot_email='49699333+dependabot[bot]@''users.noreply.github.com'
dependabot_signoff='Signed-off-by: dependabot[bot] <support@''github.com>'
import_commit_fixture "$dependabot_email" 'noreply@''github.com' 'dependabot[bot]' Fixture \
    "$(
        printf 'build(deps): bump example from 1.0 to 1.1\n\n%s\n%s\n' \
            "$dependabot_signoff" "Co-authored-by: dependabot[bot] <$dependabot_email>"
    )"
run_gate 0 'zero hits' --history --strict-identities

new_repo annotated-tags
git commit -qm base --allow-empty
git tag -am "$literal" annotated
tag_oid=$(git rev-parse annotated)
run_gate 1 "tag $tag_oid:1: private denylist [***]" --history
run_gate 1 "tag $tag_oid:1: private denylist [***]" --history --range HEAD --strict-identities
if grep -Fqi -- "$literal" "$scratch/result"; then exit 1; fi
git commit -qm next --allow-empty
run_gate 0 'zero hits' --history --range HEAD^..HEAD
GIT_COMMITTER_NAME="$literal" git tag -am clean sensitive-tagger
tag_oid=$(git rev-parse sensitive-tagger)
run_gate 1 "tag $tag_oid:4: private denylist [***]" --history --range HEAD^..HEAD
git tag -am "$anthropic_trailer" "$literal"
tag_oid=$(git rev-parse "$literal")
run_gate 1 "tag $tag_oid:3: private denylist [***]" --history --range HEAD^..HEAD
git tag -am clean alias-target HEAD^
tag_oid=$(git rev-parse alias-target)
git update-ref "refs/tags/alias-$literal" "$tag_oid"
run_gate 1 "tag $tag_oid:1: private denylist [***]" --history --range HEAD^
unset PII_DENYLIST

if command -v exiftool >/dev/null 2>&1; then
    for tag in 'XMP:GPSLatitude=51.5' 'XMP:Creator=Fixture Creator' \
        'PNG:Author=Fixture Author' 'EXIF:OwnerName=Fixture Owner'; do
        new_repo "image-${tag%%=*}"
        cp -- "$script_dir/../frontend/public/icons/icon-192.png" image.png
        exiftool -overwrite_original "-$tag" image.png >/dev/null 2>&1
        git add image.png
        run_gate 1 'image.png:1: image GPS or attribution metadata' --staged
    done
fi

if command -v gitleaks >/dev/null 2>&1; then
    new_repo gitleaks
    printf 'key = "%s%s"\n' 'sk_test_' 'FAKE00000001234567890' >key.txt
    git add key.txt
    run_gate 1 'key.txt:1: gitleaks' --staged
    git commit -qm secret
    git commit -qm inherited --allow-empty
    run_gate 1 'key.txt:1: gitleaks' --history --range HEAD^..HEAD
    git rm -q key.txt
    git commit -qm removed
    run_gate 1 'key.txt:1: gitleaks' --history
    run_gate 0 'zero hits' --history --range HEAD^..HEAD
fi

new_repo hooks
mkdir scripts
cp "$script_dir/"pii-{gate.sh,patterns.awk,allowlist.txt} scripts/
git commit -qm base --allow-empty
base=$(git rev-parse HEAD)
printf '%s%s\n' '10.' '12.34.56' >old.txt
git add old.txt
git commit -qm old
git rm -q old.txt
git commit -qm removed
remote=$(git rev-parse HEAD)
git update-ref refs/remotes/origin/main "$remote"
git commit -qm pushed --allow-empty
pushed=$(git rev-parse HEAD)
zeros=${pushed//?/0}
bash "$script_dir/install-hooks.sh" >/dev/null
cp .git/hooks/pre-push "$scratch/installed-pre-push"
cat >.git/hooks/pre-push <<'HOOK'
#!/usr/bin/env bash
# Installed by scripts/install-hooks.sh
set -e
root=$(git rev-parse --show-toplevel)
exec bash "$root/scripts/pii-gate.sh" --history
HOOK
bash "$script_dir/install-hooks.sh" >/dev/null
cmp -s -- .git/hooks/pre-push "$scratch/installed-pre-push"
sed '/^    args=()/,/^    bash /c\
    bash "$root/scripts/pii-gate.sh" --history --range "$range" </dev/null
' "$scratch/installed-pre-push" >.git/hooks/pre-push
bash "$script_dir/install-hooks.sh" >/dev/null
cmp -s -- .git/hooks/pre-push "$scratch/installed-pre-push"
bash "$script_dir/install-hooks.sh" >/dev/null
run_check 0 '' .git/hooks/pre-push </dev/null
run_check 0 'zero hits' .git/hooks/pre-commit
[[ -x .git/hooks/commit-msg ]]
export PII_DENYLIST="$scratch/denylist"
run_check 1 'commit message:1: private denylist [***]' git commit --allow-empty -m "$literal"
[[ $(git rev-parse HEAD) == "$pushed" ]]
printf 'Clean subject\n\n%s\n' "$anthropic_trailer" >'message file'
run_check 0 'zero hits' .git/hooks/commit-msg 'message file'
run_check 0 'Installed PII' bash "$script_dir/install-hooks.sh"
git tag -am "$literal" rejected-tag "$remote"
tag_oid=$(git rev-parse rejected-tag)
run_check 1 "tag $tag_oid:1: private denylist [***]" .git/hooks/pre-push \
    <<< "refs/tags/rejected-tag $tag_oid refs/tags/rejected-tag $zeros"
git tag -am "$anthropic_trailer" clean-tag "$remote"
tag_oid=$(git rev-parse clean-tag)
run_check 0 'zero hits' .git/hooks/pre-push <<< "refs/tags/clean-tag $tag_oid refs/tags/clean-tag $zeros"
run_check 1 "tag $tag_oid:1: private denylist [***]" .git/hooks/pre-push \
    <<< "refs/tags/clean-tag $tag_oid refs/tags/$literal $zeros"
unset PII_DENYLIST
run_check 0 'zero hits' .git/hooks/pre-push <<< "refs/heads/main $pushed refs/heads/main $remote"
run_check 0 'zero hits' .git/hooks/pre-push <<< "refs/heads/main $pushed refs/heads/new $zeros"
run_check 0 '' .git/hooks/pre-push <<< "(delete) $zeros refs/heads/old $base"
[[ ! -s "$scratch/result" ]]
run_check 1 'old.txt:1: private IPv4' .git/hooks/pre-push <<PUSH
refs/heads/main $pushed refs/heads/main $remote
refs/heads/main $pushed refs/heads/other $base
PUSH
import_commit_fixture 'alice@example.org' 'alice@example.org'
contributor=$(git rev-parse HEAD)
run_check 0 'zero hits' .git/hooks/pre-push <<< "refs/heads/main $contributor refs/heads/new $zeros"
PII_STRICT_IDENTITIES=1 run_check 1 'author email' .git/hooks/pre-push <<< "refs/heads/main $contributor refs/heads/new $zeros"
printf '%s%s\n' '10.' '12.34.56' >staged.txt
git add staged.txt
run_check 1 'staged.txt:1: private IPv4' .git/hooks/pre-commit

printf 'PII gate tests passed (%s checks).\n' "$cases"
