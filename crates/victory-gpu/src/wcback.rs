//! `VICTORY_SKIP_WC_BACK=1` (off by default), an experiment: what shaders
//! wrote to a copy in the card's memory (`crate::shadow::cards`) is not
//! fetched back into title memory when the declared range lies wholly in a
//! reservation the title asked write-combining (console protection bit
//! 0x400). `VICTORY_SKIP_WC_KEEP=<bytes>` (0 by default) still fetches back
//! declared ranges of at most that many bytes.
//!
//! Why it can hold: write-combined memory is the console's memory for the
//! CPU to stream into and the GPU to read and write; the CPU reading it is
//! uncached and slow there, so a title does not read it back. The card copy
//! is what every later GPU use reads, and the CPU's own changes are still
//! sent up. Peppacodes/playablegames-peppa's census (6035addd) found 97-99 %
//! of some 100 MB fetched back a frame came from such memory.
//!
//! Why it is an experiment:
//! - Small results the title does read on the CPU (exposure, likely) live in
//!   such memory too: alone the switch turned the picture black and the
//!   title drew a third less (Peppa's ca2432bd). `VICTORY_SKIP_WC_KEEP` keeps
//!   those fetched; Peppa ran with 1048576.
//! - Where the title's CPU writes part of a piece the card wrote, what goes
//!   up next can carry the CPU side's stale bytes over the card's (less so
//!   for copies that send only the dwords the title changed, as windows do).
//! - A copy made anew over the same title memory starts from title memory,
//!   which lacks what was left on the card.
//!
//! Measured by Peppa (RTX 5080 + 5700X3D, in-run A/B, `KEEP=65536`): 51.4 ->
//! 47.5 ms median (ca2432bd), and -3.9 ms in 44 of 44 cycles with
//! `KEEP=1048576` (its README); no device loss reported with this switch.
//! Its `VICTORY_SKIP_WC_COMPARE`, which also leaves such copies out of the
//! compare, lost a device in one run and is not taken here.
//!
//! The reservations are recorded (`crate::memtypes`, which `VICTORY_MEM_TYPES`
//! builds on) only while the switch or `VICTORY_MEM_TYPES` is set; in the
//! in-run A/B (`VICTORY_AB`, diagnostics builds) it must be set as well, and
//! the A/B then turns the skipping on and off. `VICTORY_MEM_TYPES` leaves such
//! ranges undeclared before they get here; what it still declares (short
//! ranges, pages the CPU wrote lately) this switch may still skip.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether the experiment is on (`VICTORY_SKIP_WC_BACK=1`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_SKIP_WC_BACK").is_some_and(|v| v == "1");
        if on {
            tracing::warn!(
                "VICTORY_SKIP_WC_BACK=1: shader writes to write-combining title memory stay on the card, declared ranges \
                 of at most {} bytes excepted (VICTORY_SKIP_WC_KEEP); an experiment",
                keep()
            );
        }
        on
    })
}

/// `VICTORY_SKIP_WC_KEEP`: declared ranges of at most this many bytes are
/// still fetched back.
fn keep() -> usize {
    static KEEP: OnceLock<usize> = OnceLock::new();
    *KEEP.get_or_init(|| std::env::var("VICTORY_SKIP_WC_KEEP").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// Pieces left on the card, and their bytes.
static SKIPPED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Whether what shaders wrote in the declared range `declared` (title
/// addresses, as joined for the copy-back) stays on the card. Asked once per
/// range; each piece left there is then counted with [`skipped`].
pub(crate) fn skips(declared: (usize, usize)) -> bool {
    if !on() || declared.1.saturating_sub(declared.0) <= keep() {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    if crate::ab::pick("VICTORY_SKIP_WC_BACK") == Some(false) {
        return false;
    }
    crate::memtypes::wholly_wc(declared)
}

/// A piece of `bytes` was left on the card ([`skips`]).
pub(crate) fn skipped(bytes: u64) {
    let n = SKIPPED[0].fetch_add(1, Relaxed) + 1;
    let b = SKIPPED[1].fetch_add(bytes, Relaxed) + bytes;
    if n.is_power_of_two() {
        tracing::info!("VICTORY_SKIP_WC_BACK: {n} pieces ({} MB) of write-combining memory left on the card so far", b >> 20);
    }
}
