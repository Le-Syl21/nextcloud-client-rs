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
# client's changes (edit, delete, rename, new file). Then the other way
# (phase E5, rows 3 and the write side of row 4): ncsync changes the
# official client's folder (new, edit, delete, rename, nested folders, a
# chunked upload), encrypts an empty folder of its own and fills it, and
# the official engine must read the same names and bytes, and ncsync must
# follow the official client's changes there; ncsync killed during an
# upload leaves a lock that its next run lifts (D9); ncsync deletes its
# top-level encrypted folder. Phase E6: a secure file drop (file-drop.py)
# is moved into the folder by ncsync (row 8); ncsync shares the folder
# with a second user, whom the official engine and ncsync both serve, then
# removes the user (row 7); a 1.2 folder is migrated (row 6). Without keys
# the folder is skipped.
#
#   tools/e2ee/run-engine-interop.sh [URL] [CONTAINER] [API...]
#
# URL defaults to http://127.0.0.1:18083 (a stack of tools/guitest/stack.sh
# with the end_to_end_encryption app), CONTAINER to ncrs-e2ee-nc, API to
# "native": the server's api-version (2.x, metadata 2.x); 1.2 forces
# metadata 1.2 on both clients (NCRS_E2EE_API_VERSION), but end_to_end_encryption
# 2.6.0 refuses the official EncryptFolderJob then (its v1 lock of a folder
# without metadata answers 500), so writing 1.2 is only covered by the
# format oracle (run-format-oracle.sh: metadata 1.2 written by the official
# code); the migration row plants a 1.2 folder through the v2 endpoints
# (plant-legacy-folder.py) and drops its signature file in the test
# container, as a folder of the v1 era has none. The keys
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
cargo build -q --manifest-path "$repo/Cargo.toml" -p nc-e2ee --example format_peer
ncsync="$repo/target/debug/ncsync"
peer="$repo/target/debug/examples/format_peer"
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
file_id() { # user password path -> its oc:fileid
    curl -s -A "Mozilla/5.0 (Linux) mirall/34.0.5" -u "$1:$2" -X PROPFIND -H "Depth: 0" \
        --data '<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><oc:fileid/></d:prop></d:propfind>' \
        "$url/remote.php/dav/files/$1/$3" | grep -o '<oc:fileid>[0-9]*' | head -1 | sed 's/.*>//' || true
}
is_encrypted() { # user password path -> PROPFIND of nc:is-encrypted
    curl -s -A "Mozilla/5.0 (Linux) mirall/34.0.5" -u "$1:$2" -X PROPFIND -H "Depth: 0" \
        --data '<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:nc="http://nextcloud.org/ns"><d:prop><nc:is-encrypted/></d:prop></d:propfind>' \
        "$url/remote.php/dav/files/$1/$3"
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

    # ---- E5: ncsync writes, the official client reads.
    printf 'mine\n' > "$rs/Enc/mine.txt"
    printf 'local edit\n' >> "$rs/Enc/a.txt"
    rm -f "$rs/Enc/sub/new.txt"
    mv "$rs/Enc/sub/b2.txt" "$rs/Enc/sub/b3.txt"
    rm -rf "$rs/Enc/sub/deeper"
    mkdir -p "$rs/Enc/made-by-ncsync/inner"
    printf 'deep\n' > "$rs/Enc/made-by-ncsync/inner/d.txt"
    printf 'àéîõü\n' > "$rs/Enc/made-by-ncsync/Ça marche ✓.txt"
    # above the initial chunk size: a chunked (NG) upload with the lock token
    head -c $((25 * 1024 * 1024 + 5)) /dev/urandom > "$rs/Enc/big2.bin"
    if retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic"; then ok "ncsync uploaded its changes in Enc/"; else ko "ncsync upload"; grep -E "WARN|ERROR" "$work/ours.log" | tail -15; fi
    listing="$(dav "$user" "$pass" infinity Enc)"
    if grep -q "mine.txt\|made-by-ncsync\|big2.bin\|b3.txt\|inner" <<<"$listing"; then ko "ncsync put plain names on the server"; else ok "the server only has mangled names (ncsync's uploads)"; fi
    retry official "$up" "$user" "$pass" || ko "official sync of ncsync's changes"
    if same_tree "$up" "$rs"; then
        ok "the official client read what ncsync wrote (new, edit, delete, rename, nested folders, 25 MB chunked file)"
    else
        ko "official read of ncsync's changes"; head -20 "$work/diff"
    fi

    # A folder encrypted by ncsync (EncryptFolderJob), filled by ncsync.
    mkdir -p "$rs/Mine"
    retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" || ko "ncsync: upload of the empty folder"
    if ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" --e2ee-encrypt Mine && grep -q "encrypted Mine" "$work/ours.log"; then
        ok "ncsync encrypted the empty folder Mine/"
    else
        ko "ncsync --e2ee-encrypt"; grep -E "encrypt|WARN|ERROR" "$work/ours.log" | tail -10
    fi
    if grep -q "<nc:is-encrypted>1</nc:is-encrypted>" <<<"$(is_encrypted "$user" "$pass" Mine)"; then ok "the server flags Mine/ encrypted"; else ko "Mine/ not flagged encrypted"; fi
    printf 'x\n' > "$rs/Mine/x.txt"
    mkdir -p "$rs/Mine/n"
    printf 'y\n' > "$rs/Mine/n/y.txt"
    retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" || ko "ncsync upload into Mine/"
    retry official "$up" "$user" "$pass" || ko "official sync of Mine/"
    if same_tree "$up" "$rs"; then ok "the official client read the folder ncsync encrypted"; else ko "official read of Mine/"; head -20 "$work/diff"; fi
    # The official client changes ncsync's folder; ncsync follows.
    printf 'x edited by the official client\n' > "$up/Mine/x.txt"
    printf 'z\n' > "$up/Mine/z.txt"
    rm "$up/Mine/n/y.txt"
    retry official "$up" "$user" "$pass" || ko "official changes in Mine/"
    if retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" && same_tree "$up" "$rs"; then
        ok "ncsync followed the official changes in the folder it encrypted"
    else
        ko "ncsync follow-up in Mine/"; head -20 "$work/diff"
    fi

    # Stale lock (D9): ncsync dies during an upload, the folder stays locked;
    # the next run lifts the lock it recorded, then uploads.
    head -c $((20 * 1024 * 1024)) /dev/urandom > "$rs/Mine/slow.bin"
    : > "$work/killed.log"
    ( env DBUS_SESSION_BUS_ADDRESS="unix:path=$work/no-bus" HOME="$work/home" XDG_CONFIG_HOME="$work/home/.config" \
        XDG_STATE_HOME="$work/home/.local/state" XDG_DATA_HOME="$work/home/.local/share" \
        ${api_env:+NCRS_E2EE_API_VERSION=$api_env} "$ncsync" sync --logdebug --non-interactive -u "$user" \
        --password-file "$work/pw-$user" --e2ee-mnemonic-file "$keys/mnemonic" --uplimit 300 "$rs" "$url" \
        >> "$work/killed.log" 2>&1 & echo $! > "$work/killed.pid"; wait ) &
    sleep 1
    kpid="$(cat "$work/killed.pid")"
    if timeout 120 bash -c "until grep -q 'Locked Successfully' '$work/killed.log'; do sleep 1; done"; then
        sleep 2
        kill -9 "$kpid" 2>/dev/null || true
        wait 2>/dev/null || true
        db="$(ls "$rs"/.sync_*.db | head -1)"
        locks="$(sqlite3 "$db" 'select count(*) from e2EeLockedFolders')"
        [[ "$locks" == 1 ]] && ok "killed during the upload: the lock token is in the journal" || ko "no lock recorded ($locks)"
        if retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" && grep -q "start unlock job for folderId" "$work/ours.log"; then
            ok "the next ncsync run lifted the stale lock and uploaded"
        else
            ko "stale lock recovery"; grep -E "unlock|lock folder|WARN" "$work/ours.log" | tail -10
        fi
        [[ "$(sqlite3 "$db" 'select count(*) from e2EeLockedFolders')" == 0 ]] && ok "no lock left in the journal" || ko "locks left in the journal"
        retry official "$up" "$user" "$pass" || ko "official after the stale lock"
        if same_tree "$up" "$rs"; then ok "the official client read the upload done after the recovery"; else ko "official read after recovery"; head -5 "$work/diff"; fi
    else
        kill -9 "$kpid" 2>/dev/null || true
        ko "no lock seen before the kill"
    fi

    # ncsync deletes the top-level encrypted folder it made.
    rm -rf "$rs/Mine"
    retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" || ko "ncsync delete of Mine/"
    retry official "$up" "$user" "$pass" || ko "official sync after the delete"
    if [[ ! -e "$up/Mine" ]] && ! grep -q "<d:status>HTTP/1.1 200" <<<"$(dav "$user" "$pass" 0 Mine)"; then
        ok "ncsync deleted the top-level encrypted folder (server and official client)"
    else
        ko "top-level encrypted folder delete"
    fi
    if same_tree "$up" "$rs"; then ok "both trees identical at the end"; else ko "final trees differ"; head -10 "$work/diff"; fi

    # ---- E6, row 8: a secure file drop (file-drop.py: the filedrop entry
    # appended by the server's filedrop endpoint, the file under a random
    # name); ncsync moves it into the folder's files, the official client
    # reads it.
    printf 'dropped through a file drop link\n' > "$work/drop.txt"
    if python3 "$here/file-drop.py" "$url" "$user" "$pass" Enc dropped.txt "$work/drop.txt" >> "$work/ours.log" 2>&1; then
        ok "a file was dropped into Enc/ (filedrop entry, mangled upload)"
    else
        ko "file drop"; tail -5 "$work/ours.log"
    fi
    retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" || ko "ncsync after the file drop"
    retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" || ko "ncsync follow-up sync after the file drop"
    if cmp -s "$rs/Enc/dropped.txt" "$work/drop.txt" && grep -q "UpdateE2eeFolderMetadata" "$work/ours.log"; then
        ok "ncsync moved the file drop into the folder's files and downloaded it"
    else
        ko "file drop not moved"; grep -iE "filedrop|file drop|UpdateE2ee" "$work/ours.log" | tail -5
    fi
    retry official "$up" "$user" "$pass" || ko "official sync after the file drop"
    if same_tree "$up" "$rs"; then ok "the official client read the folder after the file drop move"; else ko "official read after the file drop"; head -5 "$work/diff"; fi

    # ---- E6, row 7: ncsync shares Enc/ with a second user (its keys made
    # with `ncsync e2ee setup --generate`, read by the official code in
    # run-keys-interop.sh): the user goes into the metadata (new key, the
    # nested folders stored again), then the share is made on the server;
    # the official engine and ncsync, as that user, read the folder.
    userb="e2e-shr-${api//./}-$n"; passb="pw-$userb-123456"
    add_user "$userb" "$passb"
    printf '%s\n' "$passb" > "$work/pw-$userb"
    nc account add "$url" -u "$userb" --app-password-file "$work/pw-$userb" >/dev/null
    idb="$(nc account list --json | python3 -c "import json,sys; print([a['id'] for a in json.load(sys.stdin) if a['user']=='$userb'][0])")"
    genb="$(nc e2ee setup "$idb" --generate)" || ko "key generation of the second user"
    keysb="$work/keys-$userb"; mkdir -p "$keysb"
    awk '/write it down/{getline; getline; sub(/^ +/, ""); print; exit}' <<<"$genb" > "$keysb/mnemonic"
    cp "$(find "$cred" -name "*-$idb-e2e-certificate" | head -1)" "$keysb/cert"
    cp "$(find "$cred" -name "*-$idb-e2e-private" | head -1)" "$keysb/key"
    chmod 0644 "$keysb"/*
    if ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" --e2ee-share "Enc=$userb" && grep -q "added $userb to Enc" "$work/ours.log"; then
        ok "ncsync added $userb to the metadata of Enc/"
    else
        ko "ncsync --e2ee-share"; grep -E "users|WARN|ERROR" "$work/ours.log" | tail -10
    fi
    share="$(curl -s -A "Mozilla/5.0 (Linux) mirall/34.0.5" -u "$user:$pass" -H "OCS-APIREQUEST: true" \
        -X POST "$url/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json" \
        --data-urlencode path=/Enc -d shareType=0 --data-urlencode "shareWith=$userb" -d permissions=31)"
    share_id="$(python3 -c "import json,sys; print(json.load(sys.stdin)['ocs']['data']['id'])" <<<"$share" 2>/dev/null || true)"
    [[ -n "$share_id" ]] && ok "Enc/ shared with $userb on the server" || { ko "share creation"; echo "$share" | head -3; }
    bup="$work/b-official"; brs="$work/b-ours"; mkdir -p "$bup" "$brs"
    keys_owner="$keys"; keys="$keysb"
    # twice: the test server answers 503 now and then, and nextcloudcmd
    # still exits 0 after a folder it could not list
    retry official "$bup" "$userb" "$passb" || ko "official sync of $userb"
    retry official "$bup" "$userb" "$passb" || ko "official second sync of $userb"
    keys="$keys_owner"
    if diff -r "$up/Enc" "$bup/Enc" > "$work/diff" 2>&1; then
        ok "the official client, as $userb, read the shared folder (nested folders included)"
    else
        ko "official read as $userb"; head -10 "$work/diff"; grep -iE "metadata|decrypt|users" "$work/official.log" | tail -5
    fi
    if retry ours "$brs" "$userb" --e2ee-mnemonic-file "$keysb/mnemonic" && diff -r "$up/Enc" "$brs/Enc" > "$work/diff" 2>&1; then
        ok "ncsync, as $userb, read the shared folder"
    else
        ko "ncsync read as $userb"; head -10 "$work/diff"
    fi
    # The second user writes into the shared folder; the owner reads it.
    mkdir -p "$bup/Enc" && printf 'written by %s\n' "$userb" > "$bup/Enc/from-b.txt"
    keys="$keysb"; retry official "$bup" "$userb" "$passb" || ko "official upload as $userb"; keys="$keys_owner"
    if retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" && cmp -s "$rs/Enc/from-b.txt" "$bup/Enc/from-b.txt"; then
        ok "ncsync (owner) read the file $userb wrote with the official client"
    else
        ko "owner read of $userb's file"
    fi
    # ncsync takes the user out again (key rotated), then the share goes.
    if ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" --e2ee-unshare "Enc=$userb" && grep -q "removed $userb from Enc" "$work/ours.log"; then
        ok "ncsync removed $userb from the metadata of Enc/"
    else
        ko "ncsync --e2ee-unshare"
    fi
    [[ -n "$share_id" ]] && curl -s -o /dev/null -A "Mozilla/5.0 (Linux) mirall/34.0.5" -u "$user:$pass" -H "OCS-APIREQUEST: true" \
        -X DELETE "$url/ocs/v2.php/apps/files_sharing/api/v1/shares/$share_id"
    retry official "$up" "$user" "$pass" || ko "official sync after the unshare"
    if same_tree "$up" "$rs"; then ok "owner trees identical after the unshare (metadata key rotated)"; else ko "trees after the unshare"; head -5 "$work/diff"; fi

    # ---- E6, rows 5 and 6: metadata 1.2. ncsync with the capability forced
    # to 1.2 (NCRS_E2EE_API_VERSION, v1 endpoints) rewrites a folder it
    # encrypted as 1.2; the official client reads it; then ncsync on the
    # real 2.x capability migrates it (UpdateMigratedE2eeMetadataJob), and
    # the official client reads the migrated folder.
    meta() { # path -> the stored metadata document
        local fid
        fid="$(file_id "$user" "$pass" "$1")"
        curl -s -A "Mozilla/5.0 (Linux) mirall/34.0.5" -u "$user:$pass" -H "OCS-APIREQUEST: true" \
            "$url/ocs/v2.php/apps/end_to_end_encryption/api/v2/meta-data/$fid?format=json"
    }
    mkdir -p "$rs/Old"
    retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" || ko "ncsync: upload of Old/"
    ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" --e2ee-encrypt Old || ko "ncsync --e2ee-encrypt Old"
    mkdir -p "$rs/Old/n"
    printf 'old format\n' > "$rs/Old/o.txt"
    printf 'old nested\n' > "$rs/Old/n/p.txt"
    retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" || ko "ncsync upload into Old/"
    printf 'written as 1.2\n' > "$rs/Old/v12.txt"
    if api_env=1.2 ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" && meta Old | grep -q 'metadataKey'; then
        ok "ncsync with capability 1.2 stored Old/ as metadata 1.2"
        retry official "$up" "$user" "$pass" || ko "official sync of the 1.2 folder"
        if diff -r "$up/Old" "$rs/Old" > "$work/diff" 2>&1; then ok "the official client read the 1.2 metadata ncsync wrote (row 5)"; else ko "official read of 1.2"; head -5 "$work/diff"; fi
        retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" || ko "ncsync migration run"
        retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" || ko "ncsync after the migration"
        if meta Old | grep -q '\\"users\\"' && grep -q "UpdateMigratedE2eeMetadata" "$work/ours.log"; then
            ok "ncsync migrated Old/ to metadata 2.x (row 6)"
        else
            ko "migration"; meta Old | head -c 300; echo
        fi
        retry official "$up" "$user" "$pass" || ko "official sync of the migrated folder"
        if same_tree "$up" "$rs"; then ok "the official client read the migrated folder"; else ko "official read after the migration"; head -5 "$work/diff"; fi
    else
        # end_to_end_encryption 2.x answers the v1 endpoints with 403/500:
        # rows 5-6 rest on the format oracle (1.2 both ways) and the
        # FakeServer migration test there
        if grep -q "api/v1/meta-data/.* 403\|api/v1/lock/.* 500" "$work/ours.log"; then
            echo "SKIP row 5: this server refuses the v1 (metadata 1.2) endpoints"
            # Row 6 on this server: a folder with metadata 1.2 (written by
            # nc-e2ee, the same format as upstream's per the format oracle)
            # stored through the v2 endpoints, its signature dropped as a
            # folder of the v1 era has none; ncsync reads and migrates it,
            # the official client reads the result.
            legacy="$work/legacy-$user"
            printf 'stored as 1.2\n' > "$work/l12.txt"
            ORACLE_API=1.2 ORACLE_USER="$user" ORACLE_CERT="$keys/cert" ORACLE_KEY="$keys/key" \
                ORACLE_MNEMONIC="$(cat "$keys/mnemonic")" "$peer" write "$legacy" "l12.txt=$work/l12.txt" || ko "format_peer write 1.2"
            python3 "$here/plant-legacy-folder.py" "$url" "$user" "$pass" Legacy "$legacy" >/dev/null || ko "planting the 1.2 folder"
            lfid="$(file_id "$user" "$pass" Legacy)"
            if [[ "$lfid" =~ ^[0-9]+$ ]]; then
                docker exec -u www-data "$container" find /var/www/html/data -path "*/end_to_end_encryption/meta-data/$lfid/meta.data.signature" -delete
                docker exec -u www-data "$container" php occ files:scan-app-data end_to_end_encryption >/dev/null
            else
                ko "no file id for Legacy/"
            fi
            before="$(wc -l < "$work/ours.log")"
            retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" || ko "ncsync on the 1.2 folder"
            retry ours "$rs" "$user" --e2ee-mnemonic-file "$keys/mnemonic" || ko "ncsync after the migration"
            if cmp -s "$rs/Legacy/l12.txt" "$work/l12.txt" && tail -n +"$before" "$work/ours.log" | grep -q "UpdateMigratedE2eeMetadata" \
                && meta Legacy | grep -q '\\"users\\"'; then
                ok "ncsync read the 1.2 folder and migrated it to metadata 2.x (row 6)"
            else
                ko "migration of the 1.2 folder"; meta Legacy | head -c 300; echo
            fi
            retry official "$up" "$user" "$pass" || ko "official sync of the migrated folder"
            if diff -r "$up/Legacy" "$rs/Legacy" > "$work/diff" 2>&1; then ok "the official client read the migrated folder"; else ko "official read after the migration"; head -5 "$work/diff"; fi
        else
            ko "1.2 write refused by the server"; grep -E "lock|metadata|WARN" "$work/ours.log" | tail -8
        fi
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
