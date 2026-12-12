//! vodka-opti: a sampling profiler that needs no profiler client,
//! `LARP_OPTI_SAMPLE=<seconds>` (one report every that many seconds).
//!
//! A thread of ours wakes about 100 times a second, looks at which of the
//! process's threads ran since its last look, and for each of those reads
//! where it is now (its instruction pointer): suspended only while its
//! context is read, nothing allocated or locked meanwhile. Each report
//! says where the samples fell: by thread (numbered threads together), by
//! module, and the busiest functions (the layer's own by name from its PDB,
//! the title's as `title+<rva>`, other modules as `module+<rva>` or by
//! their nearest export). Samples count CPU time, not waits.
//!
//! It costs a few percent of one processor while on: for finding where the
//! time goes, not for measuring.

use std::collections::HashMap;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, LocalFree};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext, SYMBOL_INFOW, SYMOPT_DEFERRED_LOADS, SYMOPT_UNDNAME,
    SymFromAddrW, SymInitializeW, SymSetOptions,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, GetThreadTimes, OpenThread,
    ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

struct Watched {
    handle: HANDLE,
    time: u64,
    group: String,
}

fn ticks(f: FILETIME) -> u64 {
    (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)
}

/// Kernel + user time of a thread (100 ns units).
fn cpu_time(handle: HANDLE) -> u64 {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut c, mut e, mut k, mut u) = (zero, zero, zero, zero);
    // SAFETY: an open thread handle and four out pointers.
    if unsafe { GetThreadTimes(handle, &mut c, &mut e, &mut k, &mut u) } == 0 {
        return 0;
    }
    ticks(k) + ticks(u)
}

fn name_of(handle: HANDLE) -> String {
    let mut name = std::ptr::null_mut();
    // SAFETY: the system allocates the string; we free it with LocalFree.
    unsafe {
        if GetThreadDescription(handle, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count().min(256);
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast::<c_void>());
        text
    }
}

/// Threads with a number at the end are counted together
/// (`larp-list-3` as `larp-list-N`); unnamed ones as `unnamed`.
fn group_of(name: &str) -> String {
    if name.is_empty() {
        return "unnamed".into();
    }
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit());
    if trimmed.len() < name.len() && (trimmed.ends_with('-') || trimmed.ends_with('_') || trimmed.ends_with(' ')) {
        format!("{trimmed}N")
    } else {
        name.replace(' ', "_")
    }
}

/// The process's threads but this one.
fn thread_ids() -> Vec<u32> {
    // SAFETY: plain queries and a snapshot of this process's threads.
    let (me, process, snapshot) =
        unsafe { (GetCurrentThreadId(), GetCurrentProcessId(), CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)) };
    let mut ids = Vec::new();
    if snapshot.is_null() || snapshot as isize == -1 {
        return ids;
    }
    // SAFETY: zeroed is a valid THREADENTRY32; its size is set before use.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: `snapshot` is open; `entry` is sized.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: we opened it.
    unsafe { CloseHandle(snapshot) };
    ids
}

/// The instruction pointer of a thread that is not this one, read while
/// it is suspended (nothing is allocated or locked meanwhile).
fn rip_of(handle: HANDLE) -> Option<u64> {
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
    // SAFETY: suspends, reads and resumes another thread of this process.
    unsafe {
        if SuspendThread(handle) == u32::MAX {
            return None;
        }
        let ok = GetThreadContext(handle, &mut context.0) != 0;
        ResumeThread(handle);
        ok.then_some(context.0.Rip)
    }
}

/// Names addresses: the title's image by rva, the rest through DbgHelp.
struct Namer {
    title: (usize, usize),
    ready: bool,
    known: HashMap<u64, String>,
}

impl Namer {
    fn name(&mut self, address: u64) -> String {
        if let Some(n) = self.known.get(&address) {
            return n.clone();
        }
        let a = address as usize;
        let name = if a >= self.title.0 && a < self.title.0 + self.title.1 {
            // Functions of the title are unknown: blocks of 256 bytes.
            format!("title+{:x}", (a - self.title.0) & !0xff)
        } else {
            self.symbol(address).unwrap_or_else(|| crate::crash::locate(a))
        };
        self.known.insert(address, name.clone());
        name
    }

    fn symbol(&mut self, address: u64) -> Option<String> {
        // SAFETY: DbgHelp for this process, once; it is used by this thread alone.
        unsafe {
            if !self.ready {
                SymSetOptions(SYMOPT_DEFERRED_LOADS | SYMOPT_UNDNAME);
                if SymInitializeW(GetCurrentProcess(), std::ptr::null(), 1) == 0 {
                    return None;
                }
                self.ready = true;
            }
            const MAX: usize = 255;
            #[repr(C, align(8))]
            struct Buf([u8; size_of::<SYMBOL_INFOW>() + MAX * 2]);
            let mut buf = Buf([0; size_of::<SYMBOL_INFOW>() + MAX * 2]);
            let info = buf.0.as_mut_ptr().cast::<SYMBOL_INFOW>();
            (*info).SizeOfStruct = size_of::<SYMBOL_INFOW>() as u32;
            (*info).MaxNameLen = MAX as u32;
            let mut displacement = 0u64;
            if SymFromAddrW(GetCurrentProcess(), address, &mut displacement, info) == 0 {
                return None;
            }
            let len = ((*info).NameLen as usize).min(MAX);
            let name = String::from_utf16_lossy(std::slice::from_raw_parts((*info).Name.as_ptr(), len));
            let module = crate::crash::locate(address as usize);
            let module = module.split('+').next().unwrap_or("").to_string();
            Some(format!("{module}!{name}"))
        }
    }
}

/// Starts the sampler if `LARP_OPTI_SAMPLE` asks for it. `base`: where
/// the title's main image is mapped.
pub fn start(base: usize) {
    let Some(every) = std::env::var("LARP_OPTI_SAMPLE").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&s| s > 0)
    else {
        return;
    };
    // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, and the
    // 64-bit optional header's `SizeOfImage` at NT headers + 0x50.
    let size = unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    };
    let title = (base, size);
    let spawned = std::thread::Builder::new().name("opti-sampler".into()).spawn(move || run(title, Duration::from_secs(every)));
    match spawned {
        Ok(_) => tracing::info!(every_s = every, "opti: sampler on (LARP_OPTI_SAMPLE)"),
        Err(e) => tracing::warn!(%e, "opti: no sampler thread"),
    }
}

fn run(title: (usize, usize), every: Duration) {
    let mut watched: HashMap<u32, Watched> = HashMap::new();
    let mut samples: HashMap<(String, u64), u32> = HashMap::new();
    let mut namer = Namer { title, ready: false, known: HashMap::new() };
    let mut listed = Instant::now() - Duration::from_secs(10);
    let mut reported = Instant::now();
    let mut total = 0u64;
    loop {
        if listed.elapsed() >= Duration::from_secs(2) {
            listed = Instant::now();
            let ids = thread_ids();
            watched.retain(|id, w| {
                let keep = ids.contains(id);
                if !keep {
                    // SAFETY: we opened it.
                    unsafe { CloseHandle(w.handle) };
                }
                keep
            });
            for id in ids {
                if let Some(w) = watched.get_mut(&id) {
                    if w.group == "unnamed" {
                        let n = name_of(w.handle);
                        if !n.is_empty() {
                            w.group = group_of(&n);
                        }
                    }
                    continue;
                }
                // SAFETY: opens a thread of our own process.
                let handle = unsafe {
                    OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION, 0, id)
                };
                if handle.is_null() {
                    continue;
                }
                let group = group_of(&name_of(handle));
                watched.insert(id, Watched { handle, time: cpu_time(handle), group });
            }
        }
        for w in watched.values_mut() {
            let now = cpu_time(w.handle);
            if now == w.time {
                continue;
            }
            w.time = now;
            if let Some(rip) = rip_of(w.handle) {
                *samples.entry((w.group.clone(), rip)).or_insert(0) += 1;
                total += 1;
            }
        }
        if reported.elapsed() >= every && total > 0 {
            report(&mut samples, &mut namer, total, reported.elapsed());
            total = 0;
            reported = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn top(map: HashMap<String, u32>, n: usize, total: f64) -> String {
    let mut v: Vec<(String, u32)> = map.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v.into_iter()
        .take(n)
        .map(|(k, c)| format!("{k}={:.1}%", f64::from(c) * 100.0 / total))
        .collect::<Vec<_>>()
        .join(" ")
}

fn report(samples: &mut HashMap<(String, u64), u32>, namer: &mut Namer, total: u64, over: Duration) {
    let taken = std::mem::take(samples);
    let total_f = total as f64;
    let mut by_group: HashMap<String, u32> = HashMap::new();
    let mut by_module: HashMap<String, u32> = HashMap::new();
    let mut by_function: HashMap<String, u32> = HashMap::new();
    let mut by_group_function: HashMap<String, HashMap<String, u32>> = HashMap::new();
    for ((group, rip), count) in taken {
        let name = namer.name(rip);
        let module = name.split(['+', '!']).next().unwrap_or("?").to_string();
        *by_group.entry(group.clone()).or_insert(0) += count;
        *by_module.entry(module).or_insert(0) += count;
        *by_function.entry(name.clone()).or_insert(0) += count;
        *by_group_function.entry(group).or_default().entry(name).or_insert(0) += count;
    }
    tracing::info!(
        "opti: sample: {total} samples over {:.0} s; by thread: {}",
        over.as_secs_f64(),
        top(by_group.clone(), 24, total_f)
    );
    tracing::info!("opti: sample: by module: {}", top(by_module, 16, total_f));
    tracing::info!("opti: sample: functions: {}", top(by_function, 40, total_f));
    let mut groups: Vec<(String, u32)> = by_group.into_iter().collect();
    groups.sort_by(|a, b| b.1.cmp(&a.1));
    for (group, _) in groups.into_iter().take(8) {
        if let Some(f) = by_group_function.remove(&group) {
            tracing::info!("opti: sample: in {group}: {}", top(f, 14, total_f));
        }
    }
}
