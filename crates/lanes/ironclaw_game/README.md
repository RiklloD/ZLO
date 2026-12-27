# ironclaw_game

The Game Bridge: ZLO's side of a game under development. It launches the game, the game links to it, and agents (`zlo_game`)
and the person (the app's game sky) reach the same running game through it.

- **Family / layer:** `lanes` / `runtimes` · **Package:** `ironclaw_game`
- **Implements:** `ironclaw_product_contracts::games::GameBridge`
- **Used by:** `ironclaw_composition` (`modules/games.rs`) alone; the orchestrator and `ironclaw_webui` know the port
- **Design:** `docs/internal/plans/2026-12-27-game-sky.md` · **Contract:** `docs/internal/reborn/contracts/game-bridge.md`

## Want it when

You change how a game is launched, linked, held, recorded, measured or simulated, what ZLO writes into a game's `zlo/`
folder, or one of the plugins in `sdk/`. For the look of any of it go to `tools/ironclaw_blood/app/games/`.

## What lies where

| Path | Holds |
|---|---|
| `src/` | the bridge, a module a subject (`src/lib.rs` lists them) |
| `sdk/web`, `sdk/godot`, `sdk/bevy`, `sdk/unity`, `sdk/unreal` | the plugins, embedded and written into a game by `setup` |
| `templates/arena` | the playable beginning `new` makes |
| `guide/` | what agents read with `action=guide` |

## Rules

- **Only this computer.** Games reach it at `127.0.0.1` with a key made for one launch; the transport refuses every other peer.
- **A repository decides what "Play" runs**, so the person sees that command once and again when it changes (`play::allowed`).
- **Nothing outside the game's folder** is read or written (`project::inside`), and links are followed before that is judged.
- **Files, not a database.** What is worth keeping belongs to the game and travels in its repository. ZLO's own part is
  `<ZLO home>/games/games.json`. The recording is memory, bounded in bytes.
- A lock is never held over an `await`.
- `sdk/bevy` and `sdk/unity` are written against the versions their heads name; nothing here compiles them.

## Test

```sh
SKIP_FRONTEND_BUILD=1 scripts/dev/heavy cargo test -p ironclaw_game
```

`tests/bridge.rs` drives the bridge with a stand-in game over the real link. `node zlo/zlo-sim.mjs --runs 100` in a game made
with `new` plays the template's rules.
