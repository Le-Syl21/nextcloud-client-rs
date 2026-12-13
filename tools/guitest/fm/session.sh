#!/bin/bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Runs inside the ncgui-fm container (see fm.sh): an X session with a
# window manager, D-Bus, a Secret Service and a notification recorder, the
# file manager extensions, the cloud-providers file, the desktop entry and
# the MIME type installed for this user, then nc-client:
#   synced  (default) an account and /w/home/Nextcloud, nc-client in the
#           background (tray only);
#   wizard  no account, the experimental options on (the virtual files
#           choice of the account wizard), the window shown;
#   legacy  no account, the official client's nextcloud.cfg and keychain
#           item of /w/legacy (fm.sh syncs it with nextcloudcmd first), the
#           window shown: the import at first start.
# The session's environment is written to /w/env for the commands fm.sh
# runs next (docker exec); /w/stop ends the session.
set -u
mode=${1:-synced}
export HOME=/w/home XDG_CONFIG_HOME=/w/home/.config XDG_STATE_HOME=/w/home/.local/state XDG_DATA_HOME=/w/home/.local/share
export XDG_RUNTIME_DIR=/w/run LIBGL_ALWAYS_SOFTWARE=1 DISPLAY=:8 RUST_LOG=info GTK_A11Y=none NO_AT_BRIDGE=1
export XDG_DATA_DIRS=/w/xdg:/usr/local/share:/usr/share XDG_CURRENT_DESKTOP=GNOME
rm -rf "$HOME" "$XDG_RUNTIME_DIR" /w/xdg /w/stop /w/notify.jsonl /w/tray.jsonl
mkdir -p "$HOME/Nextcloud" "$XDG_RUNTIME_DIR" /w/xdg/cloud-providers && chmod 700 "$XDG_RUNTIME_DIR"
wait_s() { read -rt "$1" <> <(:) 2>/dev/null; }
Xvfb :8 -screen 0 1280x800x24 >/dev/null 2>&1 & xvfb=$!
eval "$(dbus-launch --sh-syntax)"
openbox >/dev/null 2>&1 &
echo -n ncrs-guitest | gnome-keyring-daemon --login >/dev/null 2>&1
gnome-keyring-daemon --start --components=secrets >/dev/null 2>&1
cfg=$XDG_CONFIG_HOME/ncsyncd/ncsyncd.cfg
mkdir -p "$(dirname "$cfg")"
case $mode in
synced)
    printf '[Accounts]\n0\\authType=webflow\n0\\dav_user=admin\n0\\url=%s\n0\\webflow_user=admin\n0\\ncsyncd_passwordFile=/w/app-password\nversion=13\n' "$NCRS_URL" > "$cfg"
    ncsync folder add "$HOME/Nextcloud" >/dev/null
    ;;
wizard)
    printf '[General]\nshowExperimentalOptions=true\n' > "$cfg"
    ;;
legacy)
    # what the official client leaves: its configuration and its
    # QtKeychain item (libsecret: attributes user, server, type)
    mkdir -p "$XDG_CONFIG_HOME/Nextcloud"
    cp /w/legacy/nextcloud.cfg "$XDG_CONFIG_HOME/Nextcloud/nextcloud.cfg"
    printf %s "$(cat /w/legacy/app-password)" |
        secret-tool store --label="Nextcloud legacy" user "legacy:$NCRS_URL/:0" server Nextcloud type plaintext
    ;;
esac
# the extensions (Nautilus, Nemo, Caja) and their emblems, for this user
sh /w/file-manager/install.sh >/dev/null
cp /w/cloud-providers.ini /w/xdg/cloud-providers/io.github.le_syl21.nc_client.ini
# what the Linux archive installs: the desktop entry (.nextcloud files and
# nc:// links open with nc-client), the MIME type and the icon
d=$XDG_DATA_HOME
mkdir -p "$d/applications" "$d/mime/packages" "$d/icons/hicolor/256x256/apps"
cp /w/share/io.github.le_syl21.nc_client.desktop "$d/applications/"
cp /w/share/io.github.le_syl21.nc_client.xml "$d/mime/packages/"
cp /w/share/256.png "$d/icons/hicolor/256x256/apps/io.github.le_syl21.nc_client.png"
update-mime-database "$d/mime" >/dev/null 2>&1
update-desktop-database "$d/applications" >/dev/null 2>&1
gtk-update-icon-cache -q -t "$d/icons/hicolor" 2>/dev/null
# Dolphin outside Plasma: Qt's KDE theme reads the icon theme from here
printf '[Icons]\nTheme=breeze\n' > "$XDG_CONFIG_HOME/kdeglobals"
env | grep -E '^(HOME|XDG_|DISPLAY|DBUS_|LIBGL|RUST_LOG|GTK_A11Y|NO_AT_BRIDGE|NCRS_)' | sed 's/^/export /; s/=/="/; s/$/"/' > /w/env
python3 /w/sni_watcher.py /w/tray.jsonl 5 & watcher=$!
python3 /w/notify_recorder.py /w/notify.jsonl & recorder=$!
wait_s 1
if [ "$mode" = synced ]; then
    EGUI_INSPECTION=1 nc-client --background > /w/gui.log 2>&1 & gui=$!
else
    EGUI_INSPECTION=1 nc-client > /w/gui.log 2>&1 & gui=$!
fi
echo "session up"
for _ in $(seq 1 3600); do [ -e /w/stop ] && break; wait_s 1; done
kill $gui $watcher $recorder 2>/dev/null
kill $xvfb "$DBUS_SESSION_BUS_PID" 2>/dev/null
exit 0
