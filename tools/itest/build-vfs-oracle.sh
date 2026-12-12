#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# The virtual files oracle of run-vfs.sh: the official sync engine of the
# pinned tag (v34.0.5) in suffix mode. nextcloudcmd has no virtual files,
# so this builds `nextcloudcmd-vfs`, nextcloudcmd with the few lines of
# Folder::startVfs (folder.cpp:571-617) that hand the engine a suffix
# plugin (NCRS_VFS_SUFFIX=1) and set pin states (NCRS_VFS_PINS), plus the
# official suffix plugin itself (nextcloudsync_vfs_suffix). Everything
# else (discovery, propagation, journal) is the official libnextcloudsync.
#
#   tools/itest/build-vfs-oracle.sh [ORACLE_DIR]
#
# ORACLE_DIR (default ~/.cache/ncrs-oracle/nccmd-34.0.5) must hold the build
# of tools/bench/build-oracle.sh. Adds build/bin/nextcloudsync_vfs_suffix.so
# and vfs/nextcloudcmd-vfs.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
image=ghcr.io/nextcloud/continuous-integration-client-qt6:client-sid-6.10.2-4
dir="${1:-$HOME/.cache/ncrs-oracle/nccmd-34.0.5}"
[[ -f "$dir/build/build.ninja" ]] || { echo "no oracle build in $dir (tools/bench/build-oracle.sh)" >&2; exit 1; }
mkdir -p "$dir/vfs"
cp "$dir/src/src/cmd/cmd.cpp" "$dir/vfs/cmd.cpp"
patch -s "$dir/vfs/cmd.cpp" "$here/nextcloudcmd-vfs.patch"
cat > "$dir/vfs/build.sh" <<'SH'
#!/bin/sh
set -e
cd /work/build
ninja -j8 nextcloudcmd nextcloudsync_vfs_suffix
# cmd.cpp's compile and link commands, on the patched copy
compile="$(ninja -t commands nextcloudcmd | grep -- '-c /work/src/src/cmd/cmd.cpp$')"
link="$(ninja -t commands nextcloudcmd | grep -- '-o bin/nextcloudcmd ')"
compile="$(echo "$compile" | sed -e 's# -MD -MT [^ ]* -MF [^ ]*##' -e 's# -o src/cmd/CMakeFiles/nextcloudcmd.dir/cmd.cpp.o -c /work/src/src/cmd/cmd.cpp# -o /work/vfs/cmd.o -c /work/vfs/cmd.cpp#')"
link="$(echo "$link" | sed -e 's#src/cmd/CMakeFiles/nextcloudcmd.dir/cmd.cpp.o#/work/vfs/cmd.o#' -e 's#-o bin/nextcloudcmd #-o /work/vfs/nextcloudcmd-vfs #')"
sh -c "$compile"
sh -c "$link"
SH
chmod +x "$dir/vfs/build.sh"
docker run --rm --name ncrs-oracle-vfs-build --user "$(id -u):$(id -g)" -e HOME=/work -v "$dir:/work" "$image" /work/vfs/build.sh
ls -l "$dir/vfs/nextcloudcmd-vfs" "$dir"/build/bin/*vfs_suffix*
