// What only Windows has (`Win` in win.blood says what each call is for), and what its files share:
// Windows keeps text in UTF-16, ZLO in UTF-8, and a path here has `/` between its folders, which every
// call below but a few takes as well as `\`.
#pragma once
#define WIN32_LEAN_AND_MEAN
#define COBJMACROS
#define UNICODE
#define _UNICODE
#define _CRT_SECURE_NO_WARNINGS
#include <windows.h>
#include <objbase.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

int32_t zlo_pipe_close(int32_t fd);

// `n` bytes of UTF-8 as a string of its own; NULL where they are none or hold a zero. Freed by the caller.
static inline wchar_t *zlo_wide(const uint8_t *s, size_t n) {
  if (n > 0x3fffffff || (n && memchr(s, 0, n))) return NULL;
  int w = n ? MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, (const char *)s, (int)n, NULL, 0) : 0;
  if (n && w <= 0) return NULL;
  wchar_t *out = malloc(((size_t)w + 1) * sizeof *out);
  if (!out) return NULL;
  if (w) MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, (const char *)s, (int)n, out, w);
  out[w] = 0;
  return out;
}

// The same for a path that goes to a part of Windows which knows `\` alone.
static inline wchar_t *zlo_wide_path(const uint8_t *s, size_t n) {
  wchar_t *out = zlo_wide(s, n);
  for (wchar_t *c = out; c && *c; c++) if (*c == L'/') *c = L'\\';
  return out;
}

// `s` as UTF-8 into `out`: how many bytes, or -1 where they do not fit.
static inline int64_t zlo_narrow(const wchar_t *s, uint8_t *out, size_t cap) {
  int len = (int)wcslen(s);
  if (!len) return 0;
  int n = WideCharToMultiByte(CP_UTF8, 0, s, len, NULL, 0, NULL, NULL);
  if (n <= 0 || (size_t)n > cap) return -1;
  return WideCharToMultiByte(CP_UTF8, 0, s, len, (char *)out, n, NULL, NULL);
}
