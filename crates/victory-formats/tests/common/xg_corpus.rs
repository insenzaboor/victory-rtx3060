//! Reader for a local reference corpus of console texture layouts: plain
//! numbers recorded on a developer's machine from the console's layout
//! library, kept outside the repository (it is never committed). Tests
//! that use it skip when it is absent.
//!
//! The corpus directory is `VICTORY_XG_CORPUS`, else `C:\GDK\corpus\xg`.
//! Each `layouts_<hardware>.txt` holds one record per line, fields split
//! by spaces (`|` separates groups):
//!
//! - `C` a description (dimension, DXGI format, width, height, depth or
//!   array size, mips, samples, layout field, resource flags), the
//!   library's suggested layout for it with layout 0 and with layout 2
//!   (HRESULT, layout), the HRESULT of making a computer and, on success,
//!   size, alignment, mips, planes, dimension, whether tiled.
//! - `P` a plane: index, usage, size, slice size, offset, alignment, bytes
//!   per element, standard mips, tail mips, then the swizzle pattern query
//!   (HRESULT, equation, block width, height, slices).
//! - `M` a mip of the last plane: the fields of the library's mip layout
//!   in order, its mip-offset query, then an address hash ([`addr_hash`])
//!   and the offsets of the first and last element (`-` if not taken).
//! - `T` the 64 KiB tiling query: HRESULT, tiles, standard and packed
//!   mips, packed tiles, packed start, tile shape, count, then
//!   `width:height:depth:start` per subresource.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct Mip {
    pub size: u64,
    pub offset: u64,
    pub slice2d: u64,
    pub pitch_px: u32,
    pub pitch_bytes: u32,
    pub align: u32,
    pub padded: [u32; 3],
    pub elements: [u32; 2],
    pub pixels: [u32; 2],
    pub depth_or_array: u32,
    pub samples: u32,
    pub swizzle: u32,
    pub bank_mask: u64,
    pub bank_bytes: u64,
    pub slice_depth: u32,
    pub in_tail: u32,
    pub tail: [u32; 3],
    pub mip_offset_call: u64,
    /// `(hash, first, last)` of every element's offset from the resource
    /// base; `None` when not taken.
    pub addresses: Option<(u64, u64, u64)>,
}

#[derive(Debug, Clone, Default)]
pub struct Plane {
    pub usage: u32,
    pub size: u64,
    pub slice_size: u64,
    pub offset: u64,
    pub align: u64,
    pub bpe: u32,
    pub standard_mips: u32,
    pub tail_mips: u32,
    pub pattern_hr: u32,
    pub equation: u32,
    pub block: [u32; 3],
    pub mips: Vec<Mip>,
}

#[derive(Debug, Clone, Default)]
pub struct Tiling {
    pub hr: u32,
    pub total: u32,
    pub standard: u32,
    pub packed: u32,
    pub packed_tiles: u32,
    pub packed_start: u32,
    pub shape: [u32; 3],
    pub subresources: Vec<[u32; 4]>,
}

#[derive(Debug, Clone, Default)]
pub struct Layout {
    pub size: u64,
    pub align: u64,
    pub mips: u32,
    pub planes: Vec<Plane>,
    pub dimension: u32,
    pub tiled: bool,
    pub tiling: Option<Tiling>,
}

#[derive(Debug, Clone, Default)]
pub struct Case {
    pub dimension: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth_or_array: u32,
    pub mips: u32,
    pub samples: u32,
    pub layout: u32,
    pub flags: u32,
    /// `(HRESULT, layout)` the library suggests with layout 0.
    pub suggested: (u32, u32),
    /// The same with layout 2 (a reserved resource).
    pub suggested_reserved: (u32, u32),
    pub hr: u32,
    pub result: Option<Layout>,
}

impl Case {
    /// The description, for messages.
    pub fn name(&self) -> String {
        format!(
            "dim {} fmt {} {}x{}x{} mips {} samples {} layout {:#x} flags {:#x}",
            self.dimension,
            self.format,
            self.width,
            self.height,
            self.depth_or_array,
            self.mips,
            self.samples,
            self.layout,
            self.flags
        )
    }
}

/// One element's share of the address hash: its offset `a` from the base
/// of its plane (the library's copies out of a texture and its element
/// offsets count from there; copies in add the plane's offset) and its
/// ordinal `i` (elements in the order slice, row,
/// column), mixed by splitmix64's finalizer. The hash is the wrapping sum.
pub fn addr_mix(a: u64, i: u64) -> u64 {
    let mut z = a.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(i);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub fn dir() -> PathBuf {
    std::env::var_os("VICTORY_XG_CORPUS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\GDK\corpus\xg"))
}

/// The cases recorded for `hardware` (`lockhart`, `anaconda`), or `None`
/// when the corpus is absent.
pub fn load(hardware: &str) -> Option<Vec<Case>> {
    let path = dir().join(format!("layouts_{hardware}.txt"));
    let text = std::fs::read_to_string(&path).ok()?;
    Some(parse(&text))
}

fn n<T: std::str::FromStr>(s: &str) -> T
where
    T::Err: std::fmt::Debug,
{
    s.parse()
        .unwrap_or_else(|e| panic!("corpus field {s:?}: {e:?}"))
}

pub fn parse(text: &str) -> Vec<Case> {
    let mut cases: Vec<Case> = vec![];
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().filter(|&s| s != "|").collect();
        match f.first().copied() {
            Some("C") => {
                let mut c = Case {
                    dimension: n(f[1]),
                    format: n(f[2]),
                    width: n(f[3]),
                    height: n(f[4]),
                    depth_or_array: n(f[5]),
                    mips: n(f[6]),
                    samples: n(f[7]),
                    layout: n(f[8]),
                    flags: n(f[9]),
                    suggested: (n(f[10]), n(f[11])),
                    suggested_reserved: (n(f[12]), n(f[13])),
                    hr: n(f[14]),
                    result: None,
                };
                if f.len() >= 21 {
                    c.result = Some(Layout {
                        size: n(f[15]),
                        align: n(f[16]),
                        mips: n(f[17]),
                        planes: vec![],
                        dimension: n(f[19]),
                        tiled: f[20] == "1",
                        tiling: None,
                    });
                }
                cases.push(c);
            }
            Some("P") => {
                let l = cases
                    .last_mut()
                    .and_then(|c| c.result.as_mut())
                    .expect("P after C");
                l.planes.push(Plane {
                    usage: n(f[2]),
                    size: n(f[3]),
                    slice_size: n(f[4]),
                    offset: n(f[5]),
                    align: n(f[6]),
                    bpe: n(f[7]),
                    standard_mips: n(f[8]),
                    tail_mips: n(f[9]),
                    pattern_hr: n(f[10]),
                    equation: n(f[11]),
                    block: [n(f[12]), n(f[13]), n(f[14])],
                    mips: vec![],
                });
            }
            Some("M") => {
                let l = cases
                    .last_mut()
                    .and_then(|c| c.result.as_mut())
                    .expect("M after C");
                let p = l.planes.last_mut().expect("M after P");
                let u = |i: usize| -> u32 { n(f[i]) };
                let w = |i: usize| -> u64 { n(f[i]) };
                let addresses =
                    (f[27] != "-" && !f[27].starts_with("hr")).then(|| (w(27), w(28), w(29)));
                p.mips.push(Mip {
                    size: w(3),
                    offset: w(4),
                    slice2d: w(5),
                    pitch_px: u(6),
                    pitch_bytes: u(7),
                    align: u(8),
                    padded: [u(9), u(10), u(11)],
                    elements: [u(12), u(13)],
                    pixels: [u(14), u(15)],
                    depth_or_array: u(16),
                    samples: u(17),
                    swizzle: u(18),
                    bank_mask: w(19),
                    bank_bytes: w(20),
                    slice_depth: u(21),
                    in_tail: u(22),
                    tail: [u(23), u(24), u(25)],
                    mip_offset_call: w(26),
                    addresses,
                });
            }
            Some("T") => {
                let l = cases
                    .last_mut()
                    .and_then(|c| c.result.as_mut())
                    .expect("T after C");
                let u = |i: usize| -> u32 { n(f[i]) };
                l.tiling = Some(Tiling {
                    hr: u(1),
                    total: u(2),
                    standard: u(3),
                    packed: u(4),
                    packed_tiles: u(5),
                    packed_start: u(6),
                    shape: [u(7), u(8), u(9)],
                    subresources: f[11..]
                        .iter()
                        .map(|s| {
                            let v: Vec<u32> = s.split(':').map(n).collect();
                            [v[0], v[1], v[2], v[3]]
                        })
                        .collect(),
                });
            }
            _ => {}
        }
    }
    cases
}

/// Mismatches by kind, with a few examples each.
#[derive(Default)]
pub struct Report {
    kinds: BTreeMap<String, (usize, Vec<String>)>,
    pub compared: usize,
}

impl Report {
    pub fn add(&mut self, kind: impl Into<String>, example: impl FnOnce() -> String) {
        let e = self.kinds.entry(kind.into()).or_default();
        e.0 += 1;
        if e.1.len() < 3 {
            e.1.push(example());
        }
    }

    pub fn check<T: PartialEq + std::fmt::Debug>(
        &mut self,
        kind: &str,
        c: &Case,
        what: &str,
        ours: T,
        theirs: T,
    ) {
        if ours != theirs {
            self.add(kind, || {
                format!("{} {what}: ours {ours:?}, console {theirs:?}", c.name())
            });
        }
    }

    /// Prints the report; the kinds not in `known`.
    pub fn finish(&self, known: &[&str]) -> Vec<String> {
        let mut unexpected = vec![];
        eprintln!("{} cases compared", self.compared);
        for (kind, (count, examples)) in &self.kinds {
            let is_known = known.iter().any(|k| kind.starts_with(k));
            eprintln!(
                "{}{kind}: {count}",
                if is_known { "  (known) " } else { "" }
            );
            for e in examples {
                eprintln!("      {e}");
            }
            if !is_known {
                unexpected.push(kind.clone());
            }
        }
        unexpected
    }
}

/// Data planes (not compression metadata) by the library's plane usage.
pub fn is_data(usage: u32) -> bool {
    matches!(usage, 1 | 5 | 6 | 7 | 8)
}

pub fn mode_name(m: u32) -> String {
    const NAMES: [&str; 32] = [
        "LINEAR", "256B_S", "256B_D", "256B_R", "4KB_Z", "4KB_S", "4KB_D", "4KB_R", "64KB_Z",
        "64KB_S", "64KB_D", "64KB_R", "VAR_Z", "VAR_S", "VAR_D", "VAR_R", "64KB_Z_T", "64KB_S_T",
        "64KB_D_T", "64KB_R_T", "4KB_Z_X", "4KB_S_X", "4KB_D_X", "4KB_R_X", "64KB_Z_X", "64KB_S_X",
        "64KB_D_X", "64KB_R_X", "VAR_Z_X", "VAR_S_X", "VAR_D_X", "VAR_R_X",
    ];
    NAMES
        .get(m as usize)
        .map_or_else(|| format!("{m}"), |s| s.to_string())
}

/// One line of `suggest_<hardware>.txt`: a description (dimension,
/// format, width, height, depth or array size, mips, samples, flags) and
/// the library's suggestion for it with layout field 0 and 2 (HRESULT,
/// layout each).
#[derive(Debug, Clone, Copy)]
pub struct Suggestion {
    pub dimension: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth_or_array: u32,
    pub mips: u32,
    pub samples: u32,
    pub flags: u32,
    pub placed: (u32, u32),
    pub reserved: (u32, u32),
}

pub fn load_suggestions(hardware: &str) -> Option<Vec<Suggestion>> {
    let text = std::fs::read_to_string(dir().join(format!("suggest_{hardware}.txt"))).ok()?;
    let rows = text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<u32> = l.split_whitespace().map(n).collect();
            Suggestion {
                dimension: f[0],
                format: f[1],
                width: f[2],
                height: f[3],
                depth_or_array: f[4],
                mips: f[5],
                samples: f[6],
                flags: f[7],
                placed: (f[8], f[9]),
                reserved: (f[10], f[11]),
            }
        })
        .collect();
    Some(rows)
}
