// The window service on Windows. The system draws the title bar and its buttons there, so there is no frame
// of the app's own to work; what is left is its look, its state and bringing it to the front. The window
// itself is Blood's (`pkg/ui/win/shell_win.c`, `patches/0039-ui-windows.patch`).
#include "win.h"
#include "window.h"

// `patches/0039-ui-windows.patch`.
void *blood_win_window(uint64_t host);
uint64_t blood_win_pointer(uint64_t host, void *cursor);
void zlo_win_notes_name(const uint8_t *id, size_t id_len, const uint8_t *icon, size_t icon_len);
int64_t zlo_pipe_write(int32_t fd, const void *from, uint64_t count);

#define LOOK L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"

static int32_t bell = -1;
// -1 until it was read once.
static volatile LONG light = -1;

void zlo_window_ring(void) {
  if (bell > 0) (void)zlo_pipe_write(bell, "", 1);
}

static LONG apps_are_light(void) {
  DWORD v = 1, size = sizeof v;
  if (RegGetValueW(HKEY_CURRENT_USER, LOOK, L"AppsUseLightTheme", RRF_RT_REG_DWORD, NULL, &v, &size) != ERROR_SUCCESS) return 1;
  return v ? 1 : 0;
}

// Rings when the person turns dark or light on. The key is written for other reasons too, so it is read
// again and only a change is told.
static DWORD WINAPI watch_look(void *none) {
  (void)none;
  HKEY key;
  if (RegOpenKeyExW(HKEY_CURRENT_USER, LOOK, 0, KEY_NOTIFY | KEY_QUERY_VALUE, &key) != ERROR_SUCCESS) return 0;
  while (RegNotifyChangeKeyValue(key, FALSE, REG_NOTIFY_CHANGE_LAST_SET, NULL, FALSE) == ERROR_SUCCESS) {
    LONG now = apps_are_light();
    if (InterlockedExchange(&light, now) != now) zlo_window_ring();
  }
  RegCloseKey(key);
  return 0;
}

uint64_t zlo_window_begin(const uint8_t *id, size_t id_len, const uint8_t *icon, size_t icon_len, int32_t wake) {
  bell = wake;
  zlo_win_notes_name(id, id_len, icon, icon_len);
  HANDLE t = CreateThread(NULL, 0, watch_look, NULL, 0, NULL);
  if (t) CloseHandle(t);
  return 1;
}

// Nothing to dress, and yet 1: the system says something of the window here (`look_around` in loop.blood).
uint64_t zlo_window_dress(uint64_t host) { return blood_win_window(host) ? 1 : 0; }

static bool full_screen(HWND w) { return !(GetWindowLongPtrW(w, GWL_STYLE) & WS_CAPTION); }

static LPCWSTR arrows(uint64_t edges) {
  bool up = edges & 1, down = edges & 2, left = edges & 4, right = edges & 8;
  if ((up && left) || (down && right)) return IDC_SIZENWSE;
  if ((up && right) || (down && left)) return IDC_SIZENESW;
  if (up || down) return IDC_SIZENS;
  return left || right ? IDC_SIZEWE : IDC_ARROW;
}

uint64_t zlo_window_act(uint64_t host, uint64_t op) {
  HWND w = blood_win_window(host);
  if (!w) return 0;
  switch (op) {
    case ACT_MOVE:
      ReleaseCapture();
      return PostMessageW(w, WM_SYSCOMMAND, SC_MOVE | HTCAPTION, 0) ? 1 : 0;
    case ACT_MINIMISE: ShowWindow(w, SW_MINIMIZE); return 1;
    case ACT_MAXIMISE:
    case ACT_TITLE_TWICE:
      if (full_screen(w)) return 0;
      ShowWindow(w, IsZoomed(w) ? SW_RESTORE : SW_MAXIMIZE);
      return 1;
    case ACT_HELD: return blood_win_pointer(host, LoadCursorW(NULL, IDC_SIZEALL));
    case ACT_TO_HOLD: return blood_win_pointer(host, LoadCursorW(NULL, IDC_HAND));
    case ACT_HELD_NO_MORE: return blood_win_pointer(host, LoadCursorW(NULL, IDC_ARROW));
    default: break;
  }
  if ((op & ~15ull) == ACT_CURSOR) return blood_win_pointer(host, LoadCursorW(NULL, arrows(op)));
  return 0;
}

// The leave to come forward is given by the launch that asks for it (`zlo_win_single`), not by a token.
uint64_t zlo_window_raise(uint64_t host, const uint8_t *token, size_t token_len) {
  (void)token; (void)token_len;
  HWND w = blood_win_window(host);
  if (!w) return 0;
  if (IsIconic(w)) ShowWindow(w, SW_RESTORE);
  if (SetForegroundWindow(w)) return 1;
  // Without the leave Windows keeps it where it is; its button on the taskbar says that it has something.
  FLASHWINFO f = {sizeof f, w, FLASHW_TRAY | FLASHW_TIMERNOFG, 3, 0};
  FlashWindowEx(&f);
  return 0;
}

uint64_t zlo_window_facts(uint64_t host) {
  uint64_t facts = FACT_LOOK;
  LONG is = InterlockedCompareExchange(&light, -1, -1);
  if (is < 0) { is = apps_are_light(); InterlockedExchange(&light, is); }
  if (!is) facts |= FACT_DARK;
  BOOL moves = TRUE;
  if (SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &moves, 0) && !moves) facts |= FACT_REDUCED;
  HWND w = host ? blood_win_window(host) : NULL;
  if (w && IsZoomed(w)) facts |= FACT_MAXIMISED;
  if (w && full_screen(w)) facts |= FACT_FULL_SCREEN;
  return facts;
}

// No menu bar, and Windows itself finds a place for the window: only its size is kept, as on Linux.
uint64_t zlo_window_menu(const uint8_t *title, size_t title_len, const uint8_t *item, size_t item_len, uint32_t key, uint32_t mods) {
  (void)title; (void)title_len; (void)item; (void)item_len; (void)key; (void)mods;
  return 0;
}
uint64_t zlo_window_frame(uint64_t host, float *out, size_t out_len) { (void)host; (void)out; (void)out_len; return 0; }
uint64_t zlo_window_opening(const float *saved, size_t saved_len, float *out, size_t out_len) { (void)saved; (void)saved_len; (void)out; (void)out_len; return 0; }
