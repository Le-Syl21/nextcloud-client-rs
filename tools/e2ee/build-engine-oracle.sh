#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# The engine oracle of run-engine-interop.sh (docs/e2ee-plan.md §8.2):
# `nextcloudcmd-e2ee`, nextcloudcmd of the pinned tag (v34.0.5) with the
# account's end-to-end encryption keys read from files (what
# ClientSideEncryption::initialize reads from the keychain; nextcloudcmd
# never sets them up), an NCRS_E2EE_ENCRYPT=path mode running the official
# EncryptFolderJob like the settings' "Encrypt" action, and the
# NCRS_E2EE_API_VERSION capability override, and the suffix virtual files
# switches of tools/itest/nextcloudcmd-vfs.patch (NCRS_VFS_SUFFIX,
# NCRS_VFS_PINS; the plugin comes from tools/itest/build-vfs-oracle.sh) for
# run-vfs-interop.sh. Everything else (discovery,
# propagation of encrypted uploads, downloads, moves, deletes, metadata,
# locks) is the official libnextcloudsync.
#
#   tools/e2ee/build-engine-oracle.sh [ORACLE_DIR]
#
# ORACLE_DIR (default ~/.cache/ncrs-oracle/nccmd-34.0.5) must hold the build
# of tools/bench/build-oracle.sh. Adds e2ee/nextcloudcmd-e2ee.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
image=ghcr.io/nextcloud/continuous-integration-client-qt6:client-sid-6.10.2-4
dir="${1:-$HOME/.cache/ncrs-oracle/nccmd-34.0.5}"
[[ -f "$dir/build/build.ninja" ]] || { echo "no oracle build in $dir (tools/bench/build-oracle.sh)" >&2; exit 1; }
mkdir -p "$dir/e2ee"
cp "$dir/src/src/cmd/cmd.cpp" "$dir/e2ee/cmd.cpp"
patch -s "$dir/e2ee/cmd.cpp" "$here/nextcloudcmd-e2ee.patch"
patch -s "$dir/e2ee/cmd.cpp" "$here/../itest/nextcloudcmd-vfs.patch"
cat > "$dir/e2ee/build-cmd.sh" <<'SH'
#!/bin/sh
set -e
cd /work/build
ninja -j8 nextcloudcmd
# cmd.cpp's compile and link commands, on the patched copy
compile="$(ninja -t commands nextcloudcmd | grep -- '-c /work/src/src/cmd/cmd.cpp$')"
link="$(ninja -t commands nextcloudcmd | grep -- '-o bin/nextcloudcmd ')"
compile="$(echo "$compile" | sed -e 's# -MD -MT [^ ]* -MF [^ ]*##' -e 's# -o src/cmd/CMakeFiles/nextcloudcmd.dir/cmd.cpp.o -c /work/src/src/cmd/cmd.cpp# -o /work/e2ee/cmd.o -c /work/e2ee/cmd.cpp#')"
link="$(echo "$link" | sed -e 's#src/cmd/CMakeFiles/nextcloudcmd.dir/cmd.cpp.o#/work/e2ee/cmd.o#' -e 's#-o bin/nextcloudcmd #-o /work/e2ee/nextcloudcmd-e2ee #')"
sh -c "$compile"
sh -c "$link"
SH
chmod +x "$dir/e2ee/build-cmd.sh"
docker run --rm --name ncrs-oracle-e2ee-build --user "$(id -u):$(id -g)" -e HOME=/work -v "$dir:/work" "$image" /work/e2ee/build-cmd.sh
ls -l "$dir/e2ee/nextcloudcmd-e2ee"
