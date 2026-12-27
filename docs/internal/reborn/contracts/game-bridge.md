# Contract: the Game Bridge

**Status:** first version, 2026-12-27 · **Port:** `ironclaw_product_contracts::games::GameBridge` ·
**How it came to be:** [`docs/internal/plans/2026-12-27-game-sky.md`](../../plans/2026-12-27-game-sky.md)

A game under development runs on the person's computer, linked to ZLO. Agents reach it through one
tool (`zlo_game`), the person through the desktop app's game sky, and both act on the same running
game.

## Owners

| Part | Owner | Never does |
|---|---|---|
| Launching, the link, the recording, moments, feel, laboratory, speed, variants, design, assets, the plugins | `crates/lanes/ironclaw_game` | Bind a listener, call a model, draw anything |
| The tool, whose thread calls and in which folder | `ironclaw_orchestrator::games` | Know what a game is |
| Asking before an action that changes something | `ironclaw_assistant::orchestration::tools` (`GameAction::reads_only`) | Ask for looking |
| The app's routes and the game's two | `ironclaw_webui::games` | Decide what an action means |
| Wiring | `ironclaw_composition::modules::games` | Own any of the above |
| The game sky and the studio | `tools/ironclaw_blood/app/games/` | Keep state the engine does not have |

## Routes

| Route | Who | What |
|---|---|---|
| `GET /api/webchat/v2/games?after=&wait_ms=` | the app, operator only | every game, answered when something moved past `after`, or after 20 s |
| `GET /api/webchat/v2/games/{id}?after=&wait_ms=` | the app, operator only | one game in full |
| `POST /api/webchat/v2/games/act` | the app, operator only | `{"action", "game"?, …}`, answered with the action's document |
| `GET /api/webchat/v2/games/{id}/frame?client=&after=` | the app, operator only | the newest picture past `after` |
| `GET /api/webchat/v2/games/{id}/file?path=` | the app, operator only | a picture or sound of the game's folder |
| `POST /api/game/link` | a launched game | what it has to say; the answer is what it shall do, and waits for it |
| `POST /api/game/link/frame` | a launched game | a line of JSON, then the picture |

## The link

ZLO launches the game with `ZLO_GAME_LINK=<url of the link>` and `ZLO_GAME_KEY=<key>` in its environment
(and `ZLO_GAME_PLAYER`, `ZLO_GAME_SEED`); a page gets port and key as `?zlo=<port>.<key>`. A game started any other
way finds neither and does nothing.

A message is `{"key", "up": [...], "wait_ms"?}`. Each entry of `up` carries its kind in `t`: `hello`, `perf`, `event`, `input`,
`snap`, `params`, `selected`, `scene`, `status`, `reply`, `variant`, `try`, `bye` (`live::Up`). The answer is
`{"down": [...]}`: what was asked of the game meanwhile. Only a message with `wait_ms` takes it, and waits up to 20 s for
something. The game answers each with a `reply` of the same `id`, `ok: false` when it cannot do it. `hello` names what it can do (`caps`):
the app offers only that.

Pictures (JPEG or PNG) are sent only while somebody watches or a recording needs its one a second.

## Invariants

1. **Only this computer.** The link answers a loopback peer alone, and only with the key of a launch that still runs. A launch's
   key ends with it (`410`, and the plugin stops asking). The answer lets any page read it, because the key alone opens it: no
   cookie and no bearer is looked at.
2. **Nothing of it ships.** The plugins do nothing without a key. The web one is a script tag a release leaves out, Godot's and
   Unity's do nothing or are not compiled outside development builds, Bevy's is a cargo feature, Unreal's module is a developer tool.
3. **A repository decides what "Play" runs, so the person sees that command** before it runs the first time and again whenever it
   changes (`confirm_launch`). An agent's call is approved like any other command of that agent.
4. **Every action that changes something asks** as that agent's other calls do. Looking (`GameAction::reads_only`) does not.
5. **Nothing outside the game's folder** is read or written. Links are followed before that is judged.
6. **A replay says what it proved.** `same: false` names what came out differently. `compared` says what was looked at: `state`
   (with the events), or only `events` when the game tells no state.
7. **The laboratory says what it is.** Its numbers come from the game's own rules played by simulated players, with the interval that
   goes with the number of matches. It never claims that something is fun.
8. **What was applied is read back.** `tune_apply` finds the number in the source, writes it, reads the file again and answers with file
   and line, or says that it did not find it.
9. **The design is the person's.** An agent proposes a rule or records a decision; a rule whose files changed is in doubt until somebody
   confirms it (`rule_confirm`).
10. **Files, not a database.** Moments, findings, variants, design, art direction and origins live in the game's `zlo/` folder and
    travel with its repository. ZLO keeps `<ZLO home>/games/games.json` (which games, which commands were confirmed). The recording is
    memory, bounded in bytes, and is gone when the game ends; what is worth keeping is kept as a moment.
11. **Games do not cross a link between computers.** `zlo_game` is refused over a peer link, because it acts in this thread's folder.
12. **Divergence is told only between copies of the same game.** A variant beside the source differs on purpose.

## What a game must tell

| Told | Then ZLO can |
|---|---|
| nothing but the plugin | hold, step and slow down time, show and record it, measure frames, press keys |
| `entities` | point at things, inspect them, highlight them |
| `snapshot` and `restore` | scrub back, replay, moment tests, keep its place through a reload |
| `ZLO.tune` around a number | turn it while playing, write it to the source |
| `ZLO.event` | the timeline, comparing replays, telling the agent what just happened |
| `zlo/sim.mjs` (or a command) | the laboratory |
| `shared` | find the frame in which two players' worlds came apart |

The guide agents read (`action=guide`) is `crates/lanes/ironclaw_game/guide/`; its examples are the template in `templates/arena`.

## Limits

12 clients at once; 48 MB of snapshots and 24 MB of pictures a client; 6 000 events; 200 000 simulated matches and 30 minutes a run;
8 MB a message.

## Compatibility

The routes and the tool are new; an older app never asks for them, and a newer app on an older engine says that this ZLO knows no games
(`404`). A plugin in a game's folder is brought up to date by the next launch (`setup::refresh`), and the engine ignores fields it does not
know. Removing the crate and its module takes the feature away and leaves every `zlo/` folder as it is.
