// Drawings (SVG) and photographs (AVIF, HEIC) that Blood's own packages cannot read whole, by the system's
// libraries. Both sides of `pictures.c` and what each system answers.
#pragma once
#include <stddef.h>
#include <stdint.h>

// What came of reading one. `pictures.blood` knows the same numbers.
enum { ZLO_PIC_READ = 0, ZLO_PIC_NO_LIBRARY = 1, ZLO_PIC_REFUSED = 2, ZLO_PIC_TOO_MUCH = 3 };
enum { ZLO_PIC_DRAWING = 1, ZLO_PIC_PHOTO = 2 };

// No side is longer than this, whatever a file says of itself, and no picture has more pixels.
#define ZLO_PIC_SIDE 16384u
#define ZLO_PIC_PIXELS (64u * 1024u * 1024u)

// A picture: straight RGBA in rows without gaps, and how large it is in points where it says so (a drawing drawn
// twice as large as it is); 0 where a pixel is a point.
typedef struct {
  uint8_t *rgba;
  uint32_t w, h;
  float own_w, own_h;
} ZloPicture;

// Answered by `pictures_linux.c` and `pictures_mac.m`. A drawing is drawn twice as large as it says it is, its longer
// side no more than `most` pixels. `rgba` comes from malloc.
int zlo_picture_draw(const uint8_t *data, size_t len, uint32_t most, ZloPicture *out);
int zlo_picture_photo(const uint8_t *data, size_t len, ZloPicture *out);
// Takes from this process what reading a picture does not need, as far as the system lets it.
void zlo_picture_shed(void);

// How large a drawing is drawn: twice its own size, or as large as `most` lets it be.
static inline void zlo_picture_fit(double w, double h, uint32_t most, uint32_t *pw, uint32_t *ph) {
  double k = 2.0, longer = w > h ? w : h;
  if (longer * k > (double)most) k = (double)most / longer;
  *pw = (uint32_t)(w * k + 0.5);
  *ph = (uint32_t)(h * k + 0.5);
  if (!*pw) *pw = 1;
  if (!*ph) *ph = 1;
}

// Multiplied by its coverage, as every painter keeps a pixel, back to the colour itself.
static inline void zlo_picture_straight(uint8_t *px, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
  if (a == 255 || a == 0) { px[0] = a ? r : 0; px[1] = a ? g : 0; px[2] = a ? b : 0; px[3] = a; return; }
  uint32_t half = a / 2u, R = (r * 255u + half) / a, G = (g * 255u + half) / a, B = (b * 255u + half) / a;
  px[0] = (uint8_t)(R > 255 ? 255 : R);
  px[1] = (uint8_t)(G > 255 ? 255 : G);
  px[2] = (uint8_t)(B > 255 ? 255 : B);
  px[3] = a;
}
