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
}

/// Every switch with its name, for the environment and the log.
const SWITCHES: [(Switch, &str); 1] = [(Switch::Noop, "NOOP")];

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

/// Called by the host with each frame line (`fps`, `draws` a frame).
pub(crate) fn on_report(_fps: f64, draws: f64) {
    tick_ab(draws);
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
    for &(tid, pct, priority, sw) in used.iter().take(16).filter(|u| u.1 >= 3.0) {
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
