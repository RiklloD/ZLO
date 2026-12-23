// A speech engine that hears and says what a script tells it to, to drive voice in the running app on a computer
// without one (`dev/live-voice`). Development only: no package names this file. It takes the place of
// speech/speech_none.c in a copy of the workspace, reads lines from the pipe $ZLO_SPEECH_SCRIPT and writes what
// the app asks of it to $ZLO_SPEECH_SCRIPT.log:
//   partial WORDS   the whole utterance so far     final WORDS   its end, and the session's
//   level 0.7       how loud it is                 key down|up   the push-to-talk key
//   spoken          the reply was spoken to its end               ask / deny   permission not given yet / refused
//   broke CODE DOMAIN WORDS   the recognizer failed
#include "queue.h"
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static _Atomic uint64_t session, granted = 1, speaking, down;
static _Atomic int refuses, loud;
static pthread_once_t once = PTHREAD_ONCE_INIT;

static void note(const char *what, const uint8_t *text, size_t len) {
    const char *path = getenv("ZLO_SPEECH_SCRIPT");
    if (!path) return;
    char name[4096];
    snprintf(name, sizeof name, "%s.log", path);
    FILE *f = fopen(name, "a");
    if (!f) return;
    fprintf(f, "%s%s%.*s\n", what, len ? " " : "", (int)len, text ? (const char *)text : "");
    fclose(f);
}

static void *follow(void *unused) {
    (void)unused;
    const char *path = getenv("ZLO_SPEECH_SCRIPT");
    FILE *f = path ? fopen(path, "r+") : NULL;  // open for writing too: it never ends
    char line[4096];
    while (f && fgets(line, sizeof line, f)) {
        line[strcspn(line, "\n")] = 0;
        char *rest = strchr(line, ' ');
        if (rest) *rest++ = 0; else rest = line + strlen(line);
        size_t n = strlen(rest);
        if (!strcmp(line, "partial")) zlo_speech_push(ZLO_PARTIAL, 0, session, rest, n);
        else if (!strcmp(line, "final")) { zlo_speech_push(ZLO_FINAL, 0, session, rest, n); zlo_speech_push(ZLO_ENDED, 0, session, 0, 0); }
        else if (!strcmp(line, "level")) loud = (int)(atof(rest) * 1000);
        else if (!strcmp(line, "key")) { down = !strcmp(rest, "down"); zlo_speech_push(ZLO_KEY, 0, 0, 0, 0); }
        else if (!strcmp(line, "spoken")) speaking = 0;
        else if (!strcmp(line, "ask")) { granted = 0; refuses = 0; }
        else if (!strcmp(line, "deny")) { granted = 0; refuses = 1; }
        else if (!strcmp(line, "broke")) {
            char *domain = strchr(rest, ' ');
            if (!domain) continue;
            *domain++ = 0;
            char *words = strchr(domain, ' ');
            if (words) *words = '\n';
            zlo_speech_push(ZLO_BROKE, atoll(rest), session, domain, strlen(domain));
        }
    }
    return NULL;
}

static void begin(void) { pthread_t t; if (!pthread_create(&t, NULL, follow, NULL)) pthread_detach(t); }

uint64_t zlo_speech_access(void) { pthread_once(&once, begin); return granted; }
void zlo_speech_allow(void) { note("allow", 0, 0); if (!refuses) granted = 1; zlo_speech_push(ZLO_ALLOWED, refuses ? ZLO_MIC_DENIED : ZLO_OK, 0, 0, 0); }

void zlo_speech_start(uint64_t at, uint64_t purpose, uint64_t on_device_only, const uint8_t *hints, size_t len) {
    char what[64];
    (void)hints; (void)len;
    snprintf(what, sizeof what, "start %s%s", purpose == 1 ? "dictation" : purpose == 2 ? "talk" : purpose == 3 ? "barge-in" : "wake", on_device_only ? "" : " servers");
    note(what, 0, 0);
    session = at;
}

void zlo_speech_end_audio(void) { note("end audio", 0, 0); }
void zlo_speech_stop(void) { note("stop", 0, 0); }
float zlo_speech_level(void) { return (float)loud / 1000.0f; }
void zlo_speech_speak(const uint8_t *text, size_t len, float rate) { (void)rate; speaking = 1; note("speak", text, len); }
void zlo_speech_hush(void) { if (speaking) note("hush", 0, 0); speaking = 0; }
uint64_t zlo_speech_speaking(void) { return speaking; }
uint64_t zlo_speech_watch(uint64_t key) { char what[32]; snprintf(what, sizeof what, "watch %llu", (unsigned long long)key); note(what, 0, 0); return key ? 7 : 0; }
uint64_t zlo_speech_look(uint64_t key) { return key ? down : 0; }
