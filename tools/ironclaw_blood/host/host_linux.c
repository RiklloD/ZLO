// The window service on Linux, where the app draws its own title bar: `patches/0001-ui-linux-host.patch`
// does the work. A desktop there has no menu bar to fill, and says nothing of dark and light yet.
#include "window.h"

uint64_t blood_linux_window_op(uint64_t host, uint64_t op);
uint64_t blood_linux_app_id(const uint8_t *id, uint64_t len);
uint64_t blood_linux_client_frame(uint64_t on);
uint64_t blood_linux_activate(uint64_t host, const uint8_t *token, uint64_t len);

uint64_t zlo_window_begin(const uint8_t *id, size_t id_len, const uint8_t *icon, size_t icon_len, int32_t wake) {
  (void)icon; (void)icon_len; (void)wake; // the icon is the app menu entry's
  (void)blood_linux_client_frame(1); // the app draws its own title bar and edges
  return blood_linux_app_id(id, id_len);
}

uint64_t zlo_window_dress(uint64_t host) { (void)host; return 0; }

uint64_t zlo_window_act(uint64_t host, uint64_t op) { return blood_linux_window_op(host, op == ACT_TITLE_TWICE ? ACT_MAXIMISE : op); }

// `patches/0003-ui-linux-activate.patch`.
uint64_t zlo_window_raise(uint64_t host, const uint8_t *token, size_t token_len) { return blood_linux_activate(host, token, token_len); }

uint64_t zlo_window_facts(uint64_t host) {
  enum { IS_MAXIMISED = 4, STANDS = 6 }; // STANDS: `patches/0023-ui-linux-states-and-hand.patch`
  if (!host) return FACT_FRAMED;
  uint64_t stands = blood_linux_window_op(host, STANDS);
  return FACT_FRAMED | (blood_linux_window_op(host, IS_MAXIMISED) ? FACT_MAXIMISED : 0) | (stands & 1 ? FACT_FULL_SCREEN : 0) | (stands & 2 ? FACT_TILED : 0);
}

uint64_t zlo_window_menu(const uint8_t *title, size_t title_len, const uint8_t *item, size_t item_len, uint32_t key, uint32_t mods) {
  (void)title; (void)title_len; (void)item; (void)item_len; (void)key; (void)mods;
  return 0;
}

// Where a window stands is the window manager's here.
uint64_t zlo_window_frame(uint64_t host, float *out, size_t out_len) { (void)host; (void)out; (void)out_len; return 0; }
uint64_t zlo_window_opening(const float *saved, size_t saved_len, float *out, size_t out_len) { (void)saved; (void)saved_len; (void)out; (void)out_len; return 0; }

// Notifications go over D-Bus here (`app/notices/notify.blood`).
uint64_t zlo_window_notes(void) { return 0; }
uint64_t zlo_window_note(const uint8_t *tag, size_t tag_len, const uint8_t *title, size_t title_len, const uint8_t *body, size_t body_len, const uint8_t *buttons, size_t buttons_len) {
  (void)tag; (void)tag_len; (void)title; (void)title_len; (void)body; (void)body_len; (void)buttons; (void)buttons_len;
  return 0;
}
int64_t zlo_window_pressed(uint8_t *out, size_t cap) { (void)out; (void)cap; return 0; }
