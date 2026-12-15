#!/usr/bin/env bash
# Copies the exact sources of the pinned GPUI crates (gpui-kit, gpui-component and
# the gpui-pre family, as resolved in Cargo.lock) into vendor-ref/ so they can be
# grepped. Idempotent: re-running replaces each copy. vendor-ref/ is git-ignored.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p vendor-ref
cargo metadata --format-version 1 --locked |
  python3 -c '
import json, sys, os
meta = json.load(sys.stdin)
for p in meta["packages"]:
    n = p["name"]
    if n == "gpui-kit" or n.startswith("gpui-component") or n.startswith("gpui-pre") or n == "gpui-base":
        print(n, p["version"], os.path.dirname(p["manifest_path"]))
' | while read -r name version dir; do
    rm -rf "vendor-ref/$name"
    cp -R "$dir" "vendor-ref/$name"
    echo "$name $version" >> vendor-ref/.versions.tmp
  done
sort -u vendor-ref/.versions.tmp > vendor-ref/VERSIONS && rm vendor-ref/.versions.tmp
echo "vendor-ref/: $(wc -l < vendor-ref/VERSIONS | tr -d ' ') crates"
