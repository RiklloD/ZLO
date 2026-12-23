# Mission Control, the garden: feature inventory

Part one of Mission Control: its state and live data, the 3D garden, the names in it, the hands and keys on
it, the title bar and what lies over the garden by itself (keys, drawer, opening). The left bar is in
`mission-desk.md`, the right pane and Nova in `mission-pane.md`.

Rust paths are under `tools/ironclaw_rune/app/src/mission/`, Blood paths under
`tools/ironclaw_blood/app/mission/`. Statuses: UNEXPLORED, INVENTORIED, IN_PROGRESS, IMPLEMENTED, TESTED,
PARITY_VERIFIED, BLOCKED. "Compared" means laid beside the Rune app's picture of the same scene and looked at.

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| G-01 | The store: the last map, local changes over it, escalation, stacks | `model.rs` | `zlo.client.mission` | `model.blood` | @G01 |
| G-02 | Several computers' maps merged into one | `model.rs` (`merge`), `live.rs` | G-01 | `model.blood` (`merge`), `live.blood` | @G02 |
| G-03 | Reads, the hint stream, a skipped revision reads again, retries | `live.rs` | client, crew | `live.blood` | @G03 |
| G-04 | Every change sent to its engine; a refusal said once with a way to retry | `live.rs`, `phrase.rs` | G-03 | `live.blood`, `phrase.blood` | @G04 |
| G-05 | Linked computers' own connections | `remote/peers.rs`, `live.rs` | `zlo.computers.peers` | `peers.blood` | @G05 |
| G-06 | A linked computer's last map kept on disk | `kept.rs` | G-02 | `kept.blood` | @G06 |
| G-07 | Placement: orbits, bearings, seats and slots kept, moons and what folds | `sky.rs` | prefs | `sky.blood` | @G07 |
| G-08 | The glazes, picked by name and kept | `glaze.rs`, `command.rs` | prefs | `glaze.blood`, `command.blood` | @G08 |
| G-09 | How work is said: lines, standings, spans | `words.rs` | G-01 | `words.blood` | @G09 |
| G-10 | The garden itself, one lit scene per pixel | `orrery/orrery.wgsl`, `scene.rs`, `pack.rs` | host patch 0003 | `assets/shaders/`, `orrery/pack.blood`, `orrery/scene.blood`, `stage.blood` (`paint`) | @G10 |
| G-11 | The camera: one flight from garden to planet to moon | `orrery/flight.rs`, `lens.rs`, `glide.rs` | G-07 | `orrery/flight.blood`, `lens.blood`, `glide.blood` | @G11 |
| G-12 | What stands there: matter, light, inlays, moons, pebbles, lines, sparks | `orrery/cast.rs` | G-11 | `orrery/cast.blood` | @G12 |
| G-13 | Which names are read, and where | `orrery/labels.rs`, `names.rs` | G-12 | `orrery/labels.blood`, `names.blood` | @G13 |
| G-14 | The opening: lantern, light over the sand, planets, then words; "Waking ZLO" | `orrery/dawn.rs`, `stage.rs` (`first_light`) | G-10 | `orrery/dawn.blood`, `stage.blood` (`first_light`) | @G14 |
| G-15 | Scroll in and out, one level a pull; sideways circles; mouse notches | `stage.rs` | G-11 | `stage.blood` (`wheel`) | @G15 |
| G-16 | Pinch | `stage.rs` | G-15 | none | @G16 |
| G-17 | Drag circles and tips, coasts, rests where no planet is hidden | `stage.rs`, `orrery/rig.rs` | G-11 | `stage.blood`, `orrery/rig.blood` | @G17 |
| G-18 | The pointer leans the camera; what it is on rises and is named | `stage.rs`, `names.rs` | G-12 | `stage.blood` (`moved`, `point`) | @G18 |
| G-19 | Press: enter a planet, open a project or task, its history, one place back on bare sand | `names.rs`, `stage.rs` | G-13 | `names.blood`, `stage.blood` | @G19 |
| G-20 | Right click: open, mark read, settle, keep | `names.rs` | `zlo.pop` | `names.blood` | @G20 |
| G-21 | The lantern: a press opens Nova's conversation, it leans to who it attends, rings while thinking | `nova.rs`, `orrery/cast.rs` | Nova | `stage.blood`, `orrery/cast.blood` | @G21 |
| G-22 | Every key | `input.rs` | G-19, pane, Nova, desk | `input.blood` | @G22 |
| G-23 | The sheet of keys (`?`) | `keys.rs` | G-22 | `keys.blood` | @G23 |
| G-24 | Title bar: crumbs, sections, keys, history | `titlebar.rs` | frame | `titlebar.blood` | @G24 |
| G-25 | The drawer of folded projects | `drawer.rs` | G-07 | `drawer.blood` | @G25 |
| G-26 | Settling, by hand, by the clock, all at once; undo; keep | `settling.rs`, `mod.rs` | G-04 | `settling.blood`, `mission.blood` | @G26 |
| G-27 | The keyboard's walk and what the numbers mean | `index.rs` | G-07 | `index.blood` | @G27 |
| G-28 | The command menu's view of the map | `command.rs` | `zlo.command` | `command.blood` | @G28 |
| G-29 | At rest nothing runs; nothing runs in a window nobody sees | `stage.rs`, `input.rs` (`poll`) | G-10 | `stage.blood` (`settle`, `paint`) | @G29 |
| G-30 | Reduced motion: everything is where it goes | `stage.rs` | prefs | `stage.blood` (`frame`) | @G30 |
| G-31 | The garden without the shader | none | G-11 | `flat.blood` | @G31 |
| G-32 | Glass: panes that let the garden's light through | `optics.rs` | host | `optics.blood` (`glass`) | @G32 |
| G-33 | First day: setting ZLO up beside the garden | `setup.rs`, `onboarding/` | `zlo.welcome` | `setup.blood` | @G33 |
| G-34 | Pictures of the day: every scene of this part | `fixtures.rs`, `chrome_scenes.rs`, `dense.rs` | | `scenes/mission*.blood` | @G34 |
