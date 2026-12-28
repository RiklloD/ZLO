# Settings: General, Appearance, Threads, Permissions, Trace Commons, Usage, Notifications

Rust paths are under `tools/ironclaw_rune/app/src`, Blood paths under `tools/ironclaw_blood`. "Live" means driven in the
running app against an isolated gateway of its own (never the person's). "Picture" is `dev/parity`'s comparison with the
Rune app's screenshot of the same scene. IMPLEMENTED is written and checked by the compiler, TESTED has an automated test or
was seen working live, PARITY_VERIFIED was also compared with the Rune app side by side.

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| SET-01 | Page column, title, groups, rows, error and notice lines | `pages/common.rs` | kit | `app/pages/common.blood`, `controls.blood` | PARITY_VERIFIED | through the pages | Pictures of all seven pages; rows within 0 to 2 px | all | |
| SET-02 | Selects: opens on the picked line, arrow keys, scrolls when long | `pages/settings.rs`, `pages/settings/select_tests.rs` | `app/core/pop.blood` | `app/pages/controls.blood` | PARITY_VERIFIED | live | `appearance-select-open` | all | |
| SET-03 | "Settings for NAME" line over a computer's pages | `pages/target.rs` | gateway descriptor | `app/pages/target.blood` | TESTED | `target_tests` | `permissions` | all | Choosing another computer there comes with the computers area |
| SET-04 | Preferences file shared with the Rune app: same keys and values, only changed keys written | `design/prefs.rs` | file | `app/core/prefs.blood`, `general.apply` | TESTED | prefs tests; live, file read back after each change | | all | |
| GEN-01 | Open at login | `login_item.rs` | autostart file, LaunchAgent | `app/general/startup.blood` | PARITY_VERIFIED | `startup_tests`; live with an isolated `XDG_CONFIG_HOME`, file written and removed | `settings` | Linux live, macOS by tests | macOS not run |
| GEN-02 | Sign in automatically (GDM) | `login_item.rs` | `sudo`, `pkexec` | `startup.set_auto_login` | PARITY_VERIFIED | `startup_tests` (the file's text); live with a login file of the run's own and a played password window: dismissed, given, off again | `settings` | Linux | The computer's real login screen was never changed |
| GEN-03 | Updates of this computer: check, download, restart to install, turn on and off, status line, background look | `remote/updates.rs` | `/api/operator/update` | `app/general/updates.blood` | TESTED | `updates_tests`; live check with updates off | `settings-updates` | all | A real download and install was not run; rows of other computers and "all at once" come with the computers area (`updates.set_row`) |
| GEN-04 | Folders on this Mac | `pages/settings/folders.rs`, `folder_access.rs` | macOS open panel, security-scoped bookmarks | `app/mac/folders.blood`, `host/folders_mac.m` | TESTED | `app/mac/folders_tests` (real bookmarks), `dev/host-check` | `permissions` beside Rune's; `permissions-folders` | macOS | The panel itself was never opened. A list of its own (`folder-access-blood.json`): macOS ties a bookmark to the app that made it. The engine this app starts gets the folders (`dev/engine-check`, live) |
| GEN-05 | SnapShots | `snapshot/`, `pages/settings/snapshots.rs`, `chat/snapshot.rs` | macOS screen capture, accessibility | `app/mac/snaps.blood`, `host/snap_mac.m` | TESTED | `app/mac/snaps_tests`, `dev/host-check` (the keys) | `settings` beside Rune's; `settings-snapshots`, `snapshot-staged` | macOS | No window was ever captured: that needs an unlocked screen and somebody's window. Taken with no thread open it waits for the next one, since Rune's screen for a new thread is Classic's. Settings of its own (`snapshots-blood.json`), or both apps would answer the same keys |
| APP-01 | Colour scheme cards; System follows the desktop | `pages/settings/appearance.rs` | settings portal over `gdbus`; `defaults` on macOS | `appearance.blood`, `desktop.blood` | PARITY_VERIFIED | `desktop_tests`; live switch | `appearance` | Linux live | Following a change of the desktop was tested on the portal's lines, not on a real desktop; macOS not run |
| APP-02 | Light and dark theme | same | palettes | `appearance.blood` | PARITY_VERIFIED | live, saved | `appearance` | all | |
| APP-03 | Accent colour | same | palettes | `appearance.accents` | PARITY_VERIFIED | live, saved | `appearance` | all | |
| APP-04 | Wallpaper: painted sky (dusk in dark mode) and the scenes | `design/wallpaper.rs` | painter on the workers | `paint.blood`, `space.blood`, `wallpaper.blood` | PARITY_VERIFIED | `wallpaper_tests`; live | `look-wallpaper-*` | all | |
| APP-05 | Wallpaper from a picture or a folder | same | `zenity`, `kdialog`, `osascript`; image decoder | `picker.blood`, `wallpaper.load`, `pick_from` | TESTED | `wallpaper_tests`; live with a stand-in for `zenity` | live | all | HEIC can be picked and shows nothing, as in the Rune app |
| APP-06 | A folder moves on: "Next picture", with a new chat or every so often | same, `workspace/draft.rs` | timer | `wallpaper.rotate`, `reshuffle` | TESTED | `wallpaper_tests` (the order) |  | all | the shortest interval was not waited out live |
| APP-07 | Effect: dither, halftone, scan lines, ASCII | same | painter | `paint.effect` | PARITY_VERIFIED | `wallpaper_tests`; live | `look-wallpaper-*` | all | |
| APP-08 | Show on: window, sidebar, conversation | same | frame | `wallpaper.layer` | TESTED | live | live | all | |
| APP-09 | Opacity, Fill or Fit; repaints for a new size, density or theme | same | painter | `wallpaper.fits`, `Ink` | TESTED | `wallpaper_tests`; live | `look-wallpaper-*` | all | Over text a faint wallpaper is mixed in linear light and is a little lighter than in the Rune app |
| APP-10 | Paper texture, by itself with Lamplight | `design/paper.rs` | painter | `paper.blood` | TESTED | `paper_tests`; live | live, scene `look-paper` (the Rune app has no picture of it) | all | |
| APP-11 | Frosted menus | `design/look.rs` | blur of the renderer | `Palette.frost`, `kit/plate.blood` | PARITY_VERIFIED | live: saved, on and off side by side | as FEEL-04 | Linux, macOS | Blurs on Linux since patch 0007 ([feel.md](feel.md), FEEL-04) |
| APP-12 | Translucent window | `design/styles.rs`, `backdrop.rs`, `pages/settings/appearance.rs` | window blur | `kit/palette.blood` (`shell`, `over_shell`, `veil`), `host/allow_mac.m`, `general/appearance.blood` | TESTED | `app/mac/mac_tests`, `dev/host-check` | picture (fills within 2 of 255 of Rune's over black) | macOS | Never seen over a real desktop. Cards, rows and menus let it through; smaller plates (buttons, fields, chips) are solid where Rune's are washes |
| APP-13 | Reduce motion: System, On, Off | `design/motion.rs` | portal | `Look.reduced` | TESTED | `desktop_tests`; live, saved | `appearance` | all | |
| APP-14 | Battery saver: motion rests after 30 quiet seconds or in the background | `design/battery.rs` | | `quiet.blood` | TESTED | `quiet_tests` | | all | |
| APP-15 | Interface size | `pages/settings/appearance.rs` | `Look.scale` | `appearance.blood` | PARITY_VERIFIED | live, saved | `appearance-large-type` | all | |
| APP-16 | Conversation width | same | the conversation and its composer | `appearance.blood`, read by `app/chat/transcript.blood` and `app/compose/card.blood` | TESTED | live, saved | `appearance` | all | |
| APP-17 | Status bar | same | `app/frame/status.blood` | `appearance.blood` | TESTED | live | `appearance` | all | |
| APP-18 | Tune motion: figures behind the movement as knobs, Ctrl+Alt+Shift+K and the command menu; undo, presets, random, copy | `design/tune.rs`, `rune-knobs` | `kit/motion.blood` | `tune.blood`, `tune_view.blood` | TESTED | `tune_tests`; live | live | all | Knobs for what Blood's `ui` does not do: shrinking on a press, the time of the hover fade, growing from a smaller size, the blur's reach. The composer's dock has none either. Groups are tabs, not a searchable menu; "Pick a part" is left out, since every group tunes the whole window |
| THR-01 | Follow-ups: steer or queue | `pages/settings.rs` | preferences | `running.blood` | PARITY_VERIFIED | live, saved | `settings-threads` | all | |
| THR-02 | Signal Matrix model picker | same | preferences | `running.blood` | PARITY_VERIFIED | live, saved | `settings-threads` | all | The picker belongs to the composer's area |
| THR-03 | Mission Control: settle and park | `pages/settings/mission.rs` | preferences | `running.hours` | PARITY_VERIFIED | `running_tests`; live, saved | `settings-threads` | all | |
| THR-04 | Clean up empty worktrees | `pages/settings/worktrees.rs` | gateway | `running.blood` | TESTED | live with none to clean | `settings-threads` | all | |
| THR-05 | Idle compaction | `pages/settings/compaction.rs` | gateway | `running.blood` | TESTED | live: the engine's refusal shows | `settings-threads` | all | |
| THR-06 | Import terminal sessions: per program, keep up to date, import now, folders | `pages/settings/session_import.rs` | gateway | `running.blood`, `app/link/link.blood` | TESTED | `running_tests`; live with no program installed | `settings-threads` | all | |
| PER-01 | Approve tools automatically | `pages/settings/tools.rs` | gateway | `tools.blood` | PARITY_VERIFIED | live, read back | `permissions` | all | |
| PER-02 | Per tool: groups, plain words, Default, Allow, Ask, Off, locked ones | `pages/settings/tools.rs`, `pages/settings/tool_words.rs` | gateway | `tools.blood`, `tool_words.blood` | PARITY_VERIFIED | `tools_tests`; live | `permissions` | all | |
| PER-03 | Search and All or Changed | same | | `tools.blood` | TESTED | live | `permissions` | all | |
| TRA-01 | Trace Commons: enrolment, credits, held and submitted traces | `pages/settings/traces.rs` | gateway | `traces.blood` | PARITY_VERIFIED | `traces_tests`; live, not enrolled | `traces` | all | |
| TRA-02 | Authorize a held trace, open the account | same | gateway, browser | `traces.blood` | PARITY_VERIFIED | `traces_tests`; live against a played service (`dev/plays`) | `traces` | all | Never against the real Trace Commons |
| USE-01 | Limits per account with pace and countdown | `pages/usage.rs` | gateway | `app/usage/usage.blood` | PARITY_VERIFIED | `usage_tests`; live, empty | `usage` | all | |
| USE-02 | Cost: range, measure, chart, totals, breakdown | `pages/usage/history.rs` | gateway | `spent.blood` | PARITY_VERIFIED | `usage_tests`; live, empty | `usage-history` | all | |
| USE-03 | Compaction runs | `pages/usage/compactions.rs` | gateway | `compactions.blood` | PARITY_VERIFIED | | `usage-compactions` | all | |
| NOT-01 | List with titles, times and unread marks; other computers' too | `pages/notifications.rs` | gateway | `app/notices/notices.blood` | PARITY_VERIFIED | `notices_tests`; live | `notifications` | all | Other computers' lists come from `zlo.peers.Peer.notices` |
| NOT-02 | Open the thread, mark read, mark all read, archive | same | gateway | `notices.blood` | TESTED | `notices_tests`; live, read back | `notifications` | all | |
| NOT-03 | Delivery channels | same | gateway | `notices.blood` | TESTED | live | `notifications` | all | |
| NOT-04 | Notifications on the desktop, told once, none replayed at launch | `alerts.rs`, `alerts/linux.rs` | D-Bus over `gdbus`; `osascript` | `alerts.blood`, `notify.blood` | TESTED | `alerts_tests`, `notify_tests`; live on a private session bus with a stand-in service | | Linux live, macOS not run | They carry ZLO's name and picture but no desktop entry, which GNOME would drop when `gdbus` ends |
| NOT-05 | A press on one raises the window, opens its thread and marks it read | same | D-Bus; `patches/0003-ui-linux-activate.patch` | `notify.on`, `Act.Raise` | TESTED | `alerts_tests`; live: opened and read | | Linux | Raising was not seen under a real compositor. On macOS `osascript` cannot tell of a press |

## Left out

The app holds only the new interface; each of these changed nothing but the older one, Classic. Their values stay untouched
in the shared preferences file.

| Setting or scene | Why |
|---|---|
| Check spelling | Only Classic's composer and draft screen read it |
| New threads in their own worktree | Only Classic's screen for a new thread read this preference. "New projects in their own worktree" (THR-05) took its place: the engine keeps it, so it holds for what Nova starts too |
| Home screen: Mission Control or Classic | There is one home screen |
| Thread details: which rows show, Reset | Classic's card beside a conversation |
| Open in editor | Same card |
| Wallpaper on "Right pane" | Classic's pane of a conversation |
| Scenes `chat-wallpaper-*` | Pictures of Classic |
