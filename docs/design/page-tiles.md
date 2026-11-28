# Page tiles: one card tile per physical page

Status: stage 1 is built, off by default (`VICTORY_PAGE_TILES=1`, with
`VICTORY_CARD_NO_CPU_SIDE=1`; `crates/victory-gpu/src/pagetile.rs`). It has
not been run on a card. Stages 2 to 5 are a plan.

Ported from the av-exact tree (`db431e51e`) onto trustno1's. There windows
are made under the writers' lock of `shadow::LOOSE` (av-exact makes them
outside it), so a tiled window's reserved buffer and its first tile mappings
are made under that lock too; it is carded, attached and sent whole before
the lock is let go.

This is the long-term model that [in-place-memory.md](in-place-memory.md)
names at the end of its Stage 2b section: on Windows and D3D12 a driver heap
cannot be the bytes of the title's aliased physical pages, and an import of
them is slow on NVIDIA. So the bytes stay where the title has them, and the
card gets one copy per physical page, on the card, that every GPU address of
that page shows. This is what XCL's nvidia-dev branch does for its sparse
windows and GPU views. Its code is GPL-3.0-or-later on that branch (after
`d1be8103`, the cherry-pick of `06f90c198` there; checked at `54225f58`).
What is ported is listed in `docs/THIRD_PARTY.md`.

## Why

Layout probe, run q15 (RTX 3060 12 GB, Resizable BAR off, 6,976 frames):

| Class | Share | Per frame |
|---|---|---|
| Views of physical pages, never remapped after the GPU used them ("Section") | 58 % | 22.0 MB refreshed in 73 refreshes, 9.4 MB landed in 294 pieces, 15.5 MB of texture reads; 233 write faults |
| Memory committed at once ("Owned") | 30 % | |
| Neither: remapped views, unknown memory | 11.5 % | 11.3 GB of copies made in remapped views over the run |

The probe also found these facts:

- 85,696 views (9,517 MB) of 4,679 MB of pages, so every page is shown about
  twice. The title keeps a view of its whole pool and maps single pages of it
  elsewhere (Scatter, CopyPageMappings into the GPU's tiled heap). Both
  views stand at the same time.
- 1.6 M write faults in the views over the run.
- CopyPageMappings remapped 590 k pages that the GPU had used.
- Census of copies at 150 s:
  - Title buffers in views: one run of a section 111 (140 MB), scattered 24
    (384 MB).
  - Windows (memory outside buffers) in views: one run 383 (120 MB),
    scattered 1,840 (572 MB), with unmapped pages 1,596 (1,398 MB).
- RAM: the walk's minimum free RAM was 2.53 GB, and three runs were killed
  by the RAM monitor.

Each copy is per address. A page shown at two addresses is copied twice,
into two buffers in the PC's memory. A remap makes a new copy, or copies the
page again. The card reads all of these copies over PCIe.

## XCL nvidia-dev's model

Files: `crates/xcl/src/hle/kernelx.rs` (physical pages, `mirrors`),
`crates/xcl/src/hle/d3d12x/sparse.rs` (8,700 lines),
`crates/xcl/src/gpu/uma.rs` (the windows), `title_textures.rs` and
`texture_upload.rs` (textures).

**Where a page lives.** A physical page has one place at a time, which is
plain CPU memory:

- its home, in a sparse window of XCL's unified-memory aperture, or plain
  reserved memory if there is no room;
- or the address the title last mapped it at.

`MapTitlePhysicalPages` and `Scatter` move the page's 64 KiB from its old
place to the new one (`move_away`, `unmap_away`). They do not make a second
view. The old place is decommitted ("away", `give_back_homes`, in runs of up
to 256 MB). A page never used is committed lazily on first touch
(`kernelx::lazy`).

**The GPU's memory.** Each sparse window is a reserved buffer of 4 GiB. Its
64 KiB tiles are mapped with `UpdateTileMappings` onto pool heaps of the
card's memory (DEFAULT, 64 MiB, 1,024 tiles) as the title commits pages.
Mapping calls are batched (`pending`, up to 256 MB) because each call took
0.15 to 0.5 ms on NVIDIA. Pages decommitted between submits stay mapped
(`parked`) until the next submit. Freed tiles cool for 2 s before reuse.

**How CPU writes reach it.** The CPU memory is write-watched. Before the
title's ExecuteCommandLists, the written pages are scanned in 64-byte chunks
against the hashes of what each tile was last sent (`changed_chunks`,
`scan_page`). Only the chunks that differ go up, through a 64 MiB staging
ring on XCL's own queue. Many small runs go as one scatter dispatch. The
title's queues GPU-wait on that queue's fence, so the CPU does not stall.
Chunks the CPU did not change are never overwritten, so bytes the GPU wrote
elsewhere in a page survive.

**How GPU writes get back.** Mostly they do not. Translated shaders address
memory by address. They reach the windows through raw UAVs (`mem`..`mem2`,
one per 4 GiB window, index = address >> 32 - base >> 32), so a shader's
store lands in the same tile the CPU's bytes went to. It stays there: no
compare, no landing.

Only the writes that the title's lists record as memory operations are read
back, on a queue of their own, asynchronously after the submit
(`list_x::readback_sparse_writes` → `readback_after_execute`). These are
copies to an address, immediates and fills, which the CPU reads with
`Wait32/64BitValueX`. They land in title memory when done (`land_page`):

- A chunk still as it was sent gets the GPU's bytes and the new hash.
- A chunk the CPU wrote since keeps the CPU's bytes.

The rule that makes this safe is the one above: a chunk the CPU did not
change is never sent, so what the GPU stored is never overwritten.

**Multi-address views and remaps.**

- A GPU-only view (the title's second reservation with
  `PAGE_GRAPHICS_NOACCESS`, paired with its CPU view in `mirrors::reserved`)
  is a set of window tiles. Each tile is linked to the CPU tile it shows
  (`link_mirror`, `mirror_src`). It has video memory of its own, filled from
  the CPU tile and kept in step with it: what the CPU writes there goes to
  every linked tile.
- The queue's page mappings (`CopyPageMappingsBatchX`) are decoded
  (`decode_batches`) into "GPU-view page shows physical page P, kept at
  address A" (`mirrors::Pages`). The tiles they touch are linked again at the
  next submit (`remapped`, `remap_mirrors`).
- When kernelx moves a page, the tiles linked over its old place follow it
  with their video memory (`moved`, `retarget`). Nothing is cleared or
  filled, because the 64 KiB were copied.
- Tiles over CPU views are capped (`XCL_MIRROR_MB`, 4 GB) and filled within
  `XCL_MIRROR_FILL_MB` a submit.

**Buffers and textures over pages.**

- Buffers are reserved resources over the same tiles (`place_buffer`,
  `buffer_tiles`), so copies, views and barriers see the same memory as the
  shaders.
- Textures are detiled host copies, as ours are. When the title mapped GPU
  pages under a texture, each upload reads those pages where they are kept,
  through a page map (`texture_upload::PageMap`). That page map is a CPU
  lookup. XCL has no page table in shaders.

**`XCL_SPARSE_LAZY=1`** (d24b4250, off by default). A committed tile gets
video memory at its first use, not at the commit: the CPU's first bytes, a
recorded memory write, or a placed buffer. Until then it reads zeros, which
needs tiled resources tier 2. On an RTX 3060 Ti 8 GB with the Series S
profile, over 60 s with no input: local video memory went from 7,503 MB to
3,022 MB, and frames from 376 to 542. The title had committed 63,632 pages
(4.3 GB) up front, 3,751 MB of them never written by the CPU.

**`XCL_SUBMIT_LOCK_FIRST=1`** (3c1a475a, off by default). Submits waited
about 2.1 ms each for the sparse state's lock, about 45 ms a frame at 19
submits a frame. The other threads (fence looks trying the lock for up to
5 ms, the readback thread every 0.5 ms, the sender of put-off mappings) took
the lock as it was let go, before the woken submit. With the switch, submits
take it first (`lock_first`), and the others give way while a submit waits
(`lock_in_turn`, `try_lock_giving_way`, at most 2 ms). The 45 ms is the wait
the commit measured before; it gives no figure after.

## Our model today, and where each piece maps

- **`xmem.rs`.** Physical pages are 64 KiB slices of pagefile-backed
  sections. A mapping is a `MapViewOfFile3` view in place of a placeholder,
  so the CPU shows a page at any number of addresses at once. This is closer
  to the console than XCL's moves, and it is why d1 (XCL's moves) breaks
  GTA VI's aliases. Every map, unmap and scatter tells the GPU side:
  `title_memory_remapped`, then `title_memory_view(at, len, section,
  offset)`.
- **`inplace.rs`.** It holds the runtime's record of the views: address →
  (section handle, offset), and page → addresses. It keeps a view of its own
  of each whole section (`beside`), which never changes. This record is the
  physical page identity that page tiles key on: `Key = (section, offset)`.
- **`shadow.rs`.** It keeps one host copy per title buffer and per window
  (4 MiB cells of memory outside buffers), in the PC's memory, or in the
  card's memory with a CPU side or without one (`card_no_cpu_side`). Refresh
  notes what the watch says was written. Sends copy it up. The landing puts
  shader writes back.
- **`watch.rs`.** It finds written pages. Private memory uses the kernel's
  write watch. View memory uses 64 KiB read-only guards and our fault
  handler. A write through any alias opens every view of the page
  (`cover`, `open`).
- **`land.rs`.** It lands GPU writes into title memory, from compares on
  the card (`land_card`, hashes of 64 KiB pieces) or from snapshots.
- **`resource.rs`.** Title resources and their host copies; textures are
  detiled.
- **The translator.** It does not change in any stage here. Our shaders
  address buffers through views and root descriptors on host buffers, not
  by raw address. A host buffer that is a reserved resource on page tiles is
  still a buffer to them.

## The model

1. **A tile per page.** Each physical page the GPU reads, `Key = (section
   handle, byte offset)`, has at most one tile of the card's memory: a
   64 KiB slot of a pool heap (DEFAULT, `ALLOW_ONLY_BUFFERS`, 64 MiB). The
   tile is reference counted by the window tiles mapped onto it, and is
   forgotten when the last one goes.
2. **A GPU range is a reserved buffer.** A host copy of title memory in
   views is a reserved buffer of its size. Its tile *i* is mapped onto the
   tile of the page shown at start + *i* × 64 KiB. A page the title has not
   mapped there is mapped to nothing, which reads zeros on tier 2. Aliases
   share a tile, so a write the CPU makes through any of them, once sent, is
   seen at every address.
3. **The bytes come from the page, not from the address.** A send reads the
   page through our own view of its section (`inplace::section_base`), not
   through the title's address, which may already show another page (xmem
   maps before it tells). The tile's content is then a function of its page
   only. A window mapped onto it a submission late shows that page's true
   bytes a submission late, not another page's.
4. **Only what differs goes.** A tile keeps a 64-bit hash of each of its
   1,024 chunks, of the bytes as they were copied for the send (XCL hashes
   title memory, then reads it again, so a value changed and changed back
   between the two would be lost). A send goes only where the hash differs.
5. **Remaps are mappings.** When the title maps another page under a
   window, the window's tile there is mapped onto that page's tile, before
   the next submission's sends and lists on the same queue. If that tile
   holds the page already, nothing is copied.

## What replaces the shadow copies

| Today | With page tiles |
|---|---|
| A buffer in the PC's memory per window, the size of the window | A reserved buffer: no memory of its own. No CPU side (RAM freed). |
| A page shown at n addresses: copied n times, into n buffers | One tile. Sent once. |
| A refresh copies 64 KiB per faulted page (view guards) | The refresh notes the page. The send hashes it and sends the 64-byte chunks that differ. |
| A remap: the copy takes the page again. An idle window let go and made again: copied again. | A remap is an `UpdateTileMappings`; the tile's hashes decide what goes (often nothing). A window made again over pages with tiles sends nothing. |
| Shaders read the copy over PCIe (the PC's memory) | Shaders read the card's memory. |
| Shader writes: snapshot or card compare, landed | Stage 1: a window shaders write leaves the shared tiles first, then lands as any card copy. Stage 2: landed from the tile with the hashes updated (XCL's `land_page`). |
| Texture copies of view memory | Unchanged (detiled; see stage 4). |

## Correctness rules

1. **Hash truth.** A tile's chunk hash, when known (not 0), is the hash of
   the bytes the tile holds, or will hold in queue order once the sends
   already taken have run. It is set only from bytes copied into that
   tile's send, and cleared when the tile is new to a page or its section
   goes.
2. **Never more than differs.** A send to a shared tile carries only the
   chunks whose hash differs. It never re-sends what the tile holds, so it
   cannot overwrite what the card wrote there.
3. **No GPU writes into shared tiles (stage 1).** Only windows that no
   shader is declared to write are on shared tiles. They are copies without
   a CPU side, which the card machinery gives a side the first time a
   shader write is declared (`Shadow::card_side_now`). Before that side is
   made, the window is moved onto tiles of its own (`pagetile::privatize`),
   on the submitting thread, ahead of that submission's lists. From then on
   it is an ordinary copy in the card's memory. A shader write that nobody
   declared reaches the shared tile. That is the same caveat as today's
   undeclared writes (`cards()` notes), but other windows see it.
4. **Mapping before use.** Tile mappings of a window go on our one queue
   (`Host::queue`), either when the window is made (a new resource, before
   any list that names it) or in `Host::card_before`. In `card_before` they
   go under the relay's queue order, before the submission's sends and
   lists. A send is cut by the mapping the card will have, never by one
   still waiting.
5. **Pages, not addresses.** A send reads `section_base(section) + offset`.
   `title_memory_section_gone` calls `pagetile::section_gone` first. That
   takes the lock, so no send reads a section's view while it is unmapped,
   and the section's keys are forgotten (a handle may be given out again).
6. **Cooling.** A tile with no window left is not given to another page for
   2 s (XCL's `COOL`). Lists queued before its last window went may still
   read it.
7. **No tile mappings into opened heaps.** Pool heaps are DEFAULT heaps
   made by `pagetile`, never `inplace` imports. An `UpdateTileMappings` that
   names an opened heap removes the device (`inplace.rs`).
8. **Churn.** A window whose tiles were remapped `CHURN` (8) times moves
   onto tiles of its own. Its sends then come from title memory by address,
   as for any copy without a CPU side. Each remap is a mapping call
   (0.15-0.5 ms on NVIDIA).
9. **Fallback.** A window that cannot have tiles is made as before. This
   happens when the memory is not views only, a hole holds memory of
   another kind, there is no room or no reserved buffer, or the cap is
   reached. Nothing downstream changes for those windows.

## Expected traffic removed

These figures are from q15 per frame. They are estimates, to be replaced by
the stage-1 line and the probe.

- **Stage 1 (windows over views).** The census puts windows at about 80 % of
  the bytes of copies in views (2,090 of 2,614 MB), so about 17.6 MB of the
  22.0 MB refreshed a frame.
  - Today each faulted page is copied 64 KiB whole (view guards have no
    4 KiB parts). Run cpu-2 showed 4 KiB parts alone cut copies to a quarter
    (29 of 114 MB), and 64-byte chunks cut at least as finely. Aliases are
    sent once.
  - Expected: what goes up drops to 25 % or less of what is asked. That
    removes about 13 MB a frame: about 28 % of the Section share and 16 %
    of all traffic.
  - In the "neither" class, windows remade over remapped pages whose tiles
    hold them send nothing. That part is not split out in q15; the line
    counts it.
  - Landed bytes: none. Windows are not declared written, so the 9.4 MB
    landed a frame is in buffers (stage 2).
- **Stage 2 (title buffers in views).** The rest of the 22.0 MB (about
  4.4 MB) and the 9.4 MB landed. Landing from the tile with hashes updated
  means a page another view shows is not re-copied after the landing. The
  ceiling is about 13.8 MB a frame, about 30 % of the Section share.
- **Stage 3 (the GPU's tiled heap and remaps).** The 590 k remapped pages
  the GPU used, and the 11.3 GB of copies made in remapped views, become
  mappings. Up to the 11.5 % "neither" share, less the pages never seen
  before.
- **Textures** (15.5 MB, 33 % of the Section share). Page tiles cannot hold
  them: host textures are detiled. Stage 4 only reads them by page.

The time on the critical chain is not expected to fall much in stage 1. The
refresh's 64 KiB copies become hashing in the submission's take, which is
on the submitting thread (`send::STATS[3]`, "microseconds of taking them",
measures it). The gains are PCIe bytes, the card reading its own memory
instead of the PC's (the 3060 has no Resizable BAR, and q15's copy engine
ran at 3.2 GB/s), and RAM. Stage 1b moves the hashing to the wide workers.

## RAM and VRAM cost

| | Stage 1 |
|---|---|
| RAM freed | The windows' buffers in the PC's memory: up to the census' 2.09 GB of windows in views. (`VICTORY_CARD_NO_CPU_SIDE=1` alone does not free them: windows go to the card only with `VICTORY_CARD_WINDOWS_MB`, 0 by default.) |
| RAM added | 8 KiB of hashes per tile sent (1/8 of a tile): 128 MB at the default cap. A send's scratch, up to the window's size, while it is taken. |
| VRAM | One tile per page shown in a tiled window, aliases once, unmapped pages none. Capped by `VICTORY_PAGE_TILES_MB` (1,024). A new heap is made only while a fifth of the card's budget is free. |
| First send of a page | A tile new to a page is sent whole once (it holds another page's bytes until then), even where no draw asked. Pages already on tiles send nothing. Stage 1c (lazy) narrows this. |

## Risks on NVIDIA with Resizable BAR off

- **The BAR is not used.** The CPU never maps a tile. Sends go through the
  upload ring in the PC's memory and a copy on the queue, as card copies do
  today. Without Resizable BAR nothing changes there.
- **`UpdateTileMappings` cost.** XCL measured 0.15-0.5 ms a call on NVIDIA,
  and a retail game's boot stalled for 24 s on per-page calls. Here:
  - a window's creation is one call per pool heap it touches, plus none for
    holes (a reserved buffer begins unmapped);
  - remaps are batched per submission, one call per window and heap;
  - `CHURN` bounds the calls per window;
  - the line counts calls and microseconds.

  If the calls show on the chain, stage 3's batching across windows comes
  first.
- **The paging queue.** Mapping changes are queued work. Too many make the
  card wait for its page tables. That is the same bound as above.
- **Card memory pressure.** The pool competes with textures and card
  copies on a 12 GB card. The 80 % rule and the cap bound it. WDDM may
  demote DEFAULT heaps under pressure, which is slower but correct.
- **The small sends.** 64-byte runs are "pairs" stored by one dispatch
  (`send.rs`, runs of 256 bytes or less), not one copy command each.
- **Driver behaviour.** Several reserved buffers on one tile are aliases.
  D3D12 allows it for buffers, and XCL relies on it on NVIDIA. A tile mapped
  to nothing reads zeros only from tier 2 (`refused()` checks; the 3060 is
  tier 3). A shader read past a window's end is as with any buffer. One
  inside a hole reads zeros, with no MMU fault.
- **The hashing on the submitting thread.** See the time note above. If
  `send::STATS[3]` grows by more than the refresh time it saves, stage 1b
  is the fix.

## The plan

Each stage is a value of a switch, read once, off by default. Each is A/B'd
in pairs of runs on the autopilot's route against the stage before. The
windows are made as the world loads, so an A/B inside one run is not
possible.

1. **Stage 1, windows over views (built): `VICTORY_PAGE_TILES=1`.**
   - Windows outside buffers whose pages are all views or holes of nothing
     are copies in the card's memory without a CPU side, on shared page
     tiles. Sends are cut by chunk hashes. Windows follow remaps. A window
     leaves the shared tiles on a declared write or on churn.
   - It needs `VICTORY_CARD_NO_CPU_SIDE=1` and tier 2. Without them it is
     off, said once.
   - Every 10 s it writes a line `page tiles:` with: windows and their MB,
     tiles and alias tiles saved, heaps, windows made, let go and refused,
     sends asked, sent, held already and of no page, remaps, private
     windows, mapping calls and µs.
   - Files: `pagetile.rs` (new); `shadow.rs` (the window, its drop,
     `card_side_with`); `host/send.rs` (`take` cuts the sends); `host.rs`
     (`card_before`, `sweep`); `inplace.rs` (`page_keys`, `section_base`,
     the hooks).
   - Done when, against the same route without it:
     - "sent" is 30 % or less of "asked";
     - the take's µs grow by less than the refresh µs they save;
     - minimum free RAM is up by 1 GB or more;
     - ms per 1,000 draws is no worse than q15's 21.4;
     - there is no device removal in 30 min and frame captures are
       unchanged.
2. **Stage 1b: the hashing on the wide workers**
   (`VICTORY_PAGE_TILES_WIDE=1`). Pieces grouped by tile, one tile per job
   (`shadow::wide_each`). `pagetile.rs` only.
3. **Stage 1c: lazy tiles** (`VICTORY_PAGE_TILES=2`, after
   `XCL_SPARSE_LAZY`).
   - A page gets its tile at its first send, not when a window is made.
     That send maps it, in `card_before`, ahead of the copy.
   - The window's creation sends nothing whole, and pages nobody asks stay
     mapped to nothing (zeros). That is today's semantics of a window copy,
     which is zeros where nothing was asked.
   - Run 60 asked for 1.6 GB of 3.3 GB of windows, so this halves the
     VRAM.
4. **Stage 2: title buffers in views** (`VICTORY_PAGE_TILES=3`).
   - Buffers whose memory is views (`Cover::Run`, `Cover::Scattered`) get
     tiles too, big ones (`cards()`) first.
   - Shader writes stay on the shared tiles.
   - The card compare finds the pieces, and the landing puts them into
     title memory and the tile's hashes, chunk by chunk as XCL's
     `land_page` does: a chunk as sent takes the GPU's bytes and their
     hash, and one the CPU wrote since keeps the CPU's bytes.
   - The flights' rule (`Shadow::pending`) moves from the copy to the tile.
     While a submission in flight may write a tile, no send to that tile is
     taken, from any window.
   - Files: `shadow.rs` (`card_merge`, `land_card` for tiled copies),
     `land.rs`, `pagetile.rs` (per-tile flights).
   - Decided by the landed bytes in the probe's Section row, and no
     difference in captures.
5. **Stage 3: remaps at scale** (`VICTORY_PAGE_TILES_REMAP=1`).
   - The GPU's tiled heap that CopyPageMappings fills (`xmem::map_aliases`)
     is covered by windows and buffers that follow by mappings, with all
     the submission's remaps in one call per resource.
   - Copies of the same title range made again (idle windows let go,
     finer window grids) take their mappings from a live one with
     `CopyTileMappings` instead of one `UpdateTileMappings` per heap.
   - Decided by the "neither" class and the mapping µs.
6. **Stage 4: textures by page.** Texture refreshes read view memory by
   page, so a page shown under several textures is read once and only
   pages written since go. This is a CPU page map like XCL's `PageMap`.
   The host copies stay detiled. This is a separate item from the tiles:
   the 33 % of the Section share and 4.1 ms of the chain.
7. **Defaults.** Stage 1 goes on by default on NVIDIA only once two route
   runs show its criteria and a 30-minute run shows no device removal.
   `VICTORY_CARD_NO_CPU_SIDE` must be on by default first.

## A run

```
VICTORY_PAGE_TILES=1 VICTORY_CARD_NO_CPU_SIDE=1 VICTORY_PROBE_LAYOUT=1
```

Add `VICTORY_SUBMIT_LOCK_FIRST=1` to let the submitting thread take the page
tiles' lock ahead of the recording threads that make windows. It is the port
of XCL's switch. Our submit path has no other lock that other threads poll
with try-locks, so the switch governs this one only.

A/B: the same with `VICTORY_PAGE_TILES` unset. Read these:

- the `page tiles:` lines;
- the probe's Section row;
- `send::STATS` in the frame-rate line (the take's µs);
- free RAM;
- ms per 1,000 draws.
