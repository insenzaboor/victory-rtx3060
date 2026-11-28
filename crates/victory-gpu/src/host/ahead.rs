//! Refreshes of host copies for submissions waiting in the line, done on
//! threads beside the submitting one while it works on the submission before
//! them (`VICTORY_LANE_AHEAD=1`; off by default, `VICTORY_AB` can flip it).
//! The argument is in `docs/design/lane-spread.md`; in short:
//!
//! - What is done ahead is [`Shadow::update`], the same refresh the lane does,
//!   of the ranges the waiting submission's lists refresh, cut in pieces of
//!   [`PIECE`] bytes. Only of copies whose memory is known to be watched
//!   ([`Shadow::ahead_ok`]): there each page of a copy carries the number of
//!   the write-watch asking it was taken at, and the journal the number of the
//!   asking that last found it written. That pair is the version: a write of
//!   the title's, of a step of ours or of a landing after the piece's asking
//!   makes the page newer than its copy, and the lane's own refresh of the
//!   submission, which still runs and still asks, takes it again.
//! - The lane's refresh is never skipped on the strength of what was done
//!   ahead. Work done ahead only finds pages current earlier; whatever it
//!   missed, or what was written after it, the lane takes as before.
//! - No piece runs while any thread is inside the part of a submission's
//!   preparing that changes host copies for it ([`section`]: from the look
//!   at title bytes under flights' writes to the copies in the card's memory),
//!   except while that thread stands waiting for the relay ([`lane_waits`]).
//!   So the ranges shaders are given, the snapshots, what is sent to the
//!   card's side and placed, are never moved under a submission's feet:
//!   every piece is a refresh between two such parts, as the lane's own
//!   refresh of the next submission is (it too runs with flights in the air).
//! - Pages that shaders of flights may be writing are left alone, as by every
//!   refresh ([`Shadow::update`] goes around them).
//!
//! What a waiting submission's lists refresh is read from its lists here
//! ([`Ticket`]): the lane does not take a submission out of the line while a
//! helper reads its lists, and a helper does not begin reading them once the
//! lane has.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Condvar};

use super::*;
use crate::shadow::Shadow;

/// The bytes of title memory one piece of work brings up to date at most, so
/// that the lane, when it comes to a [`section`], waits for one piece only.
const PIECE: usize = 4 << 20;

/// Whether refreshes are done ahead (`VICTORY_LANE_AHEAD=1`). Not with the
/// checks of what goes up (`VICTORY_UPCHECK`), which compare one
/// submission's bytes.
pub(crate) fn on() -> bool {
    crate::asked_for!("VICTORY_LANE_AHEAD") && !super::upcheck::on()
}

/// How many submissions behind the one being done are prepared ahead
/// (`VICTORY_LANE_AHEAD_DEPTH`, 1 to 16; 4).
pub(crate) fn depth() -> usize {
    static DEPTH: OnceLock<usize> = OnceLock::new();
    *DEPTH.get_or_init(|| {
        std::env::var("VICTORY_LANE_AHEAD_DEPTH").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(4).clamp(1, 16)
    })
}

/// The threads (`VICTORY_LANE_AHEAD_THREADS`, 1 to 8; 3).
fn threads() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_LANE_AHEAD_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(3).clamp(1, 8)
    })
}

// ---------------------------------------------------------------------------
// The gate between the lane's preparing and the helpers' pieces.

#[derive(Default)]
struct GateState {
    /// Pieces being done.
    active: usize,
    /// Sections held (by any thread; one at a time in practice, under the
    /// submission lock).
    lane: usize,
    /// Threads waiting to begin a section: no new piece begins.
    wanted: usize,
}

/// See [`section`].
pub(crate) struct Gate {
    state: Mutex<GateState>,
    moved: Condvar,
}

impl Gate {
    pub(crate) const fn new() -> Gate {
        Gate {
            state: Mutex::new(GateState { active: 0, lane: 0, wanted: 0 }),
            moved: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `n` sections begin: once no piece is being done. Whether it waited.
    fn enter_lane(&self, n: usize) -> bool {
        let mut state = self.lock();
        let waited = state.active > 0;
        state.wanted += 1;
        while state.active > 0 {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.wanted -= 1;
        state.lane += n;
        waited
    }

    fn leave_lane(&self, n: usize) {
        let mut state = self.lock();
        state.lane -= n;
        drop(state);
        self.moved.notify_all();
    }

    /// A piece begins: once no section is held or wanted.
    fn enter_piece(&self) {
        let mut state = self.lock();
        while state.lane > 0 || state.wanted > 0 {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.active += 1;
    }

    fn leave_piece(&self) {
        let mut state = self.lock();
        state.active -= 1;
        drop(state);
        self.moved.notify_all();
    }
}

static GATE: Gate = Gate::new();

thread_local! {
    /// Sections this thread holds.
    static HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Held while a submission's preparing changes host copies for it.
pub(crate) struct Section(());

/// A submission's preparing is about to change host copies: the ranges its
/// shaders write, their snapshots, what goes to the card's side, the copies'
/// bytes. Until the [`Section`] is dropped no piece of work ahead runs; a
/// piece under way is waited for first (it is [`PIECE`] bytes at most).
pub(crate) fn section() -> Section {
    let began = std::time::Instant::now();
    // (Nested: the pieces stopped when the first was taken.)
    if HELD.get() > 0 {
        GATE.enter_lane(1);
    } else if GATE.enter_lane(1) {
        STATS[LANE_WAITED].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
    HELD.set(HELD.get() + 1);
    Section(())
}

impl Drop for Section {
    fn drop(&mut self) {
        HELD.set(HELD.get() - 1);
        GATE.leave_lane(1);
    }
}

/// `wait`, a wait for the relay to land flights, with this thread's sections
/// let go meanwhile: pieces may run while it stands. Only for waits between
/// changes to host copies that a refresh done meanwhile cannot undo (see the
/// callers). Without a section held, just `wait`.
pub(crate) fn lane_waits<T>(wait: impl FnOnce() -> T) -> T {
    let n = HELD.get();
    if n == 0 {
        return wait();
    }
    GATE.leave_lane(n);
    // (However the wait ends, the sections are taken again.)
    struct Again(usize);
    impl Drop for Again {
        fn drop(&mut self) {
            let began = std::time::Instant::now();
            if GATE.enter_lane(self.0) {
                STATS[LANE_WAITED].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
    }
    let _again = Again(n);
    wait()
}

/// A piece of work ahead, while it runs.
struct Piece;

impl Piece {
    fn begin() -> Piece {
        // The submitting thread's one asking first (it holds every range of
        // the watch, and waits until no piece holds one).
        while crate::watch::all_wanted() {
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
        GATE.enter_piece();
        Piece
    }
}

impl Drop for Piece {
    fn drop(&mut self) {
        GATE.leave_piece();
    }
}

// ---------------------------------------------------------------------------
// A waiting submission's lists, read beside the lane.

const QUEUED: u8 = 0;
const WALKING: u8 = 1;
const WALKED: u8 = 2;
const TAKEN: u8 = 3;

/// A submission in the line, as far as work ahead goes: whether its lists are
/// being read beside the lane, were, or the lane has taken it.
pub(crate) struct Ticket {
    /// The state, and the one before [`TAKEN`] (for [`Ticket::stay`]).
    state: Mutex<(u8, u8)>,
    moved: Condvar,
    /// Work ahead was asked for once.
    offered: AtomicBool,
}

impl Ticket {
    pub(crate) fn new() -> Arc<Ticket> {
        Arc::new(Ticket {
            state: Mutex::new((QUEUED, QUEUED)),
            moved: Condvar::new(),
            offered: AtomicBool::new(false),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (u8, u8)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The lane takes the submission out of the line (to do it, or to take
    /// it along with another): a reading of its lists under way ends first,
    /// and none begins from now on.
    pub(crate) fn leave(&self) {
        let mut state = self.lock();
        if state.0 == WALKING {
            let began = std::time::Instant::now();
            while state.0 == WALKING {
                state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            STATS[LEAVE_WAITED].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        if state.0 != TAKEN {
            state.1 = state.0;
            state.0 = TAKEN;
        }
    }

    /// It was put back where it stood, its lists where they were.
    pub(crate) fn stay(&self) {
        let mut state = self.lock();
        if state.0 == TAKEN {
            state.0 = state.1;
        }
    }

    /// Whether the lane has it.
    fn taken(&self) -> bool {
        self.lock().0 == TAKEN
    }

    /// Its lists may be read now, until [`Ticket::walked`].
    fn begin_walk(&self) -> bool {
        let mut state = self.lock();
        if state.0 != QUEUED {
            return false;
        }
        state.0 = WALKING;
        true
    }

    fn walked(&self) {
        let mut state = self.lock();
        if state.0 == WALKING {
            state.0 = WALKED;
        }
        drop(state);
        self.moved.notify_all();
    }
}

/// Per copy (by key) the span `(from, to)` of all its refreshes, in the order
/// the copies first come.
fn spans_of(refreshes: impl Iterator<Item = (usize, usize, usize)>) -> Vec<(usize, usize, usize)> {
    let mut at: ByCopy<usize> = ByCopy::default();
    let mut spans: Vec<(usize, usize, usize)> = Vec::new();
    let mut last = usize::MAX;
    for (key, from, to) in refreshes {
        if from >= to {
            continue;
        }
        // (Most come several times on end.)
        let i = if spans.get(last).is_some_and(|s| s.0 == key) {
            last
        } else {
            *at.entry(key).or_insert_with(|| {
                spans.push((key, from, to));
                spans.len() - 1
            })
        };
        last = i;
        let span = &mut spans[i];
        (span.1, span.2) = (span.1.min(from), span.2.max(to));
    }
    spans
}

/// `[from, to)` in pieces of at most `piece` bytes, cut on multiples of
/// `piece` (a multiple of the watch's page: a refresh takes the pages a
/// range holds whole, so no page is cut between two pieces).
fn pieces(from: usize, to: usize, piece: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = from;
    while at < to {
        let next = ((at / piece + 1) * piece).min(to);
        out.push((at, next));
        at = next;
    }
    out
}

// ---------------------------------------------------------------------------
// The threads.

enum Task {
    /// Read the refreshes of a waiting submission's lists (host lists by
    /// address, each once).
    Walk(Arc<Ticket>, Vec<usize>),
    /// Bring `[from, to)` of a copy up to date for that submission.
    Piece(Arc<Ticket>, Arc<Shadow>, usize, usize),
}

// SAFETY: the addresses are host lists that stay where they are, untouched
// by the lane, while their ticket says they are being read (`Ticket::leave`
// waits); copies are shared across threads everywhere (`crate::shadow::wide`).
unsafe impl Send for Task {}

static TASKS: (Mutex<VecDeque<Task>>, Condvar) = (Mutex::new(VecDeque::new()), Condvar::new());

/// Since the last frame line: submissions offered, walks done and their
/// microseconds, pieces done, their bytes copied and microseconds, pieces
/// skipped (the lane had the submission, or the switch went off), and what
/// the lane waited: at a section for a piece, and for a walk of a
/// submission it took.
static STATS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const OFFERED: usize = 0;
const WALKS: usize = 1;
const WALK_US: usize = 2;
const PIECES: usize = 3;
const BYTES: usize = 4;
const PIECE_US: usize = 5;
const SKIPPED: usize = 6;
const LANE_WAITED: usize = 7;
const LEAVE_WAITED: usize = 8;

static STARTED: AtomicBool = AtomicBool::new(false);

fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let mut made = 0;
        for i in 0..threads() {
            let spawned = std::thread::Builder::new().name(format!("victory-ahead-{i}")).spawn(|| {
                crate::cores::keep_many_on_fast_cores("victory-ahead");
                loop {
                    let task = {
                        let mut tasks = TASKS.0.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(task) = tasks.pop_front() {
                                break task;
                            }
                            tasks = TASKS.1.wait(tasks).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(task))).is_err() {
                        static ONCE: std::sync::Once = std::sync::Once::new();
                        ONCE.call_once(|| tracing::warn!("a refresh ahead panicked (VICTORY_LANE_AHEAD): left to the lane"));
                    }
                }
            });
            made += usize::from(spawned.is_ok());
        }
        STARTED.store(made > 0, Ordering::Release);
        tracing::info!(threads = made, depth = depth(), "refreshes ahead of the line (VICTORY_LANE_AHEAD)");
    });
}

/// The lane is about to do a submission; `hosts` are the host lists of one
/// behind it that is free to go once what is before it in its queue has
/// gone. Its refreshes are begun beside, once.
pub(crate) fn offer(ticket: &Arc<Ticket>, hosts: impl Iterator<Item = usize>) {
    if ticket.offered.swap(true, Ordering::AcqRel) {
        return;
    }
    start();
    if !STARTED.load(Ordering::Acquire) {
        return;
    }
    let mut hosts: Vec<usize> = hosts.collect();
    hosts.sort_unstable();
    hosts.dedup();
    STATS[OFFERED].fetch_add(1, Ordering::Relaxed);
    TASKS.0.lock().unwrap_or_else(|e| e.into_inner()).push_back(Task::Walk(ticket.clone(), hosts));
    TASKS.1.notify_one();
}

fn run(task: Task) {
    match task {
        Task::Walk(ticket, hosts) => {
            if !ticket.begin_walk() {
                return;
            }
            // (However the reading ends, the lane may take the lists.)
            struct Done<'a>(&'a Ticket);
            impl Drop for Done<'_> {
                fn drop(&mut self) {
                    self.0.walked();
                }
            }
            let began = std::time::Instant::now();
            let mut copies: ByCopy<Arc<Shadow>> = ByCopy::default();
            let spans = {
                let _done = Done(&ticket);
                let _walk = crate::timeline::span("ahead: a waiting submission's refreshes");
                let mut refreshes = Vec::new();
                for &host in &hosts {
                    // SAFETY: the ticket is being walked: the lane waits for
                    // that before it takes the lists out of the line
                    // (`Ticket::leave`), and nothing else touches them there.
                    let list = unsafe { &*(host as *const HostList) };
                    for step in &list.deferred().copies {
                        if let Step::Refresh(shadow, at, len) = step {
                            let key = std::sync::Arc::as_ptr(shadow) as usize;
                            copies.entry(key).or_insert_with(|| shadow.clone());
                            refreshes.push((key, *at, *at + *len));
                        }
                    }
                }
                spans_of(refreshes.into_iter())
            };
            STATS[WALKS].fetch_add(1, Ordering::Relaxed);
            STATS[WALK_US].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
            let mut tasks = Vec::new();
            for (key, from, to) in spans {
                let Some(shadow) = copies.get(&key) else {
                    continue;
                };
                if !shadow.ahead_ok() {
                    continue;
                }
                tasks.extend(pieces(from, to, PIECE).into_iter().map(|(a, b)| Task::Piece(ticket.clone(), shadow.clone(), a, b)));
            }
            if tasks.is_empty() {
                return;
            }
            let n = tasks.len();
            TASKS.0.lock().unwrap_or_else(|e| e.into_inner()).extend(tasks);
            for _ in 0..n.min(threads()) {
                TASKS.1.notify_one();
            }
        }
        Task::Piece(ticket, shadow, from, to) => {
            if ticket.taken() || !on() {
                STATS[SKIPPED].fetch_add(1, Ordering::Relaxed);
                return;
            }
            let _piece = Piece::begin();
            // (The lane may have taken it while this waited at the gate.)
            if ticket.taken() {
                STATS[SKIPPED].fetch_add(1, Ordering::Relaxed);
                return;
            }
            let began = std::time::Instant::now();
            let _refresh = crate::timeline::span("ahead: a copy's refresh");
            let copied = shadow.update(from, to - from);
            STATS[PIECES].fetch_add(1, Ordering::Relaxed);
            STATS[BYTES].fetch_add(copied as u64, Ordering::Relaxed);
            STATS[PIECE_US].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
    }
}

/// For the frame line.
pub(crate) fn line(frames: f64) {
    if !STARTED.load(Ordering::Acquire) {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Ordering::Relaxed) as f64).collect();
    let ms = |i: usize| s[i] / 1000.0 / frames;
    tracing::info!(
        "refreshes ahead of the line, per frame (VICTORY_LANE_AHEAD{}): {:.1} submissions offered, {:.1} read in {:.2} ms; \
         {:.0} pieces done ({:.1} MB copied, {:.2} ms of the threads beside), {:.0} skipped; the lane waited {:.2} ms at its \
         sections for a piece, {:.2} ms for a reading of lists it took",
        if on() { "" } else { " off" },
        s[OFFERED] / frames,
        s[WALKS] / frames,
        ms(WALK_US),
        s[PIECES] / frames,
        s[BYTES] / 1e6 / frames,
        ms(PIECE_US),
        s[SKIPPED] / frames,
        ms(LANE_WAITED),
        ms(LEAVE_WAITED),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    #[test]
    fn spans_cover_each_copys_refreshes_in_the_order_copies_come() {
        let found = spans_of([(1, 10, 20), (1, 15, 30), (2, 0, 5), (1, 5, 8), (3, 4, 4), (2, 40, 50)].into_iter());
        assert_eq!(found, [(1, 5, 30), (2, 0, 50)], "an empty refresh is none");
    }

    #[test]
    fn pieces_are_cut_on_their_multiples_and_cover_the_range() {
        assert_eq!(pieces(0, 10, 4), [(0, 4), (4, 8), (8, 10)]);
        assert_eq!(pieces(3, 9, 4), [(3, 4), (4, 8), (8, 9)]);
        assert_eq!(pieces(4, 8, 4), [(4, 8)]);
        assert!(pieces(5, 5, 4).is_empty());
        let page = crate::watch::PAGE;
        assert_eq!(PIECE % page, 0, "no page of the watch is cut between pieces");
        for (from, to) in [(page + 7, 3 * PIECE + 5), (0, PIECE), (PIECE - 1, PIECE + 1)] {
            let all = pieces(from, to, PIECE);
            assert_eq!(all.first().unwrap().0, from);
            assert_eq!(all.last().unwrap().1, to);
            assert!(all.windows(2).all(|w| w[0].1 == w[1].0 && w[0].1 % PIECE == 0));
            assert!(all.iter().all(|p| p.1 - p.0 <= PIECE));
        }
    }

    /// The lane waits for a reading of the lists under way; once it has
    /// taken the submission none begins; put back, it can be read again, and
    /// one read stays read.
    #[test]
    fn the_lane_and_the_reading_of_a_submissions_lists_keep_apart() {
        let ticket = Ticket::new();
        assert!(ticket.begin_walk());
        assert!(!ticket.begin_walk(), "one reading at a time");
        let left = Arc::new(AtomicBool::new(false));
        let lane = {
            let (ticket, left) = (ticket.clone(), left.clone());
            std::thread::spawn(move || {
                ticket.leave();
                left.store(true, Ordering::SeqCst);
            })
        };
        std::thread::sleep(Duration::from_millis(30));
        assert!(!left.load(Ordering::SeqCst), "the lane waits while the lists are read");
        ticket.walked();
        lane.join().unwrap();
        assert!(ticket.taken());
        ticket.stay();
        assert!(!ticket.taken());
        assert!(!ticket.begin_walk(), "read once is read");

        let fresh = Ticket::new();
        fresh.leave();
        assert!(!fresh.begin_walk(), "taken: not read");
        fresh.leave();
        fresh.stay();
        assert!(fresh.begin_walk(), "put back unread: it can be read");
        fresh.walked();
        assert!(!fresh.offered.swap(true, Ordering::AcqRel));
        assert!(fresh.offered.swap(true, Ordering::AcqRel), "offered once");
    }

    /// No piece runs inside a section; a section waits for the piece under
    /// way and stops new ones as soon as it is wanted; a wait inside one lets
    /// pieces run and takes it again only when they are done.
    #[test]
    fn pieces_never_run_inside_the_lanes_sections() {
        let gate: &'static Gate = Box::leak(Box::new(Gate::new()));
        // Counts: pieces running, sections held, and breaches seen.
        let counts: &'static [AtomicUsize; 3] = Box::leak(Box::new([const { AtomicUsize::new(0) }; 3]));
        let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        let done: &'static AtomicUsize = Box::leak(Box::new(AtomicUsize::new(0)));
        let helpers: Vec<_> = (0..3)
            .map(|_| {
                std::thread::spawn(move || {
                    while !stop.load(Ordering::SeqCst) {
                        gate.enter_piece();
                        counts[0].fetch_add(1, Ordering::SeqCst);
                        if counts[1].load(Ordering::SeqCst) > 0 {
                            counts[2].fetch_add(1, Ordering::SeqCst);
                        }
                        std::thread::sleep(Duration::from_micros(200));
                        if counts[1].load(Ordering::SeqCst) > 0 {
                            counts[2].fetch_add(1, Ordering::SeqCst);
                        }
                        counts[0].fetch_sub(1, Ordering::SeqCst);
                        gate.leave_piece();
                        done.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for round in 0..40 {
            gate.enter_lane(1);
            counts[1].fetch_add(1, Ordering::SeqCst);
            assert_eq!(counts[0].load(Ordering::SeqCst), 0, "round {round}: a piece inside a section");
            std::thread::sleep(Duration::from_micros(300));
            if round % 4 == 0 {
                // A wait for the relay: the section let go meanwhile.
                counts[1].fetch_sub(1, Ordering::SeqCst);
                gate.leave_lane(1);
                let before = done.load(Ordering::SeqCst);
                let began = std::time::Instant::now();
                while done.load(Ordering::SeqCst) == before && began.elapsed() < Duration::from_secs(5) {
                    std::thread::yield_now();
                }
                assert!(done.load(Ordering::SeqCst) > before, "pieces run while the lane waits");
                gate.enter_lane(1);
                counts[1].fetch_add(1, Ordering::SeqCst);
                assert_eq!(counts[0].load(Ordering::SeqCst), 0, "taken again only when no piece runs");
            }
            // Nested: no wait, no piece.
            gate.enter_lane(1);
            assert_eq!(counts[0].load(Ordering::SeqCst), 0);
            gate.leave_lane(1);
            counts[1].fetch_sub(1, Ordering::SeqCst);
            gate.leave_lane(1);
            std::thread::sleep(Duration::from_micros(300));
        }
        stop.store(true, Ordering::SeqCst);
        helpers.into_iter().for_each(|h| h.join().unwrap());
        assert_eq!(counts[2].load(Ordering::SeqCst), 0, "no piece overlapped a section");
        assert!(done.load(Ordering::SeqCst) > 0);
    }

    /// The thread-local wrappers: a wait inside a section lets it go and
    /// takes it again; outside one it is only the wait.
    #[test]
    fn a_wait_inside_a_section_lets_it_go_and_takes_it_again() {
        assert_eq!(lane_waits(|| HELD.get()), 0);
        let section = section();
        let nested = section_inner_check();
        assert_eq!(nested, 2);
        let lane = GATE.lock().lane;
        assert!(lane >= 1);
        let inside = lane_waits(|| GATE.lock().lane);
        assert_eq!(inside, lane - 1, "let go while waiting");
        assert_eq!(GATE.lock().lane, lane, "taken again after");
        drop(section);
        assert_eq!(HELD.get(), 0);
    }

    fn section_inner_check() -> usize {
        let _inner = section();
        HELD.get()
    }
}
