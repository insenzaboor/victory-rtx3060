//! Landings kept until the coherency point that covers them
//! (`VICTORY_LAND_DEFERRED=1`; off by default; `docs/design/landing-deferred.md`).
//!
//! On the console what shaders write to memory the GPU caches reaches the
//! CPU only once the work is done, the GPU's L2 has been written back, and
//! the CPU has observed a completion (a fence's value, a bottom-of-pipe
//! value) that follows that write-back (`docs/design/memory-types.md`, "The
//! coherency contract"). So the landing of a flight (the fetch of the pieces
//! its compare flagged in copies in the card's memory, and their merge into
//! title memory) may wait for the next such point, and the landings of all
//! flights before it go as one: a piece several flights wrote is fetched
//! and merged once, with the last bytes.
//!
//! This file holds what does not need the host: the switch, the order rule
//! ([`Coverage`]), the book of what waits ([`Book`]), the signals that write
//! nothing back, the guards that make a CPU touch of a waiting piece land it
//! at once, and the counts. `crate::host` (the relay, `Host::relay_land`)
//! uses them.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, RwLock};

// --------------------------------------------------------------- switch

/// `VICTORY_LAND_DEFERRED=1` (or a `VICTORY_AB` switch of that name). When it
/// goes off while the title runs, the next landing lands everything kept.
pub(crate) fn on() -> bool {
    // (The guards need our own copies of title memory to take faults: a
    // kernel copy would fail on a guarded page.)
    if !crate::safecopy::on() {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_LAND_DEFERRED") {
        return on;
    }
    asked_by_variable()
}

fn asked_by_variable() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_LAND_DEFERRED").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::warn!(
                "VICTORY_LAND_DEFERRED=1: the landing of what shaders wrote to copies in the card's memory waits for \
                 the next write-back of the GPU's L2 that a tell follows, and the waiting flights land as one"
            );
        }
        on
    })
}

/// Whether the switch may be on at some point of the run: what it needs
/// recorded (the memory types, which say where the GPU does not cache) is
/// recorded from the start.
pub(crate) fn asked() -> bool {
    #[cfg(feature = "diagnostics")]
    if crate::ab::bit("VICTORY_LAND_DEFERRED").is_some() {
        return true;
    }
    asked_by_variable()
}

/// How long a landing may wait at most, whatever the title tells
/// (`VICTORY_LAND_DEFERRED_MS`, 100): a title that never writes the L2 back
/// still sees its bytes about this late.
pub(crate) fn most_wait() -> std::time::Duration {
    static MS: OnceLock<u64> = OnceLock::new();
    std::time::Duration::from_millis(*MS.get_or_init(|| {
        std::env::var("VICTORY_LAND_DEFERRED_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(100).clamp(1, 10_000)
    }))
}

/// The most flights that may wait (`VICTORY_LAND_DEFERRED_FLIGHTS`, 64).
pub(crate) fn most_flights() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_LAND_DEFERRED_FLIGHTS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(64).max(1)
    })
}

// ------------------------------------------- what writes the L2 back

/// Fence values the title signals with `Signal2X` whose bottom-of-pipe sync
/// writes nothing back: `(fence, value)`. Any other signal counts as one that
/// does (the plain `Signal` does; so does anything not known here).
static BARE: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());

/// Of the signals kept in [`BARE`], at most this many (the oldest go: they
/// then count as writing back, which lands sooner, never later).
const BARE_MOST: usize = 256;

/// The title's `Signal2X` of `value` on `fence` with these bottom-of-pipe
/// sync parameters (`crate::coherency::signal2`'s layout; null: none).
pub(crate) fn signal2(fence: usize, value: u64, bottom: *const u8) {
    if !asked() {
        return;
    }
    let kind = if bottom.is_null() {
        crate::coherency::Writeback::None
    } else {
        // SAFETY: the title passes its parameters, or null (checked).
        let (flags, base, size) = unsafe {
            (
                bottom.cast::<u32>().read_unaligned(),
                bottom.add(8).cast::<u64>().read_unaligned(),
                bottom.add(16).cast::<u64>().read_unaligned(),
            )
        };
        crate::coherency::of_sync(flags, base, size)
    };
    if kind == crate::coherency::Writeback::None {
        let mut bare = BARE.lock().unwrap_or_else(|e| e.into_inner());
        if bare.len() >= BARE_MOST {
            bare.remove(0);
        }
        bare.push((fence, value));
    }
}

/// Whether the signal of `value` on `fence` writes the GPU's L2 back before
/// the fence moves: yes unless [`signal2`] said otherwise. Asked once per
/// signal, as it joins the line.
pub(crate) fn signal_writes_back(fence: usize, value: u64) -> bool {
    if !asked() {
        return true;
    }
    let mut bare = BARE.lock().unwrap_or_else(|e| e.into_inner());
    match bare.iter().position(|&s| s == (fence, value)) {
        Some(i) => {
            bare.remove(i);
            false
        }
        None => true,
    }
}

// ------------------------------------------------------------ the order

/// The order rule, over the line's things in queue order: flights (each
/// with whether anything in its lists asks for a write-back of the L2: a
/// pipeline sync that writes back, a bottom-of-pipe value write that flushes
/// it), and tells (a fence signal or a bottom-of-pipe value, with whether it
/// writes back itself).
///
/// A flight is *covered* once a write-back was asked for at or after its
/// start: its own lists' (wherever in them: taken as after its writes, which
/// lands sooner), a later flight's, or a tell's. A tell makes every covered
/// flight due: their landings go before it is told. Flights not covered
/// wait. Since a write-back covers every flight before it, the covered
/// flights are always the oldest ones waiting.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Coverage {
    /// Waiting, no write-back since they began; in order.
    open: Vec<u64>,
    /// Waiting, covered; in order.
    covered: Vec<u64>,
}

impl Coverage {
    /// Flight `number` follows what came before.
    pub(crate) fn flight(&mut self, number: u64, writes_back: bool) {
        self.open.push(number);
        if writes_back {
            self.covered.append(&mut self.open);
        }
    }

    /// A write-back with no tell (a list sync of a flight not kept here).
    pub(crate) fn write_back(&mut self) {
        self.covered.append(&mut self.open);
    }

    /// A tell follows: the flights that must land before it, in order.
    pub(crate) fn tell(&mut self, writes_back: bool) -> Vec<u64> {
        if writes_back {
            self.write_back();
        }
        std::mem::take(&mut self.covered)
    }

    /// Every flight waiting, in order (a point that lands everything).
    pub(crate) fn all(&mut self) -> Vec<u64> {
        let mut all = std::mem::take(&mut self.covered);
        all.append(&mut self.open);
        all
    }

    /// The flight `number` landed by other means: it no longer waits.
    pub(crate) fn forget(&mut self, numbers: &[u64]) {
        self.open.retain(|n| !numbers.contains(n));
        self.covered.retain(|n| !numbers.contains(n));
    }

    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.open.len() + self.covered.len()
    }
}

// ----------------------------------------------------- the book of waits

/// A piece waiting: its copy, its end (offset in the copy), where it begins
/// in title memory, and the flights whose compares flagged it.
#[derive(Debug, Clone)]
pub(crate) struct Waiting<C> {
    pub(crate) copy: C,
    pub(crate) hi: usize,
    pub(crate) title: usize,
    pub(crate) by: Vec<u64>,
}

/// A flight whose landing waits: its number, what of its declared ranges
/// is done with once it lands (per copy), and the title memory those
/// ranges cover (for what waits on flights in the air).
#[derive(Debug, Clone)]
pub(crate) struct Held<C> {
    pub(crate) number: u64,
    pub(crate) done: Vec<(C, Vec<(usize, usize)>)>,
    pub(crate) written: Vec<(usize, usize)>,
}

/// What waits: pieces by copy (its key) and offset, merged across flights;
/// the flights in order; the order rule; since when.
#[derive(Debug)]
pub(crate) struct Book<C> {
    pieces: BTreeMap<(usize, usize), Waiting<C>>,
    flights: Vec<Held<C>>,
    pub(crate) coverage: Coverage,
    since: Option<std::time::Instant>,
}

impl<C> Default for Book<C> {
    fn default() -> Self {
        Book::new()
    }
}

impl<C> Book<C> {
    pub(crate) const fn new() -> Book<C> {
        Book { pieces: BTreeMap::new(), flights: Vec::new(), coverage: Coverage { open: Vec::new(), covered: Vec::new() }, since: None }
    }
}

impl<C: Clone> Book<C> {
    pub(crate) fn is_empty(&self) -> bool {
        self.flights.is_empty() && self.pieces.is_empty()
    }

    pub(crate) fn flights(&self) -> usize {
        self.flights.len()
    }

    #[cfg(test)]
    pub(crate) fn pieces(&self) -> usize {
        self.pieces.len()
    }

    /// How long the oldest has waited.
    pub(crate) fn age(&self) -> std::time::Duration {
        self.since.map_or(std::time::Duration::ZERO, |s| s.elapsed())
    }

    /// Flight `number` flagged `[lo, hi)` of the copy keyed `key`, which
    /// lies at `title` in title memory. Whether a piece kept for an earlier
    /// flight held it already (it then comes down once).
    pub(crate) fn piece(&mut self, key: usize, copy: &C, lo: usize, hi: usize, title: usize, number: u64) -> bool {
        self.since.get_or_insert_with(std::time::Instant::now);
        match self.pieces.get_mut(&(key, lo)) {
            Some(w) => {
                w.hi = w.hi.max(hi);
                if !w.by.contains(&number) {
                    w.by.push(number);
                }
                true
            }
            None => {
                self.pieces.insert((key, lo), Waiting { copy: copy.clone(), hi, title, by: vec![number] });
                false
            }
        }
    }

    /// The flight `held` waits (the caller has told [`Book::coverage`] of it
    /// in its place in the line).
    pub(crate) fn hold(&mut self, held: Held<C>) {
        self.since.get_or_insert_with(std::time::Instant::now);
        self.flights.push(held);
    }

    /// The flights of `numbers` land: taken out, in order, with every piece
    /// one of them flagged (those come down now, with every later flight's
    /// bytes in them too: each flight kept here has run).
    pub(crate) fn take(&mut self, numbers: &[u64]) -> (Vec<Held<C>>, Vec<(usize, usize, Waiting<C>)>) {
        self.coverage.forget(numbers);
        let (going, staying): (Vec<Held<C>>, Vec<Held<C>>) =
            std::mem::take(&mut self.flights).into_iter().partition(|f| numbers.contains(&f.number));
        self.flights = staying;
        let keys: Vec<(usize, usize)> =
            self.pieces.iter().filter(|(_, w)| w.by.iter().any(|n| numbers.contains(n))).map(|(k, _)| *k).collect();
        let pieces = keys.into_iter().filter_map(|k| self.pieces.remove(&k).map(|w| (k.0, k.1, w))).collect();
        self.restart();
        (going, pieces)
    }

    /// Everything.
    pub(crate) fn take_all(&mut self) -> (Vec<Held<C>>, Vec<(usize, usize, Waiting<C>)>) {
        let numbers: Vec<u64> = self.flights.iter().map(|f| f.number).collect();
        let (flights, mut pieces) = self.take(&numbers);
        pieces.extend(std::mem::take(&mut self.pieces).into_iter().map(|(k, w)| (k.0, k.1, w)));
        self.coverage = Coverage::default();
        self.since = None;
        (flights, pieces)
    }

    /// The pieces that lie over title memory in `ranges` (in order, joined):
    /// something lands or is put there now, and these must go first.
    pub(crate) fn take_under(&mut self, ranges: &[(usize, usize)]) -> Vec<(usize, usize, Waiting<C>)> {
        if ranges.is_empty() {
            return Vec::new();
        }
        let keys: Vec<(usize, usize)> = self
            .pieces
            .iter()
            .filter(|((_, lo), w)| touches(ranges, w.title, w.title + (w.hi - lo)))
            .map(|(k, _)| *k)
            .collect();
        let out = keys.into_iter().filter_map(|k| self.pieces.remove(&k).map(|w| (k.0, k.1, w))).collect();
        self.restart();
        out
    }

    /// `[lo, hi)` of the copy keyed `key` came down and was merged: a piece
    /// kept wholly inside it has nothing more (what every flight kept here
    /// wrote was in what came down).
    pub(crate) fn landed(&mut self, key: usize, lo: usize, hi: usize) -> Vec<(usize, Waiting<C>)> {
        let inside: Vec<usize> =
            self.pieces.range((key, lo)..(key, hi)).filter(|(_, w)| w.hi <= hi).map(|((_, at), _)| *at).collect();
        let out = inside.into_iter().filter_map(|at| self.pieces.remove(&(key, at)).map(|w| (at, w))).collect();
        self.restart();
        out
    }

    /// The title memory the flights kept here declared, in order, joined.
    pub(crate) fn written(&self) -> Vec<(usize, usize)> {
        let mut all: Vec<(usize, usize)> = self.flights.iter().flat_map(|f| f.written.iter().copied()).collect();
        join(&mut all);
        all
    }

    /// The title memory of the pieces kept, by copy key: `(from, to, key)`.
    pub(crate) fn pieces_by_copy(&self) -> Vec<(usize, usize, usize)> {
        self.pieces.iter().map(|((key, lo), w)| (w.title, w.title + (w.hi - lo), *key)).collect()
    }

    fn restart(&mut self) {
        if self.is_empty() {
            self.since = None;
        }
    }
}

/// Whether `[from, to)` touches one of `ranges` (in order, joined).
pub(crate) fn touches(ranges: &[(usize, usize)], from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let at = ranges.partition_point(|r| r.1 <= from);
    ranges.get(at).is_some_and(|r| r.0 < to)
}

/// `ranges` in order, joined where they overlap or touch.
pub(crate) fn join(ranges: &mut Vec<(usize, usize)>) {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for &(from, to) in ranges.iter() {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    *ranges = out;
}

// ------------------------------------------------- landing now, asked for

/// Asked from outside the relay (a guard that fired, the kernel about to
/// touch title memory): land everything kept, soon.
static FORCE: AtomicBool = AtomicBool::new(false);

/// How the relay is woken for [`FORCE`] (set by `crate::host`).
static WAKE: OnceLock<fn()> = OnceLock::new();

pub(crate) fn set_wake(wake: fn()) {
    let _ = WAKE.set(wake);
}

/// Everything kept lands at once, for `why` (one of the `stat::FORCED_*`).
pub(crate) fn force(why: usize) {
    count(why, 1);
    FORCE.store(true, Relaxed);
    if let Some(wake) = WAKE.get() {
        wake();
    }
}

/// Whether [`force`] asked, and no longer.
pub(crate) fn forced() -> bool {
    FORCE.swap(false, Relaxed)
}

// ------------------------------------------------------------ the guards

/// 4 KiB pages of title memory under kept pieces, with how many pieces lie
/// over each, and whether the guard flag was set on it.
static GUARDED: Mutex<BTreeMap<usize, (u32, bool)>> = Mutex::new(BTreeMap::new());
/// Whether any page is in [`GUARDED`] (looked at without the lock).
static ANY_GUARDED: AtomicBool = AtomicBool::new(false);

const PAGE: usize = 4096;

fn guarded() -> std::sync::MutexGuard<'static, BTreeMap<usize, (u32, bool)>> {
    GUARDED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether to guard at all (`VICTORY_LAND_DEFERRED_GUARD=0`: no guards; the
/// title's CPU then reads kept pieces as they were, which the contract allows
/// before a covered tell).
fn guards_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_DEFERRED_GUARD").is_none_or(|v| v != "0"))
}

/// Guards the pages of `[from, to)` of title memory (private memory, which
/// the write watch never protects): the first touch of the CPU faults into
/// [`hit`]. Pages whose protection is not plain read or read-write are left
/// as they are.
pub(crate) fn guard(from: usize, to: usize) {
    if !guards_on() || from >= to {
        return;
    }
    let mut g = guarded();
    for page in (from / PAGE)..to.div_ceil(PAGE) {
        let e = g.entry(page).or_insert((0, false));
        e.0 += 1;
        if e.0 == 1 {
            e.1 = set_guard(page * PAGE, true);
            if e.1 {
                count(stat::GUARDED_PAGES, 1);
            }
        }
    }
    ANY_GUARDED.store(!g.is_empty(), Relaxed);
}

/// One piece over `[from, to)` is no longer kept: pages no other piece
/// lies over lose their guard.
pub(crate) fn unguard(from: usize, to: usize) {
    if !guards_on() || from >= to || !ANY_GUARDED.load(Relaxed) {
        return;
    }
    let mut g = guarded();
    for page in (from / PAGE)..to.div_ceil(PAGE) {
        let gone = match g.get_mut(&page) {
            Some(e) if e.0 > 1 => {
                e.0 -= 1;
                false
            }
            Some(e) => {
                if e.1 {
                    set_guard(page * PAGE, false);
                }
                true
            }
            None => false,
        };
        if gone {
            g.remove(&page);
        }
    }
    ANY_GUARDED.store(!g.is_empty(), Relaxed);
}

/// What lands or is put into title memory `[from, to)` now: the pages lose
/// their guard flag whoever else is kept over them (a kernel write fails on
/// a guarded page; the pieces still kept there are no longer caught).
pub(crate) fn open_for_landing(from: usize, to: usize) {
    if !ANY_GUARDED.load(Relaxed) || from >= to {
        return;
    }
    let mut g = guarded();
    let pages: Vec<usize> = g.range(from / PAGE..to.div_ceil(PAGE)).filter(|(_, e)| e.1).map(|(p, _)| *p).collect();
    for page in pages {
        set_guard(page * PAGE, false);
        if let Some(e) = g.get_mut(&page) {
            e.1 = false;
        }
    }
}

/// `ranges` widened to whole 4 KiB pages (in order, joined): what a guard
/// covers of them.
pub(crate) fn pages_of(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = ranges.iter().map(|&(a, b)| (a / PAGE * PAGE, b.div_ceil(PAGE) * PAGE)).collect();
    join(&mut out);
    out
}

/// Sets or clears the guard flag on the page at `at`, keeping its
/// protection; whether it did. Only plain read or read-write pages.
fn set_guard(at: usize, on: bool) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_READONLY, PAGE_READWRITE, VirtualProtect, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    if unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) } == 0 || info.State != MEM_COMMIT {
        return false;
    }
    let base = info.Protect & !PAGE_GUARD;
    if !matches!(base, PAGE_READWRITE | PAGE_READONLY) || (info.Protect & PAGE_GUARD != 0) == on {
        return false;
    }
    let mut old = 0;
    let new = if on { base | PAGE_GUARD } else { base };
    // SAFETY: one committed page of title memory; only its guard flag changes.
    unsafe { VirtualProtect(at as *const _, PAGE, new, &mut old) != 0 }
}

thread_local! {
    /// A thread of ours, or one inside our own work (it never waits for a
    /// landing in [`hit`]: the relay may need what it holds).
    static OURS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static NAMED: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// While what this returns lives, this thread counts as ours.
pub(crate) struct Ours;

impl Ours {
    pub(crate) fn enter() -> Ours {
        OURS.with(|o| o.set(o.get() + 1));
        Ours
    }
}

impl Drop for Ours {
    fn drop(&mut self) {
        OURS.with(|o| o.set(o.get().saturating_sub(1)));
    }
}

fn ours() -> bool {
    if OURS.with(|o| o.get() > 0) {
        return true;
    }
    // Our threads are named by us; the title's are not (looked at once).
    NAMED.with(|n| {
        if n.get() == 0 {
            let ours = std::thread::current().name().is_some_and(|name| name.starts_with("victory") || name.starts_with("mapping"));
            n.set(1 + u8::from(ours));
        }
        n.get() == 2
    })
}

/// The exception handler (`crate::watch`): a guard page violation at `at`.
/// If the page is one of ours, everything kept lands; a title thread waits
/// for that (at most [`HIT_WAIT`]), ours go on at once. Whether it was ours.
pub(crate) fn hit(at: usize) -> bool {
    if !ANY_GUARDED.load(Relaxed) {
        return false;
    }
    let page = at / PAGE;
    {
        let Ok(mut g) = GUARDED.try_lock() else {
            // Changed this moment by another thread: as below, unknown.
            return false;
        };
        match g.get_mut(&page) {
            // The fault took the flag off.
            Some(e) if e.1 => e.1 = false,
            _ => return false,
        }
    }
    let ours = ours();
    count(if ours { stat::HITS_OURS } else { stat::HITS_TITLE }, 1);
    force(stat::FORCED_GUARD);
    if !ours {
        let waiting = std::time::Instant::now();
        while waiting.elapsed() < HIT_WAIT {
            if GUARDED.try_lock().is_ok_and(|g| !g.contains_key(&page)) {
                count(stat::HIT_WAIT_US, waiting.elapsed().as_micros() as u64);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        count(stat::HIT_TIMEOUTS, 1);
    }
    true
}

/// How long a title thread that touched a kept piece waits for its landing
/// at most before it goes on with what is there.
const HIT_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// The kernel (or a call of ours that does not fault into the handler) is
/// about to read or write title memory `[at, at + len)`: kept pieces there
/// land first, and their guards go (a guarded page fails a kernel copy).
pub(crate) fn kernel_touches(at: usize, len: usize) {
    if !ANY_GUARDED.load(Relaxed) || len == 0 {
        return;
    }
    let (first, last) = (at / PAGE, at.saturating_add(len).div_ceil(PAGE));
    let hit: Vec<usize> = {
        let g = guarded();
        g.range(first..last).filter(|(_, e)| e.1).map(|(p, _)| *p).collect()
    };
    if hit.is_empty() {
        return;
    }
    {
        let mut g = guarded();
        for page in &hit {
            if let Some(e) = g.get_mut(page)
                && e.1
            {
                set_guard(page * PAGE, false);
                e.1 = false;
            }
        }
    }
    force(stat::FORCED_KERNEL);
    if ours() {
        return;
    }
    let waiting = std::time::Instant::now();
    while waiting.elapsed() < HIT_WAIT {
        if hit.iter().all(|p| !guarded().contains_key(p)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
    count(stat::HIT_TIMEOUTS, 1);
}

// --------------------------------------- direct card sides (rebar)

/// The kept pieces by copy, for the refreshes that write a copy's card side
/// directly (`crate::rebar`, `VICTORY_REBAR_DIRECT`): `(copy key, from, to)`
/// of title memory, in order. Set by the relay when a landing ends, so it
/// holds every piece kept, and while a landing runs the pieces it lands as
/// well (more, never fewer).
static KEPT_BY_COPY: RwLock<Vec<(usize, usize, usize)>> = RwLock::new(Vec::new());
/// Whether [`KEPT_BY_COPY`] holds anything (looked at without the lock).
static ANY_KEPT: AtomicBool = AtomicBool::new(false);

/// The pieces kept now, as [`Book::pieces_by_copy`] gives them
/// (`(from, to, key)`).
pub(crate) fn note_kept(pieces: &[(usize, usize, usize)]) {
    if pieces.is_empty() && !ANY_KEPT.load(Relaxed) {
        return;
    }
    let mut by_copy: Vec<(usize, usize, usize)> = pieces.iter().map(|&(from, to, key)| (key, from, to)).collect();
    by_copy.sort_unstable();
    let mut kept = KEPT_BY_COPY.write().unwrap_or_else(|e| e.into_inner());
    ANY_KEPT.store(!by_copy.is_empty(), Relaxed);
    *kept = by_copy;
}

/// Of offsets `[lo, hi)` of the copy keyed `key`, whose title memory begins
/// at `start`: the parts kept pieces of that copy lie over, as offsets, in
/// order. A refresh that writes the copy's card side directly sends these
/// instead (`Shadow::title_changed_runs`): the direct write is no older
/// than the kept piece's bytes on the card, and would stand in the card
/// side before the piece has come down to title memory. The send keeps its
/// place in the queue behind the flights that wrote the piece, and the
/// relay's merge knows it for the title's (`Shadow::card_merge_relay`), as
/// without direct card sides. (A refresh never reaches such a piece through
/// its own copy: a kept flight's declared ranges stay declared, and the
/// refresh leaves them alone; this is the backstop, counted.)
pub(crate) fn kept_runs(key: usize, start: usize, lo: usize, hi: usize) -> Vec<(usize, usize)> {
    if !ANY_KEPT.load(Relaxed) || lo >= hi {
        return Vec::new();
    }
    let (from, to) = (start.saturating_add(lo), start.saturating_add(hi));
    let kept = KEPT_BY_COPY.read().unwrap_or_else(|e| e.into_inner());
    let first = kept.partition_point(|k| k.0 < key);
    let runs: Vec<(usize, usize)> = kept[first..]
        .iter()
        .take_while(|k| k.0 == key)
        .filter(|k| k.1 < to && k.2 > from)
        .map(|k| (k.1.max(from) - start, k.2.min(to) - start))
        .collect();
    if !runs.is_empty() {
        count(stat::DIRECT_SENT, 1);
    }
    runs
}

// ------------------------------------------------------------- counting

pub(crate) mod stat {
    /// Pieces kept, and of them those a piece kept already held.
    pub(crate) const KEPT: usize = 0;
    pub(crate) const MERGED: usize = 1;
    /// Kept pieces that came down, and their bytes.
    pub(crate) const LANDED: usize = 2;
    pub(crate) const LANDED_BYTES: usize = 3;
    /// Kept pieces another landing had brought down already.
    pub(crate) const HAD: usize = 4;
    /// Flights kept; landed for a covered tell; landed by force.
    pub(crate) const FLIGHTS: usize = 5;
    pub(crate) const BY_TELL: usize = 6;
    pub(crate) const BY_FORCE: usize = 7;
    /// Why everything was landed: a wait for landings (a read of ours, a
    /// settle, a value), a guard, the kernel, the age or the count, the
    /// switch going off.
    pub(crate) const FORCED_WAIT: usize = 8;
    pub(crate) const FORCED_GUARD: usize = 9;
    pub(crate) const FORCED_KERNEL: usize = 10;
    pub(crate) const FORCED_AGE: usize = 11;
    pub(crate) const FORCED_OFF: usize = 12;
    /// Pieces kept back for what else lands or is put over them now.
    pub(crate) const UNDER: usize = 13;
    /// Pieces landed at once: GPU-uncached memory, views, steps done on the
    /// card in place of the CPU, written by a read-back or a bottom-of-pipe
    /// write of the same landing.
    pub(crate) const NOW_UNCACHED: usize = 14;
    pub(crate) const NOW_VIEWS: usize = 15;
    pub(crate) const NOW_STEPS: usize = 16;
    /// Tells: with a write-back since the last, without.
    pub(crate) const TELLS_COVERED: usize = 17;
    pub(crate) const TELLS_BARE: usize = 18;
    /// Guards: pages guarded; hits on a title thread, on ours; microseconds
    /// title threads waited; waits that gave up.
    pub(crate) const GUARDED_PAGES: usize = 19;
    pub(crate) const HITS_TITLE: usize = 20;
    pub(crate) const HITS_OURS: usize = 21;
    pub(crate) const HIT_WAIT_US: usize = 22;
    pub(crate) const HIT_TIMEOUTS: usize = 23;
    /// Landings with no fetch at all (everything kept), and with one.
    pub(crate) const NO_FETCH: usize = 24;
    pub(crate) const FETCHES: usize = 25;
    /// Refreshes of a direct card side (`VICTORY_REBAR_DIRECT`) over a kept
    /// piece of the same copy, sent instead ([`super::kept_runs`]); pieces
    /// landed at once because their copy's card buffer is tiled
    /// (`VICTORY_PAGE_TILES`).
    pub(crate) const DIRECT_SENT: usize = 26;
    pub(crate) const NOW_TILES: usize = 27;
    pub(crate) const N: usize = 28;
}

static STATS: [AtomicU64; stat::N] = [const { AtomicU64::new(0) }; stat::N];

pub(crate) fn count(at: usize, n: u64) {
    STATS[at].fetch_add(n, Relaxed);
}

/// For the frame-rate line.
pub(crate) fn log(frames: f64) {
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    if !asked() || s.iter().all(|&v| v == 0.0) {
        return;
    }
    use stat::*;
    tracing::info!(
        "landings kept per frame (VICTORY_LAND_DEFERRED={}): {:.0} pieces kept ({:.0} held already by one kept), {:.0} kept \
         pieces landed ({:.1} MB), {:.0} brought down before by another landing; {:.1} flights kept, {:.1} landed for a \
         covered tell, {:.1} by force (waits for landings {:.2}, guards {:.2}, the kernel {:.2}, age or count {:.2}, \
         switch off {:.2}); {:.0} pieces landed early under what else lands; landed at once: GPU-uncached {:.0}, views \
         {:.0}, steps on the card {:.0}, page tiles {:.0}; direct card-side writes over a kept piece sent instead {:.2}; tells covered {:.1}, bare {:.1}; landings with no fetch {:.1}, with one {:.1}; \
         guards: {:.0} pages set, hits by the title {:.2} and by us {:.2}, the title waited {:.2} ms, {:.2} waits given up",
        u8::from(on()),
        s[KEPT],
        s[MERGED],
        s[LANDED],
        s[LANDED_BYTES] / (1 << 20) as f64,
        s[HAD],
        s[FLIGHTS],
        s[BY_TELL],
        s[BY_FORCE],
        s[FORCED_WAIT],
        s[FORCED_GUARD],
        s[FORCED_KERNEL],
        s[FORCED_AGE],
        s[FORCED_OFF],
        s[UNDER],
        s[NOW_UNCACHED],
        s[NOW_VIEWS],
        s[NOW_STEPS],
        s[NOW_TILES],
        s[DIRECT_SENT],
        s[TELLS_COVERED],
        s[TELLS_BARE],
        s[NO_FETCH],
        s[FETCHES],
        s[GUARDED_PAGES],
        s[HITS_TITLE],
        s[HITS_OURS],
        s[HIT_WAIT_US] / 1000.0,
        s[HIT_TIMEOUTS],
    );
}

/// The pieces a landing keeps or lands at once: whether `[from, to)` of
/// title memory may be kept. Not: memory the GPU does not cache (the CPU
/// may poll it with no fence), views of physical pages (the same bytes show
/// at other addresses, which no guard here covers), and what steps done on
/// the card in place of the title's CPU write (`own`: on the console the
/// CPU wrote those bytes, and sees them at once).
pub(crate) fn may_keep(from: usize, to: usize, own: &[(usize, usize)]) -> bool {
    if touches(own, from, to) {
        count(stat::NOW_STEPS, 1);
        return false;
    }
    if crate::memtypes::gpu_uncached_in(from, to) {
        count(stat::NOW_UNCACHED, 1);
        return false;
    }
    if !crate::inplace::shown_runs(from, to - from).is_empty() {
        count(stat::NOW_VIEWS, 1);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tell lands only what a write-back since its start covers; a bare
    /// tell lands nothing; a write-back covers every flight before it.
    #[test]
    fn a_tell_lands_the_flights_a_write_back_covers() {
        let mut c = Coverage::default();
        c.flight(1, false);
        c.flight(2, false);
        assert_eq!(c.tell(false), Vec::<u64>::new(), "a bare tell: nothing is owed to the CPU");
        assert_eq!(c.waiting(), 2);
        // Flight 3's lists write back: 1, 2 and 3 are covered.
        c.flight(3, true);
        c.flight(4, false);
        assert_eq!(c.tell(false), vec![1, 2, 3], "covered by 3's write-back, 4 began after it");
        assert_eq!(c.waiting(), 1);
        // A tell that writes back itself covers what is left.
        assert_eq!(c.tell(true), vec![4]);
        assert_eq!(c.waiting(), 0);
        assert_eq!(c.tell(true), Vec::<u64>::new());
    }

    /// A write-back asked for with no tell after it lands nothing yet; the
    /// next tell, bare or not, lands what it covered.
    #[test]
    fn a_write_back_waits_for_the_next_tell() {
        let mut c = Coverage::default();
        c.flight(7, false);
        c.write_back();
        c.flight(8, false);
        assert_eq!(c.all(), vec![7, 8], "everything, oldest first");
        c.flight(9, false);
        c.write_back();
        c.flight(10, false);
        assert_eq!(c.tell(false), vec![9]);
        // Forced landings take flights out wherever they are.
        c.flight(11, true);
        c.forget(&[10]);
        assert_eq!(c.tell(false), vec![11]);
    }

    /// The covered flights are always the oldest: whatever the order of
    /// flights, write-backs and tells, what a tell lands is a prefix of
    /// what waits, and nothing is ever lost.
    #[test]
    fn what_lands_is_always_the_oldest_and_nothing_is_lost() {
        let mut seed = 0x1234_5678u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..200 {
            let mut c = Coverage::default();
            let (mut sent, mut landed) = (Vec::new(), Vec::new());
            let mut number = 0;
            for _ in 0..60 {
                let r = next() % 10;
                match r {
                    0..=4 => {
                        number += 1;
                        sent.push(number);
                        c.flight(number, r == 0);
                    }
                    5 => c.write_back(),
                    _ => {
                        let waiting: Vec<u64> = sent.iter().copied().filter(|n| !landed.contains(n)).collect();
                        let due = c.tell(r == 9);
                        assert_eq!(due, waiting[..due.len()], "a prefix of what waits");
                        landed.extend(due);
                    }
                }
            }
            landed.extend(c.all());
            assert_eq!(landed, sent, "every flight lands once, in order");
        }
    }

    /// A piece flagged by several flights is kept once and comes down when
    /// the first of them lands; a piece only later flights flagged stays.
    #[test]
    fn pieces_flagged_by_many_flights_come_down_once() {
        let mut b: Book<&str> = Book::default();
        let held = |number| Held { number, done: vec![("x", vec![(0x1000, 0x2000)])], written: vec![(0x9000, 0xa000)] };
        // Flights 1 and 2 flag piece 0 of copy 7; flight 2 flags piece 1 too.
        assert!(!b.piece(7, &"x", 0, 0x1_0000, 0x9_0000, 1));
        b.hold(held(1));
        assert!(b.piece(7, &"x", 0, 0x1_0000, 0x9_0000, 2), "the second flag merges");
        assert!(!b.piece(7, &"x", 0x1_0000, 0x2_0000, 0xa_0000, 2));
        b.hold(held(2));
        assert_eq!(b.pieces(), 2);
        assert_eq!(b.written(), vec![(0x9000, 0xa000)]);
        // Flight 1 lands: piece 0 comes down (with flight 2's bytes in it).
        let (flights, pieces) = b.take(&[1]);
        assert_eq!(flights.iter().map(|f| f.number).collect::<Vec<_>>(), vec![1]);
        assert_eq!(pieces.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>(), vec![(7, 0)]);
        assert_eq!(pieces[0].2.by, vec![1, 2]);
        // Flight 2 lands later: only what came down after it is left.
        let (flights, pieces) = b.take(&[2]);
        assert_eq!(flights.len(), 1);
        assert_eq!(pieces.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>(), vec![(7, 0x1_0000)]);
        assert!(b.is_empty());
        assert_eq!(b.age(), std::time::Duration::ZERO);
    }

    /// What lands or is put over a kept piece now takes the piece first;
    /// a piece another landing brought down whole is no longer kept.
    #[test]
    fn what_lands_over_a_kept_piece_takes_it_first() {
        let mut b: Book<u8> = Book::default();
        b.piece(1, &1, 0, 0x1_0000, 0x10_0000, 5);
        b.piece(2, &2, 0x2_0000, 0x3_0000, 0x40_0000, 5);
        b.hold(Held { number: 5, done: Vec::new(), written: vec![(0x10_0000, 0x11_0000), (0x40_0000, 0x41_0000)] });
        // A read-back over the end of the first.
        let under = b.take_under(&[(0x10_f000, 0x10_f004)]);
        assert_eq!(under.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>(), vec![(1, 0)]);
        assert!(b.take_under(&[(0x20_0000, 0x30_0000)]).is_empty(), "nothing over it");
        // The second came down with another flight's piece of the same copy.
        assert!(b.landed(2, 0x1_0000, 0x2_0000).is_empty(), "another piece");
        b.piece(3, &3, 0, 0x1_0000, 0x80_0000, 5);
        assert!(b.landed(3, 0, 0x8000).is_empty(), "a part of a kept piece leaves it kept");
        assert_eq!(b.take_under(&[(0x80_0000, 0x80_0001)]).len(), 1);
        assert_eq!(b.landed(2, 0x2_0000, 0x3_0000).iter().map(|p| p.0).collect::<Vec<_>>(), vec![0x2_0000]);
        assert_eq!(b.pieces(), 0);
        // The flight still waits, for its ranges to be done with.
        assert_eq!(b.flights(), 1);
        let (flights, pieces) = b.take_all();
        assert_eq!((flights.len(), pieces.len()), (1, 0));
        assert!(b.is_empty());
    }

    #[test]
    fn ranges_join_and_touch() {
        let mut r = vec![(8, 12), (0, 4), (4, 6), (10, 20), (30, 31), (5, 5)];
        join(&mut r);
        assert_eq!(r, vec![(0, 6), (8, 20), (30, 31)]);
        assert!(touches(&r, 5, 9));
        assert!(!touches(&r, 6, 8));
        assert!(!touches(&r, 9, 9));
    }

    /// Signals that write nothing back are known by their fence and value,
    /// once; every other counts as writing back.
    #[test]
    fn a_bare_signal_is_known_once() {
        // (Counted only with the switch asked: as the title would see it.)
        BARE.lock().unwrap().push((0xf00, 3));
        if asked() {
            assert!(!signal_writes_back(0xf00, 3));
        } else {
            assert!(signal_writes_back(0xf00, 3), "nothing is kept without the switch");
            BARE.lock().unwrap().retain(|s| *s != (0xf00, 3));
        }
        assert!(signal_writes_back(0xf00, 3));
        assert!(signal_writes_back(0xf01, 1));
    }
}
