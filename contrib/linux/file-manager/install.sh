#!/bin/sh
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Installs the file manager extension of nc-client (sync state emblems and
# the context menu) for Nautilus (GNOME Files), Nemo and Caja, as upstream's
# shell_integration/nautilus/CMakeLists.txt does. The file managers load it
# through their Python bindings: python3-nautilus, python3-nemo or
# python-caja. Restart the file manager afterwards (nautilus -q).
#
#   install.sh             for the current user (~/.local/share)
#   install.sh /usr        for all users (as root)
#   install.sh --uninstall [prefix]
set -eu

here=$(cd "$(dirname "$0")" && pwd)
uninstall=no
if [ "${1:-}" = "--uninstall" ]; then
    uninstall=yes
    shift
fi
if [ $# -gt 0 ]; then
    data="$1/share"
else
    data="${XDG_DATA_HOME:-$HOME/.local/share}"
fi

for fm in nautilus nemo caja; do
    target="$data/$fm-python/extensions/syncstate-nc-client.py"
    if [ "$uninstall" = yes ]; then
        rm -f "$target"
        continue
    fi
    mkdir -p "$(dirname "$target")"
    case $fm in
        nautilus) cp "$here/syncstate.py" "$target" ;;
        # createnemoplugin.sh
        nemo) sed -e 's/autilus/emo/g' "$here/syncstate.py" > "$target" ;;
        # createcajaplugin.sh
        caja) sed -e 's/Nautilus/Caja/g' -e 's/nautilus/caja/g' "$here/syncstate.py" > "$target" ;;
    esac
done

for dir in "$here"/emblems/*/; do
    size=$(basename "$dir")
    for icon in "$dir"*.png; do
        target="$data/icons/hicolor/$size/apps/$(basename "$icon")"
        if [ "$uninstall" = yes ]; then
            rm -f "$target"
        else
            mkdir -p "$(dirname "$target")"
            cp "$icon" "$target"
        fi
    done
done
gtk-update-icon-cache -q -t "$data/icons/hicolor" 2>/dev/null || true
echo "Done: restart the file manager (nautilus -q, nemo -q or caja -q)."
