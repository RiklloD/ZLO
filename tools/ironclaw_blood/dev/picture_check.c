// `dev/picture-check`: the native half of `zlo.host.Pictures` by itself, under clang's address checker. It plays both
// parts, as ZLO does: the one that asks, and with `--picture` the one that reads.
#define _GNU_SOURCE
#include "../host/pictures.h"
#ifdef __linux__
#include "../host/pictures_linux.c"
#endif
#include <arpa/inet.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#ifdef __APPLE__
#define MAC true
#else
#define MAC false
#endif

uint64_t zlo_picture_begin(void);
uint64_t zlo_picture_serve(void);
int64_t zlo_picture_read(uint64_t, uint64_t, const uint8_t *, uint64_t, uint64_t *, uint64_t);
uint64_t zlo_picture_take(uint64_t, uint8_t *, uint64_t);

typedef struct { int64_t came; uint64_t w, h, own_w, own_h; uint8_t *px; double took; } Got;
static int wrong;

static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return (double)t.tv_sec + (double)t.tv_nsec / 1e9; }

static Got reads(int kind, const void *data, size_t len, uint64_t most) {
  uint64_t size[5] = { 0 };
  double t = now();
  Got g = { .came = zlo_picture_read((uint64_t)kind, most, data, len, size, 5) };
  if (g.came == ZLO_PIC_READ) {
    g.w = size[0]; g.h = size[1]; g.own_w = size[2]; g.own_h = size[3];
    g.px = malloc(g.w * g.h * 4);
    zlo_picture_take(size[4], g.px, g.w * g.h * 4);
  }
  g.took = now() - t;
  return g;
}
static Got draws(const char *svg) { return reads(ZLO_PIC_DRAWING, svg, strlen(svg), 4096); }

static void says(const char *what, bool ok, Got g) {
  static const char *names[] = { "read", "no library", "refused", "too much" };
  printf("%s %s: %s, %llu x %llu, %.2f s\n", ok ? "ok    " : "WRONG ", what, names[g.came & 3], (unsigned long long)g.w, (unsigned long long)g.h, g.took);
  fflush(stdout);
  if (!ok) wrong = 1;
  free(g.px);
}
// Whether the pixel at `x`, `y` is about this colour.
static bool is(Got g, uint64_t x, uint64_t y, int r, int gr, int b, int a) {
  if (!g.px || x >= g.w || y >= g.h) return false;
  const uint8_t *p = g.px + (y * g.w + x) * 4;
  if (a == 0) return p[3] == 0;
  return abs(p[0] - r) < 6 && abs(p[1] - gr) < 6 && abs(p[2] - b) < 6 && abs(p[3] - a) < 6;
}

static uint8_t *file(const char *path, size_t *len) {
  FILE *f = fopen(path, "rb");
  if (!f) { perror(path); exit(2); }
  uint8_t *d = malloc(1 << 20);
  *len = fread(d, 1, 1 << 20, f);
  fclose(f);
  return d;
}

// A server that counts who came.
static int came_by;
static void *counts(void *at) {
  for (;;) { int c = accept(*(int *)at, NULL, NULL); if (c < 0) return NULL; came_by++; close(c); }
}

static char many[8000], clouds[40000];
static Got first_got, second_got;
static void *draws_many(void *x) { (void)x; first_got = draws(many); return NULL; }
static void *draws_clouds(void *x) { (void)x; second_got = draws(clouds); return NULL; }

// What the reader may no longer do, tried in a process of its own: each bit is something that still works.
static int still_can(struct sockaddr_in to) {
  pid_t pid = fork();
  if (pid == 0) {
    char name[] = "/tmp/zlo-picture-check";
    zlo_picture_shed();
    // macOS gives it a socket and refuses it the connection.
    int s = socket(AF_INET, SOCK_STREAM, 0);
    int can = s >= 0 && (!MAC || connect(s, (struct sockaddr *)&to, sizeof to) == 0) ? 1 : 0;
    if (open(name, O_WRONLY | O_CREAT, 0600) >= 0) { can |= 2; unlink(name); }
    if (open("/etc/hostname", O_RDONLY) < 0 && open("/etc/hosts", O_RDONLY) < 0) can |= 4;
    execl("/bin/sh", "sh", "-c", "exit 8", (char *)NULL);
    _exit(can);
  }
  int st = 0;
  waitpid(pid, &st, 0);
  return WIFEXITED(st) ? WEXITSTATUS(st) : 16;
}

#define SVG "<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' "

int main(int argc, char **argv) {
  if (argc > 1 && !strcmp(argv[1], "--picture")) return (int)zlo_picture_serve();
  if (argc < 3) return 2;
  char path[4096], text[8192];
  if (argc < 4 || strcmp(argv[3], "--here")) zlo_picture_begin();

  size_t len;
  snprintf(path, sizeof path, "%s/whole.svg", argv[1]);
  uint8_t *svg = file(path, &len);
  Got g = reads(ZLO_PIC_DRAWING, svg, len, 4096);
  if (g.px) {
    snprintf(path, sizeof path, "%s/whole.rgba", argv[2]);
    FILE *f = fopen(path, "wb");
    fwrite(g.px, 1, g.w * g.h * 4, f);
    fclose(f);
  }
  // Drawn twice as large as it says it is: a style sheet's bar, a dash and the gap after it, inside and outside a clip.
  says("a whole drawing", g.came == 0 && g.w == 960 && g.h == 600 && g.own_w == 480000 && g.own_h == 300000 && is(g, 140, 360, 0x2f, 0x6f, 0x5e, 255)
    && is(g, 500, 360, 0xd0, 0x68, 0x3a, 255) && is(g, 84, 439, 0x26, 0x23, 0x1f, 255) && is(g, 96, 441, 0xf6, 0xf1, 0xe7, 255)
    && is(g, 710, 270, 0xf6, 0xf1, 0xe7, 255) && is(g, 0, 0, 0, 0, 0, 0), g);
  g = reads(ZLO_PIC_DRAWING, svg, len, 160);
  says("one made to fit", g.came == 0 && g.w == 160 && g.h == 100, g);
  g = draws(SVG "viewBox='0 0 50 20'><rect width='50' height='20' fill='#102030' fill-opacity='.5'/></svg>");
  says("a view box alone, half see-through", g.came == 0 && g.w == 100 && g.h == 40 && is(g, 50, 20, 0x10, 0x20, 0x30, 128), g);
  g = draws(SVG "><rect width='70' height='30' fill='red'/></svg>");
  says("no size at all", g.came == 0 && g.w == 140 && g.h == 60, g);
  g = draws(SVG "width='1e6' height='10'><rect width='1e6' height='10' fill='red'/></svg>");
  says("a very long one", g.came == 0 && g.w == 4096 && g.h == 1, g);

  // A style sheet reaches the elements it is for: each of these paints the whole square blue.
  static const char *styled[][2] = {
    { "a type and a class", "<style>rect.a{fill:#336699}</style><rect class='b a' width='20' height='20' fill='red'/>" },
    { "two classes over one, wherever they stand", "<style>.a.b{fill:#336699}.a{fill:red}</style><rect class='a b' width='20' height='20'/>" },
    { "an id over a class", "<style>#i{fill:#336699}.a{fill:red}</style><rect id='i' class='a' width='20' height='20'/>" },
    { "a child, one deeper, the next one", "<style>svg g>rect+rect{fill:#336699} g > rect{fill:red} svg g rect{fill:red}</style><g><rect width='1' height='1'/><rect width='20' height='20'/></g>" },
    { "an attribute, a place in the row", "<style>rect[data-k=\"a b\"]:last-child{fill:#336699}rect:nth-child(2){fill:red}</style><rect data-k='a b' width='20' height='20'/>" },
    { "a list, a comment, a rule for print", "<style>/* x{ */circle , rect{fill:#336699}@media print{rect{fill:red}}</style><rect width='20' height='20'/>" },
    { "what is important over the element's own", "<style>rect{fill:#336699!important}</style><rect width='20' height='20' style='fill:red'/>" },
    { "the element's own over the sheet", "<style>rect.a{fill:red}</style><rect class='a' width='20' height='20' style='fill:#336699'/>" },
    { "a rule nobody knows is for nobody", "<style>rect:hover{fill:red}rect::before{fill:red}rect{fill:#336699}</style><rect width='20' height='20'/>" },
    { "what a group is given, its children have", "<style>g.a{fill:#336699}</style><g class='a'><rect width='20' height='20'/></g>" },
  };
  for (size_t i = 0; i < sizeof styled / sizeof *styled; i++) {
    snprintf(text, sizeof text, SVG "width='20' height='20'>%s</svg>", styled[i][1]);
    g = draws(text);
    says(styled[i][0], g.came == 0 && is(g, 20, 20, 0x33, 0x66, 0x99, 255), g);
  }

  // A picture in the picture is drawn when it is inside the file, and no other file or computer is asked.
  snprintf(text, sizeof text, SVG "width='20' height='20'><rect width='20' height='20' fill='#00ff00'/><image width='20' height='20' xlink:href='file://%s/red.png'/>"
           "<image width='20' height='20' href='%s/red.png'/></svg>", argv[2], argv[2]);
  g = draws(text);
  says("another file is not read", g.came == 0 && is(g, 20, 20, 0, 255, 0, 255), g);
  g = draws(SVG "width='20' height='20'><style>rect.a{fill:red}</style><image width='20' height='20' href='data:image/png;base64,"
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNgYPj/HwADAgH/OSkZvgAAAABJRU5ErkJggg=='/></svg>");
  says("one inside the file is", g.came == 0 && is(g, 20, 20, 0, 0, 255, 255), g);
  int at = socket(AF_INET, SOCK_STREAM, 0);
  struct sockaddr_in here = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
  socklen_t n = sizeof here;
  if (bind(at, (struct sockaddr *)&here, n) || listen(at, 4) || getsockname(at, (struct sockaddr *)&here, &n)) return 2;
  pthread_t t;
  pthread_create(&t, NULL, counts, &at);
  int port = ntohs(here.sin_port);
  snprintf(text, sizeof text, SVG "width='20' height='20'><style>@import url('http://127.0.0.1:%d/a.css');</style><rect width='20' height='20' fill='#00ff00'/>"
           "<image width='20' height='20' href='http://127.0.0.1:%d/a.png'/></svg>", port, port);
  g = draws(text);
  usleep(100000);
  says("nor another computer", g.came == 0 && is(g, 20, 20, 0, 255, 0, 255) && came_by == 0, g);
  snprintf(text, sizeof text, "<!DOCTYPE svg [<!ENTITY x SYSTEM 'file:///etc/passwd'>]>" SVG "width='20' height='20'><rect width='20' height='20' fill='#00ff00'/><text>&x;</text></svg>");
  g = draws(text);
  says("nor an entity of another file", g.came == ZLO_PIC_REFUSED || is(g, 20, 20, 0, 255, 0, 255), g);

  // Two short files that stand for gigabytes: entities of entities, and a long rule for many.
  size_t e = (size_t)sprintf(text, "<!DOCTYPE svg [<!ENTITY a 'aaaaaaaaaa'>");
  for (char c = 'b'; c < 'k'; c++) {
    e += (size_t)sprintf(text + e, "<!ENTITY %c '", c);
    for (int i = 0; i < 10; i++) e += (size_t)sprintf(text + e, "&%c;", c - 1);
    e += (size_t)sprintf(text + e, "'>");
  }
  sprintf(text + e, "]>" SVG "width='20' height='20'><style>.a{fill:red}</style><text>&j;</text></svg>");
  g = draws(text);
  says("entities of entities", g.took < 5.0, g);
  char *wide = malloc(1 << 20);
  e = (size_t)sprintf(wide, SVG "width='20' height='20'><style>rect{");
  for (int i = 0; i < 40000; i++) e += (size_t)sprintf(wide + e, "fill:#00ff00;");
  e += (size_t)sprintf(wide + e, "}</style>");
  for (int i = 0; i < 4000; i++) e += (size_t)sprintf(wide + e, "<rect width='20' height='20'/>");
  sprintf(wide + e, "</svg>");
  g = draws(wide);
  says("a long rule for many", g.took < 15.0, g);
  free(wide);
  struct rusage most;
  getrusage(argc < 4 || strcmp(argv[3], "--here") ? RUSAGE_CHILDREN : RUSAGE_SELF, &most);
  // Bytes on macOS, kilobytes on Linux.
  long mb = most.ru_maxrss / (MAC ? 1 << 20 : 1 << 10);
  if (mb > 2000) wrong = 1;
  printf("%s none of them took more than %ld MB\n", mb > 2000 ? "WRONG " : "ok    ", mb);

  // What is no picture.
  g = draws("<svg");
  says("a broken one", g.came == ZLO_PIC_REFUSED, g);
  g = draws("<html><body>404</body></html>");
  says("a page", g.came == ZLO_PIC_REFUSED, g);
  g = draws(SVG "width='0' height='0'/>");
  says("one of no size", g.came == ZLO_PIC_REFUSED, g);

  snprintf(path, sizeof path, "%s/small.avif", argv[1]);
  size_t alen;
  uint8_t *avif = file(path, &alen);
  g = reads(ZLO_PIC_PHOTO, avif, alen, 4096);
  says("an AVIF", g.came == 0 && g.w == 96 && g.h == 64 && is(g, 48, 1, 0xd0, 0x68, 0x3a, 255) && is(g, 48, 62, 0x2f, 0x6f, 0x5e, 255), g);
  g = reads(ZLO_PIC_PHOTO, avif, alen / 2, 4096);
  says("half of one", g.came == ZLO_PIC_REFUSED || g.came == ZLO_PIC_TOO_MUCH, g);
  for (size_t i = 0; i + 8 < alen; i++) if (!memcmp(avif + i, "ispe", 4)) { avif[i + 8] = 0x7f; avif[i + 12] = 0x7f; }
  g = reads(ZLO_PIC_PHOTO, avif, alen, 4096);
  says("one that says it is huge", g.came != 0, g);
  g = reads(ZLO_PIC_PHOTO, "no picture at all, whatever its name is", 39, 4096);
  says("none", g.came == ZLO_PIC_REFUSED || g.came == ZLO_PIC_NO_LIBRARY, g);

  if (argc < 4 || strcmp(argv[3], "--here")) {
    // Small files that ask for much: figures of figures, and clouds upon clouds. Side by side, as ZLO lets two be.
    size_t k = (size_t)sprintf(many, SVG "width='400' height='400'><defs><g id='a0'><rect width='400' height='400' fill='#111' fill-opacity='.1'/></g>");
    for (int i = 1; i < 9; i++) {
      k += (size_t)sprintf(many + k, "<g id='a%d'>", i);
      for (int j = 0; j < 9; j++) k += (size_t)sprintf(many + k, "<use href='#a%d'/>", i - 1);
      k += (size_t)sprintf(many + k, "</g>");
    }
    sprintf(many + k, "</defs><use href='#a8'/></svg>");
    k = (size_t)sprintf(clouds, SVG "width='4000' height='4000'><filter id='f' x='0' y='0' width='1' height='1'>");
    for (int i = 0; i < 300; i++) k += (size_t)sprintf(clouds + k, "<feTurbulence baseFrequency='.9' numOctaves='9'/><feGaussianBlur stdDeviation='900'/>");
    sprintf(clouds + k, "</filter><rect width='4000' height='4000' filter='url(#f)'/></svg>");
    pthread_t a, b;
    pthread_create(&a, NULL, draws_many, NULL);
    pthread_create(&b, NULL, draws_clouds, NULL);
    pthread_join(a, NULL);
    pthread_join(b, NULL);
    says("figures of figures of figures", first_got.came == ZLO_PIC_TOO_MUCH && first_got.took < 22.0, first_got);
    // macOS's drawer makes no clouds, so it is done with them at once.
    says("clouds upon clouds", (MAC || second_got.came != ZLO_PIC_READ) && second_got.took < 22.0, second_got);
    int can = still_can(here);
    if (can) wrong = 1;
    printf("%s the reader connects, writes and starts nothing, and still reads (%d)\n", can ? "WRONG " : "ok    ", can);
  }
#ifdef __linux__
  // The other library, which stands in where the first one is missing.
  avif = file(path, &alen);
  ZloPicture other = { 0 };
  int came = by_avif(avif, alen, &other);
  g = (Got){ .came = came, .w = other.w, .h = other.h, .px = other.rgba };
  says("an AVIF by libavif", came == ZLO_PIC_NO_LIBRARY || (came == 0 && g.w == 96 && g.h == 64 && is(g, 48, 1, 0xd0, 0x68, 0x3a, 255)), g);
#endif
  int left = 0;
  for (int fd = 3; fd < 200; fd++) if (fcntl(fd, F_GETFD) >= 0) left++;
  // In one process macOS's libraries keep files of their own open; in ZLO that process ends with its picture.
  if (left > 1 + 3 && !(MAC && argc > 3)) { printf("WRONG  %d descriptors are left open\n", left); wrong = 1; }
  puts(wrong ? "something is wrong" : "every picture was read or refused as it should be");
  return wrong;
}
