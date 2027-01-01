// The Windows half of tls_shim.c, which includes it: TLS 1.2 and 1.3 by Schannel. It only turns bytes into
// other bytes; `windows.blood` has the socket and carries them (`zlo_tls_feed`, `zlo_tls_pending`).
#pragma once
#define SECURITY_WIN32
#define SCHANNEL_USE_BLACKLISTS
#include <winternl.h>
#include <security.h>
#include <schannel.h>
#include <wincrypt.h>
#include <stddef.h>
#include <stdbool.h>
#include <stdlib.h>

#ifndef SP_PROT_TLS1_3_CLIENT
#define SP_PROT_TLS1_3_CLIENT 0x00002000
#endif

// More authorities to trust: none, in the app and everywhere else. Only the command-line probe links a
// function of this name of its own (`probe/anchor.c`), so `dev/tls-check` can use a throwaway authority
// without touching the computer's.
__attribute__((weak)) HCERTSTORE zlo_tls_test_anchors(void) { return NULL; }

typedef struct { uint8_t *at; size_t from, len, cap; } Bytes;

typedef struct {
  CtxtHandle ctx;
  bool begun;     // `ctx` is one
  bool done;      // the handshake, and the certificate was accepted
  bool after;     // a message of the handshake's kind came in between, as TLS 1.3 sends them
  bool wants;     // what is in `in` is no whole record yet
  bool bare;      // the other side asked for a certificate of ours, and was told that there is none
  bool ended;     // it said goodbye
  bool cut;       // it went without
  Bytes in;       // from the other side, as it came
  Bytes out;      // for the other side
  Bytes plain;    // read and not yet handed on
  size_t took;    // how much of the caller's data `out` stands for; told once it has all gone
  SecPkgContext_StreamSizes sizes;
  wchar_t name[NAME_MAX_LEN + 1];
} Wire;

// Nobody sends so much without a whole record or handshake message in it.
enum { MOST = 1 << 20, ASKED = ISC_REQ_SEQUENCE_DETECT | ISC_REQ_REPLAY_DETECT | ISC_REQ_CONFIDENTIALITY | ISC_REQ_EXTENDED_ERROR | ISC_REQ_ALLOCATE_MEMORY | ISC_REQ_STREAM | ISC_REQ_MANUAL_CRED_VALIDATION | ISC_REQ_USE_SUPPLIED_CREDS };

static CredHandle credentials;
static const char *no_credentials;
static INIT_ONCE started = INIT_ONCE_STATIC_INIT;

// In the person's language, without the line break Windows ends it with.
static void say_code(char *err, size_t cap, DWORD code) {
  wchar_t w[256];
  DWORD n = FormatMessageW(FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS, NULL, code, 0, w, 256, NULL);
  while (n && (w[n - 1] == L'\n' || w[n - 1] == L'\r' || w[n - 1] == L' ')) n--;
  char s[512];
  int k = n ? WideCharToMultiByte(CP_UTF8, 0, w, (int)n, s, (int)sizeof s - 1, NULL, NULL) : 0;
  if (k > 0) {
    s[k] = 0;
    // Cut between two characters.
    if ((size_t)k >= cap && cap) { size_t at = cap - 1; while (at && ((uint8_t)s[at] & 0xc0) == 0x80) at--; s[at] = 0; }
    say(err, cap, s);
  } else if (cap) snprintf(err, cap, "error 0x%08lx", (unsigned long)code);
}

static bool put(Bytes *b, const void *data, size_t n) {
  if (b->from && b->len + n + b->from > b->cap) { memmove(b->at, b->at + b->from, b->len); b->from = 0; }
  if (b->from + b->len + n > b->cap) {
    size_t cap = b->len + n < 32768 ? 32768 : (b->len + n) * 2;
    uint8_t *more = realloc(b->at, cap);
    if (!more) return false;
    b->at = more;
    b->cap = cap;
  }
  if (n) memcpy(b->at + b->from + b->len, data, n);
  b->len += n;
  return true;
}
static void drop(Bytes *b, size_t n) {
  if (n >= b->len) { b->from = b->len = 0; return; }
  b->from += n;
  b->len -= n;
}

static BOOL CALLBACK start(PINIT_ONCE once, PVOID none, PVOID *out) {
  (void)once; (void)none; (void)out;
  TLS_PARAMETERS how = {.grbitDisabledProtocols = (DWORD)~(SP_PROT_TLS1_2_CLIENT | SP_PROT_TLS1_3_CLIENT)};
  // Windows does not judge the certificate here: `judge_certificate` does, always and before the last
  // word of the handshake goes out, as only so it can say what is wrong with one.
  DWORD flags = SCH_CRED_MANUAL_CRED_VALIDATION | SCH_CRED_NO_DEFAULT_CREDS | SCH_USE_STRONG_CRYPTO | SCH_CRED_NO_SERVERNAME_CHECK;
  SCH_CREDENTIALS now = {.dwVersion = SCH_CREDENTIALS_VERSION, .dwFlags = flags, .cTlsParameters = 1, .pTlsParameters = &how};
  SECURITY_STATUS s = AcquireCredentialsHandleW(NULL, (LPWSTR)UNISP_NAME_W, SECPKG_CRED_OUTBOUND, NULL, &now, NULL, NULL, &credentials, NULL);
  if (s != SEC_E_OK) {
    // A Windows 10 from before 2018 knows only this form, and no TLS 1.3.
    SCHANNEL_CRED old = {.dwVersion = SCHANNEL_CRED_VERSION, .dwFlags = flags, .grbitEnabledProtocols = SP_PROT_TLS1_2_CLIENT};
    s = AcquireCredentialsHandleW(NULL, (LPWSTR)UNISP_NAME_W, SECPKG_CRED_OUTBOUND, NULL, &old, NULL, NULL, &credentials, NULL);
  }
  if (s != SEC_E_OK) no_credentials = "Windows' own TLS (Schannel) could not start";
  return TRUE;
}

static int64_t backend_open(Conn *c, char *err, size_t cap) {
  InitOnceExecuteOnce(&started, start, NULL, NULL);
  if (no_credentials) { say(err, cap, no_credentials); return NO_LIBRARY; }
  Wire *w = calloc(1, sizeof *w);
  if (!w || !MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, c->name, -1, w->name, NAME_MAX_LEN + 1)) {
    free(w);
    say(err, cap, "the server's name is not one a certificate can carry");
    return HANDSHAKE;
  }
  c->tls = w;
  return 1;
}

static int64_t certificate_fault(DWORD code) {
  switch (code) {
    case (DWORD)CERT_E_EXPIRED: case (DWORD)CERT_E_VALIDITYPERIODNESTING: return EXPIRED;
    case (DWORD)CERT_E_UNTRUSTEDROOT: case (DWORD)CERT_E_CHAINING: case (DWORD)CERT_E_UNTRUSTEDCA: case (DWORD)CERT_E_UNTRUSTEDTESTROOT: return UNKNOWN_CA;
    case (DWORD)CERT_E_CN_NO_MATCH: return WRONG_NAME;
    default: return BAD_CERT;
  }
}

// Builds the chain up to a root of `engine`'s, NULL for the computer's and the person's own, and holds it
// against the rules for a server of this name: 0, or what is wrong.
static DWORD verdict(Wire *w, PCCERT_CONTEXT cert, HCERTCHAINENGINE engine) {
  LPSTR server[] = {(LPSTR)szOID_PKIX_KP_SERVER_AUTH};
  CERT_CHAIN_PARA para = {.cbSize = sizeof para, .RequestedUsage = {.dwType = USAGE_MATCH_TYPE_OR, .Usage = {.cUsageIdentifier = 1, .rgpszUsageIdentifier = server}}};
  PCCERT_CHAIN_CONTEXT chain = NULL;
  if (!CertGetCertificateChain(engine, cert, NULL, cert->hCertStore, &para, 0, NULL, &chain)) {
    DWORD e = GetLastError();
    return e ? e : (DWORD)CERT_E_CHAINING;
  }
  SSL_EXTRA_CERT_CHAIN_POLICY_PARA https = {.cbSize = sizeof https, .dwAuthType = AUTHTYPE_SERVER, .fdwChecks = 0, .pwszServerName = w->name};
  CERT_CHAIN_POLICY_PARA policy = {.cbSize = sizeof policy, .pvExtraPolicyPara = &https};
  CERT_CHAIN_POLICY_STATUS status = {.cbSize = sizeof status};
  DWORD e = CertVerifyCertificateChainPolicy(CERT_CHAIN_POLICY_SSL, chain, &policy, &status) ? status.dwError : GetLastError();
  if (!e && chain->TrustStatus.dwErrorStatus & ~(DWORD)(CERT_TRUST_REVOCATION_STATUS_UNKNOWN | CERT_TRUST_IS_OFFLINE_REVOCATION)) e = (DWORD)CERT_E_CHAINING;
  CertFreeCertificateChain(chain);
  return e;
}

static int64_t judge_certificate(Wire *w, char *err, size_t cap) {
  PCCERT_CONTEXT cert = NULL;
  SECURITY_STATUS s = QueryContextAttributesW(&w->ctx, SECPKG_ATTR_REMOTE_CERT_CONTEXT, &cert);
  if (s != SEC_E_OK || !cert) { say(err, cap, "the other side showed no certificate"); return BAD_CERT; }
  DWORD e = verdict(w, cert, NULL);
  HCERTSTORE more = e && certificate_fault(e) == UNKNOWN_CA ? zlo_tls_test_anchors() : NULL;
  if (more) {
    // As Windows 7 had it: Wine knows no longer one, and nothing after it is used.
    CERT_CHAIN_ENGINE_CONFIG own = {.cbSize = offsetof(CERT_CHAIN_ENGINE_CONFIG, dwExclusiveFlags), .hExclusiveRoot = more};
    HCERTCHAINENGINE engine = NULL;
    if (CertCreateCertificateChainEngine(&own, &engine)) { e = verdict(w, cert, engine); CertFreeCertificateChainEngine(engine); }
    CertCloseStore(more, 0);
  }
  CertFreeCertificateContext(cert);
  if (!e) return 1;
  say_code(err, cap, e);
  return certificate_fault(e);
}

// One step of the handshake with what has come: 1 made, 0 again, else an answer.
static int64_t step(Wire *w, char *err, size_t cap) {
  // The one protocol ZLO speaks over it: HTTP/1.1.
  struct { ULONG lists, kind; USHORT len; uint8_t names[9]; } alpn = {.kind = SecApplicationProtocolNegotiationExt_ALPN, .len = 9, .names = "\x08http/1.1"};
  alpn.lists = (ULONG)(offsetof(__typeof__(alpn), names) + 9 - sizeof alpn.lists);
  SecBuffer first = {(ULONG)(offsetof(__typeof__(alpn), names) + 9), SECBUFFER_APPLICATION_PROTOCOLS, &alpn};
  SecBuffer in[2] = {{(ULONG)w->in.len, SECBUFFER_TOKEN, w->in.at + w->in.from}, {0, SECBUFFER_EMPTY, NULL}};
  SecBuffer out[2] = {{0, SECBUFFER_TOKEN, NULL}, {0, SECBUFFER_ALERT, NULL}};
  SecBufferDesc give = w->begun ? (SecBufferDesc){SECBUFFER_VERSION, 2, in} : (SecBufferDesc){SECBUFFER_VERSION, 1, &first};
  SecBufferDesc take = {SECBUFFER_VERSION, 2, out};
  ULONG got = 0;
  SECURITY_STATUS s = InitializeSecurityContextW(&credentials, w->begun ? &w->ctx : NULL, w->name, ASKED, 0, 0, &give, 0, w->begun ? NULL : &w->ctx, &take, &got, NULL);
  if (!w->begun && (s == SEC_I_CONTINUE_NEEDED || s == SEC_E_OK)) { w->begun = true; in[1].BufferType = SECBUFFER_EMPTY; w->in.len = 0; }
  else if (s != SEC_E_INCOMPLETE_MESSAGE && s != SEC_I_INCOMPLETE_CREDENTIALS && !FAILED(s)) {
    size_t left = in[1].BufferType == SECBUFFER_EXTRA ? in[1].cbBuffer : 0;
    drop(&w->in, w->in.len - (left < w->in.len ? left : w->in.len));
  }
  bool kept = true;
  for (int i = 0; i < 2; i++) {
    // An alert goes out as well, so that the other side knows why.
    if (out[i].pvBuffer) { if (out[i].cbBuffer) kept = put(&w->out, out[i].pvBuffer, out[i].cbBuffer) && kept; FreeContextBuffer(out[i].pvBuffer); }
  }
  if (!kept) { say(err, cap, "out of memory"); return HANDSHAKE; }
  switch (s) {
    case SEC_E_OK: return 1;
    case SEC_I_CONTINUE_NEEDED: w->wants = w->in.len == 0; return 0;
    case SEC_E_INCOMPLETE_MESSAGE: w->wants = true; return 0;
    case SEC_I_INCOMPLETE_CREDENTIALS:
      // Asked for a certificate of ours. The same again tells it that there is none.
      if (!w->bare) { w->bare = true; return 0; }
      say(err, cap, "the server wants a certificate from this computer");
      return HANDSHAKE;
    case SEC_E_UNSUPPORTED_FUNCTION: say(err, cap, "the other side does not speak TLS 1.2 or newer (protocol version)"); return HANDSHAKE;
    default: say_code(err, cap, (DWORD)s); return HANDSHAKE;
  }
}

static int64_t cut_off(char *err, size_t cap) { say(err, cap, "the connection was cut off"); return CLOSED; }

// The other side has shown all it has to: whether ZLO talks to it.
static int64_t accept(Wire *w, char *err, size_t cap) {
  SecPkgContext_ConnectionInfo about = {0};
  if (QueryContextAttributesW(&w->ctx, SECPKG_ATTR_CONNECTION_INFO, &about) != SEC_E_OK || !(about.dwProtocol & (SP_PROT_TLS1_2_CLIENT | SP_PROT_TLS1_3_CLIENT))) {
    say(err, cap, "the other side does not speak TLS 1.2 or newer (protocol version)");
    return HANDSHAKE;
  }
  int64_t r = judge_certificate(w, err, cap);
  if (r != 1) return r;
  if (QueryContextAttributesW(&w->ctx, SECPKG_ATTR_STREAM_SIZES, &w->sizes) != SEC_E_OK) { say(err, cap, "Schannel did not say how large a record is"); return HANDSHAKE; }
  return 1;
}

static int64_t backend_handshake(Conn *c, int64_t until, char *err, size_t cap) {
  (void)until;
  Wire *w = c->tls;
  for (;;) {
    if (w->out.len) return NEEDS_OUT;
    if (w->done) return 1;
    if (w->begun && w->wants) return w->cut ? cut_off(err, cap) : NEEDS_IN;
    int64_t r = step(w, err, cap);
    if (r == 1) r = accept(w, err, cap);
    if (r < 0) return r;
    if (r == 1) { w->done = true; w->wants = false; }
  }
}

// Whether the connection speaks TLS 1.3, where a message of the handshake's kind may come at any time. In
// 1.2 that is a renegotiation, which ZLO takes part in on no system.
static bool is_newest(Wire *w) {
  SecPkgContext_ConnectionInfo about = {0};
  return QueryContextAttributesW(&w->ctx, SECPKG_ATTR_CONNECTION_INFO, &about) == SEC_E_OK && (about.dwProtocol & SP_PROT_TLS1_3_CLIENT);
}

static int64_t backend_read(Conn *c, uint8_t *buf, size_t n, int64_t until, char *err, size_t cap) {
  (void)until;
  Wire *w = c->tls;
  for (;;) {
    if (w->plain.len) {
      size_t take = w->plain.len < n ? w->plain.len : n;
      memcpy(buf, w->plain.at + w->plain.from, take);
      drop(&w->plain, take);
      return (int64_t)take;
    }
    if (w->ended) return 0;
    if (w->after) {
      if (w->in.len && !w->wants) {
        int64_t r = step(w, err, cap);
        if (r < 0) return r == HANDSHAKE ? PROTOCOL : r;
        if (r == 1) w->after = w->wants = false;
        continue;
      }
      if (w->out.len) return NEEDS_OUT;
      return w->cut ? cut_off(err, cap) : NEEDS_IN;
    }
    // Its answer to such a message goes out as soon as may be, and holds no reading up.
    if (w->out.len && !w->took) return NEEDS_OUT;
    if (!w->in.len || w->wants) return w->cut ? cut_off(err, cap) : NEEDS_IN;
    SecBuffer part[4] = {{(ULONG)w->in.len, SECBUFFER_DATA, w->in.at + w->in.from}, {0, SECBUFFER_EMPTY, NULL}, {0, SECBUFFER_EMPTY, NULL}, {0, SECBUFFER_EMPTY, NULL}};
    SecBufferDesc all = {SECBUFFER_VERSION, 4, part};
    SECURITY_STATUS s = DecryptMessage(&w->ctx, &all, 0, NULL);
    if (s == SEC_E_INCOMPLETE_MESSAGE) { w->wants = true; continue; }
    size_t left = 0;
    for (int i = 0; i < 4; i++) {
      if (part[i].BufferType == SECBUFFER_EXTRA) left = part[i].cbBuffer;
      if (part[i].BufferType == SECBUFFER_DATA && part[i].cbBuffer && (s == SEC_E_OK || s == SEC_I_RENEGOTIATE) && !put(&w->plain, part[i].pvBuffer, part[i].cbBuffer)) { say(err, cap, "out of memory"); return PROTOCOL; }
    }
    if (s == SEC_E_OK || s == SEC_I_RENEGOTIATE || s == SEC_I_CONTEXT_EXPIRED) drop(&w->in, w->in.len - (left < w->in.len ? left : w->in.len));
    if (s == SEC_E_OK) continue;
    if (s == SEC_I_CONTEXT_EXPIRED) { w->ended = true; continue; }
    if (s == SEC_I_RENEGOTIATE && is_newest(w)) { w->after = true; continue; }
    if (s == SEC_I_RENEGOTIATE) { say(err, cap, "the other side wants to begin anew, which ZLO refuses"); return PROTOCOL; }
    say_code(err, cap, (DWORD)s);
    return PROTOCOL;
  }
}

static int64_t backend_write(Conn *c, const uint8_t *buf, size_t n, int64_t until, char *err, size_t cap) {
  (void)until;
  Wire *w = c->tls;
  if (w->out.len) return w->cut ? cut_off(err, cap) : NEEDS_OUT;
  if (w->cut) { w->took = 0; return cut_off(err, cap); }
  // The same data as before: it has all gone by now.
  if (w->took) { size_t took = w->took; w->took = 0; return (int64_t)(took < n ? took : n); }
  if (w->ended) { say(err, cap, "the other side closed the connection"); return CLOSED; }
  if (n > w->sizes.cbMaximumMessage) n = w->sizes.cbMaximumMessage;
  size_t whole = w->sizes.cbHeader + n + w->sizes.cbTrailer;
  uint8_t *rec = malloc(whole);
  if (!rec) { say(err, cap, "out of memory"); return PROTOCOL; }
  memcpy(rec + w->sizes.cbHeader, buf, n);
  SecBuffer part[4] = {{w->sizes.cbHeader, SECBUFFER_STREAM_HEADER, rec}, {(ULONG)n, SECBUFFER_DATA, rec + w->sizes.cbHeader}, {w->sizes.cbTrailer, SECBUFFER_STREAM_TRAILER, rec + w->sizes.cbHeader + n}, {0, SECBUFFER_EMPTY, NULL}};
  SecBufferDesc all = {SECBUFFER_VERSION, 4, part};
  SECURITY_STATUS s = EncryptMessage(&w->ctx, 0, &all, 0);
  bool kept = s == SEC_E_OK && put(&w->out, rec, part[0].cbBuffer + part[1].cbBuffer + part[2].cbBuffer);
  SecureZeroMemory(rec, whole);
  free(rec);
  if (!kept) { say_code(err, cap, s == SEC_E_OK ? ERROR_OUTOFMEMORY : (DWORD)s); return PROTOCOL; }
  w->took = n;
  return NEEDS_OUT;
}

static void backend_free(Conn *c, int say_goodbye) {
  (void)say_goodbye; // `zlo_tls_bye` did
  Wire *w = c->tls;
  if (!w) return;
  if (w->begun) DeleteSecurityContext(&w->ctx);
  if (w->plain.at) SecureZeroMemory(w->plain.at, w->plain.cap);
  free(w->in.at);
  free(w->out.at);
  free(w->plain.at);
  free(w);
  c->tls = NULL;
}

// --- what `windows.blood` carries ---

// The socket `zlo_tls_open` was given.
int64_t zlo_tls_socket(uint64_t h) {
  Conn *c = enter(h);
  if (!c) return CLOSED;
  return leave(c, c->fd);
}

// What came from the other side; nothing at all means that it is gone.
int64_t zlo_tls_feed(uint64_t h, const uint8_t *data, size_t n) {
  Conn *c = enter(h);
  if (!c) return CLOSED;
  Wire *w = c->tls;
  if (n == 0) w->cut = true;
  else if (w->in.len + n > MOST || !put(&w->in, data, n)) return leave(c, PROTOCOL);
  w->wants = false;
  if (n == 0) w->wants = true;
  return leave(c, 0);
}

// What is to go to the other side, as much as `out` holds; it stays until `zlo_tls_sent`.
int64_t zlo_tls_pending(uint64_t h, uint8_t *out, size_t cap) {
  Conn *c = enter(h);
  if (!c) return CLOSED;
  Wire *w = c->tls;
  size_t n = w->out.len < cap ? w->out.len : cap;
  if (n) memcpy(out, w->out.at + w->out.from, n);
  return leave(c, (int64_t)n);
}

int64_t zlo_tls_sent(uint64_t h, uint64_t n) {
  Conn *c = enter(h);
  if (!c) return CLOSED;
  drop(&((Wire *)c->tls)->out, (size_t)n);
  return leave(c, 0);
}

// Puts the goodbye behind what still waits to go out.
int64_t zlo_tls_bye(uint64_t h) {
  Conn *c = enter(h);
  if (!c) return CLOSED;
  Wire *w = c->tls;
  if (c->open && w->begun && !w->cut) {
    DWORD what = SCHANNEL_SHUTDOWN;
    SecBuffer in = {sizeof what, SECBUFFER_TOKEN, &what}, out = {0, SECBUFFER_TOKEN, NULL};
    SecBufferDesc give = {SECBUFFER_VERSION, 1, &in}, take = {SECBUFFER_VERSION, 1, &out};
    ULONG got = 0;
    if (ApplyControlToken(&w->ctx, &give) == SEC_E_OK) {
      InitializeSecurityContextW(&credentials, &w->ctx, NULL, ASKED, 0, 0, NULL, 0, NULL, &take, &got, NULL);
      if (out.pvBuffer) { (void)put(&w->out, out.pvBuffer, out.cbBuffer); FreeContextBuffer(out.pvBuffer); }
    }
  }
  return leave(c, 0);
}
