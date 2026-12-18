#!/bin/sh
set -eu
cd "$(dirname "$0")"
dir=$(mktemp -d)
grep -v '^import CMRDPCore' ../../Sources/MRDP/VirtualDisplay.swift > "$dir/VirtualDisplay.swift"
swiftc -parse-as-library \
  "$dir/VirtualDisplay.swift" main.swift -o "$dir/check"
"$dir/check"
