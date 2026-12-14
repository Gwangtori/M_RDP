#!/bin/bash
# M_RDP.app 번들을 만든다: RDP 서버 코어(Rust 정적 라이브러리)를 메뉴바 앱(Swift)에 링크한 단일 실행 파일.
# 빌드하는 Mac에만 Rust(rustup)와 Command Line Tools가 필요하다. 설치하는 Mac에는 아무것도 필요 없다.
# 결과: dist/M_RDP.app
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="${VERSION:-$(cat "$ROOT/VERSION")}"   # 기본값: 저장소 맨 위 VERSION 파일
BUNDLE_ID="${BUNDLE_ID:-com.mrdp.agent}"
# 업데이트를 확인할 GitHub 저장소 ("소유자/저장소"). UPDATE_REPO 파일이나 환경 변수로 정한다.
UPDATE_REPO="${UPDATE_REPO:-$( (cat "$ROOT/UPDATE_REPO" 2>/dev/null || true) | tr -d '[:space:]')}"
SIGN_ID="${SIGN_ID:--}"          # 기본은 ad-hoc 서명. 배포 시 "Developer ID Application: ..."
DIST="$ROOT/dist"
APP="${APP_OUT:-$DIST/M_RDP.app}"   # build_pkg.sh는 임시 폴더를 넘긴다 (dist에 실행 가능한 .app을 남기지 않음)

export PATH="$HOME/.cargo/bin:$PATH"
command -v cargo >/dev/null || { echo "✗ cargo 없음: https://rustup.rs 로 Rust를 설치하세요"; exit 1; }

echo "▶ RDP 서버 코어 빌드 (Rust)"
# Keep source paths out of panic messages and linked object metadata.
map_flags=("--remap-path-prefix=$HOME=/build/home" "--remap-path-prefix=$ROOT=/build/M_RDP")
if [[ -n "${CARGO_HOME:-}" ]]; then map_flags+=("--remap-path-prefix=$CARGO_HOME=/build/cargo"); fi
if [[ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]]; then
  prefix="$CARGO_ENCODED_RUSTFLAGS"$'\x1f'
else
  prefix=""
  for flag in ${RUSTFLAGS:-}; do prefix+="$flag"$'\x1f'; done
fi
export CARGO_ENCODED_RUSTFLAGS="$prefix$(IFS=$'\x1f'; echo "${map_flags[*]}")"
(cd "$ROOT/core" && cargo build --release --locked --lib)

echo "▶ 메뉴바 앱 빌드 (코어 링크)"
swift build -c release --package-path "$ROOT/app" \
  -Xswiftc -file-prefix-map -Xswiftc "$ROOT=/build/M_RDP" \
  -Xswiftc -debug-prefix-map -Xswiftc "$HOME=/build/home"
BIN="$(swift build -c release --package-path "$ROOT/app" --show-bin-path)/MRDP"

echo "▶ 번들 조립: $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/MRDP"
strip -S "$APP/Contents/MacOS/MRDP"
if LC_ALL=C grep -aFq -e "$HOME/" -e "$ROOT/" -e "/Users/" "$APP/Contents/MacOS/MRDP"; then
  echo "개인 경로가 남아 있어 패키지를 만들 수 없습니다." >&2
  exit 1
fi

echo "▶ 앱 아이콘 (packaging/icon/AppIcon.svg → AppIcon.icns)"
ICONSET="$(mktemp -d)/AppIcon.iconset"
swift "$ROOT/packaging/icon/render.swift" "$ROOT/packaging/icon/AppIcon.svg" "$ICONSET"
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$(dirname "$ICONSET")"

# 빌드 번호: 빌드 시각 (같은 버전을 다시 빌드해도 구분되게)
BUILD_STAMP="$(date +%Y%m%d.%H%M)"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>M_RDP</string>
  <key>CFBundleDisplayName</key><string>M_RDP</string>
  <key>CFBundleIdentifier</key><string>${BUNDLE_ID}</string>
  <key>CFBundleExecutable</key><string>MRDP</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundleIconName</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${BUILD_STAMP}</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>MRDPUpdateRepo</key><string>${UPDATE_REPO}</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
</dict>
</plist>
EOF

echo "▶ 코드 서명 (${SIGN_ID})"
if [[ "$SIGN_ID" == "-" ]]; then
  # ad-hoc 서명의 기본 "지정 요구사항"은 빌드마다 바뀌는 해시(cdhash)라서, 새 버전을 깔 때마다
  # macOS가 다른 앱으로 보고 화면 기록/손쉬운 사용 권한을 다시 묻는다.
  # 번들 ID로 고정해서 업데이트해도 같은 앱으로 인식되게 한다. (Developer ID 서명 시에는 필요 없음)
  codesign --force --options runtime -s - \
    -r="designated => identifier \"${BUNDLE_ID}\"" "$APP"
else
  codesign --force --options runtime -s "$SIGN_ID" "$APP"
fi
codesign --verify --strict "$APP"

echo "✅ 완료: $APP"
