#!/bin/bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# The Linux GUI checks of nc-client (plan §9.1), against the itest server
# (tools/itest, 127.0.0.1:18080, never the production server):
#   tray:   the StatusNotifierItem registers, its icon and tooltip follow
#           the sync, pause and resume; the menu lists the account and the
#           global actions; a second launch raises the first and exits;
#   attach: with ncsyncd running, nc-client attaches to it, and quitting
#           the GUI leaves the daemon running;
#   wizard: the P5 walk-through (walk.py, egui-mcp over the inspection
#           port): Login Flow v2, choose what to sync, an advanced setting,
#           remove the folder and the account.
# Screenshots and logs are left in the work directory (first argument);
# ONLY=tray|attach|wizard runs one scenario.
#
# scenario.sh also has a "hold" scenario (an account, the window shown,
# until <work dir>/stop) for checks driven by hand with egui-mcp (mcp.py);
# the file managers, libcloudproviders, the .nextcloud files and the legacy
# import are in fm/fm.sh.
#
# NCRS_PROJECT=ncrs-guitest2 NCRS_PORT=18082 runs against a parallel copy of
# the itest stack (its own containers, network and volume), so that another
# bench can keep using ncrs-itest on 18080 at the same time.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
work="${1:-$HOME/.cache/ncrs-guitest}"
fail() { echo "FAIL: $*" >&2; exit 1; }
mkdir -p "$work"
cp "$here/scenario.sh" "$here/sni_watcher.py" "$here/notify_recorder.py" "$work/"
docker build -q -t ncgui-bench "$here" >/dev/null
cargo build -q --manifest-path "$root/Cargo.toml" -p nc-client -p ncsync -p ncsyncd --features nc-client/inspection
command -v egui-mcp >/dev/null || fail "egui-mcp is missing: cargo install egui_mcp"
project=${NCRS_PROJECT:-ncrs-itest} port=${NCRS_PORT:-18080}
export NCRS_URL=http://127.0.0.1:$port NCRS_NC=$project-nc
compose_dir=$("$here/stack.sh" "$project" "$port" "$work/stack")
compose=(docker compose -f "$compose_dir/compose.yml" -p "$project")
"${compose[@]}" up -d >/dev/null 2>&1
for _ in $(seq 1 60); do
    curl -s "$NCRS_URL/status.php" | grep -q '"installed":true' && break
    read -rt 3 <> <(:) || true
done
docker exec -e NC_PASS=ncrs-itest-admin-pw -u www-data "$NCRS_NC" php occ user:auth-tokens:add \
    --password-from-env --name=ncrs-guitest admin | tail -1 > "$work/app-password"
chmod 600 "$work/app-password"
bin="$root/target/debug"
run() {
    docker run --rm --init --network host --user "$(id -u):$(id -g)" -v "$work:/w" -e NCRS_URL \
        -v "$bin/nc-client:/usr/local/bin/nc-client:ro" -v "$bin/ncsync:/usr/local/bin/ncsync:ro" \
        -v "$bin/ncsyncd:/usr/local/bin/ncsyncd:ro" ncgui-bench bash /w/scenario.sh "$1"
}

want() { [ -z "${ONLY:-}" ] || [ "$ONLY" = "$1" ]; }

if want tray; then
echo "tray"
out="$(run tray)"
grep -q "second-launch-exit=0" <<< "$out" || fail "second launch: $out"
! grep -q "background-window-shown" <<< "$out" || fail "--background showed the window"
python3 - "$work/tray.jsonl" <<'PY' || fail "tray checks"
import json, sys
rows = [json.loads(l) for l in open(sys.argv[1])]
assert rows and all(r["items"] == 1 for r in rows), rows
tips = [r["tooltip_text"] for r in rows]
assert any("Last sync was successful." in t for t in tips), tips
assert "Account synchronization is disabled" in tips, tips
assert "successful" in tips[-1], tips
edges = {tuple(r["icon_edge_argb"]) for r in rows}
assert (255, 46, 158, 91) in edges and (255, 122, 133, 148) in edges, edges  # ok, pause
menu = rows[-1]["menu"]
for want in ("Open nc-client", "  Local folder", "Pause sync for all", "Settings", "Quit nc-client"):
    assert want in menu, menu
print("  tooltips:", " | ".join(dict.fromkeys(tips)))
PY
fi

if want attach; then
echo "attach"
out="$(run attach)"
grep -q "daemon-alive=yes" <<< "$out" || fail "attach: $out"
fi

if want wizard; then
echo "wizard"
rm -f "$work/stop"
run wizard > "$work/wizard.out" 2>&1 & runner=$!
walk_ok=0
python3 "$here/walk.py" "$work" && walk_ok=1
touch "$work/stop"
wait $runner || true
[ $walk_ok = 1 ] || fail "wizard walk (see $work/gui.log and walk-*.png)"
fi
echo "OK (screenshots in $work)"
