#!/usr/bin/env bash
set -eu
out=$(realpath -m "${1:?pass an output directory}")
cd "$(dirname "$0")/.."
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
mkdir -p "$out"/{windows,ryzen}
for target in x86_64-pc-windows-gnu x86_64-unknown-linux-gnu; do
    case "$target" in *windows*) role=windows; ext=.exe;; *) role=ryzen; ext='';; esac
    cargo build --locked --target "$target" -p rustcode-node -j 3
    artifacts=$(mktemp)
    cargo test --locked --target "$target" --lib --no-run -p rustcode-core -j 3 --message-format=json > "$artifacts"
    python3 - "$out" "$role" "$ext" "$artifacts" "$target" <<'PY'
import json, os, shutil, sys
from pathlib import Path
out, role, ext, manifest, target = sys.argv[1:]
items = [json.loads(s) for s in Path(manifest).read_text().splitlines()]
[test] = [i['executable'] for i in items if i.get('executable') and i['target']['name'] == 'rustcode_core']
bins = Path(os.environ.get('CARGO_TARGET_DIR', 'target')) / target / 'debug'
shutil.copy2(bins / ('rustcode-node' + ext), Path(out) / role / ('manta-node' + ext))
shutil.copy2(test, Path(out) / role / ('manta-core-tests' + ext))
PY
    rm "$artifacts"
done
