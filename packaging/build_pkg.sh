#!/bin/bash
# 더블클릭 한 번으로 설치되는 macOS 설치 패키지(.pkg)를 만든다.
# 결과: dist/M_RDP-<버전>.pkg (dist에는 .pkg만 남는다)
#   - 이미 설치돼 있으면 /Applications/M_RDP.app을 덮어쓴다 (재배치 꺼짐)
#   - /Applications/M_RDP.app 설치
#   - 설치가 끝나면 앱을 바로 실행 → 권한 요청, 로그인 시 자동 실행 등록
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="${VERSION:-$(cat "$ROOT/VERSION")}"   # 기본값: 저장소 맨 위 VERSION 파일
BUNDLE_ID="${BUNDLE_ID:-com.mrdp.agent}"
INSTALLER_SIGN_ID="${INSTALLER_SIGN_ID:-}"   # 배포 시 "Developer ID Installer: ..."
DIST="$ROOT/dist"
WORK="$DIST/pkgwork"
PKG="$DIST/M_RDP-${VERSION}.pkg"

rm -rf "$WORK"
mkdir -p "$WORK/root/Applications"

# .app은 임시 폴더에서만 만든다. dist/에 실행 가능한 M_RDP.app이 남으면 Spotlight·LaunchServices가
# 두 번째 M_RDP로 인식해 실행되고, 설치본과 함께 3389 포트를 두고 다툰다.
LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
if [[ -d "$DIST/M_RDP.app" ]]; then
  "$LSREGISTER" -u "$DIST/M_RDP.app" 2>/dev/null || true
  rm -rf "$DIST/M_RDP.app"
fi
STAGE_APP="$WORK/stage/M_RDP.app"
mkdir -p "$WORK/stage"
APP_OUT="$STAGE_APP" VERSION="$VERSION" BUNDLE_ID="$BUNDLE_ID" "$ROOT/packaging/build_app.sh"

echo "▶ 패키지 루트 준비"
# 불필요한 확장 속성을 빼고 복사한다. (com.apple.provenance처럼 지울 수 없는 속성은 페이로드에 ._ 항목으로 들어가지만,
# 설치할 때 다시 확장 속성으로 합쳐지므로 서명에는 영향이 없다 — pkgutil --expand-full 후 codesign --verify로 확인함)
ditto --norsrc --noextattr --noqtn "$STAGE_APP" "$WORK/root/Applications/M_RDP.app"
xattr -cr "$WORK/root" 2>/dev/null || true
export COPYFILE_DISABLE=1

# 사용자가 앱을 다른 곳으로 옮겼어도 항상 /Applications 에 설치되도록 재배치를 끈다.
pkgbuild --analyze --root "$WORK/root" "$WORK/component.plist" >/dev/null
plutil -replace 0.BundleIsRelocatable -bool NO "$WORK/component.plist"

echo "▶ 컴포넌트 패키지 생성"
pkgbuild \
  --root "$WORK/root" \
  --component-plist "$WORK/component.plist" \
  --scripts "$ROOT/packaging/scripts" \
  --identifier "${BUNDLE_ID}.pkg" \
  --version "$VERSION" \
  --install-location / \
  "$WORK/M_RDP-component.pkg"

echo "▶ 설치 마법사 패키지 생성"
sed "s/__VERSION__/${VERSION}/g; s/__PKG_ID__/${BUNDLE_ID}.pkg/g" \
  "$ROOT/packaging/distribution.xml" > "$WORK/distribution.xml"

SIGN_ARGS=()
if [[ -n "$INSTALLER_SIGN_ID" ]]; then
  SIGN_ARGS=(--sign "$INSTALLER_SIGN_ID")
fi

productbuild \
  --distribution "$WORK/distribution.xml" \
  --resources "$ROOT/packaging/resources" \
  --package-path "$WORK" \
  "${SIGN_ARGS[@]+"${SIGN_ARGS[@]}"}" \
  "$PKG"

"$LSREGISTER" -u "$STAGE_APP" 2>/dev/null || true
rm -rf "$WORK"
VERSION="$VERSION" "$ROOT/packaging/verify_pkg.sh" "$PKG"
echo "✅ 설치 패키지: $PKG"
