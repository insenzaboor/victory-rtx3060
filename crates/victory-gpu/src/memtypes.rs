//! Title memory by the type the title asked for: the class of each
//! `XMemVirtualAlloc` reservation, by its protection, for the layout probe
//! (`VICTORY_PROBE_LAYOUT`, `crate::layout_probe`).
//!
//! The title says what each reservation is in its protection: how the CPU
//! reaches it (the host's low bits, with `PAGE_NOCACHE` 0x200 and
//! `PAGE_WRITECOMBINE` 0x400) and how the GPU does (the `PAGE_GRAPHICS_*`
//! bits 0x800 to 0x40000). The values are the public `winnt.h` ones
//! (windows-sys has them; a test below checks). What the bits mean for the
//! console's processors is inferred.
//!
//! The classification of American Victory's memtypes.rs (av-exact
//! 930ae1c6a) alone: its `VICTORY_MEM_TYPES` policy (memory of some types
//! not refreshed or not landed) is not part of this tree.


// The protection bits (public `winnt.h`). Not used here:
// `PAGE_GRAPHICS_NOACCESS` (0x800, no GPU access, as none) and
// `PAGE_GRAPHICS_NOCACHE` (0x40000).
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_NOCACHE: u32 = 0x200;
const PAGE_WRITECOMBINE: u32 = 0x400;
const PAGE_GRAPHICS_READONLY: u32 = 0x1000;
const PAGE_GRAPHICS_READWRITE: u32 = 0x2000;
const PAGE_GRAPHICS_EXECUTE: u32 = 0x4000;
const PAGE_GRAPHICS_EXECUTE_READ: u32 = 0x8000;
const PAGE_GRAPHICS_EXECUTE_READWRITE: u32 = 0x1_0000;
const PAGE_GRAPHICS_COHERENT: u32 = 0x2_0000;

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
}

pub const CLASSES: usize = 9;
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
        _ if protect & PAGE_WRITECOMBINE != 0 => Class::WriteCombined,
        _ if protect & PAGE_NOCACHE != 0 => Class::Uncached,
        _ if protect & PAGE_GRAPHICS_COHERENT != 0 => Class::Coherent,
        _ => Class::Cached,
    }
}

/// What the policy does with a class.

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(0x4_0000, m::PAGE_GRAPHICS_NOCACHE);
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
            Class::WriteCombined,
            "GPU not caching it either"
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
}
