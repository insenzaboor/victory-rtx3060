# Title memory by type

Status: built, behind `VICTORY_MEM_TYPES=1` (or `=2`) and `VICTORY_COHERENCY=1`,
both off by default. Neither has run in the game yet. The probe split by type
(`VICTORY_PROBE_LAYOUT=1`) is built too and has not run either. Code:
`crates/victory-gpu/src/memtypes.rs` (types and policy),
`crates/victory-gpu/src/coherency.rs` (the title's coherency points), and
`crates/victory-hle/src/modules/xmem.rs` (what the title asks for).

Ported from the av-exact tree (`930ae1c6a`, `e3722dc5c`, this note as of
`3cf247ec3`) onto trustno1's, on top of the classification and the layout
probe's split by type that the diagnostics port brought (`66caa7b29`). Not
ported: `VICTORY_SKIP_WC_BACK` (`wcback.rs`, not in this tree); what is said
of it below is av-exact's. trustno1's own `VICTORY_WC_NO_BACK` keeps its own
record of write-combined memory and is unchanged.

## Why

On the console, every allocation says what kind of memory it is:

- memory only the GPU reaches;
- memory the CPU caches;
- memory the CPU writes through write-combining for the GPU to read;
- memory both processors see coherently.

We treat almost all title GPU memory alike. A copy (`shadow.rs`) is refreshed
from what the write watch says the CPU wrote. What shaders are declared to
write is snapshotted or hashed on the card, compared, fetched back and landed
in title memory (`land.rs`). Every type pays for every step.

In run q15 (`run-q15-layout-probe-20261127-122309.log.err`), landing is the
expensive end. Per frame:

- 12,393 pieces of 64 KiB compared on the card;
- 571 of them fetched (29.5 MB), with 10 more waits for the card (6.6 ms);
- 18.3 ms merging what was fetched on the landing thread (59.5 ms on all
  threads).

Most of those bytes are in memory the title asked to be write-combined.

## What the title asks for, per the platform contract

The facts below are marked with their source:

- **P**: per the platform contract (what the console's memory system and
  graphics driver promise a title);
- **C**: our code or the title's calls show it;
- **I**: still inferred.

Constant values are the platform's own, used for compatibility. The public
`winnt.h` values are checked by `memtypes::tests::the_bits_are_the_public_ones`.

### `XMemVirtualAlloc` protection

A protection has two halves (P):

- **The CPU half** is the ordinary Windows protection. Its cache attribute is
  one of:
  - plain (cached);
  - `PAGE_NOCACHE` 0x200;
  - `PAGE_WRITECOMBINE` 0x400.
- **The GPU half** is exactly one access kind, plus two modifiers. Graphics
  memory must give it explicitly. There is no default derived from the CPU
  half.

| Bits | Name | Meaning | |
|---|---|---|---|
| `0x800` | `PAGE_GRAPHICS_NOACCESS` | the GPU has no access | P |
| `0x1000` | `PAGE_GRAPHICS_READONLY` | the GPU reads | P |
| `0x2000` | `PAGE_GRAPHICS_READWRITE` | the GPU reads and writes | P |
| `0x4000`, `0x8000`, `0x10000` | `PAGE_GRAPHICS_EXECUTE`, `_EXECUTE_READ`, `_EXECUTE_READWRITE` | the GPU executes it (command buffers, indirect arguments, shaders), and reads or writes it | P |
| `0x20000` | `PAGE_GRAPHICS_COHERENT` | GPU accesses are I/O-coherent with the CPU's caches ("onion"): the GPU looks into the CPU's caches when it reads, and clears stale CPU lines when it writes back | P |
| `0x40000` | `PAGE_GRAPHICS_NOCACHE` | the GPU does not cache it (Series X\|S only); used for command buffers and fence write-back memory, so that the GPU's writes reach memory at once | P |

Rules (P):

- **Cache attributes are fixed when a range is reserved.** A commit cannot
  change write-combined or uncached. If it tries, the commit succeeds and the
  original attributes stay. `memtypes::title_memory_committed` keeps them in
  the same way.
- **A placeholder's protection says nothing.** A placeholder
  (`MEM_RESERVE_PLACEHOLDER` 0x40000) is always reserved with no access. Its
  real page size and protection come with `MEM_REPLACE_PLACEHOLDER`, one
  piece at a time.
- **A mappable reservation's protection is what its views get.** A
  reservation made for physical-page mappings (XMem flag `XMEM_MAPPABLE`)
  carries the protection and cache attributes that every page mapped into it
  will have. `XMemMapPhysicalPages` takes no protection.

### XMem flags (P)

| Bits | Field |
|---|---|
| 0-2 | `1` the title's memory (CPU); `3` graphics (bit 1: in the GPU's page tables); `7` graphics below 4 GiB |
| `0x10` | the tools partition |
| `0x20` | a reservation for physical-page mappings (`XMEM_MAPPABLE`) |
| `0x40` | a 2 MiB aligned address |
| bits 7-9 | the bandwidth class: `0x80` standard required, `0x180` standard preferred, `0x280` GPU-optimal required, `0x380` GPU-optimal preferred. Only Series X in its advanced memory mode reads it; the Series S ignores it. |
| bits 12-14 | a limit on the address: `v` means `47 - v` bits (`0x7000` is 40 bits) |
| bits 40-63 | a four-character tag |

So q15's flags decode as follows:

| Flags | Meaning |
|---|---|
| `0x183` | graphics, standard bandwidth preferred |
| `0x283` | graphics, GPU-optimal required |
| `0x181` | CPU only, standard preferred |
| `0x23` | graphics, mappable |
| `0x21` | CPU only, mappable |
| `0x3` | graphics |
| `0x7` | 32-bit graphics |

Our earlier guesses were wrong in two places. `0x20` is not a page-size field
but "mappable", and `0x100`/`0x200` are not a coherence field but the
bandwidth class.

### What run q15 asked for

These come from the log's `title memory asked for as protection` lines. The
kinds shown are after our rewriting (the 64 KiB reservations become host
placeholders).

| Protection | Kind | XMem flags | What | Size | Class |
|---|---|---|---|---|---|
| `0x22004` | reserve + commit | `0x183` | private, at `0x900000000` and `0x998800000` (and one more) | 1,614 MB in 3 | cached, coherent |
| `0x2404` | reserve + commit | `0x283` | private, at `0x948a00000` | 1,277 MB | write-combined |
| `0x42404` | reserve + commit | `0x283` | private, at `0x998700000` | 64 KiB | **GPU-uncached** (was "write-combined") |
| `0x2004` | reserve + commit | `0x283` | private, at `0xaaea00000` | 4 MB | cached, not coherent ("cached garlic") |
| `0x4` | reserve + commit | `0x181` | private, CPU only | 33 MB in 2 | CPU only |
| `0x2004` | mappable, 64 KiB | `0x23` | views, at `0x9b6000000` | 3,977 MB | cached, not coherent |
| `0x2404` | mappable, 64 KiB | `0x23` | views, at `0xac2420000` | 1,795 MB | write-combined |
| `0x801` | 64 KiB reservation | `0x3` | at `0x500000000` | 16 GB | page-mapping copies' target |
| `0x4` | mappable, 64 KiB | `0x21` | at `0x100000000`, and 400 small ones | 16 GB and more | CPU only |
| `0x1` | placeholder (32-bit) | `0x7` | the 32-bit heap, at `0x34a0000` | 185 MB | placeholder: none until replaced |

- **The 32-bit heap (P, C).** It is a true placeholder. Its "no access" is no
  puzzle: its pieces get their protection when the title replaces them. We
  used to drop that protection (the replace call returned early in `xmem.rs`).
  It is now recorded (`memtypes::title_memory_replaced`) and logged. The next
  run's `title memory asked for as protection` lines will show what the world
  heap really is.
- **The `0x801` reservation (P).** It is where the GPU's page-mapping copies
  (`CopyPageMappings`, `xmem.rs` `map_alias`) put pool pages for tiled
  resources. Those copies write only the GPU's page tables, never the CPU's
  (P). The GPU's access there is that of the source pool's pages, whatever the
  destination's own protection says. So the GPU-side protection of an address
  that can be a mapping target is not binding.

### `XMemAlloc` attributes (P)

The attributes are a `ULONGLONG` with these fields:

| Bits | Field |
|---|---|
| 0-13 | object type |
| 14-15 | page size: 4 KiB, 64 KiB, 2 MiB |
| 16-23 | allocator id: 0-127 the game, 128 Direct3D, 128-191 the platform, 192-255 middleware |
| 24-28 | alignment as log2 (0: any; the system's allocator gives at least 16 bytes) |
| 29-32 | memory type |
| 33 | an address below 4 GiB |

Our decoding (`xmem.rs`) had the right layout.

Each memory type has a fixed protection and is graphics memory or not
(`memtypes::xalloc_protection`):

| Code | Type | Protection | Class |
|---|---|---|---|
| 0 | CPU heap, cached | `0x4` | CPU only |
| 1 | graphics, write-combined | `0x2404` | write-combined |
| 2 | graphics, write-combined, GPU read-only | `0x1404` | GPU read-only |
| 3 | graphics, cached, coherent | `0x22004` | coherent |
| 4 | graphics, cached, not coherent, GPU read-only | `0x1004` | GPU read-only |
| 5, 6 | command buffers, write-combined or cached | GPU execute-write, GPU-uncached | GPU-uncached |
| 7-9 | physical (pinned), cached, write-combined, uncached | no GPU bits, not in the GPU's page tables | CPU only |
| 0xA | graphics, GPU-uncached (fence write-back) | `0x62004` | GPU-uncached |
| 0xB | shader code | GPU execute-read | GPU read-only |
| 0xC | indirect arguments, write-combined | GPU execute-write | write-combined |

So q15's codes are these (P for the type, C for the matching to resources):

- **Code 1** (4 calls, 80.6 MB): the committed default-heap resources. A
  default heap is write-combined graphics memory with no CPU access through
  Direct3D.
- **Code 3** (12 calls, 1.1 MB): the upload and readback resources, which are
  coherent.
- **Code 7** (2 calls, 10.4 MB): pinned CPU memory that the GPU cannot reach.

`XMemAllocatePhysicalPages` takes XMem flags, not attributes. Its "code 0" in
the probe was a misreading, and the probe no longer counts it as a code.

### D3D12 and D3D12.X (P)

- **Heap types.** These are `DEFAULT` 1, `UPLOAD` 2, `READBACK` 3 and
  `CUSTOM` 4. The CPU page properties are `NOT_AVAILABLE` 1, `WRITE_COMBINE`
  2 and `WRITE_BACK` 3.
- **How a unified-memory adapter maps them:**

  | Heap type | CPU page property |
  |---|---|
  | upload | write-combined (write-back if the memory is cache-coherent) |
  | default | not available |
  | readback | write-back |

  On the console the default heap is write-combined graphics memory (type
  1), and committed upload and readback resources are coherent (type 3).
- **Resource states.** Upload resources stay in `GENERIC_READ`, readback
  resources in `COPY_DEST`.
- **Resources at an address.** A resource made at a title address
  (`CreatePlacedResourceX` and the like) has the type of the memory there.
  The probe counts the 122,197 such resources of q15 by that type
  ([Measuring](#measuring)).
- **Heap flags.** `D3D12_HEAP_FLAG_ALLOW_WRITE_WATCH` is `0x200`. The Xbox
  flag that allows indirect buffers is `0x2`.

### The GPU's address space (P)

- **One address space.** The CPU and the GPU share one virtual address space
  for graphics memory, in the low 1,024 GB.
- **The low 4 GiB** are kept for 32-bit graphics allocations. Addresses there
  are handed out between 2 and 4 GiB. Ours are lower (the heap is at
  `0x34a0000`); the title only needs 32 bits.
- **Other graphics addresses** lie above 4 GiB and below the end of the GPU's
  page tables. With the default 20 MB of page tables that end is about
  159 GB; `D3D12ConfigureVirtualMemoryX` changes it.

## The coherency contract (P)

The GPU's caches on the Series X|S work like this:

- Inside the GPU, every client writes through to, or reads from, the GPU's L2.
  The GPU never needs to flush its L2 for its own sharing.
- The L2 is not coherent with the CPU.
- Pages with `PAGE_GRAPHICS_NOCACHE` bypass the GPU's caches entirely.

### CPU writes reaching the GPU (what a refresh stands for)

| Memory | What the title must do before GPU work reads its writes |
|---|---|
| coherent | nothing on the CPU (the GPU looks into the CPU's caches); stale GPU lines are invalidated at the top of the pipe |
| write-combined | drain the write-combining buffers (any fence, kernel call or submission does) |
| cached, not coherent | write its own lines back (`CLWB`/`CLFLUSH`), in whole lines |
| GPU-uncached | as its CPU half says; the GPU reads memory directly |

In every case, the GPU is only owed the writes made before the submission
whose work reads them.

### GPU writes reaching the CPU (what a landing stands for)

| Memory | When the CPU is guaranteed to see the GPU's writes |
|---|---|
| any memory the GPU caches (coherent, write-combined, cached), when the GPU may write it | only after the work is done, **and** a write-back of the GPU's L2 has been done after it, **and** the CPU has observed a completion that follows both (a fence's value, a value written at the bottom of the pipe); for cached, non-coherent memory the CPU must also drop its own stale lines first |
| GPU-uncached | as soon as the GPU has written; the CPU may poll it |

The title asks for the GPU's L2 to be written back in these places. Our hooks
are in `coherency.rs`, `queue.rs` and `list.rs`:

- **A queue's plain `Signal`.** The driver flushes before the fence moves.
- **`Signal2X`'s bottom-of-pipe sync parameters.** Their flags may ask for a
  whole write-back (GL2 write-back `0x8000`), a ranged one (with
  `GL2_RANGE` `0x1000` and a base and size; a base of 0 with the size
  `0xFFFFFFFFFF00` means everything), or none at all.
- **A list's pipeline syncs** (top or bottom of the pipe). These take the same
  flags as `Signal2X`.
- **A list's bottom-of-pipe value writes.** Their older flush flags write the
  L2 back with `0x800` (bottom of the pipe) or `0x40000` (top).

q15's pipeline syncs show the title asking for these write-backs. With partial
flushes only, there is no write-back (`0x700000`, `0x100000`). Full write-backs
with invalidates come as `0xc380`, `0xc3c0` and `0xc280`.

### What each step may skip

Given the contract, each step can skip as follows. The step names are those
of the shadows: refresh, compare and land.

| Memory, by its address's protection | Refresh | Compare and landing |
|---|---|---|
| private, CPU no access, GPU access | never: the CPU cannot write it | never: the CPU cannot read it |
| private, GPU read-only, execute, or no GPU access | needed | never: the GPU cannot write it |
| GPU-uncached, GPU-writable | needed | needed, **at once**: the CPU may read it without any fence |
| GPU-cached, GPU-writable (coherent, write-combined, cached) | needed, before the submission that reads it | needed, but **not before** the next L2 write-back that a completion the CPU observes follows. It may wait and be coalesced until then. It may never be dropped: a later write-back makes the GPU's bytes visible. |
| views of physical pages | the CPU half is binding, but the pages show at other addresses too | the GPU half is not binding (page-mapping copies) |
| a placeholder | nothing until it is replaced | as for refresh |

**The write-combined cut is not part of the contract.** `VICTORY_MEM_TYPES`
and `VICTORY_SKIP_WC_BACK` leave writes to write-combined memory on the card.
The CPU may legally read write-combined memory after a write-back and a fence.
It is slow, but allowed. The cut is a bet on what this title does (that it
reads back only short results), and the `KEEP` exceptions are there because
the bet fails for some ranges.

## Where we were wrong

These were correctness bugs:

1. **Memory the GPU does not cache was taken as write-combined.**
   `class_of_protect(0x42404)` said write-combined, so `VICTORY_MEM_TYPES`
   left the GPU's writes there on the card. Only the 1 MiB `KEEP` exception
   saved the title's 64 KiB, and `VICTORY_SKIP_WC_BACK` (with its `KEEP` of 0)
   skipped it outright. On the console, the GPU's writes to such memory reach
   the CPU without any fence; it is what a title polls. It is now the
   GPU-uncached class, always on the full path, and `wholly_wc` no longer
   counts it.
2. **A placeholder's replacement protection was dropped.** The protection given
   when replacing a 64 KiB placeholder was never recorded, nor was a commit
   inside an earlier reservation. The memory-type map, and the probe's types,
   then held the placeholder's meaningless "no access" for the 32-bit heap.
   `VICTORY_MEM_TYPES=2` judged its views by a protection they do not have.
3. **`VICTORY_UMA_DRIVER` took any bit from 0x800 up as GPU access.** It read
   the bits above 0x7ff, so 0x800 ("no GPU access") counted as GPU access,
   and so did the modifiers alone. It now asks for a real GPU access bit and
   graphics XMem flags.
4. **`XMemAllocDefault`'s 32-bit path recorded every memory type as CPU-only
   read-write.** It now takes the type's own protection, and plain CPU flags
   for the physical types.

These were incomplete or wrong in less critical ways:

5. **`XMEM_2MB_ALIGN` (0x40) was ignored.** The title does not pass it; it is
   honoured now.
6. **The probe read `XMemAllocatePhysicalPages`' flags as an `XMemAlloc` code.**
   It no longer does, and the codes now print with their names.
7. **`XMemVirtualQuery` reports graphics flags and no tag for every committed
   page.** That is a shortcut, left as it is: the title's only caller wants
   graphics memory.
8. **The memory-type map covers only `XMemVirtualAlloc`.** Most `XMemAlloc`
   memory comes from the host heap, so its type is not in the map. This is a
   missed optimization: code 1 is default-heap memory, and code 7 is memory
   the GPU cannot reach.
9. **The design said the read-backs must land before a fence moves.**
   (`gpu-feed.md` item 10.) That holds only for fences with a write-back
   before them. A fence the title moves with `Signal2X` and no write-back
   tells the CPU nothing about GPU-cached memory.

These are missed optimizations elsewhere:

10. **`map_alias` changes the CPU's mappings.** The console's page-mapping
    copies change only the GPU's page tables: 589,597 remaps in q15, each an
    unmap and a map under the address-space lock. A GPU-side table (the
    per-page model in `av-pagetile`) could stand in for the CPU's views.
    `VICTORY_PAGE_MAP_GPU_ONLY=1` (off by default) now keeps the views of
    copies into memory the CPU cannot reach in the books alone, as
    `VICTORY_SOFT_VIEWS=copies` keeps all of them
    ([landing-deferred.md](landing-deferred.md#victory_page_map_gpu_only1)).

## The policy

| Class | Refresh (CPU writes up) | Declared shader writes: snapshot or hash, compare, fetch, land | Switch |
|---|---|---|---|
| GPU only, private | **never** | **never**; a CPU touch takes the full path from then on | `MEM_TYPES=1`, `COHERENCY=1` |
| GPU read-only or no GPU access, private | as before | **never** | `MEM_TYPES=1` (read-only), `COHERENCY=1` (both) |
| write-combined, private | as before | **never**, except ranges of at most `VICTORY_MEM_TYPES_KEEP` bytes (1 MiB) and ranges with a page the CPU wrote in the last 300 frames | `MEM_TYPES=1` (a guess, not the contract) |
| write-combined, views | as before | as the line above | `MEM_TYPES=2` (a guess) |
| GPU-uncached | as before | as before, always | both |
| everything else | as before | as before | |

"Not declared" is one cut, made in `memtypes::shader_writes`. The two places
that declare shader writes call it: `draw.rs`, for root unordered-access views
and for unordered-access buffer views. The range is not handed to
`Shadow::gpu_writes`. So there is no snapshot of it, no range in the card's
plan (no hash, no compare), no fetch, no landing, and no flight for the relay.

The copy is marked written (`Shadow::written_on_card`). A title copy made on
the card from that memory therefore reads the copy (`host/place.rs`), which is
newer than title memory.

Two kinds of declaration stay as they are:

- the title's own GPU copies (`place.rs`);
- the steps we do on the card in place of the title's CPU (`card_steps.rs`).
  On the console the title's CPU wrote those bytes, and must find them in
  title memory.

The refresh of GPU-only memory is cut at `Shadow::update`. The copy keeps what
it had (zeros when made), and what shaders write stays in it.

## Why each skip is correct

**GPU-only, refresh and landing (P).**

- The console's CPU cannot write or read memory whose CPU half is no access;
  an access faults.
- The host commits the memory without access as well, so a title access the
  console would not have made shows up as a fault. The fault handler
  (`watch.rs` → `memtypes::cpu_touched`) then makes the reservation readable
  and writable, counts it, and from then on that memory takes the full path.
  This is a fallback, not a correct path: the console would have faulted.
- Only private memory counts here. The pages of views show at other
  addresses.

**No GPU write, landing (P).** The GPU's page tables give it no write access to
memory without a GPU write bit. Only private memory counts, because a
page-mapping copy can give the GPU write access at an address whose own
protection says otherwise. The steps done on the card in place of the CPU
are not declared through this path, so they keep landing.

**GPU-uncached, always (P).** The GPU's writes reach memory with no write-back,
so the CPU may read them without a fence.

**Write-combined (a guess about this title, not P).** The title reads big GPU
results from write-combined memory rarely, if ever. The exceptions keep the
short results (`KEEP`) and the pages both sides write on the full path.

## Coherency points: what is next

The contract would let the landing of GPU-cached memory wait from one flight
to the next, as long as no completion the CPU observes has a write-back since
the GPU wrote. Building that means a flight's declared ranges stay open across
flights. It changes `shadow.rs` and the relay in `host.rs`, and whether it pays
depends on how often the title's tells come without a write-back.

`coherency.rs` counts exactly that (with `VICTORY_COHERENCY=1` or
`VICTORY_PROBE_LAYOUT=1`):

    coherency points (VICTORY_COHERENCY): queue Signal ...; Signal2X writing the GPU's L2 back all ..., in part ...,
    not at all ...; list syncs writing back all ..., in part ..., not ...; bottom-of-pipe value writes writing back ...,
    not ...; tells with a write-back since the one before ..., without ...

Lists are counted when they are recorded, so this is close to the order they
run in, not exact. Read "tells without" against the flights a frame:

- If most tells come without a write-back, coalescing the landings across
  flights pays. The upper bound is the compares and fetches of ranges
  rewritten between write-backs.
- If every tell has one, the relay's order is already as late as the contract
  allows.

Built behind `VICTORY_LAND_DEFERRED=1` (off by default):
[landing-deferred.md](landing-deferred.md).

## Measuring

With `VICTORY_PROBE_LAYOUT=1`, the probe keeps a type for every 64 KiB page:
the class of the protection the page was reserved with, replaced with or
committed with. Beside its lines by region, it writes:

    traffic by memory type, write-combined, not in views: CPU-written bytes refreshed
    ... (... a frame) in ... refreshes; write faults ...; GPU-written bytes landed ...
    (... a frame) in ... pieces; texture bytes read ...; shadows made ...
    traffic by memory type, write-combined, views of physical pages: ...
      XALLOC memory-type codes: code 1 (graphics, write-combined): ...x ... MB, ...
      D3D12.X resources at an address, by the memory type their address was reserved
      with: cached ...x ... MB, write-combined ...x ... MB, ...
    verdict, memory types (VICTORY_MEM_TYPES): of ... MB landed, ... (... %) lies in
    memory level 1 leaves on the card, ... (... %) at level 2; GPU-only memory refreshed ...

## Switches

- **`VICTORY_COHERENCY=1`.** Only what the contract guarantees, for private
  memory:
  - GPU-only memory is neither refreshed nor landed;
  - nothing is declared in memory the GPU cannot write;
  - the coherency points are counted.

  Off (unset, or anything else), nothing changes.
- **`VICTORY_MEM_TYPES=1`.** The level-1 policy above, write-combined guess
  included. **`=2`** adds write-combined views.

  Off (unset or `0`), nothing changes. The reservations are not even recorded
  unless one of the other switches is set.
- **`VICTORY_MEM_TYPES_KEEP=<bytes>`** (default 1048576). Write-combined ranges
  up to this long are still declared.
- **With `VICTORY_AB`** naming `VICTORY_MEM_TYPES` or `VICTORY_COHERENCY`
  (diagnostics builds), the named switch turns on and off while the title
  runs.
- **`VICTORY_SKIP_WC_BACK`, `VICTORY_SKIP_WC_KEEP` and `VICTORY_LAND_NOT`**
  work as before, on what is still declared. GPU-uncached memory is no longer
  write-combined for `VICTORY_SKIP_WC_BACK`.

The line `VICTORY_MEM_TYPES/VICTORY_COHERENCY: shader-written ranges left on
the card: ...` comes each time the count of ranges left out reaches 64, 128,
256 and so on. It gives the bytes by class, the ranges kept and why, the
refreshes left out, and the GPU-only reservations touched.

## Expected traffic removed

- **`VICTORY_COHERENCY=1`: almost nothing in q15.** No private reservation there
  is GPU-only, GPU read-only or without GPU access, except the 33 MB CPU-only
  commits, which shaders do not write. Its worth in q15 is correctness (the
  GPU-uncached fix applies with or without it) and the coherency-point counts,
  which say whether coalescing landings across flights is worth building.
- **`VICTORY_MEM_TYPES=1`.** It removes the fetches and landings of
  write-combined private memory: about 10 MB a frame fetched in q15. That is
  most of the 9.2 MB a frame the probe landed in private memory, together with
  its compares on the card. At q15's rate (29.5 MB fetched, 18.3 ms merging on
  the landing thread), that is about a third of the fetches and of the merging.
  GPU-only and GPU read-only memory carry nothing in q15.
- **`VICTORY_MEM_TYPES=2`.** Up to 12 MB a frame more fetched from
  write-combined views, less what the CPU-written exception keeps. Those
  copies also send 11 MB a frame up, and one of them (`0x3200000`) is written
  by both sides. With the replacement protections now recorded, the 32-bit
  heap's pieces are judged by their real type.
- **Refreshes** (bytes sent up) do not change at any level, apart from GPU-only
  memory, of which q15 has none.

## Risks

- **A title that reads big results from write-combined memory.** It reads
  stale bytes: a wrong picture or wrong logic, not a crash. Raise
  `VICTORY_MEM_TYPES_KEEP`, or use `VICTORY_COHERENCY=1` alone, which does not
  make this cut.
- **Other copies of the same bytes.** A window or a texture over the same title
  memory reads title memory, which lacks what the GPU left on the card.
- **The first write of the CPU after the GPU's.** The CPU-written exception
  works from the next declaration on.
- **A copy made anew** over the same memory starts from title memory, which
  lacks what was left on the card.
- **The fallback for GPU-only memory** runs in the fault handler, which must not
  take a lock that the faulting thread could hold. It only tries the map's read
  lock, and gives up (the fault then goes on as before) if a writer holds it.
- **Replacement records split the reservation they lie in**
  (`memtypes::record_within`). A title that replaces many small pieces leaves
  many small records. Each lookup is a single `BTreeMap` search, so this is
  cheap.
- **Not run.** Unit tests and `cargo check` only.

## A game run

    VICTORY_COHERENCY=1 VICTORY_MEM_TYPES=1 VICTORY_PROBE_LAYOUT=1

Use the run's other switches as in q15, without `VICTORY_LAND_NOT` and
`VICTORY_SKIP_WC_BACK` (they would hide what these do).

Compare with q15:

- the bus line's fetched bytes;
- the card line's pieces compared and fetched;
- the landing line's merging time;
- the probe's `traffic by memory type` lines.

Then read:

- the `coherency points` line;
- the new `title memory asked for as protection` lines for the 32-bit heap's
  replacements (kind with `0x4000`).

Then run `VICTORY_MEM_TYPES=2`. In a diagnostics build,
`VICTORY_AB=20,VICTORY_MEM_TYPES` with `VICTORY_MEM_TYPES=1` gives the A/B in
one run.

Look at the picture wherever the title shows exposure, reflections and
anything else read back.
