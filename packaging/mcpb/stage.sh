#!/usr/bin/env bash
# Lays out the folder of the MCP bundle of scantailor-mcp (a .mcpb file, a Claude Desktop
# extension), to be packed with `mcpb pack <folder> <file>.mcpb`:
#
#   packaging/mcpb/stage.sh <version> <win32|darwin> <scantailor-mcp program> <folder>
#
# Pack it on the system it is for: the executable bit of the macOS program is kept only when
# the bundle is packed on macOS or Linux.
set -euo pipefail

if [ $# -ne 4 ]; then
  echo "usage: $0 <version> <win32|darwin> <scantailor-mcp program> <folder>" >&2
  exit 2
fi
version=$1 platform=$2 program=$3 dir=$4
case $platform in
  win32) exe=.exe ;;
  darwin) exe= ;;
  *) echo "$0: the platform must be win32 or darwin, not $platform" >&2; exit 2 ;;
esac
here=$(cd "$(dirname "$0")" && pwd)
root=$here/../..

rm -rf "$dir"
mkdir -p "$dir/server"
sed -e "s/@VERSION@/$version/g" -e "s/@EXE@/$exe/g" -e "s/@PLATFORM@/$platform/g" \
  "$here/manifest.json" > "$dir/manifest.json"
cp "$program" "$dir/server/scantailor-mcp$exe"
chmod 755 "$dir/server/scantailor-mcp$exe"
cp "$root/packaging/icons/png/scantailor-rust-512.png" "$dir/icon.png"
cp "$root/LICENSE" "$dir/LICENSE.txt"
cp "$root/NOTICE-ScanTailor.txt" "$dir/NOTICE-ScanTailor.txt"
