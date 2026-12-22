// The native half of `zlo.tls`: TLS client connections over a socket the caller
// opened, by the system's own library. Certificates are always checked against
// the system's trust store and the name asked for, and nothing older than
// TLS 1.2 is spoken; there is deliberately no way to ask for less.
//
// A connection is a slot in a fixed table plus a generation, packed into 64
// bits, so a stale handle finds nothing. A call takes its slot for as long as it
// runs; closing meanwhile only marks it, and the call frees it on its way out.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

// Answers below zero. `tls.blood` knows the same numbers.
enum {
  WAITED = -1, CLOSED = -2, HANDSHAKE = -3, PROTOCOL = -4, UNKNOWN_CA = -5,
  BAD_CERT = -6, WRONG_NAME = -7, EXPIRED = -8, NO_LIBRARY = -9,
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
static pthread_mutex_t table = PTHREAD_MUTEX_INITIALIZER;

static void say(char *err, size_t cap, const char *what) {
  if (cap) snprintf(err, cap, "%s", what ? what : "unknown error");
}

static int64_t now_ms(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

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

static void backend_free(Conn *c, int say_goodbye);

static void wipe(Conn *c, int say_goodbye) {
  backend_free(c, say_goodbye);
  if (c->fd >= 0) close(c->fd);
  pthread_mutex_lock(&table);
  uint32_t gen = c->gen;
  memset(c, 0, sizeof *c);
  c->gen = gen;
  c->fd = -1;
  pthread_mutex_unlock(&table);
}

static Conn *enter(uint64_t h) {
  uint32_t slot = (uint32_t)h, gen = (uint32_t)(h >> 32);
  if (slot >= SLOTS) return NULL;
  Conn *c = &conns[slot];
  pthread_mutex_lock(&table);
  int ok = c->used && c->gen == gen && !c->busy && !c->closing;
  if (ok) c->busy = 1;
  pthread_mutex_unlock(&table);
  return ok ? c : NULL;
}

static int64_t leave(Conn *c, int64_t answer) {
  pthread_mutex_lock(&table);
  c->busy = 0;
  int gone = c->closing;
  pthread_mutex_unlock(&table);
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
  int flags = fcntl(fd, F_GETFL);
  if (flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0) {
    say(err, cap, strerror(errno));
    return HANDSHAKE;
  }
  Conn *c = NULL;
  uint32_t slot = 0;
  pthread_mutex_lock(&table);
  for (; slot < SLOTS; slot++) {
    if (!conns[slot].used) {
      c = &conns[slot];
      c->used = c->busy = 1;
      c->gen = c->gen == INT32_MAX ? 1 : c->gen + 1;
      break;
    }
  }
  pthread_mutex_unlock(&table);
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
  if (r == WAITED && now_ms() >= c->deadline_ms) { say(err, cap, "TLS handshake timed out"); r = HANDSHAKE; }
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
  pthread_mutex_lock(&table);
  int mine = c->used && c->gen == gen && !c->closing;
  int now = mine && !c->busy;
  if (mine) c->closing = 1;
  pthread_mutex_unlock(&table);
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

#ifndef __APPLE__
// ---------------------------------------------------------------- OpenSSL
#include <dlfcn.h>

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
// ------------------------------------------------------- Secure Transport
#include <Security/SecureTransport.h>
#include <Security/Security.h>
#include <sys/socket.h>

static OSStatus sock_read(SSLConnectionRef at, void *data, size_t *n) {
  int fd = ((const Conn *)at)->fd;
  size_t want = *n, have = 0;
  while (have < want) {
    ssize_t r = read(fd, (char *)data + have, want - have);
    if (r > 0) { have += (size_t)r; continue; }
    *n = have;
    if (r == 0) return errSSLClosedGraceful;
    if (errno == EINTR) continue;
    return errno == EAGAIN ? errSSLWouldBlock : errSSLClosedAbort;
  }
  *n = have;
  return noErr;
}

static OSStatus sock_write(SSLConnectionRef at, const void *data, size_t *n) {
  int fd = ((const Conn *)at)->fd;
  size_t want = *n, sent = 0;
  while (sent < want) {
    ssize_t r = write(fd, (const char *)data + sent, want - sent);
    if (r >= 0) { sent += (size_t)r; continue; }
    *n = sent;
    if (errno == EINTR) continue;
    return errno == EAGAIN ? errSSLWouldBlock : errSSLClosedAbort;
  }
  *n = sent;
  return noErr;
}

static int64_t refuse(OSStatus s, int64_t other, char *err, size_t cap) {
  CFStringRef why = SecCopyErrorMessageString(s, NULL);
  if (!why || !CFStringGetCString(why, err, (CFIndex)cap, kCFStringEncodingUTF8)) say(err, cap, "the secure connection failed");
  if (why) CFRelease(why);
  switch (s) {
    case errSSLClosedGraceful: case errSSLClosedNoNotify: case errSSLClosedAbort: return CLOSED;
    case errSSLUnknownRootCert: case errSSLNoRootCert: return UNKNOWN_CA;
    case errSSLCertExpired: case errSSLCertNotYetValid: return EXPIRED;
    case errSSLHostNameMismatch: return WRONG_NAME;
    case errSSLXCertChainInvalid: case errSSLBadCert: return BAD_CERT;
    default: return other;
  }
}

static int64_t backend_open(Conn *c, char *err, size_t cap) {
  int on = 1;
  setsockopt(c->fd, SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof on);
  SSLContextRef ctx = SSLCreateContext(NULL, kSSLClientSide, kSSLStreamType);
  if (!ctx) { say(err, cap, "Secure Transport could not start"); return HANDSHAKE; }
  OSStatus s = SSLSetIOFuncs(ctx, sock_read, sock_write);
  if (s == noErr) s = SSLSetConnection(ctx, c);
  if (s == noErr) s = SSLSetProtocolVersionMin(ctx, kTLSProtocol12);
  if (s == noErr) s = SSLSetPeerDomainName(ctx, c->name, strlen(c->name));
  if (s != noErr) { CFRelease(ctx); return refuse(s, HANDSHAKE, err, cap); }
  c->tls = ctx;
  return 1;
}

static int64_t backend_handshake(Conn *c, int64_t until, char *err, size_t cap) {
  for (;;) {
    OSStatus s = SSLHandshake(c->tls);
    if (s == noErr) return 1;
    if (s != errSSLWouldBlock) return refuse(s, HANDSHAKE, err, cap);
    if (!wait_for(c->fd, POLLIN, until)) return WAITED;
  }
}

static int64_t backend_read(Conn *c, uint8_t *buf, size_t n, int64_t until, char *err, size_t cap) {
  for (;;) {
    size_t got = 0;
    OSStatus s = SSLRead(c->tls, buf, n, &got);
    if (got > 0) return (int64_t)got;
    if (s == errSSLClosedGraceful) return 0;
    if (s != noErr && s != errSSLWouldBlock) return refuse(s, PROTOCOL, err, cap);
    if (!wait_for(c->fd, POLLIN, until)) return WAITED;
  }
}

// Secure Transport takes the whole piece and keeps what the socket refused, so
// a piece once taken is pushed out here before the call returns.
static int64_t backend_write(Conn *c, const uint8_t *buf, size_t n, int64_t until, char *err, size_t cap) {
  if (n > 16384) n = 16384;
  size_t took = 0;
  OSStatus s = n ? SSLWrite(c->tls, buf, n, &took) : noErr;
  (void)until;
  while (s == errSSLWouldBlock) {
    if (!wait_for(c->fd, POLLOUT, now_ms() + 30000)) { say(err, cap, "the other side takes nothing in"); return CLOSED; }
    size_t none = 0;
    s = SSLWrite(c->tls, NULL, 0, &none);
  }
  return s == noErr ? (int64_t)n : refuse(s, PROTOCOL, err, cap);
}

static void backend_free(Conn *c, int say_goodbye) {
  if (!c->tls) return;
  if (say_goodbye && c->open) SSLClose(c->tls);
  CFRelease(c->tls);
  c->tls = NULL;
}
#endif
