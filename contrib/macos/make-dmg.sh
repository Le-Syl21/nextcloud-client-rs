#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Makes the disk image of nc-client: the app and a link to /Applications to
# drag it to (the official client ships a .pkg; a disk image is enough for
# an app that installs nothing outside its bundle).
#
#   contrib/macos/make-dmg.sh <nc-client.app> <output.dmg>
set -euo pipefail

app=$1 out=$2
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
ditto "$app" "$stage/nc-client.app"
ln -s /Applications "$stage/Applications"
rm -f "$out"
hdiutil create -volname nc-client -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$out"
hdiutil verify "$out"
