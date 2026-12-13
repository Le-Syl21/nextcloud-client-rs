#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Account keys between ncsync and the official client on a real server
# (docs/e2ee-plan.md §8.3 rows 1-2): the official ClientSideEncryption
# (tools/e2ee/e2ee-oracle server-init, libnextcloudsync of the pinned tag,
# with a gnome-keyring in its container) generates a user's keys and
# `ncsync e2ee setup` reads them with the mnemonic; `ncsync e2ee setup
# --generate` creates another user's keys and the official client reads them.
#
#   tools/e2ee/run-keys-interop.sh [URL] [CONTAINER]
#
# URL defaults to http://127.0.0.1:18083 (a stack of tools/guitest/stack.sh
# with the end_to_end_encryption app), CONTAINER (its Nextcloud container,
# for occ) to ncrs-e2ee-nc. Creates the users e2e-up-<n> and e2e-rs-<n>.
# ncsync runs with a throw-away HOME, XDG directories and an unusable D-Bus
# session address,
# so nothing reaches the desktop's keyring or configuration.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
url="${1:-http://127.0.0.1:18083}"
container="${2:-ncrs-e2ee-nc}"
image=ghcr.io/nextcloud/continuous-integration-client-qt6:client-sid-6.10.2-4
dir="${ORACLE_DIR:-$HOME/.cache/ncrs-oracle/nccmd-34.0.5}"
[[ -x "$dir/e2ee/e2ee-oracle" ]] || { echo "no $dir/e2ee/e2ee-oracle (build-format-oracle.sh)" >&2; exit 1; }
cargo build -q --manifest-path "$repo/Cargo.toml" -p ncsync
ncsync="$repo/target/debug/ncsync"
work="$(mktemp -d "${TMPDIR:-/tmp}/ncrs-e2ee-keys.XXXXXX")"
trap 'rm -rf "$work"' EXIT
n="$(date +%s)"
failures=0
ok() { echo "ok   $*"; }
ko() { echo "FAIL $*"; failures=$((failures + 1)); }

add_user() { # name password
    docker exec -u www-data -e OC_PASS="$2" "$container" php occ user:add --password-from-env "$1" >/dev/null
}
oracle_init() { # user password [mnemonic] -> JSON on stdout
    docker run --rm --network host -e HOME=/tmp/h -e LD_LIBRARY_PATH=/work/build/bin -e QT_QPA_PLATFORM=offscreen \
        -v "$dir:/work:ro" "$image" sh -c 'mkdir -p /tmp/h && dbus-run-session -- sh -c "echo -n kr | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>&1; /work/e2ee/e2ee-oracle server-init \"\$0\" \"\$1\" \"\$2\" \"\$3\"" "$0" "$1" "$2" "$3"' \
        "$url" "$1" "$2" "${3:-}" 2>"$work/oracle-$1.log"
}
nc() { # ncsync in a sandbox
    env DBUS_SESSION_BUS_ADDRESS="unix:path=$work/no-bus" HOME="$work/home" XDG_CONFIG_HOME="$work/home/.config" \
        XDG_STATE_HOME="$work/home/.local/state" XDG_DATA_HOME="$work/home/.local/share" \
        "$ncsync" "$@"
}
add_account() { # user password -> account id
    printf '%s\n' "$2" > "$work/pw-$1"
    nc account add "$url" -u "$1" --app-password-file "$work/pw-$1" >/dev/null
    nc account list --json | python3 -c "import json,sys; print([a['id'] for a in json.load(sys.stdin) if a['user']=='$1'][0])"
}
json() { python3 -c "import json,sys; print(json.load(sys.stdin)['$1'])"; }
mkdir -p "$work/home"

# Row 2: the official client generates, ncsync reads.
up="e2e-up-$n"; add_user "$up" "pw-$up-123456"
if out="$(oracle_init "$up" "pw-$up-123456")" && [[ "$(json initialized <<<"$out")" == True ]]; then
    ok "official client generated the keys of $up"
    mnemonic="$(json mnemonic <<<"$out")"; fp="$(json fingerprint <<<"$out")"
    id="$(add_account "$up" "pw-$up-123456")"
    printf 'wrong words here\n' > "$work/wrong"
    if nc e2ee setup "$id" --mnemonic-file "$work/wrong" >/dev/null 2>&1; then ko "ncsync accepted a wrong mnemonic"; else ok "ncsync refuses a wrong mnemonic"; fi
    printf '%s\n' "$mnemonic" > "$work/m-$up"
    if setup="$(nc e2ee setup "$id" --mnemonic-file "$work/m-$up")" && grep -qF "$fp" <<<"$setup"; then
        ok "ncsync read the official client's keys with the mnemonic (same certificate $fp)"
    else
        ko "ncsync could not read the official client's keys"; echo "$setup" | sed 's/^/     /'
    fi
    if nc e2ee status "$id" | grep -q "Set up here: yes"; then ok "ncsync e2ee status: set up"; else ko "status"; fi
else
    ko "official client key generation failed"; tail -5 "$work/oracle-$up.log" | sed 's/^/     /'
fi

# Row 1: ncsync generates, the official client reads.
rs="e2e-rs-$n"; add_user "$rs" "pw-$rs-123456"
id="$(add_account "$rs" "pw-$rs-123456")"
if gen="$(nc e2ee setup "$id" --generate)"; then
    mnemonic="$(awk '/write it down/{getline; getline; sub(/^ +/, ""); print; exit}' <<<"$gen")"
    fp="$(sed -n 's/^Certificate SHA-256: //p' <<<"$gen")"
    ok "ncsync generated the keys of $rs (mnemonic of $(wc -w <<<"$mnemonic") words)"
    if out="$(oracle_init "$rs" "pw-$rs-123456" "$mnemonic")" && [[ "$(json initialized <<<"$out")" == True ]] \
        && [[ "$(json fingerprint <<<"$out")" == "$fp" ]]; then
        ok "official client read ncsync's keys with the mnemonic (same certificate $fp)"
    else
        ko "official client could not read ncsync's keys"; echo "${out:-}" | sed 's/^/     /'; grep clientsideencryption "$work/oracle-$rs.log" | tail -5 | sed 's/^/     /'
    fi
    if [[ "$(nc e2ee show-mnemonic "$id" --yes)" == "$mnemonic" ]]; then ok "show-mnemonic"; else ko "show-mnemonic"; fi
    if nc e2ee forget "$id" | grep -q "Deleted 3"; then ok "forget deleted the 3 items"; else ko "forget"; fi
else
    ko "ncsync key generation failed"; echo "$gen" | sed 's/^/     /'
fi

echo "failures: $failures"
[[ $failures -eq 0 ]]
