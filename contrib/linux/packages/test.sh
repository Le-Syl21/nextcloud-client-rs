#!/bin/sh
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Installs the packages build.sh made in clean containers, with the
# dependencies from the distribution's own repositories, runs the
# binaries and checks the files land where expected: cli alone, then gui,
# which holds the same tools and takes its place, then neither.
#
#   test.sh <directory of the packages> <x86_64|aarch64>
#
# Needs docker. Debian 13 and Ubuntu 24.04 for the .deb, Fedora and
# openSUSE Tumbleweed for the .rpm.
set -eu

dir=$(cd "$1" && pwd)
arch=$2
fail=0

# (`! test` would not stop the script)
functions='
absent() { if [ -e "$1" ]; then echo "$1 is still there"; exit 1; fi; }
'
cli='
ncsync --version
ncsyncd --version
test -f /usr/lib/systemd/user/ncsyncd.service
test -f /usr/lib/systemd/system/ncsyncd@.service
'
gui="$cli"'
nc-client --version
test -f /usr/share/applications/io.github.le_syl21.nc_client.desktop
test -f /usr/share/icons/hicolor/256x256/apps/io.github.le_syl21.nc_client.png
test -f /usr/share/nautilus-python/extensions/syncstate-nc-client.py
'
none='
absent /usr/bin/ncsync
absent /usr/bin/ncsyncd
absent /usr/bin/nc-client
'

run() {
    image=$1
    script=$2
    echo "::group::$image"
    if docker run --rm -v "$dir:/pkgs:ro" "$image" sh -euc "$functions$script"; then
        echo "$image: ok"
    else
        echo "::error::$image: the packages failed to install, run or uninstall"
        fail=1
    fi
    echo "::endgroup::"
}

deb="
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq /pkgs/nextcloud-client-rs-cli-linux-$arch.deb >/dev/null
$cli
absent /usr/bin/nc-client
apt-get install -y -qq /pkgs/nextcloud-client-rs-gui-linux-$arch.deb >/dev/null
$gui
if dpkg-query -W -f '\${Status}' nextcloud-client-rs-cli 2>/dev/null | grep -q 'ok installed'; then echo 'cli not replaced'; exit 1; fi
apt-get remove -y -qq nextcloud-client-rs-gui >/dev/null
$none
"
run debian:trixie "$deb"
run ubuntu:24.04 "$deb"

run fedora:latest "
dnf install -y -q /pkgs/nextcloud-client-rs-cli-linux-$arch.rpm
$cli
absent /usr/bin/nc-client
dnf install -y -q --allowerasing /pkgs/nextcloud-client-rs-gui-linux-$arch.rpm
$gui
if rpm -q nextcloud-client-rs-cli; then echo 'cli not replaced'; exit 1; fi
dnf remove -y -q nextcloud-client-rs-gui
$none
"
run opensuse/tumbleweed "
zypper --non-interactive --no-gpg-checks -q install --allow-unsigned-rpm /pkgs/nextcloud-client-rs-cli-linux-$arch.rpm
$cli
absent /usr/bin/nc-client
zypper --non-interactive --no-gpg-checks -q install --allow-unsigned-rpm --force-resolution /pkgs/nextcloud-client-rs-gui-linux-$arch.rpm
$gui
if rpm -q nextcloud-client-rs-cli; then echo 'cli not replaced'; exit 1; fi
zypper --non-interactive -q remove nextcloud-client-rs-gui
$none
"
exit $fail
