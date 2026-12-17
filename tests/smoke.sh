#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
# Local build + verify smoke test. Requires: cargo + mz.
# The artifact name is platform-specific ([release.platforms]), so discover
# it instead of hardcoding one triple.
mz pkg build --format mzx .
ART="$(ls build/*.mzx | head -1)"
test -n "$ART" || { echo "no .mzx artifact produced"; exit 1; }
mz pkg verify "$ART"
mz pkg inspect "$ART" | grep -q "add"
echo "ok: crolly built and verified ($ART)"