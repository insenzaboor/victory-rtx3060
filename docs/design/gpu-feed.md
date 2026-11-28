# Keeping the card fed

Status: analysis from the logs of 2026-11-27. Three switches are built, all off
by default and all flippable with `VICTORY_AB`: `VICTORY_WIDE_OWN`,
`VICTORY_FRONT_PIECES` and `VICTORY_SUBMIT_AHEAD`. None of them has been run in
the game yet.

## The question

In every run the card is idle part of the time, waiting for the CPU. It is busy
25-66% of the time. The median frame is 85-110 ms, against roughly 10-25 ms of
the card's own work. The submitting thread (`victory-submit`, the line of
`queue/behind.rs`) prepares for about 60-75 ms of each frame. The goal is to
keep the card fed continuously, as the console does.

## Sources

All of these are `.err` logs in `logs/` plus the timelines in `runs/<name>/`.
Medians are taken over the walk, from 60 s after the first frame-rate line.

| Run | Settings that matter | Frame (median) |
|---|---|---|
| q15-layout-probe (best) | INPLACE=0, RELAY=2, ASYNC lane, JOIN_PARTS=8, CARD_STEPS=2, PORT_GUARD=1 | 88 ms |
| q22-maykzera-3060-2 | as q15 plus SUBMIT_FRAMES=2, JOIN_PARTS=16, WIDE_PRIORITY=1, RENDER_SCALE=0.5 | 103 ms (83 at p25) |
| q21-no-port1 | as q15 | 121 ms (short walk) |
| q16-wave-pairs | INPLACE=1, PORT_CONSTANTS=1 | 126 ms |
| q17-watch-reservation | as q16 plus WATCH_RESERVATION=1, SUBMIT_STAGES=1 (the old stages) | 205 ms |

`runs/q15-layout-probe/timeline.json` holds 629 ms of the walk at 220 s: about
8 frames, with the card's own timestamps for every one of its 103 submissions.
`runs/q17-watch-reservation/timeline.json` is the same kind of record.

## Where the CPU and the card serialise

### 1. One thread prepares everything, and it is never idle (the cause)

In q15, per frame (median):

- The lane thread worked 84.7 ms of an 88.2 ms frame (`submissions prepared by
  a thread of ours ... that thread worked`), which is 96%.
- The timeline says the same. `victory-submit` is inside a span for 605 of the
  629 ms, and the line was never empty.
- The card had nothing of ours queued for 27.8 ms a frame, and 26.4 ms of that
  fell while the submitting thread was working ("the card idle behind us").
  q22: 43.8 / 34.3 ms. q21: 57.4 / 40.3 ms.
- From the timeline's card timestamps: of 220 ms with the card idle, 200 ms
  (91%) came before the next submission had been sent at all. Only 20 ms came
  with the next submission already sent (driver and queue latency).

No other thread is close to busy. Over the same 629 ms in the timeline:

| Thread | Share busy |
|---|---|
| `victory-submit` | 96% |
| 8 `victory-list-*` (thin translation) | 40-46% each |
| `victory-relay` | 43% |
| `victory-aside` | 39% |
| `victory-heap-sync` | 22% |
| 6 `victory-wide-*` | 12-17% each |
| 3 `victory-land-*` | 13% each |

The 5900X therefore has well over half of its 24 threads to spare. The frame
time is the lane's time, and the card waits for the lane's next submission.
Every other point below matters only in so far as it adds to the lane's time.

What the lane does per frame (q15, the "preparing per frame" line):

| Work | ms a frame |
|---|---|
| lists' steps | 33.0 |
| — of which the refreshes of host copies | 19.4 |
| copies in the card's memory (`card_before`) | 16.2 |
| title bytes under flights' writes (`VICTORY_LATE_WAIT=2`) | 12.3 |
| planning steps done on the card | 6.6 |
| asking the write watch | 6.2 |
| the heaps' records and the sweep | 3.1 |
| sending | 2.5 |
| waiting for the heaps' records at the end | 1.4 |

The timeline shows how one frame is shaped. The first host submission of each
frame is large: 35 ms in the frame at 117 ms of the timeline. Of that, 13 ms is
refreshes ahead of writes, the big copies of the frame. The card stands idle
for about 25 ms of it. The rest of the frame is about 14 small submissions of
1-5 ms each, and the card finishes each one (median 1.4 ms) before the next
arrives.

### 2. The lane's own share of spread work, and helping in the wrong place

The lane spreads refreshes over the `victory-wide-*` threads (`shadow::wide`).
It does a third of that work itself: 567 of the copy refreshes in the
timeline, 103 ms, against 30-46 ms for each kept thread. Two patterns waste
it.

- **Nested helping.** While the lane waits inside a refresh's spread, it takes
  whatever job is first in the queue. Often that is another copy's whole
  refresh, which spreads again. The call cannot return until that job is done.
  In the timeline, 39 ms of the lane's refreshes ran nested inside another
  refresh's spread (about 5 ms a frame). One chain went 4 deep (8.1 → 7.5 → 5.9
  ms) while the card stood idle. The kept threads ran only 4-5 ms nested each.
- **Idle helpers inside spreads.** For 25% of the lane's time in its outermost
  spreads, no kept thread was busy at all (49.6 of 198.6 ms). For a further 18%
  only one was. The largest single cause is the front planning, described next.
- **Front planning over one list.** `Batch::refresh_front` ("refreshes in front:
  the steps gathered", renderer port #6) folds each list on a thread of its own.
  But one list of the frame's first submission holds most of the frame's
  steps. One such gathering took 25.05 ms on the lane with 0.9 ms of helper work
  beside it. Across the timeline, 29.9 of the 37.4 ms spent in these gatherings
  had no helper busy. This 25 ms is the first item of the timeline's critical
  chain.

### 3. Present gating (pipelining depth)

`VICTORY_SUBMIT_FRAMES=1` (the default) means a present returns only when the
present before it has been sent. In q15 the title's threads waited 34.6 ms a
frame at presents. In q22 (`SUBMIT_FRAMES=2`) they waited 0 ms, yet the frame
did not get shorter (79 ms of lane work a frame). This confirms that the lane
is the limit. A deeper line does not help until the lane takes less time per
frame than the title. From then on, it is what lets frame N+1's preparing
overlap frame N's card work.

### 4. Waits of the CPU for the card (fences, settles, flights)

- **q15, q21, q22 (INPLACE=0, relay):** almost none. The lane stood waiting for
  the card 0.0 ms a frame (median; p75 1.1). Settles numbered 0.04 a frame,
  waits for flights 1.3 ms a frame (of which "a fill of upload memory" was
  0.8), and the wait for the heaps' records at the end 1.4 ms. Nothing here is
  worth removing first.
- **q16, q17 (INPLACE=1):** real waits.
  - The lane stood waiting for the card 9-20 ms a frame in settles, for "title
    memory read" (0.5 a frame, a fill of upload memory) and "256 lists in the
    air" (0.04-0.08 a frame, the cap on lists in flight).
  - Waits for flights took 6.5-9.3 ms a frame, mostly "a fill of upload memory"
    reading what flights write ("not done on the card: a copy at its place in
    a list writes what it reads, or reads or writes what it writes").
  - The heaps' records wait at the end took 7-10 ms.

  These waits are provably needed as the code stands (the fill reads bytes a
  flight's shaders may still write). Removing them means doing those fills on
  the card (`card_steps` refuses them today).

### 5. Copy-back landing

With the relay, landing is off the lane. The relay thread lands 42 ms a frame
(merging 23 ms, spread over 4 land threads) and waits 36 ms with nothing to
land. The lane never waits for it in q15 (settles 0). The cost the lane pays
for flights in the air is item 1's "title bytes under flights' writes", 12.3 ms
a frame in q15 and 3-5.5 ms in the others. Making the line deeper adds flights
in the air, and so adds to that cost.

The timeline's chain shows one more effect: "the card was done, the wait not
over yet". That is 2.4 ms a frame (7.2 ms once), because the relay was still
busy "landing: read-backs, telling the title" (12 ms once) when the next flight
was done. The title is told later, but the lane is not held up by it.

### 6. Fixed costs per submission

The title makes about 29 submissions a frame, and the lane joins them into
about 15 host submissions (`VICTORY_JOIN_PARTS=8`). Those go out as about 30
driver batches. Several costs are paid once per host submission:

| Cost per host submission | ms a frame in total |
|---|---|
| asking the write watch (222 kernel askings over 1341 MB) | 6.2 |
| planning card steps | 6.6 |
| heaps round and sweep | 3.1 |
| heaps wait | 1.4 |
| the card-copy list (recorded, closed and sent on its own) | about 2.5 |
| sending | 2.5 |

That comes to about 22 ms a frame, or about 1.5 ms per host submission. The
driver call itself is cheap: `ExecuteCommandLists` has a median of 0.09 ms and
p90 of 0.27 ms, 2.4 ms a frame in all. The old q17 stage line credited 30-200
ms to "ExecuteCommandLists" because that stage held everything not otherwise
named. The full-coverage stages (`submit_stages.rs`, `VICTORY_SUBMIT_STAGES=1`)
have not been run yet. Turn them on in the next run.

## Ranked changes

The gains are for lane time per frame. While the lane is the limit, lane time
is frame time.

| # | Change | Expected effect | Cost and risk | State |
|---|---|---|---|---|
| 1 | Prepare ahead in the line: a helper refreshes the big host copies for submissions already waiting in the line, while the lane works on the one before | 10-25 ms a frame (the frame's first submission, about 13 ms of refreshes with the card idle, and the heavy refreshes after it) | High. Host copies, snapshots and the ranges flights write are kept per copy, not per submission ("one submission at a time from preparation to copy-back"). It needs a staging step that does not touch what an earlier submission, still being prepared, reads. | design only |
| 2 | Fewer host submissions: `VICTORY_MERGE_SUBMISSIONS=1` with `VICTORY_JOIN_PARTS=16` | 5-8 ms a frame (about 1.5 ms per host submission, 15 to about 10) | Low. Already built; A/B it. | exists |
| 3 | `VICTORY_WIDE_OWN=1`: a spread helps only with its own jobs while it waits | 2-5 ms a frame: the about 5 ms a frame of nested refreshes move to idle helpers, and the 4-deep chains go | Low. It changes only which thread runs a job. | **built** |
| 4 | `VICTORY_FRONT_PIECES=1`: front planning folds the lists in pieces of 1024 steps, not one list per job | Removes spikes of up to 25 ms on the frame's first submission. About 1-3 ms a frame on average (29.9 ms of 37.4 had no helper). | Low. The joined spans and runs are proven equal by test. | **built** |
| 5 | `VICTORY_FILL_PLAN=1`: card-step planning without the dependency search for read-only fills | Up to about 5 of the 6.6 ms a frame | Low. Already built (7ec40ad0). It is read once, not through `VICTORY_AB`, so compare it run against run. | exists |
| 6 | `VICTORY_SUBMIT_AHEAD=1`: one more frame in the line before a present returns | Under 3 ms now (lane at 96%). It frees the title's 35 ms a frame of present waits, and it is what overlaps frame N+1's preparing with frame N's card work once items 1-5 bring the lane under the title. It also gives item 2 more to gather. | Low. q22 ran `SUBMIT_FRAMES=2`. It adds flights in the air, and so title bytes under flights' writes (item 1 of the findings). | **built** |
| 7 | `VICTORY_HEAPS_EARLY=1`: the heaps' records begun as the lock is taken | 1.4 ms a frame (q15) to 7-10 ms (q16, q17) | Low to medium (see its doc comment). Already built; A/B it. | exists |
| 8 | INPLACE=1 runs only: fills of upload memory under flights' writes done on the card | 7-9 ms a frame of flight waits, and part of the 9-20 ms of settles | Medium. `card_steps` has to take a copy that writes what it reads. | design only |
| 9 | Split "noting what is in the air" and the recycling after the send onto a helper | About 1-2 ms a frame | Low gain. | not worth it now |
| 10 | Tell the title from the relay earlier (read-backs before telling) | Rarely on the frame's chain | The read-backs must land before a fence moves, but per the platform contract only before one with a write-back of the GPU's L2 ahead of it (`memory-types.md`, "The coherency contract"); `VICTORY_COHERENCY=1` counts how many have none | no (measure first) |

### The arithmetic of "fed like the console"

The card does about 10-25 ms of work a frame. To keep it busy, the lane has to
prepare a frame in less than that, which is 60+ ms less than today. Items 2-7
together are worth roughly 15-25 ms. Only item 1, which takes the refreshes of
the big copies off the lane's sequence, or a lane that prepares two submissions
at once, gets near the goal. Item 6 is what turns a faster lane into a fed
card, because the line then always holds the next submission when the card
finishes the last one.

## The built switches

### `VICTORY_WIDE_OWN=1` (`shadow.rs`, `wide`, `next_to_help`)

Each `wide` call is numbered, and its jobs carry that number in the queue. The
kept threads still take the first job, whoever gave it. With the switch, a
calling thread that waits takes only the last of its own jobs (`rposition`),
so its call returns once its own jobs are done.

- Every job still runs once, and every call still waits for all of its own.
- It cannot hang. A call can always run its own untaken jobs, and a job that
  someone took is being run by a thread that waits only for its own jobs in
  turn.
- Tests: `wide_own_tests` checks the choice, and runs spreads nested inside
  spreads from three threads with every job counted.

### `VICTORY_FRONT_PIECES=1` or `=<steps>` (`host.rs`, `refresh_front`, `front_pieces`)

The lists' steps are cut into pieces of at most 1024 steps (or the number
given, at least 64). Each piece is folded on the threads beside. The pieces
are then joined as lists of one part (`front_pieces` maps each part boundary to
the first piece of its list).

- Within a part, a refresh counts unless an earlier step of that part gave the
  copy to shaders. That holds whether the earlier step is in the same list,
  the same piece, or an earlier piece. So pieces join exactly as lists do.
- Test: `pieces_of_lists_folded_apart_and_joined_give_the_submissions_spans`
  compares spans and runs for 3000 random submissions and piece sizes.
- The lists' deferred steps stay locked on the lane for the gathering, so the
  pieces of one list can be read at the same time.
- The path is taken under the port-guard planning (`VICTORY_PORT_GUARD`) from
  4096 steps on, as before, and for a single list too.
- New line in the frame meter: "refreshes in front gathered beside, per frame:
  ... in pieces ... ms; ... a list a job, ... ms". It shows both paths' time
  for the A/B.

### `VICTORY_SUBMIT_AHEAD=1` (`queue/behind.rs`, `frames_most`)

`frames_most()` returns one more than `VICTORY_SUBMIT_FRAMES`. It is read at
every present, so `VICTORY_AB` flips it while the title runs. When it is
switched off, the title waits at its next present until the line is down to
the old depth.

## A/B for the next game run

```
VICTORY_AB=20,VICTORY_WIDE_OWN,VICTORY_FRONT_PIECES,VICTORY_SUBMIT_AHEAD
VICTORY_SUBMIT_STAGES=1
```

That gives 8 phases of 20 s, a full cycle every 160 s, so 3 cycles in an 8-minute
walk. Keep q15's settings otherwise (`VICTORY_PORT_GUARD=1` is needed for the
pieces path). In each phase, read:

- the frame times;
- "the card's clock per frame" (idle behind us);
- "that thread worked";
- the new front-gathering line;
- the stage line.

A second run should A/B the switches that already exist:
`VICTORY_AB=20,VICTORY_MERGE_SUBMISSIONS,VICTORY_HEAPS_EARLY` (with
`VICTORY_JOIN_PARTS=16`). `VICTORY_FILL_PLAN=1` cannot be flipped while the
title runs, so it needs a run of its own.
