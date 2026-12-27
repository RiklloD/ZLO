// The native half of `zlo.tls`: TLS client connections over a socket the caller
// opened, by the system's own library. Certificates are always checked against
// the system's trust store and the name asked for, and nothing older than
// TLS 1.2 is spoken; there is deliberately no way to ask for less.
//
// A connection is a slot in a fixed table plus a generation, packed into 64
// bits, so a stale handle finds nothing. A call takes its slot for as long as it
// runs; closing meanwhile only marks it, and the call frees it on its way out.
//
// On Windows the socket stays with `windows.blood`, which carries the bytes: std's sockets there are
// numbers of its own that mean nothing to C. A call then answers NEEDS_IN or NEEDS_OUT where it would
// wait elsewhere.
#define _GNU_SOURCE
#include <errno.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#else
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <time.h>
#include <unistd.h>
#endif

// Answers below zero. `tls.blood` knows the same numbers.
enum {
  WAITED = -1, CLOSED = -2, HANDSHAKE = -3, PROTOCOL = -4, UNKNOWN_CA = -5,
  BAD_CERT = -6, WRONG_NAME = -7, EXPIRED = -8, NO_LIBRARY = -9,
  NEEDS_IN = -10, NEEDS_OUT = -11, // Windows alone
};

enum { SLOTS = 256, NAME_MAX_LEN = 255 };

typedef struct {
  void *tls;
  int fd;
  uint32_t gen;
  uint8_t used, busy, closing, open;
  int64_t deadline_ms;
  char name[NAME_MAX_LEN + 1];
} Conn;

static Conn conns[SLOTS];

#ifdef _WIN32
static SRWLOCK table = SRWLOCK_INIT;
static void lock(void) { AcquireSRWLockExclusive(&table); }
static void unlock(void) { ReleaseSRWLockExclusive(&table); }
static int64_t now_ms(void) { return (int64_t)GetTickCount64(); }
static void hang_up(int fd) { (void)fd; }
static const char *never_wait(int fd) { (void)fd; return NULL; }
#else
static pthread_mutex_t table = PTHREAD_MUTEX_INITIALIZER;
static void lock(void) { pthread_mutex_lock(&table); }
static void unlock(void) { pthread_mutex_unlock(&table); }
static int64_t now_ms(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}
static void hang_up(int fd) { if (fd >= 0) close(fd); }
// Why the socket could not be told to; NULL when it was.
static const char *never_wait(int fd) {
  int flags = fcntl(fd, F_GETFL);
  return flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0 ? strerror(errno) : NULL;
}
#endif

static void say(char *err, size_t cap, const char *what) {
  if (cap) snprintf(err, cap, "%s", what ? what : "unknown error");
}

static void backend_free(Conn *c, int say_goodbye);

static void wipe(Conn *c, int say_goodbye) {
  backend_free(c, say_goodbye);
  hang_up(c->fd);
  lock();
  uint32_t gen = c->gen;
  memset(c, 0, sizeof *c);
  c->gen = gen;
  c->fd = -1;
  unlock();
}

static Conn *enter(uint64_t h) {
  uint32_t slot = (uint32_t)h, gen = (uint32_t)(h >> 32);
  if (slot >= SLOTS) return NULL;
  Conn *c = &conns[slot];
  lock();
  int ok = c->used && c->gen == gen && !c->busy && !c->closing;
  if (ok) c->busy = 1;
  unlock();
  return ok ? c : NULL;
}

static int64_t leave(Conn *c, int64_t answer) {
  lock();
  c->busy = 0;
  int gone = c->closing;
  unlock();
  if (gone) wipe(c, 0);
  return answer;
}

static int64_t backend_open(Conn *c, char *err, size_t cap);
static int64_t backend_handshake(Conn *c, int64_t until, char *err, size_t cap);
static int64_t backend_read(Conn *c, uint8_t *buf, size_t n, int64_t until, char *err, size_t cap);
static int64_t backend_write(Conn *c, const uint8_t *buf, size_t n, int64_t until, char *err, size_t cap);

// Takes over a connected socket. On failure the caller keeps it.
int64_t zlo_tls_open(int32_t fd, const uint8_t *name, size_t name_len, uint64_t timeout_ms, char *err, size_t cap) {
  if (name_len > 2 && name[0] == '[' && name[name_len - 1] == ']') { name++; name_len -= 2; }
  if (name_len == 0 || name_len > NAME_MAX_LEN || memchr(name, 0, name_len)) {
    say(err, cap, "the server's name is not one a certificate can carry");
    return HANDSHAKE;
  }
  const char *stubborn = never_wait(fd);
  if (stubborn) { say(err, cap, stubborn); return HANDSHAKE; }
  Conn *c = NULL;
  uint32_t slot = 0;
  lock();
  for (; slot < SLOTS; slot++) {
    if (!conns[slot].used) {
      c = &conns[slot];
      c->used = c->busy = 1;
      c->gen = c->gen == INT32_MAX ? 1 : c->gen + 1;
      break;
    }
  }
  unlock();
  if (!c) { say(err, cap, "too many secure connections are open"); return HANDSHAKE; }
  c->fd = fd;
  memcpy(c->name, name, name_len);
  c->name[name_len] = 0;
  c->deadline_ms = now_ms() + (timeout_ms == 0 || timeout_ms > 600000 ? 30000 : (int64_t)timeout_ms);
  int64_t r = backend_open(c, err, cap);
  if (r < 0) { c->fd = -1; wipe(c, 0); return r; }
  return leave(c, (int64_t)((uint64_t)c->gen << 32 | slot));
}

static int64_t until_of(int64_t wait_ms) { return wait_ms < 0 ? -1 : now_ms() + wait_ms; }

// 1 once the connection is made and the certificate accepted.
int64_t zlo_tls_handshake(uint64_t h, int64_t wait_ms, char *err, size_t cap) {
  Conn *c = enter(h);
  if (!c) { say(err, cap, "the secure connection is closed"); return CLOSED; }
  if (c->open) return leave(c, 1);
  int64_t until = until_of(wait_ms);
  if (until < 0 || until > c->deadline_ms) until = c->deadline_ms;
  int64_t r = backend_handshake(c, until, err, cap);
  if (r == 1) c->open = 1;
  if ((r == WAITED || r == NEEDS_IN || r == NEEDS_OUT) && now_ms() >= c->deadline_ms) { say(err, cap, "TLS handshake timed out"); r = HANDSHAKE; }
  return leave(c, r);
}

// Bytes read, or 0 when the other side said goodbye.
int64_t zlo_tls_read(uint64_t h, uint8_t *buf, size_t n, int64_t wait_ms, char *err, size_t cap) {
  Conn *c = enter(h);
  if (!c) { say(err, cap, "the secure connection is closed"); return CLOSED; }
  if (!c->open) { say(err, cap, "TLS handshake not completed"); return leave(c, PROTOCOL); }
  return leave(c, n == 0 ? 0 : backend_read(c, buf, n, until_of(wait_ms), err, cap));
}

// Bytes taken. What was taken is on its way: nothing waits in a buffer here.
int64_t zlo_tls_write(uint64_t h, const uint8_t *buf, size_t n, int64_t wait_ms, char *err, size_t cap) {
  Conn *c = enter(h);
  if (!c) { say(err, cap, "the secure connection is closed"); return CLOSED; }
  if (!c->open) { say(err, cap, "TLS handshake not completed"); return leave(c, PROTOCOL); }
  return leave(c, backend_write(c, buf, n, until_of(wait_ms), err, cap));
}

// The name the certificate was checked against.
int64_t zlo_tls_name(uint64_t h, char *out, size_t cap) {
  Conn *c = enter(h);
  if (!c) return CLOSED;
  int64_t r = CLOSED;
  size_t len = strlen(c->name);
  if (c->open && len <= cap) { memcpy(out, c->name, len); r = (int64_t)len; }
  return leave(c, r);
}

static void finish(uint64_t h, int keep_socket) {
  uint32_t slot = (uint32_t)h, gen = (uint32_t)(h >> 32);
  if (slot >= SLOTS) return;
  Conn *c = &conns[slot];
  lock();
  int mine = c->used && c->gen == gen && !c->closing;
  int now = mine && !c->busy;
  if (mine) c->closing = 1;
  unlock();
  if (!now) return;
  if (keep_socket) {
    backend_free(c, 0);
    c->fd = -1;
  }
  wipe(c, 1);
}

// Ends a connection and closes its socket.
void zlo_tls_close(uint64_t h) { finish(h, 0); }

// Forgets a connection that was never made; the socket stays the caller's.
void zlo_tls_release(uint64_t h) { finish(h, 1); }

#if defined(_WIN32)
#include "tls_win.h"
#elif !defined(__APPLE__)
// ---------------------------------------------------------------- OpenSSL
#include <dlfcn.h>
#include <poll.h>

// Waits for `events` on the socket until `until` (ms, below zero: for good).
// 1 when there is something to do, 0 when the time is up.
static int wait_for(int fd, short events, int64_t until) {
  for (;;) {
    int ms = -1;
    if (until >= 0) {
      int64_t left = until - now_ms();
      ms = left <= 0 ? 0 : left > INT_MAX ? INT_MAX : (int)left;
    }
    struct pollfd p = {.fd = fd, .events = events};
    int n = poll(&p, 1, ms);
    if (n > 0) return 1; // errors and hang-ups show in the next read or write
    if (n == 0) return 0;
    if (errno != EINTR) return 1;
  }
}

// The few calls used, by their documented C signatures. They are the same in
// OpenSSL 3 and 4.
static struct {
  void *(*TLS_client_method)(void);
  void *(*SSL_CTX_new)(const void *);
  void (*SSL_CTX_free)(void *);
  long (*SSL_CTX_ctrl)(void *, int, long, void *);
  uint64_t (*SSL_CTX_set_options)(void *, uint64_t);
  int (*SSL_CTX_set_default_verify_paths)(void *);
  void (*SSL_CTX_set_verify)(void *, int, void *);
  int (*SSL_CTX_set_alpn_protos)(void *, const unsigned char *, unsigned);
  void *(*SSL_new)(void *);
  void (*SSL_free)(void *);
  int (*SSL_set_fd)(void *, int);
  long (*SSL_ctrl)(void *, int, long, void *);
  int (*SSL_set1_host)(void *, const char *);
  void (*SSL_set_hostflags)(void *, unsigned);
  void *(*SSL_get0_param)(void *);
  void (*SSL_set_connect_state)(void *);
  int (*SSL_do_handshake)(void *);
  int (*SSL_read_ex)(void *, void *, size_t, size_t *);
  int (*SSL_write_ex)(void *, const void *, size_t, size_t *);
  int (*SSL_get_error)(const void *, int);
  long (*SSL_get_verify_result)(const void *);
  int (*SSL_shutdown)(void *);
  void (*ERR_clear_error)(void);
  unsigned long (*ERR_get_error)(void);
  const char *(*ERR_reason_error_string)(unsigned long);
  const char *(*X509_verify_cert_error_string)(long);
  int (*X509_VERIFY_PARAM_set1_ip_asc)(void *, const char *);
} o;

static void *context;
static const char *no_context;

static int load_from(void *ssl, void *crypto) {
#define GET(lib, f) \
  if (!(*(void **)&o.f = dlsym(lib, #f))) return 0
  GET(ssl, TLS_client_method); GET(ssl, SSL_CTX_new); GET(ssl, SSL_CTX_free);
  GET(ssl, SSL_CTX_ctrl); GET(ssl, SSL_CTX_set_options);
  GET(ssl, SSL_CTX_set_default_verify_paths); GET(ssl, SSL_CTX_set_verify);
  GET(ssl, SSL_CTX_set_alpn_protos); GET(ssl, SSL_new); GET(ssl, SSL_free);
  GET(ssl, SSL_set_fd); GET(ssl, SSL_ctrl); GET(ssl, SSL_set1_host);
  GET(ssl, SSL_set_hostflags); GET(ssl, SSL_get0_param);
  GET(ssl, SSL_set_connect_state); GET(ssl, SSL_do_handshake);
  GET(ssl, SSL_read_ex); GET(ssl, SSL_write_ex); GET(ssl, SSL_get_error);
  GET(ssl, SSL_get_verify_result); GET(ssl, SSL_shutdown);
  GET(crypto, ERR_clear_error); GET(crypto, ERR_get_error);
  GET(crypto, ERR_reason_error_string); GET(crypto, X509_verify_cert_error_string);
  GET(crypto, X509_VERIFY_PARAM_set1_ip_asc);
#undef GET
  return 1;
}

static void start(void) {
  static const char *names[][2] = {
      {"libssl.so.4", "libcrypto.so.4"}, {"libssl.so.3", "libcrypto.so.3"}};
  int found = 0;
  for (int i = 0; i < 2 && !found; i++) {
    void *crypto = dlopen(names[i][1], RTLD_NOW | RTLD_LOCAL);
    void *ssl = crypto ? dlopen(names[i][0], RTLD_NOW | RTLD_LOCAL) : NULL;
    found = ssl && load_from(ssl, crypto);
  }
  if (!found) { no_context = "OpenSSL 3 or newer (libssl) is not installed"; return; }
  void *ctx = o.SSL_CTX_new(o.TLS_client_method());
  if (!ctx) { no_context = "OpenSSL could not start"; return; }
  enum { SET_MIN_PROTO = 123, SET_MODE = 33, TLS1_2 = 0x0303, PARTIAL_WRITE = 1, MOVING_BUFFER = 2, VERIFY_PEER = 1 };
  static const unsigned char http11[] = "\x08http/1.1";
  int ok = o.SSL_CTX_ctrl(ctx, SET_MIN_PROTO, TLS1_2, NULL) == 1 &&
           o.SSL_CTX_set_default_verify_paths(ctx) == 1 &&
           o.SSL_CTX_set_alpn_protos(ctx, http11, sizeof http11 - 1) == 0;
  if (!ok) { o.SSL_CTX_free(ctx); no_context = "OpenSSL could not be set up"; return; }
  o.SSL_CTX_ctrl(ctx, SET_MODE, PARTIAL_WRITE | MOVING_BUFFER, NULL);
  o.SSL_CTX_set_options(ctx, UINT64_C(1) << 30); // no renegotiation
  o.SSL_CTX_set_verify(ctx, VERIFY_PEER, NULL);
  context = ctx;
}

// OpenSSL writes with `write`, which raises SIGPIPE on a connection that is
// gone. It is held back for this thread and taken off again, so neither the
// process nor the programs it starts see a changed signal.
typedef struct { sigset_t before; int was_pending; } Quiet;

static Quiet hush(void) {
  Quiet q;
  sigset_t pipe, pending;
  sigemptyset(&pipe);
  sigaddset(&pipe, SIGPIPE);
  sigpending(&pending);
  q.was_pending = sigismember(&pending, SIGPIPE) == 1;
  pthread_sigmask(SIG_BLOCK, &pipe, &q.before);
  return q;
}

static void unhush(Quiet q) {
  int keep = errno;
  if (!q.was_pending) {
    sigset_t pipe;
    struct timespec none = {0};
    sigemptyset(&pipe);
    sigaddset(&pipe, SIGPIPE);
    while (sigtimedwait(&pipe, NULL, &none) < 0 && errno == EINTR) {}
  }
  pthread_sigmask(SIG_SETMASK, &q.before, NULL);
  errno = keep;
}

static int64_t certificate_fault(long code) {
  switch (code) {
    case 9: case 10: return EXPIRED;                             // not yet valid, expired
    case 2: case 18: case 19: case 20: case 21: return UNKNOWN_CA; // no issuer, self-signed
    case 62: case 64: return WRONG_NAME;                         // host name, address
    default: return BAD_CERT;
  }
}

// What stopped a call: 1 to try again, else an answer below zero.
static int64_t judge(Conn *c, int ret, int sys, int64_t until, int64_t other, char *err, size_t cap) {
  enum { E_SSL = 1, WANT_READ = 2, WANT_WRITE = 3, E_SYSCALL = 5, ZERO_RETURN = 6 };
  int kind = o.SSL_get_error(c->tls, ret);
  if (kind == WANT_READ || kind == WANT_WRITE)
    return wait_for(c->fd, kind == WANT_READ ? POLLIN : POLLOUT, until) ? 1 : WAITED;
  if (kind == ZERO_RETURN) { say(err, cap, "the other side closed the connection"); return CLOSED; }
  long verdict = o.SSL_get_verify_result(c->tls);
  if (!c->open && verdict != 0) {
    say(err, cap, o.X509_verify_cert_error_string(verdict));
    return certificate_fault(verdict);
  }
  unsigned long e = o.ERR_get_error();
  if (e) {
    const char *why = o.ERR_reason_error_string(e);
    say(err, cap, why);
    // SSL_R_UNEXPECTED_EOF_WHILE_READING: cut off without a goodbye.
    return (e & 0x7FFFFF) == 294 ? CLOSED : other;
  }
  if (kind == E_SYSCALL && sys) say(err, cap, strerror(sys));
  else say(err, cap, "the connection was cut off");
  return CLOSED;
}

static pthread_once_t started = PTHREAD_ONCE_INIT;

static int64_t backend_open(Conn *c, char *err, size_t cap) {
  pthread_once(&started, start);
  if (!context) { say(err, cap, no_context); return NO_LIBRARY; }
  o.ERR_clear_error();
  void *ssl = o.SSL_new(context);
  if (!ssl) { say(err, cap, "OpenSSL could not start a connection"); return HANDSHAKE; }
  enum { SET_HOSTNAME = 55, HOST_NAME = 0, NO_PARTIAL_WILDCARDS = 4 };
  int named;
  if (o.X509_VERIFY_PARAM_set1_ip_asc(o.SSL_get0_param(ssl), c->name) == 1) {
    named = 1; // an address: checked as one, and never sent as a server name
  } else {
    o.ERR_clear_error();
    o.SSL_set_hostflags(ssl, NO_PARTIAL_WILDCARDS);
    named = o.SSL_set1_host(ssl, c->name) == 1 &&
            o.SSL_ctrl(ssl, SET_HOSTNAME, HOST_NAME, c->name) == 1;
  }
  if (!named || o.SSL_set_fd(ssl, c->fd) != 1) {
    o.SSL_free(ssl);
    say(err, cap, "the server's name is not one a certificate can carry");
    return HANDSHAKE;
  }
  o.SSL_set_connect_state(ssl);
  c->tls = ssl;
  return 1;
}

static int64_t backend_handshake(Conn *c, int64_t until, char *err, size_t cap) {
  for (;;) {
    o.ERR_clear_error();
    Quiet q = hush();
    errno = 0;
    int ret = o.SSL_do_handshake(c->tls), sys = errno;
    unhush(q);
    if (ret == 1) {
      // VERIFY_PEER has already refused a bad certificate; this is the belt to those braces.
      long verdict = o.SSL_get_verify_result(c->tls);
      if (verdict == 0) return 1;
      say(err, cap, o.X509_verify_cert_error_string(verdict));
      return certificate_fault(verdict);
    }
    int64_t r = judge(c, ret, sys, until, HANDSHAKE, err, cap);
    if (r < 0) return r;
  }
}

static int64_t backend_read(Conn *c, uint8_t *buf, size_t n, int64_t until, char *err, size_t cap) {
  for (;;) {
    size_t got = 0;
    o.ERR_clear_error();
    Quiet q = hush(); // a read may have to write: a key update, an alert
    errno = 0;
    int ret = o.SSL_read_ex(c->tls, buf, n, &got), sys = errno;
    unhush(q);
    if (ret == 1) return (int64_t)got;
    if (o.SSL_get_error(c->tls, ret) == 6) return 0;
    int64_t r = judge(c, ret, sys, until, PROTOCOL, err, cap);
    if (r < 0) return r;
  }
}

static int64_t backend_write(Conn *c, const uint8_t *buf, size_t n, int64_t until, char *err, size_t cap) {
  if (n == 0) return 0;
  for (;;) {
    size_t took = 0;
    o.ERR_clear_error();
    Quiet q = hush();
    errno = 0;
    int ret = o.SSL_write_ex(c->tls, buf, n, &took), sys = errno;
    unhush(q);
    if (ret == 1) return (int64_t)took;
    int64_t r = judge(c, ret, sys, until, PROTOCOL, err, cap);
    if (r < 0) return r;
  }
}

static void backend_free(Conn *c, int say_goodbye) {
  if (!c->tls) return;
  if (say_goodbye && c->open) {
    o.ERR_clear_error();
    Quiet q = hush();
    o.SSL_shutdown(c->tls); // one close-notify, not waited for
    unhush(q);
  }
  o.SSL_free(c->tls);
  c->tls = NULL;
}

#else
// ------------------------------------------------------ Network.framework
// Not Secure Transport: that one ends at TLS 1.2, so a server that speaks only
// 1.3 turns it away, and it is deprecated. Network.framework is where the
// system's TLS lives now, but it takes over no open socket. So the caller's says
// where to connect, is hung up, and the system connects there itself.
//
// One thing it does not tell: whether the other side said goodbye or was cut off.
// Both read as the end. An HTTP answer that names its length or comes in chunks,
// as every answer of a gateway does, is seen to be cut short all the same.
#include <Network/Network.h>
#include <Security/Security.h>
#include <stdlib.h>
#include <sys/socket.h>

// What the framework's queue and the callers share. It lives until the last
// block that can still touch it has run.
typedef struct {
  pthread_mutex_t mu;
  pthread_cond_t news;
  int refs;
  nw_connection_t conn;
  dispatch_queue_t queue;
  int ready, trusted, ended, receiving, sending;
  int64_t fault; // the first thing that went wrong, and its words
  char why[160];
  dispatch_data_t in; // what came and was not read yet, from `in_at` on
  const uint8_t *in_bytes;
  size_t in_len, in_at;
} Wire;

// More authorities to trust: none, in the app and everywhere else. Only the
// command-line probe links a function of this name of its own (`probe/anchor.c`),
// so `dev/tls-check` can use a throwaway authority without touching the system's.
__attribute__((weak)) CFArrayRef zlo_tls_test_anchors(void) { return NULL; }

static void wire_drop(Wire *w) {
  pthread_mutex_lock(&w->mu);
  int left = --w->refs;
  pthread_mutex_unlock(&w->mu);
  if (left) return;
  if (w->in) dispatch_release(w->in);
  nw_release(w->conn);
  dispatch_release(w->queue);
  pthread_cond_destroy(&w->news);
  pthread_mutex_destroy(&w->mu);
  free(w);
}

// With the lock held. Only the first fault is kept: the rest follow from it.
static void blame(Wire *w, int64_t fault, const char *why) {
  if (!w->fault) { w->fault = fault; say(w->why, sizeof w->why, why); }
  pthread_cond_broadcast(&w->news);
}

static void blame_error(Wire *w, nw_error_t e) {
  int code = nw_error_get_error_code(e);
  int64_t other = w->ready ? PROTOCOL : HANDSHAKE;
  if (nw_error_get_error_domain(e) == nw_error_domain_posix) {
    int gone = code == ECONNRESET || code == EPIPE || code == ENOTCONN || code == ECONNABORTED || code == ECANCELED;
    blame(w, gone && w->ready ? CLOSED : other, strerror(code));
    return;
  }
  char why[160] = "";
  CFStringRef words = nw_error_get_error_domain(e) == nw_error_domain_tls ? SecCopyErrorMessageString(code, NULL) : NULL;
  if (!words || !CFStringGetCString(words, why, sizeof why, kCFStringEncodingUTF8) || !why[0])
    snprintf(why, sizeof why, "the secure connection failed (%d)", code);
  if (words) CFRelease(words);
  switch (code) {
    case errSSLClosedGraceful: case errSSLClosedNoNotify: case errSSLClosedAbort: blame(w, w->ready ? CLOSED : other, why); break;
    case errSSLPeerProtocolVersion: blame(w, other, "the other side does not speak TLS 1.2 or newer (protocol version)"); break;
    default: blame(w, other, why);
  }
}

// With the lock held: 0 when `until` came first.
static int wire_wait(Wire *w, int64_t until) {
  if (until < 0) return pthread_cond_wait(&w->news, &w->mu), 1;
  int64_t left = until - now_ms();
  if (left <= 0) return 0;
  struct timespec t = {.tv_sec = left / 1000, .tv_nsec = left % 1000 * 1000000};
  pthread_cond_timedwait_relative_np(&w->news, &w->mu, &t);
  return 1;
}

static int64_t told(Wire *w, char *err, size_t cap) { say(err, cap, w->why); return w->fault; }

// The whole of the certificate's check: the chain against the system's trust
// store, its dates and uses, and the name asked for. Runs on the connection's queue.
static bool trusted(Wire *w, SecTrustRef trust, CFStringRef name) {
  int64_t fault = BAD_CERT;
  char why[160] = "the certificate could not be checked";
  SecPolicyRef policy = SecPolicyCreateSSL(true, name);
  bool ok = trust && policy && SecTrustSetPolicies(trust, policy) == errSecSuccess;
  CFArrayRef more = ok ? zlo_tls_test_anchors() : NULL;
  if (more) ok = SecTrustSetAnchorCertificates(trust, more) == errSecSuccess && SecTrustSetAnchorCertificatesOnly(trust, false) == errSecSuccess;
  CFErrorRef e = NULL;
  if (ok) ok = SecTrustEvaluateWithError(trust, &e);
  if (!ok && e) {
    switch (CFErrorGetCode(e)) {
      case errSecCertificateNotValidYet: case errSecCertificateExpired: fault = EXPIRED; break;
      case errSecNotTrusted: case errSecCreateChainFailed: fault = UNKNOWN_CA; break;
      case errSecHostNameMismatch: fault = WRONG_NAME; break;
      default: break;
    }
    CFStringRef words = CFErrorCopyDescription(e);
    if (words) { CFStringGetCString(words, why, sizeof why, kCFStringEncodingUTF8); CFRelease(words); }
  }
  if (e) CFRelease(e);
  if (more) CFRelease(more);
  if (policy) CFRelease(policy);
  pthread_mutex_lock(&w->mu);
  if (ok) w->trusted = 1; else blame(w, fault, why);
  pthread_mutex_unlock(&w->mu);
  return ok;
}

static int64_t backend_open(Conn *c, char *err, size_t cap) {
  struct sockaddr_storage at;
  socklen_t at_len = sizeof at;
  if (getpeername(c->fd, (struct sockaddr *)&at, &at_len) < 0) { say(err, cap, strerror(errno)); return HANDSHAKE; }
  // Hung up at once: a server that takes one connection after the other would
  // wait on this one for good. The descriptor itself stays the caller's to close.
  shutdown(c->fd, SHUT_RDWR);
  CFStringRef name = CFStringCreateWithCString(NULL, c->name, kCFStringEncodingUTF8);
  Wire *w = name ? calloc(1, sizeof *w) : NULL;
  if (!w) {
    if (name) CFRelease(name);
    say(err, cap, "the server's name is not one a certificate can carry");
    return HANDSHAKE;
  }
  pthread_mutex_init(&w->mu, NULL);
  pthread_cond_init(&w->news, NULL);
  w->refs = 2; // the slot's, and the state handler's until the connection is cancelled
  w->queue = dispatch_queue_create("zlo.tls", dispatch_queue_attr_make_with_qos_class(DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INITIATED, 0));
  const char *host = c->name;
  nw_parameters_t how = nw_parameters_create_secure_tcp(^(nw_protocol_options_t options) {
    sec_protocol_options_t tls = nw_tls_copy_sec_protocol_options(options);
    sec_protocol_options_set_min_tls_protocol_version(tls, tls_protocol_version_TLSv12);
    sec_protocol_options_set_tls_server_name(tls, host);
    sec_protocol_options_add_tls_application_protocol(tls, "http/1.1");
    // Every connection shows its certificate anew; none leans on an earlier one's.
    sec_protocol_options_set_tls_resumption_enabled(tls, false);
    sec_protocol_options_set_tls_tickets_enabled(tls, false);
    sec_protocol_options_set_tls_renegotiation_enabled(tls, false);
    sec_protocol_options_set_verify_block(tls, ^(sec_protocol_metadata_t about, sec_trust_t given, sec_protocol_verify_complete_t done) {
      (void)about;
      SecTrustRef trust = sec_trust_copy_ref(given);
      bool ok = trusted(w, trust, name);
      if (trust) CFRelease(trust);
      done(ok);
    }, w->queue);
    sec_release(tls);
  }, ^(nw_protocol_options_t options) { nw_tcp_options_set_no_delay(options, true); });
  nw_parameters_set_prefer_no_proxy(how, true); // the caller's socket went there directly too
  nw_endpoint_t there = nw_endpoint_create_address((struct sockaddr *)&at);
  w->conn = nw_connection_create(there, how);
  nw_release(there);
  nw_release(how);
  nw_connection_set_queue(w->conn, w->queue);
  nw_connection_set_state_changed_handler(w->conn, ^(nw_connection_state_t state, nw_error_t e) {
    pthread_mutex_lock(&w->mu);
    if (state == nw_connection_state_ready) {
      // `trusted` has refused a bad certificate already; this is the belt to those braces.
      if (w->trusted) w->ready = 1; else blame(w, BAD_CERT, "the certificate was not checked");
      pthread_cond_broadcast(&w->news);
    } else if (e) { // failed, or waiting for a better day: either way not now
      blame_error(w, e);
    }
    pthread_mutex_unlock(&w->mu);
    if (state == nw_connection_state_cancelled) { CFRelease(name); wire_drop(w); }
  });
  c->tls = w;
  nw_connection_start(w->conn);
  return 1;
}

static int64_t backend_handshake(Conn *c, int64_t until, char *err, size_t cap) {
  Wire *w = c->tls;
  pthread_mutex_lock(&w->mu);
  int64_t r = 1;
  while (!w->ready && !w->fault) if (!wire_wait(w, until)) break;
  if (w->fault) r = told(w, err, cap);
  else if (!w->ready) r = WAITED;
  pthread_mutex_unlock(&w->mu);
  if (r == 1) { close(c->fd); c->fd = -1; }
  return r;
}

// One request for more is out at a time, so at most a piece waits here unread.
static void ask_for_more(Wire *w) {
  if (w->receiving) return;
  w->receiving = 1;
  w->refs++;
  nw_connection_receive(w->conn, 1, 65536, ^(dispatch_data_t data, nw_content_context_t context, bool complete, nw_error_t e) {
    pthread_mutex_lock(&w->mu);
    w->receiving = 0;
    if (data && dispatch_data_get_size(data)) {
      const void *bytes;
      w->in = dispatch_data_create_map(data, &bytes, &w->in_len);
      w->in_bytes = bytes;
      w->in_at = 0;
    }
    if (e) blame_error(w, e);
    else if (complete && (!context || nw_content_context_get_is_final(context))) w->ended = 1;
    pthread_cond_broadcast(&w->news);
    pthread_mutex_unlock(&w->mu);
    wire_drop(w);
  });
}

static int64_t backend_read(Conn *c, uint8_t *buf, size_t n, int64_t until, char *err, size_t cap) {
  Wire *w = c->tls;
  int64_t r = WAITED;
  pthread_mutex_lock(&w->mu);
  for (;;) {
    if (w->in) {
      size_t left = w->in_len - w->in_at, take = left < n ? left : n;
      memcpy(buf, w->in_bytes + w->in_at, take);
      w->in_at += take;
      if (take == left) { dispatch_release(w->in); w->in = NULL; }
      r = (int64_t)take;
      break;
    }
    if (w->fault) { r = told(w, err, cap); break; }
    if (w->ended) { r = 0; break; }
    ask_for_more(w);
    if (!wire_wait(w, until)) break;
  }
  pthread_mutex_unlock(&w->mu);
  return r;
}

// One piece is under way at a time; the next waits until the system took it.
static int64_t backend_write(Conn *c, const uint8_t *buf, size_t n, int64_t until, char *err, size_t cap) {
  Wire *w = c->tls;
  int64_t r = 0;
  if (n > 65536) n = 65536;
  pthread_mutex_lock(&w->mu);
  while (w->sending && !w->fault) if (!wire_wait(w, until)) break;
  if (w->fault) r = told(w, err, cap);
  else if (w->sending) r = WAITED;
  else if (n) {
    w->sending = 1;
    w->refs++;
    r = (int64_t)n;
  }
  pthread_mutex_unlock(&w->mu);
  if (r <= 0) return r;
  dispatch_data_t data = dispatch_data_create(buf, n, NULL, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
  nw_connection_send(w->conn, data, NW_CONNECTION_DEFAULT_MESSAGE_CONTEXT, true, ^(nw_error_t e) {
    pthread_mutex_lock(&w->mu);
    w->sending = 0;
    if (e) blame_error(w, e);
    pthread_cond_broadcast(&w->news);
    pthread_mutex_unlock(&w->mu);
    wire_drop(w);
  });
  dispatch_release(data);
  return r;
}

static void backend_free(Conn *c, int say_goodbye) {
  Wire *w = c->tls;
  if (!w) return;
  c->tls = NULL;
  if (say_goodbye && c->open)
    nw_connection_send(w->conn, NULL, NW_CONNECTION_FINAL_MESSAGE_CONTEXT, true, ^(nw_error_t e) { (void)e; });
  nw_connection_cancel(w->conn);
  wire_drop(w);
}
#endif
