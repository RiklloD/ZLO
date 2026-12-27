// What Linux and macOS do alike: the pipe that wakes the window (Windows: bell_win.c). In C because
// `fcntl` takes a variable list of arguments, which Apple silicon passes differently from named ones:
// called through a plain foreign declaration it would read its flags from the wrong place.
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <unistd.h>

// Opens a pipe whose ends neither block nor reach the programs ZLO starts.
int32_t zlo_wake_pipe(int32_t ends[2]) {
  int p[2];
  if (pipe(p) < 0) return -1;
  for (int i = 0; i < 2; i++) {
    int flags = fcntl(p[i], F_GETFL);
    if (flags < 0 || fcntl(p[i], F_SETFL, flags | O_NONBLOCK) < 0 || fcntl(p[i], F_SETFD, FD_CLOEXEC) < 0) {
      int why = errno;
      close(p[0]);
      close(p[1]);
      errno = why;
      return -1;
    }
  }
  ends[0] = p[0];
  ends[1] = p[1];
  return 0;
}

// By names of ZLO's own, so that Windows, which has no descriptors, can answer them too.
int64_t zlo_pipe_read(int32_t fd, void *buf, uint64_t count) { return (int64_t)read(fd, buf, (size_t)count); }
int64_t zlo_pipe_write(int32_t fd, const void *buf, uint64_t count) { return (int64_t)write(fd, buf, (size_t)count); }
int32_t zlo_pipe_close(int32_t fd) { return close(fd); }
