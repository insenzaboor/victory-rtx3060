//! Texture layouts of the console GPU (RDNA2, GFX10.3): a texture's size and
//! alignment, where each mip and array slice starts, the address of each
//! element, and copies between tiled memory and linear rows.
//!
//! Units: an element is a texel, or a 4x4 block of a block-compressed
//! format. Mips of one array slice (or one depth slab of a thick 3D texture)
//! are stored together, smallest first: the mip tail (the small mips sharing
//! one block) at offset 0, mip 0 last.
//!
//! The algorithm follows AMD's address library (addrlib), as shipped in Mesa
//! under `src/amd/addrlib`: block dimensions, mip placement and mip tails
//! from `gfx10addrlib.cpp` and `addrlib2.cpp`
//! (`ComputeSurfaceInfoMacroTiled`, `ComputeThinBlockDimension`,
//! `GetMipTailDim`, `GetMaxNumMipsInTail`, `HwlComputeSurfaceInfoLinear`,
//! `ComputeSurfaceAddrFromCoordMacroTiled`), and the 256-byte micro tile
//! patterns in `MICRO` from `gfx10SwizzlePattern.h` (the RB+ tables, as on
//! RDNA2). The pipe and bank XOR modes (`_X`, `_T`) are addressed as on
//! Series S, from a rule and tables measured against the console's layout
//! library (`coordinate_masks`). addrlib carries this notice:
//!
//! Copyright (C) 2007-2026 Advanced Micro Devices, Inc. All rights reserved.
//! SPDX-License-Identifier: MIT
//!
//! Permission is hereby granted, free of charge, to any person obtaining a
//! copy of this software and associated documentation files (the
//! "Software"), to deal in the Software without restriction, including
//! without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to permit
//! persons to whom the Software is furnished to do so, subject to the
//! following conditions: the above copyright notice and this permission
//! notice shall be included in all copies or substantial portions of the
//! Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! EXPRESS OR IMPLIED.

use std::sync::OnceLock;

/// A swizzle mode, by its hardware number (addrlib's `ADDR_SW_*` order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Swizzle(pub u32);

impl Swizzle {
    pub const LINEAR: Swizzle = Swizzle(0);
    pub const SW_256B_S: Swizzle = Swizzle(1);
    pub const SW_256B_D: Swizzle = Swizzle(2);
    pub const SW_4KB_S: Swizzle = Swizzle(5);
    pub const SW_4KB_D: Swizzle = Swizzle(6);
    pub const SW_64KB_S: Swizzle = Swizzle(9);
    pub const SW_64KB_D: Swizzle = Swizzle(10);
    pub const SW_64KB_S_T: Swizzle = Swizzle(17);
    pub const SW_64KB_D_T: Swizzle = Swizzle(18);
    pub const SW_4KB_S_X: Swizzle = Swizzle(21);
    pub const SW_4KB_D_X: Swizzle = Swizzle(22);
    pub const SW_4KB_R_X: Swizzle = Swizzle(23);
    pub const SW_64KB_Z_X: Swizzle = Swizzle(24);
    pub const SW_64KB_S_X: Swizzle = Swizzle(25);
    pub const SW_64KB_D_X: Swizzle = Swizzle(26);
    pub const SW_64KB_R_X: Swizzle = Swizzle(27);

    /// log2 of the block size in bytes (0 for linear); `None` for modes
    /// GFX10 does not have.
    pub fn block_log2(self) -> Option<u32> {
        Some(match self.0 {
            0 => 0,
            1 | 2 => 8,
            5 | 6 | 21..=23 => 12,
            9 | 10 | 17 | 18 | 24..=27 => 16,
            _ => return None,
        })
    }

    fn standard(self) -> bool {
        matches!(self.0, 1 | 5 | 9 | 17 | 21 | 25)
    }

    fn display(self) -> bool {
        matches!(self.0, 2 | 6 | 10 | 18 | 22 | 26)
    }

    fn z_order(self) -> bool {
        self.0 == 24
    }

    /// Pipe and bank XOR modes (`_T`, `_X`): their addresses depend on the
    /// GPU's pipe configuration. [`Layout`] addresses them as Series S lays
    /// them out (see `coordinate_masks`).
    pub fn xor(self) -> bool {
        self.0 >= 16
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dimension {
    Tex1d,
    Tex2d,
    Tex3d,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The description makes no texture (zero size, bad element size, a
    /// mode this dimension cannot use, too many mips).
    Invalid,
    /// A valid layout whose addressing is not implemented here.
    Unsupported,
    /// A buffer is smaller than the layout or the rows need.
    TooSmall,
}

/// One plane of a texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desc {
    pub dimension: Dimension,
    /// In texels.
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture, else the array size.
    pub depth: u32,
    pub mips: u32,
    /// 1, 2, 4, 8 or 16.
    pub element_bytes: u32,
    /// Texels per element side: 1, or 4 for block compression.
    pub block: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

/// Elements along one side of mip `mip`, as data and copies see it: texels
/// halve rounding down (to at least 1), then round up to whole elements.
fn dim(texels: u32, mip: u32, block: u32) -> u32 {
    (texels >> mip).max(1).div_ceil(block)
}

/// Elements along one side of mip `mip` for placement (padding, tail,
/// offsets): addrlib halves mip 0's elements rounding up, which can be one
/// more than [`dim`] for odd sizes.
fn padded_dim(texels: u32, mip: u32, block: u32) -> u32 {
    texels.max(1).div_ceil(block).div_ceil(1 << mip)
}

/// Where one mip lives inside a slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mip {
    /// Size in elements (depth 1 unless the texture is 3D).
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// Padded size in elements: whole blocks, or the tail's share of one.
    pub pitch: u32,
    pub rows: u32,
    pub depth_pitch: u32,
    /// Byte offset of its first block in the slice (0 in the tail).
    pub offset: u64,
    /// In the mip tail: byte offset inside the tail block and the element
    /// position the mip starts at.
    pub tail: Option<Tail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tail {
    pub offset: u32,
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub desc: Desc,
    /// Block dimensions in elements (linear: the pitch alignment, 1, 1).
    pub block: [u32; 3],
    /// 3D blocks span `block[2]` depth slices (GFX10 3D `S` and `D` modes).
    pub thick: bool,
    /// Array slices, depth slabs of `block[2]` slices (thick), or depth
    /// slices (thin and linear 3D).
    pub slices: u32,
    /// Bytes of one slice: its whole mip chain.
    pub slice_size: u64,
    pub size: u64,
    pub alignment: u64,
    /// The first mip in the tail; `mips.len()` without one.
    pub first_tail_mip: u32,
    pub mips: Vec<Mip>,
    /// Byte offsets inside a block for each coordinate, per axis.
    /// Empty for linear and unsupported modes.
    pattern: &'static SwizzlePattern,
}

/// Where coordinates land inside a block, per axis: x, y, and z (the depth
/// inside a thick block; for thin layouts the array or depth slice, which
/// only the XOR modes use).
///
/// Every mode's in-block offset is linear over GF(2) in the coordinate
/// bits: the XOR of one mask per set bit. Without pipe or bank XOR each
/// mask is one address bit and only coordinates inside the block have one;
/// the XOR modes add bits to the masks and give masks to some coordinate
/// bits above the block (and to slices). The block index is added apart.
#[derive(Debug, PartialEq, Eq)]
struct SwizzlePattern {
    /// The offset for each coordinate inside the block (0..block).
    low: [Vec<u32>; 3],
    /// The masks of the coordinate bits above the block, from the first
    /// one up (x / block width, ...); empty without XOR.
    high: [Vec<u32>; 3],
}

static EMPTY_PATTERN: SwizzlePattern = SwizzlePattern {
    low: [const { Vec::new() }; 3],
    high: [const { Vec::new() }; 3],
};

impl SwizzlePattern {
    fn new(masks: [Vec<u32>; 3], block: [u32; 3]) -> SwizzlePattern {
        let mut low: [Vec<u32>; 3] = Default::default();
        let mut high: [Vec<u32>; 3] = Default::default();
        for axis in 0..3 {
            let inside = block[axis].trailing_zeros() as usize;
            let mut m = masks[axis].clone();
            m.resize(m.len().max(inside), 0);
            low[axis] = spread(&m[..inside]);
            let mut above = m[inside..].to_vec();
            while above.last() == Some(&0) {
                above.pop();
            }
            high[axis] = above;
        }
        SwizzlePattern { low, high }
    }
}

/// The XOR of the masks of the set bits of `v` (`v` counts blocks, the
/// coordinate above the block).
#[inline]
fn fold(masks: &[u32], v: u32) -> u32 {
    let mut v = if masks.len() < 32 { v & ((1 << masks.len()) - 1) } else { v };
    let mut out = 0;
    while v != 0 {
        out ^= masks[v.trailing_zeros() as usize];
        v &= v - 1;
    }
    out
}

/// Masks of the XOR modes measured from the console's layout library on
/// Series S where no short rule gives them (see [`coordinate_masks`]):
/// for each bit of x, y and z (thin: the slice), from bit 0, the address
/// bits inside the 64 KiB block it flips. By log2 of the element size.
struct Masks {
    x: &'static [u16],
    y: &'static [u16],
    z: &'static [u16],
}

/// `64KB_R_X`, thin (2D, 1D, 3D by depth slice).
const R_X: [Masks; 5] = [
    // 1-byte elements, block 256x256.
    Masks {
        x: &[0x0001, 0x0002, 0x0004, 0x0008, 0x0200, 0x0c00, 0x1100, 0x4000, 0x8000, 0x2000],
        y: &[0x0010, 0x0020, 0x0040, 0x0080, 0x0300, 0x0400, 0x2100, 0x8000, 0x4000],
        z: &[0x0400, 0x0200],
    },
    // 2-byte elements, block 256x128.
    Masks {
        x: &[0x0002, 0x0004, 0x0008, 0x0080, 0x0200, 0x1400, 0x2100, 0x8000, 0x4000],
        y: &[0x0010, 0x0020, 0x0040, 0x0800, 0x0300, 0x0400, 0x4100, 0x8000, 0x2000],
        z: &[0x0400, 0x0200],
    },
    // 4-byte elements, block 128x128.
    Masks {
        x: &[0x0004, 0x0008, 0x0040, 0x0800, 0x0200, 0x2400, 0x4100, 0x8000],
        y: &[0x0010, 0x0020, 0x0080, 0x1000, 0x0300, 0x0400, 0x8100, 0x4000, 0x2000],
        z: &[0x0400, 0x0200],
    },
    // 8-byte elements, block 128x64.
    Masks {
        x: &[0x0008, 0x0020, 0x0040, 0x1000, 0x0200, 0x4400, 0x8100, 0x2000],
        y: &[0x0010, 0x0080, 0x0800, 0x2000, 0x0300, 0x0400, 0x8100, 0x4000],
        z: &[0x0400, 0x0200],
    },
    // 16-byte elements, block 64x64.
    Masks {
        x: &[0x0010, 0x0040, 0x0800, 0x2000, 0x0200, 0x8400, 0x4100],
        y: &[0x0020, 0x0080, 0x1000, 0x4000, 0x0300, 0x0400, 0x8100, 0x2000],
        z: &[0x0400, 0x0200],
    },
];

/// `64KB_Z_X`, thin: `R_X` but for the 256-byte micro tile (Morton order).
/// The library has no 16-byte elements in it.
const Z_X: [Masks; 4] = [
    Masks {
        x: &[0x0001, 0x0004, 0x0010, 0x0040, 0x0200, 0x0c00, 0x1100, 0x4000, 0x8000, 0x2000],
        y: &[0x0002, 0x0008, 0x0020, 0x0080, 0x0300, 0x0400, 0x2100, 0x8000, 0x4000],
        z: &[0x0400, 0x0200],
    },
    Masks {
        x: &[0x0002, 0x0008, 0x0020, 0x0080, 0x0200, 0x1400, 0x2100, 0x8000, 0x4000],
        y: &[0x0004, 0x0010, 0x0040, 0x0800, 0x0300, 0x0400, 0x4100, 0x8000, 0x2000],
        z: &[0x0400, 0x0200],
    },
    Masks {
        x: &[0x0004, 0x0010, 0x0040, 0x0800, 0x0200, 0x2400, 0x4100, 0x8000],
        y: &[0x0008, 0x0020, 0x0080, 0x1000, 0x0300, 0x0400, 0x8100, 0x4000, 0x2000],
        z: &[0x0400, 0x0200],
    },
    Masks {
        x: &[0x0008, 0x0020, 0x0080, 0x1000, 0x0200, 0x4400, 0x8100, 0x2000],
        y: &[0x0010, 0x0040, 0x0800, 0x2000, 0x0300, 0x0400, 0x8100, 0x4000],
        z: &[0x0400, 0x0200],
    },
];

/// `64KB_D_X` 3D (thick blocks of the `S` 3D size, its own order). The
/// library copies none with 8- or 16-byte elements.
const D_X_3D: [Masks; 3] = [
    // 1-byte elements, block 64x32x32.
    Masks {
        x: &[0x0001, 0x0002, 0x0040, 0x4000, 0x0200, 0x0400, 0x0100],
        y: &[0x0008, 0x0010, 0x0800, 0x1000, 0x0300, 0x0400, 0x0100],
        z: &[0x0004, 0x0020, 0x0080, 0x2000, 0x8000],
    },
    // 2-byte elements, block 32x32x32.
    Masks {
        x: &[0x0002, 0x0010, 0x2000, 0x8000, 0x0200, 0x0400, 0x0100],
        y: &[0x0008, 0x0040, 0x0400, 0x1000, 0x0300, 0x0400, 0x0100],
        z: &[0x0004, 0x0020, 0x0080, 0x0800, 0x4000],
    },
    // 4-byte elements, block 32x32x16.
    Masks {
        x: &[0x0004, 0x0010, 0x2000, 0x8000, 0x0200, 0x0400, 0x0100],
        y: &[0x0008, 0x0040, 0x0400, 0x1000, 0x0300, 0x0400, 0x0100],
        z: &[0x0020, 0x0080, 0x0800, 0x4000],
    },
];

/// For each axis, the in-block address bits each coordinate bit flips,
/// from bit 0 up; `None` where there is no addressing.
///
/// Without XOR: the bit [`pattern`] gives. The `S` and `D` XOR modes
/// (`_T`, `_X`, 2D and thick 3D) follow one rule, found by measuring the
/// console's layout library on Series S and checked against it address
/// for address (`tests/xg_corpus.rs`): carry the mode's plain pattern on
/// past the block (bits 16, 17... of a 64 KiB block, 12, 13... of a 4 KiB
/// one, in the same axis order), then fold the bits just above the three
/// pipe bits onto them, mirrored: thin, address bit 10 takes bit 11, 9
/// takes 12, 8 takes 13; thick, 10 takes 11 and 12, 9 takes 13 and 14, 8
/// takes 15 and 16. `_X` modes fold bits from outside the block too and
/// flip bit 10 for odd array slices and 9 for slices 2 and 3 (of each 4);
/// `_T` modes fold only bits inside the block and ignore the slice.
///
/// `R_X` and `Z_X` (thin) and `D_X` (thick 3D) have no such short rule
/// here and take tables measured from the same library ([`R_X`], [`Z_X`],
/// [`D_X_3D`]): numbers only, by an offline probe of its element offsets,
/// one coordinate bit at a time; nothing of the library is in the repo.
/// Its pipe bits are still regular in them: bit 9 is x4 ^ y4, bit 10
/// x5 ^ y5, bit 8 y4 ^ x6 ^ y6, in elements.
///
/// shortcut: the masks are Series S's (the title's console); Series X has
/// more pipes and other masks. `4KB_R_X` has none (the library refuses
/// every texture in it).
fn coordinate_masks(swizzle: Swizzle, thick: bool, element_log2: u32, block_log2: u32) -> Option<[Vec<u32>; 3]> {
    let e = element_log2 as usize;
    let measured = |t: &Masks| [t.x, t.y, t.z].map(|m| m.iter().map(|&v| u32::from(v)).collect());
    match swizzle.0 {
        24 if !thick => return Z_X.get(e).map(measured),
        27 if !thick => return R_X.get(e).map(measured),
        26 if thick => return D_X_3D.get(e).map(measured),
        23 | 24 | 27 => return None,
        _ => {}
    }
    let kind = if thick { 2 } else { usize::from(swizzle.display()) };
    let xor = swizzle.xor();
    let tiled_resource = matches!(swizzle.0, 17 | 18);
    let top = if xor { 17 } else { block_log2 };
    let width = if thick { 2 } else { 1 };
    let mut masks = pattern(kind, element_log2, top).map(|bits| {
        bits.iter()
            .map(|&a| {
                let mut m = if a < block_log2 { 1 << a } else { 0 };
                if xor && !(tiled_resource && a >= block_log2) {
                    for i in 0..3 {
                        if (11 + width * i..11 + width * (i + 1)).contains(&a) {
                            m ^= 1 << (10 - i);
                        }
                    }
                }
                m
            })
            .collect()
    });
    if xor && !thick && !tiled_resource {
        masks[2] = vec![1 << 10, 1 << 9];
    }
    Some(masks)
}

/// Micro tile (256 bytes) patterns by log2 of the element size: for each
/// address bit, the element coordinate bit it takes (`x0`, `y1`, `z0`...),
/// `--` for the bits inside an element. Thin `S`, thin `D`, thick `S`
/// (also the `D` 3D modes). From addrlib's `GFX10_SW_256_S_RBPLUS`,
/// `GFX10_SW_256_D_RBPLUS` and `GFX10_SW_4K_S3_RBPLUS` patterns; the larger
/// blocks add bits Y, X (thin) or Y, X, Z (thick) in turn.
const MICRO: [[&[u8; 16]; 5]; 3] = [
    [
        b"x0x1x2x3y0y1y2y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1y2x2",
        b"------x0y0y1x1x2",
        b"--------y0y1x0x1",
    ],
    [
        b"x0x1x2y1y0y2x3y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1x2y2",
        b"------x0y0x1x2y1",
        b"--------x0y0x1y1",
    ],
    [
        b"x0x1z0y0z1y1x2z2",
        b"--x0z0y0z1y1x1z2",
        b"----x0y0z0y1x1z1",
        b"------x0z0y0x1z1",
        b"--------z0y0x0z1",
    ],
];

/// For each axis, the address bit each coordinate bit lands on, for
/// address bits below `top` (the block's log2 size, or past it to carry
/// the pattern on beyond the block).
fn pattern(kind: usize, element_log2: u32, top: u32) -> [Vec<u32>; 3] {
    let mut axes: [Vec<u32>; 3] = Default::default();
    let micro = MICRO[kind][element_log2 as usize];
    for bit in 0..8u32 {
        let (axis, index) = (micro[2 * bit as usize], micro[2 * bit as usize + 1]);
        let axis = match axis {
            b'x' => 0,
            b'y' => 1,
            b'z' => 2,
            _ => continue,
        };
        let index = usize::from(index - b'0');
        let to = &mut axes[axis];
        if to.len() <= index {
            to.resize(index + 1, 0);
        }
        to[index] = bit;
    }
    let order: &[usize] = if kind == 2 { &[1, 0, 2] } else { &[1, 0] };
    for (bit, axis) in (8..top).zip(order.iter().cycle()) {
        axes[*axis].push(bit);
    }
    axes
}

/// Byte offsets inside a block for coordinates 0..2^masks of one axis:
/// the XOR of the masks of each coordinate's set bits.
fn spread(masks: &[u32]) -> Vec<u32> {
    (0..1u32 << masks.len())
        .map(|c| {
            masks
                .iter()
                .enumerate()
                .filter(|&(i, _)| (c >> i) & 1 != 0)
                .fold(0, |out, (_, &m)| out ^ m)
        })
        .collect()
}

/// Tables depend only on the mode, whether the blocks are thick, and the
/// element size (which give the block). Texture extents, mip placement
/// and array slices only affect the base address, so layouts with the
/// same key share these immutable tables. `None`: no addressing.
fn shared_pattern(
    swizzle: Swizzle,
    thick: bool,
    element_log2: u32,
    block_log2: u32,
    block: [u32; 3],
) -> Option<&'static SwizzlePattern> {
    // Indexed by mode, thick, then element size.
    static PATTERNS: [[[OnceLock<Option<SwizzlePattern>>; 5]; 2]; 32] =
        [const { [const { [const { OnceLock::new() }; 5] }; 2] }; 32];
    PATTERNS[swizzle.0 as usize & 31][usize::from(thick)][element_log2 as usize]
        .get_or_init(|| {
            coordinate_masks(swizzle, thick, element_log2, block_log2).map(|m| SwizzlePattern::new(m, block))
        })
        .as_ref()
}

const MAX_MIPS: u32 = 16;

/// The largest width, height and depth (or array size) accepted, in texels.
/// GFX10's image descriptors hold at most 16384 texels per side, so no
/// texture the GPU can use is refused. The bound also keeps every size
/// computed below within `u64` (and its `u32` steps), which unchecked
/// values from a title would otherwise overflow.
const MAX_EXTENT: u32 = 1 << 14;

/// 256-byte micro tile dimensions by log2 element size, 2D and 3D.
const BLOCK_256_2D: [[u32; 2]; 5] = [[16, 16], [16, 8], [8, 8], [8, 4], [4, 4]];
const BLOCK_256_3D: [[u32; 3]; 5] = [[8, 4, 8], [4, 4, 8], [4, 4, 4], [4, 2, 4], [2, 2, 4]];
const BLOCK_1K_3D: [[u32; 3]; 5] = [[16, 8, 8], [8, 8, 8], [8, 8, 4], [8, 4, 4], [4, 4, 4]];

impl Layout {
    pub fn new(desc: &Desc) -> Result<Layout, Error> {
        let d = *desc;
        let block_log2 = d.swizzle.block_log2().ok_or(Error::Invalid)?;
        let valid = (1..=MAX_EXTENT).contains(&d.width)
            && (1..=MAX_EXTENT).contains(&d.height)
            && (1..=MAX_EXTENT).contains(&d.depth)
            && (1..=MAX_MIPS).contains(&d.mips)
            && d.element_bytes.is_power_of_two()
            && d.element_bytes <= 16
            && matches!(d.block, 1 | 4)
            && d.samples.is_power_of_two()
            && d.samples <= 8
            && (d.samples == 1
                || (d.block == 1
                    && d.dimension == Dimension::Tex2d
                    && d.mips == 1
                    && d.swizzle != Swizzle::LINEAR))
            && (d.dimension != Dimension::Tex1d || d.height == 1)
            && (d.dimension != Dimension::Tex3d
                || matches!(d.swizzle.0, 0 | 5 | 9 | 17 | 21 | 24..=27));
        if !valid {
            return Err(Error::Invalid);
        }
        if block_log2 == 0 {
            Ok(Layout::linear(d))
        } else {
            Ok(Layout::tiled(d, block_log2))
        }
    }

    /// `HwlComputeSurfaceInfoLinear`: rows aligned to 256 bytes, mips packed
    /// smallest first, a 3D texture's depth slices each hold the chain.
    fn linear(d: Desc) -> Layout {
        let bpe = u64::from(d.element_bytes);
        let align = 256 / d.element_bytes;
        let three_d = d.dimension == Dimension::Tex3d;
        let mut mips = vec![];
        let mut offset = 0;
        for i in (0..d.mips).rev() {
            let h = padded_dim(d.height, i, d.block);
            let pitch = padded_dim(d.width, i, d.block).next_multiple_of(align);
            mips.push(Mip {
                width: dim(d.width, i, d.block),
                height: dim(d.height, i, d.block),
                depth: if three_d { dim(d.depth, i, 1) } else { 1 },
                pitch,
                rows: h,
                depth_pitch: if three_d { d.depth } else { 1 },
                offset,
                tail: None,
            });
            offset += u64::from(pitch) * u64::from(h) * bpe;
        }
        mips.reverse();
        Layout {
            desc: d,
            block: [align, 1, 1],
            thick: false,
            slices: d.depth,
            slice_size: offset,
            size: offset * u64::from(d.depth),
            alignment: 256,
            first_tail_mip: d.mips,
            mips,
            pattern: &EMPTY_PATTERN,
        }
    }

    fn tiled(d: Desc, block_log2: u32) -> Layout {
        let element_log2 = d.element_bytes.trailing_zeros();
        let bpe = u64::from(d.element_bytes);
        let block_bytes = 1u64 << block_log2;
        let thick = d.dimension == Dimension::Tex3d && (d.swizzle.standard() || d.swizzle.display());
        let block = if thick {
            // ComputeThickBlockDimension
            let amp = (block_log2 - 10) / 3;
            let rest = (block_log2 - 10) % 3;
            let b = BLOCK_1K_3D[element_log2 as usize];
            [b[0] << amp, b[1] << (amp + rest / 2), b[2] << (amp + u32::from(rest != 0))]
        } else {
            // ComputeThinBlockDimension
            let samples_log2 = d.samples.trailing_zeros();
            let elements_log2 = block_log2 - element_log2 - samples_log2;
            let wide = samples_log2 & 1 == 0 || block_log2 & 1 != 0;
            let w = (elements_log2 + u32::from(wide)) / 2;
            [1 << w, 1 << (elements_log2 - w), 1]
        };
        let slices = d.depth.next_multiple_of(block[2]);
        let three_d = d.dimension == Dimension::Tex3d;
        // Mip depths placed by a thick layout (thin ones store depth as
        // slices).
        let mip_depth = |i: u32| if thick { padded_dim(d.depth, i, 1) } else { 1 };
        let depth_of = |i: u32| if three_d { dim(d.depth, i, 1) } else { 1 };
        let (width, height) = (|i| dim(d.width, i, d.block), |i| dim(d.height, i, d.block));
        let padded = |i| (padded_dim(d.width, i, d.block), padded_dim(d.height, i, d.block));
        let mut mips = Vec::with_capacity(d.mips as usize);
        let mut first_tail_mip = d.mips;
        let mut slice_size = 0u64;
        if d.mips == 1 {
            mips.push(Mip {
                width: width(0),
                height: height(0),
                depth: depth_of(0),
                pitch: width(0).next_multiple_of(block[0]),
                rows: height(0).next_multiple_of(block[1]),
                depth_pitch: if three_d { slices } else { 1 },
                offset: 0,
                tail: None,
            });
            slice_size = u64::from(mips[0].pitch)
                * u64::from(mips[0].rows)
                * bpe
                * u64::from(d.samples);
        } else {
            // GetMipTailDim: the largest mip the tail takes.
            let mut tail_max = block;
            if thick {
                match block_log2 % 3 {
                    0 => tail_max[1] >>= 1,
                    1 => tail_max[0] >>= 1,
                    _ => tail_max[2] >>= 1,
                }
            } else {
                tail_max[0] >>= 1;
            }
            // GetMaxNumMipsInTail; 256-byte blocks have no tail
            // (`ComputeSurfaceInfoMicroTiled`).
            let effective = if thick {
                block_log2 - (block_log2 - 8) / 3
            } else {
                block_log2
            };
            let max_in_tail = match effective {
                8 => 0,
                9..=11 => 1 + (1 << (effective - 9)),
                _ => effective - 4,
            };
            // dsMipmapHtileFix: 8- and 16-bit depth enter the tail as 32-bit.
            let mut fixed = tail_max;
            if d.swizzle.z_order() && element_log2 <= 1 {
                let b = BLOCK_256_2D[element_log2 as usize];
                fixed[0] /= b[0] / BLOCK_256_2D[2][0];
                fixed[1] /= b[1] / BLOCK_256_2D[2][1];
            }
            let mut sizes = vec![];
            for i in 0..d.mips {
                let (w, h) = padded(i);
                if w <= fixed[0] && h <= fixed[1] && d.mips - i <= max_in_tail {
                    first_tail_mip = i;
                    slice_size += block_bytes / u64::from(block[2]);
                    break;
                }
                let pitch = w.next_multiple_of(block[0]);
                let rows = h.next_multiple_of(block[1]);
                let depth = mip_depth(i).next_multiple_of(block[2]);
                let one = u64::from(pitch) * u64::from(rows) * bpe;
                slice_size += one;
                sizes.push(one * u64::from(block[2]));
                mips.push(Mip {
                    width: width(i),
                    height: height(i),
                    depth: depth_of(i),
                    pitch,
                    rows,
                    depth_pitch: if three_d { depth } else { 1 },
                    offset: 0,
                    tail: None,
                });
            }
            // Standard mips from the smallest up, after the tail block.
            let mut offset = if first_tail_mip < d.mips {
                block_bytes
            } else {
                0
            };
            for i in (0..first_tail_mip as usize).rev() {
                mips[i].offset = offset;
                offset += sizes[i];
            }
            let micro = if thick {
                let b = BLOCK_256_3D[element_log2 as usize];
                [b[0], b[1]]
            } else {
                BLOCK_256_2D[element_log2 as usize]
            };
            let (mut pitch, mut rows) = (tail_max[0], tail_max[1]);
            for i in first_tail_mip..d.mips {
                let m = max_in_tail - 1 - (i - first_tail_mip);
                let offset = if m > 6 { 16 << m } else { m << 8 };
                // Address bits 8.. of the offset, odd ones x, even ones y.
                let bits = |from: u32| (0..6).map(|b| ((offset >> (from + 2 * b)) & 1) << b).sum();
                let (mut x, mut y): (u32, u32) = (bits(9), bits(8));
                if block_log2 & 1 != 0 {
                    std::mem::swap(&mut x, &mut y);
                    if element_log2 & 1 != 0 {
                        y = (y << 1) | (x & 1);
                        x >>= 1;
                    }
                }
                mips.push(Mip {
                    width: width(i),
                    height: height(i),
                    depth: depth_of(i),
                    pitch,
                    rows,
                    depth_pitch: if thick {
                        mip_depth(i).next_multiple_of(BLOCK_256_3D[element_log2 as usize][2])
                    } else {
                        1
                    },
                    offset: 0,
                    tail: Some(Tail {
                        offset,
                        x: x * micro[0],
                        y: y * micro[1],
                    }),
                });
                pitch = (pitch >> 1).max(micro[0]);
                rows = (rows >> 1).max(micro[1]);
            }
        }
        // Thick layouts store each depth slab's chain together.
        let slab = if thick { u64::from(block[2]) } else { 1 };
        let slice_size = slice_size * slab;
        let slices = slices / block[2];
        let pattern = if d.samples == 1 {
            shared_pattern(d.swizzle, thick, element_log2, block_log2, block).unwrap_or(&EMPTY_PATTERN)
        } else {
            &EMPTY_PATTERN
        };
        Layout {
            desc: d,
            block,
            thick,
            slices,
            slice_size,
            size: slice_size * u64::from(slices),
            alignment: block_bytes,
            first_tail_mip,
            mips,
            pattern,
        }
    }

    /// Whether [`Layout::offset`] and the copies work for this layout:
    /// single-sampled, in any mode the console's library copies (the XOR
    /// modes as on Series S), except `4KB_R_X`, which it refuses.
    ///
    /// shortcut: no addressing for MSAA. Its samples are linear in the same
    /// way (a mask per sample bit, measured), but the masks of x and y
    /// change with the sample count, the library gives no MSAA copies to
    /// check against, and the host cannot copy a buffer into an MSAA
    /// texture; add it when a title reads or writes MSAA memory itself.
    pub fn addressable(&self) -> bool {
        self.desc.swizzle == Swizzle::LINEAR || !self.pattern.low[0].is_empty()
    }

    /// The slice and the depth inside it for `z` (an array slice or a 3D
    /// depth slice).
    fn split(&self, z: u32) -> (u32, u32) {
        if self.thick {
            (z / self.block[2], z % self.block[2])
        } else {
            (z, 0)
        }
    }

    /// Byte offset of element (`x`, `y`) of mip `mip` in array slice or
    /// depth slice `z`. Coordinates must lie inside the mip.
    pub fn offset(&self, mip: u32, x: u32, y: u32, z: u32) -> Result<u64, Error> {
        let m = self.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = if self.desc.dimension == Dimension::Tex3d {
            m.depth
        } else {
            self.slices
        };
        let inside = x < m.width && y < m.height && z < depth;
        if !inside || !self.addressable() {
            return Err(if inside {
                Error::Unsupported
            } else {
                Error::Invalid
            });
        }
        let (slice, z) = self.split(z);
        let base = u64::from(slice) * self.slice_size + m.offset;
        if self.desc.swizzle == Swizzle::LINEAR {
            let row = u64::from(y) * u64::from(m.pitch) + u64::from(x);
            return Ok(base + row * u64::from(self.desc.element_bytes));
        }
        let (blocks, inside) = self.row(m, y, slice, z);
        Ok(base + blocks + (self.column(m, x) ^ u64::from(inside)))
    }

    /// The parts of an address that depend on the row, the slice (`slice`:
    /// the array or depth slice, or a thick layout's slab) and the depth
    /// `z` inside a thick block: the bytes its blocks add, and the bits it
    /// flips inside the block.
    fn row(&self, m: &Mip, y: u32, slice: u32, z: u32) -> (u64, u32) {
        let [bw, bh, _] = self.block;
        let p = self.pattern;
        let log2 = self.alignment.trailing_zeros();
        // In the tail the pattern of the shifted position gives the mip's
        // offset inside the tail block.
        let y = y + m.tail.map_or(0, |t| t.y);
        let blocks = u64::from(y / bh) * u64::from(m.pitch / bw);
        let inside = p.low[1][(y % bh) as usize]
            ^ fold(&p.high[1], y / bh)
            ^ p.low[2][z as usize]
            ^ fold(&p.high[2], slice);
        (blocks << log2, inside)
    }

    /// The part of an address that depends on the column: the bytes of
    /// the blocks before it plus its offset inside its block (the row's
    /// bits are XORed into the latter, below the block bits).
    fn column(&self, m: &Mip, x: u32) -> u64 {
        let bw = self.block[0];
        let p = self.pattern;
        let x = x + m.tail.map_or(0, |t| t.x);
        (u64::from(x / bw) << self.alignment.trailing_zeros())
            | u64::from(p.low[0][(x % bw) as usize] ^ fold(&p.high[0], x / bw))
    }

    /// Depth slices a subresource of mip `mip` covers: the mip's depth for
    /// 3D textures, else 1 (one array slice).
    pub fn subresource_depth(&self, mip: u32) -> u32 {
        self.mips.get(mip as usize).map_or(0, |m| m.depth)
    }

    /// The bytes from the texture's start that mip `first` and the smaller
    /// ones take: the smaller a mip, the nearer the start it lies, so a
    /// title that streams textures has memory for the smaller mips only and
    /// another texture right behind them. All of the layout where slices
    /// follow each other (each holds its whole chain).
    pub fn bytes_from(&self, first: u32) -> u64 {
        let whole = first == 0
            || self.slices != 1
            || self.thick
            || self.desc.dimension == Dimension::Tex3d
            || self.desc.samples != 1
            || first >= self.desc.mips;
        if whole {
            return self.size;
        }
        self.mips[first as usize..]
            .iter()
            .map(|m| match m.tail {
                Some(_) => self.alignment,
                None => m.offset + u64::from(m.pitch) * u64::from(m.rows) * u64::from(self.desc.element_bytes),
            })
            .max()
            .unwrap_or(self.size)
            .min(self.size)
    }

    /// For a linear layout, where subresource `mip` of array slice `slice`
    /// already lies as rows a host copy can take as they are: its byte
    /// offset, row pitch and depth-slice pitch. Its rows are 256-byte
    /// aligned, as a host buffer-to-texture copy wants them, so the copy
    /// needs no detile pass (only a check that the host's pitch is the
    /// same, and for a copy straight out of title memory, that the offset
    /// is 512-byte aligned). `None` for tiled layouts.
    pub fn linear_rows(&self, mip: u32, slice: u32) -> Option<(u64, usize, usize)> {
        let m = self.mips.get(mip as usize)?;
        if self.desc.swizzle != Swizzle::LINEAR || slice >= self.slices {
            return None;
        }
        let three_d = self.desc.dimension == Dimension::Tex3d;
        if three_d && slice != 0 {
            return None;
        }
        let row = m.pitch as usize * self.desc.element_bytes as usize;
        // A linear 3D texture's depth slices each hold the whole chain.
        let depth = if three_d { self.slice_size as usize } else { row * m.rows as usize };
        Some((u64::from(slice) * self.slice_size + m.offset, row, depth))
    }

    /// Copies one subresource out of tiled memory (the whole texture,
    /// [`Layout::size`] bytes, or the [`Layout::bytes_from`] of the mip)
    /// into linear rows: mip `mip` of array slice
    /// `slice` (3D: every depth slice of the mip, `slice` 0). Rows are
    /// `row_pitch` bytes apart, depth slices `depth_pitch`.
    pub fn detile(
        &self,
        tiled: &[u8],
        mip: u32,
        slice: u32,
        linear: &mut [u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk::<true>(tiled, linear, mip, slice, row_pitch, depth_pitch)
    }

    /// The reverse of [`Layout::detile`]: linear rows into tiled memory.
    pub fn tile(
        &self,
        tiled: &mut [u8],
        mip: u32,
        slice: u32,
        linear: &[u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk::<false>(linear, tiled, mip, slice, row_pitch, depth_pitch)
    }

    /// Copies contiguous runs in one direction between the two layouts.
    #[allow(clippy::too_many_arguments)]
    fn walk<const DETILE: bool>(
        &self,
        src: &[u8],
        dst: &mut [u8],
        mip: u32,
        slice: u32,
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        let m = self.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = m.depth;
        let first = if self.desc.dimension == Dimension::Tex3d {
            if slice != 0 {
                return Err(Error::Invalid);
            }
            0
        } else {
            slice
        };
        if first >= self.slices {
            return Err(Error::Invalid);
        }
        if !self.addressable() {
            return Err(Error::Unsupported);
        }
        let n = self.desc.element_bytes as usize;
        let bytes = m.width as usize * n;
        let slice_bytes = (m.height as usize - 1)
            .checked_mul(row_pitch)
            .and_then(|offset| offset.checked_add(bytes))
            .ok_or(Error::TooSmall)?;

        // Multiple depth slices must not overwrite each other.
        if depth > 1 && depth_pitch < slice_bytes {
            return Err(Error::TooSmall);
        }

        let need = (depth as usize - 1)
            .checked_mul(depth_pitch)
            .and_then(|offset| offset.checked_add(slice_bytes))
            .ok_or(Error::TooSmall)?;
        let (tiled_len, linear_len) = if DETILE {
            (src.len(), dst.len())
        } else {
            (dst.len(), src.len())
        };
        let tiled_need = if DETILE { self.bytes_from(mip) } else { self.size };
        if tiled_len < tiled_need as usize || linear_len < need || row_pitch < bytes {
            return Err(Error::TooSmall);
        }
        let linear = self.desc.swizzle == Swizzle::LINEAR;
        // The row and depth contribute one common base to every column, and
        // in the XOR modes bits XORed into every column's offset inside its
        // block (above the bits that step through a run), so the same
        // contiguous runs repeat on every row, including mip tails.
        let mut runs = Vec::new();
        if !linear {
            let mut first_linear = 0;
            let mut first_tiled = self.column(m, 0) as usize;
            for x in 1..m.width {
                let offset = self.column(m, x) as usize;
                let at = x as usize * n;
                if offset != first_tiled + (at - first_linear) {
                    runs.push((first_tiled, first_linear, at - first_linear));
                    first_tiled = offset;
                    first_linear = at;
                }
            }
            runs.push((first_tiled, first_linear, bytes - first_linear));
        }
        // A mip can end partway through the last run. Check the other runs
        // once so each row can copy them as fixed-size chunks.
        let (body, last) = runs.split_at(runs.len().saturating_sub(1));
        let chunk_size = body.first().map(|run| run.2).filter(|&size| {
            body.iter()
                .all(|&(offset, _, len)| len == size && offset.is_multiple_of(size))
        });
        // The address bits that step within some run: a row's XOR bits
        // must leave them alone for its runs to stay whole (they do in
        // every mode: a row and a column share only pipe and bank bits,
        // from 256 up, and no run crosses a 256-byte micro tile).
        let stepping = runs.iter().fold(0usize, |acc, &(offset, _, len)| {
            let changed = offset ^ (offset + len.max(1) - 1);
            acc | usize::MAX.checked_shr(changed.leading_zeros()).unwrap_or(0)
        });
        for z in 0..depth {
            let (s, inner) = self.split(first + z);
            let base = u64::from(s) * self.slice_size + m.offset;
            for y in 0..m.height {
                let linear_row = z as usize * depth_pitch + y as usize * row_pitch;
                if linear {
                    let tiled_row = base + u64::from(y) * u64::from(m.pitch) * n as u64;
                    copy_run::<DETILE>(src, dst, tiled_row as usize, linear_row, bytes);
                    continue;
                }
                let (blocks, inside) = self.row(m, y, s, inner);
                let tiled_row = (base + blocks) as usize;
                let xor = inside as usize;
                if xor & stepping != 0 {
                    // Never seen; element by element to stay exact.
                    for x in 0..m.width {
                        let tiled = tiled_row + (self.column(m, x) as usize ^ xor);
                        copy_run::<DETILE>(src, dst, tiled, linear_row + x as usize * n, n);
                    }
                    continue;
                }
                match chunk_size {
                    Some(8) if (tiled_row | xor).is_multiple_of(8) => {
                        copy_runs::<8, DETILE>(src, dst, body, tiled_row, xor, linear_row)
                    }
                    Some(16) if (tiled_row | xor).is_multiple_of(16) => {
                        copy_runs::<16, DETILE>(src, dst, body, tiled_row, xor, linear_row)
                    }
                    Some(32) if (tiled_row | xor).is_multiple_of(32) => {
                        copy_runs::<32, DETILE>(src, dst, body, tiled_row, xor, linear_row)
                    }
                    _ => copy_runs::<0, DETILE>(src, dst, body, tiled_row, xor, linear_row),
                }
                copy_runs::<0, DETILE>(src, dst, last, tiled_row, xor, linear_row);
            }
        }
        Ok(())
    }
}

fn copy_run<const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    tiled: usize,
    linear: usize,
    len: usize,
) {
    let (from, to) = if DETILE {
        (tiled, linear)
    } else {
        (linear, tiled)
    };
    dst[to..][..len].copy_from_slice(&src[from..][..len]);
}

/// A row of equal runs is contiguous in linear memory. Treat it as a
/// slice of arrays so only the tiled chunk needs a bounds check per copy.
/// Use the byte ranges for irregular runs and the last run of each row.
/// `xor`: the row's bits flipped in each run's offset inside its block.
fn copy_runs<const N: usize, const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    runs: &[(usize, usize, usize)],
    tiled_row: usize,
    xor: usize,
    linear_row: usize,
) {
    if N == 0 {
        for &(tiled, linear, len) in runs {
            copy_run::<DETILE>(src, dst, tiled_row + (tiled ^ xor), linear_row + linear, len);
        }
    } else if DETILE {
        let tiled = src.as_chunks::<N>().0;
        let linear = dst[linear_row..][..runs.len() * N].as_chunks_mut::<N>().0;
        for (out, &(offset, ..)) in linear.iter_mut().zip(runs) {
            *out = tiled[(tiled_row + (offset ^ xor)) / N];
        }
    } else {
        let tiled = dst.as_chunks_mut::<N>().0;
        let linear = src[linear_row..][..runs.len() * N].as_chunks::<N>().0;
        for (input, &(offset, ..)) in linear.iter().zip(runs) {
            tiled[(tiled_row + (offset ^ xor)) / N] = *input;
        }
    }
}

/// What a DXGI format stores per element: bytes, texels per element side
/// (4 for block compression), and whether its stencil is a second plane
/// (the GPU keeps depth and stencil apart).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub bytes: u32,
    pub block: u32,
    pub stencil: bool,
}

/// By DXGI format number. `None` for 96-bit, 1-bit, packed 4:2:2 and video
/// formats.
///
/// shortcut: those formats have no layout here; add them when a title uses
/// one.
pub fn format(dxgi: u32) -> Option<Format> {
    let (bytes, block, stencil) = match dxgi {
        1..=4 => (16, 1, false),
        9..=18 => (8, 1, false),
        19..=22 | 44..=47 => (4, 1, true),
        23..=43 | 67 | 87..=93 | 116 | 117 | 189 | 191 => (4, 1, false),
        48..=59 | 85 | 86 | 115 => (2, 1, false),
        118..=120 => (2, 1, true),
        60..=65 | 190 => (1, 1, false),
        70..=72 | 79..=81 => (8, 4, false),
        73..=78 | 82..=84 | 94..=99 => (16, 4, false),
        _ => return None,
    };
    Some(Format {
        bytes,
        block,
        stencil,
    })
}

/// `D3D12_RESOURCE_FLAGS` bits the console's choice of swizzle mode reads.
pub const ALLOW_RENDER_TARGET: u32 = 1;
pub const ALLOW_DEPTH_STENCIL: u32 = 2;
pub const ALLOW_UNORDERED_ACCESS: u32 = 4;
/// The console's `ALLOW_DCC` resource flag.
pub const ALLOW_DCC: u32 = 0x40_0000;

/// The swizzle mode the console picks for a texture whose description
/// leaves it open (layout field 0, or 2 for a reserved resource), as its
/// layout library suggests it on Series S (checked against the library
/// over sizes 1 to 16384, every element size, mips, arrays, samples and
/// flags; see `tests/xg_corpus.rs`): 1D is linear; depth targets take
/// `64KB_Z_X`. Otherwise:
///
/// - placed: render targets `64KB_R_X`; unordered-access-only 2D
///   textures `4KB_S_X` while mip 0 fits 64 KiB single-sampled, else
///   `64KB_R_X`; the rest (3D UAVs too) `4KB_S`;
/// - reserved: `64KB_D`, except render targets that allow DCC
///   (`64KB_R_X`).
///
/// `dxgi` is the format's number; formats without a layout count as small.
pub fn suggested_swizzle(
    dimension: Dimension,
    dxgi: u32,
    width: u32,
    height: u32,
    samples: u32,
    flags: u32,
    reserved: bool,
) -> Swizzle {
    if dimension == Dimension::Tex1d {
        return Swizzle::LINEAR;
    }
    if flags & ALLOW_DEPTH_STENCIL != 0 {
        return Swizzle::SW_64KB_Z_X;
    }
    let target = flags & ALLOW_RENDER_TARGET != 0;
    if reserved {
        return if target && flags & ALLOW_DCC != 0 {
            Swizzle::SW_64KB_R_X
        } else {
            Swizzle::SW_64KB_D
        };
    }
    if target {
        return Swizzle::SW_64KB_R_X;
    }
    if dimension == Dimension::Tex2d && flags & ALLOW_UNORDERED_ACCESS != 0 {
        let bytes = format(dxgi).map_or(0, |f| {
            // 32-bit depth with 8-bit stencil counts as its 8-byte format.
            let each = if (19..=22).contains(&dxgi) { 8 } else { f.bytes };
            u64::from(width.div_ceil(f.block)) * u64::from(height.div_ceil(f.block)) * u64::from(each)
        });
        return if samples > 1 || bytes > 64 << 10 {
            Swizzle::SW_64KB_R_X
        } else {
            Swizzle::SW_4KB_S_X
        };
    }
    Swizzle::SW_4KB_S
}

/// A texture as the console allocates it: a D3D12-style description with
/// a swizzle mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureDesc {
    pub dimension: Dimension,
    /// In texels.
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture, else the array size.
    pub depth_or_array: u32,
    /// 0: the full chain.
    pub mips: u32,
    /// DXGI format number.
    pub format: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    /// From the start of the texture.
    pub offset: u64,
    pub stencil: bool,
    pub layout: Layout,
}

/// Every data plane of a texture (depth, then stencil), placed one after
/// the other.
///
/// shortcut: no compression metadata planes (HTILE, CMASK, FMASK, DCC);
/// the console adds them to render targets and depth buffers unless the
/// description denies them, so those are smaller here than on the console.
/// The host GPU renders them, so nothing reads that memory; add the planes
/// if a title sizes a pool from console sizes and runs out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Texture {
    pub planes: Vec<Plane>,
    pub size: u64,
    pub alignment: u64,
}

impl Texture {
    pub fn new(desc: &TextureDesc) -> Result<Texture, Error> {
        let f = format(desc.format).ok_or(Error::Invalid)?;
        let depth3d = if desc.dimension == Dimension::Tex3d {
            desc.depth_or_array
        } else {
            1
        };
        let mips = match desc.mips {
            0 => 32 - desc.width.max(desc.height).max(depth3d).max(1).leading_zeros(),
            n => n,
        };
        let plane = |bytes| Desc {
            dimension: desc.dimension,
            width: desc.width,
            height: desc.height,
            depth: desc.depth_or_array,
            mips,
            element_bytes: bytes,
            block: f.block,
            samples: desc.samples.max(1),
            swizzle: desc.swizzle,
        };
        let mut planes = vec![Plane {
            offset: 0,
            stencil: false,
            layout: Layout::new(&plane(f.bytes))?,
        }];
        if f.stencil {
            let layout = Layout::new(&plane(1))?;
            let offset = planes[0].layout.size.next_multiple_of(layout.alignment);
            planes.push(Plane {
                offset,
                stencil: true,
                layout,
            });
        }
        let last = &planes[planes.len() - 1];
        let size = last.offset + last.layout.size;
        let alignment = planes.iter().map(|p| p.layout.alignment).max().unwrap_or(1);
        Ok(Texture {
            planes,
            size,
            alignment,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(w: u32, h: u32, mips: u32, bpe: u32, swizzle: Swizzle) -> Desc {
        Desc {
            dimension: Dimension::Tex2d,
            width: w,
            height: h,
            depth: 1,
            mips,
            element_bytes: bpe,
            block: 1,
            samples: 1,
            swizzle,
        }
    }

    const RGBA8_TEXTURE: TextureDesc = TextureDesc {
        dimension: Dimension::Tex2d,
        width: 4,
        height: 4,
        depth_or_array: 1,
        mips: 1,
        format: 28, // R8G8B8A8_UNORM
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    };

    #[test]
    fn bc_formats_accept_single_sample_layouts() {
        for format in (70..=84).chain(94..=99) {
            let desc = TextureDesc {
                format,
                ..RGBA8_TEXTURE
            };
            assert!(Texture::new(&desc).is_ok(), "DXGI format {format}");
        }
    }

    #[test]
    fn bc_formats_reject_multisampled_layouts() {
        // DXGI BC1 through BC5, then BC6H and BC7.
        for format in (70..=84).chain(94..=99) {
            for samples in [2, 4, 8] {
                let desc = TextureDesc {
                    format,
                    samples,
                    swizzle: Swizzle::SW_64KB_R_X,
                    ..RGBA8_TEXTURE
                };
                assert_eq!(
                    Texture::new(&desc),
                    Err(Error::Invalid),
                    "DXGI format {format} with {samples} samples"
                );
            }
        }
    }

    #[test]
    fn uncompressed_formats_keep_multisample_layout_rules() {
        let color = TextureDesc {
            samples: 4,
            swizzle: Swizzle::SW_64KB_R_X,
            ..RGBA8_TEXTURE
        };
        assert!(Texture::new(&color).is_ok());

        let packed = TextureDesc {
            format: 24, // R10G10B10A2_UNORM
            ..color
        };
        assert!(Texture::new(&packed).is_ok());

        let depth = TextureDesc {
            format: 40, // D32_FLOAT
            swizzle: Swizzle::SW_64KB_Z_X,
            ..color
        };
        assert!(Texture::new(&depth).is_ok());

        let linear = TextureDesc {
            swizzle: Swizzle::LINEAR,
            ..color
        };
        assert_eq!(Texture::new(&linear), Err(Error::Invalid));
    }

    #[test]
    fn linear_layouts_require_one_sample() {
        let linear = desc(256, 256, 1, 4, Swizzle::LINEAR);
        let single = Layout::new(&linear).unwrap();
        assert!(single.addressable());
        assert_eq!(single.size, 256 * 256 * 4);

        for samples in [2, 4, 8] {
            let multisampled = Desc { samples, ..linear };
            assert_eq!(Layout::new(&multisampled), Err(Error::Invalid));

            let tiled = Layout::new(&Desc {
                swizzle: Swizzle::SW_64KB_R_X,
                ..multisampled
            })
            .unwrap();
            assert_eq!(tiled.size, single.size * u64::from(samples));
        }
    }

    #[test]
    fn console_formats_have_layouts() {
        for (dxgi, bytes) in [(189, 4), (190, 1), (191, 4)] {
            assert_eq!(
                format(dxgi),
                Some(Format {
                    bytes,
                    block: 1,
                    stencil: false
                })
            );
        }
    }

    /// Sizes past the hardware's 16384 texels per side are refused instead
    /// of overflowing the size arithmetic (found by random-input testing).
    #[test]
    fn extents_past_the_hardware_limit_are_invalid() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_64KB_D_X] {
            let largest = Layout::new(&desc(MAX_EXTENT, MAX_EXTENT, 15, 16, swizzle)).unwrap();
            assert!(largest.size >= u64::from(MAX_EXTENT) * u64::from(MAX_EXTENT) * 16);
            for (w, h) in [
                (MAX_EXTENT + 1, 1),
                (1, MAX_EXTENT + 1),
                (u32::MAX, u32::MAX),
            ] {
                let result = Layout::new(&desc(w, h, 1, 16, swizzle));
                assert_eq!(result, Err(Error::Invalid), "{w}x{h}");
            }
            let mut deep = desc(1, 1, 1, 16, swizzle);
            deep.depth = u32::MAX;
            assert_eq!(Layout::new(&deep), Err(Error::Invalid));
        }
    }

    #[test]
    fn blocks_hold_their_size_in_elements() {
        for log2 in [8u32, 12, 16] {
            let swizzle = match log2 {
                8 => Swizzle::SW_256B_S,
                12 => Swizzle::SW_4KB_S,
                _ => Swizzle::SW_64KB_D,
            };
            for e in 0..5 {
                let l = Layout::new(&desc(1, 1, 1, 1 << e, swizzle)).unwrap();
                let [w, h, d] = l.block;
                assert_eq!(u64::from(w * h * d) << e, 1 << log2, "{log2} {e}");
                // The pattern covers exactly the block's coordinates.
                assert_eq!(l.pattern.low[0].len() as u32, w);
                assert_eq!(l.pattern.low[1].len() as u32, h);
            }
        }
        // 64 KiB, 16-byte elements: 64x64 (a 256x256 BC7 texture).
        let l = Layout::new(&desc(64, 64, 1, 16, Swizzle::SW_64KB_D)).unwrap();
        assert_eq!(l.block, [64, 64, 1]);
        assert_eq!((l.size, l.alignment), (65536, 65536));
    }

    /// Every element of every mip and slice lands on its own address, inside
    /// the texture, and tiling then detiling gives the rows back.
    #[test]
    fn addresses_are_a_bijection_and_copies_round_trip() {
        let cases = [
            desc(64, 64, 7, 16, Swizzle::SW_64KB_D),
            desc(100, 60, 7, 4, Swizzle::SW_64KB_D),
            desc(250, 175, 8, 8, Swizzle::SW_4KB_S),
            desc(33, 17, 6, 1, Swizzle::SW_4KB_D),
            desc(40, 9, 3, 2, Swizzle::SW_64KB_S),
            desc(30, 20, 5, 4, Swizzle::LINEAR),
            desc(83, 31, 6, 1, Swizzle::SW_256B_S),
            Desc {
                block: 4,
                ..desc(109, 71, 6, 16, Swizzle::SW_256B_D)
            },
            Desc {
                depth: 3,
                ..desc(70, 70, 4, 16, Swizzle::SW_4KB_S)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 16,
                ..desc(64, 32, 7, 4, Swizzle::SW_4KB_S)
            },
            // The XOR modes.
            Desc { depth: 5, ..desc(100, 60, 7, 4, Swizzle::SW_64KB_R_X) },
            Desc { depth: 3, ..desc(70, 70, 4, 16, Swizzle::SW_4KB_S_X) },
            desc(255, 129, 8, 1, Swizzle::SW_64KB_Z_X),
            Desc { depth: 2, ..desc(64, 64, 7, 16, Swizzle::SW_64KB_D_X) },
            desc(40, 9, 3, 2, Swizzle::SW_64KB_S_T),
            Desc { depth: 2, ..desc(130, 70, 8, 8, Swizzle::SW_64KB_D_T) },
            Desc { depth: 6, ..desc(33, 17, 6, 8, Swizzle::SW_4KB_D_X) },
            Desc { depth: 4, ..desc(300, 20, 9, 2, Swizzle::SW_64KB_S_X) },
            Desc { dimension: Dimension::Tex3d, depth: 40, ..desc(33, 17, 6, 4, Swizzle::SW_64KB_S_X) },
            Desc { dimension: Dimension::Tex3d, depth: 16, ..desc(64, 32, 7, 2, Swizzle::SW_64KB_D_X) },
            Desc { dimension: Dimension::Tex3d, depth: 9, ..desc(30, 20, 5, 8, Swizzle::SW_64KB_R_X) },
            Desc { dimension: Dimension::Tex3d, depth: 20, ..desc(16, 16, 4, 16, Swizzle::SW_4KB_S_X) },
            Desc { dimension: Dimension::Tex3d, depth: 33, ..desc(40, 40, 6, 1, Swizzle::SW_64KB_S_T) },
        ];
        for d in cases {
            let l = Layout::new(&d).unwrap();
            let mut seen = vec![false; l.size as usize];
            let mut tiled = vec![0u8; l.size as usize];
            let n = d.element_bytes as usize;
            let slices = if d.dimension == Dimension::Tex3d { 1 } else { d.depth };
            for slice in 0..slices {
                for mip in 0..d.mips {
                    let m = l.mips[mip as usize];
                    let active = m.width as usize * n;
                    let row = active + 13;
                    let plane = row * m.height as usize + 11;
                    let linear: Vec<u8> = (0..plane * m.depth as usize)
                        .map(|i| (i * 7 + mip as usize * 13 + slice as usize) as u8)
                        .collect();
                    l.tile(&mut tiled, mip, slice, &linear, row, plane).unwrap();
                    let mut back = vec![0xcc; linear.len()];
                    l.detile(&tiled, mip, slice, &mut back, row, plane).unwrap();
                    for z in 0..m.depth {
                        let base = z as usize * plane;
                        for y in 0..m.height {
                            let start = base + y as usize * row;
                            assert_eq!(back[start..start + active], linear[start..start + active]);
                            assert!(back[start + active..start + row].iter().all(|&b| b == 0xcc));
                            for x in 0..m.width {
                                let at = l.offset(mip, x, y, slice + z).unwrap() as usize;
                                let source = start + x as usize * n;
                                assert_eq!(tiled[at..at + n], linear[source..source + n]);
                                assert!(at + n <= seen.len(), "{d:?} mip {mip} outside");
                                assert!(at.is_multiple_of(n));
                                assert!(!seen[at], "{d:?} mip {mip} ({x},{y},{z}) twice");
                                seen[at] = true;
                            }
                        }
                        assert!(back[base + plane - 11..base + plane].iter().all(|&b| b == 0xcc));
                    }
                }
            }
        }
    }

    #[test]
    fn tiled_chunks_match_element_offsets_with_odd_row_pitches() {
        for swizzle in [
            Swizzle::SW_256B_S,
            Swizzle::SW_256B_D,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
            Swizzle::SW_64KB_S_T,
            Swizzle::SW_64KB_D_T,
            Swizzle::SW_4KB_S_X,
            Swizzle::SW_4KB_D_X,
            Swizzle::SW_64KB_Z_X,
            Swizzle::SW_64KB_S_X,
            Swizzle::SW_64KB_D_X,
            Swizzle::SW_64KB_R_X,
        ] {
            for n in [1, 2, 4, 8, 16] {
                let l = Layout::new(&Desc {
                    depth: 3,
                    ..desc(73, 39, 7, n, swizzle)
                })
                .unwrap();
                // The console's library has no 16-byte depth mode.
                if swizzle == Swizzle::SW_64KB_Z_X && n == 16 {
                    assert!(!l.addressable());
                    continue;
                }
                let n = n as usize;
                let tiled: Vec<_> = (0..l.size)
                    .map(|i| (i.wrapping_mul(0x9e37_79b9) >> 24) as u8)
                    .collect();
                let mut retiled = vec![0xbb; tiled.len()];
                let mut expected_tiled = retiled.clone();
                for slice in 0..l.slices {
                    for (mip, m) in l.mips.iter().enumerate() {
                        let mip = mip as u32;
                        let bytes = m.width as usize * n;
                        let pitch = bytes + 3;
                        // Keep padding between rows, with exactly the active
                        // bytes in the last row.
                        let len = (m.height as usize - 1) * pitch + bytes;
                        let mut linear = vec![0xcc; len];
                        let mut expected = linear.clone();
                        for y in 0..m.height {
                            for x in 0..m.width {
                                let src = l.offset(mip, x, y, slice).unwrap() as usize;
                                let dst = y as usize * pitch + x as usize * n;
                                expected[dst..][..n].copy_from_slice(&tiled[src..][..n]);
                                expected_tiled[src..][..n].copy_from_slice(&tiled[src..][..n]);
                            }
                        }
                        l.detile(&tiled, mip, slice, &mut linear, pitch, len)
                            .unwrap();
                        assert_eq!(linear, expected, "{swizzle:?} {n} mip {mip} slice {slice}");
                        l.tile(&mut retiled, mip, slice, &expected, pitch, len)
                            .unwrap();
                    }
                }
                assert_eq!(retiled, expected_tiled, "{swizzle:?} {n}");
            }
        }
    }

    /// Hand-checked: in a 64 KiB `D` block of 4-byte elements, x bits go to
    /// address bits 2, 3, 6, 9, 11, 13, 15 and y bits to 4, 5, 7, 8, 10, 12,
    /// 14; a 4 KiB `S` block of 16-byte elements is 16x16 with y first.
    #[test]
    fn hand_checked_addresses() {
        let l = Layout::new(&desc(128, 128, 1, 4, Swizzle::SW_64KB_D)).unwrap();
        assert_eq!(l.offset(0, 1, 0, 0), Ok(1 << 2));
        assert_eq!(l.offset(0, 4, 0, 0), Ok(1 << 6));
        assert_eq!(l.offset(0, 0, 4, 0), Ok(1 << 7));
        assert_eq!(l.offset(0, 0, 8, 0), Ok(1 << 8));
        assert_eq!(l.offset(0, 64, 64, 0), Ok((1 << 15) | (1 << 14)));
        let l = Layout::new(&desc(32, 32, 1, 16, Swizzle::SW_4KB_S)).unwrap();
        assert_eq!(l.block, [16, 16, 1]);
        assert_eq!(l.offset(0, 0, 1, 0), Ok(1 << 4));
        assert_eq!(l.offset(0, 1, 0, 0), Ok(1 << 6));
        // Blocks row by row: (16, 0) is the second block, (0, 16) the third.
        assert_eq!(l.offset(0, 16, 0, 0), Ok(4096));
        assert_eq!(l.offset(0, 0, 16, 0), Ok(8192));
    }

    /// XOR modes, as the console's layout library places these elements on
    /// Series S: x and y bits above the block and the array slice flip
    /// pipe and bank bits inside it.
    #[test]
    fn hand_checked_xor_addresses() {
        let l = Layout::new(&Desc { depth: 4, ..desc(1024, 1024, 1, 4, Swizzle::SW_64KB_R_X) }).unwrap();
        assert_eq!(l.slice_size, 4 << 20);
        for (x, y, z, address) in [
            (32, 0, 0, 9216),
            (128, 0, 0, 98304),
            (0, 256, 0, 1056768),
            (0, 0, 1, 4195328),
            (0, 0, 3, 12584448),
            (5, 7, 2, 8389364),
            (300, 500, 3, 14339264),
        ] {
            assert_eq!(l.offset(0, x, y, z), Ok(address), "R_X ({x},{y},{z})");
        }
        let l = Layout::new(&Desc { depth: 2, ..desc(64, 64, 1, 4, Swizzle::SW_4KB_S_X) }).unwrap();
        for (x, y, z, address) in [(32, 0, 0, 4352), (0, 32, 0, 8704), (8, 0, 0, 512), (0, 0, 1, 17408), (40, 50, 1, 28960)] {
            assert_eq!(l.offset(0, x, y, z), Ok(address), "4KB_S_X ({x},{y},{z})");
        }
        let l = Layout::new(&Desc {
            dimension: Dimension::Tex3d,
            depth: 64,
            ..desc(64, 64, 1, 4, Swizzle::SW_64KB_S_X)
        })
        .unwrap();
        for (x, y, z, address) in [(16, 0, 0, 33024), (0, 0, 16, 262400), (33, 7, 21, 328764)] {
            assert_eq!(l.offset(0, x, y, z), Ok(address), "3D S_X ({x},{y},{z})");
        }
        // No MSAA addressing; the library refuses every 4KB_R_X texture.
        let msaa = Layout::new(&Desc { samples: 4, ..desc(64, 64, 1, 4, Swizzle::SW_64KB_R_X) }).unwrap();
        assert!(!msaa.addressable());
        assert!(!Layout::new(&desc(64, 64, 1, 4, Swizzle::SW_4KB_R_X)).unwrap().addressable());
    }

    #[test]
    fn layouts_share_identical_swizzle_tables() {
        for (swizzle, kind, dimension, block_log2) in [
            (Swizzle::SW_256B_S, 0, Dimension::Tex2d, 8),
            (Swizzle::SW_256B_D, 1, Dimension::Tex2d, 8),
            (Swizzle::SW_4KB_S, 0, Dimension::Tex2d, 12),
            (Swizzle::SW_4KB_D, 1, Dimension::Tex2d, 12),
            (Swizzle::SW_64KB_S, 0, Dimension::Tex2d, 16),
            (Swizzle::SW_64KB_D, 1, Dimension::Tex2d, 16),
            (Swizzle::SW_4KB_S, 2, Dimension::Tex3d, 12),
            (Swizzle::SW_64KB_S, 2, Dimension::Tex3d, 16),
        ] {
            for element_log2 in 0..5 {
                let d = Desc {
                    dimension,
                    depth: 8,
                    ..desc(128, 96, 7, 1 << element_log2, swizzle)
                };
                let first = Layout::new(&d).unwrap();
                let second = Layout::new(&Desc {
                    width: 32,
                    height: 24,
                    mips: 3,
                    depth: 1,
                    ..d
                })
                .unwrap();
                let expected = pattern(kind, element_log2, block_log2)
                    .map(|bits| spread(&bits.iter().map(|&b| 1 << b).collect::<Vec<_>>()));
                assert_eq!(first.pattern.low, expected);
                assert!(first.pattern.high.iter().all(Vec::is_empty));
                assert!(std::ptr::eq(first.pattern, second.pattern));
                assert!(std::ptr::eq(first.pattern, first.clone().pattern));
            }
        }
    }

    /// A 256x256 BC7 chain in 64 KiB `D`: one tail block holding mips 1-8,
    /// then mip 0; mip 1 sits at x = 32 elements, 32 KiB into the tail.
    #[test]
    fn mip_tail_comes_first() {
        let l = Layout::new(&desc(64, 64, 9, 16, Swizzle::SW_64KB_D)).unwrap();
        assert_eq!(l.first_tail_mip, 1);
        assert_eq!(l.size, 2 * 65536);
        assert_eq!(l.mips[0].offset, 65536);
        assert_eq!(
            l.mips[1].tail,
            Some(Tail {
                offset: 32768,
                x: 32,
                y: 0
            })
        );
        assert_eq!(l.offset(1, 0, 0, 0), Ok(32768));
        // 4 KiB blocks hold fewer tail mips: 16x16 BC7 mips stay outside.
        let l = Layout::new(&desc(64, 64, 9, 16, Swizzle::SW_4KB_S)).unwrap();
        assert_eq!(l.first_tail_mip, 3);
        assert_eq!(l.mips[2].offset, 4096);
        assert_eq!(l.mips[1].offset, 8192);
        assert_eq!(l.mips[0].offset, 8192 + 16384);
    }

    /// A volume deeper than its block keeps its whole chain in the tail when
    /// every mip's width and height fit it (addrlib's `mipChainInTail`): each
    /// depth slab has its own tail block, holding that slab's slices of
    /// every mip. 16x16x64 in 64 KiB `S` blocks of 32x32x16 is four slabs
    /// of one block; mip 1's 32 slices span the first two. Addresses from
    /// addrlib, as in [`layouts_match_addrlib`].
    #[test]
    fn deep_volumes_keep_their_chain_in_each_slabs_tail() {
        let l = Layout::new(&Desc {
            dimension: Dimension::Tex3d,
            depth: 64,
            ..desc(16, 16, 4, 4, Swizzle::SW_64KB_S)
        })
        .unwrap();
        assert_eq!(l.block, [32, 32, 16]);
        assert_eq!((l.first_tail_mip, l.size), (0, 4 * 65536));
        for (mip, x, y, z, address) in [
            (0, 0, 0, 0, 32768),
            (0, 0, 0, 15, 42128),
            (0, 0, 0, 16, 65536 + 32768),
            (0, 15, 15, 63, 3 * 65536 + 49148),
            (1, 0, 0, 0, 16384),
            (1, 0, 0, 16, 65536 + 16384),
            (1, 0, 0, 31, 65536 + 25744),
            (2, 0, 0, 0, 4096),
            (3, 1, 1, 7, 3740),
        ] {
            let at = l.offset(mip, x, y, z);
            assert_eq!(at, Ok(address), "mip {mip} ({x},{y},{z})");
        }
    }

    /// Layouts as AMD's addrlib computes them (Mesa `src/amd/addrlib` at ed09d38,
    /// `Addr2ComputeSurfaceInfo` and `Addr2ComputeSurfaceAddrFromCoord`,
    /// Navi 21 settings, no pipe-bank XOR): its surface size, its first mip
    /// in the tail (`mipChainInTail` is 0; linear has no tail) and an
    /// FNV-1a hash of the address of every element (mips in order, then
    /// slices, rows and columns; 8 little-endian bytes each). Element sizes
    /// 1-16 bytes, block compression, arrays, mip tails and deep volumes, in
    /// every mode [`Layout::offset`] addresses.
    #[test]
    fn layouts_match_addrlib() {
        use Dimension::{Tex1d, Tex2d, Tex3d};
        #[rustfmt::skip]
        let cases = [
            // mode, dimension, element bytes, texels per element side,
            // [width, height, depth or array], mips,
            //     (size, first tail mip, hash)
            (Swizzle::SW_256B_S, Tex2d, 1, 1, [83, 31, 1], 6,
                (5120, 6, 0x435e_9cad_96ff_dd81)),
            (Swizzle::SW_256B_D, Tex2d, 16, 4, [109, 71, 1], 6,
                (13824, 6, 0xbc2b_b84f_c528_7cb3)),
            (Swizzle::SW_4KB_S, Tex2d, 8, 1, [250, 175, 1], 8,
                (495616, 4, 0x1e87_7240_4dcd_c56e)),
            (Swizzle::SW_4KB_S, Tex2d, 16, 1, [70, 70, 3], 4,
                (479232, 4, 0xf948_6d1d_511c_d75c)),
            (Swizzle::SW_4KB_D, Tex2d, 1, 1, [33, 17, 1], 6,
                (8192, 1, 0xaae1_0e3f_15a1_892e)),
            (Swizzle::SW_64KB_S, Tex2d, 2, 1, [40, 9, 1], 3,
                (65536, 0, 0xf7a3_7fe6_41c2_d565)),
            (Swizzle::SW_64KB_S, Tex2d, 4, 1, [100, 60, 6], 7,
                (786432, 1, 0xe6b7_50a0_b65e_09a3)),
            (Swizzle::SW_64KB_S, Tex2d, 8, 1, [65, 33, 1], 7,
                (131072, 1, 0xdf0a_7ddb_9b93_41ee)),
            (Swizzle::SW_64KB_D, Tex2d, 16, 4, [256, 256, 1], 9,
                (131072, 1, 0xe569_7630_03d8_3e28)),
            (Swizzle::SW_64KB_D, Tex2d, 4, 1, [100, 60, 1], 7,
                (131072, 1, 0xb1db_1641_adaf_77a6)),
            (Swizzle::SW_64KB_D, Tex2d, 1, 1, [255, 129, 2], 8,
                (262144, 1, 0xd706_42f5_9a01_5115)),
            (Swizzle::LINEAR, Tex2d, 4, 1, [30, 20, 1], 5,
                (10240, 5, 0x819a_9c12_81e6_40f2)),
            (Swizzle::LINEAR, Tex2d, 2, 1, [17, 9, 3], 5,
                (15360, 5, 0xbf1a_74f1_7803_df62)),
            (Swizzle::LINEAR, Tex1d, 4, 1, [1000, 1, 1], 10,
                (9216, 10, 0xd37e_f9ac_a5de_cab4)),
            (Swizzle::SW_4KB_S, Tex3d, 4, 1, [64, 32, 16], 7,
                (188416, 3, 0xf06b_d42a_7183_90e6)),
            (Swizzle::SW_4KB_S, Tex3d, 4, 1, [4, 4, 16], 5,
                (8192, 0, 0xbf87_001b_ad72_d375)),
            (Swizzle::SW_4KB_S, Tex3d, 1, 1, [1, 1, 17], 2,
                (8192, 0, 0xcdf4_4ee3_33e5_e03d)),
            (Swizzle::SW_64KB_S, Tex3d, 4, 1, [16, 16, 64], 4,
                (262144, 0, 0x5d1a_a7af_c371_e8e5)),
            (Swizzle::SW_64KB_S, Tex3d, 1, 1, [8, 8, 128], 4,
                (262144, 0, 0x8fec_f010_6542_6225)),
            (Swizzle::SW_64KB_S, Tex3d, 16, 1, [33, 17, 40], 6,
                (1966080, 3, 0xec9c_fd44_b89c_2fd5)),
            (Swizzle::LINEAR, Tex3d, 4, 1, [9, 7, 5], 3,
                (16640, 3, 0x6d5b_351d_4a3d_7b5a)),
        ];
        for (swizzle, dimension, element_bytes, block, extent, mips, expected) in cases {
            let [width, height, depth] = extent;
            let d = Desc {
                dimension,
                width,
                height,
                depth,
                mips,
                element_bytes,
                block,
                samples: 1,
                swizzle,
            };
            let l = Layout::new(&d).unwrap();
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            for (mip, m) in (0..).zip(&l.mips) {
                let slices = if dimension == Tex3d { m.depth } else { depth };
                for z in 0..slices {
                    for y in 0..m.height {
                        for x in 0..m.width {
                            for byte in l.offset(mip, x, y, z).unwrap().to_le_bytes() {
                                h = (h ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
                            }
                        }
                    }
                }
            }
            assert_eq!((l.size, l.first_tail_mip, h), expected, "{d:?}");
        }
    }

    /// The smaller mips lie first: they are read from the memory that holds
    /// them alone, as from the whole texture's.
    #[test]
    fn smaller_mips_need_only_the_start_of_the_texture() {
        for swizzle in [Swizzle::SW_4KB_S, Swizzle(9)] {
            let l = Layout::new(&Desc { block: 4, ..desc(1024, 1024, 9, 8, swizzle) }).unwrap();
            assert_eq!(l.bytes_from(0), l.size);
            let needs: Vec<u64> = (0..9).map(|mip| l.bytes_from(mip)).collect();
            assert!(needs.windows(2).all(|w| w[0] >= w[1]), "{needs:?}");
            assert!(needs[3] * 4 < l.size, "{needs:?}");
            let tiled: Vec<u8> = (0..l.size).map(|i| ((i * 7) >> 3) as u8).collect();
            for mip in 1..9 {
                let m = l.mips[mip as usize];
                let pitch = m.width as usize * 8;
                let read = |tiled: &[u8]| {
                    let mut linear = vec![0; pitch * m.height as usize];
                    l.detile(tiled, mip, 0, &mut linear, pitch, pitch * m.height as usize).map(|()| linear)
                };
                let len = l.bytes_from(mip) as usize;
                assert_eq!(read(&tiled[..len]), read(&tiled));
                assert_eq!(read(&tiled[..len - 1]), Err(Error::TooSmall));
            }
        }
        // Slices each hold their chain: the whole texture.
        let l = Layout::new(&Desc { depth: 2, block: 4, ..desc(1024, 1024, 9, 8, Swizzle::SW_4KB_S) }).unwrap();
        assert_eq!(l.bytes_from(4), l.size);
    }

    /// Linear subresources are rows as they lie: the offset, row and depth
    /// pitch `linear_rows` gives place every element where `offset` does.
    #[test]
    fn linear_rows_are_where_the_elements_are() {
        for d in [
            desc(30, 20, 5, 4, Swizzle::LINEAR),
            Desc { depth: 3, ..desc(17, 9, 5, 2, Swizzle::LINEAR) },
            Desc { dimension: Dimension::Tex3d, depth: 5, ..desc(9, 7, 3, 4, Swizzle::LINEAR) },
            Desc { block: 4, ..desc(100, 60, 6, 16, Swizzle::LINEAR) },
        ] {
            let l = Layout::new(&d).unwrap();
            let slices = if d.dimension == Dimension::Tex3d { 1 } else { l.slices };
            for slice in 0..slices {
                for (mip, m) in (0..).zip(&l.mips) {
                    let (at, row, depth) = l.linear_rows(mip, slice).unwrap();
                    assert_eq!(row % 256, 0);
                    for z in 0..m.depth {
                        for y in 0..m.height {
                            for x in 0..m.width {
                                let expected = at + (z as usize * depth + y as usize * row + x as usize * n(&d)) as u64;
                                assert_eq!(l.offset(mip, x, y, slice + z), Ok(expected), "{d:?} {mip} {x},{y},{z}");
                            }
                        }
                    }
                }
            }
        }
        let tiled = Layout::new(&desc(64, 64, 1, 4, Swizzle::SW_4KB_S)).unwrap();
        assert_eq!(tiled.linear_rows(0, 0), None);
        fn n(d: &Desc) -> usize {
            d.element_bytes as usize
        }
    }

    /// The console's picks, as its layout library gives them (spot checks
    /// of `tests/xg_corpus.rs`'s sweep).
    #[test]
    fn suggested_modes_follow_the_use() {
        use Dimension::{Tex1d, Tex2d, Tex3d};
        let pick = |dim, format, w, h, samples, flags, reserved| suggested_swizzle(dim, format, w, h, samples, flags, reserved);
        assert_eq!(pick(Tex2d, 98, 256, 256, 1, 0, false), Swizzle::SW_4KB_S);
        assert_eq!(pick(Tex3d, 28, 64, 64, 1, ALLOW_UNORDERED_ACCESS, false), Swizzle::SW_4KB_S);
        assert_eq!(pick(Tex1d, 28, 4096, 1, 1, ALLOW_RENDER_TARGET, false), Swizzle::LINEAR);
        assert_eq!(pick(Tex2d, 28, 1920, 1080, 1, ALLOW_RENDER_TARGET, false), Swizzle::SW_64KB_R_X);
        assert_eq!(pick(Tex3d, 28, 64, 64, 1, ALLOW_RENDER_TARGET, false), Swizzle::SW_64KB_R_X);
        assert_eq!(pick(Tex2d, 45, 1920, 1080, 4, ALLOW_DEPTH_STENCIL | ALLOW_RENDER_TARGET, false), Swizzle::SW_64KB_Z_X);
        // Unordered access alone: 4 KiB XOR while mip 0 fits 64 KiB.
        assert_eq!(pick(Tex2d, 28, 128, 128, 1, ALLOW_UNORDERED_ACCESS, false), Swizzle::SW_4KB_S_X);
        assert_eq!(pick(Tex2d, 28, 128, 129, 1, ALLOW_UNORDERED_ACCESS, false), Swizzle::SW_64KB_R_X);
        assert_eq!(pick(Tex2d, 98, 256, 256, 1, ALLOW_UNORDERED_ACCESS, false), Swizzle::SW_4KB_S_X);
        assert_eq!(pick(Tex2d, 98, 260, 256, 1, ALLOW_UNORDERED_ACCESS, false), Swizzle::SW_64KB_R_X);
        assert_eq!(pick(Tex2d, 28, 16, 16, 2, ALLOW_UNORDERED_ACCESS, false), Swizzle::SW_64KB_R_X);
        // Reserved.
        assert_eq!(pick(Tex2d, 28, 1920, 1080, 1, ALLOW_RENDER_TARGET, true), Swizzle::SW_64KB_D);
        assert_eq!(pick(Tex3d, 28, 64, 64, 1, 0, true), Swizzle::SW_64KB_D);
        assert_eq!(pick(Tex2d, 28, 64, 64, 1, ALLOW_RENDER_TARGET | ALLOW_DCC, true), Swizzle::SW_64KB_R_X);
        assert_eq!(pick(Tex2d, 40, 64, 64, 1, ALLOW_DEPTH_STENCIL, true), Swizzle::SW_64KB_Z_X);
    }

    #[test]
    fn depth_stencil_is_two_planes() {
        let t = Texture::new(&TextureDesc {
            dimension: Dimension::Tex2d,
            width: 1920,
            height: 1080,
            depth_or_array: 1,
            mips: 1,
            format: 20,
            samples: 1,
            swizzle: Swizzle::SW_64KB_Z_X,
        })
        .unwrap();
        assert_eq!(t.planes.len(), 2);
        // 4-byte depth in 128x128 blocks, 1-byte stencil in 256x256 blocks.
        assert_eq!(t.planes[0].layout.size, 1920 * 1152 * 4);
        assert_eq!(t.planes[1].offset, t.planes[0].layout.size);
        assert_eq!(t.planes[1].layout.size, 2048 * 1280);
        assert!(t.planes.iter().all(|p| p.layout.addressable()));
    }

    #[test]
    fn texture_copies_reject_overflowing_pitches() {
        let layout = Layout::new(&desc(4, 2, 1, 4, Swizzle::LINEAR)).unwrap();
        let mut tiled = vec![0; layout.size as usize];
        let mut linear = [0; 32];
        assert_eq!(
            layout.detile(&tiled, 0, 0, &mut linear, usize::MAX, 0),
            Err(Error::TooSmall)
        );
        assert_eq!(
            layout.tile(&mut tiled, 0, 0, &linear, usize::MAX, 0),
            Err(Error::TooSmall)
        );
    }

    fn volume_pitch_layout(swizzle: Swizzle) -> Layout {
        Layout::new(&Desc {
            dimension: Dimension::Tex3d,
            depth: 2,
            ..desc(4, 2, 1, 4, swizzle)
        })
        .unwrap()
    }

    #[test]
    fn depth_pitch_rejects_overlapping_detile() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S] {
            let l = volume_pitch_layout(swizzle);
            let tiled = vec![0x42; l.size as usize];
            let mut linear = [0xcc; 72];

            for pitch in [0, 16, 35] {
                assert_eq!(
                    l.detile(&tiled, 0, 0, &mut linear, 20, pitch),
                    Err(Error::TooSmall),
                    "{swizzle:?}, pitch {pitch}"
                );

                assert_eq!(linear, [0xcc; 72]);
            }
        }
    }

    #[test]
    fn depth_pitch_rejects_overlapping_tile() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S] {
            let l = volume_pitch_layout(swizzle);
            let mut tiled = vec![0xcc; l.size as usize];
            let linear = [0x42; 72];

            for pitch in [0, 16, 35] {
                assert_eq!(
                    l.tile(&mut tiled, 0, 0, &linear, 20, pitch),
                    Err(Error::TooSmall),
                    "{swizzle:?}, pitch {pitch}"
                );

                assert!(tiled.iter().all(|&b| b == 0xcc));
            }
        }
    }

    #[test]
    fn depth_pitch_accepts_exact_and_padded_slices() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S] {
            let l = volume_pitch_layout(swizzle);

            for pitch in [36usize, 40, 64] {
                let len = pitch + 36;
                let mut tiled = vec![0; l.size as usize];

                let linear: Vec<u8> = (0..len).map(|i| i as u8).collect();

                let mut back = vec![0xcc; len];

                l.tile(&mut tiled, 0, 0, &linear, 20, pitch).unwrap();

                l.detile(&tiled, 0, 0, &mut back, 20, pitch).unwrap();

                for z in 0..2 {
                    for y in 0..2 {
                        let start = z * pitch + y * 20;

                        assert_eq!(back[start..start + 16], linear[start..start + 16]);
                    }
                }
            }
        }
    }

    #[test]
    fn volume_copy_rejects_overflowing_depth_pitch() {
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex3d,
            depth: 3,
            ..desc(4, 2, 1, 4, Swizzle::LINEAR)
        })
        .unwrap();
        let tiled = vec![0; layout.size as usize];
        let mut linear = [0; 96];
        assert_eq!(
            layout.detile(&tiled, 0, 0, &mut linear, 16, usize::MAX),
            Err(Error::TooSmall)
        );
    }

    #[test]
    fn bad_descriptions_and_buffers_are_refused() {
        assert_eq!(
            Layout::new(&desc(0, 4, 1, 4, Swizzle::SW_4KB_S)),
            Err(Error::Invalid)
        );
        assert_eq!(
            Layout::new(&desc(4, 4, 1, 12, Swizzle::SW_4KB_S)),
            Err(Error::Invalid)
        );
        assert_eq!(
            Layout::new(&desc(4, 4, 1, 4, Swizzle(3))),
            Err(Error::Invalid)
        );
        let l = Layout::new(&desc(64, 64, 1, 4, Swizzle::SW_4KB_S)).unwrap();
        let mut out = vec![0; 64 * 64 * 4];
        assert_eq!(
            l.detile(&[0; 100], 0, 0, &mut out, 256, 0),
            Err(Error::TooSmall)
        );
        assert_eq!(l.offset(0, 64, 0, 0), Err(Error::Invalid));
    }
}
