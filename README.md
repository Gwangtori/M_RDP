# M_RDP

Windows 기본 **원격 데스크톱 연결(mstsc)** 로 Mac에 접속하게 해 주는 macOS용 RDP 서버입니다. Windows 쪽에서는 아무것도 설치하거나 설정하지 않습니다. 설계는 [PLAN.md](PLAN.md)를 참고하세요.

## 사용법
1. Mac에서 `M_RDP-<버전>.pkg`를 더블클릭해 설치합니다. 앱이 바로 실행되고 메뉴바에 아이콘이 생깁니다.
2. 처음 실행하면 **화면 기록**과 **손쉬운 사용** 권한을 켜고, 접속 계정(이름은 Mac 사용자 이름, 비밀번호는 새로 정함)을 만듭니다.
3. Windows에서 `mstsc`를 열고, 메뉴바에 보이는 주소(예: `내맥북.local`)와 계정으로 접속합니다. 처음 접속할 때 나오는 인증서 경고는 "예"를 누르면 됩니다. 메뉴의 인증서 지문과 같은지 확인할 수 있습니다.

### 키 배치
| Windows 키 | Mac에서 |
|---|---|
| Ctrl | ⌘ Command |
| Win | ⌃ Control |
| Alt | ⌥ Option |
| Caps Lock | 한/영 전환 (Shift+Caps Lock = 진짜 Caps Lock) |
| 오른쪽 Alt / 한/영 키 | 한/영 전환 |

Windows에서 쓰던 습관도 맞춰 줍니다: Ctrl+←/→ 단어 이동, Home/End 줄 처음/끝, Ctrl+Backspace 단어 지우기, Alt+Tab 앱 전환, Ctrl+Y 다시 실행, PrtSc 스크린샷, Ctrl+Alt+End 강제 종료 창. 터미널 앱(Terminal, iTerm2 등)에서는 Ctrl이 ⌃ Control로 돌아갑니다. 단, Ctrl+Shift+C/V 같은 조합은 ⌘로 보냅니다.

> mstsc는 기본값이 **전체 화면일 때만** Win 키, Alt+Tab 같은 조합을 원격으로 보냅니다. 창 모드에서는 이 키들을 Windows가 가져갑니다.

### 그 밖의 기능
- **화질**: 접속한 Windows 창 크기에 꼭 맞게 Mac에서 만들어 보냅니다(큰 창이면 Retina 픽셀 사용).
- **클립보드 공유**: Mac ↔ Windows 텍스트 복사·붙여넣기 (메뉴에서 끌 수 있음)
- **잠자기 막기 / 화면 항상 켜 두기**: 메뉴바 옵션
- **자동 업데이트 확인**: 이 저장소의 최신 릴리스를 확인해 메뉴바에 파란 점과 "지금 업데이트" 버튼을 띄웁니다.

## 구성
| 폴더 | 내용 |
|---|---|
| `app/` | 메뉴바 앱 (Swift): 권한, 계정, 화면 캡처(ScreenCaptureKit), 커서 모양, 한/영·Caps Lock 처리 |
| `core/` | RDP 서버 (Rust, IronRDP): TLS + NLA 인증, 화면 인코딩, 키 변환, 입력 주입. 정적 라이브러리로 앱에 링크됨 |
| `packaging/` | `.app` 번들과 `.pkg` 설치 패키지 빌드 스크립트 |

## 빌드
빌드하는 Mac에만 Xcode Command Line Tools와 Rust([rustup](https://rustup.rs))가 필요합니다. 만들어진 `.pkg`는 실행 파일 하나에 모든 것이 들어 있어서, 설치하는 Mac에는 아무것도 깔 필요가 없습니다.

```bash
./packaging/build_pkg.sh
```
결과물: `dist/M_RDP-<버전>.pkg`

- 버전 지정: `VERSION=0.2.0 ./packaging/build_pkg.sh`
- 배포용 서명: `SIGN_ID="Developer ID Application: …" INSTALLER_SIGN_ID="Developer ID Installer: …" ./packaging/build_pkg.sh` (이후 공증 필요)
- 제거: `sudo ./packaging/uninstall.sh`
- 업데이트 저장소: `UPDATE_REPO` 파일(`소유자/저장소`)이 앱에 들어갑니다.

### 릴리스
`VERSION`을 올린 뒤 패키지를 만들고, 태그 `v<버전>` 릴리스에 `.pkg`를 붙이면 설치된 앱이 업데이트를 알립니다.
```bash
./packaging/build_pkg.sh
gh release create v$(cat VERSION) dist/M_RDP-$(cat VERSION).pkg --title "M_RDP $(cat VERSION)"
```

## 테스트
```bash
cd core && cargo test --release
```
- 키 변환 단위 테스트
- **자체 접속 테스트** (`core/tests/selftest.rs`): IronRDP 클라이언트로 로컬 서버에 실제로 접속합니다. TLS + NLA 인증(틀린 비밀번호 거부 포함), RemoteFX와 기본 비트맵 화면 수신, 커서 모양, Ctrl+C / Ctrl+← / Caps Lock 키 변환까지 확인합니다. 키 입력은 기록만 하고 Mac에 실제로 넣지는 않습니다.

로그: `~/Library/Application Support/M_RDP/mrdp.log` (자세히 보려면 `MRDP_LOG=debug`)

## 현재 한계
- 커서 모양이 mstsc에서 이상하게 보이면 메뉴 → 설정 → "커서 모양 보내기"를 끄세요. 끄면 화면 안에 커서가 그려집니다.
- Windows 쪽 Caps Lock 표시등은 Mac 상태와 맞춰지지 않습니다. Caps Lock 키는 한/영 전환으로 쓰기 때문입니다.
- 클립보드는 텍스트만 공유합니다. 소리, 여러 모니터는 아직 지원하지 않습니다.
- ad-hoc 서명이라 **다시 빌드해서 설치할 때마다 화면 기록·손쉬운 사용 권한을 다시 켜야 할 수 있습니다.** 다른 Mac으로 보낸 `.pkg`는 Gatekeeper가 막습니다. 받은 사람이 시스템 설정 → 개인정보 보호 및 보안 → "그래도 열기"를 눌러야 합니다.
- Apple Silicon(arm64), macOS 14 이상 전용입니다. MacBook은 덮개를 연 상태를 전제로 합니다.
