// A picture somebody else made is read by a second, short-lived process of this very program: `zlo --picture`. The
// libraries that know SVG and AV1 are large, some are written in C, and a small file can ask them for hours of work
// or all of the memory. There such a file costs that process and nothing else: it has a bounded time and a bounded
// memory, may not open a connection, start a program or write a file, and is ended when its time is up.
//
// Over the one socket between the two go a request and its bytes, then an answer and its pixels.
#define _GNU_SOURCE
#include "pictures.h"
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#ifdef __APPLE__
#include <mach-o/dyld.h>
#endif

#ifndef MSG_NOSIGNAL
#define MSG_NOSIGNAL 0
#endif

extern char **environ;

// Longer than any picture worth showing takes, even on a slow and busy computer.
#define WALL_MS 20000
#define CPU_S 10
// What it may take beyond what the program has when it starts.
#define ROOM (1536ull << 20)
// The most bytes of a file: what the Rune app takes.
#define MOST_BYTES (32ull << 20)

typedef struct { uint32_t magic, kind, most, len; } Ask;
typedef struct { uint32_t magic, came, w, h; float own_w, own_h; } Answer;
#define MAGIC 0x5a50494bu

static bool can_ask;
// Two at a time: a page full of pictures is not to take the whole computer.
static pthread_mutex_t few = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t freed = PTHREAD_COND_INITIALIZER;
static int busy;

static int64_t now_ms(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int read_here(uint32_t kind, const uint8_t *data, size_t len, uint32_t most, ZloPicture *out) {
  memset(out, 0, sizeof *out);
  if (len == 0 || len > MOST_BYTES) return ZLO_PIC_REFUSED;
  int came = kind == ZLO_PIC_DRAWING ? zlo_picture_draw(data, len, most, out) : zlo_picture_photo(data, len, out);
  if (came == ZLO_PIC_READ && (!out->rgba || !out->w || !out->h || out->w > ZLO_PIC_SIDE || out->h > ZLO_PIC_SIDE
                               || (uint64_t)out->w * out->h > ZLO_PIC_PIXELS)) came = ZLO_PIC_REFUSED;
  if (came != ZLO_PIC_READ) { free(out->rgba); out->rgba = NULL; }
  return came;
}

// ── the process that reads ───────────────────────────────────────────────

static bool whole(int fd, void *at, size_t len, bool out) {
  uint8_t *p = at;
  while (len) {
    ssize_t n = out ? write(fd, p, len) : read(fd, p, len);
    if (n < 0 && errno == EINTR) continue;
    if (n <= 0) return false;
    p += n;
    len -= (size_t)n;
  }
  return true;
}

static void bound(void) {
  struct rlimit cpu = { CPU_S, CPU_S }, none = { 0, 0 };
  setrlimit(RLIMIT_CPU, &cpu);
  setrlimit(RLIMIT_CORE, &none);
#ifdef __linux__
  // What is mapped already counts too: the program itself, and what its language keeps in reserve.
  unsigned long long pages = 0;
  char said[64] = "";
  int fd = open("/proc/self/statm", O_RDONLY | O_CLOEXEC);
  if (fd >= 0) {
    ssize_t n = read(fd, said, sizeof said - 1);
    if (n > 0) pages = strtoull(said, NULL, 10);
    close(fd);
  }
  rlim_t most = (rlim_t)(pages * (unsigned long long)sysconf(_SC_PAGESIZE) + ROOM);
  struct rlimit room = { most, most };
  setrlimit(RLIMIT_AS, &room);
#endif
}

// `zlo --picture`: reads one request from its standard input, answers on it, and ends.
uint64_t zlo_picture_serve(void) {
  bound();
  Ask ask;
  if (!whole(0, &ask, sizeof ask, false) || ask.magic != MAGIC || !ask.len || ask.len > MOST_BYTES) _exit(2);
  uint8_t *data = malloc(ask.len);
  if (!data || !whole(0, data, ask.len, false)) _exit(2);
  zlo_picture_shed();
  ZloPicture got;
  Answer a = { .magic = MAGIC, .came = (uint32_t)read_here(ask.kind, data, ask.len, ask.most, &got) };
  a.w = got.w; a.h = got.h; a.own_w = got.own_w; a.own_h = got.own_h;
  bool ok = whole(0, &a, sizeof a, true) && (a.came != ZLO_PIC_READ || whole(0, got.rgba, (size_t)got.w * got.h * 4u, true));
  _exit(ok ? 0 : 2);
}

// ── the process that asks ────────────────────────────────────────────────

static bool own_path(char *path, size_t cap) {
#ifdef __APPLE__
  uint32_t n = (uint32_t)cap;
  return _NSGetExecutablePath(path, &n) == 0;
#else
  // The very program that runs, also when an update has put another in its place.
  (void)cap;
  strcpy(path, "/proc/self/exe");
  return true;
#endif
}

// Sends or takes `len` bytes until `until`.
static bool pass(int fd, uint8_t *at, size_t len, bool out, int64_t until) {
  while (len) {
    int64_t left = until - now_ms();
    if (left <= 0) return false;
    struct pollfd p = { .fd = fd, .events = out ? POLLOUT : POLLIN };
    int r = poll(&p, 1, (int)left);
    if (r < 0 && errno == EINTR) continue;
    if (r <= 0) return false;
    ssize_t n = out ? send(fd, at, len, MSG_NOSIGNAL) : recv(fd, at, len, 0);
    if (n < 0 && (errno == EINTR || errno == EAGAIN)) continue;
    if (n <= 0) return false;
    at += n;
    len -= (size_t)n;
  }
  return true;
}

static pid_t start(int child_end) {
  char path[4096];
  if (!own_path(path, sizeof path)) return -1;
  char *argv[] = { (char *)"zlo", (char *)"--picture", NULL };
  posix_spawn_file_actions_t files;
  posix_spawnattr_t attr;
  posix_spawn_file_actions_init(&files);
  posix_spawnattr_init(&attr);
  posix_spawn_file_actions_adddup2(&files, child_end, 0);
  posix_spawn_file_actions_addopen(&files, 1, "/dev/null", O_WRONLY, 0);
  posix_spawn_file_actions_addopen(&files, 2, "/dev/null", O_WRONLY, 0);
  sigset_t none, usual;
  sigemptyset(&none);
  sigfillset(&usual);
  posix_spawnattr_setsigmask(&attr, &none);
  posix_spawnattr_setsigdefault(&attr, &usual);
  short flags = POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETSIGDEF;
#ifdef __APPLE__
  flags |= POSIX_SPAWN_CLOEXEC_DEFAULT;
#elif defined(__GLIBC__) && (__GLIBC__ > 2 || (__GLIBC__ == 2 && __GLIBC_MINOR__ >= 34))
  posix_spawn_file_actions_addclosefrom_np(&files, 3);
#endif
  posix_spawnattr_setflags(&attr, flags);
  pid_t pid = -1;
  if (posix_spawn(&pid, path, &files, &attr, argv, environ) != 0) pid = -1;
  posix_spawnattr_destroy(&attr);
  posix_spawn_file_actions_destroy(&files);
  return pid;
}

static int read_apart(uint32_t kind, const uint8_t *data, size_t len, uint32_t most, ZloPicture *out) {
  memset(out, 0, sizeof *out);
  if (len == 0 || len > MOST_BYTES) return ZLO_PIC_REFUSED;
  int ends[2];
#ifdef SOCK_CLOEXEC
  if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, ends) != 0) return ZLO_PIC_NO_LIBRARY;
#else
  if (socketpair(AF_UNIX, SOCK_STREAM, 0, ends) != 0) return ZLO_PIC_NO_LIBRARY;
  for (int i = 0; i < 2; i++) fcntl(ends[i], F_SETFD, FD_CLOEXEC);
#endif
#ifdef SO_NOSIGPIPE
  setsockopt(ends[0], SOL_SOCKET, SO_NOSIGPIPE, &(int){ 1 }, sizeof(int));
#endif
  fcntl(ends[0], F_SETFL, O_NONBLOCK);
  pid_t pid = start(ends[1]);
  close(ends[1]);
  if (pid <= 0) { close(ends[0]); return ZLO_PIC_NO_LIBRARY; }
  // Whatever ends it before it answered (its time, its memory, a mistake in a library) is the file's doing.
  int came = ZLO_PIC_TOO_MUCH;
  int64_t until = now_ms() + WALL_MS;
  Ask ask = { MAGIC, kind, most, (uint32_t)len };
  Answer a;
  if (pass(ends[0], (uint8_t *)&ask, sizeof ask, true, until) && pass(ends[0], (uint8_t *)data, len, true, until)
      && pass(ends[0], (uint8_t *)&a, sizeof a, false, until) && a.magic == MAGIC) {
    came = a.came <= ZLO_PIC_TOO_MUCH ? (int)a.came : ZLO_PIC_REFUSED;
    if (came == ZLO_PIC_READ) {
      // Nothing it says is taken on trust.
      bool sound = a.w && a.h && a.w <= ZLO_PIC_SIDE && a.h <= ZLO_PIC_SIDE && (uint64_t)a.w * a.h <= ZLO_PIC_PIXELS;
      size_t n = sound ? (size_t)a.w * a.h * 4u : 0;
      out->rgba = sound ? malloc(n) : NULL;
      if (out->rgba && pass(ends[0], out->rgba, n, false, until)) {
        out->w = a.w; out->h = a.h; out->own_w = a.own_w; out->own_h = a.own_h;
      } else {
        free(out->rgba);
        memset(out, 0, sizeof *out);
        came = ZLO_PIC_TOO_MUCH;
      }
    }
  }
  close(ends[0]);
  // One that answered has ended or is about to; the others are ended.
  kill(pid, SIGKILL);
  while (waitpid(pid, NULL, 0) < 0 && errno == EINTR) {}
  return came;
}

// ── what `pictures.blood` calls ──────────────────────────────────────────

// This program answers `--picture` (said once, at the start). A test does not, and reads in its own process.
uint64_t zlo_picture_begin(void) { can_ask = true; return 1; }

// Reads one; `size` becomes its pixels across and down and its own size in thousandths of a point. Answers what came
// of it, and in `held` the picture, for `zlo_picture_take`.
int64_t zlo_picture_read(uint64_t kind, uint64_t most, const uint8_t *data, uint64_t len, uint64_t *size, uint64_t size_len) {
  if (size_len < 5 || (kind != ZLO_PIC_DRAWING && kind != ZLO_PIC_PHOTO) || !most || most > ZLO_PIC_SIDE) return ZLO_PIC_REFUSED;
  ZloPicture p;
  int came;
  if (can_ask) {
    pthread_mutex_lock(&few);
    while (busy >= 2) pthread_cond_wait(&freed, &few);
    busy++;
    pthread_mutex_unlock(&few);
    came = read_apart((uint32_t)kind, data, (size_t)len, (uint32_t)most, &p);
    pthread_mutex_lock(&few);
    busy--;
    pthread_cond_signal(&freed);
    pthread_mutex_unlock(&few);
  } else {
    came = read_here((uint32_t)kind, data, (size_t)len, (uint32_t)most, &p);
  }
  if (came != ZLO_PIC_READ) return came;
  size[0] = p.w;
  size[1] = p.h;
  size[2] = p.own_w > 0 && p.own_w < 1e6f ? (uint64_t)(p.own_w * 1000.0f) : 0;
  size[3] = p.own_h > 0 && p.own_h < 1e6f ? (uint64_t)(p.own_h * 1000.0f) : 0;
  size[4] = (uint64_t)(uintptr_t)p.rgba;
  return ZLO_PIC_READ;
}

// Copies the pixels of a picture that was read and lets it go. Once for each.
uint64_t zlo_picture_take(uint64_t held, uint8_t *to, uint64_t len) {
  uint8_t *from = (uint8_t *)(uintptr_t)held;
  if (!from) return 0;
  memcpy(to, from, (size_t)len);
  free(from);
  return len;
}
