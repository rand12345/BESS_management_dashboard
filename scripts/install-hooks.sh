#!/usr/bin/env bash
set -euo pipefail

root=$(git rev-parse --show-toplevel)
cd -- "$root"
hooks_dir=$(git rev-parse --git-path hooks)
case "$hooks_dir" in
    /*|[A-Za-z]:/*) ;;
    *) hooks_dir="$root/$hooks_dir" ;;
esac
mkdir -p -- "$hooks_dir"

hook_content() {
    printf '%s\n' '#!/usr/bin/env bash' \
        '# Installed by scripts/install-hooks.sh' \
        'set -e' \
        "root=\$(git rev-parse --show-toplevel)"
    case "$1" in
        pre-commit) printf '%s\n' "exec bash \"\$root/scripts/pii-gate.sh\" --staged" ;;
        commit-msg) printf '%s\n' 'exec bash "$root/scripts/pii-gate.sh" --message "$1"' ;;
        legacy-pre-push) printf '%s\n' "exec bash \"\$root/scripts/pii-gate.sh\" --history" ;;
        range-pre-push|pre-push)
            cat <<'HOOK'
while read -r local_ref local_sha remote_ref remote_sha; do
    if [[ "$local_sha" =~ ^0+$ ]]; then continue; fi
    if [[ "$remote_sha" =~ ^0+$ ]]; then
        range="$local_sha --not --remotes"
    else
        range="$remote_sha..$local_sha"
    fi
HOOK
            if [[ "$1" == pre-push ]]; then
                cat <<'HOOK'
    args=()
    if [[ "$remote_ref" == refs/tags/* ]]; then
        args=(--pushed-tag "$local_sha" "$remote_ref")
    fi
    bash "$root/scripts/pii-gate.sh" --history --range "$range" "${args[@]}" </dev/null
HOOK
            else
                printf '%s\n' '    bash "$root/scripts/pii-gate.sh" --history --range "$range" </dev/null'
            fi
            printf '%s\n' 'done'
            ;;
    esac
}

upgrade_pre_push=0
for hook in pre-commit commit-msg pre-push; do
    path=$hooks_dir/$hook
    if [[ ! -L "$path" && "$hook" == pre-push && -f "$path" ]] &&
        { hook_content legacy-pre-push | cmp -s -- "$path" - ||
            hook_content range-pre-push | cmp -s -- "$path" -; }; then
        upgrade_pre_push=1
    elif [[ -L "$path" ]] || { [[ -e "$path" ]] && ! hook_content "$hook" | cmp -s -- "$path" -; }; then
        printf 'Existing %s hook differs. Integrate the PII gate into your hook.\n' "$hook" >&2
        exit 1
    fi
done

if ((upgrade_pre_push)); then
    replacement=$(mktemp "$hooks_dir/.pre-push.XXXXXXXX")
    trap 'rm -f -- "$replacement"' EXIT
    hook_content pre-push >"$replacement"
    chmod +rx "$replacement"
    mv -f -- "$replacement" "$hooks_dir/pre-push"
fi

for hook in pre-commit commit-msg pre-push; do
    path=$hooks_dir/$hook
    if [[ ! -e "$path" ]]; then
        (set -o noclobber; hook_content "$hook" >"$path")
    fi
    chmod +x "$path"
done
printf 'Installed PII pre-commit, commit-msg and pre-push hooks.\n'
