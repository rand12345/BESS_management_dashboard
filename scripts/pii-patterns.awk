# Report locations and rule names only. Never print a source line or match.
function glob_regex(glob,    i, c, pattern) {
    pattern = "^"
    for (i = 1; i <= length(glob); i++) {
        c = substr(glob, i, 1)
        if (c == "*" && substr(glob, i + 1, 1) == "*") {
            if (substr(glob, i + 2, 1) == "/") {
                pattern = pattern "(.*/)?"
                i += 2
            } else {
                pattern = pattern ".*"
                i++
            }
        } else if (c == "*") {
            pattern = pattern "[^/]*"
        } else if (c == "?") {
            pattern = pattern "[^/]"
        } else {
            if (index(".^$+(){}|[]\\", c)) pattern = pattern "\\"
            pattern = pattern c
        }
    }
    return pattern "$"
}

function allowed(pos, len,    i, offset, start, size) {
    for (i = 1; i <= rule_count; i++) {
        offset = 1
        while (match(substr(raw, offset), rules[i])) {
            start = offset + RSTART - 1
            size = RLENGTH
            if (start <= pos && start + size >= pos + len) return 1
            if (start > pos || substr(rules[i], 1, 1) == "^") break
            offset = start + (size ? size : 1)
        }
    }
    return 0
}

function finding(kind) {
    if (checking_path) {
        path_is_private = 1
    } else {
        print display_path ":" (location ? location : FNR) ": " kind " [***]"
        found = 1
    }
}

function candidates(pattern, kind, left, right,    offset, start, size, value, octets, valid) {
    offset = 1
    while (match(substr(line, offset), pattern)) {
        start = offset + RSTART - 1
        size = RLENGTH
        offset = start + size
        if (left != "" && start > 1 && substr(line, start - 1, 1) ~ left) continue
        if (right != "" && substr(line, offset, 1) ~ right) continue
        value = substr(line, start, size)
        if (kind == "email address" && (value ~ /@example\.(com|org|net|invalid)$/ ||
            (start >= trailer_start && start + size <= trailer_end))) continue
        if (kind == "private IPv4") {
            split(value, octets, ".")
            valid = (octets[2] <= 255 && octets[3] <= 255 && octets[4] <= 255) &&
                (octets[1] == 10 || (octets[1] == 172 && octets[2] >= 16 && octets[2] <= 31) ||
                (octets[1] == 192 && octets[2] == 168) ||
                (octets[1] == 100 && octets[2] >= 64 && octets[2] <= 127))
            if (!valid) continue
        }
        if (checking_path || !allowed(start, size)) finding(kind)
    }
}

function scan_denylist(text,    i) {
    for (i in literals) {
        if (index(text, literals[i])) {
            finding("private denylist")
            break
        }
    }
}

function scan(value,    private_text) {
    raw = value
    line = tolower(value)
    private_text = line
    if (!checking_path && public_reference != "") {
        gsub(public_reference, " ", private_text)
    }
    scan_denylist(private_text)
    candidates(ipv4, "private IPv4", "[0-9.]", "[0-9]")
    candidates(email, "email address", "[a-z0-9._%+-]", "[a-z0-9_-]")
    candidates(home, "absolute home path", "", "")
    candidates(tailscale, "Tailscale hostname", "[a-z0-9.-]", "[a-z0-9-]")
    if (mpan_path) candidates(mpan, "MPAN-like number", "[a-z0-9_.]", "[a-z0-9_.]")
    candidates(account, "Octopus account number", "[a-z0-9]", "[a-z0-9]")
    candidates(pem, "PEM private key", "", "")
}

function allow_trailer_email(value,    address) {
    trailer_start = trailer_end = 0
    if (value !~ /^(co-authored-by|signed-off-by):[[:blank:]]+[^<>]+<[^<>[:space:]]+>[[:space:]]*$/) return
    match(value, /<[^<>]+>/)
    address = substr(value, RSTART + 1, RLENGTH - 2)
    # Keep scanning the entire line for private literals and the other rules.
    if (address ~ ENVIRON["PII_SCAN_GITHUB_EMAIL"] || address ~ ENVIRON["PII_SCAN_INVALID_EMAIL"] ||
        (value ~ /^co-authored-by:/ && address == ("noreply@" "anthropic.com")) ||
        value ~ /^signed-off-by:[[:blank:]]+dependabot\[bot\][[:blank:]]+<support@github\.com>[[:space:]]*$/) {
        trailer_start = RSTART + 1
        trailer_end = RSTART + RLENGTH - 1
    }
}

BEGIN {
    path = ENVIRON["PII_SCAN_PATH"]
    mode = ENVIRON["PII_SCAN_MODE"]
    location = ENVIRON["PII_SCAN_LINE"]
    list = ENVIRON["PII_SCAN_DENYLIST"]
    allowlist = ENVIRON["PII_SCAN_ALLOWLIST"]
    # These public references are approved in the launch docs and package metadata.
    # Keep bare account names, other repositories, and all filenames in the scan.
    public_owner = "rand" "12345"
    if (path == "README.md" || path == "SECURITY.md" || path == "backend/Cargo.toml") {
        public_reference = "https://github\\.com/" public_owner "/bess_management_dashboard([/\")[:space:]]|$)"
    } else if (path == "docs/install/docker.md" || path == "docs/install/macos-docker.md") {
        public_reference = "ghcr\\.io/" public_owner "/bess-dashboard:"
    }
    while (list != "" && (status = (getline entry < list)) > 0) {
        sub(/\r$/, "", entry)
        if (entry != "") literals[++literal_count] = tolower(entry)
    }
    if (status < 0) exit 2
    if (list != "") close(list)

    while ((status = (getline entry < allowlist)) > 0) {
        sub(/\r$/, "", entry)
        if (entry ~ /^[[:space:]]*(#|$)/) continue
        separator = index(entry, ":")
        if (separator <= 1 || separator == length(entry)) exit 2
        glob = substr(entry, 1, separator - 1)
        if (path ~ glob_regex(glob)) rules[++rule_count] = substr(entry, separator + 1)
    }
    if (status < 0) exit 2
    close(allowlist)

    octet = "[0-9][0-9]?[0-9]?"
    ipv4 = "(10|172|192|100)\\." octet "\\." octet "\\." octet
    email = "[a-z0-9.!#$%&\047*+/=?^_`{|}~-]+@[a-z0-9-]+(\\.[a-z0-9-]+)*\\.[a-z][a-z]+"
    home = "(/(users|home)/|[a-z]:[\\\\]+users[\\\\]+)[a-z0-9_.-]+"
    tailscale = "[a-z0-9-]+(\\.[a-z0-9-]+)*\\.ts\\.net"
    for (i = 1; i <= 13; i++) mpan = mpan "[0-9]"
    account = "a-"
    for (i = 1; i <= 8; i++) account = account "[0-9a-f]"
    pem = "-----begin ([a-z0-9]+ )*private key-----"
    scanning_message = (mode == "message" || mode == "object-message")
    mpan_path = (scanning_message || mode == "tag-name" ||
        tolower(path) ~ /(^|\/)(config|fixtures?|docs?)(\/|$)|\.(md|rst|txt|toml|ini|conf|ya?ml|jsonl?|csv|env)(\.(example|sample|dist))?$/ ||
        tolower(path) ~ /(^|\/)(\.env|readme)(\.|$)/)

    checking_path = 1
    scan(path)
    checking_path = 0
    display_path = path
    if (path_is_private) display_path = "[redacted path]"
    gsub(/[[:cntrl:]]/, "?", display_path)

    if (mode == "location") {
        print display_path ":" location ": " ENVIRON["PII_SCAN_LABEL"] " [***]"
        exit
    }
    if (path_is_private && mode != "identity") {
        print display_path ":1: sensitive file path [***]"
        found = 1
    }
}

mode == "object-message" && !header_end {
    if ($0 == "") header_end = FNR
    next
}

{
    if (scanning_message) {
        location = FNR - header_end
        allow_trailer_email(tolower($0))
    }
    if (mode == "identity") scan_denylist(tolower($0))
    else scan($0)
}

END {
    if (found) exit 1
}
