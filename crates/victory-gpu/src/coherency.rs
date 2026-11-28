//! The points where the title says what the CPU may see of what the GPU
//! wrote (`docs/design/memory-types.md`, "The coherency contract").
//!
//! On the console the GPU's last cache (L2) is not coherent with the CPU:
//! what shaders write to memory the GPU caches sits there until the title
//! has it written back, and the CPU may count on seeing it only once a
//! completion it observes (a fence's value, a value written at the bottom of
//! the pipe) follows such a write-back. The title asks for write-backs
//! itself:
//!
//! - a queue's plain `Signal`: the driver's own flush before the fence,
//!   counted as a whole write-back;
//! - `Signal2X` with its bottom-of-pipe sync parameters, which may ask for
//!   none at all;
//! - a list's pipeline syncs (top or bottom of the pipe, flags, a range);
//! - a list's bottom-of-pipe value writes, with their flush flags.
//!
//! Memory the GPU does not cache (`PAGE_GRAPHICS_NOCACHE`) needs none of
//! this: the GPU's writes reach it at once.
//!
//! What this file does: it reads those flags and counts them (with
//! `VICTORY_COHERENCY=1` or `VICTORY_PROBE_LAYOUT=1`; nothing otherwise), and
//! how many of the title's tells (signals, value writes) had a write-back
//! asked for since the tell before: a tell without one tells the CPU nothing
//! new about GPU-cached memory, so the landing before it could wait for the
//! next one that has. Whether that is worth building is what the counts say.
//! The order is the order the calls are made in, lists counted when they are
//! recorded: close to the order they run in for a title that records and
//! submits on the same thread, not exact.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `D3D12XBOX_SYNC_FLAGS` bits (the platform's values) that matter here.
pub(crate) mod sync {
    /// Write the GPU's L2 back to memory (all lines unless a range is given).
    pub(crate) const GL2_WRITEBACK: u32 = 0x8000;
    /// With it: only the given range; with [`GL2_VOLATILE`] too: only the
    /// first and last line of it.
    pub(crate) const GL2_RANGE: u32 = 0x1000;
    /// Only lines tagged volatile.
    pub(crate) const GL2_VOLATILE: u32 = 0x800;
    /// The size that, with a base of 0, means all of memory.
    pub(crate) const RANGE_ALL: u64 = 0xFFFF_FFFF_FF00;
}

/// `D3D12XBOX_FLUSH` bits (the older flags of value writes and signals) that
/// write the L2 back: at the bottom and at the top of the pipe.
pub(crate) const FLUSH_L2_WRITEBACK: u32 = 0x800 | 0x4_0000;

/// How much of the GPU's L2 a sync writes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Writeback {
    None,
    /// All of it.
    All,
    /// A range, part of one, or volatile lines only.
    Part,
}

/// What a sync with `flags` over `[address, address + size)` writes back.
pub(crate) fn of_sync(flags: u32, address: u64, size: u64) -> Writeback {
    if flags & sync::GL2_WRITEBACK == 0 {
        return Writeback::None;
    }
    match flags & (sync::GL2_RANGE | sync::GL2_VOLATILE) {
        0 => Writeback::All,
        sync::GL2_RANGE if address == 0 && size >= sync::RANGE_ALL => Writeback::All,
        _ => Writeback::Part,
    }
}

/// What a flush with `D3D12XBOX_FLUSH` flags writes back.
pub(crate) fn of_flush(flags: u32) -> Writeback {
    if flags & FLUSH_L2_WRITEBACK != 0 { Writeback::All } else { Writeback::None }
}

// ----------------------------------------------------------- the counts

mod stat {
    pub(super) const SIGNALS: usize = 0;
    pub(super) const SIGNAL2_ALL: usize = 1;
    pub(super) const SIGNAL2_PART: usize = 2;
    pub(super) const SIGNAL2_NONE: usize = 3;
    pub(super) const SYNC_ALL: usize = 4;
    pub(super) const SYNC_PART: usize = 5;
    pub(super) const SYNC_NONE: usize = 6;
    pub(super) const WRITES_BACK: usize = 7;
    pub(super) const WRITES_NONE: usize = 8;
    /// Tells with a write-back since the tell before, and without.
    pub(super) const TELLS_COVERED: usize = 9;
    pub(super) const TELLS_BARE: usize = 10;
    pub(super) const N: usize = 11;
}

static STATS: [AtomicU64; stat::N] = [const { AtomicU64::new(0) }; stat::N];
/// Write-backs asked for so far, and the count at the last tell.
static WRITEBACKS: AtomicU64 = AtomicU64::new(0);
static AT_LAST_TELL: AtomicU64 = AtomicU64::new(0);

fn counting() -> bool {
    crate::memtypes::contract_level() || crate::layout_probe::on()
}

fn count(at: usize) {
    STATS[at].fetch_add(1, Relaxed);
}

fn writeback(kind: Writeback) {
    if kind != Writeback::None {
        WRITEBACKS.fetch_add(1, Relaxed);
    }
}

/// A tell: covered if a write-back was asked for since the tell before.
fn tell() {
    let now = WRITEBACKS.load(Relaxed);
    let covered = AT_LAST_TELL.swap(now, Relaxed) != now;
    count(if covered { stat::TELLS_COVERED } else { stat::TELLS_BARE });
    let n = STATS[stat::TELLS_COVERED].load(Relaxed) + STATS[stat::TELLS_BARE].load(Relaxed);
    if n.is_power_of_two() && n >= 64 {
        tracing::info!("{} (since the start)", line(&stats()));
    }
}

/// The title's plain queue `Signal`.
pub(crate) fn signal_plain() {
    if !counting() {
        return;
    }
    count(stat::SIGNALS);
    writeback(Writeback::All);
    tell();
}

/// The title's `Signal2X` with bottom-of-pipe sync parameters at `bottom`
/// (null: none): `{ u32 sync flags, u32 control flags, u64 base, u64 size }`.
pub(crate) fn signal2(bottom: *const u8) {
    if !counting() {
        return;
    }
    let kind = if bottom.is_null() {
        Writeback::None
    } else {
        // SAFETY: the title passes its parameters, or null (checked).
        let (flags, base, size) = unsafe {
            (
                bottom.cast::<u32>().read_unaligned(),
                bottom.add(8).cast::<u64>().read_unaligned(),
                bottom.add(16).cast::<u64>().read_unaligned(),
            )
        };
        of_sync(flags, base, size)
    };
    count(match kind {
        Writeback::All => stat::SIGNAL2_ALL,
        Writeback::Part => stat::SIGNAL2_PART,
        Writeback::None => stat::SIGNAL2_NONE,
    });
    writeback(kind);
    tell();
}

/// A list's pipeline sync at the top or bottom of the pipe.
pub(crate) fn list_sync(flags: u32, address: u64, size: u64) {
    if !counting() {
        return;
    }
    let kind = of_sync(flags, address, size);
    count(match kind {
        Writeback::All => stat::SYNC_ALL,
        Writeback::Part => stat::SYNC_PART,
        Writeback::None => stat::SYNC_NONE,
    });
    writeback(kind);
}

/// A list's bottom-of-pipe value write with `D3D12XBOX_FLUSH` flags.
pub(crate) fn value_write(flush: u32) {
    if !counting() {
        return;
    }
    let kind = of_flush(flush);
    count(if kind == Writeback::None { stat::WRITES_NONE } else { stat::WRITES_BACK });
    writeback(kind);
    tell();
}

fn stats() -> [u64; stat::N] {
    std::array::from_fn(|i| STATS[i].load(Relaxed))
}

fn line(s: &[u64; stat::N]) -> String {
    use stat::*;
    format!(
        "coherency points (VICTORY_COHERENCY): queue Signal {} (written back by the driver); Signal2X writing the GPU's \
         L2 back all {}, in part {}, not at all {}; list syncs writing back all {}, in part {}, not {}; bottom-of-pipe \
         value writes writing back {}, not {}; tells with a write-back since the one before {}, without {}",
        s[SIGNALS],
        s[SIGNAL2_ALL],
        s[SIGNAL2_PART],
        s[SIGNAL2_NONE],
        s[SYNC_ALL],
        s[SYNC_PART],
        s[SYNC_NONE],
        s[WRITES_BACK],
        s[WRITES_NONE],
        s[TELLS_COVERED],
        s[TELLS_BARE],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syncs_say_how_much_of_the_l2_goes_back() {
        // The title's shapes in q15: partial flushes only, then write-backs
        // of everything (with invalidates) over the whole range.
        assert_eq!(of_sync(0x70_0000, 0, sync::RANGE_ALL), Writeback::None);
        assert_eq!(of_sync(0x10_0000, 0, sync::RANGE_ALL), Writeback::None);
        for flags in [0xc380, 0xc3c0, 0xc280] {
            assert_eq!(of_sync(flags, 0, sync::RANGE_ALL), Writeback::All, "{flags:#x}");
        }
        // A range, its margin, volatile lines.
        assert_eq!(of_sync(0x9000, 0x9_0000_0000, 0x1_0000), Writeback::Part);
        assert_eq!(of_sync(0x9000, 0, sync::RANGE_ALL), Writeback::All, "the range of everything");
        assert_eq!(of_sync(0x9800, 0x9_0000_0000, 0x1_0000), Writeback::Part);
        assert_eq!(of_sync(0x8800, 0, 0), Writeback::Part);
        assert_eq!(of_sync(0x4000, 0, 0), Writeback::None, "an invalidate alone writes nothing back");
    }

    #[test]
    fn flushes_write_back_at_either_end_of_the_pipe() {
        assert_eq!(of_flush(0), Writeback::None);
        assert_eq!(of_flush(0x800), Writeback::All);
        assert_eq!(of_flush(0x4_0000), Writeback::All);
        assert_eq!(of_flush(0x2000 | 0x1000), Writeback::None, "invalidates only");
    }

    #[test]
    fn a_tell_is_covered_once_per_write_back() {
        // Counted straight (the switch is off in tests).
        let before = stats();
        writeback(Writeback::All);
        tell();
        tell();
        writeback(Writeback::None);
        tell();
        writeback(Writeback::Part);
        writeback(Writeback::All);
        tell();
        let after = stats();
        assert_eq!(after[stat::TELLS_COVERED] - before[stat::TELLS_COVERED], 2);
        assert_eq!(after[stat::TELLS_BARE] - before[stat::TELLS_BARE], 2);
        assert!(line(&after).contains("tells with a write-back since the one before"));
    }
}
