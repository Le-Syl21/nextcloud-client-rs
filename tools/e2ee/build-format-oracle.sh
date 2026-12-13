#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Builds the E2EE format oracle (docs/e2ee-plan.md §8.2): e2ee-oracle.cpp
# compiled and linked like the upstream ClientSideEncryptionV2Test (same
# flags, libnextcloudsync and the test utilities of the pinned tag), plus
# the upstream E2EE test binaries themselves.
#
#   tools/e2ee/build-format-oracle.sh [ORACLE_DIR]
#
# ORACLE_DIR (default ~/.cache/ncrs-oracle/nccmd-34.0.5) must hold the build
# of tools/bench/build-oracle.sh. Adds e2ee/e2ee-oracle.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
image=ghcr.io/nextcloud/continuous-integration-client-qt6:client-sid-6.10.2-4
dir="${1:-$HOME/.cache/ncrs-oracle/nccmd-34.0.5}"
[[ -f "$dir/build/build.ninja" ]] || { echo "no oracle build in $dir (tools/bench/build-oracle.sh)" >&2; exit 1; }
mkdir -p "$dir/e2ee"
cp "$here/e2ee-oracle.cpp" "$dir/e2ee/e2ee-oracle.cpp"
cat > "$dir/e2ee/build.sh" <<'SH'
#!/bin/sh
set -e
cd /work/build
ninja -j8 ClientSideEncryptionTest ClientSideEncryptionV2Test SecureFileDropTest
compile="$(ninja -t commands ClientSideEncryptionV2Test | grep -- '-c /work/src/test/testclientsideencryptionv2.cpp$')"
link="$(ninja -t commands ClientSideEncryptionV2Test | grep -- '-o bin/ClientSideEncryptionV2Test ')"
compile="$(echo "$compile" | sed -e 's# -MD -MT [^ ]* -MF [^ ]*##' -e 's# -o [^ ]*testclientsideencryptionv2.cpp.o -c /work/src/test/testclientsideencryptionv2.cpp# -o /work/e2ee/e2ee-oracle.o -c /work/e2ee/e2ee-oracle.cpp#')"
link="$(echo "$link" | sed -e 's#[^ ]*ClientSideEncryptionV2Test_autogen/mocs_compilation.cpp.o##' -e 's#[^ ]*testclientsideencryptionv2.cpp.o#/work/e2ee/e2ee-oracle.o#' -e 's#-o bin/ClientSideEncryptionV2Test #-o /work/e2ee/e2ee-oracle #')"
sh -c "$compile"
sh -c "$link"
SH
chmod +x "$dir/e2ee/build.sh"
docker run --rm --name ncrs-oracle-e2ee-build --user "$(id -u):$(id -g)" -e HOME=/work -v "$dir:/work" "$image" /work/e2ee/build.sh
ls -l "$dir/e2ee/e2ee-oracle"
