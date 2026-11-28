//! Our texture layouts against the console layout library's, from a local
//! reference corpus (`common/xg_corpus.rs`; skipped when absent): sizes,
//! alignment, plane placement, every mip's placement and padding, and the
//! address of every element.
//!
//! Run in release; the address checks walk every element:
//! `cargo test --release -p victory-formats --test xg_corpus -- --nocapture`.

mod common;

use std::collections::BTreeMap;

use common::xg_corpus::{self as corpus, Case, Report, is_data, mode_name};
use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};

/// The swizzle mode a case's layout field resolves to: ours for layouts
/// 0 and 2 (checked against the library's in
/// [`suggestions_match_the_console_library`]), `None` for layout 3.
fn swizzle_of(c: &Case, dimension: Dimension) -> Option<Swizzle> {
    let open = |reserved| {
        victory_formats::texture::suggested_swizzle(
            dimension, c.format, c.width, c.height, c.samples, c.flags, reserved,
        )
    };
    match c.layout {
        0 => Some(open(false)),
        1 => Some(Swizzle::LINEAR),
        2 => Some(open(true)),
        l if l & !0xff == 0x100 => Some(Swizzle(l & 0xff)),
        _ => None,
    }
}

fn compare(c: &Case, r: &mut Report) {
    let dimension = match c.dimension {
        2 => Dimension::Tex1d,
        3 => Dimension::Tex2d,
        _ => Dimension::Tex3d,
    };
    let Some(swizzle) = swizzle_of(c, dimension) else {
        return;
    };
    let ours = Texture::new(&TextureDesc {
        dimension,
        width: c.width,
        height: c.height,
        depth_or_array: c.depth_or_array,
        mips: c.mips,
        format: c.format,
        samples: c.samples,
        swizzle,
    });
    let mode = mode_name(swizzle.0);
    let dim = ["?", "?", "1d", "2d", "3d"][c.dimension as usize];
    let (x, t) = match (&c.result, ours) {
        (None, Err(_)) => return,
        (None, Ok(_)) => {
            r.add(format!("accepted/{dim}/{mode}"), || {
                format!("{} (console {:#x})", c.name(), c.hr)
            });
            return;
        }
        (Some(_), Err(e)) => {
            let kind = match victory_formats::texture::format(c.format) {
                None => format!("refused format/{}", c.format),
                Some(_) => format!("refused/{dim}/{mode}"),
            };
            r.add(kind, || format!("{} ({e:?})", c.name()));
            return;
        }
        // The library makes a degenerate layout (no data plane bytes) for
        // a colour format with depth use in a depth mode.
        (Some(x), Ok(_)) if x.planes.iter().any(|p| is_data(p.usage) && p.size == 0) => return,
        (Some(x), Ok(t)) => (x, t),
    };
    r.compared += 1;
    let data: Vec<_> = x.planes.iter().filter(|p| is_data(p.usage)).collect();
    let metadata = data.len() != x.planes.len();
    let k = |what: &str| format!("{what}/{dim}/{mode}");
    if metadata {
        r.add(k("metadata planes"), || {
            let usages: Vec<u32> = x.planes.iter().map(|p| p.usage).collect();
            format!("{} usages {usages:?}", c.name())
        });
    } else {
        r.check(&k("size"), c, "size", t.size, x.size);
        r.check(&k("alignment"), c, "alignment", t.alignment, x.align);
    }
    if data.len() != t.planes.len() {
        r.check(
            &k("data planes"),
            c,
            "data planes",
            t.planes.len(),
            data.len(),
        );
        return;
    }
    for (pi, (ours, theirs)) in t.planes.iter().zip(&data).enumerate() {
        let l = &ours.layout;
        let what = |s: &str| format!("plane {pi} {s}");
        if !metadata {
            r.check(
                &k("plane offset"),
                c,
                &what("offset"),
                ours.offset,
                theirs.offset,
            );
        }
        r.check(&k("plane size"), c, &what("size"), l.size, theirs.size);
        r.check(
            &k("slice size"),
            c,
            &what("slice size"),
            l.slice_size,
            theirs.slice_size,
        );
        r.check(
            &k("plane alignment"),
            c,
            &what("alignment"),
            l.alignment,
            theirs.align,
        );
        r.check(
            &k("element bytes"),
            c,
            &what("bpe"),
            l.desc.element_bytes,
            theirs.bpe,
        );
        r.check(
            &k("mips"),
            c,
            &what("mips"),
            l.mips.len(),
            theirs.mips.len(),
        );
        r.check(
            &k("standard mips"),
            c,
            &what("standard mips"),
            l.first_tail_mip,
            theirs.standard_mips,
        );
        let three_d = dimension == Dimension::Tex3d;
        for (i, (m, xm)) in l.mips.iter().zip(&theirs.mips).enumerate() {
            let what = |s: &str| format!("plane {pi} mip {i} {s}");
            r.check(
                &k("elements"),
                c,
                &what("elements"),
                [m.width, m.height],
                xm.elements,
            );
            r.check(
                &k("in tail"),
                c,
                &what("in tail"),
                m.tail.is_some() as u32,
                xm.in_tail,
            );
            r.check(
                &k("padded"),
                c,
                &what("padded"),
                [m.pitch, m.rows],
                [xm.padded[0], xm.padded[1]],
            );
            if three_d {
                r.check(
                    &k("padded depth"),
                    c,
                    &what("padded depth"),
                    m.depth_pitch,
                    xm.padded[2],
                );
                r.check(
                    &k("mip depth"),
                    c,
                    &what("depth"),
                    m.depth,
                    xm.depth_or_array,
                );
            }
            match m.tail {
                Some(tail) => {
                    r.check(
                        &k("tail position"),
                        c,
                        &what("tail position"),
                        [tail.x, tail.y],
                        [xm.tail[0], xm.tail[1]],
                    );
                    // 3D tail mips are placed by position alone (offset 0).
                    if !three_d {
                        r.check(
                            &k("tail offset"),
                            c,
                            &what("tail offset"),
                            u64::from(tail.offset),
                            xm.offset,
                        );
                    }
                }
                None => r.check(&k("mip offset"), c, &what("offset"), m.offset, xm.offset),
            }
            let Some((hash, first, last)) = xm.addresses else {
                continue;
            };
            if !l.addressable() {
                r.add(k("not addressable"), || {
                    format!("{} plane {pi} mip {i}", c.name())
                });
                continue;
            }
            let slices = if three_d { m.depth } else { c.depth_or_array };
            let (mut h, mut n, mut f, mut z_last) = (0u64, 0u64, None, 0);
            for z in 0..slices {
                for y in 0..m.height {
                    for xx in 0..m.width {
                        // From the plane's base, as the library's copies
                        // out and element offsets count.
                        let a = l.offset(i as u32, xx, y, z).unwrap();
                        f.get_or_insert(a);
                        z_last = a;
                        h = h.wrapping_add(corpus::addr_mix(a, n));
                        n += 1;
                    }
                }
            }
            if h != hash {
                r.add(k("addresses"), || {
                    format!(
                        "{} plane {pi} mip {i}: first/last ours {:?}/{z_last}, console {first}/{last}",
                        c.name(),
                        f
                    )
                });
            }
        }
    }
}

/// Mismatches we know of and accept, by kind prefix, each with its reason
/// in the notes beside the code that has the shortcut.
const KNOWN: &[&str] = &[
    // We lay out descriptions the library refuses (tiled 1D textures,
    // depth modes for colour formats, colour formats with depth use).
    "accepted/",
    // No compression metadata planes (`Texture`).
    "metadata planes/",
    // No addressing for the pipe and bank XOR modes and MSAA
    // (`Layout::addressable`).
    "not addressable/",
    // No layout for 1-bit, packed 4:2:2 and video formats (`format`).
    "refused format/",
    // No variable-size blocks; drivers never pick them.
    "refused/1d/VAR_",
    "refused/2d/VAR_",
    "refused/3d/VAR_",
];

#[test]
fn layouts_match_the_console_library() {
    let Some(cases) = corpus::load("lockhart") else {
        eprintln!("no corpus in {}; skipped", corpus::dir().display());
        return;
    };
    let mut r = Report::default();
    for c in &cases {
        compare(c, &mut r);
    }
    let unexpected = r.finish(KNOWN);
    assert!(unexpected.is_empty(), "mismatches: {unexpected:?}");
}

/// The mode the console picks when a description leaves it open
/// ([`victory_formats::texture::suggested_swizzle`]), over a wide sweep of
/// descriptions and those of the layout corpus.
#[test]
fn suggestions_match_the_console_library() {
    use victory_formats::texture::suggested_swizzle;
    let Some(rows) = corpus::load_suggestions("lockhart") else {
        eprintln!("no corpus in {}; skipped", corpus::dir().display());
        return;
    };
    let mut wrong: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for s in &rows {
        let dimension = match s.dimension {
            2 => Dimension::Tex1d,
            3 => Dimension::Tex2d,
            _ => Dimension::Tex3d,
        };
        for (reserved, (hr, theirs)) in [(false, s.placed), (true, s.reserved)] {
            if hr != 0 {
                continue;
            }
            let ours = 0x100
                | suggested_swizzle(
                    dimension, s.format, s.width, s.height, s.samples, s.flags, reserved,
                )
                .0;
            if ours != theirs {
                let kind = format!(
                    "dim {} flags {:#x} samples {} reserved {reserved}: ours {ours:#x}, console {theirs:#x}",
                    s.dimension, s.flags, s.samples
                );
                let e = wrong.entry(kind).or_insert((0, format!("{s:?}")));
                e.0 += 1;
            }
        }
    }
    for (kind, (count, example)) in &wrong {
        eprintln!("{kind}: {count}\n      {example}");
    }
    assert!(
        wrong.is_empty(),
        "{} kinds of wrong suggestions",
        wrong.len()
    );
}
