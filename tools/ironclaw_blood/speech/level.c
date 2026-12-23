#include "level.h"

#include <math.h>

// Below this the room counts as silent (the noise gate).
#define GATE_DB -52.0f
// At or above this the level is full.
#define FULL_DB -14.0f
// Fraction of the way to a louder target one buffer moves (about 21 ms at 1024 frames, 48 kHz): speech onsets show
// at once.
#define ATTACK 0.7f
// Fraction of the way to a quieter target: a falling level halves in about 110 ms.
#define DECAY 0.12f
// Levels under this land on silence: no endless tail of tiny changes.
#define FLOOR 0.01f

float zlo_speech_loudness(const float *samples, size_t n) {
    if (!samples || n == 0) return 0.0f;
    float sum = 0.0f;
    for (size_t i = 0; i < n; i++) {
        // A NaN from a broken driver counts as silence.
        float x = isfinite(samples[i]) ? samples[i] : 0.0f;
        sum += x * x;
    }
    float rms = sqrtf(sum / (float)n);
    if (rms <= 0.0f) return 0.0f;
    float at = (20.0f * log10f(rms) - GATE_DB) / (FULL_DB - GATE_DB);
    return at < 0.0f ? 0.0f : at > 1.0f ? 1.0f : at;
}

float zlo_speech_step(float prev, const float *samples, size_t n) {
    float target = zlo_speech_loudness(samples, n);
    float next = prev + (target - prev) * (target > prev ? ATTACK : DECAY);
    return next < FLOOR ? 0.0f : next > 1.0f ? 1.0f : next;
}
