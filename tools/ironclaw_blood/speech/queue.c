#include "queue.h"

#include <stdlib.h>
#include <string.h>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
typedef SRWLOCK pthread_mutex_t;
#define PTHREAD_MUTEX_INITIALIZER SRWLOCK_INIT
#define pthread_mutex_lock AcquireSRWLockExclusive
#define pthread_mutex_unlock ReleaseSRWLockExclusive
// The bell is an event there (`host/bell_win.c`).
static int ring(int bell) { return SetEvent((HANDLE)(intptr_t)bell) ? 1 : -1; }
#else
#include <pthread.h>
#include <unistd.h>
static int ring(int bell) { return (int)write(bell, "v", 1); }
#endif

// One piece of news as the app reads it: the kind, the code, the session, then the text.
#define HEAD (1 + 8 + 8)

struct news {
    struct news *next;
    size_t len;
    uint8_t bytes[];
};

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static struct news *first, *last;
static int bell = -1;

void zlo_speech_ring(int32_t fd) {
    pthread_mutex_lock(&lock);
    bell = fd;
    pthread_mutex_unlock(&lock);
}

static void put64(uint8_t *to, uint64_t x) {
    for (int i = 0; i < 8; i++) to[i] = (uint8_t)(x >> (8 * i));
}

void zlo_speech_push(uint8_t kind, int64_t code, uint64_t session, const char *text, size_t len) {
    if (!text) len = 0;
    struct news *n = malloc(sizeof *n + HEAD + len);
    if (!n) return;
    n->next = NULL;
    n->len = HEAD + len;
    n->bytes[0] = kind;
    put64(n->bytes + 1, (uint64_t)code);
    put64(n->bytes + 9, session);
    if (len) memcpy(n->bytes + HEAD, text, len);
    pthread_mutex_lock(&lock);
    if (last) last->next = n; else first = n;
    last = n;
    int fd = bell;
    pthread_mutex_unlock(&lock);
    // A full pipe already has a wake waiting.
    if (fd >= 0 && ring(fd) < 0) return;
}

// How long the next piece of news is; 0 when there is none.
uint64_t zlo_speech_waiting(void) {
    pthread_mutex_lock(&lock);
    uint64_t len = first ? first->len : 0;
    pthread_mutex_unlock(&lock);
    return len;
}

// Takes it, when `cap` has room for it. What was heard does not stay in memory after that.
uint64_t zlo_speech_next(uint8_t *into, size_t cap) {
    pthread_mutex_lock(&lock);
    struct news *n = first;
    if (n && n->len <= cap) {
        first = n->next;
        if (!first) last = NULL;
    } else {
        n = NULL;
    }
    pthread_mutex_unlock(&lock);
    if (!n) return 0;
    size_t len = n->len;
    memcpy(into, n->bytes, len);
    memset(n->bytes, 0, len);
    free(n);
    return len;
}
