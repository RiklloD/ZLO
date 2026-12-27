// What wakes the window on Windows. There is no pipe there a window can wait on; there are events. Each
// bell is one, with the bytes that were written beside it, and both of its ends are handles of that event:
// a handle fits in 32 bits, so it goes where a descriptor goes elsewhere (`Pipe` in host.blood). The event
// stands for as long as something is left to read, as a pipe stays readable.
//
// Also what else is waited on here: a process that ends (`exit_watch` in wait.blood).
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <errno.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// As much as a pipe holds before it refuses more.
enum { ROOM = 65536 };

typedef struct Bell {
  struct Bell *next;
  HANDLE rx, tx; // NULL once closed
  uint32_t from, count;
  uint8_t bytes[ROOM];
} Bell;

static SRWLOCK lock = SRWLOCK_INIT;
static Bell *bells;

static HANDLE handle_of(int32_t fd) { return (HANDLE)(intptr_t)fd; }

static Bell *find(HANDLE h, int writing) {
  for (Bell *b = bells; b; b = b->next) if (h && (writing ? b->tx : b->rx) == h) return b;
  return NULL;
}

int32_t zlo_wake_pipe(int32_t ends[2]) {
  Bell *b = calloc(1, sizeof *b);
  if (!b) { errno = ENOMEM; return -1; }
  HANDLE self = GetCurrentProcess();
  b->rx = CreateEventW(NULL, TRUE, FALSE, NULL);
  if (!b->rx || !DuplicateHandle(self, b->rx, self, &b->tx, 0, FALSE, DUPLICATE_SAME_ACCESS)) {
    if (b->rx) CloseHandle(b->rx);
    free(b);
    errno = EMFILE;
    return -1;
  }
  AcquireSRWLockExclusive(&lock);
  b->next = bells;
  bells = b;
  ReleaseSRWLockExclusive(&lock);
  ends[0] = (int32_t)(intptr_t)b->rx;
  ends[1] = (int32_t)(intptr_t)b->tx;
  return 0;
}

int64_t zlo_pipe_read(int32_t fd, void *into, uint64_t count) {
  uint8_t *out = into;
  AcquireSRWLockExclusive(&lock);
  Bell *b = find(handle_of(fd), 0);
  int64_t n = -1;
  if (!b) errno = EBADF;
  else if (b->count == 0) {
    // Rung without a byte (`speech/queue.c`): nothing to read, and heard.
    if (b->tx) { ResetEvent(b->rx); errno = EAGAIN; } else n = 0;
  } else {
    n = 0;
    while (b->count > 0 && (uint64_t)n < count) {
      out[n++] = b->bytes[b->from];
      b->from = (b->from + 1) % ROOM;
      b->count--;
    }
    // One whose other end is gone stays readable, as a pipe does at its end.
    if (b->count == 0 && b->tx) ResetEvent(b->rx);
  }
  ReleaseSRWLockExclusive(&lock);
  return n;
}

int64_t zlo_pipe_write(int32_t fd, const void *from, uint64_t count) {
  const uint8_t *in = from;
  AcquireSRWLockExclusive(&lock);
  Bell *b = find(handle_of(fd), 1);
  int64_t n = -1;
  if (!b) errno = EBADF;
  else if (!b->rx) errno = EPIPE;
  else if (b->count + count > ROOM) errno = EAGAIN;
  else {
    for (uint64_t i = 0; i < count; i++) b->bytes[(b->from + b->count++) % ROOM] = in[i];
    SetEvent(b->tx);
    n = (int64_t)count;
  }
  ReleaseSRWLockExclusive(&lock);
  return n;
}

// Closes an end of a bell, or any other handle handed out here.
int32_t zlo_pipe_close(int32_t fd) {
  HANDLE h = handle_of(fd);
  if (fd <= 0) { errno = EBADF; return -1; }
  AcquireSRWLockExclusive(&lock);
  Bell *b = find(h, 1);
  if (b) { SetEvent(b->tx); b->tx = NULL; }
  else if ((b = find(h, 0))) b->rx = NULL;
  if (b && !b->rx && !b->tx) {
    for (Bell **at = &bells; *at; at = &(*at)->next) if (*at == b) { *at = b->next; break; }
    free(b);
  }
  ReleaseSRWLockExclusive(&lock);
  if (CloseHandle(h)) return 0;
  errno = EBADF;
  return -1;
}

// A handle that is signalled once process `pid` has ended.
int32_t zlo_win_process(uint32_t pid) {
  HANDLE h = OpenProcess(SYNCHRONIZE, FALSE, pid);
  if (!h) { errno = GetLastError() == ERROR_ACCESS_DENIED ? EPERM : ESRCH; return -1; }
  return (int32_t)(intptr_t)h;
}

// Waits until one of the two is signalled: 0 the first, 1 the second.
int32_t zlo_win_first_of(int32_t one, int32_t two) {
  HANDLE both[2] = {handle_of(one), handle_of(two)};
  DWORD r = WaitForMultipleObjects(2, both, FALSE, INFINITE);
  if (r == WAIT_OBJECT_0 || r == WAIT_OBJECT_0 + 1) return (int32_t)(r - WAIT_OBJECT_0);
  errno = EINVAL;
  return -1;
}
