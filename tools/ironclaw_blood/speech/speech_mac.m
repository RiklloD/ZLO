// Apple's own engines: SFSpeechRecognizer fed by AVAudioEngine for speech in, AVSpeechSynthesizer for speech out, and
// the modifier key that is held to talk. No model download, and no sound leaves the Mac unless the person allows
// Apple's servers. Nothing is written to disk and nothing heard is logged.
//
// Every function here is called on the main thread. The recognizer answers on the main queue; the tap runs on Core
// Audio's thread and touches only the request it feeds and one number. Speech and AVFoundation are not linked but
// loaded the first time voice is used, so a session that never talks never maps them: their classes are looked up by
// name, never written as a receiver.
//
// macOS ends a process that opens the microphone or the recognizer without the usage strings in its Info.plist, so a
// bare program is refused up front (`ready`).
#import <AVFoundation/AVFoundation.h>
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Speech/Speech.h>
#include <dlfcn.h>
#include <objc/message.h>
#include <stdatomic.h>
#include <string.h>

#include "level.h"
#include "queue.h"

// What is newer than the oldest macOS is asked for with `respondsToSelector:`.
#pragma clang diagnostic ignored "-Wunguarded-availability-new"

static void push(uint8_t kind, int64_t code, uint64_t session, NSString *text) {
    const char *utf8 = text.UTF8String;
    zlo_speech_push(kind, code, session, utf8, utf8 ? strlen(utf8) : 0);
}

static NSString *words(const uint8_t *bytes, size_t len) {
    return [[NSString alloc] initWithBytes:bytes length:len encoding:NSUTF8StringEncoding];
}

// ── permissions ──────────────────────────────────────────────────────────

static void *avf;

static bool frameworks(void) {
    static dispatch_once_t once;
    static bool loaded;
    dispatch_once(&once, ^{
        void *speech = dlopen("/System/Library/Frameworks/Speech.framework/Speech", RTLD_LAZY);
        avf = dlopen("/System/Library/Frameworks/AVFoundation.framework/AVFoundation", RTLD_LAZY);
        loaded = speech && avf;
    });
    return loaded;
}

// Why voice cannot start in this process at all; ZLO_OK when it can.
static int ready(void) {
    NSBundle *b = NSBundle.mainBundle;
    if (![b objectForInfoDictionaryKey:@"NSMicrophoneUsageDescription"] || ![b objectForInfoDictionaryKey:@"NSSpeechRecognitionUsageDescription"]) return ZLO_NO_STRINGS;
    return frameworks() ? ZLO_OK : ZLO_NO_FRAMEWORKS;
}

static AVMediaType audio(void) {
    if (!frameworks()) return nil;
    AVMediaType const *p = (AVMediaType const *)dlsym(avf, "AVMediaTypeAudio");
    return p ? *p : nil;
}

// ── what reaches a person ────────────────────────────────────────────────

// The only calls here that ask somebody, open the microphone, listen or make a sound, and the two states that decide
// about them: 0 not asked yet, 3 granted, anything else a no (both frameworks number it so). `dev/speech-check`
// builds this file with ZLO_SPEECH_CHECK and brings its own, so that its program does not even contain these.
static NSInteger mic_status(void);
static NSInteger speech_status(void);
static void ask_for_mic(void (^done)(BOOL granted));
static void ask_for_speech(void (^done)(SFSpeechRecognizerAuthorizationStatus status));
static AVAudioEngine *microphone(void);
static SFSpeechRecognitionTask *recognize(SFSpeechRecognizer *recognizer, SFSpeechAudioBufferRecognitionRequest *request, void (^heard)(SFSpeechRecognitionResult *, NSError *));
static void say(AVSpeechSynthesizer *voice, AVSpeechUtterance *utterance);

#ifndef ZLO_SPEECH_CHECK
static NSInteger mic_status(void) {
    Class device = NSClassFromString(@"AVCaptureDevice");
    AVMediaType media = audio();
    if (!device || !media) return 2;
    return ((NSInteger (*)(id, SEL, id))objc_msgSend)(device, @selector(authorizationStatusForMediaType:), media);
}

static NSInteger speech_status(void) {
    Class recognizer = NSClassFromString(@"SFSpeechRecognizer");
    return recognizer ? ((NSInteger (*)(id, SEL))objc_msgSend)(recognizer, @selector(authorizationStatus)) : 2;
}

static void ask_for_mic(void (^done)(BOOL)) {
    ((void (*)(id, SEL, id, id))objc_msgSend)(NSClassFromString(@"AVCaptureDevice"), @selector(requestAccessForMediaType:completionHandler:), audio(), done);
}

static void ask_for_speech(void (^done)(SFSpeechRecognizerAuthorizationStatus)) {
    ((void (*)(id, SEL, id))objc_msgSend)(NSClassFromString(@"SFSpeechRecognizer"), @selector(requestAuthorization:), done);
}

static AVAudioEngine *microphone(void) { return [[NSClassFromString(@"AVAudioEngine") alloc] init]; }

static SFSpeechRecognitionTask *recognize(SFSpeechRecognizer *recognizer, SFSpeechAudioBufferRecognitionRequest *request, void (^heard)(SFSpeechRecognitionResult *, NSError *)) {
    return [recognizer recognitionTaskWithRequest:request resultHandler:heard];
}

static void say(AVSpeechSynthesizer *voice, AVSpeechUtterance *utterance) { [voice speakUtterance:utterance]; }
#endif

// Whether both are granted already. Asks nobody.
uint64_t zlo_speech_access(void) {
    @autoreleasepool { return ready() == ZLO_OK && mic_status() == 3 && speech_status() == 3; }
}

static void ask_speech(void) {
    NSInteger now = speech_status();
    if (now != 0) {
        push(ZLO_ALLOWED, now == 3 ? ZLO_OK : ZLO_SPEECH_DENIED, 0, nil);
        return;
    }
    void (^done)(SFSpeechRecognizerAuthorizationStatus) = ^(SFSpeechRecognizerAuthorizationStatus status) {
        push(ZLO_ALLOWED, status == 3 ? ZLO_OK : ZLO_SPEECH_DENIED, 0, nil);
    };
    ask_for_speech(done);
}

// Asks for the microphone, then for speech recognition; macOS prompts the first time. One ZLO_ALLOWED answers.
void zlo_speech_allow(void) {
    @autoreleasepool {
        int why = ready();
        if (why != ZLO_OK) { push(ZLO_ALLOWED, why, 0, nil); return; }
        NSInteger now = mic_status();
        if (now == 3) { ask_speech(); return; }
        if (now != 0) { push(ZLO_ALLOWED, ZLO_MIC_DENIED, 0, nil); return; }
        void (^done)(BOOL) = ^(BOOL granted) {
            dispatch_async(dispatch_get_main_queue(), ^{
                if (granted) ask_speech(); else push(ZLO_ALLOWED, ZLO_MIC_DENIED, 0, nil);
            });
        };
        ask_for_mic(done);
    }
}

// ── speech in ────────────────────────────────────────────────────────────

// The microphone's level, written by the tap and read by the window.
static _Atomic float loud;

@interface ZloTake : NSObject {
  @public
    AVAudioEngine *engine;
    AVAudioInputNode *input;
    SFSpeechAudioBufferRecognitionRequest *request;
    SFSpeechRecognitionTask *task;
    SFSpeechRecognizer *recognizer;
    // It said its end, or was stopped: nothing it says later counts.
    BOOL ended;
    BOOL recording;
}
@end
@implementation ZloTake
@end

static ZloTake *take;

static void stop_recording(ZloTake *t) {
    if (!t || !t->recording) return;
    t->recording = NO;
    [t->engine stop];
    [t->input removeTapOnBus:0];
    [t->request endAudio];
}

void zlo_speech_stop(void) {
    @autoreleasepool {
        ZloTake *t = take;
        take = nil;
        if (t) {
            t->ended = YES;
            stop_recording(t);
            [t->task cancel];
        }
        atomic_store_explicit(&loud, 0.0f, memory_order_relaxed);
    }
}

// Stops recording; the final result still arrives.
void zlo_speech_end_audio(void) {
    @autoreleasepool { stop_recording(take); }
}

float zlo_speech_level(void) { return atomic_load_explicit(&loud, memory_order_relaxed); }

static void heard(ZloTake *t, uint64_t session, SFSpeechRecognitionResult *result, NSError *error) {
    if (!t || t->ended) return;
    BOOL over = NO;
    if (result) {
        push(result.isFinal ? ZLO_FINAL : ZLO_PARTIAL, 0, session, result.bestTranscription.formattedString ?: @"");
        over = result.isFinal;
    }
    if (!error && !over) return;
    t->ended = YES;
    if (error) push(ZLO_BROKE, error.code, session, [NSString stringWithFormat:@"%@\n%@", error.domain, error.localizedDescription]);
    else push(ZLO_ENDED, 0, session, nil);
}

// `purpose`: 1 dictation, 2 talk mode, 3 listening while a reply is spoken, 4 the wake word. `hints`: words to lead
// recognition towards, a line each. What goes wrong is told as ZLO_UNOPENED.
void zlo_speech_start(uint64_t session, uint64_t purpose, uint64_t on_device_only, const uint8_t *hints, size_t hints_len) {
    @autoreleasepool {
        zlo_speech_stop();
        int why = ready();
        if (why != ZLO_OK) { push(ZLO_UNOPENED, why, session, nil); return; }
        for (NSString *name in @[ @"SFSpeechRecognizer", @"SFSpeechAudioBufferRecognitionRequest" ])
            if (!NSClassFromString(name)) { push(ZLO_UNOPENED, ZLO_NO_CLASS, session, name); return; }

        SFSpeechRecognizer *recognizer = [[NSClassFromString(@"SFSpeechRecognizer") alloc] init];
        if (!recognizer) { push(ZLO_UNOPENED, ZLO_NO_LANGUAGE, session, nil); return; }
        if (!recognizer.isAvailable) { push(ZLO_UNOPENED, ZLO_NOT_AVAILABLE, session, nil); return; }
        BOOL on_device = recognizer.supportsOnDeviceRecognition;
        if (!on_device && on_device_only) { push(ZLO_UNOPENED, ZLO_NOT_ON_DEVICE, session, nil); return; }

        SFSpeechAudioBufferRecognitionRequest *request = [[NSClassFromString(@"SFSpeechAudioBufferRecognitionRequest") alloc] init];
        if (!request) { push(ZLO_UNOPENED, ZLO_NO_REQUEST, session, nil); return; }
        request.shouldReportPartialResults = YES;
        if (on_device) request.requiresOnDeviceRecognition = YES;
        if ([request respondsToSelector:@selector(setAddsPunctuation:)]) request.addsPunctuation = YES;
        request.taskHint = purpose == 4 ? SFSpeechRecognitionTaskHintSearch : SFSpeechRecognitionTaskHintDictation;
        if (hints_len) request.contextualStrings = [words(hints, hints_len) componentsSeparatedByString:@"\n"] ?: @[];

        AVAudioEngine *engine = microphone();
        if (!engine) { push(ZLO_UNOPENED, ZLO_NO_ENGINE, session, nil); return; }
        AVAudioInputNode *input = engine.inputNode;
        if (!input) { push(ZLO_UNOPENED, ZLO_NO_MICROPHONE, session, nil); return; }
        // Echo cancellation, so a reply being spoken does not hear itself. Without it voice still works.
        if (purpose == 2 || purpose == 3) (void)[input setVoiceProcessingEnabled:YES error:nil];
        AVAudioFormat *format = [input outputFormatForBus:0];
        if (!format || format.sampleRate <= 0 || format.channelCount == 0) { push(ZLO_UNOPENED, ZLO_NO_INPUT, session, nil); return; }

        atomic_store_explicit(&loud, 0.0f, memory_order_relaxed);
        AVAudioNodeTapBlock tap = ^(AVAudioPCMBuffer *buffer, AVAudioTime *when) {
            (void)when;
            [request appendAudioPCMBuffer:buffer];
            float *const *channels = buffer.floatChannelData;
            if (!channels || !channels[0]) return;
            float level = zlo_speech_step(atomic_load_explicit(&loud, memory_order_relaxed), channels[0], buffer.frameLength);
            atomic_store_explicit(&loud, level, memory_order_relaxed);
        };
        // AVFAudio throws where a device changed under it (a headset coming or going), which would end the app.
        NSString *failed = nil;
        @try {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations" // its successor came with macOS 27
            [input installTapOnBus:0 bufferSize:1024 format:format block:tap];
#pragma clang diagnostic pop
            [engine prepare];
            NSError *error = nil;
            if (![engine startAndReturnError:&error]) failed = error.localizedDescription ?: @"unknown error";
        } @catch (NSException *thrown) { failed = thrown.reason ?: thrown.name; }
        if (failed) {
            @try { [input removeTapOnBus:0]; } @catch (NSException *thrown) { (void)thrown; }
            push(ZLO_UNOPENED, ZLO_NOT_STARTED, session, failed);
            return;
        }

        ZloTake *t = [ZloTake new];
        t->engine = engine;
        t->input = input;
        t->request = request;
        t->recognizer = recognizer;
        t->recording = YES;
        take = t;
        __weak ZloTake *mine = t;
        t->task = recognize(recognizer, request, ^(SFSpeechRecognitionResult *result, NSError *failed) { heard(mine, session, result, failed); });
    }
}

// ── speech out ───────────────────────────────────────────────────────────

// Made for a reply and freed when it stops.
static AVSpeechSynthesizer *voice;

// `rate` is 0 to 1, 0.5 the voice's normal pace. What goes wrong is told as ZLO_MUTE.
void zlo_speech_speak(const uint8_t *text, size_t len, float rate) {
    @autoreleasepool {
        if (!frameworks()) { push(ZLO_MUTE, ZLO_NO_FRAMEWORKS, 0, nil); return; }
        for (NSString *name in @[ @"AVSpeechSynthesizer", @"AVSpeechUtterance" ])
            if (!NSClassFromString(name)) { push(ZLO_MUTE, ZLO_NO_CLASS, 0, name); return; }
        if (!voice) voice = [[NSClassFromString(@"AVSpeechSynthesizer") alloc] init];
        if (!voice) { push(ZLO_MUTE, ZLO_NO_SYNTHESIZER, 0, nil); return; }
        NSString *said = words(text, len);
        if (!said) { push(ZLO_MUTE, ZLO_UNREADABLE, 0, nil); return; }
        AVSpeechUtterance *utterance = [[NSClassFromString(@"AVSpeechUtterance") alloc] initWithString:said];
        if (!utterance) { push(ZLO_MUTE, ZLO_NO_UTTERANCE, 0, nil); return; }
        utterance.rate = rate < 0.0f ? 0.0f : rate > 1.0f ? 1.0f : rate;
        say(voice, utterance);
    }
}

void zlo_speech_hush(void) {
    @autoreleasepool {
        [voice stopSpeakingAtBoundary:AVSpeechBoundaryImmediate];
        voice = nil;
    }
}

uint64_t zlo_speech_speaking(void) { return voice.isSpeaking; }

// ── the key that is held to talk ─────────────────────────────────────────

struct key { uint16_t code; uint64_t own, twin; };

// Its key code, its flag, and the device bit of its left twin (NX_DEVICEL*KEYMASK).
static struct key key_of(uint64_t key) {
    switch (key) {
        case 2: return (struct key){54, NSEventModifierFlagCommand, 0x08};
        case 3: return (struct key){62, NSEventModifierFlagControl, 0x01};
        case 4: return (struct key){63, NSEventModifierFlagFunction, 0};
        default: return (struct key){61, NSEventModifierFlagOption, 0x20};
    }
}

static id near_monitor, far_monitor;

// Tells (ZLO_KEY) when the key goes down or up: 1 right Option, 2 right Command, 3 right Control, 4 fn, 0 none any
// more. Answers 1 when it is heard while ZLO is in front, plus 2 when it is heard in every app, which needs
// Accessibility, plus 4: `zlo_speech_look` can look at it. Other keys wake nobody.
uint64_t zlo_speech_watch(uint64_t key) {
    @autoreleasepool {
        if (near_monitor) [NSEvent removeMonitor:near_monitor];
        if (far_monitor) [NSEvent removeMonitor:far_monitor];
        near_monitor = far_monitor = nil;
        if (!key) return 0;
        uint16_t code = key_of(key).code;
        near_monitor = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskFlagsChanged handler:^NSEvent *(NSEvent *e) {
            if (e.keyCode == code) zlo_speech_push(ZLO_KEY, 0, 0, NULL, 0);
            return e;
        }];
        if (AXIsProcessTrusted())
            far_monitor = [NSEvent addGlobalMonitorForEventsMatchingMask:NSEventMaskFlagsChanged handler:^(NSEvent *e) {
                if (e.keyCode == code) zlo_speech_push(ZLO_KEY, 0, 0, NULL, 0);
            }];
        return (near_monitor ? 1 : 0) | (far_monitor ? 2 : 0) | 4;
    }
}

// The keyboard now, which needs no permission: bit 0 the key is down, bit 1 another modifier is (its left twin too),
// and from bit 32 on the system's running count of key presses.
uint64_t zlo_speech_look(uint64_t key) {
    struct key k = key_of(key);
    uint64_t flags = CGEventSourceFlagsState(kCGEventSourceStateHIDSystemState);
    uint64_t others = (NSEventModifierFlagShift | NSEventModifierFlagControl | NSEventModifierFlagOption | NSEventModifierFlagCommand | NSEventModifierFlagFunction) & ~k.own;
    bool down = CGEventSourceKeyState(kCGEventSourceStateHIDSystemState, k.code);
    bool chord = (flags & others) || (k.twin && (flags & k.twin));
    uint32_t presses = CGEventSourceCounterForEventType(kCGEventSourceStateHIDSystemState, kCGEventKeyDown);
    return (down ? 1 : 0) | (chord ? 2 : 0) | ((uint64_t)presses << 32);
}
