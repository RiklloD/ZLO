# What the Blood app has and the Rune app has not

Until the evening of 2026-12-23 the Blood app was to be the Rune app in another language. Since then it is where Mission
Control goes on. What is new stands here, so that nobody takes it for a mistake of the port. Differences that are no
additions are in [known-gaps.md](known-gaps.md).

## The day

`app/mission/day.blood`, `T`. A hairline along the foot of the garden with now on it. Behind now lies what came in, each result
a light where it came: read (its planet's colour), new (white), waiting on the person (lime), broken (red). Ahead of it lie
the days to keep (rings) and what runs by itself (strokes). The way back grows shorter the further it goes, so the last hours
have most of the line and a week still ends on it. The stretch the person was last away for is lit.

At rest it takes no room. Under the pointer, or with `T`, it rises, and Nova's place tells of the nearest light; a press or
`Enter` goes there, the arrows go from light to light. With `T` it begins at the first thing that came in while the person was
away. Up close it speaks of that planet alone. The garden does not move for it.

Over the risen line lies what is at work, a bar in its planet's colour from when it began until now, the four that have been at it
longest. A planet under the pointer keeps its lights and the others dim.

`T` and `Q` are also first letters: another letter within a second makes them the beginning of what is written to Nova.

- It needs a week of put-away work: each computer's ledger is read on a connection, 40 rows, and again when something was
  put away.
- It is in every picture of the garden at rest, so their numbers in [visual-parity.md](visual-parity.md) are a little above what differs otherwise.
- Scenes: `mission-day`, `-open`, `-ahead`, `-planet`, each with `-light`.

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
end is chosen on the day's line: now is pulled ahead with the pointer, or `Q`, the arrows and `Enter`. The command menu has "Quiet for
an hour" and "Quiet until tomorrow morning"; the bell's panel shows it and ends it, and so does a second `Q`. The lantern
is turned low while it lasts and the title bar says until when. Everything is still shown in the garden.

When the time is up, one notification says what came in and what waits, and a press on it sets out on the walk through it. Nothing
is said when nothing came in or when the person is there anyway.

- It is this app's own, kept in its preferences (`mission_quiet_from`, `mission_quiet_until`), so it outlives a restart. Another
  computer or the phone knows nothing of it.
- It is "Stay quiet" of the bell's panel with an end: both go through `zlo.mission.presence`.
- Scenes: `mission-quiet`, `-choosing`, `-now`, `-bell`, each with `-light`.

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

## On the way

An agent that ran several turns while nobody looked said several things, and its sheet showed the last. What came out before that
stands above it now, under "On the way", with its time, the first of it first. Read once, it is gone; "Show the work" has all of it.
Nova reads the same of a project (`mission_read`).

- The engine keeps one line for every finished turn already (`orch_outcomes`). The map carries what is newer than the person's last look,
  six at most and how many more there are (`earlier`, `earlier_more`), from the last 30 days. It used to read every line ever written to
  find the last of each thread; now it reads those last ones and what is newer than 30 days.
- Scene: `mission-way`, with `-light`.
