# Landings kept until the coherency point

Status: built, behind `VICTORY_LAND_DEFERRED=1`, off by default and
flippable with `VICTORY_AB` in diagnostics builds. Not run in the game yet.
Unit tests and `cargo check` only. Code: `crates/victory-gpu/src/landdefer.rs`
(the switch, the order rule, the book of what waits, the guards, the counts)
and `crates/victory-gpu/src/host.rs` (`Host::relay_land`,
`Host::relay_card_back`, `relay_worker`, `relay_wait`, `late_signal`).

The second switch of the same review, `VICTORY_PAGE_MAP_GPU_ONLY=1`, is
described at the end.

## What changes

The relay (`VICTORY_RELAY`, on by default) lands each flight as soon as the
card has run it. It fetches the pieces that the flight's compare flagged in
copies in the card's memory, merges them into title memory, and only then
tells the title (bottom-of-pipe values, fence signals). In q15 that is 16
flights in 11 landings a frame:

- 12,393 pieces compared and 571 fetched (29.5 MB);
- 10 more waits for the card (6.6 ms);
- 18.3 ms of merging on the relay (59.5 ms on all threads).

A piece that several flights of a frame write is fetched and merged by each
of them.

With the switch, a flight's pieces in copies in the card's memory are
*kept*: noted in a book (`landdefer::Book`), with no fetch and no merge. They
land at the next point where the console's CPU would be owed them. There all
kept pieces of the covered flights land as one. A piece several flights
flagged is one entry, fetched once, with the final bytes.

## The contract it rests on

From `memory-types.md`, "The coherency contract" (P: the platform's
contract):

1. What shaders write to memory the GPU caches is visible to the CPU only
   once the work is done, a write-back of the GPU's L2 has been done after
   it, and the CPU has observed a completion that follows both: a fence
   value, or a value written at the bottom of the pipe. (P)
2. Until then the CPU may see the old bytes or the new ones. It is owed
   neither. (P)
3. Memory the GPU does not cache (`PAGE_GRAPHICS_NOCACHE`) is visible as
   soon as the GPU writes it. (P)
4. Inside the GPU, every client sees the others' writes through the L2. No
   write-back is needed for the GPU's own sharing. (P)

So a landing may wait until the next write-back that a tell follows, and may
be merged with later ones. It may never be dropped.

## The order rule (`landdefer::Coverage`)

These things are in queue order on the line:

- **flights**, each marked if one of its lists asks for a write-back: a
  pipeline sync whose flags write the L2 back (`coherency::of_sync`), or a
  bottom-of-pipe value write whose flush flags do (`coherency::of_flush`).
  This is `HostList::note_write_back`, set from `list.rs`.
- **tells**:
  - a bottom-of-pipe value (`Late::Write`);
  - a fence signal (`Late::Signal`), marked if it writes back itself. A
    plain `Signal` always does. A `Signal2X` does unless its bottom-of-pipe
    sync asks for no write-back (`landdefer::signal2` notes those by fence
    and value). Anything unknown counts as writing back.

A flight is *covered* once a write-back has been asked for at or after its
start. The write-back can come from:

- its own lists, wherever in them. It is taken as coming after its writes,
  which lands sooner;
- a later flight's lists;
- a tell.

A tell makes every covered flight *due*: due flights land before anything of
that landing is told. A flight that is not covered waits.

Since a write-back covers every flight before it, due flights are always the
oldest ones waiting. The test
`what_lands_is_always_the_oldest_and_nothing_is_lost` checks this over random
orders, along with "every flight lands once, in order".

**Conservative directions.** Each one lands sooner, never later:

- an unknown signal counts as writing back;
- a write-back anywhere in a flight's lists covers the whole flight;
- a write-back in a later flight covers the earlier ones, even if the GPU
  might run it before they end;
- a landing lands all of its due flights before its first tell, not just
  before the tell that covers them.

## Why each kept landing is still right

**Never dropped.** Every kept flight is in the book until one of these lands
it:

- a covered tell;
- a forced landing;
- the age cap: `VICTORY_LAND_DEFERRED_MS`, 100 ms by default, or
  `VICTORY_LAND_DEFERRED_FLIGHTS`, 64;
- the switch going off.

The relay wakes every 2 ms while something is kept, so the age cap holds even
when nothing else comes.

**The final bytes are the right bytes.** A kept piece is fetched later than
it would have been. That is the same as today's fetch on the drawing queue,
which runs behind later flights and brings their bytes too:

- Each kept flight has run. So what comes down holds every kept flight's
  writes to that piece, plus possibly those of flights still in the air,
  which is today's case.
- The merge (`Shadow::land_card`) takes the bytes that differ from the
  copy's CPU side. That side stays as it was when the first kept flight
  began, because the flight's ranges stay declared (see below). So the merge
  takes the union of all kept flights' writes.
- Bytes the title wrote meanwhile, which went up to the card behind the
  fetch, are left out as before (`dirty`, `sent.near(fetched_after)`).

**Ranges stay declared until the flight lands.** For a flight with kept
pieces:

- `Shadow::copy_back_done` for its copies in the card's memory is held back
  in the book (`Held::done`). So no refresh writes their CPU side, and the
  per-range flight counts (`shadow::Flights`) see it as still in the air.
- Its declared ranges stay in `Line::written`.

Everything that waits for flights in the air therefore waits for kept
landings too:

- reads of title memory by our steps (`late_blocked`, `blocked_by`): buffer
  copies, fills of upload memory, textures, copies at their place;
- refreshes under shader writes (`stale_under_flights`, `settle_stale`);
- value waits (`late_met_known`);
- the sweep (`flying`).

**Who waits makes them land.**

- `relay_wait` asks the relay to land everything kept (`Line::force`) once
  nothing else is in the air and it still waits.
- `Host::settle` waits until nothing is kept (`line.deferred.is_empty()`).

**Pieces land in the order of the bytes over them.** Before anything else is
put into title memory in a landing, kept pieces under it, widened to whole
4 KiB pages (`Book::take_under`), land first, ahead of the others in the same
fetch (`land::ordered` keeps the given order within a block). "Anything else"
is:

- this landing's own pieces, of any copy;
- copies in the PC's memory;
- texture and buffer read-backs;
- bottom-of-pipe values.

So a later byte over a kept piece stays the later one.

**A piece that came down with another landing** is no longer kept
(`Book::landed`).

**The GPU side sees the GPU's writes at once**, by contract point 4:

- A copy kept on the card *is* the GPU's view. Steps done on the card read
  it.
- A refresh of *another* copy over a kept piece waits for that piece
  (`kept_read` in `Host::submit`). Textures over it already wait through
  `blocked_by`.

**What is never kept, and lands at once** (`landdefer::may_keep`):

- **GPU-uncached memory** (contract point 3). These come from the
  memory-type map, which the switch turns on. GPU-uncached `XMemAlloc` heap
  blocks (command buffers, fence write-back, codes 5, 6 and 0xA) are now
  recorded there too (`xmem.rs`).
- **Views of physical pages.** The same bytes show at other addresses, which
  no guard here covers.
- **What steps done on the card write in place of the title's CPU**
  (`card_steps::Taken::copied_ranges`). On the console the CPU wrote those
  bytes, so it sees them at once.
- **Copies in the PC's memory.** Their compare is the merge itself. q15
  spends 0.00 ms a frame on them, so they land as before.
- **Copies in the card's memory with no CPU side.** These land nothing
  anyway.

**The title's CPU touching a kept piece** (beyond the contract, as a
safety net):

- The 4 KiB pages under kept pieces are guarded with `PAGE_GUARD`.
  `landdefer::guard` does this only for private memory, which the write
  watch never protects, and only on plain read or read-write pages.
- The first touch faults into the handler (`watch.rs` → `landdefer::hit`),
  which asks for everything kept to land. A title thread waits for it, at
  most 100 ms. Threads of ours (named `victory*`, or inside `Host::submit`)
  go on at once, because the relay may need what they hold.
- The fault has already taken the guard off, so the access then reads what
  is there.
- Before the kernel writes title memory (`watch::writing`, which DStorage and
  `copy_mapped` call), kept pieces there are opened and land
  (`kernel_touches`).
- What lands has its pages opened first (`open_for_landing`), because a
  kernel write fails on a guarded page.

The switch needs our own copies of title memory (`VICTORY_SAFE_COPY`, on by
default), because they take the guard fault. A kernel copy would fail on a
guarded page instead.

**Turning it off while the title runs** (`VICTORY_AB`): the next landing
lands everything kept. The relay also wakes for it.

## What it costs, and what it saves (q15's numbers)

**Bytes.** Only pieces in private memory can be kept. Of the landed pieces,
about 55% (430 of 800 a frame) were put through the title's own pages and
45% through views. A frame's kept pieces land at the first covered tell.

- **If** every tell of a frame is bare but the frame's last, **and** each
  private piece is flagged by k landings of the frame:
  - fetched bytes drop by about 0.55 × 29.5 × (1 − 1/k) MB a frame (8 MB at
    k = 2);
  - the relay's merging drops by about 0.55 × 18.3 × (1 − 1/k) ms (5 ms at
    k = 2; 16 ms of all threads);
  - most of the 10 extra fetch waits go (6.6 ms of the relay's time).
- **If** every tell writes back, nothing is kept: everything is due at once,
  as before.

**The lane.** The relay is off the submitting thread, so what it saves is
not lane time. Expect about 0 ms a frame on the lane, between −3 and +1:

- kept ranges stay declared longer, so "title bytes under flights' writes"
  (12.3 ms a frame in q15) may grow;
- a forced landing makes the lane wait where the relay had usually landed
  already.

What it can give the lane is indirect: fewer fetches on the drawing queue
(without `VICTORY_RELAY_COPY`), and fewer relay landings in the way of the
next flight ("the card was done, the wait not over yet", 2.4 ms a frame).

## Risks

- **A title that reads GPU results without a covered tell.** It relies on
  L2 evictions, or on GPU-uncached memory we did not see. It reads older
  bytes, unless a guard catches the read:
  - guards cover private memory only;
  - a kernel read of title memory (`WriteFile` from a title buffer) is not
    caught, and fails on a guarded page;
  - our own threads do not wait.
- **Lost catches.** If a page holds two kept pieces and one of them lands,
  the page loses its guard (`open_for_landing`).
- **More time under flights' writes on the lane**, as above.
- **VirtualProtect calls.** Up to one guard and one unguard per kept 4 KiB
  page: 16 per 64 KiB piece, a few thousand a frame at q15's rate. Watch
  "guards: pages set". If it shows on the relay, set
  `VICTORY_LAND_DEFERRED_GUARD=0`. The contract allows that, at the cost of
  the safety net.
- **`VICTORY_FETCH_CHECK`** (torn pieces): kept pieces carry no compare hash
  into the later fetch, so they are not checked.
- **Not run.**

## Counted (frame-rate line)

    landings kept per frame (VICTORY_LAND_DEFERRED=..): .. pieces kept (.. held already by one kept), .. kept pieces
    landed (.. MB), .. brought down before by another landing; .. flights kept, .. landed for a covered tell, .. by
    force (waits for landings .., guards .., the kernel .., age or count .., switch off ..); .. pieces landed early under
    what else lands; landed at once: GPU-uncached .., views .., steps on the card ..; tells covered .., bare ..;
    landings with no fetch .., with one ..; guards: .. pages set, hits by the title .. and by us .., the title waited
    .. ms, .. waits given up

Read it against the card line's "pieces compared ... fetched" and the landing
line's merging time. "Held already by one kept" is what the merge saved.
"Tells bare" against "covered" says how much room the title leaves.

## `VICTORY_PAGE_MAP_GPU_ONLY=1`

**What it does.** The GPU's page-mapping copies (`CopyPageMappingsBatchX` →
`xmem::map_alias` / `map_aliases`) into memory reserved with no CPU access
(the `0x801` reservation at `0x500000000` in q15) change only what our GPU
side sees of the pages:

- the in-place records, through `title_memory_view`;
- the page tiles, which relink on remap (`pagetile::remapped`);
- the copies, through `title_memory_remapped`.

They do not touch the CPU's address space. The page is recorded in
`Physical::views` and marked *lazy*. The CPU's view (`MapViewOfFile3`) is
made only when something touches the page:

- a fault of the title's, or of our own copies (`safecopy`). The handler in
  `watch.rs` calls `xmem::lazy_fault` ahead of everything else;
- the kernel about to write it (`watch::writing` → `xmem::lazy_touch`).

A remap over a lazy page, or an unmap of one, costs no system call. A remap
over a shown page costs one (the unmap) instead of two.

**What the title could observe, and why it cannot.**

- **The destination's CPU half is no access**
  (`memtypes::cpu_cannot_reach`). On the console the title's CPU cannot
  read or write it, whatever is mapped. A title access faults on the
  console too. Here it makes the view and goes on.
- **The source pool** is untouched. Its views are the CPU's.
- **The result** is the same: `S_OK`, and the same failure for a source page
  that is not mapped physical memory.
- **`XMemVirtualQuery` of the destination** would show a placeholder where
  a view used to be. The title's only caller asks of graphics memory it
  allocated itself, which is not this reservation.

**Who else reads the destination through the CPU's address, and the
fallback.** All of these fault, or are told first:

- our copies and textures read title memory with `safecopy`, which faults;
- landings into views write through our own view of the section
  (`VICTORY_LAND_BESIDE`), not by address;
- bottom-of-pipe values are stored directly, and fault;
- read-backs go through `copy_mapped`, which calls `watch::writing` first.

The switch stays off unless all of these hold
(`victory_gpu::lazy_views_allowed`): safe copy on, landing beside on,
`VICTORY_INPLACE` 0 and `VICTORY_UMA_DRIVER` off (with those the card reads
title memory in place, through the CPU's mapping). It is also off for pages
of a home (`VICTORY_PORT_DRIVER`).

**Other calls over lazy pages.** These forget them with no system call and
map over the placeholder as before:

- `unmap`, `map` and `change`;
- `XMemMapPhysicalPages` / `Scatter` into the same place;
- frees.

**Risks.**

- **The fault path takes xmem's lock with `try_lock`, for 20 ms at most.**
  Suppose a thread faults while it holds something that the lock's holder
  waits for, such as the watch's guards during a remap. The fault then goes
  on as before: our copy fails and reads zeros, a title access crashes.
  This is counted ("faults found the lock taken").
- **Reads that ask `VirtualQuery` first** see a placeholder and may skip the
  page:
  - `texture::committed`, and copy_mapped with `VICTORY_COPY_ASK=1`;
  - the probe.

  Texture uploads of tiled-heap pages that come this way would read zeros
  once, until a fault makes the view.
- **What it saves.** It saves only the remaps of pages that nothing on the
  CPU side touches before the next remap. Examples:
  - pages under page-tile windows (`VICTORY_PAGE_TILES=1`, sent by page);
  - pages remapped twice between reads;
  - unmaps of never-shown pages.

  A page that a copy or texture reads after each remap costs a fault more
  than before. q15's 589,597 remaps (about 85 a frame) were two system calls
  each under the address-space lock. The new line says how many became 0 or
  1: `page-mapping copies for the GPU only ... pages, ... over a page never
  shown; CPU views made later: ... on a fault, ... for the kernel`. It comes
  in the DStorage line every 5 s.
- **Not run.**

## A game run

    VICTORY_AB=20,VICTORY_LAND_DEFERRED,VICTORY_PAGE_MAP_GPU_ONLY
    VICTORY_COHERENCY=1 VICTORY_SUBMIT_STAGES=1

Keep q15's other settings. That is `VICTORY_RELAY` as in q15, with no
`VICTORY_LAND_NOT` and no `VICTORY_SKIP_WC_BACK`. Read:

- the "landings kept" line;
- the "coherency points" line ("tells ... without");
- the card line's fetched pieces and MB;
- the landing line's merging;
- the relay line's waits for fetches;
- "waited for flights" (forced landings show as "a refresh over a kept
  landing" and as waits for title memory read);
- the "page-mapping copies for the GPU only" line;
- the frame times by phase.

Look at the picture where the title reads results back (exposure,
reflections) and at streamed textures (tiled heap).
