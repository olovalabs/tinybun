#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

if [ "$(uname -s)" != Linux ]; then
    echo 'This packaging target requires Linux.' >&2
    exit 1
fi
if [ -x .tools/bin/upx ]; then
    upx=.tools/bin/upx
else
    upx=upx
fi
upx=${UPX_BIN:-$upx}
if ! command -v "$upx" >/dev/null; then
    echo 'Install UPX or set UPX_BIN to its executable path.' >&2
    exit 1
fi

# Keep the normal release uncompressed: it starts much faster on warm installs.
cargo build --release --locked --target-dir target
mkdir -p target/compact
stage=$(mktemp -d target/compact/.pack.XXXXXX)
trap 'rm -rf "$stage"' EXIT
"$upx" -9 -q -o "$stage/tb" target/release/tb
"$upx" -t -q "$stage/tb"
"$upx" -d -q -o "$stage/original" "$stage/tb"
cmp target/release/tb "$stage/original"
mv "$stage/tb" target/compact/tb
wc -c target/release/tb target/compact/tb
