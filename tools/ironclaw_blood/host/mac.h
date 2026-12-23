// What only macOS has (`Mac` in mac.blood says what each call is for). Answered by the `*_mac.m` files,
// and with 0 by mac_none.c elsewhere. Main thread only; what takes time comes back as an event.
#pragma once
#include <stddef.h>
#include <stdint.h>

enum { LACKS_ACCESS = 1, LACKS_SCREEN = 2, ALL_FILES = 4 }; // the last only for zlo_mac_allow
enum { PAGE_BACK = 1, PAGE_FORWARD = 2, PAGE_RELOAD = 3, PAGE_STOP = 4, PAGE_CLOSE = 5 };
enum { PAGE_CAN_BACK = 1, PAGE_CAN_FORWARD = 2, PAGE_LOADING = 4 };

uint64_t zlo_mac_lacks(void);
uint64_t zlo_mac_allow(uint64_t which);
uint64_t zlo_mac_see_through(uint64_t host);
int64_t zlo_mac_event(uint8_t *out, size_t cap);

uint64_t zlo_mac_folder_ask(uint64_t host, const uint8_t *title, size_t title_len);
int64_t zlo_mac_folder_keep(const uint8_t *path, size_t path_len, uint8_t *out, size_t cap);
int64_t zlo_mac_folder_open(const uint8_t *mark, size_t mark_len, uint8_t *out, size_t cap);
uint64_t zlo_mac_folder_shut(uint64_t handle);
int64_t zlo_mac_folder_pass(uint64_t handle, uint8_t *out, size_t cap);

uint64_t zlo_mac_hands(uint64_t host, uint64_t files);

uint64_t zlo_mac_snap_watch(uint64_t on, uint32_t key, uint32_t mods);
uint64_t zlo_mac_snap_take(uint64_t with_text, const uint8_t *dir, size_t dir_len);

uint64_t zlo_mac_page_open(uint64_t host, const uint8_t *url, size_t url_len);
uint64_t zlo_mac_page_place(uint64_t host, float x, float y, float w, float h, uint64_t shown);
uint64_t zlo_mac_page_do(uint64_t what);
int64_t zlo_mac_page_state(uint8_t *out, size_t cap);

#ifdef __OBJC__
#import <Foundation/Foundation.h>
// For the files of this folder: notes that `what` happened, with what belongs to it, and wakes the loop. Any thread.
void zlo_mac_tell(NSString *what, NSString *rest);
// Whether a window of this app is on the screen. Without one (`--drive`) it opens no panel and asks for no
// permission: whoever sits there would not know what for.
bool zlo_mac_seen(void);
NSString *zlo_mac_text(const uint8_t *bytes, size_t len);
// Copies `text` out as UTF-8: how many bytes, or 0 when there is none or it does not fit.
int64_t zlo_mac_give(NSString *text, uint8_t *out, size_t cap);
#endif
