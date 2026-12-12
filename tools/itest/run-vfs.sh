#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Virtual files (suffix mode) end to end, docs/vfs-plan.md §8.2, against
# the throw-away Nextcloud of the `ncrs-itest` compose project (its own
# network and volume, port 127.0.0.1:18080; no other container is touched).
#
#   tools/itest/run-vfs.sh [workdir]   # (re)creates the stack and runs steps 1-6
#   tools/itest/run.sh --down          # removes the stack and its volume
#
# Downloads are counted in the access log of the ncrs-itest-proxy container.
# Step 6 (the round trip with the official engine) needs the oracle of
# tools/bench/build-oracle.sh; tools/itest/build-vfs-oracle.sh adds its
# suffix plugin and nextcloudcmd-vfs. Without them step 6 is skipped
# (NCRS_VFS_ORACLE=require makes that a failure).
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
compose=(docker compose -f "$here/compose.yml" -p ncrs-itest)
root="$(cd "$here/../.." && pwd)"
work="${1:-$HOME/.cache/ncrs-itest-vfs}"
url=http://127.0.0.1:18080
user=admin
pass=ncrs-itest-admin-pw
dav="$url/remote.php/dav/files/$user"
auth=(-u "$user:$pass")
ncsync="$root/target/debug/ncsync"
ncsyncd="$root/target/debug/ncsyncd"
oracle="${NCRS_ORACLE_DIR:-$HOME/.cache/ncrs-oracle/nccmd-34.0.5}"
oracle_image=ghcr.io/nextcloud/continuous-integration-client-qt6:client-sid-6.10.2-4
occ() { docker exec -u www-data ncrs-itest-nc php occ "$@"; }
fail() { echo "FAIL: $*" >&2; [[ -f "$work/daemon.log" ]] && tail -40 "$work/daemon.log" >&2; exit 1; }
remote_has() { [[ "$(curl -s -o /dev/null -w '%{http_code}' "${auth[@]}" -X PROPFIND -H 'Depth: 0' "$dav/$1")" == 207 ]]; }
put() { printf '%s' "$2" | curl -sf "${auth[@]}" -T - "$dav/$1" >/dev/null || fail "PUT $1"; }
# wait_for SECONDS DESCRIPTION COMMAND...: prints the time it took
wait_for() {
    local limit=$1 what=$2 start=$SECONDS
    shift 2
    while ! "$@"; do
        (( SECONDS - start < limit )) || fail "$what not within ${limit}s"
        sleep 0.5
    done
    echo "   $what after $(( SECONDS - start ))s"
}
# transfers of the clients (GET/PUT under the WebDAV files root, user agent
# "mirall/...", not curl) since the last mark
log_mark=0
mark() { log_mark="$(docker logs ncrs-itest-proxy 2>&1 | wc -l)"; }
gets() { docker logs ncrs-itest-proxy 2>&1 | tail -n "+$((log_mark + 1))" | grep "\"GET /remote.php/dav/files/$user/${1:-}" | grep -c mirall || true; }
puts() { docker logs ncrs-itest-proxy 2>&1 | tail -n "+$((log_mark + 1))" | grep "\"PUT /remote.php/dav/files/$user/${1:-}" | grep -c mirall || true; }
# the engine holds the journal in exclusive locking mode (like upstream):
# read a copy of the database and its WAL, taken while the folder is idle
db_copy() {
    local src="$1" dst="$work/journal-copy"
    rm -rf "$dst" && mkdir -p "$dst"
    cp "$src" "$dst/j.db"
    [[ -f "$src-wal" ]] && cp "$src-wal" "$dst/j.db-wal"
    echo "$dst/j.db"
}
db() { sqlite3 "$(db_copy "$(ls "$work"/local/.sync_*.db)")" "$1"; }
row_type() { db "SELECT type FROM metadata WHERE path='$1'"; }

(cd "$root" && cargo build -q -p ncsync -p ncsyncd)

echo "0. fresh server"
"${compose[@]}" --profile push down -v 2>/dev/null || true
"${compose[@]}" up -d
for _ in $(seq 120); do
    curl -s "$url/status.php" | grep -q '"installed":true' && break
    sleep 5
done
curl -s "$url/status.php" | grep -q '"installed":true' || fail "server not ready"
app_password="$(docker exec -e NC_PASS="$pass" -u www-data ncrs-itest-nc php occ user:auth-tokens:add --password-from-env --name=ncsyncd-itest "$user" | tail -1)"
[[ -n "$app_password" ]] || fail "no app password"
curl -sf "${auth[@]}" -X MKCOL "$dav/dir" >/dev/null || fail "MKCOL dir"
put a.txt "aaaa"
put dir/b.txt "bbbbbb"
put dir/c.txt "cc"

pkill_daemon() { [[ -f "$work/daemon.pid" ]] && kill "$(cat "$work/daemon.pid")" 2>/dev/null || true; }
pkill_daemon
rm -rf "$work" && mkdir -p "$work/local" "$work/config" "$work/state" "$work/run"
export XDG_CONFIG_HOME="$work/config" XDG_STATE_HOME="$work/state" XDG_RUNTIME_DIR="$work/run"
printf '%s\n' "$app_password" > "$work/app-password"
"$ncsync" account add "$url" -u "$user" --app-password-file "$work/app-password" >/dev/null || fail "account add"

echo "1. folder add --virtual-files: placeholders only"
"$ncsync" folder add "$work/local" --virtual-files | grep -qi "virtual files" || fail "folder add --virtual-files"
cfg="$XDG_CONFIG_HOME/ncsyncd/ncsyncd.cfg"
grep -q 'FoldersWithPlaceholders\\1\\virtualFilesMode=suffix' "$cfg" || fail "not a suffix folder: $(cat "$cfg")"
printf '\n[Nextcloud]\nremotePollInterval=600000\n' >> "$cfg"
mark
"$ncsyncd" --official-config /nonexistent > "$work/daemon.log" 2>&1 &
echo $! > "$work/daemon.pid"
trap pkill_daemon EXIT
daemon_up() { "$ncsync" status >/dev/null 2>&1; }
wait_for 60 "control socket" daemon_up
status() { "$ncsync" status --json; }
idle() { status | python3 -c 'import json,sys; d=json.load(sys.stdin); f=d["folders"][0]; sys.exit(0 if f["status"]=="Success" and not f["syncing"] and not f["scheduled"] else 1)'; }
wait_for 90 "initial sync" test -f "$work/local/dir/b.txt.nextcloud"
wait_for 60 "idle" idle
for f in a.txt dir/b.txt dir/c.txt Readme.md; do
    [[ -f "$work/local/$f.nextcloud" ]] || fail "$f.nextcloud missing"
    [[ -e "$work/local/$f" ]] && fail "$f was downloaded"
    [[ "$(stat -c %s "$work/local/$f.nextcloud")" == 1 ]] || fail "$f.nextcloud is not 1 byte"
    [[ "$(row_type "$f.nextcloud")" == 4 ]] || fail "$f: journal type $(row_type "$f.nextcloud")"
done
remote_mtime="$(curl -s "${auth[@]}" -X PROPFIND -H 'Depth: 0' "$dav/a.txt" | grep -o '<d:getlastmodified>[^<]*' | cut -d'>' -f2)"
[[ "$(stat -c %Y "$work/local/a.txt.nextcloud")" == "$(date -d "$remote_mtime" +%s)" ]] || fail "placeholder mtime is not the remote one"
[[ "$(gets)" == 0 ]] || fail "$(gets) downloads during the initial sync"
[[ "$("$ncsync" availability "$work/local")" == *"Available online only"* ]] || fail "root availability"

echo "2. hydrate a file"
mark
"$ncsync" hydrate --wait "$work/local/a.txt.nextcloud" | grep -q "downloaded to" || fail "hydrate"
[[ "$(cat "$work/local/a.txt")" == aaaa ]] || fail "a.txt content"
[[ -e "$work/local/a.txt.nextcloud" ]] && fail "a.txt.nextcloud left behind"
[[ "$(row_type a.txt)" == 0 ]] || fail "a.txt journal type $(row_type a.txt)"
[[ "$(gets a.txt)" == 1 ]] || fail "$(gets a.txt) GET of a.txt"
[[ "$(gets)" == 1 ]] || fail "$(gets) downloads for one hydration"

echo "3. availability of a directory"
wait_for 60 "idle" idle
mark
"$ncsync" availability "$work/local/dir" --always-local >/dev/null || fail "availability --always-local"
wait_for 60 "dir hydrated" test -f "$work/local/dir/c.txt"
wait_for 60 "idle" idle
[[ -f "$work/local/dir/b.txt" && ! -e "$work/local/dir/b.txt.nextcloud" ]] || fail "dir/b.txt not hydrated"
[[ "$(gets dir/)" == 2 ]] || fail "$(gets dir/) downloads under dir"
[[ "$("$ncsync" availability "$work/local/dir")" == *"Always available locally"* ]] || fail "dir availability"
"$ncsync" availability "$work/local/dir" --online-only >/dev/null || fail "availability --online-only"
wait_for 60 "dir dehydrated" test -f "$work/local/dir/c.txt.nextcloud"
wait_for 60 "idle" idle
[[ -e "$work/local/dir/b.txt" || -e "$work/local/dir/c.txt" ]] && fail "dir not dehydrated"
[[ "$(row_type dir/b.txt.nextcloud)" == 4 ]] || fail "dir/b.txt journal type"
[[ "$("$ncsync" availability "$work/local/dir")" == *"Available online only"* ]] || fail "dir availability"

echo "4. remote new file, local edit, remote change of a placeholder"
mark
put new.txt "new"
put dir/b.txt "b-changed-remotely"
echo "local edit" > "$work/local/a.txt"
"$ncsync" sync-now 1 >/dev/null
wait_for 60 "new.txt placeholder" test -f "$work/local/new.txt.nextcloud"
wait_for 60 "idle" idle
[[ -e "$work/local/new.txt" ]] && fail "new.txt was downloaded"
[[ "$(curl -s "${auth[@]}" "$dav/a.txt")" == "local edit" ]] || fail "a.txt not uploaded"
[[ "$(puts a.txt)" == 1 ]] || fail "$(puts a.txt) PUT of a.txt"
[[ "$(gets)" == 0 ]] || fail "$(gets) downloads for metadata changes"
[[ "$(db "SELECT filesize FROM metadata WHERE path='dir/b.txt.nextcloud'")" == 18 ]] || fail "dir/b.txt metadata not updated"

echo "5. virtual files off, then on again"
out="$("$ncsync" folder vfs 1 off)" || fail "folder vfs off: $out"
wait_for 60 "everything downloaded" test -f "$work/local/new.txt"
wait_for 90 "idle" idle
[[ -z "$(find "$work/local" -name '*.nextcloud')" ]] || fail "placeholders left: $(find "$work/local" -name '*.nextcloud')"
[[ "$(db "SELECT count(*) FROM metadata WHERE type IN (4,5)")" == 0 ]] || fail "type 4/5 rows left"
[[ "$(cat "$work/local/dir/b.txt")" == b-changed-remotely ]] || fail "dir/b.txt content"
grep -q 'Folders\\1\\virtualFilesMode=off' "$cfg" || fail "the folder was not switched off"
out="$("$ncsync" folder vfs 1 on)" || fail "folder vfs on: $out"
grep -q 'FoldersWithPlaceholders\\1\\virtualFilesMode=suffix' "$cfg" || fail "the folder was not switched on"
"$ncsync" sync-now 1 >/dev/null
wait_for 90 "idle" idle
[[ -z "$(find "$work/local" -name '*.nextcloud')" ]] || fail "files were dehydrated by vfs on"
[[ "$("$ncsync" availability "$work/local")" == *"Currently available locally"* ]] || fail "root availability after on"
mark
put later.txt "later"
"$ncsync" sync-now 1 >/dev/null
wait_for 60 "later.txt" bash -c "test -e '$work/local/later.txt' || test -e '$work/local/later.txt.nextcloud'"
wait_for 60 "idle" idle
grep -q "Consistency check failed" "$work/daemon.log" && fail "the journal was found broken"
pkill_daemon
for _ in $(seq 60); do kill -0 "$(cat "$work/daemon.pid")" 2>/dev/null || break; sleep 0.5; done
trap - EXIT

echo "6. round trip with the official engine (suffix folder made by it)"
nccmd="$oracle/vfs/nextcloudcmd-vfs"
if [[ ! -x "$nccmd" || ! -f "$oracle/build/bin/nextcloudsync_vfs_suffix.so" ]]; then
    [[ "${NCRS_VFS_ORACLE:-}" == require ]] && fail "no oracle (tools/itest/build-vfs-oracle.sh)"
    echo "   skipped: no $nccmd (tools/itest/build-vfs-oracle.sh)"
    echo "all good (tear down with: $here/run.sh --down)"
    exit 0
fi
# only the official folder is left in our configuration
"$ncsync" folder remove 1 >/dev/null || fail "folder remove"
off="$work/official"
mkdir -p "$off"
# PinState: 2 OnlineOnly (the root pin of a new virtual files folder,
# owncloudsetupwizard.cpp), dir/ AlwaysLocal (1)
oracle_sync() {
    docker run --rm --name ncrs-itest-oracle-vfs --network host --user "$(id -u):$(id -g)" \
        -e HOME=/tmp -e QT_PLUGIN_PATH=/work/build/bin -e NCRS_VFS_SUFFIX=1 \
        -e NCRS_VFS_PINS="${1:-}" -v "$off:$off" -v "$oracle:/work:ro" \
        "$oracle_image" /work/vfs/nextcloudcmd-vfs --logdebug --non-interactive -u "$user" -p "$pass" "$off" "$url" \
        > "$work/oracle.log" 2>&1 || { tail -30 "$work/oracle.log" >&2; fail "official sync"; }
}
oracle_sync "=2;dir=1"
# the first sync creates dir/ with the root's pin (discovery.cpp
# computePinState: the folder did not exist locally); the second one
# hydrates it
oracle_sync
wait_for 1 "official placeholders" test -f "$off/a.txt.nextcloud"
[[ -f "$off/dir/b.txt" && -f "$off/later.txt.nextcloud" ]] || fail "official layout: $(cd "$off" && find . | sort)"
journal="$(cd "$off" && ls .sync_*.db)"
odb() { sqlite3 "$off/$journal" "$1"; }
tables() {
    odb "SELECT path, inode, uid, mode, modtime, type, md5, fileid, remotePerm, filesize, ignoredChildrenRemote, contentchecksumtypeid, contentChecksum, e2eMangledName, isE2eEncrypted, lock, lockType, lockOwnerDisplayName, lockOwnerId, lockOwnerEditor, lockTime, lockTimeout, lockToken, isShared, lastShareStateFetchedTimestmap, sharedByMe, isLivePhoto, livePhotoFile, quotaBytesUsed, quotaBytesAvailable FROM metadata ORDER BY path"
    odb "SELECT path, pinState FROM flags ORDER BY path"
}
tables > "$work/tables.official"
cat > "$work/official.cfg" <<CFG
[General]
isVfsEnabled=true

[Accounts]
0\\FoldersWithPlaceholders\\1\\ignoreHiddenFiles=false
0\\FoldersWithPlaceholders\\1\\journalPath=$journal
0\\FoldersWithPlaceholders\\1\\localPath=$off/
0\\FoldersWithPlaceholders\\1\\paused=false
0\\FoldersWithPlaceholders\\1\\targetPath=/
0\\FoldersWithPlaceholders\\1\\version=2
0\\FoldersWithPlaceholders\\1\\virtualFilesMode=suffix
0\\authType=webflow
0\\dav_user=$user
0\\displayName=$user
0\\url=$url
0\\version=13
0\\webflow_user=$user
version=13
CFG
"$ncsync" takeover "$off" --from "$work/official.cfg" --app-password-file "$work/app-password" > "$work/takeover.log" 2>&1 \
    || { cat "$work/takeover.log" >&2; fail "takeover"; }
mark
"$ncsyncd" --official-config "$work/official.cfg" > "$work/daemon2.log" 2>&1 &
echo $! > "$work/daemon.pid"
trap pkill_daemon EXIT
wait_for 60 "control socket" daemon_up
idle_all() { status | python3 -c 'import json,sys; d=json.load(sys.stdin); sys.exit(0 if d["folders"] and all(f["status"]=="Success" and not f["syncing"] and not f["scheduled"] for f in d["folders"]) else 1)'; }
wait_for 120 "our first sync of the official folder" idle_all
[[ "$(gets)" == 0 && "$(puts)" == 0 ]] || fail "our first sync transferred: $(gets) GET, $(puts) PUT"
grep -q "Consistency check failed" "$work/daemon2.log" && fail "the official journal was found broken"
pkill_daemon
for _ in $(seq 60); do kill -0 "$(cat "$work/daemon.pid")" 2>/dev/null || break; sleep 0.5; done
trap - EXIT
tables > "$work/tables.ours"
diff -u "$work/tables.official" "$work/tables.ours" || fail "our sync changed the metadata or flags tables"
folder_alias="$(sed -n 's/^Took over folder \([^ ]*\) (.*/\1/p' "$work/takeover.log")"
"$ncsync" handback "$folder_alias" > "$work/handback.log" 2>&1 \
    || { cat "$work/handback.log" >&2; fail "handback"; }
grep -q "localPath=$off/" "$work/official.cfg" || fail "the folder is not back in the official configuration"
mark
oracle_sync
[[ "$(gets)" == 0 && "$(puts)" == 0 ]] || fail "the official sync after hand-back transferred: $(gets) GET, $(puts) PUT"
others="$(grep -oE 'CSYNC_INSTRUCTION_[A-Z_]+' "$work/oracle.log" | sort | uniq -c | grep -v CSYNC_INSTRUCTION_NONE || true)"
[[ -z "$others" ]] || fail "the official sync after hand-back is not a no-op: $others"
grep -q CSYNC_INSTRUCTION_NONE "$work/oracle.log" || fail "no instruction in the official log"
tables > "$work/tables.back"
diff -u "$work/tables.official" "$work/tables.back" || fail "the official sync changed the tables after hand-back"

echo "all good (tear down with: $here/run.sh --down)"
