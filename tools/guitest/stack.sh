#!/bin/bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Prints the directory of the itest compose files for a stack:
#   stack.sh <project> <port> <scratch dir>
# ncrs-itest on 18080 is tools/itest itself; any other project gets a copy
# with its own container, network and volume names and port (the proxy
# listens on the same port inside, so the server reaches itself at the URL
# the clients use).
set -euo pipefail
project=$1 port=$2 dir=$3
itest="$(cd "$(dirname "$0")/../itest" && pwd)"
if [ "$project" = ncrs-itest ] && [ "$port" = 18080 ]; then
    echo "$itest"
    exit 0
fi
mkdir -p "$dir"
sed -e "s/ncrs-itest-admin-pw/@ADMINPW@/g" -e "s/ncrs-itest/$project/g" -e "s/@ADMINPW@/ncrs-itest-admin-pw/g" \
    -e "s/18080/$port/g" "$itest/compose.yml" > "$dir/compose.yml"
sed -e "s/18080/$port/g" "$itest/nginx.conf" > "$dir/nginx.conf"
echo "$dir"
