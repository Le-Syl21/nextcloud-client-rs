#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# End-to-end: the Assistant controller (crates/nc-gui/tests/assistant_e2e.rs)
# against the ncrs-itest stack with the assistant app (no task processing
# provider), through a running ncsyncd.
#
#   tools/itest/run-assistant.sh [workdir]
#   tools/itest/run.sh --down             # removes the stack and its volume
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
compose=(docker compose -f "$here/compose.yml" -p ncrs-itest)
work="${1:-$HOME/.cache/ncrs-itest-assistant}"
url=http://127.0.0.1:18080
user=admin; pass=ncrs-itest-admin-pw
dav="$url/remote.php/dav/files/$user"; auth=(-u "$user:$pass")
ncsync=$root/target/debug/ncsync; ncsyncd=$root/target/debug/ncsyncd
fail() { echo "FAIL: $*" >&2; tail -30 "$work/daemon.log" >&2; exit 1; }
wait_for() { local limit=$1 what=$2 start=$SECONDS; shift 2; while ! "$@"; do (( SECONDS - start < limit )) || fail "$what"; sleep 0.5; done; echo "   $what after $(( SECONDS - start ))s"; }
(cd "$root" && CARGO_INCREMENTAL=0 cargo build -q -p ncsync -p ncsyncd)
"${compose[@]}" --profile push down -v 2>/dev/null || true
"${compose[@]}" up -d
for _ in $(seq 120); do curl -s "$url/status.php" | grep -q '"installed":true' && break; sleep 5; done
docker exec -u www-data ncrs-itest-nc php occ app:install assistant >/dev/null || docker exec -u www-data ncrs-itest-nc php occ app:enable assistant
app_password="$(docker exec -e NC_PASS="$pass" -u www-data ncrs-itest-nc php occ user:auth-tokens:add --password-from-env --name=e2e "$user" | tail -1)"
rm -rf "$work" && mkdir -p "$work/local" "$work/config" "$work/state" "$work/run"
export XDG_CONFIG_HOME="$work/config" XDG_STATE_HOME="$work/state" XDG_RUNTIME_DIR="$work/run"
printf '%s\n' "$app_password" > "$work/app-password"
"$ncsync" account add "$url" -u "$user" --app-password-file "$work/app-password"
"$ncsync" folder add "$work/local"
"$ncsyncd" --official-config /nonexistent > "$work/daemon.log" 2>&1 &
echo $! > "$work/daemon.pid"
trap 'kill "$(cat "$work/daemon.pid")" 2>/dev/null || true' EXIT
daemon_up() { "$ncsync" status >/dev/null 2>&1; }
wait_for 60 "control socket" daemon_up
sock=$(ls "$work"/run/ncsyncd/*.sock)
cd "$root"

cd "$root"
NCRS_ASSISTANT_E2E_SOCKET="$sock" CARGO_INCREMENTAL=0 \
  cargo test -q -p nc-gui --test assistant_e2e -- --nocapture
echo OK
