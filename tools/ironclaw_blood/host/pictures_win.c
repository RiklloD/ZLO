// Windows has no library for a drawing (SVG), so Blood draws what it knows of one; and what it has for AVIF
// and HEIC it has only where the person got the codec, which is not asked here. Both say that there is none.
#include "pictures.h"

uint64_t zlo_picture_begin(void) { return 0; }
uint64_t zlo_picture_serve(void) { return 0; }
int64_t zlo_picture_read(uint64_t kind, uint64_t most, const uint8_t *data, size_t len, uint64_t *size, size_t size_len) {
  (void)kind; (void)most; (void)data; (void)len; (void)size; (void)size_len;
  return ZLO_PIC_NO_LIBRARY;
}
uint64_t zlo_picture_take(uint64_t held, uint8_t *to, size_t to_len) { (void)held; (void)to; (void)to_len; return 0; }
