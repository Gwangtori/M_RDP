// M_RDP 서버 코어 (Rust, core/src/lib.rs) C API
#ifndef MRDP_CORE_H
#define MRDP_CORE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// on_ui 요청 코드
#define MRDP_UI_TOGGLE_INPUT_SOURCE 1
#define MRDP_UI_TOGGLE_CAPS_LOCK 2
#define MRDP_UI_CAPS_LOCK_OFF 3

// on_state 상태 코드
#define MRDP_STATE_LISTENING 0
#define MRDP_STATE_CONNECTED 1
#define MRDP_STATE_ERROR 2

typedef void (*mrdp_ui_callback)(void *ctx, int32_t request);
typedef void (*mrdp_state_callback)(void *ctx, int32_t state);

typedef struct {
    uint16_t port;
    const char *username;
    const char *password;
    const char *data_dir;
    bool send_cursor_shape;
    bool right_alt_is_hangul;
    void *ctx;
    mrdp_ui_callback on_ui;
    void (*on_keys)(void *batch);
    mrdp_state_callback on_state;
    /* Windows에서 복사한 텍스트(UTF-8)를 Mac 클립보드에 넣는다 */
    void (*on_clipboard)(void *ctx, const char *text, uint64_t epoch);
    bool clipboard_sync;
    /* Windows에서 복사한 그림(CF_DIB)을 Mac 클립보드에 넣는다 */
    void (*on_clipboard_image)(void *ctx, const uint8_t *data, size_t len, uint64_t epoch);
} MrdpConfig;

/* 보낼 화면 안에서 Mac 화면이 놓일 자리 */
void mrdp_content_rect(uint32_t *x, uint32_t *y, uint32_t *w, uint32_t *h);
/* Mac 클립보드: 텍스트(NULL 가능)와 그림(CF_DIB, NULL 가능) */
void mrdp_clipboard_set_local(const char *text, const uint8_t *dib, size_t len);

/* Mac 해상도 맞추기 */
void mrdp_set_display_modes(const uint32_t *pairs, size_t count);
void mrdp_set_match_display_mode(bool on);
void mrdp_set_fill_height(bool on);
/* 크게 움직이는 화면을 H.264로 보낼지 (켜면 다음 접속부터) */
void mrdp_set_video(bool on);
void mrdp_wanted_mode(uint32_t *width, uint32_t *height);

/* 클립보드 동기화 */
void mrdp_set_clipboard_sync(bool on);
uint64_t mrdp_clipboard_epoch(void);
bool mrdp_clipboard_remote_owned(void); /* Windows가 마지막으로 복사함 */
bool mrdp_clipboard_expecting(void);    /* Windows가 복사한 내용이 오는 중 */
uint32_t mrdp_active_ipv4(void);
/* 외부(공인 IP) 접속 허용. 기본 꺼짐 */
void mrdp_set_allow_external(bool on);
void mrdp_clipboard_set_local_text(const char *text);

int32_t mrdp_start(const MrdpConfig *config);
void mrdp_stop(void);
int32_t mrdp_guest_target(const void *batch, double *x, double *y);
uint64_t mrdp_input_epoch(void);
void mrdp_release_remote_modifiers(void);
void mrdp_set_guest_ctrl(bool enabled);
void mrdp_post_keys(void *batch, int32_t guest_pid);
// 0 normal, 1 Control+horizontal arrow, 2 reset, 3 key release
int32_t mrdp_input_kind(const void *batch);
// -1 / 1 Space to the left / right, 2 modifiers or pointer motion only, 0 anything else
int32_t mrdp_space_step(const void *batch);
bool mrdp_is_paste(const void *batch);
bool mrdp_is_copy_or_cut(const void *batch);
void mrdp_discard_keys(void *batch);
void mrdp_refresh_screen(void);
void mrdp_set_credentials(const char *username, const char *password);
void mrdp_push_frame(const uint8_t *bgra, uint32_t width, uint32_t height, uint32_t stride);
/* 복사하지 않고 넘긴다. 다 쓰면 release(owner)를 한 번 부른다 (다른 스레드일 수 있다).
   그때까지 bgra의 내용이 바뀌면 안 된다. */
void mrdp_push_shared_frame(const uint8_t *bgra, uint32_t width, uint32_t height, uint32_t stride,
                            void *owner, void (*release)(void *owner),
                            /* 바로 앞에 넘긴 화면과 다른 64×64 타일이 0이 아닌 값. 모르면 NULL */
                            const uint8_t *changed, size_t changed_len);
void mrdp_set_desktop_size(uint32_t width, uint32_t height);

/* 화면 배율 (Retina = 2.0) */
void mrdp_set_backing_scale(double scale);

/* 지금 캡처해서 보낼 크기 (클라이언트 창에 맞춤). 모르면 0. */
void mrdp_output_size(uint32_t *width, uint32_t *height);
void mrdp_push_cursor(const uint8_t *bgra, uint32_t width, uint32_t height, uint32_t hot_x, uint32_t hot_y);
void mrdp_set_frontmost_app(const char *bundle_id);
void mrdp_set_terminal_apps(const char *csv);
size_t mrdp_cert_fingerprint(const char *data_dir, char *out, size_t cap);

/* 비밀번호의 NT 해시를 "$NTLM$:<hex>" 형식으로 out에 쓴다. 이 문자열을 비밀번호 대신
   mrdp_start / mrdp_set_credentials에 넘기면 평문 없이 인증된다. 쓴 바이트 수, 실패 시 0. */
size_t mrdp_nt_hash(const char *password, char *out, size_t cap);

/* 앱(Swift) 쪽 메시지를 mrdp.log에 남긴다. 서버가 한 번이라도 시작된 뒤에만 기록된다. */
void mrdp_log(const char *message);

#endif
