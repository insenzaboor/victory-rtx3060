//! Title memory by the type the title asked for (`docs/design/memory-types.md`).
//!
//! The title says what each `XMemVirtualAlloc` reservation is in its
//! protection: how the CPU reaches it (the host's low bits, with
//! `PAGE_NOCACHE` 0x200 and `PAGE_WRITECOMBINE` 0x400) and how the GPU does
//! (the `PAGE_GRAPHICS_*` bits 0x800 to 0x40000). The values are the public
//! `winnt.h` ones (windows-sys has them; a test below checks). What they mean
//! for the console's processors is the platform's contract, as the design
//! sets out: one GPU access kind, plus "coherent with the CPU's caches" and
//! "not cached by the GPU"; cache attributes are fixed when the range is
//! reserved; a placeholder's real protection is the one it is replaced with.
//!
//! The reservations are recorded here ([`title_memory_reserved`],
//! [`title_memory_replaced`], [`title_memory_committed`]) while
//! `VICTORY_MEM_TYPES` or `VICTORY_COHERENCY` is on. Ported from the
//! av-exact tree (`930ae1c6a`, `e3722dc5c`). trustno1's tree keeps its own
//! record of write-combined memory for `VICTORY_WC_NO_BACK`
//! (`crate::shadow::title_memory_write_combined`), which this does not
//! replace: with both on, what this leaves undeclared never reaches that
//! switch, and what it still declares (short ranges, pages the CPU wrote
//! lately) that switch may still leave on the card. The layout probe
//! (`VICTORY_PROBE_LAYOUT`, `crate::layout_probe`, from the diagnostics port)
//! classes pages with [`class_of_protect`] too; this file grew from the
//! classification that port brought.
//!
//! # `VICTORY_COHERENCY=1` (off by default)
//!
//! Only what the console's coherency contract guarantees, for private memory
//! (reserved and committed, no other address shows its pages):
//! - **GPU-only** (no CPU access): neither refreshed nor landed, as
//!   `VICTORY_MEM_TYPES=1` does (the CPU can neither write nor read it).
//! - **GPU read-only, GPU execute, no GPU access**: what shaders would write
//!   there is not declared: the GPU's page tables do not let it write.
//! - Everything else (any memory the GPU may write and the CPU may read,
//!   cached or not, coherent or not): the full path. The write-combined cut
//!   of `VICTORY_MEM_TYPES` is a guess about this title, not part of the
//!   contract, and is not taken.
//!
//! Views of physical pages are left alone: their pages show at other
//! addresses too, and the GPU's page-mapping copies give the GPU pages at
//! addresses whose own protection says nothing of it.
//!
//! # `VICTORY_MEM_TYPES` (off by default)
//!
//! - `1`: memory the title reserved and committed at once (private memory),
//!   by its type:
//!   - **GPU-only** (no CPU access, GPU access): never refreshed from title
//!     memory, and what shaders write there is never declared (no snapshot,
//!     no compare, no landing). If the title's CPU touches it anyway, the
//!     fault is taken ([`cpu_touched`]): counted, the reservation made
//!     readable and writable, and from then on it takes the full path.
//!   - **Write-combined**: refreshed as before (uploaded when the title wrote
//!     it). What shaders write there is not declared, so it is not compared
//!     and not landed, except for declared ranges of at most
//!     `VICTORY_MEM_TYPES_KEEP` bytes (1 MiB unless set) and ranges with a
//!     64 KiB page the title's CPU wrote within the last [`CPU_FRAMES`]
//!     frames: those take the full path.
//!   - **GPU read-only**: what shaders would write is not declared (the
//!     console's GPU cannot write it).
//!   - Cached, coherent, uncached, CPU-only: the full path, as before.
//!   - **GPU-uncached** (`PAGE_GRAPHICS_NOCACHE` with GPU write, the title's
//!     64 KiB at `0x42404`): the full path always, write-combined or not:
//!     the GPU's writes reach memory at once there and the CPU may poll it.
//! - `2`: as `1`, and write-combined reservations made without a commit
//!   (views of physical pages in them) as well. Only write-combined: what a
//!   placeholder's protection says of the views mapped in it later is less
//!   sure (the title's 32-bit heap is reserved with no access and written
//!   by its CPU all the same), and the pages of views are shown at other
//!   addresses too.
//!
//! With `VICTORY_AB` naming `VICTORY_MEM_TYPES` (diagnostics builds) the
//! policy turns on and off while the title runs.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, RwLock};

// The protection bits (public `winnt.h`). Not used here:
// `PAGE_GRAPHICS_NOACCESS` (0x800, no GPU access, as none).
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_NOCACHE: u32 = 0x200;
const PAGE_WRITECOMBINE: u32 = 0x400;
const PAGE_GRAPHICS_READONLY: u32 = 0x1000;
const PAGE_GRAPHICS_READWRITE: u32 = 0x2000;
const PAGE_GRAPHICS_EXECUTE: u32 = 0x4000;
const PAGE_GRAPHICS_EXECUTE_READ: u32 = 0x8000;
const PAGE_GRAPHICS_EXECUTE_READWRITE: u32 = 0x1_0000;
const PAGE_GRAPHICS_COHERENT: u32 = 0x2_0000;
const PAGE_GRAPHICS_NOCACHE: u32 = 0x4_0000;
/// The CPU's cache attributes, fixed when a range is reserved.
const CPU_CACHE: u32 = PAGE_NOCACHE | PAGE_WRITECOMBINE;

/// The GPU bits that give the GPU access.
const GPU_ACCESS: u32 = PAGE_GRAPHICS_READONLY
    | PAGE_GRAPHICS_READWRITE
    | PAGE_GRAPHICS_EXECUTE
    | PAGE_GRAPHICS_EXECUTE_READ
    | PAGE_GRAPHICS_EXECUTE_READWRITE;
/// The GPU bits that let the GPU write.
const GPU_WRITE: u32 = PAGE_GRAPHICS_READWRITE | PAGE_GRAPHICS_EXECUTE_READWRITE;

/// What a reservation is, by its protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Class {
    Unknown = 0,
    /// The CPU reaches it; the GPU has no access bit (none, or
    /// `PAGE_GRAPHICS_NOACCESS` alone).
    CpuOnly = 1,
    /// Neither reaches it as reserved (`PAGE_NOACCESS`, no GPU access):
    /// what is mapped there later decides.
    NoAccess = 2,
    /// The CPU has no access; the GPU has.
    GpuOnly = 3,
    /// The CPU reaches it; the GPU may read but not write.
    GpuReadOnly = 4,
    /// Both reach it; the CPU caches it; not coherent.
    Cached = 5,
    /// Both; the CPU caches it; `PAGE_GRAPHICS_COHERENT`.
    Coherent = 6,
    /// Both; the CPU writes through write-combining (`PAGE_WRITECOMBINE`).
    WriteCombined = 7,
    /// Both; the CPU does not cache it (`PAGE_NOCACHE`).
    Uncached = 8,
    /// Both; the GPU may write and does not cache it
    /// (`PAGE_GRAPHICS_NOCACHE`): its writes reach memory at once, whatever
    /// the CPU's side is.
    GpuUncached = 9,
}

pub const CLASSES: usize = 10;
pub const CLASS_NAMES: [&str; CLASSES] = [
    "unknown",
    "CPU only",
    "no access as reserved",
    "GPU only",
    "GPU read-only",
    "cached",
    "cached, coherent",
    "write-combined",
    "uncached",
    "GPU-uncached",
];

impl Class {
    pub fn from_code(code: u8) -> Class {
        match code {
            1 => Class::CpuOnly,
            2 => Class::NoAccess,
            3 => Class::GpuOnly,
            4 => Class::GpuReadOnly,
            5 => Class::Cached,
            6 => Class::Coherent,
            7 => Class::WriteCombined,
            8 => Class::Uncached,
            9 => Class::GpuUncached,
            _ => Class::Unknown,
        }
    }
}

/// The class of a console protection.
pub fn class_of_protect(protect: u32) -> Class {
    let cpu_none = protect & 0xff == PAGE_NOACCESS || protect & 0xff == 0;
    let gpu = protect & GPU_ACCESS != 0;
    match (cpu_none, gpu) {
        (true, false) => Class::NoAccess,
        (true, true) => Class::GpuOnly,
        (false, false) => Class::CpuOnly,
        (false, true) if protect & GPU_WRITE == 0 => Class::GpuReadOnly,
        // Before the CPU's attributes: GPU writes there are not held in a
        // GPU cache, so the CPU may see them without any flush or fence.
        _ if protect & PAGE_GRAPHICS_NOCACHE != 0 => Class::GpuUncached,
        _ if protect & PAGE_WRITECOMBINE != 0 => Class::WriteCombined,
        _ if protect & PAGE_NOCACHE != 0 => Class::Uncached,
        _ if protect & PAGE_GRAPHICS_COHERENT != 0 => Class::Coherent,
        _ => Class::Cached,
    }
}

/// Whether a console protection gives the GPU any access (read, write or
/// execute; `PAGE_GRAPHICS_NOACCESS` and the two modifiers alone do not).
pub fn gpu_access(protect: u32) -> bool {
    protect & GPU_ACCESS != 0
}

// ------------------------------------------------- XMem and XALLOC codes

/// The fields of `XMemVirtualAlloc`'s XMem flags (the platform's values).
pub mod xmem_flags {
    /// Bit 0: memory of the title (always set by the title).
    pub const CPU: u64 = 0x1;
    /// Bit 1: mapped in the GPU's page tables (`XMEM_GRAPHICS` is bits 0-1).
    pub const GRAPHICS_BIT: u64 = 0x2;
    /// Bit 2: an address below 4 GiB (with bits 0-1: 32-bit graphics memory).
    pub const ADDRESS_32BIT_BIT: u64 = 0x4;
    /// Charged to the tools partition.
    pub const TOOL: u64 = 0x10;
    /// A reservation for physical-page mappings.
    pub const MAPPABLE: u64 = 0x20;
    /// A 2 MiB aligned address.
    pub const ALIGN_2MB: u64 = 0x40;
    /// The bandwidth class (bits 7-9; only on consoles with two kinds of
    /// memory, ignored elsewhere): 1 standard required, 3 standard
    /// preferred, 5 GPU-optimal required, 7 GPU-optimal preferred.
    pub const BANDWIDTH_SHIFT: u32 = 7;
    pub const BANDWIDTH_MASK: u64 = 0x7 << BANDWIDTH_SHIFT;
    /// The address-bit limit (bits 12-14): `v` restricts to `47 - v` bits.
    pub const ADDRESS_BITS_SHIFT: u32 = 12;
    /// A four-character tag in the upper 24 bits.
    pub const TAG_SHIFT: u32 = 40;

    pub fn graphics(flags: u64) -> bool {
        flags & GRAPHICS_BIT != 0
    }

    pub fn mappable(flags: u64) -> bool {
        flags & MAPPABLE != 0
    }

    /// The highest address bit count the flags allow, if they limit it.
    pub fn address_bits(flags: u64) -> Option<u32> {
        match (flags >> ADDRESS_BITS_SHIFT & 7) as u32 {
            0 => None,
            v => Some(47 - v),
        }
    }

    /// The bandwidth field's name.
    pub fn bandwidth_name(flags: u64) -> &'static str {
        match (flags & BANDWIDTH_MASK) >> BANDWIDTH_SHIFT {
            0 => "default",
            1 => "standard required",
            3 => "standard preferred",
            5 => "GPU-optimal required",
            7 => "GPU-optimal preferred",
            _ => "invalid",
        }
    }
}

/// The memory-type field of `XMemAlloc` attributes (bits 29 to 32). The
/// other fields: object type bits 0-13, page size 14-15 (4 KiB, 64 KiB,
/// 2 MiB), allocator id 16-23, alignment as log2 24-28 (0: any), and bit
/// 33 for an address below 4 GiB.
pub fn xalloc_memory_type(attributes: u64) -> u8 {
    (attributes >> 29 & 0xf) as u8
}

/// The console protection the system's allocator gives `XMemAlloc` memory
/// of memory type `code`, and whether it is graphics memory (in the GPU's
/// page tables); `None` for codes the system refuses. The physical types
/// (7 to 9) are pinned pages the GPU does not reach.
pub fn xalloc_protection(code: u8) -> Option<(u32, bool)> {
    const RW: u32 = PAGE_READWRITE;
    const WC: u32 = PAGE_WRITECOMBINE;
    Some(match code {
        0 => (RW, false),
        1 => (RW | WC | PAGE_GRAPHICS_READWRITE, true),
        2 => (RW | WC | PAGE_GRAPHICS_READONLY, true),
        3 => (RW | PAGE_GRAPHICS_COHERENT | PAGE_GRAPHICS_READWRITE, true),
        4 => (RW | PAGE_GRAPHICS_READONLY, true),
        5 => (RW | WC | PAGE_GRAPHICS_NOCACHE | PAGE_GRAPHICS_EXECUTE_READWRITE, true),
        6 => (RW | PAGE_GRAPHICS_EXECUTE_READWRITE | PAGE_GRAPHICS_NOCACHE | PAGE_GRAPHICS_COHERENT, true),
        7 => (RW, false),
        8 => (RW | WC, false),
        9 => (RW | PAGE_NOCACHE, false),
        0xa => (RW | PAGE_GRAPHICS_COHERENT | PAGE_GRAPHICS_NOCACHE | PAGE_GRAPHICS_READWRITE, true),
        0xb => (RW | PAGE_GRAPHICS_EXECUTE_READ, true),
        0xc => (RW | WC | PAGE_GRAPHICS_EXECUTE_READWRITE, true),
        _ => return None,
    })
}

/// A short name of `XMemAlloc` memory type `code`.
pub fn xalloc_type_name(code: u8) -> &'static str {
    match code {
        0 => "CPU heap, cached",
        1 => "graphics, write-combined",
        2 => "graphics, write-combined, GPU read-only",
        3 => "graphics, cached, coherent",
        4 => "graphics, cached, not coherent, GPU read-only",
        5 => "command buffer, write-combined",
        6 => "command buffer, cached",
        7 => "physical, cached (no GPU)",
        8 => "physical, write-combined (no GPU)",
        9 => "physical, uncached (no GPU)",
        0xa => "graphics, GPU-uncached",
        0xb => "shader code",
        0xc => "indirect arguments, write-combined",
        _ => "invalid",
    }
}

/// What the policy does with a class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Path {
    /// Refreshed, declared, compared, landed: as before.
    Full,
    /// Refreshed; shader writes stay on the card.
    NoLanding,
    /// Neither refreshed nor landed.
    CardOnly,
}

/// The switches' levels as they act now: `VICTORY_MEM_TYPES` (0 to 2) and
/// `VICTORY_COHERENCY` (on or not).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Policy {
    pub(crate) types: u8,
    pub(crate) contract: bool,
}

impl Policy {
    pub(crate) const OFF: Policy = Policy { types: 0, contract: false };

    #[cfg(test)]
    pub(crate) fn types(level: u8) -> Policy {
        Policy { types: level, contract: false }
    }

    #[cfg(test)]
    pub(crate) fn contract() -> Policy {
        Policy { types: 0, contract: true }
    }

    fn any(self) -> bool {
        self.types > 0 || self.contract
    }
}

/// The path of a reservation of `class`, `committed` when it was made,
/// under `policy`: the most either switch leaves out.
pub(crate) fn path_of(class: Class, committed: bool, policy: Policy) -> Path {
    let types = match class {
        _ if policy.types == 0 => Path::Full,
        Class::GpuOnly if committed => Path::CardOnly,
        Class::GpuReadOnly if committed => Path::NoLanding,
        Class::WriteCombined if committed || policy.types >= 2 => Path::NoLanding,
        _ => Path::Full,
    };
    types.max(if policy.contract { contract_path(class, committed) } else { Path::Full })
}

/// What the console's coherency contract alone lets go, for private memory
/// (`committed`): the CPU can neither write nor read GPU-only memory, and
/// the GPU cannot write memory without a GPU write bit. Views: nothing
/// (their pages show elsewhere, and page-mapping copies hand the GPU pages
/// at addresses whose protection does not say so).
pub(crate) fn contract_path(class: Class, committed: bool) -> Path {
    match class {
        _ if !committed => Path::Full,
        Class::GpuOnly => Path::CardOnly,
        Class::GpuReadOnly | Class::CpuOnly => Path::NoLanding,
        _ => Path::Full,
    }
}

// ------------------------------------------------------------ switches

/// 0 not asked yet, else the level plus one.
static LEVEL: AtomicU8 = AtomicU8::new(0);
/// `VICTORY_COHERENCY`: 0 not asked yet, 1 off, 2 on.
static CONTRACT: AtomicU8 = AtomicU8::new(0);

/// `VICTORY_COHERENCY=1`: the contract's cuts ([`contract_path`]).
pub(crate) fn contract_level() -> bool {
    match CONTRACT.load(Relaxed) {
        0 => contract_init(),
        n => n == 2,
    }
}

#[cold]
fn contract_init() -> bool {
    let on = std::env::var("VICTORY_COHERENCY").is_ok_and(|v| v.trim() == "1");
    if CONTRACT.compare_exchange(0, 1 + u8::from(on), Relaxed, Relaxed).is_ok() && on {
        tracing::warn!(
            "VICTORY_COHERENCY=1: private title memory by the console's coherency contract: GPU-only memory is neither \
             refreshed nor landed, what shaders would write to memory the GPU cannot write is not declared; the coherency \
             points the title asks for are counted"
        );
    }
    CONTRACT.load(Relaxed) == 2
}

/// The policy acting now: the levels set and, with the in-run A/B, their
/// phases.
pub(crate) fn policy() -> Policy {
    let mut p = Policy { types: level(), contract: contract_level() };
    #[cfg(all(windows, feature = "diagnostics"))]
    {
        if p.types > 0 && crate::ab::pick("VICTORY_MEM_TYPES") == Some(false) {
            p.types = 0;
        }
        if p.contract && crate::ab::pick("VICTORY_COHERENCY") == Some(false) {
            p.contract = false;
        }
    }
    p
}

/// `VICTORY_MEM_TYPES`: 0 (off), 1 or 2.
pub(crate) fn level() -> u8 {
    match LEVEL.load(Relaxed) {
        0 => init(),
        n => n - 1,
    }
}

#[cold]
fn init() -> u8 {
    let level = parse_level(std::env::var("VICTORY_MEM_TYPES").ok().as_deref());
    if LEVEL
        .compare_exchange(0, level + 1, Relaxed, Relaxed)
        .is_ok()
        && level > 0
    {
        tracing::warn!(
            "VICTORY_MEM_TYPES={level}: title memory by its type: GPU-only private memory is neither refreshed nor \
             landed, what shaders write to write-combined {} and GPU read-only memory stays on the card (declared \
             ranges of at most {} bytes and pages the CPU wrote lately excepted)",
            if level >= 2 {
                "memory (private, and views)"
            } else {
                "private memory"
            },
            keep()
        );
    }
    LEVEL.load(Relaxed) - 1
}

fn parse_level(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    }
}

/// Whether either policy may act at all (set for the run).
fn set() -> bool {
    level() > 0 || contract_level()
}

/// `VICTORY_MEM_TYPES_KEEP`: write-combined ranges of at most this many
/// bytes are still declared (and landed).
fn keep() -> usize {
    static KEEP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *KEEP.get_or_init(|| {
        std::env::var("VICTORY_MEM_TYPES_KEEP")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(1 << 20)
    })
}

/// How long a page the title's CPU wrote keeps write-combined declarations
/// over it on the full path: about ten seconds (as `VICTORY_LAND_NOT`).
pub(crate) const CPU_FRAMES: u64 = 300;

// --------------------------------------------------------- reservations

/// A reservation the runtime made for the title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Reserved {
    pub(crate) len: usize,
    /// The console protection the title asked for.
    pub(crate) protect: u32,
    /// Committed when it was reserved (private memory), not a placeholder or
    /// a reservation committed later.
    pub(crate) committed: bool,
}

type Map = BTreeMap<usize, Reserved>;

static RESERVATIONS: RwLock<Map> = RwLock::new(BTreeMap::new());

fn reservations() -> std::sync::RwLockReadGuard<'static, Map> {
    RESERVATIONS.read().unwrap_or_else(|e| e.into_inner())
}

/// Whether reservations are recorded.
fn recording() -> bool {
    set() || later_landings() || page_map_gpu_only_asked()
}

/// `VICTORY_PAGE_MAP_GPU_ONLY` (the runtime's page-mapping copies) needs to
/// know where the CPU has no access ([`cpu_cannot_reach`]): asked by the
/// variable, or named in `VICTORY_AB`.
fn page_map_gpu_only_asked() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        let named = std::env::var("VICTORY_AB").is_ok_and(|v| v.split(',').any(|s| s.trim() == "VICTORY_PAGE_MAP_GPU_ONLY"));
        named || std::env::var("VICTORY_PAGE_MAP_GPU_ONLY").is_ok_and(|v| v.trim() == "1")
    })
}

/// Whether all of `[at, at + len)` lies in one recorded reservation whose
/// CPU half is no access (`PAGE_NOACCESS`, or none): on the console the
/// title's CPU can neither read nor write there, whatever is mapped. The
/// target of the GPU's page-mapping copies is such memory (`0x801`).
pub fn cpu_cannot_reach(at: usize, len: usize) -> bool {
    holding(&reservations(), (at, at.saturating_add(len)))
        .is_some_and(|(_, r)| matches!(class_of_protect(r.protect), Class::NoAccess | Class::GpuOnly))
}

/// `VICTORY_LAND_DEFERRED` (`crate::landdefer`) needs to know where the GPU
/// does not cache: there what shaders write lands at once.
#[cfg(windows)]
fn later_landings() -> bool {
    crate::landdefer::asked()
}

#[cfg(not(windows))]
fn later_landings() -> bool {
    false
}

/// The runtime reserved `[at, at + len)` for the title with the console
/// protection `protect`; `committed`: and committed it at once. A
/// reservation recorded before over any of it is gone (the system gave the
/// addresses again).
pub fn title_memory_reserved(at: usize, len: usize, protect: u32, committed: bool) {
    if !recording() || at == 0 || len == 0 {
        return;
    }
    let mut map = RESERVATIONS.write().unwrap_or_else(|e| e.into_inner());
    record(
        &mut map,
        at,
        Reserved {
            len,
            protect,
            committed,
        },
    );
}

/// The title replaced `[at, at + len)` of a placeholder with a real
/// reservation (`committed`: and committed it) of protection `protect`. A
/// placeholder's own protection says nothing (it is always no access); the
/// replacement's is the one its pages have. Whatever was recorded over the
/// range keeps its parts outside it.
pub fn title_memory_replaced(at: usize, len: usize, protect: u32, committed: bool) {
    if !recording() || at == 0 || len == 0 {
        return;
    }
    let mut map = RESERVATIONS.write().unwrap_or_else(|e| e.into_inner());
    record_within(&mut map, at, Reserved { len, protect, committed });
}

/// The title committed `[at, at + len)` of a reservation it made before,
/// with protection `protect`. The CPU's cache attributes stay those of the
/// reservation (the console keeps them and ignores a commit's); the access
/// bits are the commit's. Recorded as views are (not private memory as
/// reserved: the reservation may have been a mapping target).
pub fn title_memory_committed(at: usize, len: usize, protect: u32) {
    if !recording() || at == 0 || len == 0 {
        return;
    }
    let mut map = RESERVATIONS.write().unwrap_or_else(|e| e.into_inner());
    let protect = commit_protect(&map, at, len, protect);
    record_within(&mut map, at, Reserved { len, protect, committed: false });
}

/// The protection a commit of `[at, at + len)` with `protect` gives: the
/// CPU's cache attributes of the reservation holding it, if one is known.
fn commit_protect(map: &Map, at: usize, len: usize, protect: u32) -> u32 {
    match holding(map, (at, at.saturating_add(len))) {
        Some((_, r)) => protect & !CPU_CACHE | r.protect & CPU_CACHE,
        None => protect,
    }
}

/// The title released the reservation at `at`.
pub fn title_memory_released(at: usize) {
    if !recording() {
        return;
    }
    RESERVATIONS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&at);
    undemote(at);
}

fn record(map: &mut Map, at: usize, r: Reserved) {
    let end = at.saturating_add(r.len);
    let stale: Vec<usize> = map
        .range(..end)
        .rev()
        .take_while(|(base, old)| base.saturating_add(old.len) > at)
        .map(|(&base, _)| base)
        .collect();
    for base in stale {
        map.remove(&base);
        undemote(base);
    }
    map.insert(at, r);
}

/// Records `r` at `at` over part of what is recorded: the records it
/// overlaps keep their parts before and after it.
fn record_within(map: &mut Map, at: usize, r: Reserved) {
    let end = at.saturating_add(r.len);
    let over: Vec<(usize, Reserved)> = map
        .range(..end)
        .rev()
        .take_while(|(base, old)| base.saturating_add(old.len) > at)
        .map(|(&base, &old)| (base, old))
        .collect();
    for (base, old) in over {
        map.remove(&base);
        if base < at {
            map.insert(base, Reserved { len: at - base, ..old });
        }
        let old_end = base.saturating_add(old.len);
        if old_end > end {
            map.insert(end, Reserved { len: old_end - end, ..old });
        }
    }
    map.insert(at, r);
}

/// The reservation `[from, to)` lies wholly in, with its base.
fn holding(map: &Map, (from, to): (usize, usize)) -> Option<(usize, Reserved)> {
    // Seeking from the exclusive end also finds a reservation beginning
    // inside the range.
    if from >= to {
        return None;
    }
    let (&base, &r) = map.range(..to).next_back()?;
    (base <= from && base.checked_add(r.len).is_some_and(|end| to <= end)).then_some((base, r))
}

/// Whether any of `[from, to)` lies in a recorded reservation of memory the
/// GPU does not cache (`PAGE_GRAPHICS_NOCACHE` with GPU write access): what
/// the GPU writes there the CPU may see with no write-back and no fence.
pub(crate) fn gpu_uncached_in(from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    reservations()
        .range(..to)
        .rev()
        .take_while(|(base, r)| base.saturating_add(r.len) > from)
        .any(|(_, r)| class_of_protect(r.protect) == Class::GpuUncached)
}

/// Whether `[from, to)` lies wholly in one recorded write-combined
/// reservation (what av-exact's `VICTORY_SKIP_WC_BACK` asks; kept for its
/// tests of the map). Memory the GPU does not cache
/// (`PAGE_GRAPHICS_NOCACHE`) is not counted, write-combined or not: the
/// GPU's writes reach memory there at once, and the CPU may poll it.
#[cfg(test)]
fn wc_in(map: &Map, range: (usize, usize)) -> bool {
    holding(map, range)
        .is_some_and(|(_, r)| r.protect & PAGE_WRITECOMBINE != 0 && r.protect & PAGE_GRAPHICS_NOCACHE == 0)
}

// ------------------------------------------- GPU-only, touched by the CPU

/// GPU-only reservations the title's CPU touched, by base (0: free).
const DEMOTED_MOST: usize = 64;
static DEMOTED: [AtomicUsize; DEMOTED_MOST] = [const { AtomicUsize::new(0) }; DEMOTED_MOST];

fn demoted(base: usize) -> bool {
    DEMOTED.iter().any(|d| d.load(Relaxed) == base)
}

/// Notes `base` as touched; false if there is no room (the reservation is
/// then not opened, and the fault goes on as before).
fn demote(base: usize) -> bool {
    demoted(base)
        || DEMOTED
            .iter()
            .any(|d| d.compare_exchange(0, base, Relaxed, Relaxed).is_ok())
}

fn undemote(base: usize) {
    for d in &DEMOTED {
        let _ = d.compare_exchange(base, 0, Relaxed, Relaxed);
    }
}

/// The path of `[from, to)` as the map says, a GPU-only reservation the CPU
/// touched taking the full path.
fn path_in(map: &Map, range: (usize, usize), policy: Policy) -> (Path, Class) {
    match holding(map, range) {
        Some((base, r)) => {
            let class = class_of_protect(r.protect);
            let path = path_of(class, r.committed, policy);
            if path == Path::CardOnly && demoted(base) {
                (Path::Full, class)
            } else {
                (path, class)
            }
        }
        None => (Path::Full, Class::Unknown),
    }
}

/// In the fault handler: the title's CPU read or wrote `at`, which faulted
/// and is no guard of ours. If it lies in GPU-only private memory the
/// policy left alone, that reservation is made readable and writable and
/// takes the full path from now on; counted. True if the access can be
/// made again. Allocates nothing and waits for no lock.
#[cfg(windows)]
pub(crate) fn cpu_touched(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    // (Not `level()`, which may read the environment the first time.)
    let policy = Policy {
        types: LEVEL.load(Relaxed).saturating_sub(1),
        contract: CONTRACT.load(Relaxed) == 2,
    };
    if !policy.any() {
        return false;
    }
    let Ok(map) = RESERVATIONS.try_read() else {
        return false;
    };
    let Some((base, r)) = holding(&map, (at, at.saturating_add(1))) else {
        return false;
    };
    if path_of(class_of_protect(r.protect), r.committed, policy) != Path::CardOnly || !demote(base) {
        return false;
    }
    drop(map);
    let mut old = 0;
    // SAFETY: a reservation the runtime made for the title, committed whole.
    let opened = unsafe { VirtualProtect(base as *const _, r.len, PAGE_READWRITE, &mut old) } != 0;
    if opened {
        count(stat::TOUCHED, 1);
    }
    opened
}

// ------------------------------------------------- the CPU's late writes

/// Write-combined pages (64 KiB) the refreshes found written: page -> (the
/// write-watch number of the write, the frame it was first seen in).
static LATELY: Mutex<BTreeMap<usize, (u64, u64)>> = Mutex::new(BTreeMap::new());

const PAGE_SHIFT: u32 = 16;

/// A refresh of `[from, to)` found `written` (64 KiB pages and the number
/// of their last write); `whole`: it copied all of the range (not watched).
/// Write-combined pages noted with a newer write than seen before count as
/// written by the CPU now.
pub(crate) fn cpu_refreshed(from: usize, to: usize, written: &[(usize, u64)], whole: bool) {
    if level() == 0 || from >= to {
        return;
    }
    let lvl = Policy { types: level(), contract: false };
    {
        let map = reservations();
        if path_in(&map, (from, to), lvl) != (Path::NoLanding, Class::WriteCombined) {
            return;
        }
    }
    let now = crate::frame::current();
    let mut lately = LATELY.lock().unwrap_or_else(|e| e.into_inner());
    if whole {
        for page in from >> PAGE_SHIFT..=(to - 1) >> PAGE_SHIFT {
            lately.insert(page, (u64::MAX, now));
        }
        return;
    }
    note_written(&mut lately, written, now);
}

fn note_written(lately: &mut BTreeMap<usize, (u64, u64)>, written: &[(usize, u64)], now: u64) {
    for &(page, number) in written {
        match lately.get_mut(&page) {
            Some(seen) if seen.0 >= number => {}
            Some(seen) => *seen = (number, now),
            None => {
                lately.insert(page, (number, now));
            }
        }
    }
}

/// Whether a page of `[from, to)` was written by the CPU within
/// [`CPU_FRAMES`] of `now`.
fn written_lately(lately: &BTreeMap<usize, (u64, u64)>, from: usize, to: usize, now: u64) -> bool {
    from < to
        && lately
            .range(from >> PAGE_SHIFT..=(to - 1) >> PAGE_SHIFT)
            .any(|(_, &(_, frame))| now.saturating_sub(frame) <= CPU_FRAMES)
}

// --------------------------------------------------------- the decisions

/// What becomes of a declared shader write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Declared {
    /// Declared as before.
    Full,
    /// Write-combined, declared: short enough to be read back.
    KeptSmall,
    /// Write-combined, declared: the CPU wrote a page of it lately.
    KeptCpu,
    /// Not declared: stays on the card.
    Left(Class),
}

fn decide(
    map: &Map,
    lately: &BTreeMap<usize, (u64, u64)>,
    range: (usize, usize),
    now: u64,
    policy: Policy,
    keep: usize,
) -> Declared {
    match path_in(map, range, policy) {
        (Path::Full, _) => Declared::Full,
        (_, Class::WriteCombined) if range.1 - range.0 <= keep => Declared::KeptSmall,
        (_, Class::WriteCombined) if written_lately(lately, range.0, range.1, now) => {
            Declared::KeptCpu
        }
        (_, class) => Declared::Left(class),
    }
}

/// What becomes of shaders' writes to `[from, to)`, now.
pub(crate) fn declared(from: usize, to: usize) -> Declared {
    if !set() {
        return Declared::Full;
    }
    let policy = policy();
    if policy == Policy::OFF {
        return Declared::Full;
    }
    let map = reservations();
    let lately = LATELY.lock().unwrap_or_else(|e| e.into_inner());
    let d = decide(
        &map,
        &lately,
        (from, to),
        crate::frame::current(),
        policy,
        keep(),
    );
    drop(lately);
    drop(map);
    let bytes = (to - from) as u64;
    match d {
        Declared::Full => {}
        Declared::KeptSmall => count(stat::KEPT_SMALL, 1),
        Declared::KeptCpu => count(stat::KEPT_CPU, 1),
        Declared::Left(class) => {
            let at = match class {
                Class::GpuOnly => stat::LEFT_GPU,
                Class::GpuReadOnly | Class::CpuOnly => stat::LEFT_RO,
                _ => stat::LEFT_WC,
            };
            count(at, 1);
            count(at + 1, bytes);
            let n = STATS[stat::LEFT_WC].load(Relaxed)
                + STATS[stat::LEFT_GPU].load(Relaxed)
                + STATS[stat::LEFT_RO].load(Relaxed);
            if n.is_power_of_two() && n >= 64 {
                say();
            }
        }
    }
    d
}

/// Whether a refresh of `[from, to)` is left out: GPU-only private memory
/// the CPU never touched.
pub(crate) fn refresh_skipped(from: usize, to: usize) -> bool {
    if !set() {
        return false;
    }
    let policy = policy();
    if policy == Policy::OFF {
        return false;
    }
    let skipped = path_in(&reservations(), (from, to), policy).0 == Path::CardOnly;
    if skipped {
        count(stat::REFRESH_SKIPPED, 1);
        count(stat::REFRESH_SKIPPED_BYTES, (to - from) as u64);
    }
    skipped
}

/// Shaders of `list` write `[address, address + len)` of `shadow`: declared
/// as before ([`crate::shadow::Shadow::gpu_writes`]), unless the policy
/// leaves what they write on the card.
#[cfg(windows)]
pub(crate) fn shader_writes(
    shadow: &std::sync::Arc<crate::shadow::Shadow>,
    list: &crate::host::HostList,
    address: u64,
    len: u64,
) {
    if set() && !shadow.in_place() {
        let n = len.min(shadow.left(address));
        if n > 0
            && matches!(
                declared(address as usize, (address + n) as usize),
                Declared::Left(_)
            )
        {
            // What the card holds is newer than title memory: copies of title
            // memory made on the card read the copy (`host::place`).
            shadow.written_on_card();
            return;
        }
    }
    shadow.gpu_writes(list, address, len);
}

// ---------------------------------------------------------- the numbers

pub(crate) mod stat {
    /// Declarations left out (count, bytes): write-combined, GPU-only, GPU
    /// read-only.
    pub(crate) const LEFT_WC: usize = 0;
    pub(crate) const LEFT_GPU: usize = 2;
    pub(crate) const LEFT_RO: usize = 4;
    /// Write-combined declarations kept: small, the CPU wrote lately.
    pub(crate) const KEPT_SMALL: usize = 6;
    pub(crate) const KEPT_CPU: usize = 7;
    /// Refreshes of GPU-only memory left out, and their bytes.
    pub(crate) const REFRESH_SKIPPED: usize = 8;
    pub(crate) const REFRESH_SKIPPED_BYTES: usize = 9;
    /// GPU-only reservations the CPU touched.
    pub(crate) const TOUCHED: usize = 10;
    pub(crate) const N: usize = 11;
}

static STATS: [AtomicU64; stat::N] = [const { AtomicU64::new(0) }; stat::N];
/// Touches said so far.
static TOUCHED_SAID: AtomicU64 = AtomicU64::new(0);

fn count(at: usize, n: u64) {
    STATS[at].fetch_add(n, Relaxed);
}

/// The counters since the start.
pub(crate) fn stats() -> [u64; stat::N] {
    std::array::from_fn(|i| STATS[i].load(Relaxed))
}

/// The line of the counters.
pub(crate) fn line(s: &[u64; stat::N]) -> String {
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    format!(
        "VICTORY_MEM_TYPES/VICTORY_COHERENCY: shader-written ranges left on the card: write-combined {} ({:.1} MB), \
         GPU-only {} ({:.1} MB), GPU read-only or no GPU access {} ({:.1} MB); write-combined ranges kept, short {}, written by the CPU lately {}; refreshes of \
         GPU-only memory left out {} ({:.1} MB); GPU-only reservations the CPU touched {}",
        s[stat::LEFT_WC],
        mb(s[stat::LEFT_WC + 1]),
        s[stat::LEFT_GPU],
        mb(s[stat::LEFT_GPU + 1]),
        s[stat::LEFT_RO],
        mb(s[stat::LEFT_RO + 1]),
        s[stat::KEPT_SMALL],
        s[stat::KEPT_CPU],
        s[stat::REFRESH_SKIPPED],
        mb(s[stat::REFRESH_SKIPPED_BYTES]),
        s[stat::TOUCHED],
    )
}

fn say() {
    let s = stats();
    tracing::info!("{} (since the start)", line(&s));
    // Touches are counted in the fault handler, which says nothing.
    let touched = s[stat::TOUCHED];
    if TOUCHED_SAID.swap(touched, Relaxed) < touched {
        tracing::warn!(
            "VICTORY_MEM_TYPES: the title's CPU touched {touched} GPU-only reservations so far; each takes the full path \
             now, and what shaders wrote there before is not in title memory"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;

    #[cfg(windows)]
    #[test]
    fn the_bits_are_the_public_ones() {
        use windows_sys::Win32::System::Memory as m;
        assert_eq!(PAGE_NOACCESS, m::PAGE_NOACCESS);
        assert_eq!(PAGE_NOCACHE, m::PAGE_NOCACHE);
        assert_eq!(PAGE_WRITECOMBINE, m::PAGE_WRITECOMBINE);
        assert_eq!(0x800, m::PAGE_GRAPHICS_NOACCESS);
        assert_eq!(PAGE_GRAPHICS_READONLY, m::PAGE_GRAPHICS_READONLY);
        assert_eq!(PAGE_GRAPHICS_READWRITE, m::PAGE_GRAPHICS_READWRITE);
        assert_eq!(PAGE_GRAPHICS_EXECUTE, m::PAGE_GRAPHICS_EXECUTE);
        assert_eq!(PAGE_GRAPHICS_EXECUTE_READ, m::PAGE_GRAPHICS_EXECUTE_READ);
        assert_eq!(
            PAGE_GRAPHICS_EXECUTE_READWRITE,
            m::PAGE_GRAPHICS_EXECUTE_READWRITE
        );
        assert_eq!(PAGE_GRAPHICS_COHERENT, m::PAGE_GRAPHICS_COHERENT);
        assert_eq!(PAGE_GRAPHICS_NOCACHE, m::PAGE_GRAPHICS_NOCACHE);
        assert_eq!(PAGE_READWRITE, m::PAGE_READWRITE);
    }

    #[test]
    fn memory_the_gpu_does_not_cache_always_takes_the_full_path() {
        // The title's 64 KiB at 0x998700000: write-combined for the CPU, not
        // cached by the GPU.
        let base = 0x9_9870_0000usize;
        let map = map_of(&[(base, 0x10000, 0x42404, true), (base + 0x10000, 4 * MIB, 0x2404, true)]);
        let lately = BTreeMap::new();
        for policy in [Policy::types(1), Policy::types(2), Policy::contract()] {
            assert_eq!(path_in(&map, (base, base + 0x10000), policy), (Path::Full, Class::GpuUncached));
            assert_eq!(decide(&map, &lately, (base, base + 0x10000), 0, policy, 0), Declared::Full);
        }
        // `VICTORY_SKIP_WC_BACK` does not count it as write-combined.
        assert!(!wc_in(&map, (base, base + 0x1000)));
        assert!(wc_in(&map, (base + 0x10000, base + 0x20000)));
        // The command-buffer and fence types are GPU-uncached too.
        for code in [5, 6, 0xa] {
            assert_eq!(class_of_protect(xalloc_protection(code).unwrap().0), Class::GpuUncached, "type {code}");
        }
    }

    #[test]
    fn the_contract_alone_cuts_only_what_neither_side_can_see() {
        let c = Policy::contract();
        assert_eq!(path_of(Class::GpuOnly, true, c), Path::CardOnly);
        assert_eq!(path_of(Class::GpuReadOnly, true, c), Path::NoLanding);
        assert_eq!(path_of(Class::CpuOnly, true, c), Path::NoLanding, "the GPU cannot write it");
        for class in [Class::WriteCombined, Class::Coherent, Class::Cached, Class::Uncached, Class::GpuUncached] {
            assert_eq!(path_of(class, true, c), Path::Full, "{class:?}: the CPU may read what the GPU wrote");
        }
        for class in [Class::GpuOnly, Class::GpuReadOnly, Class::CpuOnly, Class::NoAccess] {
            assert_eq!(path_of(class, false, c), Path::Full, "{class:?} views: pages show elsewhere");
        }
        // Both switches: the most either leaves out.
        let both = Policy { types: 2, contract: true };
        assert_eq!(path_of(Class::WriteCombined, false, both), Path::NoLanding);
        assert_eq!(path_of(Class::CpuOnly, true, both), Path::NoLanding);
        assert_eq!(path_of(Class::GpuOnly, true, both), Path::CardOnly);
        assert_eq!(path_of(Class::GpuOnly, true, Policy::OFF), Path::Full);
        // A declared write to private GPU read-only memory is left, of any
        // length; to write-combined memory under the contract alone it is not.
        let base = 0xa_0000_0000usize;
        let map = map_of(&[(base, 64 * MIB, 0x1004, true), (base + 64 * MIB, 64 * MIB, 0x2404, true)]);
        let lately = BTreeMap::new();
        assert_eq!(decide(&map, &lately, (base, base + 32 * MIB), 0, c, MIB), Declared::Left(Class::GpuReadOnly));
        assert_eq!(decide(&map, &lately, (base + 64 * MIB, base + 96 * MIB), 0, c, MIB), Declared::Full);
    }

    #[test]
    fn xalloc_memory_types_have_the_platform_s_protections() {
        assert_eq!(xalloc_memory_type(3 << 29 | 7 << 24 | 128 << 16), 3);
        assert_eq!(xalloc_memory_type(1 << 33), 0, "the 32-bit flag is not the type");
        let class = |code| class_of_protect(xalloc_protection(code).unwrap().0);
        // q15's codes: default-heap resources, upload and readback, and pinned
        // CPU memory.
        assert_eq!(class(1), Class::WriteCombined);
        assert_eq!(xalloc_protection(1), Some((0x2404, true)));
        assert_eq!(class(3), Class::Coherent);
        assert_eq!(xalloc_protection(3), Some((0x22004, true)));
        assert_eq!(xalloc_protection(7), Some((0x4, false)), "physical types: no GPU");
        for code in [0, 7, 8, 9] {
            assert_eq!(class(code), Class::CpuOnly, "type {code}");
            assert!(!xalloc_protection(code).unwrap().1);
        }
        for code in [2, 4, 0xb] {
            assert_eq!(class(code), Class::GpuReadOnly, "type {code}");
        }
        assert_eq!(class(0xc), Class::WriteCombined);
        for code in 0xd..=0xf {
            assert_eq!(xalloc_protection(code), None);
            assert_eq!(xalloc_type_name(code), "invalid");
        }
    }

    #[test]
    fn xmem_flags_read_as_the_platform_lays_them_out() {
        use xmem_flags::*;
        // What q15 passed.
        assert!(graphics(0x183) && !mappable(0x183));
        assert_eq!(bandwidth_name(0x183), "standard preferred");
        assert_eq!(bandwidth_name(0x283), "GPU-optimal required");
        assert_eq!(bandwidth_name(0x181), "standard preferred");
        assert!(!graphics(0x181));
        assert!(graphics(0x23) && mappable(0x23));
        assert!(!graphics(0x21) && mappable(0x21));
        assert!(graphics(0x7) && 0x7 & ADDRESS_32BIT_BIT != 0);
        assert_eq!(bandwidth_name(0x3), "default");
        assert_eq!(address_bits(0x7000), Some(40));
        assert_eq!(address_bits(0x1003), Some(46));
        assert_eq!(address_bits(0x183), None);
        assert_eq!(address_bits(0xabcd_ef00_0000_0003), None, "the tag is not the field");
        assert!(gpu_access(0x22004) && gpu_access(0x8004) && !gpu_access(0x804) && !gpu_access(0x60004));
    }

    #[test]
    fn a_placeholder_takes_the_protection_it_is_replaced_with() {
        // The 32-bit heap: a placeholder of no access, then pieces of it.
        let heap = 0x34a_0000usize;
        let mut map = map_of(&[(heap, 185 * MIB, 0x1, false)]);
        record_within(&mut map, heap + 4 * MIB, Reserved { len: 2 * MIB, protect: 0x2404, committed: false });
        assert_eq!(map.len(), 3);
        let class_at = |map: &Map, at: usize| holding(map, (at, at + 4096)).map(|(_, r)| class_of_protect(r.protect));
        assert_eq!(class_at(&map, heap), Some(Class::NoAccess));
        assert_eq!(class_at(&map, heap + 5 * MIB), Some(Class::WriteCombined));
        assert_eq!(class_at(&map, heap + 6 * MIB), Some(Class::NoAccess));
        assert_eq!(class_at(&map, heap + 185 * MIB - 4096), Some(Class::NoAccess));
        assert!(holding(&map, (heap, heap + 185 * MIB)).is_none(), "no longer one");
        // At the very start, and over the end of one piece into the next.
        record_within(&mut map, heap, Reserved { len: 5 * MIB, protect: 0x22004, committed: true });
        assert_eq!(class_at(&map, heap), Some(Class::Coherent));
        assert_eq!(class_at(&map, heap + 5 * MIB), Some(Class::WriteCombined));
        assert_eq!(holding(&map, (heap + 5 * MIB, heap + 6 * MIB)).map(|(b, r)| (b, r.len)), Some((heap + 5 * MIB, MIB)));
        let total: usize = map.values().map(|r| r.len).sum();
        assert_eq!(total, 185 * MIB, "nothing lost or doubled");
    }

    #[test]
    fn a_commit_keeps_the_cache_attributes_of_its_reservation() {
        let base = 0x20_0000_0000usize;
        let map = map_of(&[(base, 8 * MIB, 0x2404, false), (base + 8 * MIB, 8 * MIB, 0x22004, false)]);
        // Asking for cached at commit in write-combined memory: still write-combined.
        assert_eq!(commit_protect(&map, base, MIB, 0x2004), 0x2404);
        // Asking for write-combining in cached memory: still cached; the GPU
        // bits are the commit's.
        assert_eq!(commit_protect(&map, base + 8 * MIB, MIB, 0x1404), 0x1004);
        assert_eq!(commit_protect(&map, base + 20 * MIB, MIB, 0x1404), 0x1404, "unknown: as asked");
    }

    #[test]
    fn the_title_s_protections_have_their_classes() {
        // What run q15 asked for (`title memory asked for as protection`).
        assert_eq!(class_of_protect(0x4), Class::CpuOnly);
        assert_eq!(class_of_protect(0x801), Class::NoAccess);
        assert_eq!(class_of_protect(0x1), Class::NoAccess);
        assert_eq!(class_of_protect(0x2004), Class::Cached);
        assert_eq!(class_of_protect(0x22004), Class::Coherent);
        assert_eq!(class_of_protect(0x2404), Class::WriteCombined);
        assert_eq!(
            class_of_protect(0x42404),
            Class::GpuUncached,
            "the GPU does not cache it: its writes reach memory at once"
        );
        // And the others.
        assert_eq!(class_of_protect(0x2001), Class::GpuOnly);
        assert_eq!(class_of_protect(0x1004), Class::GpuReadOnly);
        assert_eq!(
            class_of_protect(0x8404),
            Class::GpuReadOnly,
            "the GPU cannot write it, write-combined or not"
        );
        assert_eq!(class_of_protect(0x2204), Class::Uncached);
        assert_eq!(class_of_protect(0x804), Class::CpuOnly);
        for c in 0..CLASSES as u8 {
            assert_eq!(Class::from_code(c) as u8, c);
        }
    }

    #[test]
    fn levels_choose_what_is_covered() {
        assert_eq!(parse_level(None), 0);
        assert_eq!(parse_level(Some(" 1")), 1);
        assert_eq!(parse_level(Some("2")), 2);
        assert_eq!(parse_level(Some("3")), 0);
        for class in [Class::GpuOnly, Class::WriteCombined, Class::GpuReadOnly] {
            assert_eq!(path_of(class, true, Policy::types(0)), Path::Full, "off");
        }
        assert_eq!(path_of(Class::GpuOnly, true, Policy::types(1)), Path::CardOnly);
        assert_eq!(
            path_of(Class::GpuOnly, false, Policy::types(2)),
            Path::Full,
            "views: their pages show elsewhere"
        );
        assert_eq!(path_of(Class::WriteCombined, true, Policy::types(1)), Path::NoLanding);
        assert_eq!(path_of(Class::WriteCombined, false, Policy::types(1)), Path::Full);
        assert_eq!(path_of(Class::WriteCombined, false, Policy::types(2)), Path::NoLanding);
        assert_eq!(path_of(Class::GpuReadOnly, true, Policy::types(1)), Path::NoLanding);
        for class in [
            Class::Cached,
            Class::Coherent,
            Class::Uncached,
            Class::CpuOnly,
            Class::NoAccess,
            Class::Unknown,
        ] {
            assert_eq!(path_of(class, true, Policy::types(2)), Path::Full);
        }
    }

    fn map_of(entries: &[(usize, usize, u32, bool)]) -> Map {
        let mut map = Map::new();
        for &(at, len, protect, committed) in entries {
            record(
                &mut map,
                at,
                Reserved {
                    len,
                    protect,
                    committed,
                },
            );
        }
        map
    }

    #[test]
    fn a_range_takes_the_path_of_the_one_reservation_holding_it() {
        let map = map_of(&[
            (64 * MIB, 64 * MIB, 0x2404, true),
            (128 * MIB, 64 * MIB, 0x22004, true),
            (256 * MIB, 64 * MIB, 0x2404, false),
            (512 * MIB, 4 * MIB, 0x2001, true),
        ]);
        assert_eq!(
            path_in(&map, (64 * MIB, 65 * MIB), Policy::types(1)),
            (Path::NoLanding, Class::WriteCombined)
        );
        assert_eq!(
            path_in(&map, (127 * MIB, 129 * MIB), Policy::types(1)).0,
            Path::Full,
            "across two"
        );
        assert_eq!(
            path_in(&map, (130 * MIB, 131 * MIB), Policy::types(2)),
            (Path::Full, Class::Coherent)
        );
        assert_eq!(path_in(&map, (300 * MIB, 301 * MIB), Policy::types(1)).0, Path::Full);
        assert_eq!(path_in(&map, (300 * MIB, 301 * MIB), Policy::types(2)).0, Path::NoLanding);
        assert_eq!(
            path_in(&map, (512 * MIB, 513 * MIB), Policy::types(1)),
            (Path::CardOnly, Class::GpuOnly)
        );
        assert_eq!(
            path_in(&map, (600 * MIB, 601 * MIB), Policy::types(2)),
            (Path::Full, Class::Unknown)
        );
        assert_eq!(
            path_in(&map, (64 * MIB, 64 * MIB), Policy::types(1)).0,
            Path::Full,
            "empty"
        );
    }

    #[test]
    fn write_combined_writes_stay_on_the_card_unless_short_or_written_by_the_cpu() {
        let base = 0x9_0000_0000usize;
        let map = map_of(&[
            (base, 64 * MIB, 0x2404, true),
            (base + 64 * MIB, 4 * MIB, 0x1004, true),
        ]);
        let mut lately = BTreeMap::new();
        let big = (base, base + 8 * MIB);
        assert_eq!(
            decide(&map, &lately, big, 1000, Policy::types(1), MIB),
            Declared::Left(Class::WriteCombined)
        );
        assert_eq!(
            decide(&map, &lately, (base, base + MIB), 1000, Policy::types(1), MIB),
            Declared::KeptSmall
        );
        assert_eq!(
            decide(&map, &lately, (base, base + MIB + 1), 1000, Policy::types(1), MIB),
            Declared::Left(Class::WriteCombined)
        );
        // The CPU writes page 5 of it at frame 1000.
        let page = (base >> 16) + 5;
        note_written(&mut lately, &[(page, 7)], 1000);
        assert_eq!(
            decide(&map, &lately, big, 1000 + CPU_FRAMES, Policy::types(1), MIB),
            Declared::KeptCpu
        );
        assert_eq!(
            decide(&map, &lately, big, 1001 + CPU_FRAMES, Policy::types(1), MIB),
            Declared::Left(Class::WriteCombined)
        );
        // The same write seen again is no new one; a later one is.
        note_written(&mut lately, &[(page, 7)], 2000);
        assert_eq!(
            decide(&map, &lately, big, 2000, Policy::types(1), MIB),
            Declared::Left(Class::WriteCombined)
        );
        note_written(&mut lately, &[(page, 8)], 2000);
        assert_eq!(decide(&map, &lately, big, 2000, Policy::types(1), MIB), Declared::KeptCpu);
        // Pages next to the range do not count.
        assert_eq!(
            decide(
                &map,
                &lately,
                (base + 6 * 65536, base + 8 * MIB),
                2000,
                Policy::types(1),
                MIB
            ),
            Declared::Left(Class::WriteCombined)
        );
        // GPU read-only: whatever its length.
        let ro = (base + 64 * MIB, base + 64 * MIB + 4096);
        assert_eq!(
            decide(&map, &lately, ro, 2000, Policy::types(1), MIB),
            Declared::Left(Class::GpuReadOnly)
        );
        assert_eq!(
            decide(&map, &lately, big, 2000, Policy::types(0), MIB),
            Declared::Full,
            "off"
        );
    }

    #[test]
    fn a_gpu_only_reservation_the_cpu_touched_takes_the_full_path() {
        let base = 0x7_7700_0000usize;
        let map = map_of(&[(base, 4 * MIB, 0x2001, true)]);
        let lately = BTreeMap::new();
        assert_eq!(
            decide(&map, &lately, (base, base + 2 * MIB), 0, Policy::types(1), MIB),
            Declared::Left(Class::GpuOnly)
        );
        assert!(demote(base));
        assert_eq!(
            path_in(&map, (base, base + MIB), Policy::types(1)),
            (Path::Full, Class::GpuOnly)
        );
        assert_eq!(
            decide(&map, &lately, (base, base + 2 * MIB), 0, Policy::types(1), MIB),
            Declared::Full
        );
        undemote(base);
        assert_eq!(path_in(&map, (base, base + MIB), Policy::types(1)).0, Path::CardOnly);
    }

    #[test]
    fn a_write_in_the_ordinary_half_of_a_card_window_still_comes_back() {
        // (`VICTORY_SKIP_WC_BACK`'s questions, asked of this map.)
        let window = 8 * MIB;
        let middle = window + 2 * MIB;
        let map = map_of(&[
            (window, 2 * MIB, 0x404, false),
            (middle, 2 * MIB, 0x04, false),
        ]);
        assert!(wc_in(&map, (middle - 65536, middle)));
        assert!(!wc_in(&map, (middle, middle + 65536)));
        assert!(!wc_in(&map, (middle - 65536, middle + 65536)));
        let mut map = map_of(&[
            (0x10000, 0x10000, 0x404, true),
            (0x20000, 0x10000, 0x404, true),
        ]);
        map.insert(
            usize::MAX - 8,
            Reserved {
                len: 16,
                protect: 0x404,
                committed: true,
            },
        );
        assert!(wc_in(&map, (0x10000, 0x20000)));
        assert!(wc_in(&map, (0x20000, 0x30000)));
        assert!(!wc_in(&map, (0x1ffff, 0x20001)));
        assert!(!wc_in(&map, (0x30000, 0x30001)));
        assert!(!wc_in(&map, (0x10000, 0x10000)));
        assert!(!wc_in(&map, (usize::MAX - 8, 1)));
        assert!(!wc_in(&map, (usize::MAX - 8, usize::MAX)));
    }

    #[test]
    fn a_reservation_over_old_ones_replaces_them() {
        let mut map = map_of(&[
            (4 * MIB, 4 * MIB, 0x2404, true),
            (9 * MIB, MIB, 0x2404, true),
        ]);
        // Freed unseen; the system hands out [3, 10) MiB as ordinary memory.
        record(
            &mut map,
            3 * MIB,
            Reserved {
                len: 7 * MIB,
                protect: 0x2004,
                committed: true,
            },
        );
        assert_eq!(map.len(), 1);
        assert!(holding(&map, (5 * MIB, 5 * MIB + 4096)).is_some_and(|(_, r)| r.protect == 0x2004));
        record(
            &mut map,
            10 * MIB,
            Reserved {
                len: MIB,
                protect: 0x2404,
                committed: true,
            },
        );
        assert_eq!(map.len(), 2);
        assert!(holding(&map, (usize::MAX - 8, usize::MAX)).is_none());
        assert!(holding(&map, (9 * MIB, 11 * MIB)).is_none(), "across two");
    }

    /// Where the GPU does not cache, and where the CPU cannot reach, by the
    /// map (`VICTORY_LAND_DEFERRED`, `VICTORY_PAGE_MAP_GPU_ONLY`): q15's
    /// 64 KiB of GPU-uncached memory, and the page-mapping copies' target.
    #[test]
    fn gpu_uncached_and_cpu_unreachable_memory_is_known_by_the_map() {
        const BASE: usize = 0x7f_1000_0000;
        {
            let mut map = RESERVATIONS.write().unwrap();
            record(&mut map, BASE, Reserved { len: 0x1_0000, protect: 0x42404, committed: true });
            record(&mut map, BASE + 0x10_0000, Reserved { len: 0x10_0000, protect: 0x2404, committed: true });
            record(&mut map, BASE + 0x100_0000, Reserved { len: 0x100_0000, protect: 0x801, committed: false });
        }
        assert!(gpu_uncached_in(BASE, BASE + 4));
        assert!(gpu_uncached_in(BASE - 4, BASE + 1), "a part of it");
        assert!(!gpu_uncached_in(BASE + 0x1_0000, BASE + 0x2_0000), "after it");
        assert!(!gpu_uncached_in(BASE + 0x10_0000, BASE + 0x20_0000), "write-combined is cached by the GPU");
        assert!(gpu_uncached_in(BASE, BASE + 0x20_0000), "over both");
        assert!(cpu_cannot_reach(BASE + 0x100_0000, 0x1_0000));
        assert!(cpu_cannot_reach(BASE + 0x1f0_0000, 0x1_0000), "its last page");
        assert!(!cpu_cannot_reach(BASE + 0x1ff_0000, 0x2_0000), "past its end");
        assert!(!cpu_cannot_reach(BASE + 0x10_0000, 0x1_0000), "the CPU writes write-combined memory");
        assert!(!cpu_cannot_reach(BASE, 0x1_0000), "nor GPU-uncached memory");
        let mut map = RESERVATIONS.write().unwrap();
        for at in [BASE, BASE + 0x10_0000, BASE + 0x100_0000] {
            map.remove(&at);
        }
    }
}
