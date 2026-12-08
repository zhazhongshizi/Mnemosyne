#!/usr/bin/env bash
# Native Linux synthetic integration only.
# From the repository root, explicitly choose an existing private ext4 anchor:
#   bash tests/native-ext4-recovery.sh /absolute/path/to/isolated-ext4-scratch
set -euo pipefail
if [[ $# -ne 1 || "$1" != /* || ! -d "$1" ]]; then
    printf '%s\n' 'Usage: bash tests/native-ext4-recovery.sh <absolute existing isolated ext4 anchor>' >&2
    exit 2
fi
if [[ "$(uname -s)" != Linux ]]; then
    printf '%s\n' 'Not run: test requires native Linux ext4 support.' >&2
    exit 3
fi
export MNEMOSYNE_TEST_EXT4_ANCHOR="$1"
MNEMOSYNE_RECOVERY_STORAGE_TEST="$(
    cargo test --offline --locked -p mnemosyne-storage --lib --no-run --message-format=json \
    | python3 -c '
import json
import sys

paths = []
for line in sys.stdin:
    item = json.loads(line)
    if item.get("reason") == "compiler-message":
        print(item["message"].get("rendered") or "", file=sys.stderr, end="")
    if (item.get("reason") == "compiler-artifact" and item.get("executable")
            and item["target"]["name"] == "mnemosyne_storage" and item["profile"]["test"]):
        paths.append(item["executable"])
assert len(paths) == 1, paths
print(paths[0])
'
)"
export MNEMOSYNE_RECOVERY_STORAGE_TEST
cargo test --offline --locked -p mnemosyne-platform --lib \
    recovery_witness::native_ext4_synthetic_recovery_process_roundtrip \
    -- --exact --ignored --nocapture
