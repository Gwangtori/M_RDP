#!/bin/bash
# M_RDP 제거. 실행: sudo ./uninstall.sh
set -u
BUNDLE_ID="com.mrdp.agent"

pkill -x MRDP 2>/dev/null || true
pkill -x mrdp-core 2>/dev/null || true
rm -rf /Applications/M_RDP.app
# 업데이트 때 남은 숨김 복사본 (.M_RDP-<버전>-new.app, .M_RDP-old-*.app)
rm -rf /Applications/.M_RDP-*.app
pkgutil --forget "${BUNDLE_ID}.pkg" 2>/dev/null || true

CONSOLE_USER="$(stat -f %Su /dev/console)"
if [[ -n "$CONSOLE_USER" && "$CONSOLE_USER" != "root" ]]; then
  sudo -u "$CONSOLE_USER" defaults delete "$BUNDLE_ID" 2>/dev/null || true
  # 계정 정보(암호 해시: 이것만으로도 접속 가능), 인증서 키, 로그, 받아 둔 업데이트 파일
  USER_HOME="$(dscl . -read "/Users/$CONSOLE_USER" NFSHomeDirectory 2>/dev/null | awk '{print $2}')"
  if [[ -n "$USER_HOME" && -d "$USER_HOME/Library" ]]; then
    rm -rf "$USER_HOME/Library/Application Support/M_RDP" "$USER_HOME/Library/Caches/M_RDP"
  fi
fi
# "덮어도 잠자기 안 함"을 켜 뒀다면 되돌린다 (시스템 설정이라 앱을 지워도 남음)
pmset -a disablesleep 0 2>/dev/null || true
rm -f /etc/sudoers.d/mrdp
# 권한 기록 정리 (화면 기록, 손쉬운 사용)
tccutil reset ScreenCapture "$BUNDLE_ID" 2>/dev/null || true
tccutil reset Accessibility "$BUNDLE_ID" 2>/dev/null || true

echo "M_RDP를 제거했습니다."
