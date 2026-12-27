// The window service of `zlo.host` (`Window` in host.blood says what each call is for): one set of
// calls, answered by host_mac.m, host_linux.c or host_win.c.
#pragma once
#include <stddef.h>
#include <stdint.h>

// `zlo_window_act`. The numbers of `blood_linux_window_op`, and one more.
enum { ACT_MOVE = 1, ACT_MINIMISE = 2, ACT_MAXIMISE = 3, ACT_TITLE_TWICE = 5, ACT_RESIZE = 0x100, ACT_CURSOR = 0x200, ACT_HELD = ACT_CURSOR | 16, ACT_HELD_NO_MORE = ACT_CURSOR | 17, ACT_TO_HOLD = ACT_CURSOR | 32, ACT_GLIDING = 0x400 };

// `zlo_window_facts`.
enum { FACT_FRAMED = 1, FACT_MAXIMISED = 2, FACT_FULL_SCREEN = 4, FACT_LOOK = 8, FACT_DARK = 16, FACT_REDUCED = 32, FACT_SOLID = 64, FACT_TILED = 128 };

uint64_t zlo_window_begin(const uint8_t *id, size_t id_len, const uint8_t *icon, size_t icon_len, int32_t wake);
uint64_t zlo_window_dress(uint64_t host);
uint64_t zlo_window_act(uint64_t host, uint64_t op);
uint64_t zlo_window_raise(uint64_t host, const uint8_t *token, size_t token_len);
uint64_t zlo_window_facts(uint64_t host);
uint64_t zlo_window_menu(const uint8_t *title, size_t title_len, const uint8_t *item, size_t item_len, uint32_t key, uint32_t mods);
uint64_t zlo_window_frame(uint64_t host, float *out, size_t out_len);
uint64_t zlo_window_notes(void);
uint64_t zlo_window_note(const uint8_t *tag, size_t tag_len, const uint8_t *title, size_t title_len, const uint8_t *body, size_t body_len, const uint8_t *buttons, size_t buttons_len);
int64_t zlo_window_pressed(uint8_t *out, size_t cap);
// Wakes the app's loop; from any thread. Not for the app itself.
void zlo_window_ring(void);
uint64_t zlo_window_opening(const float *saved, size_t saved_len, float *out, size_t out_len);
