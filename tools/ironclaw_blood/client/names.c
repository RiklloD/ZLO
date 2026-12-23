// How many names a file has, for `file_index.blood`: `std.sys.Stat` leaves that out.
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <sys/stat.h>

// 0 when there is nothing at `path`. A link is asked about itself, not about what it leads to.
int64_t zlo_names_of(const uint8_t *path, size_t len) {
  char at[PATH_MAX];
  struct stat st;
  if (len >= sizeof at || memchr(path, 0, len) != NULL) return 0;
  memcpy(at, path, len);
  at[len] = 0;
  return lstat(at, &st) == 0 ? (int64_t)st.st_nlink : 0;
}
