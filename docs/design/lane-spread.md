# Spreading the lane's work

Status: built 2026-11-28 on trustno1/main, not yet run in the game. Two
switches, both off by default and both flippable with `VICTORY_AB`
(diagnostics builds): `VICTORY_LANE_AHEAD` and `VICTORY_WATCH_WIDE`.

## The problem

The submitting thread (`victory-submit`, the line of `queue/behind.rs`) is
96% busy, and the card stands idle about 28 ms a frame waiting for its next
submission (`gpu-feed.md` of the av-exact tree, which shares this design).
Per frame the lane spends 33 ms in the lists' steps (19.4 of it refreshing
host copies), 16.2 ms on copies in the card's memory, 12.3 ms waiting for
title bytes under flights' writes, 6.6 ms planning card steps and 6.2 ms
asking the write watch. The other cores are mostly idle.

## What trustno1 already spreads

Within one submission, on the `victory-wide-*` threads (`shadow::wide`):

- the copies of a flush, one copy a job (`VICTORY_WIDE_REFRESH`, on with 4+
  logical processors), and everything in front of the steps in one go
  (`refresh_front`, with `VICTORY_JOIN_PARTS` or `VICTORY_REFRESH_FRONT`);
- the copies shaders write, brought up to date ahead of the steps
  (`VICTORY_REFRESH_AHEAD`, on);
- the long runs of one copy's refresh (`Shadow::take_all`, 256 KiB parts);
- fills (`VICTORY_WIDE_FILLS`), textures (`VICTORY_WIDE_TEXTURES`), the
  snapshots of ranges shaders write (`wide_back`), the compares and merges.

On threads of their own: the pass over the heap's buffer views
(`victory-aside`, `host/aside.rs`), the heaps' records (`victory-heap-sync`,
`heap_sync_first`, `heap_marks`), the landing of flights (`victory-relay`
and the land pools), the lists' translation (`victory-list-*`,
`VICTORY_THIN`), and askings of the write watch between submissions
(`VICTORY_ASK_EARLY`, off). Submissions are joined (`VICTORY_JOIN_PARTS`).

Not on this tree (they exist on av-exact): `VICTORY_WIDE_OWN`,
`VICTORY_FRONT_PIECES`, `VICTORY_SUBMIT_AHEAD`, `VICTORY_MERGE_SUBMISSIONS`,
`VICTORY_HEAPS_EARLY`, `VICTORY_FILL_PLAN`, `VICTORY_PORT_GUARD`,
`VICTORY_SUBMIT_STAGES`.

What nothing spreads: work for one submission while the lane is on
another. The whole of `Host::submit` runs under the submission lock, "one
submission at a time from preparation to copy-back: snapshots and the ranges
shaders write are per host copy, not per submission".

## `VICTORY_LANE_AHEAD=1`: refreshes ahead of the line

`host/ahead.rs`, with hooks in `queue/behind.rs` and `Host::submit`.

### What happens

1. Each `Job::Run` in the line carries a `Ticket`.
2. When the lane is about to do a submission (`Lane::step`, after the taking
   along, before `go`), it looks at the line behind it (`offer_ahead`): per
   queue up to the first wait that is not met, up to
   `VICTORY_LANE_AHEAD_DEPTH` (4) submissions, oldest first. Each is offered
   once. Translated work (`Job::Lists`) whose lists are done is unfolded on
   the way, at its place, as the taking along already does for the next
   entry of its queue.
3. A helper (`victory-ahead-*`, `VICTORY_LANE_AHEAD_THREADS`, 3) reads the
   offered submission's lists (its `Step::Refresh` steps), makes per copy the
   span of its refreshes, and cuts each span into pieces of 4 MiB on 4 MiB
   lines.
4. Each piece is one `Shadow::update(from, len)`, the same call the lane's
   own refresh makes, on another thread.
5. The lane then does the submission as before, refreshes included. Its
   refreshes find most pages current and copy only what was written since.

### Why it is correct

The argument has four parts.

**(a) The version of a page is its asking number, and ahead-work never
decides what the lane copies.** A copy whose memory is watched
(`Shadow::ahead_ok`: watched by the kernel or by the guards, not a window,
not in place) keeps, per 64 KiB page, the number of the write-watch asking
after which it was last taken (`copied`). The journal keeps, per page, the
number of the asking that last found it written (`watch::Journal::written`,
and per 4 KiB part). A refresh copies a page when the journal's number is
higher than the copy's, or the copy never took it. A piece's refresh asks
(or is answered from the journal) before it reads title memory, and stamps
the pages it took with that asking's number. Any write after that asking,
whether by the title, by a step of ours (`copy_mapped` into title memory, told
to the journal by `watch::wrote` or seen by the kernel), or by a landing (told
to the guards), is found by a later asking with a higher number. That page is
then newer than its copy, and the lane's own refresh of the submission, which
still runs and still asks, takes it again. Ahead-work can only make a page
current earlier. It cannot make the lane skip a page that is stale. This is
the "later title write invalidates ahead-work" rule, and it is the rule the
lane's own refreshes already live by.

Stamps only go up. Under `copied`'s lock a page is re-stamped only when it is
copied, which happens only when the journal's number exceeds its stamp, so
an older asking cannot lower a newer stamp. `ranged` may be set to an older
number by a piece that finishes after the lane's refresh. That is
conservative: an older "taken whole" number makes more pages count as
written, never fewer.

**(b) Two refreshes of one copy never interleave.** For watched copies,
`Shadow::copy_stale` holds `copied`'s lock from deciding what to take until
the bytes are in (`take_all` included, whose parts lie apart). So the lane's
refresh and a piece's refresh of the same copy run one after the other, each
reading title memory and writing it into the copy under the lock. Copies
that are not known to be watched are copied whole, with no lock and no
stamp. An older read could then land over a newer one, so they are never
done ahead.

**(c) No piece runs while a submission's preparing changes host copies for
it** (`ahead::section`). The section runs from the look at title bytes under
flights' writes (`stale_under_flights`, which can put title bytes into
copies with `merge_under_writes`) to the end of the copies in the card's
memory and the placed copies. It covers the refreshes, the ranges given to
shaders (`Shadow::writing` and the snapshots), what goes to the card's side
(`card_before`), and `placed_copy`. The lane, or any thread in `submit`,
announces the section and waits for the piece under way (at most 4 MiB). No
new piece begins while a section is held or wanted (`Gate`). So nothing a
submission does to a copy for itself ever has a piece's refresh between
its parts. Between two sections, a piece is a plain refresh of a copy with
flights in the air. That is what the lane's refresh of the next submission
already is today, since it runs as soon as the last submission is sent.

The one exception: inside the section, the waits for the relay at the stale
look (`settle_stale`'s `relay_wait`, and `settle(WHY_STALE)` with the relay)
let the section go meanwhile (`ahead::lane_waits`). At that point the
submission has changed nothing of its own. It has only put title bytes
under flights' writes, in ranges a refresh goes around. After the wait the
lane asks again and looks again (`ask_once`, `stale_under_flights`), as it
always did. Without the relay, `settle` lands flights on the lane itself,
which writes copies, so the section is kept. The wait for card results
inside the section (`card_results_low`) keeps it too.

**(d) A refresh between sections leaves every submission its bytes.** The
bytes a piece writes are title memory as it is now, in copies of title
buffers, outside the ranges flights' shaders may write (`Shadow::update`
goes around `pending`).

- For a submission not yet prepared, the lane refreshes again (a).
- For one already sent (a flight, reading a copy in PC memory over the bus,
  or a copy to the card's side of a copy in card memory not yet run), the
  title does not change bytes a submitted list reads before a fence behind
  it is reached. That is the console's contract, on which `queue::behind`
  already rests ("those of lists submitted are the card's to read until a
  fence behind them is reached"). The only bytes that can differ are bytes
  that flight does not read.
- A write the title makes after a fence that the CPU signals, for a
  submission standing behind a wait for that fence, concerns a submission
  that is not in the air (it stands behind the wait in the line). It will be
  refreshed by the lane after the wait.
- What a piece marks dirty on a card copy goes up in the next `card_before`,
  as anything the CPU side took does.

### The lists read beside the lane

A waiting submission's lists are owned by its `Job` in the line. Their host
lists stay where they are while the job only moves within the `VecDeque`
(the `Vec`'s buffer does not move). They move or go only when the lane
takes the job out, to do it or to take it along (`take_along` moves them
into the first job's `Vec`). So:

- the lane calls `Work::leaving` (`Ticket::leave`) after taking an entry out
  of the line and before doing it or taking it along. It waits for a reading
  under way to end, and then marks the ticket taken, so no reading begins;
- a reading begins only on a ticket that is neither being read nor taken
  (`Ticket::begin_walk`) and always ends with `walked`, even on a panic;
- an entry put back after a failed take-along gets `stayed` (`Ticket::stay`)
  and is as it was;
- pieces of a taken ticket are skipped (wasted work, not a hazard: by (c)
  and (d) a piece is safe whenever it runs).

The order of who takes what is tested in
`submissions_behind_the_one_done_are_offered_and_let_go_of_in_order`, the
ticket in `the_lane_and_the_reading_of_a_submissions_lists_keep_apart`, and
the gate in `pieces_never_run_inside_the_lanes_sections` and
`a_wait_inside_a_section_lets_it_go_and_takes_it_again`.

### Locks, and why nothing hangs

- A piece holds the gate (shared) and, inside `Shadow::update`, what a
  refresh of the lane holds: the watch's `Asking` ranges and journal, and
  the copy's `copied`, `ranged`, `pending`, `landings`, `dirty`, `kept`
  locks, in the order the lane's refresh takes them.
- The thread that waits for the gate (`section`) holds the submission lock
  and nothing a refresh needs.
- A piece's long runs are spread over `victory-wide-*` (`take_all`). The
  caller of a spread always runs its own untaken jobs, and no job waits for
  the gate.
- The lane's one asking holds every range of the watch
  (`Asking::hold_all`), and is free only when nobody holds any. Helpers do
  not begin a piece while it waits (`watch::all_wanted`), so they cannot
  keep it waiting by taking ranges back to back.

### Costs to the lane

With the switch off: one ticket (`Arc`) per submission, one uncontended lock
per take, and two per `submit` for the gate. With it on: the look behind
(`offer_ahead`, under the line's lock, a few entries), and the waits counted
in the frame line "refreshes ahead of the line": at sections for a piece,
and for a reading of lists the lane took.

### Risks

- The title rewrites the same pages between the piece and the lane's
  refresh (rings of constants in the big heap): both copy them. The lane
  loses nothing, but the bus and memory bandwidth are paid twice. The frame
  line gives MB copied ahead against the refresh times.
- The helpers' kernel askings reset dirty bits. The answers are noted in the
  same journal under their own numbers (as `VICTORY_ASK_EARLY` does), so
  nothing is lost. But askings by more threads could run longer on the
  kernel's side.
- The early unfolding of translated submissions moves the lane's unfolding
  earlier, with no change in order or in what is joined.
- 3 more threads at normal priority, kept on the fast cores only at
  `VICTORY_FAST_CORES=3`.
- High-risk parts not taken: no copy of host memory is staged or kept
  aside, no step is run ahead, and nothing of `card_before`, the snapshots
  or the ranges shaders write is moved. Those are per copy and stay under
  the section.

### Expected effect

The helpers run while the lane is outside sections: card-step planning
(6.6 ms), the write-watch asking (6.2), the waits for the relay at the stale
look (12.3), the heaps' wait and sending (about 4), and the line's own
handling. That is about 30 ms a frame of windows, on 3 threads. The lane's
refresh time per frame (19.4 ms, including 13 ms in the frame's first
submission with the card idle) is what can shrink. The estimate is 8-15 ms a
frame, if the title leaves most refreshed pages alone between a submission
and the one before it. The worst case is close to nothing, with a few tenths
of a ms of gate waits.

## `VICTORY_WATCH_WIDE=1`: the write-watch askings on several threads

`watch.rs`: `ask_runs`, `asked_apart`. A submission's one asking
(`ask_once` = `ask_ahead` + `ask_rest`) makes one kernel call per run of
ranges close together, and one per range lying alone: 222 calls over 1,341
MB a frame, 6.2 ms, one after the other on the lane. With the switch, the
same calls are made on the wide threads, from 4 calls on.

Why it is the same: the caller holds every range (`Asking::hold_all`) for
the whole of it, so no other thread asks about any page meanwhile. The
answers are collected and noted under one number, as before. Each call asks
about its own pages (the runs are disjoint). A range alone that a range
asked before it holds is left out, as before. When that earlier range had
no answer (not write-watched), the later one is left to `writes`, which
asks for it itself: one call more, nothing missed.

Risk: GetWriteWatch with reset takes the process's address-space lock. If
the kernel runs the calls one at a time anyway, the gain is nothing and the
cost is a spread (tens of microseconds). Expected: 0-4 ms a frame.

## Asked for, and not done here

- **Pipelining the fixed costs per submission.** What `LANE_AHEAD` moves
  ahead of the lane is the copying and part of the asking: its askings take
  the pages' dirty bits, so the lane's own asking finds fewer pages. The
  per-call cost (30-70 microseconds) stays. Precomputing a submission's
  spans (`Batch::copy_spans`) ahead was left out. The lane's spans must be
  exact for `stale_under_flights`, which is a correctness check, and a
  submission is cut (`card_steps::cut_for`), joined and given a list of
  ours (`card_steps`) only when the lane takes it. On av-exact the heaps'
  records begun early (`VICTORY_HEAPS_EARLY`) is the port to make here.
- **Card-step planning in parallel or ahead.** `card_steps` plans against
  the flights in the air at that moment (`line().written`, the writers).
  A plan made ahead would have to be validated against the line as it is
  when the submission is prepared, and redone if it changed. That is a
  check as large as the plan. Port `VICTORY_FILL_PLAN` from av-exact first
  (up to 5 of 6.6 ms).
- **Copies in the card's memory (16.2 ms).** `card_before` is per copy,
  with the relay's send numbers. It stays in the section.

## A/B for the next game run

```
VICTORY_AB=20,VICTORY_LANE_AHEAD,VICTORY_WATCH_WIDE
```

That is 4 phases of 20 s, a cycle every 80 s, 6 cycles in an 8-minute walk.
Keep the rest of the q15 settings (`VICTORY_ASYNC_SUBMIT=1`, the relay,
`VICTORY_JOIN_PARTS=8`). In each phase, read:

- the A/B frame times;
- "that thread worked" (the lane);
- the card's idle time behind us;
- the refreshes in the "preparing per frame" line;
- the new line "refreshes ahead of the line": MB copied ahead, and the
  lane's gate and reading waits, which should stay under 0.5 ms a frame.

`VICTORY_LANE_AHEAD_DEPTH` and `VICTORY_LANE_AHEAD_THREADS` are read once:
change them between runs.
