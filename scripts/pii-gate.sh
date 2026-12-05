#!/usr/bin/env bash
# Keep these regexes anchored. The first two also apply to message trailers.
allowed_invalid_email='^[^@[:space:]]+@[^@[:space:]]+\.invalid$'
allowed_github_email='^(([0-9]+\+)?[a-z0-9][a-z0-9_-]*(\[bot\])?@users\.noreply\.github\.com|noreply@github\.com)$'
export PII_SCAN_INVALID_EMAIL="$allowed_invalid_email" PII_SCAN_GITHUB_EMAIL="$allowed_github_email"
email_atom="[a-z0-9!#\$%&'*+/=?^_\`{|}~-]+"
quoted_local='"([^"\\[:cntrl:]]|\\[[:print:]])*"'
domain_label='[a-z0-9]([a-z0-9-]*[a-z0-9])?'
domain_literal='\[([^][\\[:cntrl:][:space:]]|\\[[:print:]])+\]'
well_formed_email="^($email_atom(\.$email_atom)*|$quoted_local)@($domain_label(\.$domain_label)*|$domain_literal)\$"

set -u
set -o pipefail
export LC_ALL=C

fail() {
    printf 'PII gate: %s\n' "$1" >&2
    exit 1
}

usage='usage: pii-gate.sh [--tracked|--tree|--staged|--message <file>|--history [--range <git-rev-range>]] [--strict-identities]'
mode=
range=
message_file=
pushed_oid=
pushed_ref=
strict_identities=${PII_STRICT_IDENTITIES:-0}
while (($#)); do
    case "$1" in
        --tracked|--tree|--staged|--history)
            [[ -z "$mode" ]] || fail "$usage"
            mode=$1
            ;;
        --message)
            [[ -z "$mode" && -n "${2:-}" ]] || fail "$usage"
            mode=$1
            case "$2" in
                /*|[A-Za-z]:/*) message_file=$2 ;;
                *) message_file="$PWD/$2" ;;
            esac
            [[ -f "$message_file" && -r "$message_file" ]] || fail 'cannot read the commit message'
            shift
            ;;
        --range)
            [[ -z "$range" && -n "${2:-}" ]] || fail "$usage"
            range=$2
            shift
            ;;
        --pushed-tag)
            # The pre-push hook supplies the object ID and destination ref from Git.
            [[ -z "$pushed_oid" && "${2:-}" =~ ^([0-9a-f]{40}|[0-9a-f]{64})$ &&
                "${3:-}" == refs/tags/* ]] || fail "$usage"
            pushed_oid=$2
            pushed_ref=$3
            shift 2
            ;;
        --strict-identities) strict_identities=1 ;;
        *) fail "$usage" ;;
    esac
    shift
done
mode=${mode:---tracked}
if [[ "$mode" == --history ]]; then
    range=${range:---all}
    [[ "$range" != *[$'\t\r\n']* ]] || fail 'invalid Git revision range'
    IFS=' ' read -r -a revisions <<< "$range"
    [[ -n "${revisions[0]:-}" ]] || fail 'invalid Git revision range'
    for revision in "${revisions[@]}"; do
        case "$revision" in
            --all|--not|--remotes) ;;
            -*) fail 'invalid Git revision range' ;;
        esac
    done
    range=${revisions[*]}
elif [[ -n "$range" || -n "$pushed_oid" ]]; then
    fail "$usage"
fi

script_dir=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd) || exit 1
export PII_SCAN_ALLOWLIST="$script_dir/pii-allowlist.txt"
export PII_SCAN_DENYLIST=
[[ -r "$PII_SCAN_ALLOWLIST" ]] || fail 'cannot read the allowlist'
if [[ -n ${PII_DENYLIST:-} ]]; then
    if command -v cygpath >/dev/null 2>&1; then
        PII_DENYLIST=$(cygpath -au -- "$PII_DENYLIST" 2>/dev/null) ||
            fail 'cannot resolve the configured private denylist'
    fi
    if [[ -f "$PII_DENYLIST" && -r "$PII_DENYLIST" ]]; then
        case "$PII_DENYLIST" in
            /*|[A-Za-z]:/*) PII_SCAN_DENYLIST=$PII_DENYLIST ;;
            *) PII_SCAN_DENYLIST="$PWD/$PII_DENYLIST" ;;
        esac
    else
        fail 'the configured private denylist is unreadable'
    fi
fi

root=$(git rev-parse --show-toplevel 2>/dev/null) || fail 'run inside a Git working tree'
cd -- "$root" 2>/dev/null || fail 'cannot enter the Git working tree'
scratch=$(mktemp -d "${TMPDIR:-/tmp}/pii-gate.XXXXXXXX" 2>/dev/null) || fail 'cannot create scan directory'
trap 'rm -rf -- "$scratch"' EXIT
trap 'exit 1' HUP INT TERM
findings=0
has_exif=0
has_gitleaks=0
if command -v exiftool >/dev/null 2>&1; then has_exif=1; fi
if [[ "$mode" != --message ]]; then
    if command -v gitleaks >/dev/null 2>&1; then
        has_gitleaks=1
    else
        printf 'PII gate: gitleaks is unavailable; skipping secret scan.\n' >&2
    fi
fi

report() {
    PII_SCAN_MODE=location PII_SCAN_PATH="$1" PII_SCAN_LINE="$2" PII_SCAN_LABEL="$3" \
        awk -f "$script_dir/pii-patterns.awk" </dev/null 2>/dev/null || fail 'cannot format a finding'
    findings=1
}

scan_content() {
    local path=$1 source=$2 scan_mode=${3:-content} line=${4:-} result=0
    # Some awk implementations stop a line at a NUL byte. Keep scanning the
    # binary record after that byte without joining the text on either side.
    tr '\000' '\037' 2>/dev/null <"$source" |
        PII_SCAN_MODE="$scan_mode" PII_SCAN_PATH="$path" PII_SCAN_LINE="$line" \
            awk -f "$script_dir/pii-patterns.awk" 2>/dev/null || result=$?
    case "$result" in
        0) ;;
        1) findings=1 ;;
        *) fail 'cannot scan contents' ;;
    esac
}

scan_file() {
    local path=$1 source=$2 kind=${3:-file}
    scan_content "$path" "$source"
    case "$path" in
        *.[pP][nN][gG]|*.[jJ][pP][gG]|*.[jJ][pP][eE][gG]|*.[wW][eE][bB][pP])
            if ((has_exif)) && [[ "$kind" != symlink ]]; then
                # GPS tags occur across EXIF, XMP and other metadata groups.
                if ! exiftool -s -a -G1 "$source" >"$scratch/metadata" 2>/dev/null; then
                    fail 'exiftool could not read an image'
                fi
                if grep -Eiq '^\[[^]]+\][[:space:]]+(GPS[[:alnum:]_]*|[[:alnum:]_]*(Author|Creator|Owner|Artist)[[:alnum:]_]*|By-line)[[:space:]]+:' "$scratch/metadata"; then
                    report "$path" 1 'image GPS or attribution metadata'
                fi
            fi
            ;;
    esac
}

snapshot_file() {
    if ((has_gitleaks)); then
        case "/$2/" in
            *//*|*/./*|*/../*) fail 'invalid path in secret scan' ;;
        esac
        local destination=$1/$2
        { mkdir -p -- "${destination%/*}" && cp -- "$3" "$destination"; } 2>/dev/null ||
            fail 'cannot prepare secret scan'
    fi
}

scan_blob() {
    local oid=$1 path=$2 file_mode=$3 destination=${4:-} kind=file
    git cat-file blob "$oid" >"$scratch/blob" 2>/dev/null || fail 'cannot read a Git blob'
    if [[ "$file_mode" == 120000 ]]; then kind=symlink; fi
    scan_file "$path" "$scratch/blob" "$kind"
    if [[ -n "$destination" ]]; then snapshot_file "$destination" "$path" "$scratch/blob"; fi
}

check_identity() {
    local who=$1 name=$2 address=$3 location=$4 line=$5 result=0
    if [[ -n "$PII_SCAN_DENYLIST" ]]; then
        printf '%s\n' "$name" "$address" |
            PII_SCAN_MODE=identity PII_SCAN_PATH="$location" PII_SCAN_LINE="$line" \
                awk -f "$script_dir/pii-patterns.awk" 2>/dev/null || result=$?
        case "$result" in
            0) ;;
            1) findings=1; return ;;
            *) fail 'cannot scan a Git identity' ;;
        esac
    fi
    # Email domains are case-insensitive. Do not echo the original identity.
    address=$(printf '%s' "$address" | tr '[:upper:]' '[:lower:]')
    if [[ "$address" =~ $allowed_invalid_email || "$address" =~ $allowed_github_email ]] ||
        [[ "$strict_identities" != 1 && "$address" =~ $well_formed_email ]]; then return; fi
    report "$location" "$line" "$who email"
}

scan_history_commits() {
    local oid parents author_name author_email committer_name committer_email author_line
    git log --format='%H%x00%P%x00%an%x00%ae%x00%cn%x00%ce' -z "${revisions[@]}" -- >"$scratch/identities" 2>/dev/null ||
        fail 'cannot list commit identities'
    while IFS= read -r -d '' oid && IFS= read -r -d '' parents &&
        IFS= read -r -d '' author_name && IFS= read -r -d '' author_email &&
        IFS= read -r -d '' committer_name && IFS= read -r -d '' committer_email; do
        author_line=2
        if [[ -n "$parents" ]]; then
            # Parent IDs are separated by one space.
            parents=${parents//[^ ]/}
            author_line=$((3 + ${#parents}))
        fi
        check_identity author "$author_name" "$author_email" "commit $oid" "$author_line"
        check_identity committer "$committer_name" "$committer_email" "commit $oid" "$((author_line + 1))"
        git cat-file commit "$oid" >"$scratch/object" 2>/dev/null || fail 'cannot read a Git commit'
        scan_content "commit $oid" "$scratch/object" object-message
    done <"$scratch/identities"
}

check_raw_identity() {
    local who=$1 ident=$2 location=$3 line=$4
    local identity_pattern='^(.*[^[:space:]])?[[:space:]]*<([^<>]*)> -?[0-9]+ [+-][0-9][0-9][0-9][0-9]$'
    [[ "$ident" =~ $identity_pattern ]] || fail 'cannot parse a Git identity'
    check_identity "$who" "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}" "$location" "$line"
}

scan_next_identity() {
    local ident who
    for who in AUTHOR COMMITTER; do
        ident=$(git var "GIT_${who}_IDENT" 2>/dev/null) || fail 'cannot resolve the next commit identity'
        check_raw_identity "$who" "$ident" 'next commit' 1
    done
}

scan_tag() {
    local oid=$1 ref=${2#refs/tags/} object target_type name tagger
    while :; do
        git cat-file tag "$oid" >"$scratch/object" 2>/dev/null || fail 'cannot read a Git tag'
        {
            IFS= read -r object && IFS= read -r target_type && IFS= read -r name &&
                IFS= read -r tagger
        } <"$scratch/object" || fail 'cannot read Git tag headers'
        [[ "$object" =~ ^object\ ([0-9a-f]{40}|[0-9a-f]{64})$ && "$name" == 'tag '* ]] ||
            fail 'cannot parse Git tag headers'
        name=${name#tag }
        # A tag ref can alias an object whose embedded tag name is different.
        if [[ -n "$ref" && "$ref" != "$name" ]]; then
            printf '%s\n' "$ref" >"$scratch/tag-name" || fail 'cannot read a Git tag name'
            scan_content "tag $oid" "$scratch/tag-name" tag-name 1
        fi
        ref=
        printf '%s\n' "$name" >"$scratch/tag-name" || fail 'cannot read a Git tag name'
        scan_content "tag $oid" "$scratch/tag-name" tag-name 3
        if [[ "$tagger" == 'tagger '* ]]; then
            check_raw_identity tagger "${tagger#tagger }" "tag $oid" 4
        fi
        scan_content "tag $oid" "$scratch/object" object-message
        [[ "$target_type" == 'type tag' ]] || break
        oid=${object#object }
    done
}

scan_history_tags() {
    local oid type ref target
    if [[ -n "$pushed_oid" ]]; then
        # A new tag can point to a commit already on the remote.
        type=$(git cat-file -t "$pushed_oid" 2>/dev/null) || fail 'cannot read the pushed tag object'
        if [[ "$type" == tag ]]; then scan_tag "$pushed_oid" "$pushed_ref"; fi
        return
    fi
    git for-each-ref --format='%(objectname) %(objecttype) %(refname)' refs/tags >"$scratch/tags" 2>/dev/null ||
        fail 'cannot list Git tags'
    while read -r oid type ref; do
        [[ "$type" == tag ]] || continue
        if [[ "$range" != --all ]]; then
            target=$(git rev-parse --verify "$oid^{}" 2>/dev/null) || fail 'cannot resolve a Git tag target'
            grep -Fxq -- "$target" "$scratch/commits" || continue
        fi
        scan_tag "$oid" "$ref"
    done <"$scratch/tags"
}

run_gitleaks() {
    local source=$1 flag=$2 result=0 path line
    ((has_gitleaks)) || return 0
    rm -f -- "$scratch/leaks"
    # Export only paths and line numbers. Keep tool diagnostics out of gate output.
    gitleaks detect --no-banner --redact=100 --source "$source" "$flag" \
        --report-format template --report-template "$scratch/template" --report-path "$scratch/leaks" \
        >/dev/null 2>&1 || result=$?
    if ((result == 0)); then return 0; fi
    [[ $result == 1 && -s "$scratch/leaks" ]] || fail 'gitleaks could not complete the secret scan'
    while IFS= read -r -d '' path && IFS= read -r -d '' line; do
        [[ "$line" =~ ^[0-9]+$ ]] || fail 'invalid gitleaks finding'
        path=${path#"$source/"}
        # Historical snapshots store each version under its object ID.
        if [[ "$mode" == --history && "$flag" == --no-git ]]; then path=${path#*/}; fi
        report "$path" "$line" 'gitleaks'
    done <"$scratch/leaks"
    findings=1
}

if [[ "$mode" != --message ]]; then
    printf '{{range .}}{{.File}}{{printf "%%c" 0}}{{.StartLine}}{{printf "%%c" 0}}{{end}}' >"$scratch/template"
    mkdir -- "$scratch/index" "$scratch/tree" || fail 'cannot prepare scan directories'
fi

if [[ "$mode" == --message ]]; then
    scan_content 'commit message' "$message_file" message
elif [[ "$mode" == --history ]]; then
    git rev-list "${revisions[@]}" -- >"$scratch/commits" 2>/dev/null || fail 'cannot list Git history'
    if [[ -s "$scratch/commits" ]]; then
        scan_history_commits
        {
            while IFS= read -r commit; do
                git ls-tree -rz "$commit" || exit 1
            done <"$scratch/commits"
        } >"$scratch/entries" 2>/dev/null || fail 'cannot list historical blobs'
        # Scan each distinct object/path once, retaining paths for allowlist rules.
        sort -zu "$scratch/entries" >"$scratch/unique" 2>/dev/null ||
            fail 'cannot deduplicate historical blobs'
        while IFS= read -r -d '' entry; do
            object=${entry%%$'\t'*}
            [[ "$object" == *' blob '* ]] || continue
            oid=${object##* }
            scan_blob "$oid" "${entry#*$'\t'}" "${object%% *}" "$scratch/tree/$oid"
        done <"$scratch/unique"
        run_gitleaks "$root" "--log-opts=$range --"
        # Patches omit inherited blobs and can omit merge changes. Scan their full contents too.
        run_gitleaks "$scratch/tree" --no-git
    fi
    scan_history_tags
else
    if [[ "$mode" == --staged ]]; then scan_next_identity; fi
    git ls-files --cached --stage -z >"$scratch/entries" 2>/dev/null || fail 'cannot list the Git index'
    if [[ "$mode" == --tracked && ! -s "$scratch/entries" ]] &&
        ! git rev-parse --verify --quiet HEAD >/dev/null; then
        mode=--tree
    fi
    if [[ "$mode" != --tree ]]; then
        while IFS= read -r -d '' entry; do
            index_fields=${entry%%$'\t'*}
            path=${entry#*$'\t'}
            read -r file_mode oid stage <<< "$index_fields"
            [[ "$file_mode" != 160000 ]] || continue
            if [[ "$stage" == 0 ]]; then
                scan_blob "$oid" "$path" "$file_mode" "$scratch/index"
            else
                scan_blob "$oid" "$path" "$file_mode"
            fi
        done <"$scratch/entries"
        run_gitleaks "$scratch/index" --no-git
    fi
    if [[ "$mode" != --staged ]]; then
        if [[ "$mode" == --tree ]]; then
            git ls-files --cached --others --exclude-standard -z >"$scratch/paths" 2>/dev/null ||
                fail 'cannot list working tree files'
        else
            git ls-files --cached -z >"$scratch/paths" 2>/dev/null || fail 'cannot list tracked files'
        fi
        while IFS= read -r -d '' path; do
            if [[ -L "$path" ]]; then
                readlink "./$path" >"$scratch/link" 2>/dev/null || fail 'cannot read a symbolic link'
                scan_file "$path" "$scratch/link" symlink
                snapshot_file "$scratch/tree" "$path" "$scratch/link"
            elif [[ -f "$path" ]]; then
                scan_file "$path" "./$path"
                snapshot_file "$scratch/tree" "$path" "./$path"
            fi
        done <"$scratch/paths"
        run_gitleaks "$scratch/tree" --no-git
    fi
fi

if ((findings)); then
    printf 'PII gate: findings detected.\n' >&2
    exit 1
fi
printf 'PII gate: zero hits.\n'
