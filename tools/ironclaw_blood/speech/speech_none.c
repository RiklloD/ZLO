// Where there is no speech engine: every call that would need one is answered with "there is none".
#include "queue.h"

uint64_t zlo_speech_access(void) { return 0; }
void zlo_speech_allow(void) { zlo_speech_push(ZLO_ALLOWED, ZLO_NO_SYSTEM, 0, 0, 0); }

void zlo_speech_start(uint64_t session, uint64_t purpose, uint64_t on_device_only, const uint8_t *hints, size_t hints_len) {
    (void)purpose; (void)on_device_only; (void)hints; (void)hints_len;
    zlo_speech_push(ZLO_UNOPENED, ZLO_NO_SYSTEM, session, 0, 0);
}

void zlo_speech_end_audio(void) {}
void zlo_speech_stop(void) {}
float zlo_speech_level(void) { return 0.0f; }

void zlo_speech_speak(const uint8_t *text, size_t len, float rate) {
    (void)text; (void)len; (void)rate;
    zlo_speech_push(ZLO_MUTE, ZLO_NO_SYSTEM, 0, 0, 0);
}

void zlo_speech_hush(void) {}
uint64_t zlo_speech_speaking(void) { return 0; }
uint64_t zlo_speech_watch(uint64_t key) { (void)key; return 0; }
uint64_t zlo_speech_look(uint64_t key) { (void)key; return 0; }
