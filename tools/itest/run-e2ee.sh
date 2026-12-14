#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# The end-to-end encryption acceptance (docs/e2ee-plan.md §8.3, E7) against
# a throw-away Nextcloud with the end_to_end_encryption app (compose
# project ncrs-e2ee on 127.0.0.1:18083, its own network and volume; no other
# container is touched):
#   0    format: nc-e2ee and the official FolderMetadata, offline
#        (tools/e2ee/run-format-oracle.sh)
#   1-2  account keys both ways (tools/e2ee/run-keys-interop.sh)
#   3-8  the sync engines on the same folders: official ↔ ncsync, 1.2,
#        migration, sharing to a second user, file drop
#        (tools/e2ee/run-engine-interop.sh)
#   GUI  set up, mnemonic, encrypt, forget, enter the mnemonic
#        (tools/guitest/e2ee.sh, egui-mcp)
#
#   tools/itest/run-e2ee.sh [work dir]      # all of it
#   tools/itest/run-e2ee.sh --down          # removes the stack and its volume
#
# Needs the oracles of tools/e2ee/build-format-oracle.sh and
# build-engine-oracle.sh, and egui-mcp for the GUI part (SKIP_GUI=1 leaves
# it out). Rows not automated (web, mobile apps) are listed in the plan.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
project=ncrs-e2ee port=18083
url="http://127.0.0.1:$port" container="$project-nc"
compose_dir="$("$root/tools/guitest/stack.sh" "$project" "$port" "${TMPDIR:-/tmp}/ncrs-e2ee-stack")"
compose=(docker compose -f "$compose_dir/compose.yml" -p "$project")
if [[ "${1:-}" == --down ]]; then
    "${compose[@]}" down -v
    exit 0
fi
work="${1:-$HOME/.cache/ncrs-itest-e2ee}"
mkdir -p "$work"
"${compose[@]}" up -d >/dev/null 2>&1
for _ in $(seq 1 100); do
    curl -s "$url/status.php" | grep -q '"installed":true' && break
    read -rt 3 <> <(:) || true
done
occ() { docker exec -u www-data "$container" php occ "$@"; }
occ app:enable end_to_end_encryption >/dev/null 2>&1 || occ app:install end_to_end_encryption >/dev/null
failed=()
part() { # name command...
    local name=$1
    shift
    echo "== $name"
    if "$@" 2>&1 | tee "$work/$name.log" | grep -E "^(ok|FAIL|SKIP)|OK$"; [[ ${PIPESTATUS[0]} -eq 0 ]]; then
        :
    else
        failed+=("$name")
    fi
}
part format "$root/tools/e2ee/run-format-oracle.sh"
part keys "$root/tools/e2ee/run-keys-interop.sh" "$url" "$container"
part engine "$root/tools/e2ee/run-engine-interop.sh" "$url" "$container" native
if [[ -z "${SKIP_GUI:-}" ]]; then
    part gui "$root/tools/guitest/e2ee.sh" "$work/gui" "$url" "$container"
fi
if [[ ${#failed[@]} -gt 0 ]]; then
    echo "FAILED: ${failed[*]} (logs in $work)"
    exit 1
fi
echo "e2ee acceptance OK (logs in $work)"
