#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# The sync engines on an end-to-end encrypted folder, official client and
# ncsync, on a real server (docs/e2ee-plan.md §8.3; phase E4 = row 4 and
# the read side of row 5): the official engine (nextcloudcmd-e2ee of
# build-engine-oracle.sh: libnextcloudsync of the pinned tag) encrypts a
# folder with EncryptFolderJob and uploads files, nested folders, a large
# file and a non-ASCII name into it; `ncsync sync --e2ee-mnemonic-file`
# must download the same names and bytes, then follow the official
# client's changes (edit, delete, rename, new file). Then the phase E4
# safety: ncsync's own changes inside the encrypted folder must fail
# without reaching the server, and without keys the folder is skipped.
#
#   tools/e2ee/run-engine-interop.sh [URL] [CONTAINER] [API...]
#
# URL defaults to http://127.0.0.1:18083 (a stack of tools/guitest/stack.sh
# with the end_to_end_encryption app), CONTAINER to ncrs-e2ee-nc, API to
# "native": the server's api-version (2.x, metadata 2.x); 1.2 forces
# metadata 1.2 on both clients (NCRS_E2EE_API_VERSION), but end_to_end_encryption
# 2.6.0 refuses the official EncryptFolderJob then (its v1 lock of a folder
# without metadata answers 500), so 1.2 is only covered by the format oracle
# (run-format-oracle.sh: metadata 1.2 written by the official code). The keys
# are made by `ncsync e2ee setup --generate` (the official client reading
# them is run-keys-interop.sh) and handed to nextcloudcmd-e2ee as files.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
url="${1:-http://127.0.0.1:18083}"
container="${2:-ncrs-e2ee-nc}"
shift $(( $# > 2 ? 2 : $# ))
apis=("$@")
[[ ${#apis[@]} -gt 0 ]] || apis=(native)
image=ghcr.io/nextcloud/continuous-integration-client-qt6:client-sid-6.10.2-4
dir="${ORACLE_DIR:-$HOME/.cache/ncrs-oracle/nccmd-34.0.5}"
[[ -x "$dir/e2ee/nextcloudcmd-e2ee" ]] || { echo "no $dir/e2ee/nextcloudcmd-e2ee (build-engine-oracle.sh)" >&2; exit 1; }
cargo build -q --manifest-path "$repo/Cargo.toml" -p ncsync
ncsync="$repo/target/debug/ncsync"
work="$(mktemp -d "${TMPDIR:-/tmp}/ncrs-e2ee-engine.XXXXXX")"
# KEEP=1 keeps the work directory (logs, trees) for a look afterwards.
trap '[[ -n "${KEEP:-}" ]] && echo "kept $work" || rm -rf "$work"' EXIT
n="$(date +%s)"
failures=0
ok() { echo "ok   $*"; }
ko() { echo "FAIL $*"; failures=$((failures + 1)); }

add_user() { # name password
    docker exec -u www-data -e OC_PASS="$2" "$container" php occ user:add --password-from-env "$1" >/dev/null
}
nc() { # ncsync in a sandbox
    env DBUS_SESSION_BUS_ADDRESS="unix:path=$work/no-bus" HOME="$work/home" XDG_CONFIG_HOME="$work/home/.config" \
        XDG_STATE_HOME="$work/home/.local/state" XDG_DATA_HOME="$work/home/.local/share" \
        ${api_env:+NCRS_E2EE_API_VERSION=$api_env} "$ncsync" "$@"
}
official() { # local-dir user password [env...]: one nextcloudcmd-e2ee run
    local local_dir=$1 user=$2 pass=$3
    shift 3
    local envs=(-e HOME=/tmp -e NCRS_E2EE_CERT=/keys/cert -e NCRS_E2EE_KEY=/keys/key -e NCRS_E2EE_MNEMONIC=/keys/mnemonic)
    [[ -n "$api_env" ]] && envs+=(-e "NCRS_E2EE_API_VERSION=$api_env")
    for e in "$@"; do envs+=(-e "$e"); done
    # bounded: the official engine can wait forever after a failed lock
    timeout 300 docker run --rm --name "ncrs-e2ee-oracle-$n" --network host --user "$(id -u):$(id -g)" "${envs[@]}" \
        -v "$local_dir:$local_dir" -v "$keys:/keys:ro" -v "$dir:/work:ro" \
        "$image" /work/e2ee/nextcloudcmd-e2ee --logdebug --non-interactive -u "$user" -p "$pass" "$local_dir" "$url" \
        >> "$work/official.log" 2>&1 || { local rc=$?; docker rm -f "ncrs-e2ee-oracle-$n" >/dev/null 2>&1; return $rc; }
}
ours() { # local-dir user [ncsync sync options...]
    local local_dir=$1 user=$2
    shift 2
    nc sync --logdebug --non-interactive -u "$user" --password-file "$work/pw-$user" "$@" "$local_dir" "$url" \
        >> "$work/ours.log" 2>&1
}
# The SQLite server of the test stack answers "database is locked" (503)
# under parallel requests now and then: a run that failed is retried.
retry() { local i; for i in 1 2 3; do "$@" && return 0; sleep 2; done; return 1; }
same_tree() { # a b: same names and bytes, journals aside
    diff -r --exclude='.sync_*' --exclude='._sync_*' --exclude='.nextcloudsync.log' "$1" "$2" > "$work/diff" 2>&1
}
dav() { # user password depth path -> PROPFIND XML
    curl -s -A "Mozilla/5.0 (Linux) mirall/34.0.5" -u "$1:$2" -X PROPFIND -H "Depth: $3" "$url/remote.php/dav/files/$1/$4"
}
mkdir -p "$work/home"
# Test stack only: the end_to_end_encryption app rate limits the server key
# (6 per 10 minutes) and `ncsync sync --e2ee-mnemonic-file` fetches the
# keys on every run.
docker exec -u www-data "$container" php occ config:system:set ratelimit.protection.enabled --value false --type boolean >/dev/null
docker exec -u www-data "$container" php occ config:system:set auth.bruteforce.protection.enabled --value false --type boolean >/dev/null

for api in "${apis[@]}"; do
    api_env=""; [[ "$api" == native ]] || api_env="$api"
    echo "== metadata: $api"
    user="e2e-eng-${api//./}-$n"; pass="pw-$user-123456"
    add_user "$user" "$pass"
    printf '%s\n' "$pass" > "$work/pw-$user"
    nc account add "$url" -u "$user" --app-password-file "$work/pw-$user" >/dev/null
    id="$(nc account list --json | python3 -c "import json,sys; print([a['id'] for a in json.load(sys.stdin) if a['user']=='$user'][0])")"
    gen="$(nc e2ee setup "$id" --generate)" || { ko "key generation"; echo "$gen"; continue; }
    keys="$work/keys-$user"; mkdir -p "$keys"
    awk '/write it down/{getline; getline; sub(/^ +/, ""); print; exit}' <<<"$gen" > "$keys/mnemonic"
    cred="$(find "$work/home" -type d -name credentials | head -1)"
    # the files of E2eeVault without a keyring: <state>/credentials/ncsyncd-<id>-e2e-<item>
    cp "$(find "$cred" -name "*-$id-e2e-certificate" | head -1)" "$keys/cert"
    cp "$(find "$cred" -name "*-$id-e2e-private" | head -1)" "$keys/key"
    chmod 0644 "$keys"/*

    up="$work/up-$user"; rs="$work/rs-$user"; mkdir -p "$up/Enc" "$rs"
    retry official "$up" "$user" "$pass" || ko "official: first sync"
    if official "$up" "$user" "$pass" NCRS_E2EE_ENCRYPT=Enc && grep -q "encrypt Enc: ok" "$work/official.log"; then
        ok "official EncryptFolderJob encrypted Enc/"
    else
        ko "official EncryptFolderJob"; tail -20 "$work/official.log"; continue
    fi
    printf 'Hello from the official client\n' > "$up/Enc/a.txt"
    printf 'non-ASCII name\n' > "$up/Enc/Ünïcödé ✓.txt"
    head -c $((12 * 1024 * 1024 + 7)) /dev/urandom > "$up/Enc/big.bin"
    mkdir -p "$up/Enc/sub/deeper"
    printf 'nested\n' > "$up/Enc/sub/b.txt"
    printf 'two levels down\n' > "$up/Enc/sub/deeper/c.txt"
    printf 'plain\n' > "$up/plain.txt"
    retry official "$up" "$user" "$pass" && ok "official uploaded the encrypted files" || ko "official upload"
    listing="$(dav "$user" "$pass" infinity Enc)"
    if grep -q "a.txt\|big.bin\|sub/\|b.txt" <<<"$listing"; then ko "plain names on the server"; else ok "the server only has mangled names"; fi

    if retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" && same_tree "$up" "$rs"; then
        ok "ncsync read what the official client wrote (names and bytes, nested folders, 12 MB file)"
    else
        ko "ncsync read"; head -20 "$work/diff"; grep -i "e2e\|encrypt\|metadata" "$work/ours.log" | grep -iv debug | tail -10
    fi
    if retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" && same_tree "$up" "$rs"; then ok "second ncsync run: still identical"; else ko "second run"; fi

    # The official client changes the folder; ncsync follows.
    printf 'edited by the official client\n' > "$up/Enc/a.txt"
    rm "$up/Enc/sub/deeper/c.txt"
    mv "$up/Enc/sub/b.txt" "$up/Enc/sub/b2.txt"
    printf 'new\n' > "$up/Enc/sub/new.txt"
    retry official "$up" "$user" "$pass" || { ko "official: changes"; grep -E "Sync error|NormalError|FatalError|SoftError" "$work/official.log" | tail -10; }
    if retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" && same_tree "$up" "$rs"; then
        ok "ncsync followed the official edit, delete, rename and new file"
    else
        ko "ncsync follow-up"; head -20 "$work/diff"
    fi

    # Phase E4 is read-only: our changes inside Enc fail and stay local.
    printf 'mine\n' > "$rs/Enc/mine.txt"
    printf 'local edit\n' >> "$rs/Enc/a.txt"
    rm -f "$rs/Enc/sub/new.txt"
    if ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic"; then
        ko "ncsync reported success for changes it cannot upload"
    else
        grep -q "read-only in this version" "$work/ours.log" && ok "ncsync refused to upload into the encrypted folder" || ko "no read-only error"
    fi
    retry official "$up" "$user" "$pass" || ko "official sync after our attempt"
    if [[ ! -e "$up/Enc/mine.txt" && -e "$up/Enc/sub/new.txt" ]] && ! grep -q "local edit" "$up/Enc/a.txt"; then
        ok "the server did not change (the official client sees none of it)"
    else
        ko "our changes reached the server"
    fi

    # Without keys the folder is skipped, like nextcloudcmd does.
    nokeys="$work/nokeys-$user"; mkdir -p "$nokeys"
    if retry ours "$nokeys" "$user" && [[ -e "$nokeys/plain.txt" && ! -e "$nokeys/Enc" ]]; then
        ok "without keys Enc/ is not synced (blacklisted)"
    else
        ko "without keys"
    fi
done

echo "failures: $failures"
[[ $failures -eq 0 ]]
