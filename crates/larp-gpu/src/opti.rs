//! vodka-opti: this fork's measurement aids and switches (`LARP_OPTI_*`).
//!
//! `LARP_OPTI_THREADS=1`: with each frame line (the host's report, every
//! 5 s), one more line with where the process's CPU time went over the same
//! stretch: the whole process in logical processors, then its busiest
//! threads, each as `name=percent` of one logical processor (a thread near
//! 100% is the one the frame rate waits for). A thread with no name is
//! shown by id and start address.
//!
//! `LARP_OPTI_AB=<seconds>`: an A/B run inside one process. The phase
//! flips between `A` (this fork's switches as the environment sets them)
//! and `B` (the switches `LARP_OPTI_B` lists, comma-separated, turned on)
//! every `<seconds>`, from the first frame line with a world drawn. Each
//! flip is logged (`opti: phase ...`), so a reader can put every frame line
//! in its phase. Alternating within one run cancels what drifts over a run
//! (the laptop's heat and power limits, the scene, the streamed memory).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

fn env_on(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|v| !v.is_empty() && v != "0")
}

// ---------------------------------------------------------------------------
// Switches.

/// This fork's switches. Each is read with [`on`]; its environment
/// variable is `LARP_OPTI_<NAME>` (1 on, 0 or unset off).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Switch {
    /// Placeholder so the set is never empty; no code reads it.
    Noop = 0,
    /// The D3D runtime's background threads (the driver's idle-priority
    /// shader recompiles, "D3D Background Thread") kept on the last core
    /// (`LARP_OPTI_D3DBG_MASK`, default its two logical processors), away
    /// from the cores the title and the layer use.
    D3dbgPin = 1,
    /// The driver's background shader recompiles stopped through D3D12
    /// (`SetBackgroundProcessingMode(DISABLE_BACKGROUND_WORK)`; Windows
    /// honours it only in developer mode).
    BgOff = 2,
    /// The driver's background shader threads ("D3D Background Thread")
    /// run as EcoQoS (Windows power throttling) at idle priority: the
    /// recompiles still happen, on spare time, at the clocks Windows keeps
    /// for background work, so the power they took on a laptop whose CPU and
    /// GPU share one budget is left to the title and the card.
    D3dbgEco = 3,
}

/// Every switch with its name, for the environment and the log.
const SWITCHES: [(Switch, &str); 4] = [
    (Switch::Noop, "NOOP"),
    (Switch::D3dbgPin, "D3DBG_PIN"),
    (Switch::BgOff, "BG_OFF"),
    (Switch::D3dbgEco, "D3DBG_ECO"),
];

/// The switches' bits from the environment (phase A), and those of phase B.
static BASE: OnceLock<(u32, u32)> = OnceLock::new();
/// The bits in effect now.
static NOW: AtomicU32 = AtomicU32::new(u32::MAX);

fn base() -> (u32, u32) {
    *BASE.get_or_init(|| {
        let mut a = 0u32;
        for (s, name) in SWITCHES {
            if env_on(&format!("LARP_OPTI_{name}")) {
                a |= 1 << s as u32;
            }
        }
        let mut b = a;
        for word in std::env::var("LARP_OPTI_B").unwrap_or_default().split(',') {
            let word = word.trim();
            if let Some((s, _)) = SWITCHES.iter().find(|(_, n)| n.eq_ignore_ascii_case(word)) {
                b |= 1 << *s as u32;
            }
        }
        tracing::info!(
            "opti: switches from the environment: {}; phase B adds: {}",
            names(a),
            names(b & !a)
        );
        (a, b)
    })
}

fn names(bits: u32) -> String {
    let v: Vec<&str> = SWITCHES.iter().filter(|(s, _)| bits & (1 << *s as u32) != 0).map(|(_, n)| *n).collect();
    if v.is_empty() { "none".into() } else { v.join(",") }
}

/// Whether switch `s` is on now.
#[inline]
pub fn on(s: Switch) -> bool {
    let mut now = NOW.load(Relaxed);
    if now == u32::MAX {
        now = base().0;
        NOW.store(now, Relaxed);
    }
    now & (1 << s as u32) != 0
}

// ---------------------------------------------------------------------------
// The A/B schedule.

/// When the first world frame line came (ms since `T0`), 0 before.
static WORLD_AT_MS: AtomicU64 = AtomicU64::new(0);
static T0: OnceLock<Instant> = OnceLock::new();
static PHASE: AtomicU32 = AtomicU32::new(0);

fn ab_period_s() -> Option<u64> {
    static P: OnceLock<Option<u64>> = OnceLock::new();
    *P.get_or_init(|| std::env::var("LARP_OPTI_AB").ok().and_then(|v| v.trim().parse().ok()).filter(|&s| s > 0))
}

fn tick_ab(draws: f64) {
    let Some(period) = ab_period_s() else { return };
    let t0 = *T0.get_or_init(Instant::now);
    let now_ms = t0.elapsed().as_millis() as u64 + 1;
    if WORLD_AT_MS.load(Relaxed) == 0 {
        if draws < 1500.0 {
            return;
        }
        WORLD_AT_MS.store(now_ms, Relaxed);
        tracing::info!("opti: phase A (world drawn; A/B every {period} s)");
        return;
    }
    let phase = ((now_ms - WORLD_AT_MS.load(Relaxed)) / 1000 / period) as u32 & 1;
    if PHASE.swap(phase, Relaxed) != phase {
        let (a, b) = base();
        NOW.store(if phase == 1 { b } else { a }, Relaxed);
        tracing::info!("opti: phase {} (switches on: {})", if phase == 1 { "B" } else { "A" }, names(NOW.load(Relaxed)));
    }
}

// ---------------------------------------------------------------------------
// The thread report.

/// One thread in a snapshot: id, kernel + user time (100 ns), priority,
/// context switches, start address.
#[derive(Clone, Copy)]
struct Thread {
    tid: u32,
    time: u64,
    priority: i32,
    switches: u32,
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn snapshot() -> Vec<Thread> {
    use std::ffi::c_void;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(class: u32, info: *mut c_void, len: u32, ret_len: *mut u32) -> i32;
    }
    const SYSTEM_PROCESS_INFORMATION: u32 = 5;
    const MISMATCH: i32 = -1073741820; // 0xC0000004
    const HEADER: usize = 0x100;
    const THREAD: usize = 0x50;
    static BUF: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    let mut buf = BUF.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if buf.len() < 512 * 1024 {
        buf.resize(512 * 1024, 0);
    }
    let mut len = 0u32;
    for _ in 0..4 {
        // SAFETY: SystemProcessInformation into a buffer of the length given.
        let st = unsafe { NtQuerySystemInformation(SYSTEM_PROCESS_INFORMATION, buf.as_mut_ptr().cast(), buf.len() as u32, &mut len) };
        if st == MISMATCH {
            let n = (len as usize).max(buf.len() * 2).min(64 << 20);
            buf.resize(n, 0);
            continue;
        }
        if st < 0 {
            return Vec::new();
        }
        // SAFETY: plain query.
        let me = u64::from(unsafe { GetCurrentProcessId() });
        let mut at = &buf[..len as usize];
        while at.len() >= HEADER {
            let next = u32::from_le_bytes(at[..4].try_into().unwrap()) as usize;
            let end = if next == 0 { at.len() } else { next };
            if !(HEADER..=at.len()).contains(&end) {
                break;
            }
            let pid = u64::from_le_bytes(at[0x50..0x58].try_into().unwrap());
            if pid == me {
                let count = u32::from_le_bytes(at[4..8].try_into().unwrap()) as usize;
                return at[HEADER..end]
                    .chunks_exact(THREAD)
                    .take(count)
                    .filter_map(|t| {
                        let tid = u64::from_le_bytes(t[0x30..0x38].try_into().unwrap()) as u32;
                        let k = i64::from_le_bytes(t[..8].try_into().unwrap()).max(0) as u64;
                        let u = i64::from_le_bytes(t[8..16].try_into().unwrap()).max(0) as u64;
                        let priority = i32::from_le_bytes(t[0x38..0x3c].try_into().unwrap());
                        let switches = u32::from_le_bytes(t[0x40..0x44].try_into().unwrap());
                        (tid != 0).then_some(Thread { tid, time: k + u, priority, switches })
                    })
                    .collect();
            }
            at = &at[end..];
        }
        return Vec::new();
    }
    Vec::new()
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn snapshot() -> Vec<Thread> {
    Vec::new()
}

/// A thread's name (`SetThreadDescription`), else its start address.
#[cfg(windows)]
fn name_of(tid: u32) -> String {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::System::Threading::{GetThreadDescription, OpenThread, THREAD_QUERY_INFORMATION, THREAD_QUERY_LIMITED_INFORMATION};
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryInformationThread(thread: *mut c_void, class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
    }
    // SAFETY: a handle opened and closed here; the description is the
    // system's string, freed with `LocalFree`.
    unsafe {
        let mut handle = OpenThread(THREAD_QUERY_INFORMATION, 0, tid);
        if handle.is_null() {
            handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid);
        }
        if handle.is_null() {
            return format!("#{tid}");
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        let mut name = String::new();
        if GetThreadDescription(handle, &mut text) >= 0 && !text.is_null() {
            let mut n = 0;
            while *text.add(n) != 0 && n < 256 {
                n += 1;
            }
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text.cast());
        }
        if name.is_empty() {
            let mut start: usize = 0;
            // ThreadQuerySetWin32StartAddress (9).
            let st = NtQueryInformationThread(handle, 9, (&raw mut start).cast(), 8, std::ptr::null_mut());
            name = if st >= 0 { format!("#{tid}@{start:#x}") } else { format!("#{tid}") };
        }
        CloseHandle(handle);
        name.replace(' ', "_")
    }
}

#[cfg(not(windows))]
fn name_of(tid: u32) -> String {
    format!("#{tid}")
}

struct Last {
    at: Instant,
    times: HashMap<u32, (u64, u32)>,
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);
static NAMES: Mutex<Option<HashMap<u32, String>>> = Mutex::new(None);

fn threads_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_on("LARP_OPTI_THREADS"))
}

/// With `LARP_OPTI_STAGES=1`: the time of each place and stage of the
/// submit path (`submitzones::timing`) since the last line, in ms per
/// second of wall time (all threads together).
fn stages_report() {
    use crate::submitzones::timing;
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if !timing::on() {
        return;
    }
    let now = Instant::now();
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ns: Vec<u64> = timing::NS.iter().map(|n| n.swap(0, Relaxed)).collect();
    let Some(before) = last.replace(now) else { return };
    let secs = now.duration_since(before).as_secs_f64().max(1e-3);
    let mut text = String::new();
    for (name, ns) in timing::NAMES.iter().zip(ns) {
        let ms = ns as f64 / 1e6 / secs;
        if ms >= 0.5 {
            use std::fmt::Write;
            let _ = write!(text, " {name}={ms:.1}");
        }
    }
    tracing::info!("opti: stages over {secs:.1} s (ms per second, all threads):{text}");
}

/// The card's clock per frame (`host::card_clock_line`, every second): ms
/// with nothing of ours queued, of that while the submitting thread was
/// working, ms the submitting thread stood waiting for the card, ms both
/// queues had work, ms the graphics / compute queue stood at a wait for the
/// other; and the frame's ms. Summed until the next frame line.
static CARD: Mutex<([f64; 7], u32)> = Mutex::new(([0.0; 7], 0));

pub(crate) fn card_clock(v: [f64; 6], ms: f64) {
    let mut c = CARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for (i, x) in v.iter().enumerate() {
        c.0[i] += x;
    }
    c.0[6] += ms;
    c.1 += 1;
}

fn card_report() {
    let (sum, n) = std::mem::take(&mut *CARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    if n == 0 {
        return;
    }
    let a: Vec<f64> = sum.iter().map(|x| x / f64::from(n)).collect();
    let busy = if a[6] > 0.0 { (100.0 * (1.0 - a[0] / a[6])).clamp(0.0, 100.0) } else { 0.0 };
    tracing::info!(
        "opti: card per frame: {busy:.0}% busy; nothing of ours queued {:.1} ms (of it {:.1} ms while the submitting thread worked), \
         submitting thread waited for the card {:.1} ms, both queues busy {:.1} ms, graphics queue waited for compute {:.1} ms, \
         compute for graphics {:.1} ms; frame {:.1} ms",
        a[0], a[1], a[2], a[3], a[4], a[5], a[6]
    );
}

/// Called by the host with each frame line (`fps`, `draws` a frame).
pub(crate) fn on_report(_fps: f64, draws: f64) {
    tick_ab(draws);
    place_background_threads();
    eco_background_threads();
    background_mode();
    card_report();
    stages_report();
    if !threads_on() {
        return;
    }
    let now = Instant::now();
    let snap = snapshot();
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(before) = last.take() else {
        *last = Some(Last { at: now, times: snap.iter().map(|t| (t.tid, (t.time, t.switches))).collect() });
        return;
    };
    let wall = now.duration_since(before.at).as_secs_f64() * 1e7; // 100 ns units
    let mut used: Vec<(u32, f64, i32, f64)> = snap
        .iter()
        .map(|t| {
            let (t0, s0) = before.times.get(&t.tid).copied().unwrap_or((0, 0));
            let pct = t.time.saturating_sub(t0) as f64 * 100.0 / wall;
            let sw = f64::from(t.switches.wrapping_sub(s0)) * 1e7 / wall;
            (t.tid, pct, t.priority, sw)
        })
        .collect();
    used.sort_by(|a, b| b.1.total_cmp(&a.1));
    let total: f64 = used.iter().map(|u| u.1).sum::<f64>() / 100.0;
    let mut names = NAMES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let names = names.get_or_insert_with(HashMap::new);
    let mut text = String::new();
    for &(tid, pct, priority, sw) in used.iter().take(32).filter(|u| u.1 >= 1.5) {
        let name = names.entry(tid).or_insert_with(|| name_of(tid));
        use std::fmt::Write;
        let _ = write!(text, " {name}={pct:.0}%/p{priority}/{sw:.0}cs");
    }
    tracing::info!(
        "opti: threads: process {total:.2} logical processors over {:.1} s, {} threads; busiest (percent of one processor/priority/context switches a second):{text}",
        wall / 1e7,
        used.len()
    );
    *last = Some(Last { at: now, times: snap.iter().map(|t| (t.tid, (t.time, t.switches))).collect() });
}

// ---------------------------------------------------------------------------
// Where the D3D runtime's background threads run.

/// Threads pinned by [`place_background_threads`], and whether they are.
static PINNED: Mutex<Option<HashMap<u32, bool>>> = Mutex::new(None);

#[cfg(windows)]
fn masks() -> (usize, usize) {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: our own process and two out pointers.
    unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) };
    let all = if process == 0 { usize::MAX } else { process };
    let asked = std::env::var("LARP_OPTI_D3DBG_MASK")
        .ok()
        .and_then(|v| usize::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok())
        .filter(|&m| m != 0 && m & all == m);
    // Default: the two highest logical processors (one core with SMT).
    let last: usize = if all == 0 { 0 } else { (usize::BITS - 1 - all.leading_zeros()) as usize };
    let pin = asked.unwrap_or_else(|| {
        let mut m = 1usize << last;
        if last >= 1 && all & (1 << (last - 1)) != 0 {
            m |= 1 << (last - 1);
        }
        m
    });
    (all, pin)
}

/// With [`Switch::D3dbgPin`] on: every thread named "D3D Background
/// Thread" gets the pin mask; with it off, the ones pinned get the whole
/// process mask back. Called with each frame line (new threads are found
/// within 5 s).
#[cfg(windows)]
fn place_background_threads() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenThread, SetThreadAffinityMask, THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION};
    let want = on(Switch::D3dbgPin);
    let mut pinned = PINNED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let pinned = pinned.get_or_insert_with(HashMap::new);
    if !want && pinned.values().all(|&p| !p) {
        return;
    }
    let (all, pin) = masks();
    let mut names = NAMES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let names = names.get_or_insert_with(HashMap::new);
    let (mut set, mut back) = (0u32, 0u32);
    for t in snapshot() {
        let name = names.entry(t.tid).or_insert_with(|| name_of(t.tid));
        if !name.starts_with("D3D_Background_Thread") {
            continue;
        }
        let is = pinned.get(&t.tid).copied().unwrap_or(false);
        if is == want {
            continue;
        }
        // SAFETY: a handle of a thread of this process, opened and closed here.
        unsafe {
            let h = OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_INFORMATION, 0, t.tid);
            if h.is_null() {
                continue;
            }
            if SetThreadAffinityMask(h, if want { pin } else { all }) != 0 {
                pinned.insert(t.tid, want);
                if want { set += 1 } else { back += 1 }
            }
            CloseHandle(h);
        }
    }
    if set + back > 0 {
        tracing::info!("opti: D3D background threads: {set} kept on processors {pin:#x}, {back} given back all of {all:#x}");
    }
}

#[cfg(not(windows))]
fn place_background_threads() {}

/// Per D3D background thread: whether it was made EcoQoS ([`Switch::D3dbgEco`]).
#[cfg(windows)]
static ECO: Mutex<Option<HashMap<u32, (bool, i32)>>> = Mutex::new(None);

/// With [`Switch::D3dbgEco`]: the D3D background threads made EcoQoS and
/// idle priority (and given back, normal and unthrottled, when it goes off).
#[cfg(windows)]
fn eco_background_threads() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetThreadPriority, OpenThread, SetThreadInformation, SetThreadPriority, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_IDLE,
        THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION, ThreadPowerThrottling,
    };
    let want = on(Switch::D3dbgEco);
    let mut eco = ECO.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let eco = eco.get_or_insert_with(HashMap::new);
    if !want && eco.values().all(|&(e, _)| !e) {
        return;
    }
    let mut names = NAMES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let names = names.get_or_insert_with(HashMap::new);
    let (mut set, mut back) = (0u32, 0u32);
    for t in snapshot() {
        let name = names.entry(t.tid).or_insert_with(|| name_of(t.tid));
        if !name.starts_with("D3D_Background_Thread") {
            continue;
        }
        let (is, before) = eco.get(&t.tid).copied().unwrap_or((false, i32::MAX));
        if is == want {
            continue;
        }
        let state = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: if want { THREAD_POWER_THROTTLING_EXECUTION_SPEED } else { 0 },
        };
        // SAFETY: a handle of a thread of this process, opened and closed
        // here; the state lives for the call.
        unsafe {
            let h = OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_INFORMATION, 0, t.tid);
            if h.is_null() {
                continue;
            }
            let throttled = SetThreadInformation(
                h,
                ThreadPowerThrottling,
                (&raw const state).cast(),
                std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
            ) != 0;
            // The priority it had, kept to be given back.
            let before = if want { GetThreadPriority(h) } else { before };
            let prioritised = if want {
                SetThreadPriority(h, THREAD_PRIORITY_IDLE) != 0
            } else {
                // (0x7fffffff: GetThreadPriority's error return; left alone.)
                before != i32::MAX && before != 0x7fff_ffff && SetThreadPriority(h, before) != 0
            };
            if throttled || prioritised {
                eco.insert(t.tid, (want, before));
                if want { set += 1 } else { back += 1 }
            }
            CloseHandle(h);
        }
    }
    if set + back > 0 {
        tracing::info!("opti: D3D background threads: {set} made EcoQoS at idle priority, {back} given back");
    }
}

#[cfg(not(windows))]
fn eco_background_threads() {}

/// With [`Switch::BgOff`]: the device's background processing mode follows
/// the switch (set again only when the switch changes).
fn background_mode() {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED, D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK,
        D3D12_MEASUREMENTS_ACTION_KEEP_ALL, ID3D12Device6,
    };
    use windows::core::Interface;
    static SET: AtomicU32 = AtomicU32::new(u32::MAX);
    let want = u32::from(on(Switch::BgOff));
    let was = SET.load(Relaxed);
    if was == want || (was == u32::MAX && want == 0) {
        return;
    }
    SET.store(want, Relaxed);
    let Some(host) = crate::host::host() else { return };
    let Ok(device) = host.device.cast::<ID3D12Device6>() else {
        tracing::info!("opti: background processing: no ID3D12Device6");
        return;
    };
    let mode = if want == 1 { D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK } else { D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED };
    // SAFETY: a plain call on the device; no event, no out flag.
    let r = unsafe { device.SetBackgroundProcessingMode(mode, D3D12_MEASUREMENTS_ACTION_KEEP_ALL, None, None) };
    tracing::info!(disabled = want == 1, ok = r.is_ok(), "opti: background processing mode set ({r:?})");
}
