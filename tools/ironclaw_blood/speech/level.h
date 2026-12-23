// How loud a buffer of sound is, for the voice pill's bars. Runs on Core Audio's thread: no allocation, no lock,
// nothing logged, and nothing of the sound is kept but one number.
#ifndef ZLO_SPEECH_LEVEL_H
#define ZLO_SPEECH_LEVEL_H

#include <stddef.h>

// A buffer's loudness, 0 to 1 on a dB scale above the noise gate.
float zlo_speech_loudness(const float *samples, size_t n);
// The level after one buffer: `prev` moved toward the buffer's loudness, fast up and slow down.
float zlo_speech_step(float prev, const float *samples, size_t n);

#endif
