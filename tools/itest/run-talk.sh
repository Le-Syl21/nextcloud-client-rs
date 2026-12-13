#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# End-to-end: the Talk reply and call models (crates/nc-gui/tests/talk_e2e.rs)
# against the ncrs-itest stack with the spreed app, through a running
# ncsyncd. bob writes to admin and calls them; the test replies and
# watches the call until admin joins it.
#
#   tools/itest/run-talk.sh [workdir]
#   tools/itest/run.sh --down             # removes the stack and its volume
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
compose=(docker compose -f "$here/compose.yml" -p ncrs-itest)
work="${1:-$HOME/.cache/ncrs-itest-talk}"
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
docker exec -e OC_PASS=bob-secret-pw-123 -u www-data ncrs-itest-nc php occ user:add --password-from-env --display-name=Bob bob >/dev/null
docker exec -u www-data ncrs-itest-nc php occ app:install spreed >/dev/null || docker exec -u www-data ncrs-itest-nc php occ app:enable spreed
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

ocs_as() { local who=$1; shift; curl -s -u "$who" -b "$work/jar-${who%%:*}" -c "$work/jar-${who%%:*}" -H 'OCS-APIRequest: true' -H 'Accept: application/json' "$@"; }
bob=bob:bob-secret-pw-123
admin="$user:$pass"
token=$(ocs_as "$bob" -X POST -d roomType=1 -d invite=admin "$url/ocs/v2.php/apps/spreed/api/v4/room" | python3 -c 'import json,sys;print(json.load(sys.stdin)["ocs"]["data"]["token"])')
echo "room $token"
ocs_as "$bob" -X POST -d message="lunch at noon?" "$url/ocs/v2.php/apps/spreed/api/v1/chat/$token" >/dev/null
ocs_as "$bob" -X POST "$url/ocs/v2.php/apps/spreed/api/v4/room/$token/participants/active" >/dev/null
ocs_as "$bob" -X POST -d flags=3 "$url/ocs/v2.php/apps/spreed/api/v4/call/$token" | head -c 300; echo
sleep 2
cat > "$work/join.sh" <<JOIN
# The first join of a one-to-one conversation's invitee can answer 404:
# join again (the web client retries the same way).
for _ in 1 2 3; do
  curl -s -u '$admin' -b '$work/jar-admin' -c '$work/jar-admin' -H 'OCS-APIRequest: true' -X POST '$url/ocs/v2.php/apps/spreed/api/v4/room/$token/participants/active' >/dev/null
  curl -s -u '$admin' -b '$work/jar-admin' -c '$work/jar-admin' -H 'OCS-APIRequest: true' -H 'Accept: application/json' -X POST -d flags=3 '$url/ocs/v2.php/apps/spreed/api/v4/call/$token' | grep -q '"statuscode":200' && exit 0
  sleep 1
done
exit 1
JOIN
join="sh $work/join.sh"
cd "$root"
NCRS_TALK_E2E_SOCKET="$sock" NCRS_TALK_E2E_TOKEN="$token" NCRS_TALK_E2E_JOIN="$join" CARGO_INCREMENTAL=0 \
  cargo test -q -p nc-gui --test talk_e2e -- --nocapture
echo OK
