//! Resizable BAR: card memory the CPU writes directly (`docs/design/rebar.md`).
//!
//! With Resizable BAR on (BIOS: Above 4G Decoding and Re-Size BAR), the card's
//! whole memory is a window the CPU can map, and Direct3D 12 offers it as GPU
//! upload heaps (`D3D12_HEAP_TYPE_GPU_UPLOAD`, reported by
//! `D3D12_FEATURE_DATA_D3D12_OPTIONS16::GPUUploadHeapSupported`). Without it the
//! window is 256 MiB, the runtime reports no such heaps, and every path here
//! falls back to what it did before.
//!
//! Two things live here:
//!
//! - [`log_start`]: one line at start-up, `resizable BAR: ...`, with the size
//!   of the card's CPU-visible window (the largest memory range Windows gave
//!   the card's PCI device), its memory, whether GPU upload heaps are
//!   supported, the Direct3D 12 runtime loaded, and what the BAR switches do.
//! - `VICTORY_REBAR_DIRECT=1` ([`direct`]): the card sides of host copies of
//!   title memory (`crate::shadow`'s copies with two sides: big title buffers,
//!   windows on the card, memory read by address) are made in GPU upload
//!   heaps, and a refresh writes the bytes it took from title memory straight
//!   into the card side, through the mapping, as well as into the CPU's side.
//!   Those bytes are no longer sent: no copy out of the CPU's side into the
//!   submission's own memory, no copy command on the card, no barrier. The
//!   CPU's side stays the reference that sends of what changed and the
//!   compare of what shaders wrote are made against, so nothing of ours ever
//!   reads card memory through the mapping.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;

/// What Windows gave the card, found at start-up ([`log_start`]): the bytes of
/// its largest PCI memory range (its BAR), and of its own memory.
static FOUND: OnceLock<(Option<u64>, Option<u64>)> = OnceLock::new();

/// Since the last frame line: bytes written straight into card sides, runs of
/// them, bytes that went the old way because a send still in the air holds
/// them, and bytes noted for the card to hash again.
pub(crate) static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Bytes of card sides alive in card memory the CPU maps ([`side`]).
static DIRECT_BYTES: AtomicU64 = AtomicU64::new(0);

/// Whether `VICTORY_REBAR_DIRECT=1` asks for direct card sides.
pub(crate) fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REBAR_DIRECT").is_some_and(|v| v == "1"))
}

/// Why direct card sides cannot be had, or `None` if they can: `upload_heaps`
/// says whether the card's memory can be mapped (GPU upload heaps).
fn refusal(asked: bool, upload_heaps: bool, late: bool, relay: bool, upcheck: bool) -> Option<&'static str> {
    if !asked {
        return Some("not asked for (VICTORY_REBAR_DIRECT=1)");
    }
    if !upload_heaps {
        return Some("no GPU upload heaps: Resizable BAR is off, or the driver or Windows does not offer them; copies keep their card sides in device-local memory and their sends");
    }
    // Flights in the air without the relay merge what shaders wrote with no
    // notes of when the card got which bytes (`Shadow::card_merge`).
    if late && !relay {
        return Some("flights in the air without the relay (VICTORY_LATE_WAIT without VICTORY_RELAY)");
    }
    if upcheck {
        return Some("VICTORY_UPCOPY_CHECK compares the card sides with what was sent");
    }
    None
}

/// Whether direct card sides are in force: asked for, and possible
/// ([`refusal`]). Said once. Never called while the host is being made.
pub(crate) fn direct() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !asked() {
            return false;
        }
        let heaps = crate::host::host().is_some_and(|h| h.mapped_card_memory());
        match refusal(true, heaps, crate::host::late(), crate::host::relay(), crate::host::upcheck::on()) {
            None => {
                tracing::info!(
                    budget_mb = most() >> 20,
                    write_through = write_through(),
                    no_cpu_side = crate::shadow::card_no_cpu_side(),
                    "resizable BAR: VICTORY_REBAR_DIRECT in force: card sides of host copies are made in card memory the CPU \
                     maps, and refreshes write title bytes straight into them (from the CPU side; of a copy without one, \
                     VICTORY_CARD_NO_CPU_SIDE, from title memory)"
                );
                true
            }
            Some(why) => {
                tracing::warn!("resizable BAR: VICTORY_REBAR_DIRECT asked for but not in force, falling back: {why}");
                false
            }
        }
    })
}

/// Whether a refresh writes into a direct card side (`VICTORY_REBAR_WRITE=0`:
/// such sides are filled by sends, as other card sides are; with `VICTORY_AB`
/// naming it, on and off while the title runs). Either way is right: a side in
/// card memory the CPU maps takes copies on the card as well as the CPU's
/// writes.
pub(crate) fn write_through() -> bool {
    crate::toggled!("VICTORY_REBAR_WRITE")
}

/// Whether the memory submissions' sends come from lies in card memory the CPU
/// maps as well (`crate::host::send`): with direct card sides what is left to
/// send is small (merges, the title's buffer copies done on the CPU), and the
/// copies of it then cross no bus. `VICTORY_SEND_BAR=0` keeps it in the PC's
/// memory; `=1` asks for it without direct card sides.
pub(crate) fn sends_on_card() -> bool {
    match std::env::var("VICTORY_SEND_BAR").as_deref() {
        Ok("1") => true,
        Ok(_) => false,
        Err(_) => direct(),
    }
}

/// The most bytes of direct card sides, in bytes: `VICTORY_REBAR_DIRECT_MB`, or
/// [`default_most`] of what was found at start-up.
fn most() -> u64 {
    static MOST: OnceLock<u64> = OnceLock::new();
    *MOST.get_or_init(|| {
        let asked = std::env::var("VICTORY_REBAR_DIRECT_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        let (bar, own) = FOUND.get().copied().unwrap_or((None, None));
        let budget = crate::host::host_made().and_then(|h| h.video_memory()).map(|[budget, ..]| budget);
        asked.map_or_else(|| default_most(bar, budget.or(own)), |mb| mb << 20)
    })
}

/// The default of [`most`] from the BAR's bytes and the card's budget (or its
/// memory): three quarters of the budget, and no more than the BAR less 512
/// MiB (the driver's own mappings, and the sends' memory, [`sends_on_card`]).
/// 2 GiB where neither is known. The card sides are counted with the other
/// copies on the card too (`crate::shadow::card_limits`), whose limits come
/// first: this is only the BAR's.
fn default_most(bar: Option<u64>, budget: Option<u64>) -> u64 {
    const MIB: u64 = 1 << 20;
    let from_bar = bar.map(|b| b.saturating_sub(512 * MIB));
    let from_budget = budget.map(|b| b / 4 * 3);
    match (from_bar, from_budget) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => 2048 * MIB,
    }
}

/// A card side of `size` bytes in card memory the CPU maps, and where the CPU
/// maps it, if direct card sides are in force and their budget has room.
pub(crate) fn side(host: &crate::host::Host, size: u64) -> Option<(ID3D12Resource, usize)> {
    if !direct() {
        return None;
    }
    if DIRECT_BYTES.fetch_add(size, Ordering::Relaxed) + size > most() {
        DIRECT_BYTES.fetch_sub(size, Ordering::Relaxed);
        return None;
    }
    match host.mapped_card_buffer(size, true) {
        Some((buffer, data)) if !data.is_null() => Some((buffer, data as usize)),
        _ => {
            DIRECT_BYTES.fetch_sub(size, Ordering::Relaxed);
            None
        }
    }
}

/// A direct card side of `size` bytes ([`side`]) was let go.
pub(crate) fn freed(size: u64) {
    DIRECT_BYTES.fetch_sub(size, Ordering::Relaxed);
}

/// The CPU's writes into card memory are done: write-combined stores reach the
/// card in no set order and may sit in the CPU's buffers, so they are pushed
/// out before anything tells the card to read them.
pub(crate) fn written() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a store fence has no operands and no other effect.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(Ordering::SeqCst);
}

/// Cuts `runs` (offsets `[from, to)`) where a send still in the air holds
/// them (`busy`, any order, may overlap): what it holds must go the send's way
/// again, behind it on the card, or the older bytes it carries would land over
/// the newer ones written now. Returns (to send, to write directly), each in
/// the order of `runs`.
pub(crate) fn split_runs(runs: &[(usize, usize)], busy: &[(usize, usize)]) -> (Vec<(usize, usize)>, Vec<(usize, usize)>) {
    if busy.is_empty() {
        return (Vec::new(), runs.iter().copied().filter(|r| r.0 < r.1).collect());
    }
    // In order, those that overlap or touch as one.
    let mut held: Vec<(usize, usize)> = busy.iter().copied().filter(|r| r.0 < r.1).collect();
    held.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(held.len());
    for (a, b) in held {
        match joined.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    let (mut send, mut direct) = (Vec::new(), Vec::new());
    for &(a, b) in runs.iter().filter(|r| r.0 < r.1) {
        let mut at = a;
        let first = joined.partition_point(|r| r.1 <= a);
        for &(x, y) in joined[first..].iter().take_while(|r| r.0 < b) {
            let (x, y) = (x.max(a), y.min(b));
            if x > at {
                direct.push((at, x));
            }
            send.push((x.max(at), y));
            at = y;
        }
        if at < b {
            direct.push((at, b));
        }
    }
    (send, direct)
}

/// The frame line of direct card sides, if any wrote something.
pub(crate) fn log_frame(frames: f64) {
    let t: Vec<f64> = STATS.iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames.max(1.0)).collect();
    if !direct() || t.iter().all(|v| *v == 0.0) {
        return;
    }
    tracing::info!(
        "resizable BAR per frame (VICTORY_REBAR_DIRECT): {:.1} MB written straight into card sides in {:.0} runs; {:.2} MB sent \
         instead (a send in the air held them); {:.1} MB for the card to hash again; {} MB of card sides the CPU maps",
        t[0] / (1 << 20) as f64,
        t[1],
        t[2] / (1 << 20) as f64,
        t[3] / (1 << 20) as f64,
        DIRECT_BYTES.load(Ordering::Relaxed) >> 20,
    );
}

/// What the BAR looks like: off (256 MiB or less, the window without
/// Resizable BAR), on (the window holds the card's memory), or between.
fn verdict(bar: Option<u64>, own: Option<u64>) -> &'static str {
    const MIB: u64 = 1 << 20;
    match (bar, own) {
        (None, _) => "not known (no memory range of the card found)",
        (Some(b), _) if b <= 256 * MIB => "OFF (a 256 MiB window)",
        (Some(b), Some(o)) if b >= o => "ON (the window holds all of the card's memory)",
        (Some(_), Some(_)) => "PARTIAL (a window larger than 256 MiB, smaller than the card's memory)",
        (Some(_), None) => "ON (a window larger than 256 MiB)",
    }
}

/// The `D3D12SDKVersion` of the Direct3D 12 runtime this process loaded.
fn runtime_sdk_version() -> Option<u32> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    let name: Vec<u16> = "D3D12Core.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a module of this process by name, and the address of a data
    // export of it, a `u32` that lives as long as the module.
    unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        if module.is_null() {
            return None;
        }
        let at = GetProcAddress(module, c"D3D12SDKVersion".as_ptr().cast())?;
        Some((at as *const u32).read_unaligned())
    }
}

/// Whether the device offers GPU upload heaps.
fn upload_heaps(device: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
    // SAFETY: writes `options` of the given size.
    let ok = unsafe {
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16, (&raw mut options).cast(), size_of_val(&options) as u32)
            .is_ok()
    };
    ok && options.GPUUploadHeapSupported.as_bool()
}

/// The start-up line: grep the log for `resizable BAR:`.
pub(crate) fn log_start(device: &ID3D12Device, adapter: Option<&IDXGIAdapter3>) {
    // SAFETY: a plain query of the adapter's description.
    let desc = adapter.and_then(|a| unsafe { a.GetDesc1() }.ok());
    let own = desc.as_ref().map(|d| d.DedicatedVideoMemory as u64).filter(|&b| b > 0);
    let bar = desc.as_ref().and_then(|d| bar_bytes(d.VendorId, d.DeviceId, d.SubSysId));
    let _ = FOUND.set((bar, own));
    let heaps = upload_heaps(device);
    let mb = |b: Option<u64>| b.map_or_else(|| "?".to_owned(), |b| (b >> 20).to_string());
    let runtime = crate::streamline::d3d12_core_path().map_or_else(|| "?".to_owned(), |p| p.display().to_string());
    let sdk = runtime_sdk_version().map_or_else(|| "?".to_owned(), |v| format!("1.{v}"));
    let direct = match refusal(asked(), heaps, crate::host::late(), crate::host::relay(), crate::host::upcheck::on()) {
        None => "on".to_owned(),
        Some(_) if !asked() => "off (VICTORY_REBAR_DIRECT=1 asks for it)".to_owned(),
        Some(why) => format!("asked for, falling back: {why}"),
    };
    let set = |name: &str| std::env::var(name).unwrap_or_else(|_| "unset".to_owned());
    tracing::info!(
        "resizable BAR: {}; BAR {} MiB (the card's largest PCI memory range), the card's own memory {} MiB; GPU upload heaps \
         (D3D12 OPTIONS16.GPUUploadHeapSupported): {}; Direct3D 12 runtime {} (SDK {}); VICTORY_REBAR_DIRECT {}; \
         VICTORY_SEND_BAR={}, VICTORY_WC_BAR={}, VICTORY_WINDOWS_BAR_MB={}",
        verdict(bar, own),
        mb(bar),
        mb(own),
        if heaps { "yes" } else { "no" },
        runtime,
        sdk,
        direct,
        set("VICTORY_SEND_BAR"),
        set("VICTORY_WC_BAR"),
        set("VICTORY_WINDOWS_BAR_MB"),
    );
}

/// Whether a device instance ID (`PCI\VEN_10DE&DEV_2504&SUBSYS_...\...`) is
/// the adapter's: vendor and device, and the subsystem if DXGI gave one.
fn instance_matches(id: &str, vendor: u32, device: u32, subsys: u32) -> bool {
    let id = id.to_ascii_uppercase();
    let head = format!("PCI\\VEN_{vendor:04X}&DEV_{device:04X}");
    id.starts_with(&head) && (subsys == 0 || id.contains(&format!("SUBSYS_{subsys:08X}")))
}

/// The bytes of the largest of memory ranges `[base, end]` (end inclusive):
/// a card's VRAM window is its largest BAR (registers and the like are 16-32
/// MiB).
fn largest(ranges: &[(u64, u64)]) -> Option<u64> {
    ranges.iter().filter(|r| r.1 >= r.0).map(|r| r.1 - r.0 + 1).max()
}

/// The bytes of the BAR of the PCI display device with these IDs: the largest
/// memory range Windows allocated to it (Device Manager's "Large Memory
/// Range"), from the configuration manager.
fn bar_bytes(vendor: u32, device: u32, subsys: u32) -> Option<u64> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
    let filter: Vec<u16> = "{4d36e968-e325-11ce-bfc1-08002be10318}".encode_utf16().chain([0]).collect();
    let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
    let mut len = 0u32;
    // SAFETY: sizes and lists into buffers of ours of the given lengths.
    let list = unsafe {
        if CM_Get_Device_ID_List_SizeW(&mut len, filter.as_ptr(), flags) != CR_SUCCESS || len == 0 {
            return None;
        }
        let mut list = vec![0u16; len as usize];
        if CM_Get_Device_ID_ListW(filter.as_ptr(), list.as_mut_ptr(), len, flags) != CR_SUCCESS {
            return None;
        }
        list
    };
    let all: Vec<&[u16]> = list.split(|&c| c == 0).filter(|s| !s.is_empty()).collect();
    // The subsystem first; then vendor and device alone.
    for subsys in [subsys, 0] {
        for id in &all {
            if !instance_matches(&String::from_utf16_lossy(id), vendor, device, subsys) {
                continue;
            }
            let name: Vec<u16> = id.iter().copied().chain([0]).collect();
            let mut node = 0u32;
            // SAFETY: a NUL-terminated instance ID.
            if unsafe { CM_Locate_DevNodeW(&mut node, name.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) } != CR_SUCCESS {
                continue;
            }
            if let Some(bytes) = largest(&memory_ranges(node)) {
                return Some(bytes);
            }
        }
    }
    None
}

/// The memory ranges allocated to device node `node`, `[base, end]`.
fn memory_ranges(node: u32) -> Vec<(u64, u64)> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
    let mut out = Vec::new();
    let mut conf = 0usize;
    // SAFETY: handles the configuration manager gives, each freed once; data
    // read into buffers of the size it says, a descriptor's header read from
    // one at least that long.
    unsafe {
        if CM_Get_First_Log_Conf(&mut conf, node, ALLOC_LOG_CONF) != CR_SUCCESS {
            return out;
        }
        for kind in [ResType_Mem, ResType_MemLarge] {
            // The first call takes the configuration, the next ones the
            // descriptor before.
            let mut prev = conf;
            loop {
                let (mut next, mut id) = (0usize, 0u32);
                if CM_Get_Next_Res_Des(&mut next, prev, kind, &mut id, 0) != CR_SUCCESS {
                    break;
                }
                if prev != conf {
                    CM_Free_Res_Des_Handle(prev);
                }
                prev = next;
                let mut size = 0u32;
                if CM_Get_Res_Des_Data_Size(&mut size, next, 0) != CR_SUCCESS || (size as usize) < size_of::<MEM_DES>() {
                    continue;
                }
                let mut data = vec![0u8; size as usize];
                if CM_Get_Res_Des_Data(next, data.as_mut_ptr().cast(), size, 0) != CR_SUCCESS {
                    continue;
                }
                // MEM_DES and MEM_LARGE_DES begin alike: count, type, base, end.
                let header: MEM_DES = data.as_ptr().cast::<MEM_DES>().read_unaligned();
                let (base, end) = (header.MD_Alloc_Base, header.MD_Alloc_End);
                out.push((base, end));
            }
            if prev != conf {
                CM_Free_Res_Des_Handle(prev);
            }
        }
        CM_Free_Log_Conf_Handle(conf);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    #[test]
    fn the_bar_is_the_largest_range() {
        // An RTX 3060 without Resizable BAR: registers, the VRAM window, more registers.
        let off = [(0xfb00_0000, 0xfbff_ffff), (0xd000_0000, 0xdfff_ffff), (0xe000_0000, 0xe1ff_ffff)];
        assert_eq!(largest(&off), Some(256 * MIB));
        // With it: the window above 4 GiB holds all 12 GB and is 16 GiB.
        let on = [(0xfb00_0000, 0xfbff_ffff), (0x40_0000_0000, 0x43_ffff_ffff)];
        assert_eq!(largest(&on), Some(16 * GIB));
        assert_eq!(largest(&[]), None);
        assert_eq!(largest(&[(5, 4)]), None);
    }

    /// What the start-up line says of this machine's cards (`--nocapture`
    /// prints it): no device is made, only DXGI and the configuration manager
    /// are asked.
    #[test]
    fn the_bar_of_this_machines_card() {
        // SAFETY: plain DXGI queries with owned results.
        let Ok(factory) = (unsafe { CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) }) else {
            return;
        };
        for i in 0.. {
            // SAFETY: as above.
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
                break;
            };
            // SAFETY: as above.
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let name = String::from_utf16_lossy(&desc.Description);
            let own = desc.DedicatedVideoMemory as u64;
            let bar = bar_bytes(desc.VendorId, desc.DeviceId, desc.SubSysId);
            eprintln!(
                "{}: BAR {:?} MiB, own memory {} MiB: {}",
                name.trim_end_matches('\0'),
                bar.map(|b| b >> 20),
                own >> 20,
                verdict(bar, Some(own))
            );
            // A card's VRAM window is never smaller than its registers' 16 MiB.
            assert!(bar.is_none_or(|b| b >= 16 * MIB));
        }
    }

    #[test]
    fn verdicts() {
        assert!(verdict(Some(256 * MIB), Some(12 * GIB)).starts_with("OFF"));
        assert!(verdict(Some(16 * GIB), Some(12 * GIB)).starts_with("ON"));
        assert!(verdict(Some(12 * GIB), Some(12 * GIB)).starts_with("ON"));
        assert!(verdict(Some(GIB), Some(12 * GIB)).starts_with("PARTIAL"));
        assert!(verdict(Some(GIB), None).starts_with("ON"));
        assert!(verdict(None, Some(12 * GIB)).starts_with("not known"));
    }

    #[test]
    fn instance_ids() {
        let id = r"PCI\VEN_10DE&DEV_2504&SUBSYS_397D1462&REV_A1\4&2B4F6E2A&0&0008";
        assert!(instance_matches(id, 0x10de, 0x2504, 0x397d_1462));
        assert!(instance_matches(id, 0x10de, 0x2504, 0));
        assert!(instance_matches(&id.to_lowercase(), 0x10de, 0x2504, 0x397d_1462));
        assert!(!instance_matches(id, 0x10de, 0x2504, 0x1111_2222));
        assert!(!instance_matches(id, 0x1002, 0x2504, 0));
        assert!(!instance_matches(id, 0x10de, 0x2503, 0));
        assert!(!instance_matches(r"ROOT\BasicDisplay\0000", 0x10de, 0x2504, 0));
    }

    #[test]
    fn refusals() {
        assert!(refusal(false, true, true, true, false).is_some());
        assert!(refusal(true, false, true, true, false).unwrap().contains("Resizable BAR is off"));
        assert!(refusal(true, true, true, false, false).is_some());
        assert!(refusal(true, true, true, true, true).is_some());
        assert_eq!(refusal(true, true, true, true, false), None);
        assert_eq!(refusal(true, true, false, false, false), None);
    }

    #[test]
    fn budget() {
        // RTX 3060 12 GB, BAR 16 GiB, budget about 11.2 GB: three quarters of the budget.
        let budget = 11_229 * MIB;
        assert_eq!(default_most(Some(16 * GIB), Some(budget)), budget / 4 * 3);
        // A BAR smaller than that: the BAR less 512 MiB.
        assert_eq!(default_most(Some(4 * GIB), Some(budget)), 3584 * MIB);
        assert_eq!(default_most(Some(256 * MIB), None), 0);
        assert_eq!(default_most(None, None), 2 * GIB);
    }

    #[test]
    fn what_sends_in_the_air_hold_goes_the_send_way() {
        let runs = [(0, 16), (64, 128), (4096, 8192), (9000, 9004)];
        assert_eq!(split_runs(&runs, &[]), (vec![], runs.to_vec()));
        let (send, direct) = split_runs(&runs, &[(100, 200), (8191, 8192)]);
        assert_eq!(send, vec![(100, 128), (8191, 8192)]);
        assert_eq!(direct, vec![(0, 16), (64, 100), (4096, 8191), (9000, 9004)]);
        // Touching is not holding.
        let (send, direct) = split_runs(&runs, &[(16, 64), (128, 4096)]);
        assert!(send.is_empty());
        assert_eq!(direct, runs.to_vec());
        // Overlapping sends, out of order, one inside another, one over all.
        let (send, direct) = split_runs(&[(0, 100)], &[(50, 60), (10, 20), (15, 30), (52, 55)]);
        assert_eq!(send, vec![(10, 30), (50, 60)]);
        assert_eq!(direct, vec![(0, 10), (30, 50), (60, 100)]);
        let (send, direct) = split_runs(&[(10, 20)], &[(0, 100)]);
        assert_eq!((send, direct), (vec![(10, 20)], vec![]));
    }

    /// Every byte of every run ends on exactly one side, on the send side
    /// exactly where a send holds it.
    #[test]
    fn the_split_keeps_every_byte_once() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for _ in 0..2000 {
            let mut runs = Vec::new();
            let mut at = next(8);
            for _ in 0..next(6) {
                let len = 1 + next(40);
                runs.push((at, at + len));
                at += len + next(8);
            }
            let busy: Vec<(usize, usize)> = (0..next(5)).map(|_| {
                let a = next(at + 10);
                (a, a + next(30))
            }).collect();
            let (send, direct) = split_runs(&runs, &busy);
            let held = |b: usize| busy.iter().any(|r| r.0 <= b && b < r.1);
            let count = |side: &[(usize, usize)], b: usize| side.iter().filter(|r| r.0 <= b && b < r.1).count();
            for b in 0..at + 64 {
                let in_run = runs.iter().any(|r| r.0 <= b && b < r.1);
                let (s, d) = (count(&send, b), count(&direct, b));
                if !in_run {
                    assert_eq!((s, d), (0, 0), "{runs:?} {busy:?} {b}");
                } else if held(b) {
                    assert_eq!((s, d), (1, 0), "{runs:?} {busy:?} {b}");
                } else {
                    assert_eq!((s, d), (0, 1), "{runs:?} {busy:?} {b}");
                }
            }
            assert!(send.iter().chain(&direct).all(|r| r.0 < r.1));
        }
    }
}
