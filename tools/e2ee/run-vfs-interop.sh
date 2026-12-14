#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# End-to-end encrypted folders with virtual files (suffix mode), official
# engine and ours side by side on a real server (docs/vfs-plan.md, "E2EE +
# VFS"). The official engine (nextcloudcmd-e2ee of build-engine-oracle.sh,
# which carries the NCRS_VFS_SUFFIX switches of nextcloudcmd-vfs.patch)
# writes an encrypted folder; then the official engine with suffix virtual
# files and ncsyncd with a `--virtual-files` folder each sync it into a
# folder of their own, and at every step both sides must show the same
# files on disk and the same journal rows (path, type, size, mangled name
# or not, encryption status):
#   1  first sync: placeholders only, sized without the GCM tag, and no
#      GET of an encrypted body (proxy log)
#   2  one file hydrated (official: pin AlwaysLocal; ours: `ncsync
#      hydrate`), decrypted
#   3  the encrypted folder "always available locally", then "online only"
#   4  the official client edits a file: the placeholder follows; a file
#      created in our virtual files folder is uploaded encrypted and the
#      official client reads it
#
#   tools/e2ee/run-vfs-interop.sh [URL] [CONTAINER]
#
# URL defaults to http://127.0.0.1:18084 and CONTAINER to ncrs-e2eevfs-nc
# (a stack of tools/guitest/stack.sh with the end_to_end_encryption app; its
# proxy container is CONTAINER with -proxy instead of -nc).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
url="${1:-http://127.0.0.1:18084}"
container="${2:-ncrs-e2eevfs-nc}"
proxy="${container%-nc}-proxy"
image=ghcr.io/nextcloud/continuous-integration-client-qt6:client-sid-6.10.2-4
dir="${ORACLE_DIR:-$HOME/.cache/ncrs-oracle/nccmd-34.0.5}"
[[ -x "$dir/e2ee/nextcloudcmd-e2ee" ]] || { echo "no $dir/e2ee/nextcloudcmd-e2ee (build-engine-oracle.sh)" >&2; exit 1; }
[[ -f "$dir/build/bin/nextcloudsync_vfs_suffix.so" ]] || { echo "no suffix plugin (tools/itest/build-vfs-oracle.sh)" >&2; exit 1; }
cargo build -q --manifest-path "$repo/Cargo.toml" -p ncsync -p ncsyncd
ncsync="$repo/target/debug/ncsync"
ncsyncd="$repo/target/debug/ncsyncd"
work="$(mktemp -d "${TMPDIR:-/tmp}/ncrs-e2ee-vfs.XXXXXX")"
daemon_pid=""
cleanup() {
    [[ -n "$daemon_pid" ]] && kill "$daemon_pid" 2>/dev/null || true
    [[ -n "${KEEP:-}" ]] && echo "kept $work" || rm -rf "$work"
}
trap cleanup EXIT
n="$(date +%s)"
failures=0
ok() { echo "ok   $*"; }
ko() { echo "FAIL $*"; failures=$((failures + 1)); }

export DBUS_SESSION_BUS_ADDRESS="unix:path=$work/no-bus" HOME="$work/home" XDG_CONFIG_HOME="$work/home/.config" \
    XDG_STATE_HOME="$work/home/.local/state" XDG_DATA_HOME="$work/home/.local/share" XDG_RUNTIME_DIR="$work/run"
mkdir -p "$HOME" "$XDG_RUNTIME_DIR"
chmod 0700 "$XDG_RUNTIME_DIR"
user="e2e-vfs-$n"; pass="pw-$user-123456"
docker exec -u www-data -e OC_PASS="$pass" "$container" php occ user:add --password-from-env "$user" >/dev/null
# Test stack only: the end_to_end_encryption app rate limits the server key.
docker exec -u www-data "$container" php occ config:system:set ratelimit.protection.enabled --value false --type boolean >/dev/null
docker exec -u www-data "$container" php occ config:system:set auth.bruteforce.protection.enabled --value false --type boolean >/dev/null
printf '%s\n' "$pass" > "$work/pw"
"$ncsync" account add "$url" -u "$user" --app-password-file "$work/pw" >/dev/null
id="$("$ncsync" account list --json | python3 -c "import json,sys; print(json.load(sys.stdin)[0]['id'])")"
gen="$("$ncsync" e2ee setup "$id" --generate)" || { echo "$gen"; exit 1; }
keys="$work/keys"; mkdir -p "$keys"
awk '/write it down/{getline; getline; sub(/^ +/, ""); print; exit}' <<<"$gen" > "$keys/mnemonic"
cred="$(find "$HOME" -type d -name credentials | head -1)"
cp "$(find "$cred" -name "*-$id-e2e-certificate" | head -1)" "$keys/cert"
cp "$(find "$cred" -name "*-$id-e2e-private" | head -1)" "$keys/key"
chmod 0644 "$keys"/*

official() { # local-dir [env...]: one nextcloudcmd-e2ee run
    local local_dir=$1
    shift
    local envs=(-e HOME=/tmp -e QT_PLUGIN_PATH=/work/build/bin -e NCRS_E2EE_CERT=/keys/cert -e NCRS_E2EE_KEY=/keys/key -e NCRS_E2EE_MNEMONIC=/keys/mnemonic)
    for e in "$@"; do envs+=(-e "$e"); done
    timeout 300 docker run --rm --name "ncrs-e2eevfs-oracle-$n" --network host --user "$(id -u):$(id -g)" "${envs[@]}" \
        -v "$local_dir:$local_dir" -v "$keys:/keys:ro" -v "$dir:/work:ro" \
        "$image" /work/e2ee/nextcloudcmd-e2ee --logdebug --non-interactive -u "$user" -p "$pass" "$local_dir" "$url" \
        >> "$work/official.log" 2>&1 || { local rc=$?; docker rm -f "ncrs-e2eevfs-oracle-$n" >/dev/null 2>&1; return $rc; }
}
# The SQLite server of the test stack answers "database is locked" (503)
# under parallel requests now and then: a run that failed is retried.
retry() { local i; for i in 1 2 3; do "$@" && return 0; sleep 2; done; return 1; }
off_vfs() { official "$off" NCRS_VFS_SUFFIX=1 "NCRS_VFS_PINS=$1"; }
# The journal rows that matter, from a copy (the engines hold it in
# exclusive locking mode): path, type, size, mangled or not, encrypted or not.
rows() { # local-dir
    local db copy="$work/db-copy"
    db="$(ls "$1"/.sync_*.db)"
    rm -rf "$copy" && mkdir -p "$copy"
    cp "$db" "$copy/j.db"
    [[ -f "$db-wal" ]] && cp "$db-wal" "$copy/j.db-wal"
    sqlite3 "$copy/j.db" "SELECT path, type, filesize, e2eMangledName != '', isE2eEncrypted FROM metadata WHERE path LIKE 'Enc%' ORDER BY path"
}
files() { # local-dir: the files and their sizes, journals aside
    (cd "$1" && find . -type f ! -name '.sync_*' ! -name '._sync_*' ! -name '.nextcloudsync.log' -printf '%P %s\n' | sort)
}
same() { # what
    if [[ "$(files "$off")" == "$(files "$ours")" ]] && [[ "$(rows "$off")" == "$(rows "$ours")" ]]; then
        ok "$1: same files and journal rows"
    else
        ko "$1"
        diff <(files "$off") <(files "$ours") | head -20 || true
        diff <(rows "$off") <(rows "$ours") | head -20 || true
    fi
}
status_idle() {
    "$ncsync" status --json 2>/dev/null | python3 -c 'import json,sys; d=json.load(sys.stdin); f=d["folders"][0]; sys.exit(0 if f["status"]=="Success" and not f["syncing"] and not f["scheduled"] else 1)'
}
wait_idle() {
    timeout 120 bash -c "until $(declare -f status_idle); ncsync='$ncsync' status_idle; do sleep 1; done" \
        || { ko "ncsyncd not idle"; tail -30 "$work/daemon.log"; }
}
our_sync() {
    sleep 1
    "$ncsync" sync-now 1 >/dev/null
    sleep 2
    wait_idle
}
mark() { log_mark="$(docker logs "$proxy" 2>&1 | wc -l)"; }
gets() { docker logs "$proxy" 2>&1 | tail -n "+$((log_mark + 1))" | grep "\"GET /remote.php/dav/files/$user/Enc" | grep -c mirall || true; }

# ---- The official client writes the encrypted folder (no virtual files).
up="$work/up"; off="$work/off"; ours="$work/ours"
mkdir -p "$up/Enc" "$off" "$ours"
retry official "$up" || ko "official: first sync"
if official "$up" NCRS_E2EE_ENCRYPT=Enc && grep -q "encrypt Enc: ok" "$work/official.log"; then
    ok "official EncryptFolderJob encrypted Enc/"
else
    ko "official EncryptFolderJob"; tail -20 "$work/official.log"; exit 1
fi
printf 'Hello from the official client\n' > "$up/Enc/a.txt"
printf 'non-ASCII name\n' > "$up/Enc/Ünïcödé ✓.txt"
head -c $((3 * 1024 * 1024 + 7)) /dev/urandom > "$up/Enc/big.bin"
mkdir -p "$up/Enc/sub"
printf 'nested\n' > "$up/Enc/sub/b.txt"
printf 'plain\n' > "$up/plain.txt"
retry official "$up" && ok "official uploaded the encrypted files" || ko "official upload"

# ---- 1. First sync with virtual files on both sides.
mark
retry off_vfs "=2" || ko "official vfs: first sync"
"$ncsync" folder add "$ours" --virtual-files >/dev/null || ko "folder add --virtual-files"
printf '\n[Nextcloud]\nremotePollInterval=600000\n' >> "$XDG_CONFIG_HOME/ncsyncd/ncsyncd.cfg"
"$ncsyncd" --official-config /nonexistent > "$work/daemon.log" 2>&1 &
daemon_pid=$!
timeout 60 bash -c "until '$ncsync' status >/dev/null 2>&1; do sleep 0.5; done" || ko "control socket"
timeout 120 bash -c "until [[ -f '$ours/Enc/sub/b.txt.nextcloud' ]]; do sleep 1; done" || ko "our placeholders"
wait_idle
[[ -f "$ours/Enc/a.txt.nextcloud" && ! -e "$ours/Enc/a.txt" ]] && ok "ours: Enc/a.txt is a placeholder" || ko "ours: no placeholder for Enc/a.txt"
[[ "$(gets)" == 0 ]] && ok "no encrypted body downloaded by the first syncs" || ko "$(gets) GET under Enc/ during the first syncs"
same "first sync"

# ---- 2. One file hydrated.
mark
# (suffix pins are keyed by the journal path: the placeholder's name)
retry off_vfs "=2;Enc/a.txt.nextcloud=1" || ko "official vfs: hydration"
"$ncsync" hydrate --wait "$ours/Enc/a.txt.nextcloud" > "$work/hydrate.out" 2>&1 || { ko "ncsync hydrate"; cat "$work/hydrate.out"; }
wait_idle
cmp -s "$up/Enc/a.txt" "$ours/Enc/a.txt" && ok "ours: Enc/a.txt hydrated and decrypted" || ko "ours: Enc/a.txt content"
cmp -s "$up/Enc/a.txt" "$off/Enc/a.txt" && ok "official: Enc/a.txt hydrated and decrypted" || ko "official: Enc/a.txt content"
same "one file hydrated"

# ---- 3. The encrypted folder always available locally, then online only.
retry off_vfs "=2;Enc=1" || ko "official vfs: always local"
"$ncsync" availability "$ours/Enc" --always-local >/dev/null || ko "availability --always-local"
timeout 120 bash -c "until [[ -f '$ours/Enc/sub/b.txt' ]]; do sleep 1; done" || ko "our folder hydration"
wait_idle
diff -r --exclude='.sync_*' --exclude='._sync_*' --exclude='.nextcloudsync.log' "$up/Enc" "$ours/Enc" > "$work/diff" 2>&1 \
    && ok "ours: Enc/ hydrated, same bytes as the official writer (3 MB file, nested, non-ASCII)" || { ko "ours: Enc/ content"; head "$work/diff"; }
same "always available locally"
retry off_vfs "=2;Enc=2" || ko "official vfs: online only"
"$ncsync" availability "$ours/Enc" --online-only >/dev/null || ko "availability --online-only"
timeout 120 bash -c "until [[ -f '$ours/Enc/sub/b.txt.nextcloud' ]]; do sleep 1; done" || ko "our folder dehydration"
wait_idle
same "online only"

# ---- 4. Changes on both sides.
printf 'edited by the official client, longer than before\n' > "$up/Enc/a.txt"
retry official "$up" || ko "official edit"
retry off_vfs "=2;Enc=2" || ko "official vfs: after the edit"
our_sync
same "a remote edit of a placeholder"
printf 'written in a virtual files folder\n' > "$ours/Enc/mine.txt"
our_sync
retry official "$up" || ko "official read of mine.txt"
cmp -s "$up/Enc/mine.txt" "$ours/Enc/mine.txt" && ok "the official client read the file ncsyncd uploaded from its virtual files folder" || ko "mine.txt"
"$ncsync" hydrate --wait "$ours/Enc/a.txt.nextcloud" > "$work/hydrate.out" 2>&1 || ko "ncsync hydrate after the edit"
wait_idle
cmp -s "$up/Enc/a.txt" "$ours/Enc/a.txt" && ok "the edited file hydrates with its new content" || ko "edited a.txt content"
grep -q "Consistency check failed" "$work/daemon.log" && ko "the journal was found broken"

if [[ $failures -gt 0 ]]; then
    echo "e2ee+vfs interop: $failures failure(s) (KEEP=1 to keep $work)"
    exit 1
fi
echo "e2ee+vfs interop OK"
