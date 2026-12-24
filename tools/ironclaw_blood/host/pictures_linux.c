// SVG by librsvg, AVIF and HEIC by libheif, AVIF by libavif where libheif is not there or reads no AV1. None of them is
// linked: each is opened when the first picture asks for it, and a computer without them shows what Blood draws itself.
#define _GNU_SOURCE
#include "pictures.h"
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <math.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <unistd.h>

typedef struct { const char *name; void **to; } Want;

static bool find_all(void *so, const Want *want, size_t n) {
  for (size_t i = 0; i < n; i++) if (!(*want[i].to = dlsym(so, want[i].name))) return false;
  return true;
}

// ── SVG ──────────────────────────────────────────────────────────────────

typedef struct { double x, y, width, height; } RsvgRect;
typedef struct { double length; int unit; } RsvgLength;
enum { PERCENT, PX, EM, EX, IN, CM, MM, PT, PC };

static double in_px(RsvgLength l) {
  switch (l.unit) {
    case PX: return l.length;
    case EM: return l.length * 12.0;
    case EX: return l.length * 6.0;
    case IN: return l.length * 96.0;
    case CM: return l.length * 96.0 / 2.54;
    case MM: return l.length * 96.0 / 25.4;
    case PT: return l.length * 96.0 / 72.0;
    case PC: return l.length * 16.0;
    default: return 0.0;
  }
}

// librsvg reads nothing outside the file as long as it is not told where the file lies, which is never done here: no
// link of it to another file, to the network or to a program is followed.
int zlo_picture_draw(const uint8_t *data, size_t len, uint32_t most, ZloPicture *out) {
  void *so = dlopen("librsvg-2.so.2", RTLD_NOW | RTLD_LOCAL);
  if (!so) return ZLO_PIC_NO_LIBRARY;
  void *(*open_it)(const uint8_t *, size_t, void **);
  void (*set_dpi)(void *, double);
  void (*dimensions)(void *, int *, RsvgLength *, int *, RsvgLength *, int *, RsvgRect *);
  int (*reach)(void *, const char *, const RsvgRect *, RsvgRect *, RsvgRect *, void **);
  int (*render)(void *, void *, const RsvgRect *, void **);
  void (*unref)(void *);
  void *(*surface)(int, int, int), *(*begin)(void *);
  unsigned char *(*pixels)(void *);
  int (*stride)(void *), (*status)(void *);
  void (*flush)(void *), (*end)(void *), (*drop)(void *);
  // What librsvg itself needs is found through it.
  const Want want[] = {
    { "rsvg_handle_new_from_data", (void **)&open_it }, { "rsvg_handle_set_dpi", (void **)&set_dpi },
    { "rsvg_handle_get_intrinsic_dimensions", (void **)&dimensions }, { "rsvg_handle_get_geometry_for_layer", (void **)&reach },
    { "rsvg_handle_render_document", (void **)&render }, { "g_object_unref", (void **)&unref },
    { "cairo_image_surface_create", (void **)&surface }, { "cairo_create", (void **)&begin },
    { "cairo_image_surface_get_data", (void **)&pixels }, { "cairo_image_surface_get_stride", (void **)&stride },
    { "cairo_status", (void **)&status }, { "cairo_surface_flush", (void **)&flush },
    { "cairo_destroy", (void **)&end }, { "cairo_surface_destroy", (void **)&drop },
  };
  if (!find_all(so, want, sizeof want / sizeof want[0])) return ZLO_PIC_NO_LIBRARY;
  void *svg = open_it(data, len, NULL);
  if (!svg) return ZLO_PIC_REFUSED;
  set_dpi(svg, 96.0);
  // Its size: what it says of itself, a share of its view box, or as far as its figures reach.
  int has_w = 0, has_h = 0, has_box = 0;
  RsvgLength lw = { 1.0, PERCENT }, lh = { 1.0, PERCENT };
  RsvgRect box = { 0 };
  dimensions(svg, &has_w, &lw, &has_h, &lh, &has_box, &box);
  bool boxed = has_box && box.width > 0.0 && box.height > 0.0;
  double w = has_w && lw.unit != PERCENT ? in_px(lw) : 0.0, h = has_h && lh.unit != PERCENT ? in_px(lh) : 0.0;
  if (boxed) {
    if (!(w > 0.0) && !(h > 0.0)) {
      w = box.width * (has_w && lw.length > 0.0 ? lw.length : 1.0);
      h = box.height * (has_h && lh.length > 0.0 ? lh.length : 1.0);
    } else if (!(w > 0.0)) w = h * box.width / box.height;
    else if (!(h > 0.0)) h = w * box.height / box.width;
  }
  if (!(w > 0.0) || !(h > 0.0)) {
    RsvgRect view = { 0.0, 0.0, 300.0, 150.0 }, ink = { 0 }, logical = { 0 };
    if (reach(svg, NULL, &view, &ink, &logical, NULL)) {
      if (!(w > 0.0)) w = ink.x + ink.width;
      if (!(h > 0.0)) h = ink.y + ink.height;
    }
  }
  int came = ZLO_PIC_REFUSED;
  if (isfinite(w) && isfinite(h) && w > 0.0 && h > 0.0 && w < 1e7 && h < 1e7) {
    uint32_t pw, ph;
    zlo_picture_fit(w, h, most, &pw, &ph);
    void *to = surface(0, (int)pw, (int)ph), *cr = begin(to); // 0: ARGB32
    RsvgRect view = { 0.0, 0.0, pw, ph };
    if (status(cr) == 0 && render(svg, cr, &view, NULL) && status(cr) == 0) {
      flush(to);
      const uint8_t *from = pixels(to);
      size_t row = (size_t)stride(to);
      uint8_t *rgba = from ? malloc((size_t)pw * ph * 4u) : NULL;
      if (rgba) {
        for (uint32_t y = 0; y < ph; y++) for (uint32_t x = 0; x < pw; x++) {
          uint32_t c;
          memcpy(&c, from + y * row + 4u * x, 4u);
          zlo_picture_straight(rgba + ((size_t)y * pw + x) * 4u, (uint8_t)(c >> 16), (uint8_t)(c >> 8), (uint8_t)c, (uint8_t)(c >> 24));
        }
        *out = (ZloPicture){ rgba, pw, ph, (float)w, (float)h };
        came = ZLO_PIC_READ;
      }
    }
    end(cr);
    drop(to);
  }
  unref(svg);
  return came;
}

// ── AVIF and HEIC ────────────────────────────────────────────────────────

typedef struct { int code, sub; const char *message; } HeifError;

static bool sound(int w, int h) {
  return w > 0 && h > 0 && (uint32_t)w <= ZLO_PIC_SIDE && (uint32_t)h <= ZLO_PIC_SIDE && (uint64_t)w * (uint64_t)h <= ZLO_PIC_PIXELS;
}

// Rows of RGBA, `row` bytes apart, as a picture.
static int packed(const uint8_t *from, size_t row, int w, int h, ZloPicture *out) {
  if (!from || !sound(w, h) || row < (size_t)w * 4u) return ZLO_PIC_REFUSED;
  uint8_t *rgba = malloc((size_t)w * (size_t)h * 4u);
  if (!rgba) return ZLO_PIC_TOO_MUCH;
  for (int y = 0; y < h; y++) memcpy(rgba + (size_t)y * (size_t)w * 4u, from + (size_t)y * row, (size_t)w * 4u);
  *out = (ZloPicture){ .rgba = rgba, .w = (uint32_t)w, .h = (uint32_t)h };
  return ZLO_PIC_READ;
}

static int by_heif(const uint8_t *data, size_t len, ZloPicture *out) {
  void *so = dlopen("libheif.so.1", RTLD_NOW | RTLD_LOCAL);
  if (!so) return ZLO_PIC_NO_LIBRARY;
  void *(*alloc)(void);
  void (*drop)(void *), (*limit)(void *, int), (*drop_handle)(const void *), (*drop_image)(const void *);
  HeifError (*from_memory)(void *, const void *, size_t, const void *);
  HeifError (*primary)(void *, void **);
  int (*width)(const void *), (*height)(const void *), (*image_width)(const void *, int), (*image_height)(const void *, int);
  int (*premultiplied)(const void *);
  HeifError (*decode)(const void *, void **, int, int, const void *);
  const uint8_t *(*plane)(const void *, int, int *);
  HeifError (*begin)(void *);
  const Want want[] = {
    { "heif_context_alloc", (void **)&alloc }, { "heif_context_free", (void **)&drop },
    { "heif_context_set_maximum_image_size_limit", (void **)&limit },
    { "heif_context_read_from_memory_without_copy", (void **)&from_memory },
    { "heif_context_get_primary_image_handle", (void **)&primary }, { "heif_image_handle_release", (void **)&drop_handle },
    { "heif_image_handle_get_width", (void **)&width }, { "heif_image_handle_get_height", (void **)&height },
    { "heif_decode_image", (void **)&decode }, { "heif_image_release", (void **)&drop_image },
    { "heif_image_get_width", (void **)&image_width }, { "heif_image_get_height", (void **)&image_height },
    { "heif_image_get_plane_readonly", (void **)&plane },
    { "heif_image_handle_is_premultiplied_alpha", (void **)&premultiplied },
  };
  if (!find_all(so, want, sizeof want / sizeof want[0])) return ZLO_PIC_NO_LIBRARY;
  // Since 1.13: opens the decoders that are plugins of their own.
  if ((begin = (HeifError(*)(void *))dlsym(so, "heif_init"))) begin(NULL);
  enum { RGB = 1, INTERLEAVED_RGBA = 11, CHANNEL_INTERLEAVED = 10, UNSUPPORTED_FILE = 3, UNSUPPORTED_FEATURE = 4, NO_PLUGIN = 7 };
  void *ctx = alloc(), *handle = NULL, *image = NULL;
  if (!ctx) return ZLO_PIC_TOO_MUCH;
  limit(ctx, (int)ZLO_PIC_SIDE);
  int came = ZLO_PIC_REFUSED;
  if (from_memory(ctx, data, len, NULL).code == 0 && primary(ctx, &handle).code == 0 && handle) {
    if (sound(width(handle), height(handle))) {
      HeifError e = decode(handle, &image, RGB, INTERLEAVED_RGBA, NULL);
      // This one may read no AV1 while the other library does; HEVC is left out of many systems for its patents.
      if (e.code == UNSUPPORTED_FILE || e.code == UNSUPPORTED_FEATURE || e.code == NO_PLUGIN) came = ZLO_PIC_NO_LIBRARY;
      if (e.code == 0 && image) {
        int row = 0;
        const uint8_t *from = plane(image, CHANNEL_INTERLEAVED, &row);
        came = packed(from, row > 0 ? (size_t)row : 0, image_width(image, CHANNEL_INTERLEAVED), image_height(image, CHANNEL_INTERLEAVED), out);
        if (came == ZLO_PIC_READ && premultiplied(handle)) {
          uint8_t *p = out->rgba;
          for (size_t i = 0, n = (size_t)out->w * out->h; i < n; i++, p += 4) zlo_picture_straight(p, p[0], p[1], p[2], p[3]);
        }
      }
    }
  }
  if (image) drop_image(image);
  if (handle) drop_handle(handle);
  drop(ctx);
  return came;
}

// The first members of `avifRGBImage` in libavif 1.x, whose number is in the name that is opened. More room than it
// takes: a later one may have grown at its end.
typedef struct {
  uint32_t width, height, depth;
  int format, up, down, avoid_yuv, ignore_alpha, premultiplied, is_float, threads;
  uint8_t *pixels;
  uint32_t row;
  uint8_t more[128];
} AvifRgb;

static int by_avif(const uint8_t *data, size_t len, ZloPicture *out) {
  void *so = dlopen("libavif.so.16", RTLD_NOW | RTLD_LOCAL);
  if (!so) return ZLO_PIC_NO_LIBRARY;
  void *(*decoder)(void), *(*empty)(void);
  void (*end)(void *), (*drop)(void *), (*usual)(AvifRgb *, const void *), (*drop_pixels)(AvifRgb *);
  int (*read_it)(void *, void *, const uint8_t *, size_t), (*room)(AvifRgb *), (*convert)(const void *, AvifRgb *);
  const Want want[] = {
    { "avifDecoderCreate", (void **)&decoder }, { "avifDecoderDestroy", (void **)&end },
    { "avifImageCreateEmpty", (void **)&empty }, { "avifImageDestroy", (void **)&drop },
    { "avifDecoderReadMemory", (void **)&read_it }, { "avifRGBImageSetDefaults", (void **)&usual },
    { "avifRGBImageAllocatePixels", (void **)&room }, { "avifRGBImageFreePixels", (void **)&drop_pixels },
    { "avifImageYUVToRGB", (void **)&convert },
  };
  if (!find_all(so, want, sizeof want / sizeof want[0])) return ZLO_PIC_NO_LIBRARY;
  void *dec = decoder(), *image = empty();
  int came = ZLO_PIC_REFUSED;
  AvifRgb rgb;
  memset(&rgb, 0, sizeof rgb);
  if (dec && image && read_it(dec, image, data, len) == 0) {
    usual(&rgb, image);
    rgb.depth = 8;
    if (sound((int)rgb.width, (int)rgb.height) && room(&rgb) == 0) {
      if (convert(image, &rgb) == 0) came = packed(rgb.pixels, rgb.row, (int)rgb.width, (int)rgb.height, out);
      drop_pixels(&rgb);
    }
  }
  if (image) drop(image);
  if (dec) end(dec);
  return came;
}

int zlo_picture_photo(const uint8_t *data, size_t len, ZloPicture *out) {
  int came = by_heif(data, len, out);
  if (came == ZLO_PIC_NO_LIBRARY && len > 11 && memcmp(data + 8, "avi", 3) == 0) came = by_avif(data, len, out);
  return came;
}

// ── what it may still do ─────────────────────────────────────────────────

#if defined(__x86_64__)
#define THIS_ARCH AUDIT_ARCH_X86_64
#elif defined(__aarch64__)
#define THIS_ARCH AUDIT_ARCH_AARCH64
#endif

#define NOT(nr) BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, (nr), 0, 1), BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM)
// The call `nr`, whose argument `arg` are the flags of an open file: refused unless it is for reading only.
#define ONLY_READS(nr, arg) \
  BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, (nr), 0, 4), \
  BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[arg])), \
  BPF_JUMP(BPF_JMP | BPF_JSET | BPF_K, O_ACCMODE | O_CREAT | O_TRUNC, 0, 1), \
  BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EACCES), \
  BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW)

// No connection, no program, no file written: what a library with a mistake in it could be made to do is gone with
// them. Reading stays, for fonts and for the libraries themselves.
void zlo_picture_shed(void) {
  prctl(PR_SET_PDEATHSIG, 9);
  prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
#ifdef THIS_ARCH
  static struct sock_filter rules[] = {
    BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, arch)),
    BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, THIS_ARCH, 1, 0),
    BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
    BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
#ifdef __x86_64__
    // The same calls under their other numbers (x32).
    BPF_JUMP(BPF_JMP | BPF_JGE | BPF_K, 0x40000000, 0, 1),
    BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
    ONLY_READS(__NR_open, 1),
    NOT(__NR_creat), NOT(__NR_unlink), NOT(__NR_rename), NOT(__NR_mkdir), NOT(__NR_rmdir), NOT(__NR_link), NOT(__NR_symlink),
    NOT(__NR_chmod), NOT(__NR_fork), NOT(__NR_vfork),
#endif
    ONLY_READS(__NR_openat, 2),
    NOT(__NR_openat2), NOT(__NR_socket), NOT(__NR_connect), NOT(__NR_bind), NOT(__NR_sendto), NOT(__NR_sendmsg),
    NOT(__NR_execve), NOT(__NR_execveat), NOT(__NR_ptrace), NOT(__NR_process_vm_readv), NOT(__NR_process_vm_writev),
    NOT(__NR_io_uring_setup), NOT(__NR_unlinkat), NOT(__NR_renameat2), NOT(__NR_mkdirat), NOT(__NR_linkat), NOT(__NR_symlinkat),
    NOT(__NR_fchmodat), NOT(__NR_truncate), NOT(__NR_kill), NOT(__NR_tkill), NOT(__NR_tgkill), NOT(__NR_pidfd_open),
#ifdef __NR_renameat
    NOT(__NR_renameat),
#endif
    BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
  };
  struct sock_fprog all = { sizeof rules / sizeof rules[0], rules };
  syscall(__NR_seccomp, SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_TSYNC, &all);
#endif
}
