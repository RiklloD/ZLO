# macOS

What the app does differently on macOS (Apple silicon), checked on macOS 27.2 on 2026-12-24, after
the parity work and under the official names. Rust paths are below `tools/ironclaw_rune/` at `7c5f9287b`, Blood paths below `tools/ironclaw_blood/`. "Host check" is `dev/host-check`: the
real window code in a window that is never shown.

| ID | Feature | Rune source | Blood implementation | Status | Tests | Visual verification | Remaining gaps |
|---|---|---|---|---|---|---|---|
| MAC-01 | Toolchain, build, scripts | `bundle.sh` | `bootstrap.sh`, `check.sh`, `dev/snap`, `dev/live`, `dev/apart` | TESTED | `./check.sh` |  | 16 kB in `~/.cache/blood` whatever the cache settings |
| MAC-02 | Transparent title bar, real traffic lights at 16, 17 | `app/src/main.rs` (`Chrome`), Rune's `traffic_lights.rs` | `host/host_mac.m` | TESTED | Host check: after opening, a resize, a new title, light, a zoom | the real window, 2026-12-23: lights, sidebar button and corners in place | Full screen not tried: for a person |
| MAC-03 | The app draws no buttons and no resize edges | `app/src/window_frame.rs` | `WindowFacts.framed`, `app/frame/view.blood` | TESTED | Host check | pictures | |
| MAC-04 | Dragging the title bar moves the window | `.window_drag()` | `Act.MoveWindow`, `performWindowDragWithEvent:` | TESTED | Host check: only the app's title bar moves it; macOS is handed the press it began with, once, and nothing after the button was let go | | The window following the hand is macOS's own part; for a person |
| MAC-05 | Double click on the title bar follows the system's setting | Rune's `double_click_action` | `Act.TitleTwice` | TESTED | Host check: "None" and "Maximize" | | "Fill" zooms, as in Rune |
| MAC-06 | The window opens where it was left; a first launch fills the free screen | `app/src/window_state.rs` | `app/frame/stand.blood`, `zlo.host.opening` | TESTED | `stand_tests.blood`, host check, `dev/window-check` | the real window, at its saved frame | `window.json`, the Rune app's own file |
| MAC-07 | The red button puts the window away, the Dock brings it back, Quit quits | `App::keep_running`, `on_reopen` | `closeWindow:`, `patches/0010-ui-mac-host.patch` | TESTED | Host check: the button does not quit; what the Dock calls brings the window forward | | The click itself not tried |
| MAC-08 | Menu bar: app, Edit, View, Window | `app/src/workspace/keys.rs`, Rune's `default_macos.rs` | `host_mac.m`, `app/frame/menubar.blood` | TESTED | Host check: lines, order, keys, picking; `menubar_tests.blood` | | Three titles differ on purpose: "New Thread", "Toggle Right Pane" and "Toggle Workspace Panel" name parts of Classic, so their keys are called "Talk to Nova", "Toggle Activity" and "Toggle History", which is what they do in the garden. "New Thread in Current Profile", "New Side Chat" and "Mission Control" are Classic's alone |
| MAC-09 | Command shortcuts | `workspace/keys.rs` | `ui.Mods.cmd` is Command here and Ctrl on Linux | TESTED | `menubar_tests.blood`, `dev/live` | | |
| MAC-10 | Right and middle button, Control-click, keys held while the pointer moves | Rune's `host_events/pointer.rs` | patch 0010 | TESTED | Host check | | The middle button and the keys held on a move are not covered by it |
| MAC-11 | Dark and light, less motion and less transparency as the system asks, changing while it runs | `app/src/design/look.rs` | `zlo.host.facts`, `State.follow_system` | TESTED | `stand_tests.blood` | pictures of both | The switch while a window is open not seen |
| MAC-12 | Text weight; every line where the Rune app has it | Rune's `raster/macos/smoothing.rs` | patch 0010, `ink_weight`; patch 0012 (lines as far apart as the font says, not its leading twice); patch 0017 (the baseline by the family's own height, in whole pixels); patch 0022 (icons without the weight of text) | PARITY_VERIFIED |  | Ink of the same words against the Rune app's picture: within 0.3 % dark on light, 1.4 to 4 % light on dark; widths within a pixel. Of 160 lines of text on ten pages 138 stand on the very pixel rows of the Rune app's, the rest a pixel or two off; an icon is the same to the pixel. See "Beside the Rune app" | Curves are not compared pixel by pixel. Before patch 0012 the last line of a wrapped text was missing in 39 of the scenes |
| MAC-13 | https | `reqwest` with rustls | `tls/tls_shim.c`, Network.framework | TESTED | `dev/tls-check` (16 cases), `--stress` under the address and thread checkers | | See below |
| MAC-14 | Computers' tokens in the login Keychain | `client/src/keychain.rs` | `client/keychain.blood`, `keychain_mac.c`, service "ZLO" | TESTED | `dev/keychain-check` with a throwaway item; `dev/takeover-check`: a token saved by the version before is read without a question, also after going back; `dev/two` pairs a computer through the app | | An ad-hoc signed build is a stranger to the items of the build before it: macOS asks once per item |
| MAC-15 | Settings folder, words, opening links and files | `client/src/os_words.rs`, `app/src/system.rs` | `prefs.blood`, `os_words.blood`, `open` in `app/engine/system.blood` and `app/mission/made.blood` | TESTED | `client` tests; `dev/first-day` with a stand-in for `open`: the right address, and the notice when nothing opens it |  | Nothing real was opened: it would come up on the person's screen. "Show in Finder" is in Classic's side panes only |
| MAC-16 | The @ menu's file listing cannot be led out of its folder | `client/src/file_index.rs` | `/.vol/<device>/<inode>` in `file_index.blood` | TESTED | `file_index_tests.blood` | | Volumes without it fall back to comparing paths |
| MAC-17 | App bundle and its installer | `bundle.sh`, `install_app.sh` | `bundle.sh`, `install_app.sh`: ZLO.app, `com.numoh.desktop`, icon, assets, the engine beside it, the Rune app's words for each permission and one more for the local network; signed with the Apple Development identity, or ad hoc when that is allowed | TESTED | `dev/bundle-check`: names, seal, icon, assets, drawn from any folder, installed over an older app, over one that runs, and all refusals; the installed app's signing requirement is the same, letter for letter; `dev/engine-check` and `dev/first-day` drive it | the pictures of that | Not notarised. Needs macOS 15, the Rune app 13 |
| MAC-18 | Dock icon | `bundle.sh` | the bundle's; outside one `assets/icon.png` | TESTED | `dev/bundle-check`: ten sizes, the largest the drawing itself | | The Dock's own picture of it is for a person |
| MAC-19 | The garden's shader in Metal | `app/src/mission/orrery/orrery.wgsl` | `patches/0011-ui-mac-shader-element.patch`, `assets/shaders/orrery.metal` made by `dev/metal-shader` | PARITY_VERIFIED | `dev/metal-shader --check` in `check.sh`; Metal's API and shader validation say nothing | Five `mission-*` scenes at 2880 x 1800 beside the Rune app's: where only the shader paints, the same picture to the pixel or within 1 of 255 | See below: what it costs in a visible window is not measured yet |
| MAC-23 | The garden rests while nobody can see the window | Rune's `occlusion` | `blood_ui_window_shown`, `host_mac.m` hears `NSWindowDidChangeOcclusionState` | TESTED | `dev/garden-cost` with the screen asleep: no painting, no processor time | | |
| MAC-24 | Motion nobody steers is drawn 60 times a second on a 120 Hz screen | `ambient_fps(60)` in `app/src/main.rs` | `PACE_MS` in `app/mission/stage.blood` | TESTED | `stage_tests`: of 120 turns a second 60 step the garden, all 120 within two seconds of a touch; `resting_tests`: 30 where only light runs and planets turn, whoever types | | For the garden, the one large picture; the small loops have a pace of their own (`patches/0041`). `dev/power` says what it takes |
| MAC-25 | Notifications, a press on them, their buttons | `app/src/alerts/macos.rs` | `host/notes_mac.m`, `app/notices/notify.blood` | TESTED | `notify_tests.blood`; host check against a center that only writes down: leave asked for once, words, replacing by tag, buttons, a press on it and on a button, put away without one, shown with ZLO in front | | Never shown by macOS: the person's leave for ZLO carries over, how it looks is for them. The Rune app sets no number on the Dock icon, nor does this |
| MAC-20 | Translucent window | `app/src/backdrop.rs` | `zlo_mac_see_through` in `host/allow_mac.m`, `Palette.shell`, `over_shell`, `veil` | TESTED | Host check: the window is not opaque and nothing solid lies under the picture; `mac_tests`: the fills over a black desktop, a window that opened solid stays so | `appearance-translucent` | The desktop behind it was never seen: that needs an unlocked screen and a person |
| MAC-21 | Input methods, dictation, VoiceOver | Rune | Blood's own (`shell_mac.m`, `a11y_mac.m`); patch 0030: a container is no button without a name | TESTED | Host check: an unfinished word is heard and the chosen one typed, a dead key and its letter come once, the list of candidates stands at the caret; `flow_tests`; `names_tests`: every control on thirty screens has a name |  | For a person: VoiceOver's voice, macOS's own dictation, a real keyboard's dead keys |
| MAC-22 | SnapShots, starting the engine, native previews | `snapshot/`, `native_view/`, `service.rs` | `app/mac/snaps.blood`, `host/snap_mac.m`; `app/engine/` (ENG-01 to ENG-12) | TESTED | `snaps_tests`, host check, `dev/engine-check` | `snapshot-staged`: the chip as in Rune's `snapshot-chip`; `settings-snapshots` | No SnapShot of another app's window was taken: it needs Screen Recording. Native previews stand in Classic's side pane only |
| MAC-26 | Open at login | `app/src/login_item.rs` | `app/general/startup.blood`, the LaunchAgent `com.numoh.desktop`, as ever | TESTED | `startup_tests.blood`; `dev/bundle-check` presses the switch in the bundled app, on and off, and reads the file |  | A login itself was not tried |
| MAC-27 | Glass: panes over the garden, menus, a picture over the blurred window | `mission/optics.rs`, `design/look.rs`, Rune's backdrop blur | patch 0021, `Palette.clear`; solid where "Frosted menus" is off or the Mac asks for less transparency | PARITY_VERIFIED | Blood's `frost_tests` and `gpu_abi_tests` on this Mac; `stand_tests` | `mission-sheet-decision`, `mission-drawer`, `mission-keys`, `mission-look`: the pane's ground within 1 of 255 of the Rune app's, its rim within 6 on the sides | The rim's top edge is lighter than the Rune app's (88 for 63). One soft shadow under a pane where the Rune app has two |
| MAC-29 | Soft ends of lists; soft shadows under the garden's names; words that shrink with a pressed button | Rune's scroll fade, `text_shadow`, press scale | patches 0019, 0020 and 0018 | TESTED | Blood's `ends_tests` and `text_shadow_tests` on this Mac | `mission-ledger-all`, `mission-sheet-picture`, `mission-talk`; names in every `mission-*` | A press was not felt with a hand |
| MAC-28 | Files dropped on the window; a pinch | `chat/view.rs` (`on_drop_files`, `on_drop_hover`), `mission/stage.rs` (`on_magnify`) | `host/hands_mac.m`, `app/mac/hands.blood` | TESTED | `hands_tests`; host check with a made-up drag and a made-up pinch | `dev/first-day`: a dropped file in the draft, the camera at the planet after a pinch | Finder's own drag and real fingers were not tried. Files go to the conversation in front, wherever in the window they are let go; Rune takes them over the conversation only |

## Beside the Rune app

Every scene but one draws (`snapshot-chip` puts the chip on the Voice page; the same chip is in `snapshot-staged`): 284 pictures at two
pixels a point against the Rune app `7c5f9287b` (`--at 3`, nobody's preferences). The mean difference is 0.048, on Linux it was
0.047; over Mission Control alone 0.026 and 0.027. All were looked at in pairs. What stays visibly different is what
[visual-parity.md](../visual-parity.md) lists: scenes the Rune app draws over Classic, made-up names and dates.

What is left of real differences is small and comes from code both systems share: corners a little tighter than the Rune app's,
plates on glass mixed for its mean colour (a few steps of 255), things at a fraction of their strength a little brighter (the
window blends in linear light), the marks of profiles lit from above instead of from the side, a table two points lower under its
heading. (The five glyphs of the left column, a point too far apart on that day, stand right since. Of 18 icons enlarged, 18 stand on
the Rune app's pixels; the two buttons in the title bar have a third, fainter pixel inside their outline.)

Hairlines of buttons, segments, fields, selects, tables, blocks of code, dialogs and notices are one pixel on a Retina screen, as in
the Rune app. The garden stands on the same pixels; the four points it was short of at the foot came from comparing with the Rune
app's very first frame, and are gone. The paper of Lamplight has the Rune app's mean and spread at two pixels a point (28.5 and
5.28 for 28.4 and 5.28).

A window on macOS hears of each next frame from the screen; one without a screen hears of none. Until this day a menu opened in a
driven run stood still while fading in. `--snap` and `--drive` now draw for as long as something moves. That the screen gives those
frames to a real window was seen for the garden, not yet for a menu.

On 2026-12-24, after the parity work: 284 pictures again, mean 0.048. Against the table of the day before only two moved, `mission-keys`
and its light twin (0.025 to 0.089, two keys more: the day and the quiet), and every garden by 0.002 (the day's line at its foot). Looked at
in pairs, that found two differences no number showed, both mended: what a search in the settings found stood as large as the
page's name with the icon between the lines, and names in code had colours of their own.

Later that day what had been written on Linux ran here for the first time: rings, embers, "On the way" and the fading edges in
Metal, reading a long conversation back, "Copy" on a right press, SVG and AVIF. Only SVG had to be mended: macOS's drawer
reads a style sheet in part and paints a red box for a picture that is not inside the file (`host/pictures_mac.m`).

## Taking over from the Rune app

The same bundle id, signed by the same identity, gives the same signing requirement, letter for letter, for the window and for the engine.
macOS keeps permissions, Keychain items and folder bookmarks by it. `dev/takeover-check` shows it with two programs signed so:
the second reads the token and opens the folder of the first, the first reads what the second wrote, and one signed by nobody is
refused. The windows macOS remembers for the Rune app (`com.numoh.desktop.savedState`) do not disturb: the window opens at the
frame in `window.json`. What stays outside a HOME of one's own is macOS's cache of compiled shaders, one for each bundle id.

## The garden

`orrery.wgsl` is the Rune app's file and stays the only text a person edits. `dev/metal-shader` turns it into Metal
with naga 30, the translator the Rune app uses at run time. Metal compiles it in about 0.35 s the first time and
keeps the result for later launches. Until it is there the floor is bare, as on Linux.

On this Mac (measured off-screen, 600 paintings each): 4.1 ms of GPU time a painting at 2880 x 1800, 7.5 ms at
3840 x 2400; the rest of the frame 2 ms and 3.5 ms (glass: [performance.md](../performance.md)); under 0.1 ms on the processor to hand it over. So a 60 Hz
picture has room to spare at both sizes, a 120 Hz one at the first only. At rest nothing is painted.

macOS needed no counterpart of the old Linux patch that watched descriptors: Blood's host there already waits on
descriptors.

## https

Secure Transport was written first and never compiled. It cannot stay: it ends at TLS 1.2 (asking for 1.3 answers
-9830, a server that speaks only 1.3 refuses it with -9836) and is deprecated. CFStream uses it underneath.
Network.framework speaks 1.3 but takes over no open socket. So the socket Blood opened only says where to
connect; it is hung up and the system connects once more. A connection costs one extra round trip.

Network.framework reads a connection that was cut off as ended. An answer that names its length or comes in
chunks, as all of the gateway's do, is still seen to be cut short; one that ends with the connection is not.
`dev/tls-check` has the case and says so.

Certificates are always checked: chain, dates, name, and that the check ran at all; nothing is remembered from
one connection to the next. The one way to add an authority is a weak function the command-line probe
overrides (`probe/anchor.c`); the app contains its empty form.

## In the real window

`dev/window-check` opens the bundled app for a few seconds with a home and an engine of its own, and only when
nobody has touched the Mac for ten minutes. On 2026-12-23, and again behind the lock screen on 2026-12-24, it stood at its saved
frame, with the lights where the Rune app has them, and used 20 ms of processor time in 4 s at rest. What needs a hand on the mouse, the
keyboard or the screen is in [mac-by-hand.md](../mac-by-hand.md), for a person.
