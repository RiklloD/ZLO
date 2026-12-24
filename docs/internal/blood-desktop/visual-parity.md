# How the pictures compare

Both apps can draw any screen from made-up data, off-screen, by scene name. The Rune app's pictures (406, at
1440 x 900) are the reference. `dev/parity` draws the Blood app's scene of the same name, measures the
difference and lays the pairs out on contact sheets for the eye. The eye decides: the number only says where
to look.

- Pictures of Classic, the older view, are out of scope and not compared. SnapShots exist on macOS
  only. Voice does too, but its pictures are drawn anywhere.
- The reference is the final Rune app, `7c5f9287b`, built apart from everybody's folders and drawn with no
  preferences of anybody's (`--scale 1 --at 3`). Until 2026-12-23 it was `98cea06b0` with the user's own
  preferences, in which the status bar is off.
- `look-wallpaper-dither-full`: the Rune scene paints for a window 1280 wide and stretches that, so its dots are
  1.125 times as large. The effect is the same.
- `snapshot-chip` puts the chip above the Voice page; the same chip is in `snapshot-staged`, in a real draft.
- `launch-*` is Classic's opening.
- Many scenes (`chat-*`, `update-*`, `onboarding-*`, `tailnet-*`, `computer`, the command menu, the model picker) are
  drawn by the Rune app over Classic's window and here over Mission Control, or with the conversation alone. Their number is high for
  that reason only; what they are about was compared by itself, moved to the same place.
- `chat-long-draft`, `chat-context-banner` and `chat-steering-queue-default` show the message field here and leave the
  conversation over it empty. `settings-threads` has fewer rows: Classic's are left out. `mission-file` reads a file that
  only a developer has. `mission-dawn` is caught in its opening, so its number changes from run to run.
- Text is shaped and drawn by another engine (HarfBuzz and FreeType, against Rune's), so single pixels at the
  edges of letters always differ.

A number hides small things in a large picture. So on 2026-12-23 every pair was also searched for places of 20 pixels that differ
once blurred, and every settings page was measured line by line: nearly all lines stand on the very pixel row of the Rune app's.
That found, and the same day mended, a sent message narrower than it should be, controls a pixel off, a paper grain twice too
strong at one pixel a point, and small switches that were large on the Voice page.

## Results

<!-- parity: dev/parity --write -->
284 of 284 pictures drawn, mean difference 0.047; 0 missing.

| Scene | Difference |
|---|---|
| `look-wallpaper-dither-full` | 0.309 |
| `chat-question-one` | 0.187 |
| `chat-question-one-light` | 0.185 |
| `update-preview` | 0.141 |
| `update-downloaded-preview` | 0.141 |
| `update-all-card` | 0.136 |
| `update-all-outcome` | 0.134 |
| `update-toast` | 0.133 |
| `update-all-capsule` | 0.133 |
| `update-all-slow` | 0.133 |
| `update-all-offer` | 0.133 |
| `update-all-countdown` | 0.133 |
| `update-all-failed` | 0.133 |
| `update-downloaded` | 0.132 |
| `update-available` | 0.132 |
| `tailnet-offer` | 0.132 |
| `update-running` | 0.132 |
| `update-failed` | 0.132 |
| `tailnet-offer-connecting` | 0.132 |
| `update-downloading` | 0.132 |
| `chat-large-type` | 0.122 |
| `chat-charts-light` | 0.116 |
| `onboarding-providers` | 0.115 |
| `onboarding-agents-long` | 0.113 |
| `chat-charts` | 0.108 |
| `chat-long` | 0.107 |
| `chat-sign-in` | 0.107 |
| `onboarding-pairing` | 0.104 |
| `onboarding-memory` | 0.103 |
| `update-confirm-many` | 0.100 |
| `update-all-dialog` | 0.100 |
| `onboarding-toast` | 0.099 |
| `update-confirm` | 0.099 |
| `onboarding-projects-long` | 0.098 |
| `onboarding-projects` | 0.098 |
| `update-all-dialog-skipped` | 0.097 |
| `onboarding-agents` | 0.097 |
| `chat-diagram` | 0.097 |
| `chat-gate` | 0.096 |
| `onboarding-connect-access` | 0.096 |
| `chat-notes-light` | 0.096 |
| `look-wallpaper-ascii` | 0.096 |
| `chat-notes` | 0.095 |
| `onboarding-connect` | 0.092 |
| `chat-question` | 0.090 |
| `look-wallpaper-dither` | 0.084 |
| `chat-running` | 0.082 |
| `chat-cli-turn-open` | 0.081 |
| `automations-remove` | 0.081 |
| `computer` | 0.081 |
| `settings-threads` | 0.080 |
| `chat-long-draft` | 0.080 |
| `mission-keys-light` | 0.077 |
| `chat-light-theme` | 0.075 |
| `orchestration` | 0.075 |
| `mission-keys` | 0.075 |
| `chat-secret` | 0.075 |
| `onboarding-projects-loading` | 0.074 |
| `chat` | 0.074 |
| `chat-cli-turn` | 0.072 |
| `command-menu` | 0.070 |
| `chat-steering` | 0.070 |
| `continue-on-menu` | 0.069 |
| `continue-on-menu-failed` | 0.069 |
| `continue-on-moved` | 0.068 |
| `chat-secret-fields` | 0.068 |
| `continue-on-menu-blocked` | 0.064 |
| `chat-menu` | 0.063 |
| `model-picker-matrix-light` | 0.061 |
| `chat-cli-turn-live` | 0.060 |
| `chat-context-banner` | 0.059 |
| `chat-steering-queue-default` | 0.058 |
| `mission-file` | 0.056 |
| `model-picker-matrix` | 0.055 |
| `chat-lamplight` | 0.055 |
| `chat-commentary-live` | 0.054 |
| `model-picker-large-type` | 0.054 |
| `appearance-translucent` | 0.053 |
| `mission-listen-long` | 0.052 |
| `context-meter` | 0.052 |
| `memory-remove` | 0.051 |
| `mission-listen-long-light` | 0.049 |
| `mission-read-light` | 0.049 |
| `mission-read` | 0.049 |
| `model-picker-effort` | 0.048 |
| `look-wallpaper-scanlines` | 0.048 |
| `look-wallpaper-halftone` | 0.048 |
| `mission-table` | 0.047 |
| `model-picker` | 0.046 |
| `disconnected` | 0.044 |
| `mission-dawn` | 0.043 |
| `automation-form` | 0.042 |
| `mission-round-many` | 0.041 |
| `mission-round-many-light` | 0.041 |
| `appearance-large-type` | 0.041 |
| `mission-desk-agents-wide` | 0.038 |
| `goals` | 0.038 |
| `plugin-consent-light` | 0.038 |
| `mission-desk-computers-wide` | 0.038 |
| `mission-desk-computers-slim` | 0.037 |
| `mission-desk-routines-slim` | 0.036 |
| `mission-sidebar-many` | 0.036 |
| `mission-broken` | 0.036 |
| `appearance-select-open` | 0.036 |
| `profile-pickers` | 0.034 |
| `mission-round-picture` | 0.034 |
| `skills` | 0.034 |
| `mission-many` | 0.033 |
| `mission-desk-usage-light` | 0.033 |
| `mission-light-sidebar-peek` | 0.033 |
| `update-all-settings` | 0.033 |
| `mission-desk-activity-light` | 0.033 |
| `mission-desk-bell` | 0.033 |
| `mission-light-now` | 0.033 |
| `mission-sidebar-peek` | 0.033 |
| `plugin-settings-light` | 0.033 |
| `mission-ahead` | 0.032 |
| `mission-light-sheet` | 0.032 |
| `mission-desk-activity` | 0.032 |
| `mission-desk-agents-light` | 0.032 |
| `mission-desk-computers-light` | 0.032 |
| `mission-now` | 0.032 |
| `mission-desk-agents` | 0.032 |
| `mission-ahead-calendar` | 0.032 |
| `mission-ledger-past` | 0.032 |
| `mission-desk-usage` | 0.032 |
| `mission-desk-routines-light` | 0.032 |
| `plugin-settings` | 0.031 |
| `mission-sheet-picture` | 0.031 |
| `mission-desk-agents-alone` | 0.031 |
| `mission-desk-computers` | 0.031 |
| `mission-desk-browser-light` | 0.031 |
| `mission-drawer` | 0.031 |
| `mission-desk-routines` | 0.031 |
| `mission-desk-computers-alone` | 0.031 |
| `mission-desk-routines-alone` | 0.030 |
| `mission-light-sidebar` | 0.030 |
| `mission-desk-browser` | 0.030 |
| `settings-updates` | 0.030 |
| `operator-inspector` | 0.030 |
| `mission-talk-busy` | 0.030 |
| `mission-change-light` | 0.030 |
| `providers-large-type` | 0.029 |
| `computers-sync-notes` | 0.029 |
| `computers-agent-links` | 0.029 |
| `computers-sync` | 0.029 |
| `mission-afar` | 0.029 |
| `mission-sidebar` | 0.029 |
| `computers-sync-restart` | 0.029 |
| `mission-ask-many-light` | 0.029 |
| `mission-ask-many` | 0.029 |
| `mission-desk-browser-page` | 0.029 |
| `computers-both-connected` | 0.029 |
| `mission-talk-no-account` | 0.029 |
| `mission-talk-light` | 0.029 |
| `computers` | 0.029 |
| `mission-ask-answered` | 0.028 |
| `mission-live` | 0.028 |
| `mission-sheet-decision` | 0.028 |
| `computers-default-pref` | 0.028 |
| `mission-overview` | 0.028 |
| `mission-plain` | 0.028 |
| `mission-light` | 0.028 |
| `mission-light-result` | 0.028 |
| `computers-remote` | 0.028 |
| `appearance` | 0.028 |
| `mission-light-ledger` | 0.028 |
| `settings-nav` | 0.028 |
| `look-wallpaper-scene` | 0.028 |
| `mission-talk` | 0.027 |
| `settings-search` | 0.027 |
| `computers-linked` | 0.027 |
| `computers-linked-pairing` | 0.027 |
| `providers-catalog` | 0.027 |
| `plugin-consent` | 0.027 |
| `extensions` | 0.027 |
| `mission-ask-change` | 0.027 |
| `mission-error-light` | 0.027 |
| `mission-change` | 0.027 |
| `mission-ask-write` | 0.027 |
| `computer-big` | 0.027 |
| `mission-round` | 0.027 |
| `mission-ledger-all` | 0.027 |
| `mission-error` | 0.026 |
| `mission-sheet-long` | 0.026 |
| `providers-cli-install` | 0.026 |
| `mission-ask-approval` | 0.026 |
| `skills-editor` | 0.026 |
| `mission-live-profile` | 0.026 |
| `computers-pairing` | 0.026 |
| `mission-sheet-result` | 0.026 |
| `computers-light-paired` | 0.026 |
| `mission-ahead-planet` | 0.025 |
| `mission-profile` | 0.025 |
| `mission-first-day-providers` | 0.025 |
| `mission-ledger` | 0.025 |
| `mission-first-day-projects` | 0.025 |
| `providers-cli` | 0.025 |
| `mission-round-ask` | 0.025 |
| `mission-hover` | 0.025 |
| `mission-refused` | 0.025 |
| `mission-nova` | 0.025 |
| `mission-stands` | 0.025 |
| `mission-round-end` | 0.024 |
| `mission-change-undone` | 0.024 |
| `providers` | 0.024 |
| `mission-later` | 0.024 |
| `mission-first-day-memory` | 0.024 |
| `mission-dense` | 0.024 |
| `mission-talk-fold` | 0.024 |
| `mission-listen-who` | 0.024 |
| `mission-changed` | 0.024 |
| `mission-one` | 0.024 |
| `usage-compactions` | 0.023 |
| `usage-history` | 0.023 |
| `mission-ahead-quiet` | 0.023 |
| `operator` | 0.023 |
| `mission-research-sheet` | 0.022 |
| `mission-look` | 0.022 |
| `mission-work` | 0.022 |
| `automations` | 0.022 |
| `memory` | 0.022 |
| `memory-draft` | 0.021 |
| `mission-morning` | 0.021 |
| `profiles-holds` | 0.021 |
| `mission-rest-broken-light` | 0.021 |
| `mission-research` | 0.021 |
| `permissions` | 0.021 |
| `operator-config` | 0.021 |
| `traces` | 0.021 |
| `mission-planets` | 0.021 |
| `profile-unsaved` | 0.021 |
| `mission-talk-first` | 0.021 |
| `mission-rest-broken` | 0.020 |
| `mission-dense-overview` | 0.020 |
| `profile-soul-copy` | 0.020 |
| `mission-rest-light` | 0.020 |
| `mission-rest` | 0.020 |
| `settings` | 0.020 |
| `voice-hud` | 0.020 |
| `mission-listen` | 0.019 |
| `voice-talk` | 0.019 |
| `plugin-list` | 0.019 |
| `operator-logs` | 0.019 |
| `mission-could-come` | 0.019 |
| `memory-supermemory` | 0.019 |
| `voice-settings` | 0.019 |
| `profile-editor` | 0.019 |
| `voice-dictating` | 0.018 |
| `mission-listen-on` | 0.018 |
| `files` | 0.018 |
| `mission-first-day-no-projects` | 0.018 |
| `keys` | 0.017 |
| `mission-rest-away` | 0.017 |
| `mission-first-day-light` | 0.017 |
| `mission-rest-offline` | 0.017 |
| `operator-extensions` | 0.017 |
| `usage` | 0.017 |
| `mission-first-day-agents` | 0.017 |
| `mission-rest-point` | 0.017 |
| `mission-desk-routines-bare` | 0.017 |
| `mission-begun` | 0.017 |
| `projects` | 0.016 |
| `mission-stands-point` | 0.016 |
| `profiles` | 0.016 |
| `mission-desk-agents-bare` | 0.016 |
| `mission-desk-browser-bare` | 0.016 |
| `mission-first-day` | 0.016 |
| `notifications` | 0.015 |
| `mission-rest-next` | 0.015 |
| `mission-empty` | 0.015 |
| `operator-setup` | 0.015 |
| `mission-rest-still` | 0.015 |
| `mission-none` | 0.014 |
| `hooks` | 0.014 |
| `mission-desk-activity-bare` | 0.013 |
| `mission-now-quiet` | 0.013 |
| `computers-light` | 0.013 |
| `mission-desk-computers-bare` | 0.012 |
| `mission-rest-empty` | 0.011 |
| `chat-viewer` | 0.010 |
| `mission-mute` | 0.010 |
| `loading` | 0.008 |
| `mission-dawn-alone` | 0.006 |
<!-- end of parity -->
