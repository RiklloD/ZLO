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
