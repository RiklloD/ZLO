# What the Blood app has and the Rune app has not

Until the evening of 2026-12-23 the Blood app was to be the Rune app in another language. Since then it is where Mission
Control goes on. What is new stands here, so that nobody takes it for a mistake of the port. Differences that are no
additions are in [known-gaps.md](known-gaps.md).

## The light

Settings, Appearance, Tone picks between two lights since 2026-12-30: Warm, which is the default, and Normal, the light before it
(`Prefs.tone`, `app.tone` for agents). `Palette.tone` runs from 0 (Normal) to 1 (Warm), so a change crosses over as a theme does; a colour of
the light has one value for each (`Palette.lamp`), and the shader tells the tone by the lamp's blue (`amber`). Change one tone and the other
stays as it is.

Warm is the light of the film made of the garden (`~/Videos/zlo-teaser` on fedora). The lamp's light is `WARM` in
`app/mission/orrery/cast.blood`, linear 1 : 0.64 : 0.32 (it was 1 : 0.79 : 0.54), and the sand in `orrery.wgsl` has a sand's own colour, so the
two make 1 : 0.49 : 0.16 on the floor; the film has 1 : 0.48 : 0.17. The floor is as bright as before, because names are read on it.

- The lantern's paper is rolled off by its strength, never colour by colour: red stops first that way, and amber turns yellow.
- ZLO's own two themes have a warm pair in `kit/themes.blood` (`WARM`): brown-black and cream where the plain ones are grey. Every other theme
  keeps its colours in both tones; only the garden's light changes there.
- Lime, red and the ember are the same as before. Rings of progress stay cream, to be told from an ember.

## The timeline

`app/mission/timeline.blood`, `ledger.blood`, `day.blood`; `T`, `⌘J`, or the sign at the title bar's right end. One pane beside the garden
holds all there is to say of time, from top to bottom:

1. **What could come next:** one step in each profile where nothing goes on, three at first; at a planet all of its own. A press writes it
   on the line, addressed. "Not this" sends it away for good.
2. **Coming up:** the person's next three days to keep and the next run of a routine, the nearest one lowest, next to now.
3. **Now**, with what is at work, three of it before the whole garden, and quiet for a while.
4. **What came in**, the newest first: what is still in the garden (new white, waiting lime, broken red) in one list with all settled
   work, back to the first, read a page at a time and searched there.

A fine rail runs down it with a sign for each thing. The stretch the person was last away for is lit; with `T` the pane opens on the
first thing in it that is not read. Up and Down go along the list and `Enter` opens what they are on; the planet of it answers in the garden.

It is a sidebar, not a sheet: it stays while the person goes from planet to planet and tells of the one they are at, a sheet lies over it,
and Nova goes on speaking beside it. `T`, the sign, the cross or Escape puts it away; bare sand and the wheel only step back in the garden.
In a narrow window, where it covers the garden, going anywhere puts it away.

It took the place of three things on 2026-12-24, after the person had used the app for a morning: the history, a line of lights along the
foot of the garden, and the next steps under Nova's resting sentence. The line rose under the pointer, and at that edge of the screen a hand
is on its way to the Dock or the taskbar. **So nothing of the garden's may answer at the window's lower edge, and at rest there is nothing
but the garden, one sentence and two quiet words.**

`T` waits 160 ms, and like `Q` it is also a first letter: another one within a second makes the two the beginning of what is written to Nova.

- A row says when its work came in, not when it was put away. A computer with more to tell is known only down to its oldest row, as before.
- The Rune app has the history alone in this place, and up to three next steps in Nova's words, at rest and at a planet.
- Scenes: `mission-time`, `-planet`, `-search`, `mission-could-come`, each with `-light`; `mission-ledger`, `-all`.

## Setup, and Nova's own model

Setup asks for an AI account and for the model Nova runs on, and finds or postpones the rest: [onboarding.md](onboarding.md).
Her model is hers alone (Settings → Providers, *Nova's model*); the Rune app ran her on ZLO's default or on whatever the
Default profile used. This computer's name is changed in Settings → Computers.

## Connecting apps

- **One press on Connect** installs a plugin, opens its service's sign-in page in the browser and waits until the person is back
  (`app/plugins/connect.blood`). Giving up takes away what that press installed, and nothing else.
- **The catalog has groups and a search**, with what most people look for first (`app/plugins/catalog.blood`).
- **A service that wants an app registered first** says so in place: Connect opens the form with the redirect address to give it
  (`app/plugins/client.blood`), both in the catalog and on an installed plugin.

## One movement

- **A scroll or a pinch goes on by itself** once it has gone three tenths of the way (`COMMIT`), at the speed it has. Until 2026-12-24
  the camera stood still for an eighth of a second to see whether the hand had let go, and then flew the rest: a zoom in two halves. It
  follows the hand through a short spring, so the steps a scroll comes in are not seen. Less than that far, it still goes back.
- **A planet's own turn** is one number for the shader (`u_rune.spin`), not a byte of each body: 256 steps were three jerks a second. What
  moves because of work begins and ends softly (`pace`).
- **On Linux a large garden is painted with fewer pixels while the camera flies** (`sharpness`): 21 to 28 ms at 2880x1800 on an Intel
  Arrow Lake chip is more than a sixtieth of a second. It is sharp again as it arrives.

## Reading a conversation from its end to its beginning

`app/chat/past.blood`, `client/transcript/pages.blood`. The Rune app shows the newest 200 messages, and older ones only when a search
leads there. Here the page before is read as the person comes near the top of what is there: in the sheet, the whole conversation and
the talk with Nova. What is under the eye stays where it is. A quiet line at the top says that it reads, that it could not
("Try again"), or "This is where it began".

- **Home** reads as far as the first message and stands there; End on the way turns back. A search result reads back to its
  message. Find in a conversation goes on reading while it is open, and its count has a `+` until it has been through all of it.
- **What is far from the reader is let go** and read again when they come back: at most 4,000 messages are held, at the end of a
  conversation 1,200. Between what is held around the reader and the newest messages may be a place with "Reading the messages
  between".
- **A fork is cut where it was pressed** in a conversation that is only partly read: the prompts before are counted first. The
  Rune app counts from the oldest message it shows.
- Selected text is never let go, and nothing is while a search is on its way.
- Scenes: `chat-past`, `-failed`, `-began`, `-gap`, `mission-talk-past`, each with `-light`. [performance.md](performance.md) has the numbers.

## Names keep off Nova's words

`app/mission/orrery/labels.blood`. The place Nova's words take is given away before any planet's name is, so a name that would hang
into them stands beside or over its planet. The garden does not move for it. The same goes for a line that passes over the talk
("Settled …"). The Rune app writes a name over the sentence when a planet with a ring comes to the front. Scene: `mission-ringed`,
with `-light`.

## Quiet for a while

`app/mission/quiet.blood`, `Q`. Until a time the person names no notification comes, and nothing left waiting is sent after them. The
end is chosen in Nova's place: `Q`, or a press on it beside now in the timeline, then the arrows and `Enter` or the words under it. The
command menu has "Quiet for an hour" and "Quiet until tomorrow morning"; the bell's panel shows it and ends it, and so does a second `Q`. The lantern
is turned low while it lasts and the title bar says until when. Everything is still shown in the garden.

When the time is up, one notification says what came in and what waits, and a press on it sets out on the walk through it. Nothing
is said when nothing came in or when the person is there anyway.

- It is this app's own, kept in its preferences (`mission_quiet_from`, `mission_quiet_until`), so it outlives a restart. Another
  computer or the phone knows nothing of it.
- It is "Stay quiet" of the bell's panel with an end: both go through `zlo.mission.presence`.
- Scenes: `mission-quiet`, `-choosing`, `-bell`, each with `-light`.

## How far it is

An agent that writes itself a list of steps (Claude's to-dos, Codex's plan, ZLO's own `plan_update`) says by it how far it is. Its
moon wears a ring that closes as the steps are done, a piece for every step where there is room to tell them apart. A project whose
own agent has no list, or is through with it, is as far as the tasks it gave out. The ring has the lantern's light; lime where the
work waits on the person at that step, red where something in it broke. What says nothing of itself has no ring.

The line under the name says it first: "3 of 7 · Running cargo test", "2 of 5 tasks". The same words stand under Working in the side
panel and on the page of agents. The sheet lists the steps (`app/mission/steps.blood`): done, under way and for how long, to come; of
a long list the part it is at. Nova knows it too: "3 of 7 steps done, for 4 min at: Writing the parser".

- The engine keeps it in memory for as long as the turn lasts and stores nothing (`WorkPlan` in `mission.rs`, `MissionHintBus`); it
  travels in the map and with each hint of what a thread does. An older engine sends none, and nothing is drawn.
- A plan of more than 4 KB from one of ZLO's own agents is not shown: its reply keeps only the beginning, and half a list would say
  it is nearly done.
- Scenes: `mission-far`, `-planet`, `-moon`, `-sheet`, each with `-light`.

## Many at once

Hints that come within a quarter of a second go out as one frame. It used to carry the words of only the last thread, and its number
looked to the app as if some had been missed, so with several agents at work the whole map was read again and again. A frame now says
which revisions it stands for (`from`) and what every thread in it did (`also`).

## "This", said to Nova

Turning to Nova (`/`, the lantern, her key, or words addressed to her) takes the camera out to the whole garden, and what the person
had before them went with it: "how is this going?" was a question about nothing. She is now told what they came from: the open sheet's
project or task, else the project or planet the camera was at. The writing line says it, "About Map layout engine"; one press makes it
about everything again. It is gone when the talk closes.

- It goes with `mission/nova/thread` (`from`), is held by the engine in memory for half an hour, and stands in what Nova reads before
  each message ("THE PERSON CAME TO YOU FROM"). Work on a linked computer is found there. Nothing is said of a profile that is private
  to her, nor in a run the person did not start.
- An older engine ignores it; an older app says nothing of a place.
- Scene: `mission-talk-about`, with `-light`.

## Pictures and files, said to Nova

The line takes what a composer takes: a picture or files pasted, or dropped on the garden, stand in the words as
chips (`Bar.files`; the files of the line go under `zlo.compose.files.LINE` until it is known who they are for).

- To Nova they go with the message into her thread, by its composer's own path.
- To a profile (`@`) they go with the start (`MissionStartRequest.attachments`), and the work is called after the words
  beside them. The computer in use, when it is this one, copies them by path; every other gets their bytes, 10 MB in all.
- Nova hands them on: `mission_start` and `mission_tell` take along what the person just sent, or the ones she names in
  `files` (`nova_tools/files.rs`). Only what was sent to her thread goes, never a path someone wrote in a message.
- Files do not wait. For a computer that is away they are refused with a word, and stay on the line.

## Work that may hang

An agent that is stuck looks like one that works: it was only found by opening it. It is now an ember in the garden, its line says why,
and Nova names it at rest ("Backtest 12 months has been silent for 24 min") and in her answers. Three things count:

- nothing came from it for 5 minutes while it thinks or writes, or for 20 while a tool runs;
- its last twelve calls were the same three or fewer, with nothing written, edited or finished in between;
- it has been at one step of its plan for an hour.

Waiting on purpose is none of these (for the person, for helpers, a command that sleeps). Its sheet offers the two things there are to
say: what is holding you up, and stop there and tell me what you have.

- The engine keeps when each agent was last heard and its last calls, in memory (`WorkPulse`, `MissionHintBus`), and tells of an agent that
  goes on with the same once a minute. App and Nova judge by the same numbers (`QUIET_MODEL_MS`, `QUIET_TOOL_MS`, `LONG_STEP_MS` in
  `nova_tools/words.rs`, repeated in `client/mission.blood`).
- A night asleep is no silence: the engine counts by a clock that stops with the computer, and the app moves what it heard when its own
  two clocks come apart.
- Reading one file in parts and tools that do not say what they are about are not counted as repeats.
- Scenes: `mission-ember`, `-planet`, `-sheet`, each with `-light`.

## Where the work runs

Three hosted runtimes are known, each apart from the program of the same
vendor on a computer:

| Hosted runtime | Local one | Said as | Where a person takes it over |
|---|---|---|---|
| `codex-cloud` | `codex` | Codex cloud | its thread in Codex |
| `claude-cloud` | `claude-cli` | Claude cloud | its session at claude.ai/code |
| `antigravity-cloud` | `antigravity` | Antigravity cloud | its conversation in Antigravity |

A number behind the id (`claude-cloud-2`) is another account. None of them
is on a list to pick from: `client/orchestration_route.blood` takes them out
of every catalog, whatever the engine lists.

An open planet summarizes its active work by computer and by cloud.
Project and task sheets name the program, model and location when known.
Cloud work stays under the planet that owns it. A linked computer can
start cloud work, so the sheet can name both the computer and the cloud.
The moon caption names the cloud only while work runs there.

The [Garden placement policy](garden-placement.md) describes how Nova
and a profile request a hosted checkout. A hosted project with no first
turn says “Not started yet”. The map alone cannot tell why it waits.

A sheet of hosted work also says what the person has to do with it:

- While it runs: where to look at it or take it over.
- When it is over: that ZLO has not checked the result, and that its changes
  are in the cloud and not in the local folder.
- When it stopped: the engine's reason in full, then where to look before
  sending it on. A run that was never sent ("Nothing was sent…") has no such
  line. Retry is offered but Enter does not take it: a run ZLO lost sight of
  may still be going.

The engine cuts every outcome to 280 characters, so this advice is the app's
own. It names the vendor's place, not the one session: the map carries no
link or id for it.

Use the scenes `mission-cloud-planet`, `mission-cloud-sheet`,
`mission-cloud-stopped` and `mission-cloud-agents` to check the views.

### The Cloud switch

A profile's settings have a Cloud group: one switch, what stands in its way,
and, before the first yes, what it means in full. The Profiles page offers
one yes for all that only wait for it. The switch is saved at once and is no
edit of the profile (`app/profiles/cloud.blood`). An engine without the
routes shows nothing. What it sets up: `garden-placement.md`. Scenes:
`profile-cloud` and `profiles-cloud`.

## On the way

An agent that ran several turns while nobody looked said several things, and its sheet showed the last. What came out before that
stands above it now, under "On the way", with its time, the first of it first. Read once, it is gone; "Show the work" has all of it.
Nova reads the same of a project (`mission_read`).

- The engine keeps one line for every finished turn already (`orch_outcomes`). The map carries what is newer than the person's last look,
  six at most and how many more there are (`earlier`, `earlier_more`), from the last 30 days. It used to read every line ever written to
  find the last of each thread; now it reads those last ones and what is newer than 30 days.
- Scene: `mission-way`, with `-light`.

## Automations that run a script

An automation can run a short program in Blood in place of a prompt (`docs/internal/plans/2026-12-25-blood-scripts.md`). It asks no
model unless the script wakes its agent. The form has a choice for it at the top, "Ask an agent" or "Run a script": the program, what
the compiler says about it by line, and one line with what it may reach ("Runs commands · api.github.com · your inbox"). The engine works
out both for the same preview that checks a cron, once the typing has rested for 0.7 s.

- **When** has three more choices: "When a turn ends", "Only when I run it", and for scripts "Every N seconds", from 5. A prompt keeps its
  minimum of a minute.
- **The card** says "Runs a script", and its name opens the program and the runs, newest first: how each ended, what it handed over, logged
  or failed with, and whether it woke its agent. Looks with nothing to report are one row with their number. The runs are read when the
  card opens, with the page, and every 2 s only while one is running. After 3 failures in a row the card says that it paused itself.
- **What it may reach** is read from the program by the engine. An entry the program does not spell out (any website, a tool whose name it
  works out) was given by the agent that made it; an edit here keeps it (`zlo.automation_script.extra`).
- **An engine from before** refuses the schedule kind `manual`. The page tries that when it is read (`zlo.client.schedules.knows_scripts`)
  and offers neither scripts nor the new choices of when.
- **A notice from a script** carries its own title and words, in the desktop's notification, the bell and the Notifications page.
- Code: `app/automations/script_form.blood` (the form's half), `app/automations/runs.blood` (the open card). Scenes: `automations-script`
  and `automation-form-script`.

## Games

Ctrl+G (⌘G on a Mac), the gamepad in the garden's title bar, or "Games" in the command palette lead to a second solar system: a sky of its own
in a cooler light, where each planet is a game being made on this computer. What it is for, and what was judged and rejected, is in
[the design note](../plans/2026-12-27-game-sky.md); what the engine promises is in [the contract](../reborn/contracts/game-bridge.md).

- **The sky** (`app/games/sky.blood`) is drawn with the garden's own rig and shader. A planet's moons are variants, findings and moments
  that wait, two to four of each. Enter goes to a planet, then into its studio; Ctrl+P plays it at once. The light in the middle makes a new
  game (`maker.blood`). The garden itself gained nothing at its lower edge.
- **The studio** (`studio.blood`): the picture in the middle, the line to say something under it (`screen.blood`), then time, events and
  console (`clock.blood`), the panes on the right (`panes.blood` and the file of each), and the same panes as rows under the game in the left
  column (`side.blood`).
- **The picture** is asked for as soon as the last one was drawn, about 28 a second, and is one image that changes, so nothing is laid out
  again for it. Hands go to the game as they come (`hands.blood`): a key as pressed and let go, the pointer as a part of the picture.
- **Letting go of a key** was never told on Linux by Blood's `ui`; `patches/0040-ui-linux-key-releases.patch` adds it for X11 and Wayland.
- **An engine from before** answers `404`: the sky then says that this computer's ZLO knows no games yet.
- **A command a repository brought** is shown whole and asked about before it runs, and again when it changes.
- Shortcuts in the studio: Ctrl+P hold and go on, Ctrl+R again from the start, Ctrl+D keep this moment, Ctrl+I point, Ctrl+Enter only the game,
  Ctrl+0 the source and Ctrl+1 to 9 the variants, ← and → a step while it is held, Esc back.
- Scenes: `games`, `games-near`, `games-none`, `games-new` for the sky; `games-play`, `-point`, `-feel`, `-variants`, `-moments`, `-findings`,
  `-lab`, `-design`, `-art`, `-speed`, `-players`, `-about`, `-rest`, `-wide`, `-events` for the studio; each also with `-light`.

## Usage: cost and tokens of every computer

An engine reads only the CLIs' records on its own computer. Until 2026-12-27 the page showed the answer of the computer in use as if it were
the whole, so work done on another one was missing from it.

- **Cost and Tokens** ask the computer in use and every other saved one at the same time and add the answers up (`usage.everywhere`,
  `spent.Digest.of`). Limits stay those of the computer in use.
- **What is counted is said**: "From MacBook and Fedora" under the figure, and for one that is asleep or does not answer "Studio is not
  counted: …". The page fails only when none answers.
- **Two engines on one home folder** (dev and installed) send the same `homeId` and count once. An engine from before sends none and is counted.
- Scene: `usage-computers`.

## Nova runs the app

"Make it darker", "add OpenRouter", "stop asking me before every command", "update the Mac": Nova does it, on the computer it is for. She
still does no profile's work.

- Two tools: `mission_settings` reads and changes every setting there is (`settings_tools/`, the same keys other agents have with
  `zlo_settings`), `mission_app` does what is no setting (`nova_tools/app.rs`: plugins, skills, keys, agent programs, updates, computers, a
  project's name and model). A profile's setting changes on every computer that has it, its folder on one.
- The person's own message is their word: no card follows, also for what other agents have to ask about every time. A run nobody started
  changes nothing. For something she owes she may not widen what agents may do, or install or remove anything, without a new message.
- **Not hers:** the value of a key, a sign-in, a consent (a plugin's, a cloud's), an approval, a pairing. She does the rest and opens the page
  on that one thing (`mission_present` show=settings; `app/mission/places.blood`). She also does not open a profile that is private to her,
  change her own, or send a kept key to a new address (`settings_tools/store.rs`, `by_hand`).
- "Change ZLO's settings" switched off in Permissions holds for her too.
- **A new feature has to be in her reach.** Two tests fail until it is, or until it says why not: `nova_reach_tests.rs` in `ironclaw_webui`
  for every operation the app can call (the game sky aside, whose work is its projects'), `asked_tests.blood` for every preference of the app.

## A project left to Nova

The person starts a project and does not come back to it before it is finished: merged and pushed, for code. Whoever starts it, by hand
or through Nova, she looks after it from its first message on (`orch_care`; `nova_tools/care.rs`, `prompts/looking_after.md`).

- When its agent stops or asks something, her model gets what the person said, the last answer, what git says and what she did so far, and
  decides one thing: tell it to go on, answer, wait, bring it out, finished, or back to the person. Fifteen seconds pass first, and three
  minutes when the person has just opened it: theirs is the first word.
- What the person said and what Nova made of it are told apart (`orch_nova_words`), here and in memory: "do not push" in a brief of hers is
  no wish of theirs.
- She waits only for what ZLO can see: an automation that will wake the project, or for half an hour other work in its profile. Else the
  project is told that nothing runs and goes on. A command left in the background keeps a Claude turn open while it prints, starts a
  process or computes (`claude/background.rs`), six hours at most.
- Finished work goes out in line (`nova_tools/shipping.rs`), one push at a time in a repository. The project that waited longest is told to
  merge its branch and every other finished one, test once and push once, after ZLO looked with `gh` that nothing from an earlier push still
  builds. One that was left out goes next. Nobody else is told to push.
- What Nova owes the person is kept (`mission_promise`, `orch_promises`): something to do once a project is over, ZLO is updated, a
  computer is back or a time came, and what came of every project she started. ZLO then wakes her in her conversation, and for half an
  hour she may act without a new message, except to delete a profile, remove a routine, or change what agents may do.
- She decides on the model she speaks with; where that cannot be asked, on the one that tells results.
- What she calls finished while git shows it is not out goes on once more. After thirty words of hers it is the person's to look at.
- Until then it is "Nova is seeing to it": no result, no question and no notice. At the end comes one result, in her words. What only
  the person can do waits for them as a question; whatever they write in it makes it hers again.
- Permissions, sign-ins and secrets stay the person's. Stop stays Stop. Her words go out under her name, and no answer of hers is kept as
  a decision of theirs.
- It settles by itself (`app.settle_hours` after it was read) once she called it finished, the person read what came of it after that, and git
  shows it on the main branch. What is not out yet stays (`NovaCare.left`); she looks again every half hour, so another project may ship it.
  A project without her settles by itself only when it changed no code; the rest is the person's to settle.
- Off: "Nova finishes your projects" in a profile (`managed_by_hand`), or "Take back from Nova" on one project. Never in a profile kept from
  Nova, for work in a vendor's cloud, or for what was there before, unless it is handed over ("Leave to Nova", or a word to her).
