# Inventory: voice

Dictation, replies read aloud, talk mode and the wake word, feature by feature, and where the Blood app has them.
The Rune app has voice on macOS only: it shows nothing of it elsewhere (its commit `a1a6ebf62`), and so does this
one.

Paths: Rune under `tools/ironclaw_rune/app/src/voice/` at `7c5f9287b`, Blood under `tools/ironclaw_blood/app/voice/`, unless a
folder is named. "Picture" means the scene was drawn at 1440x900 and compared by eye with the Rune app's picture of
the same name; scenes marked * have no Rune picture. "Live" means the running app, driven with the pointer and the
keyboard against an isolated engine with a scripted model on 2026-12-23, with a scripted speech engine in place of
Apple's (`dev/live-voice`).

"Checked" on macOS means `dev/speech-check`: the engine for macOS (`speech/speech_mac.m`) built with every call that
reaches a person left out of the program (permission questions, the microphone, the recognizer's task, the
loudspeaker) and stand-ins in their place. So all of it is compiled and linked, and what surrounds those calls has
run. **Nobody has spoken to it yet**; the list under the table says what is left for a person. Run again on 2026-12-24, after
the parity work: all as it should be. No row is left that is only written: each is tested up to the microphone, the recognizer
and the loudspeaker themselves.

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| VOICE-01 | One owner of the microphone: push-to-talk, the mic button, talk mode, the wake word and replies read aloud never fight over it | `coordinator.rs` | none | `coordinator.blood` | TESTED | `coordinator_tests` (30) | live | all | |
| VOICE-02 | Words as they settle: what two transcripts agree on is text, the tail stays open to change | `transcript.rs` | none | `transcript.blood` | TESTED | `hearing_tests` | live | all | |
| VOICE-03 | Dictation into a composer: settled words typed at the caret, the tail underlined as composed text, one space before the first word, nothing lost or typed twice when the field loses the keyboard | `composer.rs` | `zlo.kit.Editor` | `live.blood` | TESTED | `flow_tests` | pictures voice-line*, voice-sheet*, voice-composer*; live | all | |
| VOICE-04 | Which composer the words go to: the open line, then the thread in front, else the line is opened | `session.rs` (`resolve`), `workspace/draft.rs` | `zlo.mission`, `zlo.compose` | `session.blood` (`resolve`, `pick`) | TESTED | `flow_tests` | live (line, whole thread) | all | See "The quick composer" below |
| VOICE-05 | The mic: starts and stops dictation, leaves talk mode; its other button opens the menu | `ui.rs` | `zlo.pop` | `controls.blood`, `voice.blood` (`items`, `picked`) | PARITY_VERIFIED | `flow_tests` | pictures chat, voice-dictating, voice-talk; live | shown on macOS | |
| VOICE-06 | The pill: Listening, Thinking…, Speaking, with its ✕ or ■ | `ui.rs` | | `controls.blood` | PARITY_VERIFIED | `flow_tests` | pictures voice-dictating, voice-hud, voice-talk; live | shown on macOS | The words fade from one to the next while the width springs; Rune rolls the letters |
| VOICE-07 | The pill's waveform: the mic's level 16 times a second, a still pose under reduced motion, it settles after the key is let go, nothing is sampled off screen | `level.rs`, `session.rs`, `ui.rs` | `zlo.speech` | `level.blood`, `session.blood` (`follow_wave`, `sample`) | TESTED | `wave_tests` (6), `hearing_tests`, `speech` tests | picture voice-dictating; live | all | |
| VOICE-08 | A notice that something is in the way, with "Open Settings" at the right pane | `ui.rs`, `engine.rs` | | `controls.blood` (`notice`), `engine.blood` | PARITY_VERIFIED | `flow_tests` | picture voice-hud; live (refused, Dictation off) | shown on macOS | |
| VOICE-09 | Talk mode: listen, send after a pause, speak the answer, listen again; speaking interrupts it; it ends after two quiet minutes | `coordinator.rs`, `session.rs` | `zlo.compose.send`, `zlo.mission.talk` | `session.blood`, `voice.blood` (`press`) | TESTED | `coordinator_tests`, `flow_tests` | pictures voice-talk, voice-line-talk*; live with Nova | all | |
| VOICE-10 | Talk mode speaks only the answer to its own message: a claim on the send, queued or steered or started, refused with its reason | `turn.rs`, `mod.rs`, `chat/steer.rs` | `zlo.compose.send`, `zlo.chat` | `turn.blood`, `voice.blood` (`landed`, `run_ended`), `app/compose/send.blood`, `app/mission/talk.blood` | TESTED | `hearing_tests`, `flow_tests` | live | all | See "Found in the Rune app" |
| VOICE-11 | Replies read aloud, for every chat or one thread, code and tables as "see the screen" | `speakable.rs`, `mod.rs` | `zlo.chat` | `speakable.blood`, `voice.blood` | TESTED | `hearing_tests`, `flow_tests` | live | all | |
| VOICE-12 | Push-to-talk: a lone right ⌥, ⌘, ⌃ or fn held for a moment; a tap or a shortcut does nothing; typing during it cancels | `ptt.rs` | `zlo.speech` | `ptt.blood`, `session.blood` (`arm_hotkey`, `keys`) | TESTED | `gate_tests` (17), `flow_tests` | live in a whole thread, with the scripted key | macOS: key watch checked | The scripted engine tells of the key; the real one was never pressed |
| VOICE-13 | The key costs nothing at rest: monitors ring, looks only while it is down; in the background only with Accessibility or the opt-in poll | `ptt.rs` | `zlo.speech` | `ptt.blood` (`Reach`) | TESTED | `gate_tests`, `flow_tests` | none | macOS: key watch checked | The key with the app in the back, with and without Accessibility |
| VOICE-14 | The wake word: listens for the phrase on this computer, opens the line, sends what follows | `wake.rs`, `coordinator.rs` | | `wake.blood`, `session.blood` | TESTED | `hearing_tests`, `coordinator_tests`, `flow_tests` | none | macOS: the engine under it checked (`dev/speech-check`) | Never heard a voice: for a person |
| VOICE-15 | Permissions: asked at the first use, a press taken back while the prompt is up opens nothing, a no says where to change it, one taken back later is asked for again | `mic.rs`, `session.rs`, `apple.rs` | `zlo.speech` | `mic.blood`, `session.blood` (`allowed`, `unauthorized`) | TESTED | `gate_tests`, `flow_tests` | live | macOS: all seven answers checked with stand-ins | The real questions were never answered |
| VOICE-16 | Settings, Voice: every setting, saved to `voice.json` as it is changed, only the keys that changed | `settings.rs`, `mod.rs` | `zlo.pages`, `zlo.prefs` | `settings.blood`, `prefs.blood`, `voice.blood` (`save`) | PARITY_VERIFIED | `hearing_tests`, `flow_tests` | picture voice-settings; live (two settings changed and found in the file) | shown on macOS | Toggles and segments have the kit's sizes, as on every settings page |
| VOICE-17 | The controls in the whole conversation's composer | `ui.rs`, `chat/composer.rs` | `zlo.compose` | `app/compose/card.blood` | PARITY_VERIFIED | `flow_tests` | pictures chat, voice-composer*; live | shown on macOS | |
| VOICE-18 | Speaking into an open sheet: with push-to-talk or the wake word the words go into its field and the pill stands over it. The field itself has no mic, as in Rune | in Rune those words go to the quick composer, which is Classic's | `zlo.mission.sheet` | `app/mission/sheet.blood` | TESTED | `flow_tests` | picture voice-sheet*; live | shown on macOS | |
| VOICE-19 | The controls on Mission Control's writing line | `workspace/quick.rs` | `zlo.mission.listen` | `app/mission/listen.blood` (`foot`) | TESTED | `flow_tests` | pictures voice-line*, voice-line-talk*, voice-line-notice*; live | shown on macOS | |
| VOICE-20 | What voice does while no composer shows it stands over Nova's caption | new (Rune shows it on any chat's composer) | `zlo.mission.nova` | `controls.blood` (`homeless`, `hud`) | TESTED | none | picture voice-aloud*; live | shown on macOS | |
| VOICE-21 | Escape: first ends dictation, then does what it did before; with nothing to close it hushes a reply | `chat/composer.rs`, `workspace/quick.rs` | | `voice.blood` (`leave`, `hush`) | TESTED | `flow_tests` | live | all | |
| VOICE-22 | Apple's engines: SFSpeechRecognizer, AVAudioEngine, AVSpeechSynthesizer, permissions, the key monitors | `apple.rs`, `ptt.rs` | Speech, AVFoundation, AppKit | `speech/speech_mac.m` | TESTED | `speech` tests (queue, level, letters); `dev/speech-check` (permission ways, a session with made-up sound, late words, error numbers, an audio engine that throws, a spoken reply written to a buffer, the key watch) | none | macOS | Real microphone, recognizer and loudspeaker: the list below |
| VOICE-23 | Where there is no engine every control answers "Voice needs macOS." | `engine.rs` (`Unsupported`) | | `speech/speech_none.c`, `machine.blood` | TESTED | `flow_tests`, `speech` tests | picture voice-line-notice*; live with `--voice` | Linux | Shown only with the development flag `--voice` |

## Decisions

- **Linux shows no voice**, as the Rune app: `State.has_mac_parts()` is the one place that says so, and
  `zlo --voice` turns it on for development. To show the controls on Linux with "Voice needs macOS.", have it answer
  true.
- **The quick composer** (⇧⌘Space, a window of its own) belongs to the older view and is not here. Push-to-talk from
  another app and the wake word bring ZLO forward with the writing line open instead. That line has the mic the quick
  composer had. Rune's own line in the garden has none.
- The mic stands still on the writing line whatever appears beside it, so a second press finds it.

## Found in the Rune app

- Talk mode there cannot send: `session.rs` (`send_message`) refuses with "The message wasn't sent." when the claim is
  gone, which is also so after the composer took it. Here only a claim nobody took is refused. Read from the source;
  the Rune app was not run for it.
- With "Read replies aloud" on, opening a conversation reads its last answer out again: the engine first tells how
  every old run ended, and that counts as a run that ends. Found live here, where only news is read out; the Rune
  source has the same path.

## For the macOS worker

Done, without a person:

- It builds with `-fobjc-arc` and links; neither Speech nor AVFoundation is in `otool -L build/zlo`. AppKit maps
  AVFoundation itself on macOS 27.
- The bundle's Info.plist has both strings. `bundle.sh` signs without the hardened runtime, so
  `com.apple.security.device.audio-input` is not needed. **Whoever signs with the hardened runtime has to add it.**
- Answers that come on the main dispatch queue arrive while the window idles (`dev/host-check`, `dev/speech-check`).
- An audio engine that throws (`installTap`, `start`) is a notice and not the end of the app.
- A spoken reply ends on time, and Slow is slower than Fast (the same text 2.2 s and 1.4 s, into a buffer).
- ⌥ ⌘ ⌃ are drawn on the Voice page and in the mic's tip.

Left for a person, most important first:

1. First press of the mic: two prompts, one after the other, then it listens. A no to either gives the notice, and
   "Open Settings" opens the right pane. Allow on the Voice page does the same without listening.
2. Dictate: words appear within a second, the tail underlined; a second press keeps them; the menu bar's orange dot
   goes out at once.
3. Talk mode by loudspeaker: the spoken reply does not interrupt itself (echo cancellation), a word of yours does.
   Bluetooth headphones: `setVoiceProcessingEnabled` changes the input's format; the tap is installed after it.
4. Hold right ⌥, right ⌘, right ⌃ and fn in ZLO; type with them held; use the left twin. Then from another app,
   without Accessibility (nothing happens unless `hotkey_poll_in_background` is true in `voice.json`) and with it (ZLO
   comes forward with the line open). Granting Accessibility while ZLO runs takes effect at the next start or change
   of the key, as in Rune.
5. The waveform follows the voice, rests when it is quiet, and takes no time when the window is hidden.
6. "On this Mac only" with a language that has no local model says so; with it off, Apple's servers are used.
7. macOS Dictation off (System Settings, Keyboard): "Voice needs Dictation: System Settings → Keyboard.", once, with
   its link.
8. The wake word for ten minutes: it starts again after each of the recognizer's own ends, and its timers still run
   with the window in the back (App Nap).
9. Unplug the microphone while it listens; put the Mac to sleep and wake it; quit while it speaks.

**Checks must leave the asking out of the program.** The first version of `dev/speech_check.m` replaced the methods of
`AVCaptureDevice` at run time. AVFoundation went past that, and macOS's real microphone question ran, charged to the
app the shell was started from. Now those calls are behind `#ifndef ZLO_SPEECH_CHECK`, and `dev/speech-check` looks for
their names in the built program and does not run it if it finds one.

## Trying it on Linux

- `build/zlo --voice` offers the controls without an engine.
- `dev/live-voice --build`, then `dev/live-voice OUT.png N -- STEP...` runs the app with `dev/speech_script.c` as its
  engine: `sh:hear partial some words`, `sh:hear final some words`, `sh:hear key down`, `sh:hear spoken` and so on. What
  the app asked of the engine is in `OUT.png.voice.log`.
