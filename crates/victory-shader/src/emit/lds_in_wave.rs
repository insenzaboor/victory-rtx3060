//! `VICTORY_LDS_IN_WAVE=1` (off by default; part of the shader cache's key while on): LDS
//! shared within a console wave of a group of several keeps the console's waves.
//!
//! A console program whose lanes exchange through LDS with no barrier between the write and
//! the other lane's read relies on its wave running in lockstep. A program of one console wave
//! already keeps the console's waves for that (`lower`: `one_wave && lds`); one of several did
//! not: without other cross-lane code it ran on whatever waves the host makes, and on a
//! 32-lane host a console wave64 is two host waves with nothing ordering them (the GDK shader
//! corpus's `lds_in_wave`: 128 threads, a mirrored and a neighbour read and a scan fenced by
//! `GroupMemoryBarrier` without sync; lanes 32..63 of each console wave read the words of
//! lanes 0..31 as 0).
//!
//! With the switch, such a program ([`unbarriered`]) counts as console-lane code: its threads
//! take console lanes, and a console wave64 on a 32-lane host runs as two host waves that meet
//! before its LDS accesses (`lower::lds_meetings`), or keeps 64-lane waves where the host has
//! them. Off by default because it changes which form many programs take (and adds group
//! barriers to them).

use std::sync::OnceLock;

use crate::gfx10::Fields;

#[cfg(test)]
thread_local! {
    /// A test's choice for [`on`], for its thread only.
    pub(super) static TEST_LDS_IN_WAVE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether `VICTORY_LDS_IN_WAVE=1`.
pub fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_LDS_IN_WAVE.get() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LDS_IN_WAVE").is_some_and(|v| v == "1"))
}

/// Whether `p` writes LDS and reaches an LDS read (or reads LDS and reaches a write) on a path
/// through no `s_barrier`: a lane may then see what another lane of its wave wrote with nothing
/// between them but the wave's lockstep. (Atomics count as writes; `ds_swizzle` and the
/// permutes move no memory.)
pub(super) fn unbarriered(p: &crate::ir::Program) -> bool {
    // what each block has seen since the last barrier at its start: (read, written)
    let n = p.blocks.len();
    let mut at_start = vec![(false, false); n];
    let mut changed = true;
    while changed {
        changed = false;
        for (b, block) in p.blocks.iter().enumerate() {
            let (mut read, mut written) = at_start[b];
            for i in &block.insts {
                let name = i.name();
                if name == "s_barrier" {
                    (read, written) = (false, false);
                    continue;
                }
                if !matches!(i.fields, Fields::Ds { .. }) || name.starts_with("ds_swizzle") || name.contains("permute") {
                    continue;
                }
                let reads = name.starts_with("ds_read");
                if reads && written || !reads && read {
                    return true;
                }
                if reads {
                    read = true;
                } else {
                    written = true;
                }
            }
            for s in block.exit.successors() {
                let next = (at_start[s].0 | read, at_start[s].1 | written);
                if next != at_start[s] {
                    at_start[s] = next;
                    changed = true;
                }
            }
        }
    }
    false
}
