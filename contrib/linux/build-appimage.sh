#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Builds the AppImage of nc-client, like the official client's Linux
# AppImage: one file to download, make executable and run. The engine runs
# inside nc-client, so the image carries nc-client only (ncsync and ncsyncd
# stay in the tar.gz). When it runs from the image, the autostart entry
# starts the image itself ($APPIMAGE).
#
#   contrib/linux/build-appimage.sh <folder of the binaries> <256x256 icon.png> <output.AppImage>
#
# It holds ncsync and ncsyncd too: `X.AppImage ncsync ...`, or a link to the
# image named ncsync.
#
# appimagetool and the AppImage runtime are pinned releases, checked by
# SHA-256 before use (no "continuous" build).
set -euo pipefail

bin=$1 icon=$2 out=$3
here="$(cd "$(dirname "$0")" && pwd)"
id=io.github.le_syl21.nc_client
arch=$(uname -m)

tool_version=1.9.1
runtime_version=20251108
case "$arch" in
x86_64)
    tool_sha=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
    runtime_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
    ;;
aarch64)
    tool_sha=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158
    runtime_sha=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444
    ;;
*)
    echo "no AppImage for $arch" >&2
    exit 1
    ;;
esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fetch() { # url sha256 file
    curl -fsSL -o "$3" "$1"
    echo "$2  $3" | sha256sum -c --quiet
}
fetch "https://github.com/AppImage/appimagetool/releases/download/$tool_version/appimagetool-$arch.AppImage" \
    "$tool_sha" "$work/appimagetool"
fetch "https://github.com/AppImage/type2-runtime/releases/download/$runtime_version/runtime-$arch" \
    "$runtime_sha" "$work/runtime"
chmod +x "$work/appimagetool"

app="$work/AppDir"
mkdir -p "$app/usr/bin" "$app/usr/share/applications" "$app/usr/share/mime/packages" \
    "$app/usr/share/icons/hicolor/256x256/apps"
install -m755 "$bin/nc-client" "$bin/ncsync" "$bin/ncsyncd" "$app/usr/bin/"
cp "$here/$id.desktop" "$app/usr/share/applications/"
cp "$here/$id.xml" "$app/usr/share/mime/packages/"
cp "$icon" "$app/usr/share/icons/hicolor/256x256/apps/$id.png"
# the top level of an AppDir: the desktop entry, its icon and AppRun
ln -s "usr/share/applications/$id.desktop" "$app/$id.desktop"
ln -s "usr/share/icons/hicolor/256x256/apps/$id.png" "$app/$id.png"
ln -s "$id.png" "$app/.DirIcon"
cat > "$app/AppRun" <<'EOF'
#!/bin/sh
here="$(dirname "$(readlink -f "$0")")"
# started through a link named after a command line tool
case "$(basename "${ARGV0:-}")" in
    ncsync) exec "$here/usr/bin/ncsync" "$@" ;;
    ncsyncd) exec "$here/usr/bin/ncsyncd" "$@" ;;
esac
# or with its name first
case "${1:-}" in
    ncsync | ncsyncd) tool=$1; shift; exec "$here/usr/bin/$tool" "$@" ;;
esac
exec "$here/usr/bin/nc-client" "$@"
EOF
chmod +x "$app/AppRun"

# No FUSE on the CI runners: the tool runs extracted.
APPIMAGE_EXTRACT_AND_RUN=1 ARCH="$arch" "$work/appimagetool" --no-appstream \
    --runtime-file "$work/runtime" "$app" "$out"
chmod +x "$out"
