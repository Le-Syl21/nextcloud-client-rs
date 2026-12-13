#!/bin/bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# The file manager checks of nc-client on Linux, with the real file
# managers in a Debian 13 container (Dockerfile here), against the itest
# server (tools/itest, or a parallel copy: NCRS_PROJECT/NCRS_PORT as in
# tools/guitest/run.sh):
#   - the socket API ($XDG_RUNTIME_DIR/nc-client/socket) answers the
#     extension's protocol;
#   - Nautilus, Nemo and Caja load contrib/linux/file-manager/syncstate.py
#     (emblems on the synced files, the nc-client context menu);
#   - Dolphin loads the plugins built from contrib/linux/dolphin;
#   - libcloudproviders sees the provider and its account (the folders in
#     GNOME Files' sidebar).
# Screenshots (fm-*.png) and logs are left in the work directory (first
# argument). FM_HOLD=1 keeps the session for manual checks (docker exec;
# touch <work dir>/stop ends it); FM_MODE=wizard|legacy starts the
# session.sh modes of the same name instead (with FM_HOLD).
#
#   tools/guitest/fm/fm.sh [work dir]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
guitest="$(cd "$here/.." && pwd)"
root="$(cd "$here/../../.." && pwd)"
work="${1:-$HOME/.cache/ncrs-guitest-fm}"
fail() { echo "FAIL: $*" >&2; exit 1; }
project=${NCRS_PROJECT:-ncrs-itest} port=${NCRS_PORT:-18080}
export NCRS_URL=http://127.0.0.1:$port NCRS_NC=$project-nc
mkdir -p "$work"
rm -rf "$work/file-manager" && cp -r "$root/contrib/linux/file-manager" "$work/file-manager"
rm -rf "$work/file-manager/__pycache__"
cp "$root/contrib/linux/io.github.le_syl21.nc_client.cloud-providers.ini" "$work/cloud-providers.ini"
cp "$here/session.sh" "$here/probe.py" "$guitest/sni_watcher.py" "$guitest/notify_recorder.py" "$work/"
mkdir -p "$work/share"
cp "$root/contrib/linux/io.github.le_syl21.nc_client.desktop" "$root/contrib/linux/io.github.le_syl21.nc_client.xml" "$work/share/"
docker build -q -t ncgui-fm "$here" >/dev/null
cargo build -q --manifest-path "$root/Cargo.toml" -p nc-client -p ncsync --features nc-client/inspection
cargo run -q --manifest-path "$root/Cargo.toml" -p nc-gui --example app_icon -- "$work/icons" 256
cp "$work/icons/256.png" "$work/share/"
# the Dolphin plugins, built in the image against KF6
mkdir -p "$work/dolphin-build"
docker run --rm --user "$(id -u):$(id -g)" -v "$root/contrib/linux/dolphin:/src:ro" -v "$work/dolphin-build:/b" ncgui-fm \
    bash -c 'cd /b && cmake /src -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release >cmake.log 2>&1 && make -j"$(nproc)" >make.log 2>&1 && rm -rf root && make install DESTDIR=/b/root >install.log 2>&1' \
    || fail "Dolphin plugins build (see $work/dolphin-build/*.log)"
compose_dir=$("$guitest/stack.sh" "$project" "$port" "$work/stack")
docker compose -f "$compose_dir/compose.yml" -p "$project" up -d >/dev/null 2>&1
for _ in $(seq 1 60); do
    curl -s "$NCRS_URL/status.php" | grep -q '"installed":true' && break
    read -rt 3 <> <(:) || true
done
docker exec -e NC_PASS=ncrs-itest-admin-pw -u www-data "$NCRS_NC" php occ user:auth-tokens:add \
    --password-from-env --name=ncrs-guitest-fm admin | tail -1 > "$work/app-password"
chmod 600 "$work/app-password"
# a shared file, for the shared emblem and the share menu entries
curl -s -u admin:ncrs-itest-admin-pw -H 'OCS-APIRequest: true' "$NCRS_URL/ocs/v2.php/apps/files_sharing/api/v1/shares?path=/Readme.md" \
    | grep -q '<share_type>3</share_type>' || curl -s -o /dev/null -u admin:ncrs-itest-admin-pw -H 'OCS-APIRequest: true' -X POST \
    -d path=/Readme.md -d shareType=3 "$NCRS_URL/ocs/v2.php/apps/files_sharing/api/v1/shares"

mode=${FM_MODE:-synced}
if [ "$mode" = legacy ]; then
    # the official client's folder: user "legacy" synced by the official
    # nextcloudcmd (tools/bench/build-oracle.sh), its journal kept
    oracle=${NCRS_ORACLE:-$HOME/.cache/ncrs-oracle/nccmd-34.0.5}
    [ -x "$oracle/build/bin/nextcloudcmd" ] || fail "no oracle: run tools/bench/build-oracle.sh"
    docker exec -e OC_PASS=legacy-secret-pw-123 -u www-data "$NCRS_NC" php occ user:add --password-from-env legacy >/dev/null 2>&1 || true
    rm -rf "$work/legacy" && mkdir -p "$work/legacy/Nextcloud"
    docker exec -e NC_PASS=legacy-secret-pw-123 -u www-data "$NCRS_NC" php occ user:auth-tokens:add \
        --password-from-env --name=official-client legacy | tail -1 > "$work/legacy/app-password"
    docker run --rm --network host --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$work:/w" -v "$oracle:/work:ro" \
        "${NCRS_ORACLE_IMAGE:-ghcr.io/nextcloud/continuous-integration-client-qt6:client-sid-6.10.2-4}" \
        /work/build/bin/nextcloudcmd -s --non-interactive -u legacy -p legacy-secret-pw-123 /w/legacy/Nextcloud "$NCRS_URL" \
        > "$work/legacy/nextcloudcmd.log" 2>&1 || fail "nextcloudcmd (see $work/legacy/nextcloudcmd.log)"
    journal=$(cd "$work/legacy/Nextcloud" && ls .sync_*.db)
    cat > "$work/legacy/nextcloud.cfg" <<CFG
[General]
clientVersion=34.0.5
isVfsEnabled=false

[Accounts]
0\Folders\1\ignoreHiddenFiles=false
0\Folders\1\journalPath=$journal
0\Folders\1\localPath=/w/legacy/Nextcloud/
0\Folders\1\paused=false
0\Folders\1\targetPath=/
0\Folders\1\version=2
0\Folders\1\virtualFilesMode=off
0\authType=webflow
0\dav_user=legacy
0\displayName=Legacy User
0\url=$NCRS_URL
0\version=13
0\webflow_user=legacy
version=13
CFG
fi

bin="$root/target/debug"
name=ncgui-fm-$$
lib=/usr/lib/x86_64-linux-gnu
plugins="$work/dolphin-build/root$lib"
rm -f "$work/env"
docker run -d --rm --init --name "$name" --network host --user "$(id -u):$(id -g)" -v "$work:/w" -e NCRS_URL \
    -v "$bin/nc-client:/usr/local/bin/nc-client:ro" -v "$bin/ncsync:/usr/local/bin/ncsync:ro" \
    -v "$plugins/libnc-clientdolphinpluginhelper.so:$lib/libnc-clientdolphinpluginhelper.so:ro" \
    -v "$plugins/qt6/plugins/kf6/overlayicon/nc-clientdolphinoverlayplugin.so:$lib/qt6/plugins/kf6/overlayicon/nc-clientdolphinoverlayplugin.so:ro" \
    -v "$plugins/qt6/plugins/kf6/kfileitemaction/nc-clientdolphinactionplugin.so:$lib/qt6/plugins/kf6/kfileitemaction/nc-clientdolphinactionplugin.so:ro" \
    ncgui-fm bash /w/session.sh "$mode" >/dev/null
stop() { touch "$work/stop"; docker stop -t 10 "$name" >/dev/null 2>&1 || true; }
ex() { docker exec "$name" bash -c "source /w/env; $1"; }
exd() { docker exec -d "$name" bash -c "source /w/env; $1"; }
wait_s() { read -rt "$1" <> <(:) || true; }
for _ in $(seq 1 30); do [ -s "$work/env" ] && break; wait_s 1; done
if [ "$mode" != synced ] || [ -n "${FM_HOLD:-}" ]; then
    echo "session $name ($mode) kept until $work/stop exists"
    exit 0
fi
trap stop EXIT
for _ in $(seq 1 120); do grep -q 'Last sync was successful' "$work/tray.jsonl" 2>/dev/null && break; wait_s 2; done
grep -q 'Last sync was successful' "$work/tray.jsonl" || fail "first sync (see $work/gui.log)"

echo "socket API and libcloudproviders"
ex "python3 /w/probe.py /w/home/Nextcloud" > "$work/probe.out" 2>&1 || { cat "$work/probe.out"; fail "probe"; }
sed 's/^/  /' "$work/probe.out"

# each file manager on the sync folder: a screenshot, and the extension's
# start message for the Python ones
shoot() { # name, command, process name
    echo "$1"
    exd "cd /w/home/Nextcloud && PYTHONUNBUFFERED=1 $2 > /w/$1.log 2>&1"
    wait_s 15
    ex "import -window root /w/fm-$1.png"
    local pid
    pid=$(ex "pgrep -x $3" || true)
    [ -n "$pid" ] && ex "kill $pid" || true
    wait_s 2
}
shoot nautilus "nautilus --new-window /w/home/Nextcloud" nautilus
shoot nemo "nemo /w/home/Nextcloud" nemo
shoot caja "caja --no-desktop /w/home/Nextcloud" caja
shoot dolphin "XDG_CURRENT_DESKTOP=KDE KDE_SESSION_VERSION=6 KDE_FULL_SESSION=true QT_QPA_PLATFORM=xcb dolphin /w/home/Nextcloud" dolphin
for fm in nautilus nemo caja; do
    grep -q "Initializing nc-client-client-$fm extension" "$work/$fm.log" || fail "$fm did not load the extension (see $work/$fm.log)"
done
echo "OK (screenshots in $work)"
