// What the machine has to tell the app. Any thread may put something on the queue; the window's thread takes it.
#ifndef ZLO_SPEECH_QUEUE_H
#define ZLO_SPEECH_QUEUE_H

#include <stddef.h>
#include <stdint.h>

// Kinds of news. `zlo.speech.next` reads the same letters.
enum {
    ZLO_ALLOWED = 'A',  // the permissions were asked for; code 0 is a yes, else why not
    ZLO_PARTIAL = 'P',  // the whole utterance so far
    ZLO_FINAL = 'F',
    ZLO_ENDED = 'E',    // the session is over
    ZLO_BROKE = 'B',    // it is over with an error: its code, and "domain\nwords"
    ZLO_UNOPENED = 'X', // it could not start: why
    ZLO_MUTE = 'S',     // a reply could not be spoken: why
    ZLO_KEY = 'K',      // the watched key moved
};

// Why something could not be done. `zlo.speech.Why` has the same numbers.
enum {
    ZLO_OK = 0,
    ZLO_NO_SYSTEM = 1,       // not macOS
    ZLO_NO_STRINGS = 2,      // the bundle does not say why it wants the microphone
    ZLO_NO_FRAMEWORKS = 3,
    ZLO_NO_CLASS = 4,        // the text names it
    ZLO_MIC_DENIED = 5,
    ZLO_SPEECH_DENIED = 6,
    ZLO_NO_LANGUAGE = 7,
    ZLO_NOT_AVAILABLE = 8,
    ZLO_NOT_ON_DEVICE = 9,
    ZLO_NO_REQUEST = 10,
    ZLO_NO_ENGINE = 11,
    ZLO_NO_MICROPHONE = 12,
    ZLO_NO_INPUT = 13,
    ZLO_NOT_STARTED = 14,    // the text says why
    ZLO_NO_SYNTHESIZER = 15,
    ZLO_UNREADABLE = 16,
    ZLO_NO_UTTERANCE = 17,
};

// Puts one piece of news on the queue and rings the window. `text` may be NULL.
void zlo_speech_push(uint8_t kind, int64_t code, uint64_t session, const char *text, size_t len);

#endif
