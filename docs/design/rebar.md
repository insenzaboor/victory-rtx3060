# Resizable BAR

Status: built, off by default, not yet run in the game. Today the test PC (RTX
3060 12 GB, PCIe 4.0 x16, Ryzen 9 5900X, 32 GB) has Resizable BAR **off**:
`nvidia-smi -q -d MEMORY` shows BAR1 at 256 MiB. Every path below falls back
by itself while that is so. After the BIOS change (Above 4G Decoding and
Re-Size BAR on), BAR1 should read 12-16 GB. Run the set in
[After the reboot](#after-the-reboot) then.

## Why it matters here

The layer keeps two copies of the title memory the card reads: a CPU side in
the PC's memory and a card side in VRAM. Every refresh copies the title's
bytes into the CPU side. Each submission then sends what changed up to the card
side. `send::take` copies the bytes again into the submission's own upload
memory, and `Host::card_before` records the copy commands. The card side is
hashed too, so that shader writes can be found later. In
`av-exact/docs/design/gpu-feed.md` (run q15), the submitting thread spends 16.2
ms a frame on "copies in the card's memory", on top of 19.4 ms of refreshes. Of
a captured frame's 30 ms on the card, the copies took 5.4 ms (342 copies,
`host/send.rs`).

With Resizable BAR on, the CPU can map all of VRAM. Direct3D 12 calls such
memory a GPU upload heap (`D3D12_HEAP_TYPE_GPU_UPLOAD`; also custom heaps with
`MEMORY_POOL_L1` and a CPU page property). A refresh can then write the title's
bytes straight into the card side. No staging copy, no copy command and no
barrier are needed. This is the closest a PC gets to the console's unified
memory.

## Catalogue: what in this tree uses or benefits from the BAR

All BAR detection goes through one query: `Host::mapped_card_memory`
(`host.rs`). It calls `CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16)` and
reads `GPUUploadHeapSupported`. The result is cached and logged once as `card
memory the CPU maps supported=…`. `Host::mapped_card_buffer(size, written)`
makes a committed buffer in `D3D12_HEAP_TYPE_GPU_UPLOAD`, in the common state,
with UAV if `written`, and maps it. It returns `None` when the query says no or
creation fails, and each caller then falls back.

| Switch / path | Where | What it does | Measured or expected effect | BAR detection, fallback |
|---|---|---|---|---|
| `VICTORY_SEND_BAR=1` | `host/send.rs` `on_card`, `memory` | Puts the memory that each submission's sends come from in a GPU upload heap instead of an upload heap. This is the "upload ring" of `VICTORY_SEND_OWN`: pooled buffers in doubling sizes, at most 256 MiB kept. The card's copies of the sends then cross no bus. | In a captured frame the copies went from 5.4 ms to 0.4 ms on the card. Filling the ring through the bus cost the submitting thread 8-9 ms a frame instead of 3 (73-93 MB, card-3 against card-1), so it was a loss while the card waits on that thread. Off by default. **Now on by default under `VICTORY_REBAR_DIRECT=1`** (little is left to send there); `=0` turns it off. | `mapped_card_buffer`; falls back to `upload_buffer` per buffer. |
| `VICTORY_WINDOWS_BAR_MB=<MiB>` | `shadow.rs` `window_mapped_most`, `window_mapped_for`, `loose` | Gives windows of title memory outside buffers one buffer in a GPU upload heap, up to that many MiB. Refreshes write the title's bytes there; there is no CPU side, no send and no change list. These windows are mostly the title's allocator's vertices, indices and constants. | In a captured frame the lists took 26 ms instead of 29 and the frame 32 instead of 36. Filling cost the CPU what it did before. A window a shader writes would be snapshotted and compared by reading the mapping through the bus. That is right but slow, and no shader is declared to write one so far. | `mapped_card_buffer`, made only while 80% of the budget is free. Falls back to the two-sided or PC-memory window. Checked before the two-sided path, so it wins where both are set. |
| `VICTORY_WC_BAR=1` | `shadow.rs` `wc_bar`, `wc_mapped_for`, `lookup` | Gives title buffers that lie wholly in write-combined title memory (console protection 0x400, `title_memory_write_combined`) one copy in a GPU upload heap. Refreshes write through. What shaders write stays on the card: no hashes, no compare, no write-back. | Saves the CPU side and all sends of those buffers. It takes the risks of `VICTORY_WC_NO_BACK`: on the RTX 4070 SUPER, exposure-like results the title reads back came back stale and cutscenes went near black. A page the title writes takes back what shaders wrote in it. Off: an experiment. | `mapped_card_buffer`. Counted in the card-copy limit (`card_limits`), made only while 80% of the budget is free. Falls back to the two-sided copy. |
| **`VICTORY_REBAR_DIRECT=1`** (new) | `rebar.rs`; `shadow.rs` `card_side`, `Shadow::title_changed_runs`, `card_rehash`, `Shadow::card_in_air`; `host.rs` `card_before` | Makes the card sides of every two-sided copy in a GPU upload heap: big title buffers, windows on the card, memory read by address. Refreshes write the bytes they took straight into the card side. See [the design](#the-design-victory_rebar_direct1). | Removes most of `card_before`'s gathering, taking and copying, and the card's copies. Refreshes write their bytes a second time, into VRAM. See [Expected effect](#expected-effect). | `rebar::direct` = asked for, and `mapped_card_memory`. Logs the reason when it falls back. The budget is checked per side, and a side that does not fit is device-local as before. |
| `VICTORY_REBAR_WRITE=0` (new) | `rebar.rs` `write_through` | With direct card sides, fills them by sends as before. `VICTORY_AB` can flip it while the title runs (diagnostics builds). | Isolates the write-through from the heap placement. | Has no effect without direct sides. |
| `VICTORY_REBAR_DIRECT_MB=<MiB>` (new) | `rebar.rs` `most` | Caps the bytes of direct card sides. | The default is the smaller of 3/4 of the card's budget and the BAR less 512 MiB. The card-copy limits (`VICTORY_CARD_BUFFERS_MB`, `VICTORY_CARD_WINDOWS_MB`, `VICTORY_MEMORY_CARD_MB`) bind first. | Not a detection. |
| Start-up line `resizable BAR: …` (new) | `rebar::log_start`, called from `host::create` | Reports the BAR size, the card's memory, `GPUUploadHeapSupported`, the D3D12 runtime and its SDK version, and the state of the switches above. | Lets the reboot be confirmed from the log. | The BAR size is the largest memory range Windows allocated to the card's PCI device, read with cfgmgr32 (Device Manager's "Large Memory Range"). It is vendor-neutral, matched on the DXGI vendor, device and subsystem IDs. |
| Replay of captures | `replay/gpu.rs` `seen`, `replay/play.rs` `make_resources` | `victory replay` recreates a captured title's heaps. A GPU upload heap (type 5) is treated as write-combined and recreated as DEFAULT or as CUSTOM L0 write-combine. `VICTORY_REPLAY_VENDOR` turns CUSTOM L1 into DEFAULT. Copies go to CUSTOM L0 write-combine when VRAM is short. | Diagnostics only; not the game path. | None: it replays what was recorded. |
| `awake.rs` test | `host/awake.rs` `mapped_card_memory_is_written_by_the_cpu_and_read_by_the_card` | Writes 4 KiB into a GPU upload buffer and has the card copy it back. | Proves the heap works where it exists, and skips where it does not. | `mapped_card_buffer` returns `None`, and the test returns. |

These are related but do not use the BAR:

- `VICTORY_CARD_BUFFERS` (on), `VICTORY_CARD_WINDOWS_MB` and `VICTORY_MEMORY_CARD_MB` make the device-local card sides that `VICTORY_REBAR_DIRECT` turns into mapped ones.
- `Host::shared_buffer` is CUSTOM, write-back, L0: PC memory. It holds the CPU sides and the copies the card reads over the bus.
- `VICTORY_INPLACE` and `VICTORY_PORT_CONSTANTS` open title memory itself as a heap. That is the other unified path, where the card reads PC memory over the bus.
- `VICTORY_WC_NO_BACK` leaves shader writes to WC memory on the card.

### Agility SDK

GPU upload heaps need a runtime that knows `D3D12_HEAP_TYPE_GPU_UPLOAD` and
`OPTIONS16`. As far as I recall Microsoft's release notes, they left preview in
Agility SDK 1.613. That version is not checked in this tree. They also need a
driver and Windows that offer them. The OPTIONS16 query is the authority, and
the start-up line prints it.

How the runtime is chosen:

- `victory.exe` exports `D3D12SDKVersion` (default 614) and
  `D3D12SDKPath = ".\D3D12\"`; see `apps/victory/src/main.rs` and `build.rs`.
- `match_d3d12_core` asks for the version of `D3D12\D3D12Core.dll` beside the
  exe when it is there. `victory play` and `scripts/get-d3d12.ps1` fetch 1.614.1
  from nuget.org. Without that folder, it asks for Windows' own runtime, capped
  at 614. Windows 11 25H2's own runtime is 616.
- This PC runs Windows Server 2025 (build 26100, `D3D12Core.dll`
  10.0.26100.33158). The start-up line now prints the loaded runtime's
  `D3D12SDKVersion` as `SDK 1.6xx`. If it reads 1.613 or later, the runtime is
  not what holds GPU upload heaps back.

The tree queries `GPUUploadHeapSupported` in two places: `Host::mapped_card_memory`
for the paths, and `rebar::upload_heaps` for the start-up line. That line is
written before the host exists, so it cannot use the first.

## The design: `VICTORY_REBAR_DIRECT=1`

### What changes

1. **Card sides in mapped VRAM.** `shadow::card_side` makes the side shaders
   see with `rebar::side`: `mapped_card_buffer(size, true)` within the
   direct-side budget. Otherwise it is device-local, as before. This covers
   all three kinds of two-sided copy: `card_room_for` (title buffers),
   `window_room_for` (windows) and `by_address`. `Card::direct.at` holds the
   mapping (0 for none).
2. **Refreshes write through.** `Shadow::copy`, `take` and `take_landed` are
   the refreshes, which take what the title's CPU wrote. They call
   `title_changed_runs` where they called `card_changed_runs`. With a direct
   side, the runs just written into the CPU side are copied from it into the
   card side through the mapping: `copy_nonoverlapping`, front to back,
   followed by an `sfence`. They are not put on the dirty list, so
   `card_before` neither takes nor copies them.
3. **The CPU side stays the reference.** Sends of what changed, the compare of
   dwords (`dword_runs`), the landing echo check, `card_merge` and
   `card_merge_relay` all read the CPU side, which is cached PC memory.
   **Nothing ever reads the mapping.**
4. **Hashes.** The card keeps a 128-bit hash of each 64 KiB piece of a copy
   that shaders write, to find what they wrote. A piece written directly would
   look changed at the next compare. So the runs are noted
   (`Direct::rehash`, `REHASH`), and `card_before` hashes them again in its
   sync list, with no copy (`card_rehash`). A side with no sends that is only
   hashed is in the common state, which a buffer is promoted out of for the
   read.
5. **The sends' ring in VRAM.** `VICTORY_SEND_BAR` defaults on under direct
   sides.

### Correctness

- **The ordering of title CPU writes.** A direct write lands now, not at the
  submission's place in the queue, so submissions already in the air may read
  it. That is what the console does: the card reads what the CPU wrote at the
  moment it reads it, and the title does not write what the card still reads.
  `VICTORY_WC_BAR` and `VICTORY_WINDOWS_BAR_MB` rest on the same assumption.
- **What our CPU does in a submission's stead keeps its place.**
  `send_copied` (the title's buffer copies done on the CPU) uses
  `copy_with(.., false)`. So do merges under flights' writes
  (`merge_page_under_writes`), `resend` and `card_merge`. All of these still
  send, so the card sees them in queue order. That is the ordering problem
  that `host/send.rs` was built for.
- **Sends in the air.** A send taken for submission K carries the bytes it had
  then. If a refresh for K+1 wrote newer bytes straight into the card side
  before K's copy ran, the card would put the older bytes back over them. So
  `card_before` notes each direct copy's sent ranges with the fence value
  signalled behind K (`Shadow::card_in_air(*submitted + 1, ..)`). A refresh
  sends the part of its runs that such a send still holds
  (`rebar::split_runs`), behind it, until the fence reaches that value. The
  frame line counts these bytes as "sent instead".
- **Merges with the relay.** `card_merge_relay` takes the bytes where a fetched
  piece differs from the CPU side for shader writes. A fetch that ran before a
  direct write saw the older bytes on the card, while the CPU side already
  holds the newer ones. So direct runs are noted in `Card::sent` under the
  number of the next send (`queue_order() + 1`). Merges of fetches sent before
  that number skip them, as they skip bytes sent after them.
- **Refused combinations.** The path is refused with flights in the air
  without the relay (`VICTORY_LATE_WAIT` with `VICTORY_RELAY=0`), because
  `card_merge` has no notes of which bytes the card had. It is also refused
  with `VICTORY_UPCOPY_CHECK`, which compares the card sides with what was
  sent.
- **Shader-written ranges.** Pending ranges are never refreshed (`update`
  skips them), so no direct write races a shader of a flight.
- **Kept landings** (`VICTORY_LAND_DEFERRED`). A kept piece's ranges stay
  pending until it lands. As a backstop, a direct write also cuts its runs
  around the kept pieces of its copy (`landdefer::kept_runs`) and sends
  those parts instead. A refresh of another copy over a kept piece waits for
  it to land first (`kept_read`). See `landing-deferred.md`, "On this base".

### With `VICTORY_CARD_NO_CPU_SIDE`

`VICTORY_CARD_NO_CPU_SIDE=1` (`docs/design/card-no-cpu-side.md`) makes copies
on the card without a CPU side, and this design takes the CPU side as its
reference. The two switches still work together, with no start-up choice
between them. The rule:

- **A copy without a CPU side writes from title memory.** Such a copy has no
  reference to keep: nothing compares against a CPU side it does not have
  (`dword_runs`, the landing echo, `card_merge`, `card_merge_relay` and
  `land_card` all skip a sideless copy). So when its card side is direct, a
  refresh (`copy_with(.., true)`) reads its runs from title memory straight
  into the mapping (`shadow::title_run`, the same read a send of that copy
  makes). Otherwise, without the switch, it would note them to be sent from
  title memory. The rest of the direct rules apply unchanged:
  - what a send in the air holds is sent again (`split_runs`);
  - `copy_with(.., false)` (the title's buffer copies done on the CPU) still
    sends, in queue order;
  - runs are noted for the relay.

  Such a copy has no hashes, so it has nothing to rehash.
- **A copy that gets a CPU side follows the CPU-side rules from then on.**
  Its CPU side is made at its first declared shader write, or when the
  structure builder stores in it (`card_side_now`). The side is filled from
  title memory and the whole copy is sent up. From then on refreshes write the
  CPU side, and copy from it into the mapping, as for any copy. In
  `card_before` the CPU sides are made *before* the sends are noted as in the
  air (`card_in_air`). So that whole-copy send is in the air too, and no
  refresh writes under it until the card has run it.
- **Unchanged.** Copies by address (`by_address`) keep their CPU side under
  both switches. Windows on page tiles (`VICTORY_PAGE_TILES`) are never direct:
  their sends are cut by the tiles' hashes.

Both refusals still apply. `VICTORY_UPCOPY_CHECK` turns both switches down.

### Caveats followed

- **Sequential, write-combined, never read back.** GPU upload heaps are
  write-combined for the CPU. The only CPU access is `memcpy` from cached PC
  memory into the mapping, in ascending runs, then `sfence`
  (`rebar::written`). No code path reads `Direct::at`. `card_held`,
  `card_merge` and the like read `Shadow::data`, which is the CPU side.
- **VRAM budget.** A direct side replaces a device-local one byte for byte, in
  the same VRAM. It counts in the same limits: `card_limits` (on cards with a
  budget of 12 GiB or less, 18% of the budget, at most 2048 MiB), the window
  limit (9%, at most 1 GiB), `VICTORY_MEMORY_CARD_MB`, and the 80% / 97% budget
  lines. It also counts against `VICTORY_REBAR_DIRECT_MB`, which defaults to
  the smaller of 3/4 of the budget and the BAR less 512 MiB. No PC memory is
  added; the CPU side was there already. BAR1 use (`nvidia-smi`) grows by the
  direct bytes plus the sends' ring (at most 256 MiB kept).

### Expected effect

These are estimates, not measurements.

- **Submitting thread.** `card_before`'s 16.2 ms a frame (q15) shrinks to what
  is still sent (merges, the title's buffer copies) plus recording the rehash
  passes. `send::take`'s 2-3 ms and the 342 copy commands go. I expect 8-14 ms
  a frame off the lane.
- **Refreshes.** These cost more: the refreshed bytes are written once more,
  into VRAM over PCIe 4.0 x16. Write-combined writes reach perhaps 10-20 GB/s,
  so 80-90 MB a frame costs 4-9 ms of CPU time. That is spread over the
  `victory-wide-*` threads for refreshes over 1 MiB, of which the lane does
  about a third (gpu-feed.md §2).
- **Card.** Of the 5.4 ms of copies in a captured frame, most go. The rehash
  passes stay.
- **Net.** I expect 5-10 ms a frame on the lane. It could come out worse if
  writes through the BAR are slower than expected. `VICTORY_REBAR_WRITE`
  measures exactly that in one run.

### Tests

- `rebar::tests`: the BAR from memory ranges, the verdicts, instance-ID
  matching, refusals, the budget, and `split_runs`. The last has fixed cases
  and a randomized check that every byte ends on exactly one side, the send
  side exactly where a send holds it. `the_bar_of_this_machines_card` prints
  what the start-up line would say on the machine it runs on.
- `shadow::direct_tests` uses plain memory for title memory and both sides. It
  checks that:
  - a refresh writes straight into the card side and sends nothing;
  - only changed dwords are written (`take`);
  - what a send in the air holds is sent again, and the rest is written;
  - `copy_with(.., false)` (the title's buffer copies) sends and never writes
    the card side;
  - a hashed copy notes its direct runs for rehashing;
  - a copy without a CPU side (`VICTORY_CARD_NO_CPU_SIDE`) is written from
    title memory, and what a send in the air holds and the title's buffer
    copies are still sent;
  - once that copy is given its CPU side, it is written from that side;
  - a refresh over a kept piece of the same copy (`VICTORY_LAND_DEFERRED`)
    sends those bytes and leaves the shaders' bytes on the card. Once the
    piece has landed, the same refresh writes straight in again.

## After the reboot

First confirm that the change took:

1. `nvidia-smi -q -d MEMORY`: **BAR1 Memory Usage → Total** should be about
   16384 MiB, not 256.
2. Start the game once with nothing new set and find the start-up line. It
   should read `resizable BAR: ON (the window holds all of the card's
   memory); BAR 16384 MiB … GPU upload heaps (D3D12
   OPTIONS16.GPUUploadHeapSupported): yes; … (SDK 1.61x)`. If it says `OFF` or
   `no`, look at the BIOS (Above 4G Decoding, Re-Size BAR, CSM off) and the
   driver before anything else.

Then run the A/B set below in order. Keep q15's settings otherwise
(`VICTORY_INPLACE=0`, `VICTORY_RELAY=2`, the async lane,
`VICTORY_JOIN_PARTS=8`, `VICTORY_CARD_STEPS=2`, `VICTORY_PORT_GUARD=1`). Walk
the same route each time, at least 5 minutes from 60 s after the first
frame-rate line. Steps 3 and 6 need a diagnostics build for `VICTORY_AB`.

| # | Run | Set | Compare with | Read |
|---|---|---|---|---|
| 1 | baseline | (nothing new) | | Frame median; "copies in the card's memory" in the preparing line; "bytes of submissions' own sent up per frame"; the card's idle time. |
| 2 | direct | `VICTORY_REBAR_DIRECT=1` | 1 | The same, plus the `resizable BAR per frame` line. Check that "MB written straight" is about what run 1 sent up, and that "sent instead" stays small. |
| 3 | write-through A/B in one run | `VICTORY_REBAR_DIRECT=1 VICTORY_AB=20,VICTORY_REBAR_WRITE` | its own phases | The per-phase frame times. Off is mapped sides filled by sends; on is written through. This settles whether writing through the BAR beats sending. |
| 4 | the sends' ring in PC memory | `VICTORY_REBAR_DIRECT=1 VICTORY_SEND_BAR=0` | 2 | Whether the ring in VRAM pays now that little is sent. |
| 5 | one-sided windows | `VICTORY_REBAR_DIRECT=1 VICTORY_WINDOWS_BAR_MB=1024` | 2 | Windows lose their CPU sides; frame and refresh times. |
| 6 | old send path on BAR alone | `VICTORY_SEND_BAR=1` (without direct) | 1 | Run card-3's question again with the BAR on, for the record. |
| 7 | WC buffers one-sided (risky) | `VICTORY_REBAR_DIRECT=1 VICTORY_WC_BAR=1` | 2 | Frame times, and **look at the cutscenes**: stale exposure shows as near-black scenes. Stop if they appear. |

If run 2 is not slower than run 1, keep `VICTORY_REBAR_DIRECT=1` for the runs
of `gpu-feed.md`'s switches. It takes work off the same submitting thread.

### What to look for in the log

- `resizable BAR: …`: the start-up line described above.
- `card memory the CPU maps supported=true`: from `Host::mapped_card_memory`,
  at the first use.
- `resizable BAR: VICTORY_REBAR_DIRECT in force: …` with `budget_mb` and
  `write_through`. If it is refused, the line is a warning instead:
  `asked for but not in force, falling back: <why>`.
- `a buffer's host copy is in the card's memory … direct=true`, once for each
  big title buffer.
- Every frame line period: `resizable BAR per frame (VICTORY_REBAR_DIRECT): X
  MB written straight into card sides in N runs; Y MB sent instead …; Z MB for
  the card to hash again; W MB of card sides the CPU maps`. Y should stay near
  0. W should reach about the card-copy limit after the world loads.
- `bytes of submissions' own sent up per frame (VICTORY_SEND_OWN)` should drop
  sharply from run 1 to run 2.
- `no buffer in card memory the CPU maps` warnings mean creation failed.
  Usually that is the budget. Those sides fall back to device-local memory.
- `no card copy for a title buffer of …` would be unchanged by this switch.
  If it appears more, the VRAM limits are what to look at, not the BAR.
