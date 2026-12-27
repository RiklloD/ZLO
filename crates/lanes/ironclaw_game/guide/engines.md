# Other engines

`action=setup` writes the plugin; `zlo/game.json` says how the game starts. All plugins work only in development builds, link only to this computer and only when ZLO asked for it.

**Godot 4.** Switch on *ZLO Bridge* under Project Settings → Plugins. `ZLO.tune("Jump/height", 12.0)`, `ZLO.event("hit", "…")`. Entities: the group `zlo`, else every visible node with a script. State to go back to: nodes of the group `zlo_state`, kept by their exported variables or by `zlo_save()` / `zlo_load(state)`. Launch: `godot --path .` (add `--headless` for tests without a window). Scenes are named by path: `action=scene name="levels/arena.tscn"`.

**Bevy 0.16.** `src/zlo_bridge.rs`, behind the cargo feature `zlo`; its head says what goes into `Cargo.toml`. Entities are those with a `Name`. `Tunes::get("Jump/height", 12.0)`. State: insert a `ZloState { save, load }`.

**Unity 2021.3+.** `Assets/ZLO/ZloBridge.cs`, compiled in the editor and in development builds. `action=play`, then the person presses Play in the editor. `ZLO.Tune("Jump/height", 12f)`, `[ZloEntity]` on a behaviour, `IZloState` for state.

**Unreal 5.** `Plugins/ZloBridge`; the project has to be a C++ one. `UZloBridgeSubsystem::Tune(TEXT("Jump/height"), 420.f)`, actor tags `zlo` and `zlo_state` (its `SaveGame` properties are kept).

Input can be pressed for the game in a browser, in Godot and in Bevy. In Unity and Unreal use computer use for that.
What an engine cannot do it leaves out of `caps` in `action=status`.
