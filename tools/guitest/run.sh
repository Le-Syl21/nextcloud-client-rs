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
#           the GUI leaves the daemon running.
# Screenshots and logs are left in the work directory (first argument).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
work="${1:-$HOME/.cache/ncrs-guitest}"
fail() { echo "FAIL: $*" >&2; exit 1; }
mkdir -p "$work"
cp "$here/scenario.sh" "$here/sni_watcher.py" "$work/"
docker build -q -t ncgui-bench "$here" >/dev/null
cargo build -q --manifest-path "$root/Cargo.toml" -p nc-client -p ncsync -p ncsyncd
compose=(docker compose -f "$root/tools/itest/compose.yml" -p ncrs-itest)
"${compose[@]}" up -d >/dev/null 2>&1
for _ in $(seq 1 60); do
    curl -s http://127.0.0.1:18080/status.php | grep -q '"installed":true' && break
    read -rt 3 <> <(:) || true
done
docker exec -e NC_PASS=ncrs-itest-admin-pw -u www-data ncrs-itest-nc php occ user:auth-tokens:add \
    --password-from-env --name=ncrs-guitest admin | tail -1 > "$work/app-password"
chmod 600 "$work/app-password"
bin="$root/target/debug"
run() {
    docker run --rm --init --network host --user "$(id -u):$(id -g)" -v "$work:/w" \
        -v "$bin/nc-client:/usr/local/bin/nc-client:ro" -v "$bin/ncsync:/usr/local/bin/ncsync:ro" \
        -v "$bin/ncsyncd:/usr/local/bin/ncsyncd:ro" ncgui-bench bash /w/scenario.sh "$1"
}

echo "tray"
out="$(run tray)"
grep -q "second-launch-exit=0" <<< "$out" || fail "second launch: $out"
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

echo "attach"
out="$(run attach)"
grep -q "daemon-alive=yes" <<< "$out" || fail "attach: $out"
echo "OK (screenshots in $work)"
