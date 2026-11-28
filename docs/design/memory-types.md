# Title memory by type

Status: built, behind `VICTORY_MEM_TYPES=1` (or `=2`), off by default. Not yet
run in the game. The probe split by type (`VICTORY_PROBE_LAYOUT=1`) is built
too and has not run either. Code: `crates/victory-gpu/src/memtypes.rs`.

Ported from the av-exact tree (`930ae1c6a`) onto trustno1's, on top of the
classification and the layout probe's split by type that the diagnostics port
brought (`66caa7b29`). Not ported: `VICTORY_SKIP_WC_BACK` (`wcback.rs`, not in
this tree). trustno1's own `VICTORY_WC_NO_BACK` keeps its own record of
write-combined memory and is unchanged; with both on, write-combined ranges
`VICTORY_MEM_TYPES` leaves undeclared never reach it.

## Why

On the console every allocation says what it is: memory only the GPU
reaches, memory the CPU caches, memory the CPU writes through write-combining
for the GPU to read, memory both see coherently. We treat almost all title
GPU memory alike. A copy (`shadow.rs`) is refreshed from what the write watch
says the CPU wrote, what shaders are declared to write is snapshotted or
hashed on the card, compared, fetched back and landed in title memory
(`land.rs`). Every type pays for every step.

In run q15 (`run-q15-layout-probe-20261127-122309.log.err`) the landing is the
expensive end. Per frame: 12,393 pieces of 64 KiB compared on the card, 571
of them fetched (29.5 MB) with 10 more waits for the card (6.6 ms), and 18.3 ms
merging what was fetched on the landing thread (59.5 ms on all threads). Most
of those bytes are in memory the title asked to be write-combined.

## What the title asks for

Each fact is marked **C** (confirmed: our code shows it, or a public source
says it) or **I** (inferred: what the numbers or the names suggest, not
checked against the console).

Sources: the protection constants of the public `winnt.h` (Windows SDK, as
the `windows-sys` crate has them; `memtypes::tests::the_bits_are_the_public_ones`
checks ours against them); the public `d3d12.h` (as the `windows` crate has
it); the public GDK pages on `XMemAlloc` (devdocs.xbox.com: `XMEMALLOC_ROUTINE`,
`XALLOC_ALLOCATOR_IDS`). `github.com/microsoft/GDK` holds no headers (README,
changelog and assets only; the headers ship in NuGet packages), and the
`XALLOC_ATTRIBUTES` page on learn.microsoft.com is behind the NDA. The GDKX
folder in the project directory was not read.

### `XMemVirtualAlloc` protection

| Bits | Name | Meaning | |
|---|---|---|---|
| `0x01` | `PAGE_NOACCESS` | CPU: no access | C (value) |
| `0x04` | `PAGE_READWRITE` | CPU: read and write | C (value) |
| `0x200` | `PAGE_NOCACHE` | CPU: not cached | C (value) |
| `0x400` | `PAGE_WRITECOMBINE` | CPU: write-combined | C (value) |
| `0x800` | `PAGE_GRAPHICS_NOACCESS` | GPU: no access | C (value) |
| `0x1000` | `PAGE_GRAPHICS_READONLY` | GPU: read | C (value) |
| `0x2000` | `PAGE_GRAPHICS_READWRITE` | GPU: read and write | C (value) |
| `0x4000`, `0x8000`, `0x10000` | `PAGE_GRAPHICS_EXECUTE`, `_EXECUTE_READ`, `_EXECUTE_READWRITE` | GPU: execute, with read, with write | C (value) |
| `0x20000` | `PAGE_GRAPHICS_COHERENT` | GPU accesses are coherent with the CPU's caches | C (value), I (meaning) |
| `0x40000` | `PAGE_GRAPHICS_NOCACHE` | GPU does not cache it | C (value), I (meaning) |

The names and values are public. That the console takes the low bits for its
CPU and the `PAGE_GRAPHICS_*` bits for its GPU, separately, is inferred: the
names say so, and the title sets both in one protection (`0x22004`).
`xmem.rs` hands the host only the low 9 bits (`HOST_PROTECTION`) (C).

### What run q15 asked for

From the log's `title memory asked for as protection` lines (said for the
1st, 2nd, 4th... call of each kind), and the probe's GPU-bits histogram.

| Protection | Kind | XMem flags | What | Size | Class |
|---|---|---|---|---|---|
| `0x22004` | reserve + commit | `0x183` | private, at `0x900000000` and `0x998800000` (and one more) | 1,614 MB in 3 | cached, coherent |
| `0x2404` | reserve + commit | `0x283` | private, at `0x948a00000` | 1,277 MB | write-combined |
| `0x42404` | reserve + commit | `0x283` | private, at `0x998700000` | 64 KiB | write-combined |
| `0x2004` | reserve + commit | `0x283` | private, at `0xaaea00000` | 4 MB | cached |
| `0x4` | reserve + commit | `0x181` | private, CPU only | 33 MB in 2 | CPU only |
| `0x2004` | 64 KiB placeholder | `0x23` | views, at `0x9b6000000` | 3,977 MB | cached |
| `0x2404` | 64 KiB placeholder | `0x23` | views, at `0xac2420000` | 1,795 MB | write-combined |
| `0x801` | 64 KiB placeholder | `0x3` | at `0x500000000` | 16 GB | no access as reserved |
| `0x4` | 64 KiB placeholder | `0x21` | at `0x100000000`, and 400 small ones | 16 GB and more | CPU only |
| `0x1` | reserve (32-bit) | `0x7` | the 32-bit heap, at `0x34a0000` | 185 MB | no access as reserved |

- The table is C: these are the calls the title made.
- XMem flags: bits 0 and 1 (`3`) mean memory both processors reach and bit 2
  a 32-bit address (C, `xmem.rs` `GRAPHICS`, `ADDRESS_32BIT`). Bit 1 is
  missing exactly where the protection has no GPU bits (`0x181`, `0x21`), so
  bit 1 is likely "the GPU reaches it" (I). `0x20` comes with placeholders and
  `0x80` with commits, perhaps a page-size field (I). `0x100` comes with the
  coherent and CPU-only commits and `0x200` with the write-combined and the
  non-coherent cached ones, perhaps a coherence field (I).
- A placeholder's protection does not settle what its views are. The 32-bit
  heap is reserved with `PAGE_NOACCESS` and no GPU bits, and the title's CPU
  writes it all the time once pages are mapped there (it is the 174 MB world
  heap at `0x3fa0000`, the copy with the most bytes sent up). Either
  `XMemMapPhysicalPages` takes a protection we do not read (our export takes
  three arguments, from the title's calls) or the title changes it later (I).
  So level 1 of the switch leaves views alone, and level 2 takes only the
  write-combined placeholder at its word.
- The `0x801` placeholder (16 GB, nobody's access) is likely the range the
  GPU's page-mapping copies (`CopyPageMappings`, `xmem.rs` `map_alias`) map
  pool pages into for tiled resources: 589,597 of those remaps hit pages the
  GPU used (I). Its pages are shown at other, CPU-written addresses too, so
  "GPU only" by address says nothing about who writes the page. That is the
  physical-page views' business, not this switch's.

### `XMemAlloc` attributes

The attributes are a `ULONGLONG` (C, public `XMEMALLOC_ROUTINE` page),
described by `XALLOC_ATTRIBUTES`, which has an `AllocatorId` member that takes
`XALLOC_ALLOCATOR_IDS` values (C, public `XALLOC_ALLOCATOR_IDS` page). The
field layout is not public. Ours (`xmem.rs`, from the title's calls): 5 bits
of alignment as log2 at bit 24, a memory-type field at bits 29 to 32, and
bit 33 for a 32-bit address (C for what our code reads, I for the console).

| Code | Seen in q15 | What it likely is |
|---|---|---|
| 1 | 4 calls, 80.6 MB, through the title's hook | memory for committed resources in default heaps: the probe's committed resources are 2 x 63.8 MB and 2 x 16.9 MB of "GPU-only" (D3D12 default heap), the same calls and bytes (I) |
| 3 | 12 calls, 1.1 MB | memory for committed upload and readback resources: 3 x 0.5 MB upload and 9 x 0.6 MB readback, again the same (I) |
| 7 | 2 calls, 10.4 MB | not known |
| 0 | `XMemAllocatePhysicalPages`, 4,679 MB | the probe reads those flags as if they were `XMemAlloc` attributes; 0 says only that bits 29 to 32 are clear (I) |

The console's names for the codes were not found in a public source.

### D3D12 and D3D12.X

- Heap types `DEFAULT` 1, `UPLOAD` 2, `READBACK` 3, `CUSTOM` 4; CPU page
  properties `NOT_AVAILABLE` 1, `WRITE_COMBINE` 2, `WRITE_BACK` 3 (C, public
  `d3d12.h`). A default heap has no CPU access in D3D12 (C, D3D12's rules); on
  the console the same is likely (I).
- The title makes no heaps of its own in q15 (the probe has no "CreateHeap"
  line) and 16 committed resources, 81.7 MB (C).
- The 122,197 D3D12.X resources at an address (device method `0x428`,
  `resource.rs` `create_at_address`) take no heap properties: the title
  mapped the memory itself (C). The probe counted them as "GPU-only" because
  our code hands them a default heap (C, `resource.rs`). That label is ours,
  not the title's: their type is the type of the memory at their address.
  The probe now counts them by that ([Measuring](#measuring)).
- D3D12.X heap and resource flags past the public ones were not found in a
  public source. The one the title passes that we know of is "allow display"
  on its back buffers (`D3D12_HEAP_FLAG_ALLOW_DISPLAY`, C, `create_committed3`).

### The classes

`memtypes::class_of_protect` sorts a protection into one of these (C for the
code, I for the console meaning):

| Class | Rule | Console meaning |
|---|---|---|
| GPU only | CPU `PAGE_NOACCESS`, a GPU access bit | the CPU faults on it |
| no access as reserved | CPU `PAGE_NOACCESS`, no GPU access bit | what is mapped there later decides |
| CPU only | CPU access, no GPU access bit (none or `GRAPHICS_NOACCESS`) | the GPU faults on it |
| GPU read-only | CPU access, GPU read or execute without write | the GPU cannot write it |
| write-combined | `PAGE_WRITECOMBINE` and a GPU write bit | CPU streams in, GPU reads and writes; CPU reads are uncached and slow |
| uncached | `PAGE_NOCACHE` and a GPU write bit | both reach it, the CPU does not cache it |
| cached, coherent | `PAGE_GRAPHICS_COHERENT` and a GPU write bit | both reach it and see each other's writes |
| cached | a GPU write bit, nothing else | both reach it; the title flushes caches itself |

## Where the traffic is

### From the q15 log, as it is

The probe split traffic by region kind, not by type. Its totals: private
memory committed at once had 15.1 MB a frame refreshed and 9.2 MB a frame
landed; views of physical pages 22.0 MB refreshed and 9.4 MB landed.

The card's bus line (`host::traffic`, every 30 s) names the eight copies with
the most bytes, with their addresses. Matched to the reservations above, over
the run's 19 lines, per frame (mean of the windows):

| Type of the copy's memory | Up | Fetched |
|---|---|---|
| write-combined views (`0x2404` placeholder) | 11.2 MB | 12.1 MB |
| write-combined private (`0x2404` commit) | 0.0 MB | 10.3 MB |
| the 32-bit heap's views (the world heap) | 8.2 MB | 1.9 MB |
| cached, coherent private | 0.0 MB | 0.0 MB |
| the top eight in all | 19.5 MB | 24.3 MB |
| all copies | 33.3 MB | 40.3 MB |

Of the fetched bytes the top eight name, 92 % lie in write-combined memory.
The write-combined private memory is fetched and never sent up: the CPU does
not write there what the GPU writes. Its 10.3 MB a frame fetched is about all
of the 9.2 MB a frame the probe landed in private memory. The copies
`VICTORY_LAND_NOT`'s list catches are of this memory: `0x2d00000` is the
private one at `0x962440000`, `0x3200000`, `0xc00000` and `0x2a3000` are
views in the write-combined placeholder.

GPU-only memory carries next to nothing in q15. No private reservation is
GPU-only. The committed default-heap resources (XALLOC code 1, 81 MB) lie in
the probe's "unknown" region, which refreshed 0.03 MB a frame.

### Measuring

With `VICTORY_PROBE_LAYOUT=1` the probe now keeps a type per 64 KiB page
(the class of the `XMemVirtualAlloc` protection it was reserved with) and
writes, beside its lines by region:

    traffic by memory type, write-combined, not in views: CPU-written bytes refreshed
    ... (... a frame) in ... refreshes; write faults ...; GPU-written bytes landed ...
    (... a frame) in ... pieces; texture bytes read ...; shadows made ...
    traffic by memory type, write-combined, views of physical pages: ...
      D3D12.X resources at an address, by the memory type their address was reserved
      with: cached ...x ... MB, write-combined ...x ... MB, ...
    verdict, memory types (VICTORY_MEM_TYPES): of ... MB landed, ... (... %) lies in
    memory level 1 leaves on the card, ... (... %) at level 2; GPU-only memory refreshed ...

## The policy

| Class | Refresh (CPU writes up) | Declared shader writes: snapshot or hash, compare, fetch, land | Level |
|---|---|---|---|
| GPU only, private | **never** | **never**; a CPU touch takes the full path from then on | 1 |
| write-combined, private | as before | **never**, but ranges of at most `VICTORY_MEM_TYPES_KEEP` bytes (1 MiB) and ranges with a page the CPU wrote in the last 300 frames | 1 |
| write-combined, views | as before | as the line above | 2 |
| GPU read-only, private | as before | **never** | 1 |
| everything else | as before | as before | |

"Never declared" is one cut, made in `memtypes::shader_writes`, which the two
places that declare shader writes call (`draw.rs`: root unordered-access
views and unordered-access buffer views). The range is not handed to
`Shadow::gpu_writes`, so there is no snapshot of it, no range in the card's
plan (no hash, no compare), no fetch, no landing and no flight for the relay.
The copy is marked written (`Shadow::written_on_card`), so a title copy made
on the card from that memory reads the copy (`host/place.rs`), which is newer
than title memory. Other declarations stay as they are: the title's own GPU
copies (`place.rs`), and the steps we do on the card in place of the title's
CPU (`card_steps.rs`), whose bytes the title's CPU wrote on the console and
must find in title memory.

The refresh of GPU-only memory is cut at `Shadow::update`. The copy keeps
what it had (zeros when made), and what shaders write stays in it.

The cached and coherent classes keep the full path: the title's CPU may read
what the GPU wrote there (coherent memory is where a title puts what both
sides talk through), and nothing in the type says it does not.

## Why each skip is correct

**GPU-only, refresh.** The console's CPU cannot write memory whose CPU
protection is `PAGE_NOACCESS`; a write faults. So title memory there never
holds bytes the CPU wrote, and there is nothing to send up. The host commits
the memory without access as well (`xmem.rs` hands the host the low bits), so
a title write that the console would not have made shows up as a fault. Only
private memory counts: views' pages are shown at other addresses, which the
CPU may write.

**GPU-only, landing.** No CPU reads it on the console, for the same reason.
The card's copy is what every later GPU use reads. If the title's CPU touches
it anyway (our reading of the bits is wrong, or the title changes the
protection itself), the fault handler (`watch.rs` → `memtypes::cpu_touched`)
takes the fault that would have stopped the title: the reservation is made
readable and writable, it is counted, and from then on it takes the full
path. What shaders wrote there before is not in title memory then; a warning
says so. This is the fallback, not a correct path: the console would have
faulted.

**Write-combined, compare and landing.** Write-combined memory is the
console's memory for the CPU to stream into and the GPU to read and write.
CPU reads of it are uncached and slow, so a title reads back from it only
what is small (exposure and the like: `VICTORY_SKIP_WC_BACK` alone turned the
picture black on Peppa's tree, and `KEEP=1048576` fixed it). The compare and
the landing exist only to bring GPU writes to the CPU, so where the CPU does
not read, both go. The card's copy is what every later GPU use reads, and the
CPU's own writes still go up (the refresh is unchanged).

The two exceptions keep what this argument does not cover on the full path:

- Short ranges (at most `VICTORY_MEM_TYPES_KEEP`, 1 MiB): results the title
  does read back.
- Ranges with a 64 KiB page the CPU wrote within the last 300 frames
  (`memtypes::cpu_refreshed` notes pages whose write-watch number went up, as
  refreshes find them): there the CPU and the GPU write the same pages, and a
  refresh would send the CPU's 4 KiB parts up over what the GPU wrote. The
  full path lands the GPU's bytes in title memory first, so what the refresh
  sends carries them. In q15 the private write-combined copies are never
  sent up, so this exception does not take them.

**Write-combined views (level 2).** The same argument, if the placeholder's
protection is what its views are, which the 32-bit heap shows is not always
so. Hence a level of its own.

**GPU read-only, landing.** The console's GPU cannot write it, so a declared
write there writes nothing the title could see.

## Switches

- `VICTORY_MEM_TYPES=1`: the policy for private memory. `=2`: and
  write-combined views. Off (unset or `0`): nothing changes, and the
  reservations are not even recorded unless `VICTORY_SKIP_WC_BACK=1` is set.
- `VICTORY_MEM_TYPES_KEEP=<bytes>` (1048576): write-combined ranges up to this
  long are still declared.
- With `VICTORY_AB` naming `VICTORY_MEM_TYPES` (diagnostics builds) it turns
  on and off while the title runs. The pages the CPU writes are noted in both
  phases.
- `VICTORY_SKIP_WC_BACK` and `VICTORY_SKIP_WC_KEEP` work as before. Their
  reservations now live in `memtypes` (one map for both). They act on what is
  still declared, after `VICTORY_MEM_TYPES`.
- `VICTORY_LAND_NOT=<lengths>` works as before, on what is still declared.
  Its list for this title is write-combined memory: level 1 covers
  `0x2d00000`, level 2 the others, without lengths that change with the
  render size. Its 300-frame window for pieces the title sent up is the
  model for the exception above.

The line `VICTORY_MEM_TYPES: shader-written ranges left on the card: ...`
comes at 64, 128, 256... ranges left out, with the bytes by class, the ranges
kept and why, the refreshes left out and the GPU-only reservations touched.

## Expected traffic removed

- **Level 1:** the fetches and landings of write-combined private memory,
  about 10 MB a frame fetched in q15, which is most of the 9.2 MB a frame the
  probe landed in private memory, with its compares on the card. At q15's
  rate (29.5 MB fetched, 18.3 ms merging on the landing thread) that is about
  a third of the fetches and of the merging. GPU-only and GPU read-only
  memory: nothing in q15.
- **Level 2:** up to 12 MB a frame more fetched from write-combined views,
  less what the CPU-written exception keeps: those copies also take 11 MB a
  frame up, and one of them (`0x3200000`) is written by both sides.
- The refreshes (bytes sent up) do not change at either level.

The probe split in the next run turns these into measured numbers.

## Risks

- **A title that reads big results from write-combined memory.** It reads
  stale bytes: a wrong picture or wrong logic, not a crash. Raise
  `VICTORY_MEM_TYPES_KEEP`, or drop to level 0.
- **Other copies of the same bytes.** A window or a texture over the same
  title memory reads title memory, which lacks what the GPU left on the card.
  `VICTORY_SKIP_WC_BACK` and `VICTORY_LAND_NOT` have the same risk and were
  run without trouble seen.
- **The first write of the CPU after the GPU's.** The CPU-written exception
  works from the next declaration on. A page the CPU writes for the first time
  after the GPU wrote it without landing loses the GPU's bytes in the 4 KiB
  parts the CPU wrote.
- **A copy made anew** over the same memory starts from title memory, which
  lacks what was left on the card (as with the other two switches).
- **Peppa's `VICTORY_SKIP_WC_COMPARE`** left write-combined copies out of the
  compare and lost a device in one run, cause not known. This switch leaves
  the ranges out of the plan altogether instead of keeping them in it
  uncompared, which is a different path, but the same memory.
- **GPU-only fallback** happens in the fault handler, which must not take a
  lock that the faulting thread could hold: it only tries the map's read lock
  and gives up (the fault then goes on as before) if a writer holds it.
- **Not run.** Unit tests and `cargo check` only.

## A game run

    VICTORY_MEM_TYPES=1 VICTORY_PROBE_LAYOUT=1

with the run's other switches as in q15, and without `VICTORY_LAND_NOT` and
`VICTORY_SKIP_WC_BACK` (they would hide what this one does). Compare with q15:
the bus line's fetched bytes, the card line's pieces compared and fetched,
the landing line's merging time, and the probe's `traffic by memory type`
lines. Then `VICTORY_MEM_TYPES=2`. In a diagnostics build,
`VICTORY_AB=20,VICTORY_MEM_TYPES` with `VICTORY_MEM_TYPES=1` gives the A/B in
one run. Look at the picture where the title shows exposure, reflections and
anything read back.
