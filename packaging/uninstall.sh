#!/bin/bash
# M_RDP 제거. 실행: sudo ./uninstall.sh
set -u
BUNDLE_ID="com.mrdp.agent"

pkill -x MRDP 2>/dev/null || true
pkill -x mrdp-core 2>/dev/null || true
rm -rf /Applications/M_RDP.app
pkgutil --forget "${BUNDLE_ID}.pkg" 2>/dev/null || true

CONSOLE_USER="$(stat -f %Su /dev/console)"
if [[ -n "$CONSOLE_USER" && "$CONSOLE_USER" != "root" ]]; then
  sudo -u "$CONSOLE_USER" defaults delete "$BUNDLE_ID" 2>/dev/null || true
fi
# 권한 기록 정리 (화면 기록, 손쉬운 사용)
tccutil reset ScreenCapture "$BUNDLE_ID" 2>/dev/null || true
tccutil reset Accessibility "$BUNDLE_ID" 2>/dev/null || true

echo "M_RDP를 제거했습니다."
