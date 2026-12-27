#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# End-to-end check of `ncsync mount` (FUSE, Linux) against a throw-away
# Nextcloud with redis and notify_push. It runs on its own compose project
# (default `ncrs-mounttest` on 127.0.0.1:18083, a copy of tools/itest made
# by tools/guitest/stack.sh), so it never touches another stack or any
# other container.
#
#   tools/itest/run-mount.sh [workdir]        # (re)creates the stack, runs the scenario
#   REUSE=1 tools/itest/run-mount.sh          # keeps an installed stack
#   NCRS_PROJECT=ncrs-itest NCRS_PORT=18080 tools/itest/run-mount.sh
#
# Needs /dev/fuse, fusermount3, curl and python3. The folder listing TTL is
# 10 minutes: a server change seen on the mount within seconds came
# through notify_push. Chunks are 4 MB (OWNCLOUD_*_CHUNK_SIZE), so that the
# large files of the scenario go through chunked uploads.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
project="${NCRS_PROJECT:-ncrs-mounttest}"
port="${NCRS_PORT:-18083}"
work="${1:-$HOME/.cache/$project}"
stack="$("$root/tools/guitest/stack.sh" "$project" "$port" "$work/stack")"
compose=(docker compose -f "$stack/compose.yml" -p "$project")
url="http://127.0.0.1:$port"
user=admin
pass=ncrs-itest-admin-pw
dav="$url/remote.php/dav/files/$user"
auth=(-u "$user:$pass")
ncsync="$root/target/debug/ncsync"
# Each run gets fresh folders (nothing is deleted).
run="$work/runs/$(date +%Y%m%d-%H%M%S)"
mnt="$run/mnt"
occ() { docker exec -u www-data "$project-nc" php occ "$@"; }
mount_pid=
cleanup() {
    if [[ -n "$mount_pid" ]] && kill -0 "$mount_pid" 2>/dev/null; then
        kill -INT "$mount_pid" 2>/dev/null || true
        for _ in $(seq 1 20); do kill -0 "$mount_pid" 2>/dev/null || break; sleep 0.5; done
    fi
    mountpoint -q "$mnt" 2>/dev/null && fusermount3 -u -z "$mnt" || true
}
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; [[ -f "$run/mount.log" ]] && tail -30 "$run/mount.log" >&2; exit 1; }
remote_has() { [[ "$(curl -s -o /dev/null -w '%{http_code}' "${auth[@]}" -X PROPFIND -H 'Depth: 0' "$dav/$1")" == 207 ]]; }
# wait_for SECONDS DESCRIPTION COMMAND...: prints the time it took
wait_for() {
    local limit=$1 what=$2 start ms
    start=$(date +%s%N)
    shift 2
    for _ in $(seq 1 $((limit * 10))); do
        if "$@"; then
            ms=$(( ($(date +%s%N) - start) / 1000000 ))
            printf '   %s after %d.%03ds\n' "$what" $((ms / 1000)) $((ms % 1000))
            return 0
        fi
        sleep 0.1
    done
    fail "$what not within ${limit}s"
}

(cd "$root" && cargo build -q -p ncsync)

echo "0. server with redis and notify_push ($project on port $port)"
if [[ "${REUSE:-}" != 1 ]] || ! curl -s "$url/status.php" | grep -q '"installed":true'; then
    "${compose[@]}" --profile push down -v 2>/dev/null || true
    "${compose[@]}" up -d
    for _ in $(seq 120); do
        curl -s "$url/status.php" | grep -q '"installed":true' && break
        sleep 5
    done
    curl -s "$url/status.php" | grep -q '"installed":true' || fail "server not ready"
fi
occ app:install notify_push >/dev/null 2>&1 || occ app:enable notify_push >/dev/null
subnet="$(docker network inspect "$project-net" -f '{{(index .IPAM.Config 0).Subnet}}')"
occ config:system:set trusted_proxies 0 --value="$subnet" >/dev/null
"${compose[@]}" --profile push up -d push
for _ in $(seq 30); do
    occ notify_push:setup "$url/push" >/dev/null 2>&1 && break
    sleep 2
done
occ notify_push:setup "$url/push" | grep -q "configuration saved" || fail "notify_push setup"
app_password="$(docker exec -e NC_PASS="$pass" -u www-data "$project-nc" php occ user:auth-tokens:add --password-from-env --name=ncsync-mount-itest "$user" | tail -1)"
[[ -n "$app_password" ]] || fail "no app password"

echo "1. account (in $run)"
mkdir -p "$mnt" "$run/config" "$run/state" "$run/xdg-run" "$run/cache" "$run/out"
chmod 700 "$run/xdg-run"
export XDG_CONFIG_HOME="$run/config" XDG_STATE_HOME="$run/state" XDG_RUNTIME_DIR="$run/xdg-run"
printf '%s\n' "$app_password" > "$run/app-password"
"$ncsync" account add "$url" -u "$user" --app-password-file "$run/app-password" >/dev/null \
    || fail "account add"

echo "2. test files on the server"
curl -s "${auth[@]}" -X DELETE "$dav/mounttest" >/dev/null || true
curl -s -f "${auth[@]}" -X MKCOL "$dav/mounttest" >/dev/null || fail "MKCOL"
curl -s -f "${auth[@]}" -X MKCOL "$dav/mounttest/images" >/dev/null || fail "MKCOL"
python3 -I - "$run/out" <<'EOF'
import struct, sys, zlib, os
out = sys.argv[1]
def png(w, h, seed):
    raw = b"".join(b"\0" + bytes(((x * seed + y) % 256) for x in range(w * 3)) for y in range(h))
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xffffffff)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))
for i, (w, h) in enumerate([(640, 480), (1920, 1080), (17, 3)]):
    open(os.path.join(out, f"img{i}.png"), "wb").write(png(w, h, i + 3))
EOF
for f in "$run"/out/img*.png; do
    curl -s -f "${auth[@]}" -T "$f" "$dav/mounttest/images/$(basename "$f")" >/dev/null || fail "upload $f"
done
echo "edit me" | curl -s -f "${auth[@]}" -T - "$dav/mounttest/conflict.txt" >/dev/null
head -c 30000000 /dev/urandom > "$run/out/big.bin"
head -c 9000000 /dev/urandom > "$run/out/conflict-big.bin"
curl -s -f "${auth[@]}" -T "$run/out/conflict-big.bin" "$dav/mounttest/conflict-big.bin" >/dev/null \
    || fail "upload conflict-big.bin"
echo "pending 1" | curl -s -f "${auth[@]}" -T - "$dav/mounttest/pending1.txt" >/dev/null
echo "pending 2" | curl -s -f "${auth[@]}" -T - "$dav/mounttest/pending2.txt" >/dev/null

# start_mount LOG: mounts in the background (fixed 4 MB chunks)
start_mount() {
    OWNCLOUD_CHUNK_SIZE=4000000 OWNCLOUD_MIN_CHUNK_SIZE=1000000 OWNCLOUD_MAX_CHUNK_SIZE=4000000 \
        RUST_LOG=nc_mount=info "$ncsync" mount "$mnt" --remote /mounttest --cache-dir "$run/cache" \
        --cache-size 20M --dir-cache-ttl 600s > "$1" 2>&1 &
    mount_pid=$!
    wait_for 20 "mounted" mountpoint -q "$mnt"
    # the push websocket connects in the background
    wait_for 20 "push notifications ready" grep -q "Push notifications ready" "$1"
}
# no chunked upload left behind on the server (WebDAV does not list them)
no_upload_folders() {
    [[ -z "$(docker exec -u www-data "$project-nc" sh -c \
        'ls -A "$(php occ config:system:get datadirectory)/'"$user"'/uploads" 2>/dev/null')" ]]
}
# conflict_copy_of STEM: the href of the conflict copy of STEM.ext
conflict_copy_of() {
    curl -s "${auth[@]}" -X PROPFIND -H 'Depth: 1' "$dav/mounttest/" \
        | grep -o "<d:href>[^<]*/$1%20[^<]*conflicting[^<]*" | sed 's/<d:href>//' | head -1 || true
}
has_conflict_copy() { [[ -n "$(conflict_copy_of "$1")" ]]; }
# server_has PATH CONTENT
server_has() { [[ "$(curl -s "${auth[@]}" "$dav/$1")" == "$2" ]]; }

echo "3. mount"
start_mount "$run/mount.log"

echo "4. browse and read"
[[ "$(ls "$mnt")" == "$(printf 'conflict-big.bin\nconflict.txt\nimages\npending1.txt\npending2.txt')" ]] \
    || fail "ls: $(ls "$mnt")"
[[ "$(ls "$mnt/images" | wc -l)" == 3 ]] || fail "ls images"
cp "$mnt/images/img1.png" "$run/out/copied.png"
cmp -s "$run/out/copied.png" "$run/out/img1.png" || fail "cp out differs"
python3 -I - "$mnt/images" "$run/out" <<'EOF' || fail "python read"
import hashlib, os, struct, sys
mnt, ref = sys.argv[1], sys.argv[2]
for name in sorted(os.listdir(mnt)):
    with open(os.path.join(mnt, name), "rb") as f:
        head = f.read(24)
        assert head[:8] == b"\x89PNG\r\n\x1a\n", name
        w, h = struct.unpack(">II", head[16:24])
        f.seek(0)
        data = f.read()
    assert data == open(os.path.join(ref, name), "rb").read(), name
    print(f"   python: {name} {w}x{h} {len(data)} bytes, sha256 {hashlib.sha256(data).hexdigest()[:12]}")
EOF

echo "5. a file added on the server shows through notify_push"
echo "from the web" | curl -s -f "${auth[@]}" -T - "$dav/mounttest/images/new.txt" >/dev/null
wait_for 10 "new.txt on the mount" test -f "$mnt/images/new.txt"
[[ "$(cat "$mnt/images/new.txt")" == "from the web" ]] || fail "new.txt content"
curl -s -f "${auth[@]}" -X DELETE "$dav/mounttest/images/new.txt" >/dev/null
wait_for 10 "deletion on the mount" test ! -e "$mnt/images/new.txt"

echo "6. writes on the mount are on the server at once"
echo "written on the mount" > "$mnt/written.txt"
[[ "$(curl -s "${auth[@]}" "$dav/mounttest/written.txt")" == "written on the mount" ]] || fail "new file not uploaded"
echo "more" >> "$mnt/written.txt"
[[ "$(curl -s "${auth[@]}" "$dav/mounttest/written.txt")" == "$(printf 'written on the mount\nmore')" ]] || fail "append not uploaded"
# one upload per command (none of an empty version first)
[[ "$(grep -c 'Uploaded /mounttest/written.txt' "$run/mount.log")" == 2 ]] || fail "extra uploads"
mkdir "$mnt/dir"
remote_has mounttest/dir || fail "mkdir"
mv "$mnt/written.txt" "$mnt/dir/moved.txt"
remote_has mounttest/dir/moved.txt || fail "mv"
remote_has mounttest/written.txt && fail "mv source still there"
cp "$run/out/big.bin" "$mnt/dir/big.bin"
cmp -s "$run/out/big.bin" <(curl -s "${auth[@]}" "$dav/mounttest/dir/big.bin") || fail "big file differs on the server"
grep -q "Uploaded /mounttest/dir/big.bin in 8 chunk(s)" "$run/mount.log" || fail "big file not uploaded in 8 chunks"
echo "   30 MB uploaded in 8 chunks, identical on the server"
# a chunked upload over an existing file (If on its etag)
head -c 5000000 /dev/urandom > "$run/out/big2.bin"
cp "$run/out/big2.bin" "$mnt/dir/big.bin"
cmp -s "$run/out/big2.bin" <(curl -s "${auth[@]}" "$dav/mounttest/dir/big.bin") || fail "big file not replaced"
[[ "$(grep -c "Uploaded /mounttest/dir/big.bin in 2 chunk(s)" "$run/mount.log")" == 1 ]] || fail "replacement not chunked"
no_upload_folders || fail "upload folders left on the server"
touch -d "2001-02-03 04:05:06" "$mnt/dir/moved.txt"
curl -s "${auth[@]}" -X PROPFIND -H 'Depth: 0' "$dav/mounttest/dir/moved.txt" | grep -q "Sat, 03 Feb 2001" || fail "touch -d"
rmdir "$mnt/dir" 2>/dev/null && fail "rmdir of a non-empty folder"
rm "$mnt/dir/moved.txt" "$mnt/dir/big.bin"
rmdir "$mnt/dir"
remote_has mounttest/dir && fail "rmdir"

echo "7. an edit racing a server change becomes a conflict copy"
# The web edit comes from a process started before the file is opened: a
# child of the process holding it would close a copy of its descriptor,
# which flushes (uploads) the edit early, as any close does.
(
    for _ in $(seq 1 100); do [[ -e "$run/edit-written" ]] && break; sleep 0.1; done
    echo "edited on the web" | curl -s -f "${auth[@]}" -T - "$dav/mounttest/conflict.txt" >/dev/null
    touch "$run/web-done"
) &
python3 -I - "$mnt/conflict.txt" "$run" <<'EOF2' || fail "conflict scenario"
import os, sys, time
path, run = sys.argv[1:]
fd = os.open(path, os.O_RDWR)
os.write(fd, b"edited on the mount\n")
open(os.path.join(run, "edit-written"), "w").close()
for _ in range(100):
    if os.path.exists(os.path.join(run, "web-done")):
        break
    time.sleep(0.1)
else:
    sys.exit("the web edit did not happen")
os.close(fd)
EOF2
[[ "$(curl -s "${auth[@]}" "$dav/mounttest/conflict.txt")" == "edited on the web" ]] || fail "server version overwritten"
copy="$(conflict_copy_of conflict)"
[[ -n "$copy" ]] || fail "no conflict copy"
echo "   conflict copy: $(python3 -I -c 'import sys,urllib.parse;print(urllib.parse.unquote(sys.argv[1]))' "$copy")"
[[ "$(curl -s "${auth[@]}" "$url$copy")" == "edited on the mount" ]] || fail "conflict copy content"
[[ "$(cat "$mnt/conflict.txt")" == "edited on the web" ]] || fail "mount shows the server version"

echo "7b. the same with a chunked upload"
head -c 9500000 /dev/urandom > "$run/out/conflict-big-mine.bin"
head -c 7000000 /dev/urandom > "$run/out/conflict-big-web.bin"
rm -f "$run/edit-written" "$run/web-done"
(
    for _ in $(seq 1 100); do [[ -e "$run/edit-written" ]] && break; sleep 0.1; done
    curl -s -f "${auth[@]}" -T "$run/out/conflict-big-web.bin" "$dav/mounttest/conflict-big.bin" >/dev/null
    touch "$run/web-done"
) &
python3 -I - "$mnt/conflict-big.bin" "$run" <<'EOF2' || fail "chunked conflict scenario"
import os, sys, time
path, run = sys.argv[1:]
data = open(os.path.join(run, "out", "conflict-big-mine.bin"), "rb").read()
fd = os.open(path, os.O_RDWR)
os.write(fd, data)
open(os.path.join(run, "edit-written"), "w").close()
for _ in range(300):
    if os.path.exists(os.path.join(run, "web-done")):
        break
    time.sleep(0.1)
else:
    sys.exit("the web edit did not happen")
os.close(fd)
EOF2
cmp -s "$run/out/conflict-big-web.bin" <(curl -s "${auth[@]}" "$dav/mounttest/conflict-big.bin") \
    || fail "server version of conflict-big.bin overwritten"
copy="$(conflict_copy_of conflict-big)"
[[ -n "$copy" ]] || fail "no conflict copy of conflict-big.bin"
echo "   conflict copy: $(python3 -I -c 'import sys,urllib.parse;print(urllib.parse.unquote(sys.argv[1]))' "$copy")"
cmp -s "$run/out/conflict-big-mine.bin" <(curl -s "${auth[@]}" "$url$copy") || fail "chunked conflict copy content"
grep -q "conflict-big (conflicting edit [^)]*).bin in 3 chunk(s)" "$run/mount.log" || fail "conflict copy not chunked"
no_upload_folders || fail "upload folders left on the server after the 412"

echo "8. edits a killed mount could not upload are sent by the next mount"
rm -f "$run/edit-written"
python3 -I - "$mnt" "$run" <<'EOF2' &
import os, sys, time
mnt, run = sys.argv[1:]
fds = []
for name in ("pending1.txt", "pending2.txt"):
    fd = os.open(os.path.join(mnt, name), os.O_WRONLY | os.O_TRUNC)
    os.write(fd, f"{name} edited before the crash\n".encode())
    fds.append(fd)
open(os.path.join(run, "edit-written"), "w").close()
time.sleep(60)  # killed with the mount below
EOF2
writer=$!
wait_for 10 "edits written" test -e "$run/edit-written"
kill -KILL "$mount_pid"
for _ in $(seq 1 40); do kill -0 "$mount_pid" 2>/dev/null || break; sleep 0.25; done
mount_pid=
kill "$writer" 2>/dev/null || true
wait "$writer" 2>/dev/null || true
fusermount3 -u -z "$mnt" 2>/dev/null || true
[[ "$(curl -s "${auth[@]}" "$dav/mounttest/pending1.txt")" == "pending 1" ]] || fail "pending1 uploaded early"
[[ "$(ls "$run/cache/work" | grep -c '\.json$')" == 2 ]] || fail "no records in work/: $(ls -a "$run/cache/work")"
echo "pending 2 changed on the web" | curl -s -f "${auth[@]}" -T - "$dav/mounttest/pending2.txt" >/dev/null
start_mount "$run/mount2.log"
wait_for 20 "pending1.txt on the server" \
    server_has mounttest/pending1.txt "pending1.txt edited before the crash"
wait_for 20 "pending2.txt conflict copy" has_conflict_copy pending2
[[ "$(curl -s "${auth[@]}" "$dav/mounttest/pending2.txt")" == "pending 2 changed on the web" ]] \
    || fail "pending2.txt overwritten"
[[ "$(curl -s "${auth[@]}" "$url$(conflict_copy_of pending2)")" == "pending2.txt edited before the crash" ]] \
    || fail "pending2 conflict copy content"
grep "earlier mount" "$run/mount2.log" | sed 's/^/   log: /'
[[ -z "$(ls "$run/cache/work" | grep -v '^\.lock$')" ]] || fail "work/ not emptied: $(ls -a "$run/cache/work")"
[[ "$(cat "$mnt/pending1.txt")" == "pending1.txt edited before the crash" ]] || fail "mount shows the resent edit"

echo "9. Ctrl-C unmounts"
kill -INT "$mount_pid"
for _ in $(seq 1 40); do kill -0 "$mount_pid" 2>/dev/null || break; sleep 0.25; done
kill -0 "$mount_pid" 2>/dev/null && fail "ncsync mount still running"
mountpoint -q "$mnt" && fail "still mounted"
mount_pid=
echo "OK"
