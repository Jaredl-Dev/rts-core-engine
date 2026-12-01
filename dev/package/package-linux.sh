#!/bin/sh
# Builds the Linux download: dist/rts-core-engine-<version>-<commit>-linux-<arch>.tar.gz
# (<arch> is x64 or arm64, the toolchain's host: build on the machine it's for),
# holding rts-core-engine, README.txt, LICENSE.txt, THIRD-PARTY-LICENSES.txt and stress-tests/.
# Run on Linux (WSL on the Windows PC works). See docs/guides/packaging.md.
#
#   dev/package/package-linux.sh [dist|release]
set -eu
profile=${1:-dist}
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
commit=$(git rev-parse --short HEAD)
case $(rustc -vV | sed -n 's/^host: //p') in
  x86_64-*) arch=x64 ;;
  aarch64-*) arch=arm64 ;;
  *) echo "unsupported host: $(rustc -vV | sed -n 's/^host: //p')" >&2; exit 1 ;;
esac
name="rts-core-engine-$version-$commit-linux-$arch"
export CARGO_TARGET_DIR="$repo/target/package"

cargo build --profile "$profile" --bin rts-core-engine

out="$repo/dist/$name"
rm -rf "$out" "$out.tar.gz"
mkdir -p "$out"
cp "$CARGO_TARGET_DIR/$profile/rts-core-engine" "$out/rts-core-engine"
cp dev/package/README.txt "$out/README.txt"
cp LICENSE "$out/LICENSE.txt"
cp dev/package/THIRD-PARTY-LICENSES.txt "$out/THIRD-PARTY-LICENSES.txt"
dev/package/stress-tests.sh "$out/stress-tests"
tar -czf "$out.tar.gz" -C "$repo/dist" "$name"
echo "$out.tar.gz"
