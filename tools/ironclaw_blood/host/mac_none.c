// What only macOS has is not here: every call says so (mac.h).
#include "mac.h"

uint64_t zlo_mac_lacks(void) { return 0; }
uint64_t zlo_mac_allow(uint64_t which) { (void)which; return 0; }
uint64_t zlo_mac_see_through(uint64_t host) { (void)host; return 0; }
int64_t zlo_mac_event(uint8_t *out, size_t cap) { (void)out; (void)cap; return 0; }

uint64_t zlo_mac_folder_ask(uint64_t host, const uint8_t *title, size_t title_len) { (void)host; (void)title; (void)title_len; return 0; }
int64_t zlo_mac_folder_keep(const uint8_t *path, size_t path_len, uint8_t *out, size_t cap) { (void)path; (void)path_len; (void)out; (void)cap; return 0; }
int64_t zlo_mac_folder_open(const uint8_t *mark, size_t mark_len, uint8_t *out, size_t cap) { (void)mark; (void)mark_len; (void)out; (void)cap; return 0; }
uint64_t zlo_mac_folder_shut(uint64_t handle) { (void)handle; return 0; }
int64_t zlo_mac_folder_pass(uint64_t handle, uint8_t *out, size_t cap) { (void)handle; (void)out; (void)cap; return 0; }

uint64_t zlo_mac_hands(uint64_t host, uint64_t files) { (void)host; (void)files; return 0; }

uint64_t zlo_mac_snap_watch(uint64_t on, uint32_t key, uint32_t mods) { (void)on; (void)key; (void)mods; return 0; }
uint64_t zlo_mac_snap_take(uint64_t with_text, const uint8_t *dir, size_t dir_len) { (void)with_text; (void)dir; (void)dir_len; return 0; }

uint64_t zlo_mac_page_open(uint64_t host, const uint8_t *url, size_t url_len) { (void)host; (void)url; (void)url_len; return 0; }
uint64_t zlo_mac_page_place(uint64_t host, float x, float y, float w, float h, uint64_t shown) { (void)host; (void)x; (void)y; (void)w; (void)h; (void)shown; return 0; }
uint64_t zlo_mac_page_do(uint64_t what) { (void)what; return 0; }
int64_t zlo_mac_page_state(uint8_t *out, size_t cap) { (void)out; (void)cap; return 0; }
