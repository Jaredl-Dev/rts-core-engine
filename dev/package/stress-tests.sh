#!/bin/sh
# Copies the stress tests into a download (package-macos.sh, package-linux.sh;
# package-windows.ps1 does the same): the scripts from dev/scenes/stress, their
# maps (the folder is its own --vault) and dev/package/stress-tests/README.txt.
# Keep the list in step with package-windows.ps1. See docs/guides/packaging.md.
#
#   dev/package/stress-tests.sh <out dir>
set -eu
out=$1
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"

mkdir -p "$out/maps"
for s in air land air_duel; do
    cp "dev/scenes/stress/$s.lua" "$out/$s.lua"
done
cp -R dev/vault/maps/stress_63 "$out/maps/"
cp dev/package/stress-tests/README.txt "$out/README.txt"
