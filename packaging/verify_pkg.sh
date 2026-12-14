#!/bin/bash
# Inspect the expanded installer, including its scripts and compiled app.
set -euo pipefail
export LC_ALL=C
here="$(cd "$(dirname "$0")" && pwd)"
pkg="${1:?expected package file}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
pkgutil --expand-full "$pkg" "$work/p"
part="$work/p/M_RDP-component.pkg"
app="$part/Payload/Applications/M_RDP.app"
exe="$app/Contents/MacOS/MRDP"
codesign --verify --strict "$app"
plutil -lint "$app/Contents/Info.plist"
test "$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")" = "${VERSION:-$(cat "$here/../VERSION")}"
test -x "$exe" && test -s "$app/Contents/Resources/AppIcon.icns" || exit 1
for script in preinstall postinstall; do
  test -x "$part/Scripts/$script"
  cmp "$part/Scripts/$script" "$here/scripts/$script"
  bash -n "$part/Scripts/$script"
done
test -z "$(find "$work/p" -type l -print)"
(cd "$work/p" && find . -type f | sort) > "$work/list"
diff -u - "$work/list" <<'FILES'
./Distribution
./M_RDP-component.pkg/Bom
./M_RDP-component.pkg/PackageInfo
./M_RDP-component.pkg/Payload/Applications/M_RDP.app/Contents/Info.plist
./M_RDP-component.pkg/Payload/Applications/M_RDP.app/Contents/MacOS/MRDP
./M_RDP-component.pkg/Payload/Applications/M_RDP.app/Contents/Resources/AppIcon.icns
./M_RDP-component.pkg/Payload/Applications/M_RDP.app/Contents/_CodeSignature/CodeResources
./M_RDP-component.pkg/Scripts/postinstall
./M_RDP-component.pkg/Scripts/preinstall
./Resources/conclusion.html
./Resources/welcome.html
FILES
if grep -aErql '/Users/|/var/folders/|-----BEGIN (RSA |EC |OPENSSH )?PRIVATE KEY-----|\$NTLM\$:[0-9a-fA-F]{32}' "$work/p"; then
  echo "Private material detected" >&2; exit 1
fi
otool -L "$exe" | awk 'NR > 1 && $1 !~ /^\/(System\/Library|usr\/lib)\// {exit 1}'
shasum -a 256 "$pkg"
