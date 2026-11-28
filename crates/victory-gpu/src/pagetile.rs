// This file contains code ported from XCL (https://github.com/xcl-dev/xcl),
// crates/xcl/src/hle/d3d12x/sparse.rs as of commit 54225f58 on its
// nvidia-dev branch, a descendant of d1be8103 ("Docs: relicense XCL to
// GPL-3.0-or-later", the cherry-pick of 06f90c198 there; LICENSE at
// 54225f58 is the GPL version 3 text and Cargo.toml says
// GPL-3.0-or-later). Ported: the 64-byte chunk hash (`hash_words`,
// `read_chunk_words`, `chunk_hash`, after afaf413f by raylitebull), the
// joining of runs (`push_run`), the scan for chunks that differ from what a
// tile was last sent (`changed_chunks`, here `send_chunks`, which hashes the
// bytes as they are copied, not as they are in title memory), and the lock
// a submit takes first (`XCL_SUBMIT_LOCK_FIRST`, 3c1a475a by theaustinayers:
// `lock_first`, `lock_in_turn`). The model of one tile of the card's memory
// per page, which views follow, is XCL's GPU-view tiles (`State::mirrors`,
// `retarget`, `remap_mirrors`) and XCL_SPARSE_LAZY (d24b4250 by Prime1997)
// put on our sections. XCL is copyright its contributors and licensed under
// the GNU General Public License, version 3 or (at your option) any later
// version; the file itself carries no other notice. Ported to VIctory on
// 2026-11-28. See docs/THIRD_PARTY.md and docs/design/page-tiles.md.

//! Page tiles (`VICTORY_PAGE_TILES=1`, off by default): stage 1 of
//! `docs/design/page-tiles.md`.
//!
//! A window of title memory outside buffers (`crate::shadow`'s loose
//! copies) that lies in views of the title's physical pages is not a buffer
//! of its own in the PC's memory, refreshed from title memory at each
//! address it is seen at. It is a reserved buffer whose 64 KiB tiles are
//! mapped onto one tile of the card's memory per physical page (a page of a
//! section of `xmem`, named by the section's handle and the page's offset in
//! it): every window that shows a page, at any address, shows the same tile.
//! A page the title has not mapped there is a tile mapped to nothing, which
//! reads zeros (tiled resources tier 2).
//!
//! - The CPU's writes reach a tile as they reached a copy in the card's
//!   memory without a CPU side (`VICTORY_CARD_NO_CPU_SIDE`): a refresh notes
//!   what the write watch and the guards say was written, and the
//!   submission's sends take it. For a tiled window the bytes are read from
//!   the page itself (our own view of its whole section, never the title's
//!   address, which may show another page by then), 64 bytes at a time, and
//!   only the chunks whose bytes differ from what that tile was last sent go
//!   up ([`filter`]). A page shown in two windows goes up once; a window made
//!   again over pages whose tiles hold them sends nothing.
//! - The GPU's writes: none. A window is sent up only while no shader is
//!   declared to write it. When one is (`Shadow::card_side_now`), the window
//!   leaves the shared tiles first ([`privatize`]): it is mapped onto tiles
//!   of its own, gets its CPU side, and from then on is the copy in the
//!   card's memory it would have been, landing included.
//! - When the title maps another page under a window, the window's tile
//!   there is mapped onto that page's tile before the next submission's
//!   lists ([`remapped`], [`before_sends`]). A window remapped [`CHURN`]
//!   times leaves the shared tiles, as above.
//!
//! What it needs: copies in the card's memory (`VICTORY_CARD_BUFFERS`, on by
//! default), copies without a CPU side (`VICTORY_CARD_NO_CPU_SIDE=1`), and a
//! card with tiled resources tier 2. Without any of them it is off, said
//! once. The card memory it takes is capped (`VICTORY_PAGE_TILES_MB`, 1024)
//! and taken only while a fifth of the card's budget is free; a window that
//! finds none is made as before.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use crate::shadow::Shadow;

/// The card's tile, and the console's page.
pub(crate) const TILE: usize = 64 << 10;
/// Bytes hashed together (XCL's `CHUNK`).
const CHUNK: usize = 64;
/// Chunks of a tile.
const CHUNKS: usize = TILE / CHUNK;
/// Tiles of one heap of the pool (64 MiB).
const HEAP_TILES: u32 = 1024;
/// A tile let go is not given to another page before this (XCL's `COOL`):
/// work queued before its last window went may still read it.
const COOL: Duration = Duration::from_secs(2);
/// Times a window's tiles are mapped anew before it leaves the shared
/// tiles: each time is an `UpdateTileMappings` of its own (0.15 to 0.5 ms on
/// NVIDIA in XCL's measurements).
const CHURN: u32 = 8;
/// The largest window given tiles (bytes); larger ones are made as before.
const MOST_WINDOW: usize = 16 << 20;

/// A page: the handle of its section and the byte offset of its 64 KiB in it.
pub(crate) type Key = (usize, u64);

/// A tile of the pool: its heap and its place in that heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct TileId {
    heap: u32,
    index: u32,
}

// ---------------------------------------------------------------------------
// The switches.

/// `VICTORY_PAGE_TILES=1` was given (whether or not [`on`] can be).
pub(crate) fn asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_PAGE_TILES").is_ok_and(|v| v.trim() == "1"))
}

/// Whether windows over views get page tiles: [`asked`], and what it needs
/// (see the module's notes). Read once, said once.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if !asked() {
            return false;
        }
        let why = refused();
        match why {
            Some(why) => tracing::warn!("VICTORY_PAGE_TILES=1 is turned down: {why}; windows over the title's pages are copied as before"),
            None => tracing::info!(
                cap_mb = cap() >> 20,
                lock_first = lock_first_on(),
                "VICTORY_PAGE_TILES=1: windows over the title's physical pages are reserved buffers on one tile of the card's memory per page; \
                 only the 64-byte chunks that differ from what a tile holds go up"
            ),
        }
        why.is_none()
    })
}

/// Why [`on`] cannot be, if it cannot.
fn refused() -> Option<&'static str> {
    if !crate::shadow::cards() {
        return Some("VICTORY_CARD_BUFFERS=0 has no copies in the card's memory");
    }
    if !crate::shadow::card_no_cpu_side() {
        return Some("it needs VICTORY_CARD_NO_CPU_SIDE=1 (and that switch's own conditions)");
    }
    let Some(host) = crate::host::host() else {
        return Some("no host device");
    };
    if !host.card_ready() {
        return Some("the card's copy work could not be made");
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a struct of its own size.
    let asked = unsafe {
        host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32)
    };
    if asked.is_err() || options.TiledResourcesTier.0 < D3D12_TILED_RESOURCES_TIER_2.0 {
        return Some("the card's tiled resources are under tier 2 (a tile mapped to nothing must read zeros)");
    }
    None
}

/// The card memory page tiles may take, in bytes (`VICTORY_PAGE_TILES_MB`,
/// 1024 unless set).
fn cap() -> u64 {
    static CAP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| cap_of(std::env::var("VICTORY_PAGE_TILES_MB").ok().as_deref()))
}

fn cap_of(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1024) << 20
}

/// `VICTORY_SUBMIT_LOCK_FIRST=1` (off unless set; XCL's `XCL_SUBMIT_LOCK_FIRST`):
/// the submitting thread takes the page tiles' lock ahead of the threads that
/// make, let go of and map windows ([`lock_for_submit`], [`lock_others`]).
fn lock_first_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_SUBMIT_LOCK_FIRST").is_ok_and(|v| v.trim() == "1"))
}

// ---------------------------------------------------------------------------
// The chunk hash (XCL).

const K0: u64 = 0x9E37_79B9_7F4A_7C15;
const K1: u64 = 0xBF58_476D_1CE4_E5B9;
const K2: u64 = 0x94D0_49BB_1331_11EB;
const K3: u64 = 0x243F_6A88_85A3_08D3;

/// 4-way parallel hash over 8 `u64` words (64 bytes): breaks the serial
/// multiply latency chain. (XCL)
#[inline(always)]
const fn hash_words(w: [u64; 8]) -> u64 {
    let a = (w[0] ^ K3).wrapping_mul(K0) ^ w[4].wrapping_mul(K1);
    let b = (w[1] ^ K0).wrapping_mul(K1) ^ w[5].wrapping_mul(K2);
    let c = (w[2] ^ K1).wrapping_mul(K2) ^ w[6].wrapping_mul(K3);
    let d = (w[3] ^ K2).wrapping_mul(K3) ^ w[7].wrapping_mul(K0);
    let h = a.rotate_left(27).wrapping_add(b.rotate_left(13)) ^ c.rotate_left(41).wrapping_add(d.rotate_left(53));
    h.wrapping_mul(K0) ^ (h >> 32)
}

/// The eight words of a chunk. (XCL)
#[inline(always)]
fn read_chunk_words(c: &[u8]) -> [u64; 8] {
    debug_assert_eq!(c.len(), CHUNK);
    std::array::from_fn(|k| u64::from_le_bytes(c[k * 8..k * 8 + 8].try_into().unwrap_or([0; 8])))
}

/// The hash of a chunk, never 0: 0 in a tile's hashes means "not known"
/// (a tile of the pool holds what its last page left there, not zeros, so
/// XCL's "None: all zero" has no use here).
#[inline(always)]
fn chunk_hash(c: &[u8]) -> u64 {
    hash_words(read_chunk_words(c)) | 1
}

/// Appends `[at, at + len)` to `out`, joined to the last run if it touches.
/// (XCL)
#[inline(always)]
fn push_run(out: &mut Vec<(usize, usize)>, at: usize, len: usize) {
    match out.last_mut() {
        Some(last) if last.0 + last.1 == at => last.1 += len,
        _ => out.push((at, len)),
    }
}

/// Of the bytes `piece`, which are chunks `first..` of a tile as just copied
/// (whole chunks), the runs whose hash differs from `sent` (offsets in the
/// piece, joined), with `sent` set to them. XCL's `changed_chunks`, on the
/// bytes that go up rather than on title memory, so a tile's hashes are
/// always those of what it holds.
fn send_chunks(piece: &[u8], first: usize, sent: &mut [u64; CHUNKS], out: &mut Vec<(usize, usize)>) {
    for (k, c) in piece.chunks_exact(CHUNK).enumerate() {
        let h = chunk_hash(c);
        let slot = &mut sent[first + k];
        if *slot == h {
            continue;
        }
        *slot = h;
        push_run(out, k * CHUNK, CHUNK);
    }
}

// ---------------------------------------------------------------------------
// The submit's lock first (XCL).

/// Submits waiting for [`STATE`]'s lock.
static SUBMITS_WAITING: AtomicUsize = AtomicUsize::new(0);
/// What another thread waits for them at most (XCL's `GIVE_WAY_US`).
const GIVE_WAY_US: u128 = 2000;

/// `m` for a submit: the others let it in first ([`lock_in_turn`]). (XCL)
fn lock_first<'a, T>(m: &'a Mutex<T>, waiting: &AtomicUsize) -> MutexGuard<'a, T> {
    waiting.fetch_add(1, Ordering::AcqRel);
    let g = m.lock();
    waiting.fetch_sub(1, Ordering::AcqRel);
    g.unwrap_or_else(|e| e.into_inner())
}

/// `m` once no submit waits for it (or [`GIVE_WAY_US`] have gone by). (XCL)
fn lock_in_turn<'a, T>(m: &'a Mutex<T>, waiting: &AtomicUsize) -> MutexGuard<'a, T> {
    if waiting.load(Ordering::Acquire) > 0 {
        let t0 = Instant::now();
        while waiting.load(Ordering::Acquire) > 0 && t0.elapsed().as_micros() < GIVE_WAY_US {
            std::thread::yield_now();
        }
    }
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_for_submit() -> MutexGuard<'static, Option<State>> {
    if lock_first_on() { lock_first(&STATE, &SUBMITS_WAITING) } else { STATE.lock().unwrap_or_else(|e| e.into_inner()) }
}

fn lock_others() -> MutexGuard<'static, Option<State>> {
    if lock_first_on() { lock_in_turn(&STATE, &SUBMITS_WAITING) } else { STATE.lock().unwrap_or_else(|e| e.into_inner()) }
}

// ---------------------------------------------------------------------------
// The tiles, without the card: what is tested on its own.

/// A tile in use.
struct Tile {
    /// The page it is of (`None`: a window's own, after [`privatize`], or of
    /// a section that went).
    key: Option<Key>,
    /// Window tiles mapped onto it.
    users: u32,
    /// The hashes of the chunks it was sent (0: not known), made at its
    /// first send.
    sent: Option<Box<[u64; CHUNKS]>>,
}

/// The pool's tiles and who uses them.
#[derive(Default)]
struct Table {
    tiles: HashMap<TileId, Tile>,
    by_key: HashMap<Key, TileId>,
    /// Tiles never used, or cooled.
    free: Vec<TileId>,
    /// Tiles let go, oldest first, with when.
    cooling: VecDeque<(TileId, Instant)>,
    /// Heaps made.
    heaps: u32,
}

impl Table {
    /// A tile for `key` (shared: the one the page has, if it has one) or of
    /// its own (`None`), one more user. `grow` makes a heap, if it may: the
    /// table then has [`HEAP_TILES`] more.
    fn acquire(&mut self, key: Option<Key>, now: Instant, grow: &mut dyn FnMut() -> bool) -> Option<TileId> {
        if let Some(key) = key
            && let Some(&id) = self.by_key.get(&key)
        {
            if let Some(tile) = self.tiles.get_mut(&id) {
                tile.users += 1;
                return Some(id);
            }
        }
        let id = self.fresh(now, grow)?;
        self.tiles.insert(id, Tile { key, users: 1, sent: None });
        if let Some(key) = key {
            self.by_key.insert(key, id);
        }
        Some(id)
    }

    /// A tile nobody uses.
    fn fresh(&mut self, now: Instant, grow: &mut dyn FnMut() -> bool) -> Option<TileId> {
        while self.cooling.front().is_some_and(|&(_, at)| now.saturating_duration_since(at) >= COOL) {
            let (id, _) = self.cooling.pop_front()?;
            self.free.push(id);
        }
        if let Some(id) = self.free.pop() {
            return Some(id);
        }
        if !grow() {
            return None;
        }
        let heap = self.heaps;
        self.heaps += 1;
        // (Handed out from the lowest: the last pushed is popped first.)
        self.free.extend((0..HEAP_TILES).rev().map(|index| TileId { heap, index }));
        self.free.pop()
    }

    /// One user fewer of `id`; with none it cools.
    fn release(&mut self, id: TileId, now: Instant) {
        let Some(tile) = self.tiles.get_mut(&id) else {
            return;
        };
        tile.users = tile.users.saturating_sub(1);
        if tile.users > 0 {
            return;
        }
        if let Some(tile) = self.tiles.remove(&id)
            && let Some(key) = tile.key
            && self.by_key.get(&key) == Some(&id)
        {
            self.by_key.remove(&key);
        }
        self.cooling.push_back((id, now));
    }

    /// The pages of `section` are no more: their tiles keep what they hold
    /// for the windows on them, but are no page's any more, and are sent
    /// nothing.
    fn forget_section(&mut self, section: usize) {
        let gone: Vec<Key> = self.by_key.keys().filter(|k| k.0 == section).copied().collect();
        for key in gone {
            if let Some(id) = self.by_key.remove(&key)
                && let Some(tile) = self.tiles.get_mut(&id)
            {
                tile.key = None;
                tile.sent = None;
            }
        }
    }

    /// Tiles in use, and window tiles mapped onto them.
    fn used(&self) -> (u64, u64) {
        (self.tiles.len() as u64, self.tiles.values().map(|t| u64::from(t.users)).sum())
    }
}

/// The `UpdateTileMappings` calls that map window tiles `changes` (window
/// tile, pool tile or nothing): for each heap its runs (first window tile,
/// first tile in the heap, tiles), and the runs mapped to nothing (first
/// window tile, tiles). Neighbours in the window that are neighbours in a
/// heap are one run.
#[allow(clippy::type_complexity)]
fn plan(changes: &[(u32, Option<TileId>)]) -> (Vec<(u32, Vec<(u32, u32, u32)>)>, Vec<(u32, u32)>) {
    let mut sorted: Vec<(u32, Option<TileId>)> = changes.to_vec();
    sorted.sort_unstable_by_key(|c| c.0);
    sorted.dedup_by_key(|c| c.0);
    let mut heaps: Vec<(u32, Vec<(u32, u32, u32)>)> = Vec::new();
    let mut null: Vec<(u32, u32)> = Vec::new();
    for (at, tile) in sorted {
        match tile {
            None => match null.last_mut() {
                Some(run) if run.0 + run.1 == at => run.1 += 1,
                _ => null.push((at, 1)),
            },
            Some(id) => {
                let i = match heaps.iter().position(|h| h.0 == id.heap) {
                    Some(i) => i,
                    None => {
                        heaps.push((id.heap, Vec::new()));
                        heaps.len() - 1
                    }
                };
                let runs = &mut heaps[i].1;
                match runs.last_mut() {
                    Some(run) if run.0 + run.2 == at && run.1 + run.2 == id.index => run.2 += 1,
                    _ => runs.push((at, id.index, 1)),
                }
            }
        }
    }
    heaps.sort_unstable_by_key(|h| h.0);
    (heaps, null)
}

/// The pages `[start, start + pages × 64 KiB)` show (`key_at` of each
/// page's address), if the window may have tiles: some page is a view, and
/// every one that is not is no memory of another kind (`plain` says it is).
fn keys_of(start: usize, pages: usize, keys: Vec<Option<Key>>, mut plain: impl FnMut(usize) -> bool) -> Option<Vec<Option<Key>>> {
    if keys.len() != pages || keys.iter().all(Option::is_none) {
        return None;
    }
    for (k, key) in keys.iter().enumerate() {
        if key.is_none() && plain(start + k * TILE) {
            return None;
        }
    }
    Some(keys)
}

// ---------------------------------------------------------------------------
// The state.

/// A window with tiles.
struct Window {
    start: usize,
    /// What each of its tiles is mapped onto on the card, as sent.
    tiles: Vec<Option<TileId>>,
    /// The page each tile is of (empty once [`Window::private`]).
    keys: Vec<Option<Key>>,
    buffer: ID3D12Resource,
    shadow: Weak<Shadow>,
    /// On tiles of its own ([`privatize`]): a copy in the card's memory as
    /// any other, sent from its CPU side or title memory, never filtered.
    private: bool,
    relinks: u32,
}

struct State {
    table: Table,
    heaps: Vec<ID3D12Heap>,
    windows: HashMap<u64, Window>,
    /// The windows by start.
    by_start: BTreeSet<(usize, u64)>,
    next: u64,
}

// SAFETY: D3D12 objects are free-threaded; the rest is plain data under the
// lock.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Windows alive with tiles: while 0, the runtime's mapping calls cost one
/// load here.
static WINDOWS: AtomicUsize = AtomicUsize::new(0);
/// Ranges whose pages the title mapped anew, for [`before_sends`].
static REMAPS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
static REMAPPING: AtomicBool = AtomicBool::new(false);

/// Since the start (or now): windows alive, made, made as before (no room,
/// no reserved buffer, not view memory only), let go; window bytes alive;
/// bytes asked to send, sent, the same as the tile held, of no page (nothing
/// mapped, or unreadable); heaps' bytes; `UpdateTileMappings` calls and
/// their microseconds; tiles mapped anew; windows on tiles of their own.
static STATS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
const S_ALIVE: usize = 0;
const S_MADE: usize = 1;
const S_REFUSED: usize = 2;
const S_GONE: usize = 3;
const S_BYTES: usize = 4;
const S_ASKED: usize = 5;
const S_SENT: usize = 6;
const S_SAME: usize = 7;
const S_NONE: usize = 8;
const S_HEAPS: usize = 9;
const S_CALLS: usize = 10;
const S_US: usize = 11;
const S_RELINKED: usize = 12;
const S_PRIVATE: usize = 13;
const S_NOT_VIEWS: usize = 14;

fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Ordering::Relaxed);
}

impl State {
    fn new() -> State {
        State { table: Table::default(), heaps: Vec::new(), windows: HashMap::new(), by_start: BTreeSet::new(), next: 1 }
    }

    /// A heap for the pool, if the cap and the card allow.
    fn grow(heaps: &mut Vec<ID3D12Heap>) -> bool {
        let bytes = u64::from(HEAP_TILES) * TILE as u64;
        if (heaps.len() as u64 + 1) * bytes > cap() {
            return false;
        }
        let Some(host) = crate::host::host() else {
            return false;
        };
        if let Some([budget, used, ..]) = host.video_memory()
            && used + bytes > budget / 10 * 8
        {
            return false;
        }
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: bytes,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut made: Option<ID3D12Heap> = None;
        // SAFETY: plain creation; the out pointer is ours.
        if let Err(e) = unsafe { host.device.CreateHeap::<ID3D12Heap>(&raw const desc, &raw mut made) } {
            tracing::warn!(error = %e, "page tiles: no heap for more tiles; windows are made as before");
            return false;
        }
        let Some(heap) = made else {
            return false;
        };
        heaps.push(heap);
        add(S_HEAPS, bytes);
        true
    }

    /// A tile for `key` (see [`Table::acquire`]), a heap made if need be.
    fn acquire(&mut self, key: Option<Key>, now: Instant) -> Option<TileId> {
        let heaps = &mut self.heaps;
        self.table.acquire(key, now, &mut || State::grow(heaps))
    }

    /// Maps window tiles `changes` of `buffer` on `queue`.
    fn map(&self, queue: &ID3D12CommandQueue, buffer: &ID3D12Resource, changes: &[(u32, Option<TileId>)]) {
        if changes.is_empty() {
            return;
        }
        let began = Instant::now();
        let (heaps, null) = plan(changes);
        let mut calls = 0;
        for (heap, runs) in &heaps {
            let Some(heap) = self.heaps.get(*heap as usize) else {
                continue;
            };
            let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
                runs.iter().map(|r| D3D12_TILED_RESOURCE_COORDINATE { X: r.0, Y: 0, Z: 0, Subresource: 0 }).collect();
            let sizes: Vec<D3D12_TILE_REGION_SIZE> = runs.iter().map(|r| D3D12_TILE_REGION_SIZE { NumTiles: r.2, ..Default::default() }).collect();
            let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; runs.len()];
            let starts: Vec<u32> = runs.iter().map(|r| r.1).collect();
            let counts: Vec<u32> = runs.iter().map(|r| r.2).collect();
            // SAFETY: a live reserved buffer and a live heap of the card's
            // memory (made by `grow`, never opened over title memory); as many
            // regions as ranges, each the same tiles, in arrays that live
            // through the call.
            unsafe {
                queue.UpdateTileMappings(
                    buffer,
                    runs.len() as u32,
                    Some(coords.as_ptr()),
                    Some(sizes.as_ptr()),
                    heap,
                    runs.len() as u32,
                    Some(flags.as_ptr()),
                    Some(starts.as_ptr()),
                    Some(counts.as_ptr()),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
            calls += 1;
        }
        if !null.is_empty() {
            let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
                null.iter().map(|r| D3D12_TILED_RESOURCE_COORDINATE { X: r.0, Y: 0, Z: 0, Subresource: 0 }).collect();
            let sizes: Vec<D3D12_TILE_REGION_SIZE> = null.iter().map(|r| D3D12_TILE_REGION_SIZE { NumTiles: r.1, ..Default::default() }).collect();
            let flags = vec![D3D12_TILE_RANGE_FLAG_NULL; null.len()];
            let starts = vec![0u32; null.len()];
            let counts: Vec<u32> = null.iter().map(|r| r.1).collect();
            // SAFETY: as above, with no heap: the tiles map to nothing.
            unsafe {
                queue.UpdateTileMappings(
                    buffer,
                    null.len() as u32,
                    Some(coords.as_ptr()),
                    Some(sizes.as_ptr()),
                    None::<&ID3D12Heap>,
                    null.len() as u32,
                    Some(flags.as_ptr()),
                    Some(starts.as_ptr()),
                    Some(counts.as_ptr()),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
            calls += 1;
        }
        add(S_CALLS, calls);
        add(S_US, began.elapsed().as_micros() as u64);
    }

    /// Window `id` leaves the shared tiles: onto tiles of its own, mapped
    /// on `queue`. False if there were none to be had (it stays shared).
    fn privatize(&mut self, id: u64, queue: &ID3D12CommandQueue) -> bool {
        let now = Instant::now();
        let Some(w) = self.windows.get(&id) else {
            return false;
        };
        if w.private {
            return true;
        }
        let olds: Vec<(u32, TileId)> = w.tiles.iter().enumerate().filter_map(|(i, t)| t.map(|t| (i as u32, t))).collect();
        let mut news: Vec<(u32, Option<TileId>)> = Vec::with_capacity(olds.len());
        for &(i, _) in &olds {
            match self.acquire(None, now) {
                Some(t) => news.push((i, Some(t))),
                None => {
                    for &(_, t) in &news {
                        if let Some(t) = t {
                            self.table.release(t, now);
                        }
                    }
                    return false;
                }
            }
        }
        let Some(w) = self.windows.get(&id) else {
            return false;
        };
        self.map(queue, &w.buffer.clone(), &news);
        for &(_, old) in &olds {
            self.table.release(old, now);
        }
        if let Some(w) = self.windows.get_mut(&id) {
            for &(i, t) in &news {
                w.tiles[i as usize] = t;
            }
            w.keys.clear();
            w.private = true;
        }
        add(S_PRIVATE, 1);
        true
    }
}

// ---------------------------------------------------------------------------
// What the rest of the crate calls.

/// A reserved buffer for the window `[start, start + len)` of title memory
/// outside buffers, on the tiles of the pages it shows, and its number; or
/// `None`: make the window as before (not on, not view memory, too big, no
/// room).
pub(crate) fn window(start: usize, len: usize) -> Option<(ID3D12Resource, u64)> {
    if !on() || len == 0 || !len.is_multiple_of(TILE) || !start.is_multiple_of(TILE) || len > MOST_WINDOW {
        return None;
    }
    let pages = len / TILE;
    // (One question to Windows per region, not per page: a query walks the
    // page tables to its region's end.)
    let mut region = (0usize, 0usize, false);
    let plain = |at: usize| {
        if !(region.0..region.1).contains(&at) {
            region = query(at);
        }
        region.2
    };
    let Some(keys) = keys_of(start, pages, crate::inplace::page_keys(start, pages), plain) else {
        add(S_NOT_VIEWS, 1);
        return None;
    };
    let host = crate::host::host()?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: len as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a reserved buffer; the out pointer is ours.
    if unsafe { host.device.CreateReservedResource(&raw const desc, D3D12_RESOURCE_STATE_COMMON, None, &raw mut made) }.is_err() {
        add(S_REFUSED, 1);
        return None;
    }
    let buffer = made?;
    let now = Instant::now();
    let mut g = lock_others();
    let s = g.get_or_insert_with(State::new);
    let mut tiles: Vec<Option<TileId>> = Vec::with_capacity(pages);
    for key in &keys {
        let tile = match key {
            Some(key) => match s.acquire(Some(*key), now) {
                Some(t) => Some(t),
                None => {
                    for t in tiles.iter().flatten() {
                        s.table.release(*t, now);
                    }
                    add(S_REFUSED, 1);
                    return None;
                }
            },
            None => None,
        };
        tiles.push(tile);
    }
    // (A reserved buffer begins mapped to nothing: only the pages go.)
    let changes: Vec<(u32, Option<TileId>)> = tiles.iter().enumerate().filter_map(|(i, t)| t.map(|t| (i as u32, Some(t)))).collect();
    s.map(host.queue(), &buffer, &changes);
    let id = s.next;
    s.next += 1;
    s.windows.insert(id, Window { start, tiles, keys, buffer: buffer.clone(), shadow: Weak::new(), private: false, relinks: 0 });
    s.by_start.insert((start, id));
    WINDOWS.fetch_add(1, Ordering::AcqRel);
    add(S_ALIVE, 1);
    add(S_MADE, 1);
    add(S_BYTES, len as u64);
    Some((buffer, id))
}

/// The region `at` lies in (start, end) and whether it is memory of another
/// kind for a page in no view: committed. (A reservation the runtime has not
/// mapped, or nothing, reads zeros.) A failed query counts as committed.
fn query(at: usize) -> (usize, usize, bool) {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a query of our own process into our struct.
    let got = unsafe { VirtualQuery(at as *const _, &raw mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
    if got == 0 {
        return (at, at + TILE, true);
    }
    let base = info.BaseAddress as usize;
    (base, base.saturating_add(info.RegionSize).max(at + 1), info.State == MEM_COMMIT)
}

/// Window `id` is the copy `shadow` (for the sends that a remap asks of it).
pub(crate) fn attach(id: u64, shadow: &Arc<Shadow>) {
    if let Some(w) = lock_others().as_mut().and_then(|s| s.windows.get_mut(&id)) {
        w.shadow = Arc::downgrade(shadow);
    }
}

/// Window `id` is gone (its copy was let go: nothing on the card reads
/// through it any more).
pub(crate) fn dropped(id: u64) {
    let now = Instant::now();
    let mut g = lock_others();
    let Some(s) = g.as_mut() else {
        return;
    };
    let Some(w) = s.windows.remove(&id) else {
        return;
    };
    s.by_start.remove(&(w.start, id));
    for t in w.tiles.iter().flatten() {
        s.table.release(*t, now);
    }
    WINDOWS.fetch_sub(1, Ordering::AcqRel);
    STATS[S_ALIVE].fetch_sub(1, Ordering::Relaxed);
    STATS[S_BYTES].fetch_sub((w.tiles.len() * TILE) as u64, Ordering::Relaxed);
    add(S_GONE, 1);
}

/// The title maps or unmaps pages in `[at, at + len)`: windows there follow
/// at the next submission ([`before_sends`]). Any thread; no lock of the
/// state's.
pub(crate) fn remapped(at: usize, len: usize) {
    if WINDOWS.load(Ordering::Acquire) == 0 || len == 0 {
        return;
    }
    REMAPS.lock().unwrap_or_else(|e| e.into_inner()).push((at, len));
    REMAPPING.store(true, Ordering::Release);
}

/// The section `section` goes (its handle may be given out again): its
/// pages are no page of ours any more. Before its whole view is unmapped
/// (no send reads it after this).
pub(crate) fn section_gone(section: usize) {
    // (With no window alive no tile is any page's: `Table::release`.)
    if WINDOWS.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut g = lock_others();
    let Some(s) = g.as_mut() else {
        return;
    };
    s.table.forget_section(section);
    for w in s.windows.values_mut() {
        for key in w.keys.iter_mut() {
            if key.is_some_and(|k| k.0 == section) {
                *key = None;
            }
        }
    }
}

/// At a submission, on the submitting thread, before its sends are taken and
/// ahead of its lists on `queue`: windows whose pages the title mapped anew
/// are mapped onto those pages' tiles, and what they show there goes up
/// (sent by the hashes: nothing, if the tile holds it).
pub(crate) fn before_sends(queue: &ID3D12CommandQueue) {
    if !REMAPPING.swap(false, Ordering::AcqRel) {
        return;
    }
    let ranges = std::mem::take(&mut *REMAPS.lock().unwrap_or_else(|e| e.into_inner()));
    let now = Instant::now();
    let mut resend: Vec<(Weak<Shadow>, Vec<(usize, usize)>)> = Vec::new();
    {
        let mut g = lock_for_submit();
        let Some(s) = g.as_mut() else {
            return;
        };
        let mut hit: BTreeSet<u64> = BTreeSet::new();
        for (at, len) in ranges {
            let end = at.saturating_add(len);
            let from = (at.saturating_sub(MOST_WINDOW), 0);
            for &(start, id) in s.by_start.range(from..(end, 0)) {
                if let Some(w) = s.windows.get(&id)
                    && start < end
                    && start + w.tiles.len() * TILE > at
                    && !w.private
                {
                    hit.insert(id);
                }
            }
        }
        for id in hit {
            let Some(w) = s.windows.get(&id) else {
                continue;
            };
            let (start, pages) = (w.start, w.tiles.len());
            let keys = crate::inplace::page_keys(start, pages);
            let changed: Vec<usize> = (0..pages).filter(|&i| keys[i] != w.keys[i]).collect();
            if changed.is_empty() {
                continue;
            }
            if w.relinks + 1 >= CHURN {
                s.privatize(id, queue);
                // (Its sends come from title memory from here on: all of it
                // again, by its address.)
                if let Some(w) = s.windows.get(&id) {
                    resend.push((w.shadow.clone(), vec![(0, pages * TILE)]));
                }
                continue;
            }
            let mut changes: Vec<(u32, Option<TileId>)> = Vec::with_capacity(changed.len());
            let mut olds: Vec<TileId> = Vec::new();
            let mut fail = false;
            for &i in &changed {
                let tile = match keys[i] {
                    Some(key) => match s.acquire(Some(key), now) {
                        Some(t) => Some(t),
                        None => {
                            fail = true;
                            None
                        }
                    },
                    None => None,
                };
                changes.push((i as u32, tile));
            }
            if fail {
                // No tile for a page: off the shared tiles, as for churn.
                for t in changes.iter().filter_map(|c| c.1) {
                    s.table.release(t, now);
                }
                s.privatize(id, queue);
                if let Some(w) = s.windows.get(&id) {
                    resend.push((w.shadow.clone(), vec![(0, pages * TILE)]));
                }
                continue;
            }
            let Some(w) = s.windows.get(&id) else {
                continue;
            };
            let buffer = w.buffer.clone();
            for &i in &changed {
                if let Some(t) = w.tiles[i] {
                    olds.push(t);
                }
            }
            s.map(queue, &buffer, &changes);
            for t in olds {
                s.table.release(t, now);
            }
            let Some(w) = s.windows.get_mut(&id) else {
                continue;
            };
            for &(i, t) in &changes {
                w.tiles[i as usize] = t;
                w.keys[i as usize] = keys[i as usize];
            }
            w.relinks += 1;
            add(S_RELINKED, changes.len() as u64);
            let runs: Vec<(usize, usize)> =
                changes.iter().filter(|c| c.1.is_some()).map(|c| (c.0 as usize * TILE, (c.0 as usize + 1) * TILE)).collect();
            if !runs.is_empty() {
                resend.push((w.shadow.clone(), runs));
            }
        }
    }
    for (shadow, runs) in resend {
        if let Some(shadow) = shadow.upgrade() {
            for (a, b) in runs {
                shadow.resend(a, b);
            }
        }
    }
}

/// Window `id` is about to be written by shaders (its CPU side is being
/// made, `Shadow::card_side_now`): it leaves the shared tiles first. On the
/// submitting thread, ahead of that submission's lists.
pub(crate) fn privatize(id: u64) {
    let Some(host) = crate::host::host() else {
        return;
    };
    let mut g = lock_for_submit();
    let Some(s) = g.as_mut() else {
        return;
    };
    if !s.privatize(id, host.queue()) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!("page tiles: no tiles of its own for a window shaders write: it stays on the shared tiles, and other windows see what it writes")
        });
    }
}

/// What a tiled window's sends become ([`filter`]): the bytes that go, at
/// `bytes[at - lo]` for window offset `at`, and the runs of them.
pub(crate) struct Filtered {
    pub(crate) lo: usize,
    pub(crate) bytes: Vec<u8>,
    pub(crate) ranges: Vec<(usize, usize)>,
}

impl Filtered {
    /// Where a send reads window offset `a` (`CardSource::Side`'s base).
    pub(crate) fn base(&self) -> usize {
        (self.bytes.as_ptr() as usize).wrapping_sub(self.lo)
    }
}

/// The sends `ranges` (window offsets `[a, b)`) of window `id`, read from
/// the pages themselves and cut to the 64-byte chunks whose bytes the tiles
/// do not hold yet. `None`: send them as they are (not a shared window).
/// On the submitting thread, when the submission's sends are taken.
pub(crate) fn filter(id: u64, ranges: &[(usize, usize)]) -> Option<Filtered> {
    let mut g = lock_for_submit();
    let s = g.as_mut()?;
    let w = s.windows.get(&id)?;
    if w.private {
        return None;
    }
    let len = w.tiles.len() * TILE;
    let lo = ranges.iter().map(|r| r.0).min()?.min(len) & !(CHUNK - 1);
    let hi = ranges.iter().map(|r| r.1).max()?.min(len).next_multiple_of(CHUNK);
    let mut out = Filtered { lo, bytes: vec![0; hi.saturating_sub(lo)], ranges: Vec::new() };
    // The chunk-aligned pieces of each tile asked for, once each.
    let mut pieces: Vec<(usize, usize)> = Vec::new();
    for &(a, b) in ranges {
        let (a, b) = (a.min(len) & !(CHUNK - 1), b.min(len).next_multiple_of(CHUNK));
        let mut at = a;
        while at < b {
            let stop = (at / TILE + 1) * TILE;
            pieces.push((at, stop.min(b)));
            at = stop;
        }
    }
    pieces.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::new();
    for (a, b) in pieces {
        match joined.last_mut() {
            Some(last) if a <= last.1 && a / TILE == last.0 / TILE => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    let asked: usize = ranges.iter().map(|r| r.1.min(len).saturating_sub(r.0.min(len))).sum();
    add(S_ASKED, asked as u64);
    let (mut sent, mut same, mut none) = (0u64, 0u64, 0u64);
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (a, b) in joined {
        let i = a / TILE;
        let (Some(key), Some(tile)) = (w.keys.get(i).copied().flatten(), w.tiles[i]) else {
            none += (b - a) as u64;
            continue;
        };
        let Some(base) = crate::inplace::section_base(key.0) else {
            none += (b - a) as u64;
            continue;
        };
        let src = base + key.1 as usize + (a - i * TILE);
        let piece = &mut out.bytes[a - lo..b - lo];
        if !crate::host::copy_mapped(piece.as_mut_ptr(), src as *const u8, b - a, false) {
            // (Not all of it was read: not sent, nor taken for sent.)
            none += (b - a) as u64;
            continue;
        }
        let Some(t) = s.table.tiles.get_mut(&tile) else {
            none += (b - a) as u64;
            continue;
        };
        if t.key != Some(key) {
            none += (b - a) as u64;
            continue;
        }
        let hashes = t.sent.get_or_insert_with(|| Box::new([0; CHUNKS]));
        runs.clear();
        send_chunks(piece, (a - i * TILE) / CHUNK, hashes, &mut runs);
        let went: usize = runs.iter().map(|r| r.1).sum();
        sent += went as u64;
        same += (b - a - went) as u64;
        for &(o, n) in &runs {
            match out.ranges.last_mut() {
                Some(last) if last.1 == a + o => last.1 += n,
                _ => out.ranges.push((a + o, a + o + n)),
            }
        }
    }
    add(S_SENT, sent);
    add(S_SAME, same);
    add(S_NONE, none);
    Some(out)
}

/// Every ten seconds, while windows have tiles: a line of what they did.
pub(crate) fn tick() {
    if !asked() {
        return;
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now < last + 10_000 || LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let n = |i: usize| STATS[i].load(Ordering::Relaxed);
    let (tiles, users) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or((0, 0), |s| s.table.used());
    let mb = |b: u64| b >> 20;
    tracing::info!(
        "page tiles: {} windows ({} MB) on {} tiles ({} MB of {} MB of heaps; {} window tiles, {} shared away); made {}, let go {}, made as before {} \
         (not only views {}); sends asked {} MB, sent {} MB, held already {} MB, of no page {} MB; {} tiles mapped anew, {} windows on tiles of their own; \
         {} UpdateTileMappings, {} us",
        n(S_ALIVE),
        mb(n(S_BYTES)),
        tiles,
        mb(tiles * TILE as u64),
        mb(n(S_HEAPS)),
        users,
        users.saturating_sub(tiles),
        n(S_MADE),
        n(S_GONE),
        n(S_REFUSED),
        n(S_NOT_VIEWS),
        mb(n(S_ASKED)),
        mb(n(S_SENT)),
        mb(n(S_SAME)),
        mb(n(S_NONE)),
        n(S_RELINKED),
        n(S_PRIVATE),
        n(S_CALLS),
        n(S_US),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const S1: usize = 0x111;
    const S2: usize = 0x222;

    fn grow_ok() -> impl FnMut() -> bool {
        || true
    }

    /// A page shown in two windows has one tile; it cools when both went, and
    /// is handed out again only after [`COOL`].
    #[test]
    fn a_page_has_one_tile_whoever_shows_it() {
        let mut t = Table::default();
        let now = Instant::now();
        let mut grow = grow_ok();
        let a = t.acquire(Some((S1, 0)), now, &mut grow).unwrap();
        let b = t.acquire(Some((S1, 0)), now, &mut grow).unwrap();
        assert_eq!(a, b, "two windows of one page share its tile");
        let c = t.acquire(Some((S1, TILE as u64)), now, &mut grow).unwrap();
        assert_ne!(a, c, "another page, another tile");
        assert_eq!(t.used(), (2, 3));
        t.release(a, now);
        assert_eq!(t.used(), (2, 2), "one window still shows it");
        t.release(b, now);
        assert_eq!(t.used(), (1, 1));
        assert!(!t.by_key.contains_key(&(S1, 0)), "a page with no window has no tile");
        // Cooling: not handed out before COOL, even with no heap to grow.
        let mut never = || false;
        let mut fresh = Vec::new();
        while let Some(id) = t.fresh(now, &mut never) {
            fresh.push(id);
        }
        assert!(!fresh.contains(&a), "a tile let go cools first");
        assert_eq!(t.fresh(now + COOL, &mut never), Some(a), "and is handed out once cooled");
    }

    /// A tile of its own is never shared, and a heap is made only when no
    /// tile is free.
    #[test]
    fn tiles_of_their_own_and_heaps_on_demand() {
        let mut t = Table::default();
        let now = Instant::now();
        let mut grown = 0;
        let mut grow = || {
            grown += 1;
            true
        };
        let a = t.acquire(None, now, &mut grow).unwrap();
        let b = t.acquire(None, now, &mut grow).unwrap();
        assert_ne!(a, b);
        assert_eq!((a.heap, a.index, b.index), (0, 0, 1), "handed out from the lowest");
        for _ in 2..HEAP_TILES {
            t.acquire(None, now, &mut grow).unwrap();
        }
        t.acquire(None, now, &mut grow).unwrap();
        assert_eq!(grown, 2, "a second heap only once the first is used up");
        let mut no = || false;
        let mut full = Table::default();
        assert_eq!(full.acquire(Some((S1, 0)), now, &mut no), None, "no heap, no tile");
    }

    /// A section that goes takes its pages' keys: its tiles stay for their
    /// windows but are no page's, and the handle given out again makes new
    /// tiles.
    #[test]
    fn a_section_that_goes_is_no_page_any_more() {
        let mut t = Table::default();
        let now = Instant::now();
        let mut grow = grow_ok();
        let a = t.acquire(Some((S1, 0)), now, &mut grow).unwrap();
        let other = t.acquire(Some((S2, 0)), now, &mut grow).unwrap();
        t.tiles.get_mut(&a).unwrap().sent = Some(Box::new([7; CHUNKS]));
        t.forget_section(S1);
        assert_eq!(t.tiles[&a].key, None);
        assert!(t.tiles[&a].sent.is_none(), "what it was sent is known no more");
        assert_eq!(t.tiles[&other].key, Some((S2, 0)), "other sections stay");
        let b = t.acquire(Some((S1, 0)), now, &mut grow).unwrap();
        assert_ne!(a, b, "the handle given out again is another section");
    }

    /// Only the chunks that changed go, and the hashes are those of the
    /// bytes that went; the first send of a tile is all of it.
    #[test]
    fn only_changed_chunks_go() {
        let mut sent = Box::new([0u64; CHUNKS]);
        let mut page = vec![0u8; 4 * CHUNK];
        let mut runs = Vec::new();
        send_chunks(&page, 0, &mut sent, &mut runs);
        assert_eq!(runs, vec![(0, 4 * CHUNK)], "a tile not known: all of it, zeros too");
        runs.clear();
        send_chunks(&page, 0, &mut sent, &mut runs);
        assert!(runs.is_empty(), "nothing changed, nothing goes");
        page[CHUNK + 3] = 1;
        page[3 * CHUNK] = 9;
        runs.clear();
        send_chunks(&page, 0, &mut sent, &mut runs);
        assert_eq!(runs, vec![(CHUNK, CHUNK), (3 * CHUNK, CHUNK)]);
        // A piece further in the tile hashes into its own chunks.
        runs.clear();
        send_chunks(&page[2 * CHUNK..], 2, &mut sent, &mut runs);
        assert!(runs.is_empty(), "chunks 2 and 3 as sent");
        // Back to what it was before: that is a change from what went.
        page[CHUNK + 3] = 0;
        runs.clear();
        send_chunks(&page, 0, &mut sent, &mut runs);
        assert_eq!(runs, vec![(CHUNK, CHUNK)], "A-B-A is sent: the hash is of what went");
    }

    #[test]
    fn hashes_are_never_unknown_and_see_every_word() {
        let zero = [0u8; CHUNK];
        assert_ne!(chunk_hash(&zero), 0);
        for k in 0..CHUNK / 8 {
            let mut c = [0u8; CHUNK];
            c[k * 8] = 1;
            assert_ne!(chunk_hash(&c), chunk_hash(&zero), "word {k}");
        }
    }

    /// The mapping calls: one per heap, neighbours joined, the rest to
    /// nothing.
    #[test]
    fn mappings_go_by_heap_in_runs() {
        let t = |heap, index| Some(TileId { heap, index });
        let changes = [(0, t(0, 5)), (1, t(0, 6)), (2, t(1, 0)), (3, t(0, 9)), (4, None), (5, None), (7, None), (6, t(1, 1))];
        let (heaps, null) = plan(&changes);
        assert_eq!(heaps, vec![(0, vec![(0, 5, 2), (3, 9, 1)]), (1, vec![(2, 0, 1), (6, 1, 1)])]);
        assert_eq!(null, vec![(4, 2), (7, 1)]);
        let (heaps, null) = plan(&[]);
        assert!(heaps.is_empty() && null.is_empty());
    }

    /// A window gets tiles only over views, with holes in nothing else.
    #[test]
    fn windows_over_views_only() {
        let keys = vec![Some((S1, 0)), None, Some((S1, 2 * TILE as u64))];
        assert_eq!(keys_of(0x1_0000_0000, 3, keys.clone(), |_| false), Some(keys.clone()), "a hole of nothing reads zeros");
        assert_eq!(keys_of(0x1_0000_0000, 3, keys.clone(), |at| at == 0x1_0001_0000), None, "a hole of other memory");
        assert_eq!(keys_of(0x1_0000_0000, 3, vec![None; 3], |_| false), None, "no view at all");
        assert_eq!(keys_of(0x1_0000_0000, 2, keys, |_| false), None, "keys for every page");
    }

    /// The cap is read in MiB, 1024 unless set.
    #[test]
    fn the_cap_is_a_gigabyte_unless_set() {
        assert_eq!(cap_of(None), 1 << 30);
        assert_eq!(cap_of(Some("256")), 256 << 20);
        assert_eq!(cap_of(Some("x")), 1 << 30);
    }

    /// XCL's lock: a thread in turn waits while a submit waits, within its
    /// time, and takes it at once when none does.
    #[test]
    fn others_give_way_to_a_waiting_submit() {
        let m = Mutex::new(0u32);
        let waiting = AtomicUsize::new(0);
        {
            let g = lock_in_turn(&m, &waiting);
            assert_eq!(*g, 0, "nobody waits: at once");
        }
        waiting.store(1, Ordering::Release);
        let began = Instant::now();
        drop(lock_in_turn(&m, &waiting));
        assert!(began.elapsed().as_micros() >= GIVE_WAY_US, "a submit waits: given way to, up to the limit");
        waiting.store(0, Ordering::Release);
        let mut g = lock_first(&m, &waiting);
        *g += 1;
        drop(g);
        assert_eq!(waiting.load(Ordering::Acquire), 0, "a submit counts itself out once it has the lock");
    }
}
