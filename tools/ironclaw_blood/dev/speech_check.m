// Checks `speech/speech_mac.m` without a microphone, without asking anybody and without a sound. The calls that would
// do so are left out of this program (ZLO_SPEECH_CHECK) and stand-ins written here take their place; replacing them
// at run time is not enough, since AVFoundation goes on calling its own. Speech is made into a buffer. Built and run
// by `dev/speech-check`, which looks first that none of those calls is in the program.
#define ZLO_SPEECH_CHECK
#include "../speech/speech_mac.m"
#include <mach-o/dyld.h>
#include <objc/runtime.h>
uint64_t zlo_speech_next(uint8_t *into, size_t cap);
uint64_t zlo_speech_waiting(void);
void zlo_speech_ring(int32_t fd);

static int bad;
#define CHECK(what, ok) do { bool good = (ok); bad += !good; printf("%s %s\n", good ? "ok    " : "WRONG ", what); } while (0)

static bool mapped(const char *name) {
    for (uint32_t i = 0; i < _dyld_image_count(); i++) if (strstr(_dyld_get_image_name(i), name)) return true;
    return false;
}

// ---- what the app would read ----

struct heard { char kind; int64_t code; uint64_t session; NSString *text; };

static struct heard next(void) {
    static uint8_t b[65536];
    uint64_t n = zlo_speech_next(b, sizeof b);
    struct heard h = {0};
    if (n < 17) return h;
    uint64_t code = 0;
    for (int i = 0; i < 8; i++) { code |= (uint64_t)b[1 + i] << (8 * i); h.session |= (uint64_t)b[9 + i] << (8 * i); }
    h.kind = (char)b[0];
    h.code = (int64_t)code;
    h.text = [[NSString alloc] initWithBytes:b + 17 length:n - 17 encoding:NSUTF8StringEncoding];
    return h;
}

// The main queue runs meanwhile, as it does in the app's loop.
static bool wait_news(double seconds) {
    NSDate *until = [NSDate dateWithTimeIntervalSinceNow:seconds];
    while (!zlo_speech_waiting() && until.timeIntervalSinceNow > 0) [NSRunLoop.mainRunLoop runMode:NSDefaultRunLoopMode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
    return zlo_speech_waiting() > 0;
}

static bool says(char kind, int64_t code) { struct heard h = wait_news(2) ? next() : (struct heard){0}; bool good = h.kind == kind && h.code == code; if (!good) printf("       it said %c %lld \"%s\"\n", h.kind ?: '-', h.code, h.text.UTF8String); return good; }

// ---- stand-ins ----

static void put(Class c, SEL op, bool of_class, id block) {
    Method m = of_class ? class_getClassMethod(c, op) : class_getInstanceMethod(c, op);
    if (!m) { printf("WRONG  no %s to stand in for\n", sel_getName(op)); exit(1); }
    method_setImplementation(m, imp_implementationWithBlock(block));
}

static NSInteger mic_is, speech_is;      // what each permission says
static bool mic_yes; static NSInteger speech_says;
static int asked_mic, asked_speech, started, spoken;
static NSString *throws;                 // what the audio engine throws, if it does
static AVAudioNodeTapBlock tapped;       // where the sound would come in
static bool tap_gone, echo;
static void (^answers)(SFSpeechRecognitionResult *, NSError *);
static NSString *said_text; static float said_rate;

@interface FakeInput : NSObject @end
@implementation FakeInput
- (AVAudioFormat *)outputFormatForBus:(AVAudioNodeBus)bus { (void)bus; return [[NSClassFromString(@"AVAudioFormat") alloc] initStandardFormatWithSampleRate:48000 channels:1]; }
- (BOOL)setVoiceProcessingEnabled:(BOOL)on error:(NSError **)e { (void)e; echo = on; return YES; }
- (void)installTapOnBus:(AVAudioNodeBus)bus bufferSize:(AVAudioFrameCount)n format:(AVAudioFormat *)f block:(AVAudioNodeTapBlock)b {
    (void)bus; (void)n; (void)f;
    if (throws) [NSException raise:@"com.apple.coreaudio.avfaudio" format:@"%@", throws];
    tapped = b; tap_gone = false;
}
- (void)removeTapOnBus:(AVAudioNodeBus)bus { (void)bus; tap_gone = true; }
@end

@interface FakeWords : NSObject @property(copy) NSString *formattedString; @end
@implementation FakeWords @end
@interface FakeResult : NSObject @property BOOL isFinal; @property(strong) FakeWords *bestTranscription; @end
@implementation FakeResult @end
static SFSpeechRecognitionResult *result(NSString *text, bool final) { FakeResult *r = [FakeResult new]; r.isFinal = final; r.bestTranscription = [FakeWords new]; r.bestTranscription.formattedString = text; return (id)r; }

@interface FakeEngine : NSObject @end
@implementation FakeEngine
- (id)inputNode { static FakeInput *one; if (!one) one = [FakeInput new]; return one; }
- (void)prepare {}
- (BOOL)startAndReturnError:(NSError **)e { (void)e; started++; return YES; }
- (void)stop {}
@end

static NSInteger mic_status(void) { return mic_is; }
static NSInteger speech_status(void) { return speech_is; }
// As macOS does: from a thread of its own.
static void ask_for_mic(void (^done)(BOOL)) { asked_mic++; mic_is = mic_yes ? 3 : 2; dispatch_async(dispatch_get_global_queue(0, 0), ^{ done(mic_yes); }); }
static void ask_for_speech(void (^done)(SFSpeechRecognizerAuthorizationStatus)) { asked_speech++; speech_is = speech_says; dispatch_async(dispatch_get_global_queue(0, 0), ^{ done(speech_says); }); }
static AVAudioEngine *microphone(void) { return (id)[FakeEngine new]; }
static SFSpeechRecognitionTask *recognize(SFSpeechRecognizer *r, SFSpeechAudioBufferRecognitionRequest *q, void (^h)(SFSpeechRecognitionResult *, NSError *)) { (void)r; (void)q; answers = h; return nil; }
static void say(AVSpeechSynthesizer *s, AVSpeechUtterance *u) { (void)s; spoken++; said_text = u.speechString; said_rate = u.rate; }

// ---- speech in a buffer ----

static NSMutableArray<AVAudioPCMBuffer *> *speech_of(NSString *text, float rate) {
    NSMutableArray *all = [NSMutableArray new];
    AVSpeechSynthesizer *s = [[NSClassFromString(@"AVSpeechSynthesizer") alloc] init];
    AVSpeechUtterance *u = [[NSClassFromString(@"AVSpeechUtterance") alloc] initWithString:text];
    u.voice = [NSClassFromString(@"AVSpeechSynthesisVoice") voiceWithLanguage:@"en-US"];
    u.rate = rate;
    __block bool over = false;
    [s writeUtterance:u toBufferCallback:^(AVAudioBuffer *b) {
        AVAudioPCMBuffer *p = (AVAudioPCMBuffer *)b;
        if (p.frameLength == 0) { over = true; return; }
        @synchronized(all) { [all addObject:p]; }
    }];
    NSDate *until = [NSDate dateWithTimeIntervalSinceNow:12];
    while (!over && until.timeIntervalSinceNow > 0) [NSRunLoop.mainRunLoop runMode:NSDefaultRunLoopMode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
    return all;
}

static double seconds(NSArray<AVAudioPCMBuffer *> *all) { double t = 0; for (AVAudioPCMBuffer *b in all) t += b.frameLength / b.format.sampleRate; return t; }

int main(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
        int ends[2];
        pipe(ends);
        zlo_speech_ring(ends[1]);

        // A bare program has no words for why it wants the microphone, and macOS would end it.
        CHECK("Speech is not here before voice is used", !mapped("/Speech.framework/"));
        printf("       AVFoundation %s\n", mapped("/AVFoundation.framework/") ? "comes with AppKit on this macOS" : "is not here either");
        CHECK("without its strings nothing is allowed", zlo_speech_access() == 0);
        zlo_speech_allow();
        CHECK("asking says so, and asks nobody", says('A', ZLO_NO_STRINGS));
        zlo_speech_start(1, 1, 1, NULL, 0);
        CHECK("starting says so too", says('X', ZLO_NO_STRINGS));
        CHECK("and still nothing is loaded", !mapped("/Speech.framework/"));
        char rung[8];
        CHECK("the window was rung", read(ends[0], rung, 2) == 2);

        put(NSBundle.class, @selector(objectForInfoDictionaryKey:), false, ^id(id me, NSString *key) { (void)me; return [key hasSuffix:@"UsageDescription"] ? @"why" : nil; });
        CHECK("the frameworks load", frameworks() && NSClassFromString(@"SFSpeechRecognizer") && NSClassFromString(@"AVSpeechSynthesizer") && audio());

        // Each way through the two permissions.
        struct { const char *what; NSInteger mic, speech; bool yes; NSInteger then; int64_t code; int mics, speeches; } ways[] = {
            {"both are allowed: nobody is asked", 3, 3, false, 0, ZLO_OK, 0, 0},
            {"a yes to both, one after the other", 0, 0, true, 3, ZLO_OK, 1, 1},
            {"a no to the microphone ends it there", 0, 0, false, 3, ZLO_MIC_DENIED, 1, 0},
            {"a yes, then a no to speech", 0, 0, true, 2, ZLO_SPEECH_DENIED, 1, 1},
            {"the microphone was refused before", 2, 0, true, 3, ZLO_MIC_DENIED, 0, 0},
            {"speech was refused before", 3, 2, true, 3, ZLO_SPEECH_DENIED, 0, 0},
            {"speech is restricted on this Mac", 3, 1, true, 3, ZLO_SPEECH_DENIED, 0, 0},
        };
        for (size_t i = 0; i < sizeof ways / sizeof *ways; i++) {
            mic_is = ways[i].mic; speech_is = ways[i].speech; mic_yes = ways[i].yes; speech_says = ways[i].then; asked_mic = asked_speech = 0;
            CHECK("       access is what both say", zlo_speech_access() == (mic_is == 3 && speech_is == 3));
            zlo_speech_allow();
            CHECK(ways[i].what, says('A', ways[i].code) && asked_mic == ways[i].mics && asked_speech == ways[i].speeches && !zlo_speech_waiting());
        }

        // A session, with sound that was never in the air.
        mic_is = speech_is = 3;
        NSArray<AVAudioPCMBuffer *> *sound = speech_of(@"Open the garden and water the plants.", 0.5f);
        CHECK("speech is made into a buffer", seconds(sound) > 1);
        SFSpeechRecognizer *r = [[NSClassFromString(@"SFSpeechRecognizer") alloc] init];
        printf("       this Mac's language: %s, available %d, on this Mac alone %d\n", r.locale.localeIdentifier.UTF8String, r.isAvailable, r.supportsOnDeviceRecognition);
        if (r.isAvailable) {
            const char *hints = "ZLO\ngarden";
            zlo_speech_start(7, 2, r.supportsOnDeviceRecognition, (const uint8_t *)hints, strlen(hints));
            CHECK("a session starts, with echo cancelled for talk mode", started == 1 && tapped && answers && echo && !zlo_speech_waiting());
            CHECK("it is quiet", zlo_speech_level() == 0);
            float most = 0;
            AVAudioFormat *f = [[FakeInput new] outputFormatForBus:0];
            for (int n = 0; n < 40; n++) {
                AVAudioPCMBuffer *b = [[NSClassFromString(@"AVAudioPCMBuffer") alloc] initWithPCMFormat:f frameCapacity:1024];
                b.frameLength = 1024;
                for (int k = 0; k < 1024; k++) b.floatChannelData[0][k] = n < 20 ? 0.2f * sinf(k * 0.07f) : 0;
                tapped(b, (id)NSNull.null);
                most = fmaxf(most, zlo_speech_level());
            }
            CHECK("the level follows the sound and falls after it", most > 0.4f && zlo_speech_level() < 0.1f);
            answers(result(@"open the", false), nil);
            answers(result(@"Open the garden.", true), nil);
            struct heard a = next(), b = next(), c = next();
            CHECK("words arrive as they grow, then the last ones, then the end", a.kind == 'P' && [a.text isEqual:@"open the"] && b.kind == 'F' && [b.text isEqual:@"Open the garden."] && c.kind == 'E' && a.session == 7 && c.session == 7);
            answers(result(@"late", false), nil);
            CHECK("what comes after the end is not heard", !zlo_speech_waiting());
            zlo_speech_stop();
            CHECK("stopping lets the microphone go", tap_gone);
            zlo_speech_start(8, 1, 0, NULL, 0);
            answers(nil, [NSError errorWithDomain:@"kAFAssistantErrorDomain" code:1110 userInfo:@{NSLocalizedDescriptionKey : @"No speech detected"}]);
            a = next();
            CHECK("an error keeps its number, its domain and its words", a.kind == 'B' && a.code == 1110 && a.session == 8 && [a.text isEqual:@"kAFAssistantErrorDomain\nNo speech detected"]);
            zlo_speech_start(9, 1, 0, NULL, 0);
            zlo_speech_stop();
            answers(result(@"late", true), nil);
            CHECK("a session that was stopped says nothing more", !zlo_speech_waiting());
            throws = @"required condition is false: format.sampleRate == hwFormat.sampleRate";
            zlo_speech_start(10, 1, 0, NULL, 0);
            a = next();
            CHECK("a headset that changes under it is a refusal, not the end of the app", a.kind == 'X' && a.code == ZLO_NOT_STARTED && [a.text isEqual:throws] && !take);
            throws = nil;
        }

        // Replies.
        NSString *reply = @"Für dich: fertig.";
        zlo_speech_speak((const uint8_t *)reply.UTF8String, strlen(reply.UTF8String), 0.6f);
        CHECK("a reply is spoken as it is, at its pace", spoken == 1 && [said_text isEqual:reply] && fabsf(said_rate - 0.6f) < 0.01f);
        zlo_speech_speak((const uint8_t *)"\xff\xfe", 2, 0.5f);
        CHECK("one that is no text says so", says('S', ZLO_UNREADABLE) && spoken == 1);
        zlo_speech_hush();
        CHECK("hushed, nothing speaks", zlo_speech_speaking() == 0);
        double slow = seconds(speech_of(@"One two three four five six.", 0.45f)), fast = seconds(speech_of(@"One two three four five six.", 0.58f));
        printf("       six words: %.1f s slow, %.1f s fast\n", slow, fast);
        CHECK("Slow and Fast differ", slow > fast * 1.1);

        // The key that is held.
        for (uint64_t key = 1; key <= 4; key++) (void)zlo_speech_look(key);
        uint64_t hears = zlo_speech_watch(1);
        CHECK("the key is watched in front and can be looked at", (hears & 5) == 5);
        CHECK("and in every app only with Accessibility", ((hears & 2) != 0) == (AXIsProcessTrusted() != 0));
        CHECK("no longer watched", zlo_speech_watch(0) == 0 && !near_monitor && !far_monitor);

        printf(bad ? "%d wrong\n" : "all as it should be\n", bad);
    }
    return bad != 0;
}
