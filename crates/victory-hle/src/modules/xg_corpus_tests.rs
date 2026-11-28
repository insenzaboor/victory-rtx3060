//! `xg` against the console's layout library, from the local reference
//! corpus (`victory-formats/tests/common/xg_corpus.rs`; skipped when
//! absent): the suggested mode, whether a computer is made, and every
//! field of the layout the title reads, plane by plane and mip by mip, as
//! the title sees them through the computer.
//!
//! `cargo test --release -p victory-hle xg_corpus -- --nocapture`

use super::xg_corpus::{self as corpus, Case, Report, is_data, mode_name};
use super::*;

fn desc_of(c: &Case, layout: u32) -> ResourceDesc {
    ResourceDesc {
        dimension: c.dimension,
        alignment: 0,
        width: u64::from(c.width),
        height: c.height,
        depth_or_array: c.depth_or_array as u16,
        mips: c.mips as u16,
        format: c.format,
        samples: c.samples,
        quality: 0,
        layout,
        flags: c.flags,
    }
}

fn slot<T: Copy>(c: This, index: usize) -> T {
    // SAFETY: the computer is live; T is the slot's function type.
    unsafe { std::mem::transmute_copy(&(*c).vtable.0[index]) }
}

fn compare(c: &Case, r: &mut Report) {
    let dim = ["?", "?", "1d", "2d", "3d"][c.dimension as usize];
    for (layout, (hr, theirs), what) in [
        (0, c.suggested, "suggest"),
        (2, c.suggested_reserved, "suggest reserved"),
    ] {
        let mut ours = 0;
        let our_hr = XGSuggestSwizzleMode(&desc_of(c, layout), 0, &mut ours);
        if hr == 0 {
            r.check(
                &format!("{what}/{dim}/flags {:#x}", c.flags),
                c,
                what,
                (our_hr, ours),
                (0, theirs),
            );
        }
    }
    let d = desc_of(c, c.layout);
    let mut p = std::ptr::null_mut();
    let created = XGCreateTextureComputer(&d, &mut p) == S_OK;
    let mode = match c.layout {
        0 | 2 => c
            .result
            .as_ref()
            .and_then(|l| l.planes.first())
            .and_then(|p| p.mips.first())
            .map_or(99, |m| m.swizzle),
        l => l & 0xff,
    };
    let k = |what: &str| format!("{what}/{dim}/{}", mode_name(mode));
    let x = match (&c.result, created) {
        (None, false) => return,
        (None, true) => {
            r.add(k("accepted"), || c.name());
            release(p);
            return;
        }
        (Some(_), false) => {
            let kind = match victory_formats::texture::format(c.format) {
                None => format!("refused format/{}", c.format),
                Some(_) => k("refused"),
            };
            r.add(kind, || c.name());
            return;
        }
        (Some(x), true) => x,
    };
    if x.planes.iter().any(|p| is_data(p.usage) && p.size == 0) {
        release(p);
        return;
    }
    r.compared += 1;
    // SAFETY: plain data, filled by the call.
    let mut l: Box<LayoutOut> = Box::new(unsafe { std::mem::zeroed() });
    let get: extern "system" fn(This, *mut LayoutOut) -> HRESULT = slot(p, 2);
    assert_eq!(get(p, &mut *l), S_OK);
    let metadata = x.planes.iter().any(|p| !is_data(p.usage));
    if metadata {
        r.add(k("metadata planes"), || c.name());
    } else {
        r.check(&k("size"), c, "size", l.size, x.size);
        r.check(&k("alignment"), c, "alignment", l.alignment, x.align);
        r.check(&k("planes"), c, "planes", l.planes as usize, x.planes.len());
    }
    r.check(&k("mips"), c, "mips", l.mips, x.mips);
    r.check(&k("dimension"), c, "dimension", l.dimension, x.dimension);
    let theirs: Vec<_> = x.planes.iter().filter(|p| is_data(p.usage)).collect();
    for (i, (o, t)) in l
        .plane
        .iter()
        .take(l.planes as usize)
        .zip(theirs)
        .enumerate()
    {
        let w = |s: &str| format!("plane {i} {s}");
        r.check(&k("plane usage"), c, &w("usage"), o.usage, t.usage);
        if !metadata {
            r.check(&k("plane offset"), c, &w("offset"), o.offset, t.offset);
        }
        r.check(&k("plane size"), c, &w("size"), o.size, t.size);
        r.check(
            &k("plane slice size"),
            c,
            &w("slice size"),
            o.slice_size,
            t.slice_size,
        );
        r.check(
            &k("plane alignment"),
            c,
            &w("alignment"),
            o.alignment,
            t.align,
        );
        r.check(&k("plane bpe"), c, &w("bpe"), o.element_bytes, t.bpe);
        r.check(
            &k("plane mip counts"),
            c,
            &w("standard, tail"),
            (o.standard_mips, o.tail_mips),
            (t.standard_mips, t.tail_mips),
        );
        for (m, (om, tm)) in o.mips.iter().zip(&t.mips).enumerate() {
            let w = |s: &str| format!("plane {i} mip {m} {s}");
            let f = |s: &str| k(&format!("mip {s}"));
            r.check(&f("size"), c, &w("size"), om.size, tm.size);
            r.check(&f("offset"), c, &w("offset"), om.offset, tm.offset);
            r.check(&f("slice2d"), c, &w("slice2d"), om.slice_size, tm.slice2d);
            r.check(
                &f("pitch"),
                c,
                &w("pitch px, bytes"),
                (om.pitch_texels, om.pitch_bytes),
                (tm.pitch_px, tm.pitch_bytes),
            );
            r.check(&f("alignment"), c, &w("alignment"), om.alignment, tm.align);
            r.check(&f("padded"), c, &w("padded"), om.padded, tm.padded);
            r.check(&f("elements"), c, &w("elements"), om.elements, tm.elements);
            r.check(&f("pixels"), c, &w("pixels"), om.texels, tm.pixels);
            r.check(
                &f("depth or array"),
                c,
                &w("depth or array"),
                om.depth_or_array,
                tm.depth_or_array,
            );
            r.check(&f("samples"), c, &w("samples"), om.samples, tm.samples);
            r.check(&f("swizzle"), c, &w("swizzle"), om.swizzle, tm.swizzle);
            r.check(
                &f("bank rotation"),
                c,
                &w("bank rotation"),
                om.bank_rotation,
                [tm.bank_mask, tm.bank_bytes],
            );
            r.check(
                &f("slice depth"),
                c,
                &w("slice depth"),
                om.slice_depth,
                tm.slice_depth,
            );
            r.check(&f("in tail"), c, &w("in tail"), om.in_tail, tm.in_tail);
            let tail = [
                om.tail_position & 0x7ff,
                om.tail_position >> 11 & 0x7ff,
                om.tail_position >> 22,
            ];
            r.check(&f("tail position"), c, &w("tail position"), tail, tm.tail);
        }
    }
    if let Some(t) = &x.tiling {
        type Tiling = extern "system" fn(
            This,
            *mut u32,
            *mut PackedMips,
            *mut [u32; 3],
            *mut u32,
            u32,
            *mut SubresourceTiling,
        ) -> HRESULT;
        let tiling: Tiling = slot(p, 10);
        let (mut tiles, mut shape, mut n) = (0, [0; 3], 256u32);
        let mut packed = PackedMips {
            standard: 0,
            packed: 0,
            tiles: 0,
            start: 0,
        };
        let mut subs: Vec<SubresourceTiling> = (0..256)
            .map(|_| SubresourceTiling {
                width: 0,
                height: 0,
                depth: 0,
                start: 0,
            })
            .collect();
        let hr = tiling(
            p,
            &mut tiles,
            &mut packed,
            &mut shape,
            &mut n,
            0,
            subs.as_mut_ptr(),
        );
        r.check(&k("tiling hr"), c, "tiling hr", hr as u32, t.hr);
        if hr == S_OK && t.hr == 0 {
            r.check(&k("tiling tiles"), c, "tiles", tiles, t.total);
            let ours = (
                u32::from(packed.standard),
                u32::from(packed.packed),
                packed.tiles,
                packed.start,
            );
            r.check(
                &k("tiling packed"),
                c,
                "packed",
                ours,
                (t.standard, t.packed, t.packed_tiles, t.packed_start),
            );
            r.check(&k("tiling shape"), c, "shape", shape, t.shape);
            r.check(
                &k("tiling count"),
                c,
                "count",
                n as usize,
                t.subresources.len(),
            );
            // Slice 0's: past it the library fills a few slices of a
            // mipmapped array with another slice's numbers.
            let first = (t.standard as usize)
                .min(n as usize)
                .min(t.subresources.len());
            let ours: Vec<[u32; 4]> = subs[..first]
                .iter()
                .map(|s| [s.width, u32::from(s.height), u32::from(s.depth), s.start])
                .collect();
            r.check(
                &k("tiling subresources"),
                c,
                "subresources",
                ours,
                t.subresources[..first].to_vec(),
            );
        }
    }
    release(p);
}

/// Kinds of mismatch we know and accept (see `victory-formats`'s
/// `tests/xg_corpus.rs` for the layout shortcuts behind them).
const KNOWN: &[&str] = &[
    "accepted/",
    "metadata planes/",
    "refused format/",
    "refused/1d/VAR_",
    "refused/2d/VAR_",
    "refused/3d/VAR_",
];

#[test]
fn xg_corpus_layouts_match_the_console_library() {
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
