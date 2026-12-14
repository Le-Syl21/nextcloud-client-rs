#!/bin/bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# The end-to-end encryption walk-through of nc-client (walk_e2ee.py,
# egui-mcp over the inspection port) against the E2EE test server
# (end_to_end_encryption app; never the production server):
#   e2ee.sh [work dir] [server URL] [server container]
# A new user gets an app password; the GUI runs in the ncgui-bench
# container ("hold" scenario of scenario.sh) with an account and folder of
# that user. Screenshots (walk-e2ee-*.png) and logs stay in the work dir.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
work="${1:-$HOME/.cache/ncrs-guitest-e2ee}"
export NCRS_URL="${2:-http://127.0.0.1:18083}"
container="${3:-ncrs-e2ee-nc}"
command -v egui-mcp >/dev/null || { echo "egui-mcp is missing: cargo install egui_mcp" >&2; exit 1; }
rm -rf "$work"; mkdir -p "$work"
cp "$here/scenario.sh" "$here/sni_watcher.py" "$here/notify_recorder.py" "$work/"
docker build -q -t ncgui-bench "$here" >/dev/null
cargo build -q --manifest-path "$root/Cargo.toml" -p nc-client -p ncsync -p ncsyncd --features nc-client/inspection
user="e2e-gui-$(date +%s)" pass="e2e-gui-pw-$RANDOM-$RANDOM"
docker exec -u www-data -e OC_PASS="$pass" "$container" php occ user:add --password-from-env "$user" >/dev/null
docker exec -e NC_PASS="$pass" -u www-data "$container" php occ user:auth-tokens:add \
    --password-from-env --name=ncrs-guitest "$user" | tail -1 > "$work/app-password"
chmod 600 "$work/app-password"
bin="$root/target/debug"
docker run --rm --init --network host --user "$(id -u):$(id -g)" -v "$work:/w" -e NCRS_URL -e NCRS_USER="$user" \
    -v "$bin/nc-client:/usr/local/bin/nc-client:ro" -v "$bin/ncsync:/usr/local/bin/ncsync:ro" \
    -v "$bin/ncsyncd:/usr/local/bin/ncsyncd:ro" ncgui-bench bash /w/scenario.sh hold > "$work/hold.log" 2>&1 &
holder=$!
rc=0
python3 "$here/walk_e2ee.py" "$work" "$user" "$pass" || rc=$?
touch "$work/stop"
wait "$holder" || true
docker exec -u www-data "$container" php occ user:delete "$user" >/dev/null || true
exit "$rc"
