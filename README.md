# M_RDP

GitHub 오른쪽 **Releases**에서 최신 버전을 열고 **Assets** 아래의 `M_RDP-버전.pkg` 하나만 받으세요. **Apple Silicon Mac과 macOS 14 이상**에서 사용할 수 있습니다. Windows는 기본 원격 데스크톱 연결(mstsc)을 사용합니다. Mac에는 별도 개발 도구나 서버를 설치할 필요가 없습니다.

## 처음 연결하기

1. Mac에서 PKG를 엽니다. 이 배포본은 Apple 공증을 받지 않았습니다. 설치가 차단되면 먼저 출처와 릴리스에 게시한 SHA-256 값을 확인하세요. 시스템 설정의 개인정보 보호 및 보안에서 해당 설치 파일에 대해 ‘그래도 열기’가 필요할 수 있습니다.
2. 설치 후 메뉴 막대에서 M_RDP를 엽니다. 화면 기록과 손쉬운 사용을 허용하고 원격 접속 전용 계정을 만드세요. 한영 전환을 사용하려면 Mac에 한국어와 영문 입력 소스가 모두 필요합니다.
3. 같은 네트워크의 Windows에서 `mstsc`를 열고 Mac 메뉴에 표시된 IP 주소와 전용 계정을 입력합니다. 저장된 계정이 다르면 ‘다른 계정 사용’을 선택하세요.
4. 처음 연결할 때 Windows 인증서의 지문과 Mac 메뉴의 ‘인증서 지문 복사’ 값을 비교합니다. 일치할 때만 계속하세요.

계정 정보와 TLS 인증서는 각 Mac에서 생성됩니다. 업데이트할 때는 기존 사용자 설정을 유지합니다. 설치나 업데이트 중인 Mac의 원격 연결은 끊깁니다. MacBook 덮개를 열어 두세요.

UTM Windows에서 복사한 내용이 사라지면 가상 머신의 자체 클립보드 공유를 끄고 원격 데스크톱의 클립보드 공유를 켜세요. 0.2.47부터 UTM이 실행 중이고 접속한 IPv4 주소가 Mac의 `bridge100` 서브넷에 속할 때, Mac이 복사 내용을 전송한 직후 0.25초 안에 클립보드가 비면 Windows에서 최대 60초간 그 항목을 붙여넣을 수 있습니다. 이때 직접 지운 항목도 잠시 남을 수 있습니다. 다시 비우거나 새 텍스트를 복사하면 이전 항목의 제공을 중단합니다.

0.2.54부터 같은 UTM 환경에서 원격 Ctrl+C 또는 Ctrl+X 직후 0.25초 안에 Mac 클립보드가 한 번 비면, 10초 안에 같은 앱에서 원격 Ctrl+V를 누를 때 해당 텍스트나 이미지를 Mac 클립보드에 한 번 복구합니다. 이 시간 안에 직접 한 번 지운 내용도 복구될 수 있습니다. 복구를 원하지 않으면 한 번 더 비우거나 다른 내용을 복사하세요. 숨김 항목과 파일은 복구하지 않습니다.

### 키 배치

0.2.49부터는 보조 키를 누른 채 연결이 조용해지면 마지막 입력 30초 뒤에 눌림 상태를 해제합니다. Ctrl 자동 반복만 들어오는 동안에도 적용됩니다. 실제로 키를 30초 넘게 누른 채 다른 입력을 하지 않았다면 보조 키를 떼고 다시 누르세요.
| Windows 키 | Mac에서 |
|---|---|
| Ctrl | ⌘ Command |
| Win | ⌃ Control |
| Alt | ⌥ Option |
| Caps Lock | 한/영 전환 (Shift+Caps Lock = 진짜 Caps Lock) |
| 오른쪽 Alt / 한/영 키 | 한/영 전환 |

Mac 데스크톱을 좌우로 전환하려면 Ctrl+Win+← 또는 Ctrl+Win+→를 누릅니다. 같은 Mac에서 실행 중인 UTM Windows로 접속해 빠르게 오갈 때는 **Ctrl+F11(왼쪽), Ctrl+F12(오른쪽)**을 권장합니다. UTM 시험에서 Ctrl+Win+방향키 일부가 서버까지 전달되지 않았습니다. 이 환경에서는 두 기능키 조합이 데스크톱 전환에 쓰이므로 앱에서 같은 단축키를 사용할 수 없습니다.

0.2.88부터 UTM에서 전환 키만 눌린 상태로 1.5초 동안 입력이 없으면 해당 키를 해제합니다. 전환 후 보조 키를 계속 누르고 있었다면 다시 눌러 주세요.

Windows에서 쓰던 습관도 맞춰 줍니다: Ctrl+←/→ 단어 이동, Home/End 줄 처음/끝, Ctrl+Backspace 단어 지우기, Alt+Tab 앱 전환, Ctrl+Y 다시 실행, PrtSc 스크린샷, Ctrl+Alt+End 강제 종료 창. 터미널 앱(Terminal, iTerm2 등)에서는 Ctrl이 ⌃ Control로 돌아갑니다. Ctrl+Shift+C/V 같은 조합은 ⌘로 보냅니다. 일반 앱에서 Ctrl+PrtSc는 전체 화면을, Ctrl+Alt+PrtSc는 선택한 영역을 클립보드로 복사합니다. Windows에서 해당 키를 원격 세션으로 보내야 합니다. 터미널에서는 PrtSc 조합을 무시합니다.

> mstsc는 기본값이 **전체 화면일 때만** Win 키, Alt+Tab 같은 조합을 원격으로 보냅니다. 창 모드에서는 이 키들을 Windows가 가져갑니다.

### 그 밖의 기능
- **화질**: 접속한 Windows 창 크기에 꼭 맞게 Mac에서 만들어 보냅니다(큰 창이면 Retina 픽셀 사용).
- **클립보드 공유**: Mac ↔ Windows 텍스트와 그림 복사·붙여넣기 (메뉴에서 끌 수 있음)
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
- 업데이트 저장소: `UPDATE_REPO` 파일(숫자 저장소 ID 또는 `소유자/저장소`)이 앱에 들어갑니다.

### 릴리스
`VERSION`을 올린 뒤 패키지를 만들고, 태그 `v<버전>` 릴리스에 `.pkg`를 붙이면 설치된 앱이 업데이트를 알립니다.
```bash
./packaging/build_pkg.sh
gh release create v$(cat VERSION) dist/M_RDP-$(cat VERSION).pkg --title "M_RDP $(cat VERSION)"
```

## 테스트
```bash
cd core && cargo test --locked --release --lib --tests -- --test-threads=1
```
- 키 변환 단위 테스트
- **자체 접속 테스트** (`core/tests/selftest.rs`): IronRDP 클라이언트로 로컬 서버에 실제로 접속합니다. TLS + NLA 인증(틀린 비밀번호 거부 포함), RemoteFX와 기본 비트맵 화면 수신, 커서 모양, Ctrl+C / Ctrl+← / Caps Lock 키 변환까지 확인합니다. 키 입력은 기록만 하고 Mac에 실제로 넣지는 않습니다.

로그: `~/Library/Application Support/M_RDP/mrdp.log` (자세히 보려면 `MRDP_LOG=debug`)

## 접속 정책

사설 IPv4, 루프백, 링크 로컬 주소에서 접속할 수 있습니다. 공인 IP나 일부 VPN 주소로 들어오는 연결은 거절됩니다. 새 연결이 NLA 인증을 통과하면 기존 연결이 종료됩니다. 같은 IP에서 인증에 실패하면 차례로 1초, 2초, 4초, 8초 동안 재접속을 제한합니다. 60초 안에 5회 실패하면 5분간 차단합니다. 인증에 성공하면 해당 IP의 실패 기록을 지웁니다.

## 현재 한계
- 커서 모양이 mstsc에서 이상하게 보이면 메뉴 → 설정 → "커서 모양 보내기"를 끄세요. 끄면 화면 안에 커서가 그려집니다.
- Windows 쪽 Caps Lock 표시등은 Mac 상태와 맞춰지지 않습니다. Caps Lock 키는 한/영 전환으로 쓰기 때문입니다.
- 클립보드로 파일을 전송할 수 없습니다. 소리, 여러 모니터는 아직 지원하지 않습니다.
- ad-hoc 서명이라 **다시 빌드해서 설치할 때마다 화면 기록·손쉬운 사용 권한을 다시 켜야 할 수 있습니다.** 다른 Mac으로 보낸 `.pkg`는 Gatekeeper가 막습니다. 받은 사람이 시스템 설정 → 개인정보 보호 및 보안 → "그래도 열기"를 눌러야 합니다.
- Apple Silicon(arm64), macOS 14 이상 전용입니다. MacBook은 덮개를 연 상태를 전제로 합니다.
