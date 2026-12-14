#!/bin/bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Runs inside the ncgui-bench container (see run.sh): one scenario of
# nc-client against the itest server, in a throw-away home under /w.
set -u
scenario="$1"
export HOME=/w/home XDG_CONFIG_HOME=/w/home/.config XDG_STATE_HOME=/w/home/.local/state XDG_DATA_HOME=/w/home/.local/share
export XDG_RUNTIME_DIR=/w/run LIBGL_ALWAYS_SOFTWARE=1 DISPLAY=:7 RUST_LOG=warn
rm -rf "$HOME" "$XDG_RUNTIME_DIR"
mkdir -p "$HOME/Nextcloud" "$XDG_RUNTIME_DIR" && chmod 700 "$XDG_RUNTIME_DIR"
wait_s() { read -rt "$1" <> <(:) 2>/dev/null; }
Xvfb :7 -screen 0 800x720x24 >/dev/null 2>&1 & xvfb=$!
eval "$(dbus-launch --sh-syntax)"
# a Secret Service with an unlocked "login" collection (the default alias)
echo -n ncrs-guitest | gnome-keyring-daemon --login >/dev/null 2>&1
gnome-keyring-daemon --start --components=secrets >/dev/null 2>&1
cfg=$XDG_CONFIG_HOME/ncsyncd/ncsyncd.cfg
mkdir -p "$(dirname "$cfg")"
if [ "$scenario" != wizard ]; then
    # no Secret Service in the container: the app password comes from a file
    u="${NCRS_USER:-admin}"
    printf '[Accounts]\n0\\authType=webflow\n0\\dav_user=%s\n0\\url=%s\n0\\webflow_user=%s\n0\\ncsyncd_passwordFile=/w/app-password\nversion=13\n' "$u" "${NCRS_URL:-http://127.0.0.1:18080}" "$u" > "$cfg"
    ncsync folder add "$HOME/Nextcloud" >/dev/null
fi
case "$scenario" in
wizard)
    # a first start: no configuration; walk.py drives the window from the
    # host through the inspection port, then creates /w/stop
    # desktop notifications are recorded in /w/notify.jsonl
    rm -f /w/notify.jsonl
    python3 /w/notify_recorder.py /w/notify.jsonl & recorder=$!
    wait_s 1
    EGUI_INSPECTION=1 RUST_LOG=info nc-client > /w/gui.log 2>&1 & gui=$!
    for _ in $(seq 1 600); do [ -e /w/stop ] && break; wait_s 1; done
    kill $gui $recorder
    ;;
hold)
    # an account and its folder, the window shown, for checks driven from
    # the host (egui-mcp); /w/stop ends it
    rm -f /w/notify.jsonl /w/stop
    python3 /w/notify_recorder.py /w/notify.jsonl & recorder=$!
    wait_s 1
    EGUI_INSPECTION=1 RUST_LOG=info nc-client > /w/gui.log 2>&1 & gui=$!
    for _ in $(seq 1 3600); do [ -e /w/stop ] && break; wait_s 1; done
    kill $gui $recorder
    ;;
tray)
    rm -f /w/tray.jsonl
    python3 /w/sni_watcher.py /w/tray.jsonl 3 & watcher=$!
    wait_s 1
    nc-client --background > /w/gui.log 2>&1 & gui=$!
    wait_s 10
    import -window root /w/shot-background.png
    # --background: no window on the screen (only the tray)
    xwininfo -root -tree | grep -q '"nc-client".*' && for w in $(xwininfo -root -tree | awk '/"nc-client"/ {print $1}'); do
        xwininfo -id "$w" | grep -q IsViewable && echo "background-window-shown"
    done
    ncsync pause >/dev/null; wait_s 4
    ncsync resume >/dev/null; wait_s 4
    timeout 10 nc-client > /w/gui2.log 2>&1; echo "second-launch-exit=$?"
    wait_s 2
    import -window root /w/shot-shown.png
    kill $gui $watcher
    ;;
attach)
    ncsyncd --no-push > /w/daemon.log 2>&1 & daemon=$!
    wait_s 3
    nc-client > /w/gui.log 2>&1 & gui=$!
    wait_s 8
    import -window root /w/shot-attached.png
    kill $gui; wait_s 2
    kill -0 $daemon 2>/dev/null && echo "daemon-alive=yes" || echo "daemon-alive=no"
    kill $daemon
    ;;
esac
kill $xvfb "$DBUS_SESSION_BUS_PID" 2>/dev/null
exit 0
