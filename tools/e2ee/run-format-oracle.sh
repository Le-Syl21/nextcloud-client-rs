#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Format interop between nc-e2ee and the official client's FolderMetadata
# and EncryptionHelper (docs/e2ee-plan.md §8.2, row 0 of §8.3), offline:
# for metadata 1.2 and 2.0, each side writes a folder (metadata, signature,
# encrypted files) and the other side reads it and decrypts the files; for
# 2.0 a folder shared with a second user (own key pair) is read by that user.
#
#   tools/e2ee/run-format-oracle.sh [ORACLE_DIR]
#
# Needs tools/e2ee/build-format-oracle.sh. Prints one line per check and
# exits non-zero when one fails.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
image=ghcr.io/nextcloud/continuous-integration-client-qt6:client-sid-6.10.2-4
dir="${1:-$HOME/.cache/ncrs-oracle/nccmd-34.0.5}"
[[ -x "$dir/e2ee/e2ee-oracle" ]] || { echo "no $dir/e2ee/e2ee-oracle (build-format-oracle.sh)" >&2; exit 1; }
cargo build -q --manifest-path "$repo/Cargo.toml" -p nc-e2ee --example format_peer
peer="$repo/target/debug/examples/format_peer"
work="$(mktemp -d "${TMPDIR:-/tmp}/ncrs-e2ee-format.XXXXXX")"
trap 'rm -rf "$work"' EXIT
td="$repo/crates/nc-e2ee/testdata"
cp "$td/e2etestsfakecert.pem" "$work/cert1.pem"
cp "$td/e2etestsfakecertprivatekey.pem" "$work/key1.pem"
openssl req -x509 -newkey rsa:2048 -nodes -subj /CN=sharee -days 30 \
    -keyout "$work/key2.pem" -out "$work/cert2.pem" 2>/dev/null
mnemonic="abandon ability able about above absent absorb abstract absurd abuse access accident"
head -c 100000 /dev/urandom > "$work/big.bin"
printf 'hello e2ee\n' > "$work/small.txt"
: > "$work/empty.txt"

# One container for every oracle call.
cid="$(docker run -d --rm --name "ncrs-e2ee-format-$$" --user "$(id -u):$(id -g)" \
    -e HOME=/work -e LD_LIBRARY_PATH=/work/build/bin -e QT_QPA_PLATFORM=offscreen \
    -v "$dir:/work:ro" -v "$work:$work" "$image" sleep 3600)"
trap 'docker rm -f "$cid" >/dev/null 2>&1 || true; rm -rf "$work"' EXIT

failures=0
check() { # name, command...
    local name="$1"; shift
    if "$@" >"$work/last.out" 2>"$work/last.err"; then
        echo "ok   $name"
    else
        echo "FAIL $name"; sed 's/^/     /' "$work/last.err" | tail -5; failures=$((failures + 1))
    fi
}
inform() { # like check, without counting a failure
    local name="$1"; shift
    if "$@" >"$work/last.out" 2>"$work/last.err"; then echo "info $name: yes"; else echo "info $name: NO"; fi
}
envs() { # api user n -> the ENV array
    ENV=(ORACLE_API="$1" ORACLE_USER="$2" ORACLE_CERT="$work/cert$3.pem" ORACLE_KEY="$work/key$3.pem" ORACLE_MNEMONIC="$mnemonic")
}
oracle() { # api user n args...
    envs "$1" "$2" "$3"; shift 3
    local de=(); for v in "${ENV[@]}"; do de+=(-e "$v"); done
    docker exec "${de[@]}" "$cid" /work/e2ee/e2ee-oracle "$@"
}
rust() { # api user n args...
    envs "$1" "$2" "$3"; shift 3
    env "${ENV[@]}" "$peer" "$@"
}
files=("big.bin=$work/big.bin" "small.txt=$work/small.txt" "empty.txt=$work/empty.txt" "Sub folder")
read_and_compare() { # reader api user n from
    local reader="$1" api="$2" user="$3" n="$4" from="$5"
    rm -rf "$from/plain"
    "$reader" "$api" "$user" "$n" read "$from/metadata.json" "$from/signature" "$from" "$from/plain" > "$from/read.json"
    python3 - "$from/read.json" <<'PY'
import json, sys
r = json.load(open(sys.argv[1]))
assert r["valid"], r
names = sorted(f["name"] for f in r["files"])
assert names == ["Sub folder", "big.bin", "empty.txt", "small.txt"], names
PY
    for f in big.bin small.txt empty.txt; do cmp "$work/$f" "$from/plain/$f"; done
}

for api in 1.2 2.0; do
    w="$work/rust-$api"; check "$api: nc-e2ee writes" rust "$api" test 1 write "$w" "${files[@]}"
    check "$api: upstream reads nc-e2ee's metadata and decrypts its files" read_and_compare oracle "$api" test 1 "$w"
    check "$api: nc-e2ee reads its own" read_and_compare rust "$api" test 1 "$w"
    w="$work/oracle-$api"; check "$api: upstream writes" oracle "$api" test 1 write "$w" "${files[@]}"
    check "$api: nc-e2ee reads upstream's metadata and decrypts its files" read_and_compare rust "$api" test 1 "$w"
    inform "$api: upstream reads its own metadata" read_and_compare oracle "$api" test 1 "$w"
done

# 2.0 sharing: the folder owner "test" adds "sharee" (second key pair).
w="$work/rust-share"; check "2.0 share: nc-e2ee writes for test+sharee" rust 2.0 test 1 write "$w" --user "sharee=$work/cert2.pem" "${files[@]}"
check "2.0 share: upstream reads it as sharee" read_and_compare oracle 2.0 sharee 2 "$w"
w="$work/oracle-share"; check "2.0 share: upstream writes for test+sharee" oracle 2.0 test 1 write "$w" --user "sharee=$work/cert2.pem" "${files[@]}"
check "2.0 share: nc-e2ee reads it as sharee" read_and_compare rust 2.0 sharee 2 "$w"
outsider() { ! rust 2.0 other 2 read "$w/metadata.json" "$w/signature" >/dev/null; }
check "2.0 share: an outsider cannot read it" outsider

# Byte shape: the v2 documents have the same keys in the same order.
python3 - "$work/rust-2.0/metadata.json" "$work/oracle-2.0/metadata.json" <<'PY' && echo "ok   2.0: same document shape" || { echo "FAIL 2.0: document shape differs"; failures=$((failures + 1)); }
import json, re, sys
def shape(p):
    t = open(p).read()
    return re.sub(r'"[^"]*"\s*:\s*"[^"]*"', lambda m: m.group(0).split(":")[0], re.sub(r"\s+", "", t))
a, b = (shape(p) for p in sys.argv[1:])
assert re.sub(r'"[0-9a-f]{32}"', "N", a).count('"') == re.sub(r'"[0-9a-f]{32}"', "N", b).count('"'), (a, b)
assert [k for k in json.load(open(sys.argv[1]))] == [k for k in json.load(open(sys.argv[2]))]
PY

echo "failures: $failures"
[[ $failures -eq 0 ]]
