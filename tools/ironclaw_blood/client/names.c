// How many names a file has, for `file_index.blood`: `std.sys.Stat` leaves that out.
#include <stddef.h>
#include <stdint.h>
#include <string.h>

// 0 when there is nothing at `path`. A link is asked about itself, not about what it leads to.
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdlib.h>
int64_t zlo_names_of(const uint8_t *path, size_t len) {
  if (len == 0 || len > 32000 || memchr(path, 0, len) != NULL) return 0;
  int n = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, (const char *)path, (int)len, NULL, 0);
  wchar_t *at = n > 0 ? malloc(((size_t)n + 1) * sizeof *at) : NULL;
  if (!at) return 0;
  MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, (const char *)path, (int)len, at, n);
  at[n] = 0;
  HANDLE h = CreateFileW(at, FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, NULL, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, NULL);
  free(at);
  if (h == INVALID_HANDLE_VALUE) return 0;
  BY_HANDLE_FILE_INFORMATION st;
  int64_t names = GetFileInformationByHandle(h, &st) ? (int64_t)st.nNumberOfLinks : 0;
  CloseHandle(h);
  return names;
}
#else
#include <limits.h>
#include <sys/stat.h>
int64_t zlo_names_of(const uint8_t *path, size_t len) {
  char at[PATH_MAX];
  struct stat st;
  if (len >= sizeof at || memchr(path, 0, len) != NULL) return 0;
  memcpy(at, path, len);
  at[len] = 0;
  return lstat(at, &st) == 0 ? (int64_t)st.st_nlink : 0;
}
#endif
