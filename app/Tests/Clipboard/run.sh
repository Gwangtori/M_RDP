#!/bin/sh
set -eu
cd "$(dirname "$0")"
dir=$(mktemp -d)
grep -v '^import CMRDPCore' ../../Sources/MRDP/ClipboardSync.swift > "$dir/ClipboardSync.swift"
swiftc -parse-as-library -O "$dir/ClipboardSync.swift" main.swift -o "$dir/check"
"$dir/check"
