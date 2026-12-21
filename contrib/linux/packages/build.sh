#!/bin/sh
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Builds the .deb and .rpm packages (cli and gui) from the Linux archive's
# directory (the one the CI packs into nextcloud-client-rs-linux-*.tar.gz).
#
#   build.sh <archive dir> <version> <x86_64|aarch64> <output dir>
#
# Writes nextcloud-client-rs-{cli,gui}-linux-<arch>.{deb,rpm}. Needs nfpm.
set -eu

src=$(cd "$1" && pwd)
version=${2#v}
arch=$3
out=$(mkdir -p "$4" && cd "$4" && pwd)
here=$(cd "$(dirname "$0")" && pwd)

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp "$src/ncsync" "$src/ncsyncd" "$src/nc-client" "$src/README.md" "$src/CHANGELOG.md" "$src/LICENSE" "$stage/"
cp -r "$src/systemd" "$stage/systemd"
cp -r "$src/share" "$stage/share"
# the file manager extension and its emblems, where the file managers
# look for them system-wide (its own install script, prefix /usr)
"$src/file-manager/install.sh" "$stage" >/dev/null
find "$stage/share" -name __pycache__ -prune -exec rm -rf {} +
rm -f "$stage/share/icons/hicolor/icon-theme.cache"
find "$stage/share" -type d -exec chmod 0755 {} +
find "$stage/share" -type f -exec chmod 0644 {} +

export VERSION="$version"
case $arch in
    x86_64) export ARCH=amd64 ;;
    aarch64) export ARCH=arm64 ;;
    *) echo "unknown architecture $arch" >&2; exit 1 ;;
esac
cd "$stage"
for kind in cli gui; do
    for packager in deb rpm; do
        nfpm package --config "$here/$kind.yaml" --packager "$packager" \
            --target "$out/nextcloud-client-rs-$kind-linux-$arch.$packager"
    done
done
