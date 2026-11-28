//! Differential test over the local shader corpus (`tools/shader-corpus`):
//! each case's console container, translated, against the same HLSL compiled
//! for PC, both run on the host GPU with the same bindings and inputs, their
//! output buffers compared word by word.
//!
//! The corpus is built on a machine with the console SDK by
//! `tools/shader-corpus/gen-corpus.ps1` into `VICTORY_GDK_CORPUS` (default
//! `C:\GDK\corpus`); the console compiler's output never enters the
//! repository, so the test skips where the directory is missing. The PC
//! reference computes the console's wave operations through group shared
//! memory over the threads of one console wave (`common.hlsli`), so it gives
//! what 64 (or 32) console lanes compute on any host.
//!
//! Each entry is also translated in the forms a default-off switch gives it,
//! where its DXIL differs from the plain one: wave-wide branches for console
//! wave64 compute programs (`VICTORY_WAVE_WIDE=1`), f32-to-f16 conversions to
//! nearest (`VICTORY_F16_NEAREST=1`), LDS within a console wave
//! (`VICTORY_LDS_IN_WAVE=1`).
//!
//! - `VICTORY_CORPUS_ONLY=text`: only ids containing `text`.
//! - `VICTORY_CORPUS_DUMP=1`: the translations beside the corpus
//!   (`<id>.<form>.ours.<entry>.dxil`).
//! - `VICTORY_WARP=1`: WARP (whose 4-lane waves take no wave64 form).
//!
//! The report (every entry, every mismatching word up to a limit) goes to
//! stderr and to `report.txt` in the corpus directory. Mismatches the
//! translation is known to give, with their reasons, are in [`KNOWN`]; the
//! test fails on any other.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use windows::Win32::Graphics::Direct3D12::*;

use super::host::{Dispatch, Draw, Host, Root, Stride, View};
use super::{HostShader, RootType, translate};

/// The corpus's root constants: (0.75, -1.5, 2.0, 0.125).
const K: [f32; 4] = [0.75, -1.5, 2.0, 0.125];
const OUT_DWORDS: u32 = 16384;
/// Mismatching words kept per entry for `report.txt` (stderr shows the first 12).
const REPORTED: usize = 4096;

/// Entries and forms (`<id prefix> [<form>]` prefixes) whose mismatches are known, with
/// the reason: each is fixed by a switch that is off by default, and that switch's own
/// form of the same entry must match.
const KNOWN: &[(&str, &str)] = &[
    (
        "halves.base.w32 [plain]",
        "f32-to-f16 conversions round toward zero on NVIDIA without VICTORY_F16_NEAREST=1 (its form matches)",
    ),
    (
        "halves.base.w64 [plain]",
        "f32-to-f16 conversions round toward zero on NVIDIA without VICTORY_F16_NEAREST=1 (its form matches)",
    ),
    (
        "lds_in_wave.base.w64 [plain]",
        "LDS shared within a console wave of 64 split over two host waves without VICTORY_LDS_IN_WAVE=1 (its form matches)",
    ),
];

fn corpus_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("VICTORY_GDK_CORPUS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\GDK\corpus"));
    dir.join("manifest.txt").is_file().then_some(dir)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Compare {
    /// Equal bits; any NaN equals any NaN.
    Exact,
    /// Within this many units in the last place; NaN = NaN, +0 = -0.
    Ulp(u32),
    /// Within this relative (or, below 1, absolute) difference; NaN = NaN,
    /// +0 = -0, an infinity only to itself.
    Rel(f32),
}

#[derive(Debug)]
struct Entry {
    id: String,
    draw: bool,
    wave: u32,
    groups: [u32; 3],
    compare: Compare,
    console: Vec<String>,
    pc: Vec<String>,
}

fn parse_manifest(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let field = |key: &str| {
            line.split('\t')
                .find_map(|kv| kv.strip_prefix(key).and_then(|r| r.strip_prefix('=')))
                .unwrap_or_default()
        };
        let list = |key: &str| field(key).split(',').filter(|s| !s.is_empty()).map(str::to_owned).collect();
        let mut groups = [1; 3];
        for (g, v) in groups.iter_mut().zip(field("groups").split(',')) {
            *g = v.parse().unwrap_or(1);
        }
        let compare = match field("compare").split_once(':') {
            Some(("ulp", n)) => Compare::Ulp(n.parse().unwrap_or(0)),
            Some(("rel", x)) => Compare::Rel(x.parse().unwrap_or(0.0)),
            _ => Compare::Exact,
        };
        out.push(Entry {
            id: field("id").to_owned(),
            draw: field("kind") == "draw",
            wave: field("wave").parse().unwrap_or(64),
            groups,
            compare,
            console: list("console"),
            pc: list("pc"),
        });
    }
    out
}

fn same(c: Compare, a: u32, b: u32) -> bool {
    let (x, y) = (f32::from_bits(a), f32::from_bits(b));
    if a == b || x.is_nan() && y.is_nan() {
        return true;
    }
    match c {
        Compare::Exact => false,
        Compare::Ulp(n) => {
            if x == 0.0 && y == 0.0 {
                return true;
            }
            if x.is_nan() || y.is_nan() || (a ^ b) >> 31 != 0 {
                return false;
            }
            (a & 0x7FFF_FFFF).abs_diff(b & 0x7FFF_FFFF) <= n
        }
        Compare::Rel(r) => {
            if x == 0.0 && y == 0.0 {
                return true;
            }
            if !x.is_finite() || !y.is_finite() {
                return false;
            }
            (x - y).abs() <= r * x.abs().max(y.abs()).max(1.0)
        }
    }
}

#[test]
fn compare_modes() {
    let nan = 0x7FC0_0000;
    assert!(same(Compare::Exact, nan, 0xFFC0_0001));
    assert!(!same(Compare::Exact, 0, 0x8000_0000));
    assert!(same(Compare::Ulp(1), 0, 0x8000_0000));
    assert!(same(Compare::Ulp(2), 0x3F80_0000, 0x3F80_0002));
    assert!(!same(Compare::Ulp(2), 0x3F80_0000, 0x3F80_0003));
    assert!(!same(Compare::Ulp(2), 0x3F80_0000, nan));
    assert!(same(Compare::Rel(1e-3), 1.0f32.to_bits(), 1.0005f32.to_bits()));
    assert!(!same(Compare::Rel(1e-3), f32::INFINITY.to_bits(), f32::MAX.to_bits()));
    let m = parse_manifest(
        "# header\nid=a.b.w64\tcase=a\tkind=cs\twave=64\tgroups=2,1,1\tcompare=ulp:2\tconsole=x.bin\tpc=y.bin\n",
    );
    assert_eq!(m.len(), 1);
    assert_eq!((m[0].groups, m[0].compare, m[0].wave, m[0].draw), ([2, 1, 1], Compare::Ulp(2), 64, false));
}

/// The raw buffer (`common.hlsli`): special floats, hashed integers, pairs of
/// halves, small integers; 256 dwords each.
fn raw_data() -> Vec<u32> {
    const SPECIAL: &[u32] = &[
        0x0000_0000, 0x8000_0000, 0x3F80_0000, 0xBF80_0000, 0x3F00_0000, 0xBF00_0000, 0x4000_0000,
        0x7F80_0000, 0xFF80_0000, 0x7FC0_0000, 0xFFC0_0000, 0x7F80_0001, 0x7FA1_2345, 0x0000_0001,
        0x007F_FFFF, 0x8000_0010, 0x0080_0000, 0x8080_0000, 0x7F7F_FFFF, 0xFF7F_FFFF, 0x006C_E3EE,
        0x7EFF_FFFF, 0x477F_E000, 0x477F_F000, 0x3880_0000, 0x3380_0000, 0x322B_CC77, 0x4049_0FDB,
        0x501502F9, 0xD01502F9, 0x3DCC_CCCD, 0x3EAA_AAAB, 0x4B80_0000, 0x4B80_0001, 0x4F00_0000,
        0xCF00_0000, 0x4F80_0000, 0x3F7F_FFFF, 0x3F80_0001, 0xB8D1_B717, 0x0040_0000, 0x8000_0001,
        0x4B00_0000, 0xCB00_0001, 0x3FC0_0000, 0xC020_0000, 0x4120_0000, 0x42C8_0000,
    ];
    let hash = |i: u32| {
        let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x5bd1_e995;
        x ^= x >> 15;
        x = x.wrapping_mul(0x2C1B_3C6D);
        x ^ (x >> 12)
    };
    const HALF: &[u16] = &[
        0x0000, 0x8000, 0x3C00, 0xBC00, 0x7C00, 0xFC00, 0x7E00, 0x7C01, 0x0001, 0x03FF, 0x8200, 0x0400,
        0x7BFF, 0xFBFF, 0x3555, 0x4248, 0x3800, 0x5640, 0x1400, 0x8001,
    ];
    let mut out = Vec::with_capacity(1024);
    for i in 0..256u32 {
        out.push(match SPECIAL.get(i as usize) {
            Some(&s) => s,
            // ordinary values over a spread of exponents
            None => {
                let h = hash(i);
                let m = ((h % 20_000) as f32 - 10_000.0) / 37.0;
                (m * 2f32.powi((h >> 20) as i32 % 24 - 12)).to_bits()
            }
        });
    }
    for i in 0..256u32 {
        out.push(match i {
            0 => 0,
            1 => u32::MAX,
            2 => 0x8000_0000,
            3 => 0x7FFF_FFFF,
            _ => hash(i + 1000),
        });
    }
    for i in 0..256u32 {
        let finite_half = |h: u32| {
            let e = (h >> 10) & 31;
            let h = h & 0xFFFF;
            if e == 31 { h & !0x4000 } else { h }
        };
        let (lo, hi) = if i < 128 {
            (u32::from(HALF[i as usize % HALF.len()]), u32::from(HALF[(i as usize * 7 + 3) % HALF.len()]))
        } else {
            (finite_half(hash(i + 2000)), finite_half(hash(i + 3000)))
        };
        out.push(lo | hi << 16);
    }
    for i in 0..256u32 {
        out.push((i.wrapping_mul(73) ^ (i >> 2)) & 255);
    }
    out
}

/// The texture: texel (x, y) = (x / 16, y / 16, (x ^ y) / 16, 1 - x y / 256).
fn texels() -> Vec<[f32; 4]> {
    (0..256u32)
        .map(|i| {
            let (x, y) = (i % 16, i / 16);
            [x as f32 / 16.0, y as f32 / 16.0, (x ^ y) as f32 / 16.0, 1.0 - (x * y) as f32 / 256.0]
        })
        .collect()
}

fn samplers() -> [D3D12_SAMPLER_DESC; 3] {
    let sampler = |filter, address| D3D12_SAMPLER_DESC {
        Filter: filter,
        AddressU: address,
        AddressV: address,
        AddressW: address,
        MaxAnisotropy: 1,
        MaxLOD: f32::MAX,
        ..Default::default()
    };
    [
        sampler(D3D12_FILTER_MIN_MAG_MIP_POINT, D3D12_TEXTURE_ADDRESS_MODE_CLAMP),
        sampler(D3D12_FILTER_MIN_MAG_MIP_POINT, D3D12_TEXTURE_ADDRESS_MODE_CLAMP),
        sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_TEXTURE_ADDRESS_MODE_WRAP),
    ]
}

/// User data of a translated stage: the root constants, and the tables at
/// their heap places in the console's units (32 bytes a view, 16 a sampler):
/// SRVs from heap index 1, samplers from 1, the UAV at 3. A program that asks
/// how many threads along X run ([`super::USER_DISPATCH_THREADS_X`]) is told
/// all of every group (0).
fn user_data(s: &HostShader, k: &[u32; 4]) -> Result<Vec<u32>, String> {
    let mut data = vec![0; (s.user_data_dwords() as usize).max(1)];
    for u in &s.user_data {
        data[u.index as usize] = match (u.root, u.slot) {
            (RootType::Constants, 0) => k[u.dword as usize & 3],
            (RootType::Table, 1) => 32,
            (RootType::Table, 2) => 16,
            (RootType::Table, 3) => 3 * 32,
            (RootType::Other(super::USER_DISPATCH_THREADS_X), _) => 0,
            other => return Err(format!("unexpected user data {other:?}")),
        };
    }
    Ok(data)
}

/// What one form of an entry gave.
enum Outcome {
    Equal,
    /// (mismatching words, total words, the first few: index, ours, theirs)
    Differs(usize, usize, Vec<(usize, u32, u32)>),
    /// The translation, the host or the reference failed.
    Failed(String),
}

struct Bench<'a> {
    host: &'a Host,
    dir: &'a Path,
    k: [u32; 4],
    raw: Vec<u32>,
    texels: Vec<[f32; 4]>,
    dummy: [[f32; 4]; 1],
    samplers: [D3D12_SAMPLER_DESC; 3],
    dump: bool,
}

impl Bench<'_> {
    fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        std::fs::read(self.dir.join(name)).map_err(|e| format!("{name}: {e}"))
    }

    fn views(&self) -> Vec<View<'_>> {
        vec![
            View::Texture(1, 1, &self.dummy),
            View::Texture(16, 16, &self.texels),
            View::Buffer { data: &self.raw, stride: Stride::Raw },
            View::RawUav(OUT_DWORDS),
        ]
    }

    fn reference(&self, e: &Entry) -> Result<Vec<u32>, String> {
        let table = |sampler, index| Root::Table { sampler, index };
        if e.draw {
            let (vs, ps) = (self.read(&e.pc[0])?, self.read(&e.pc[1])?);
            // SAFETY: the PC container carries its root signature.
            let root: ID3D12RootSignature =
                unsafe { self.host.device.CreateRootSignature(0, &ps) }.map_err(|e| e.to_string())?;
            let pso = self.host.pipeline_with(&root, &vs, &ps)?;
            let roots = vec![(0, Root::Constants(self.k.to_vec())), (1, table(false, 1)), (2, table(true, 1))];
            return self.draw(&root, &pso, roots);
        }
        let cs = self.read(&e.pc[0])?;
        // SAFETY: as above.
        let root: ID3D12RootSignature =
            unsafe { self.host.device.CreateRootSignature(0, &cs) }.map_err(|e| e.to_string())?;
        let pso = self.host.compute_pipeline_with(&root, &cs)?;
        let roots = vec![
            (0, Root::Constants(self.k.to_vec())),
            (1, table(false, 1)),
            (2, table(true, 1)),
            (3, table(false, 3)),
        ];
        self.dispatch(&root, &pso, roots, e.groups)
    }

    fn ours(&self, e: &Entry, shaders: &[HostShader]) -> Result<Vec<u32>, String> {
        if e.draw {
            let (vs, ps) = (&shaders[0], &shaders[1]);
            let (root, pso) = self.host.pipeline(vs, ps)?;
            let roots = vec![
                (0, Root::Constants(user_data(vs, &self.k)?)),
                (1, Root::Constants(user_data(ps, &self.k)?)),
            ];
            return self.draw(&root, &pso, roots);
        }
        let cs = &shaders[0];
        if !cs.root_cbvs.is_empty() || !cs.root_srvs.is_empty() || !cs.root_uavs.is_empty() {
            return Err("the translation asks for root views".to_owned());
        }
        let (root, pso) = self.host.compute_pipeline(cs)?;
        self.dispatch(&root, &pso, vec![(0, Root::Constants(user_data(cs, &self.k)?))], e.groups)
    }

    fn dispatch(
        &self,
        root: &ID3D12RootSignature,
        pso: &ID3D12PipelineState,
        roots: Vec<(u32, Root)>,
        groups: [u32; 3],
    ) -> Result<Vec<u32>, String> {
        let views = self.views();
        let d = Dispatch { roots, views: &views, samplers: &self.samplers, groups };
        Ok(self.host.dispatch(root, pso, &d)?.swap_remove(0))
    }

    fn draw(&self, root: &ID3D12RootSignature, pso: &ID3D12PipelineState, roots: Vec<(u32, Root)>) -> Result<Vec<u32>, String> {
        // A triangle over the whole target: POSITION (4 floats), TEXCOORD0 (2).
        let vertices = [
            -1.0, -1.0, 0.5, 1.0, 0.0, 1.0, //
            -1.0, 3.0, 0.5, 1.0, 0.0, -1.0, //
            3.0, -1.0, 0.5, 1.0, 2.0, 1.0,
        ];
        let textures: [(u32, u32, &[[f32; 4]]); 2] = [(1, 1, &self.dummy), (16, 16, &self.texels)];
        let d = Draw {
            roots,
            textures: &textures,
            samplers: &self.samplers,
            vertices: &vertices,
            stride: 24,
            size: (16, 16),
            mesh_groups: 0,
        };
        Ok(self.host.draw(root, pso, &d)?.iter().flatten().map(|f| f.to_bits()).collect())
    }

    fn compare(e: &Entry, ours: &[u32], theirs: &[u32]) -> Outcome {
        let bad: Vec<(usize, u32, u32)> = ours
            .iter()
            .zip(theirs)
            .enumerate()
            .filter(|(_, (a, b))| !same(e.compare, **a, **b))
            .map(|(i, (a, b))| (i, *a, *b))
            .collect();
        if bad.is_empty() && ours.len() == theirs.len() {
            Outcome::Equal
        } else {
            Outcome::Differs(bad.len(), theirs.len(), bad.into_iter().take(REPORTED).collect())
        }
    }
}

/// The translations of an entry's console stages, in the forms tried: as a
/// default run gives them, then in each form a default-off switch gives them
/// where that gives other DXIL.
fn translations(e: &Entry, bench: &Bench) -> Vec<(&'static str, Result<Vec<HostShader>, String>)> {
    let containers: Result<Vec<Vec<u8>>, String> = e.console.iter().map(|n| bench.read(n)).collect();
    let containers = match containers {
        Ok(c) => c,
        Err(err) => return vec![("plain", Err(err))],
    };
    let all = |c: &[Vec<u8>]| -> Result<Vec<HostShader>, String> {
        c.iter().map(|b| translate(b).map_err(|e| format!("does not translate: {e}"))).collect()
    };
    let plain = all(&containers);
    let mut out = vec![("plain", plain)];
    fn add(out: &mut Vec<(&'static str, Result<Vec<HostShader>, String>)>, form: &'static str, other: Result<Vec<HostShader>, String>) {
        let differs = match (&out[0].1, &other) {
            (Ok(a), Ok(b)) => a.iter().zip(b).any(|(x, y)| x.dxil != y.dxil),
            (Err(_), Ok(_)) => true,
            _ => false,
        };
        if differs {
            out.push((form, other));
        }
    }
    if !e.draw && e.wave == 64 {
        // The per-lane branches around a console wave64's cross-lane code taken by the
        // whole wave on 32-lane hosts (`VICTORY_WAVE_WIDE=1`, off by default but for
        // the title's scene kernels).
        let was = std::env::var_os("VICTORY_WAVE_WIDE");
        // SAFETY: the test holds ONE_AT_A_TIME, as every test that reads this switch.
        unsafe { std::env::set_var("VICTORY_WAVE_WIDE", "1") };
        let wide = all(&containers);
        match was {
            // SAFETY: as above.
            Some(v) => unsafe { std::env::set_var("VICTORY_WAVE_WIDE", v) },
            None => unsafe { std::env::remove_var("VICTORY_WAVE_WIDE") },
        }
        add(&mut out, "wave-wide", wide);
    }
    // f32-to-f16 conversions rounded to nearest even (`VICTORY_F16_NEAREST=1`, off by default).
    let was = super::lower::TEST_F16_NEAREST.replace(Some(true));
    let nearest = all(&containers);
    super::lower::TEST_F16_NEAREST.set(was);
    add(&mut out, "f16-nearest", nearest);
    // LDS shared within a console wave keeping the console's waves (`VICTORY_LDS_IN_WAVE=1`).
    let was = super::lds_in_wave::TEST_LDS_IN_WAVE.replace(Some(true));
    let in_wave = all(&containers);
    super::lds_in_wave::TEST_LDS_IN_WAVE.set(was);
    add(&mut out, "lds-in-wave", in_wave);
    out
}

/// The host's widest wave and whether it is AMD RDNA, as the renderer tells the translator.
fn translation_caps(host: &Host) -> Option<(u32, bool)> {
    let mut waves = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
    // SAFETY: a feature structure of the requested type and size.
    unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS1,
            (&raw mut waves).cast(),
            size_of_val(&waves) as u32,
        )
    }
    .ok()?;
    let rdna = waves.WaveLaneCountMin == 32 && waves.WaveLaneCountMax == 64 && adapter(host).is_some_and(|d| d.VendorId == 0x1002);
    Some((waves.WaveLaneCountMax, rdna))
}

fn adapter(host: &Host) -> Option<windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_DESC1> {
    use windows::Win32::Graphics::Dxgi::*;
    // SAFETY: plain adapter queries for a live device.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()).ok()?.GetDesc1().ok()
    }
}

fn adapter_name(host: &Host) -> String {
    adapter(host).map_or_else(String::new, |d| String::from_utf16_lossy(&d.Description).trim_end_matches('\0').to_owned())
}

#[test]
fn corpus_translations_match_pc() {
    let Some(dir) = corpus_dir() else {
        eprintln!("no shader corpus (C:\\GDK\\corpus or VICTORY_GDK_CORPUS); skipped");
        return;
    };
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let host = match Host::new(false) {
        Ok(host) => host,
        Err(e) => {
            eprintln!("no SM 6.6 device ({e}); skipped");
            return;
        }
    };
    // The translator is told the host's widest wave, as the renderer tells it.
    let (max_wave, rdna) = translation_caps(&host).unwrap_or((32, false));
    let was_wave = super::lower::TEST_HOST_WAVE.replace(Some(max_wave));
    let was_rdna = super::lower::TEST_RDNA.replace(Some(if rdna { super::rdna_float() } else { 0 }));
    let text = std::fs::read_to_string(dir.join("manifest.txt")).unwrap();
    let only = std::env::var("VICTORY_CORPUS_ONLY").ok();
    let entries: Vec<Entry> = parse_manifest(&text)
        .into_iter()
        .filter(|e| only.as_deref().is_none_or(|o| e.id.contains(o)))
        .collect();
    let k = K.map(f32::to_bits);
    let bench = Bench {
        host: &host,
        dir: &dir,
        k,
        raw: raw_data(),
        texels: texels(),
        dummy: [[9.0; 4]],
        samplers: samplers(),
        dump: std::env::var_os("VICTORY_CORPUS_DUMP").is_some_and(|v| v == "1"),
    };
    let mut validator =
        super::validator::Validator::load(super::validator::Validator::default_path().as_deref()).ok();
    let mut report = format!(
        "{}\nhost: {} (waves up to {max_wave})\n",
        text.lines().next().unwrap_or_default(),
        adapter_name(&host)
    );
    let mut unexpected = Vec::new();
    for e in &entries {
        let theirs = bench.reference(e);
        for (form, shaders) in translations(e, &bench) {
            let outcome = match (&shaders, &theirs) {
                (Err(err), _) => Outcome::Failed(err.clone()),
                (_, Err(err)) => Outcome::Failed(format!("the PC reference failed: {err}")),
                (Ok(shaders), Ok(theirs)) => {
                    let invalid = validator.as_mut().and_then(|v| {
                        shaders.iter().find_map(|s| v.validate(&mut s.dxil.clone()).err())
                    });
                    if bench.dump {
                        let entries = if e.draw { ["vs", "ps"].as_slice() } else { ["cs"].as_slice() };
                        for (s, entry) in shaders.iter().zip(entries) {
                            let _ = std::fs::write(dir.join(format!("{}.{form}.ours.{entry}.dxil", e.id)), &s.dxil);
                        }
                    }
                    match (invalid, bench.ours(e, shaders)) {
                        (Some(err), _) => Outcome::Failed(format!("invalid DXIL: {err}")),
                        (None, Err(err)) => Outcome::Failed(format!("the host refused or failed: {err}")),
                        (None, Ok(ours)) => Bench::compare(e, &ours, theirs),
                    }
                }
            };
            let name = format!("{} [{form}]", e.id);
            let known = KNOWN.iter().find(|(prefix, _)| name.starts_with(prefix)).map(|(_, why)| *why);
            let line = match &outcome {
                Outcome::Equal => format!("{name}: equal"),
                Outcome::Failed(err) => format!("{name}: FAILED: {err}"),
                Outcome::Differs(n, total, first) => {
                    let mut s = format!("{name}: {n} of {total} words differ");
                    for (i, a, b) in first.iter().take(12) {
                        let _ = write!(
                            s,
                            "\n    word {i}: ours {a:#010x} ({:e}) vs PC {b:#010x} ({:e})",
                            f32::from_bits(*a),
                            f32::from_bits(*b)
                        );
                    }
                    s
                }
            };
            let line = match (known, &outcome) {
                (Some(why), Outcome::Differs(..) | Outcome::Failed(_)) => format!("{line}\n    (known: {why})"),
                _ => line,
            };
            eprintln!("{line}");
            report.push_str(&line);
            report.push('\n');
            if let Outcome::Differs(_, _, all) = &outcome {
                for (i, a, b) in all.iter().skip(12) {
                    let _ = writeln!(report, "    word {i}: ours {a:#010x} vs PC {b:#010x}");
                }
            }
            if known.is_none() && !matches!(outcome, Outcome::Equal) {
                unexpected.push(name);
            }
        }
    }
    super::lower::TEST_HOST_WAVE.set(was_wave);
    super::lower::TEST_RDNA.set(was_rdna);
    let _ = std::fs::write(dir.join("report.txt"), &report);
    assert!(unexpected.is_empty(), "corpus mismatches: {unexpected:#?}");
}
