//! What the app and the processes under it cost, in memory and CPU, for the
//! `resource-usage` host call (the task manager).
//!
//! Measuring takes a few milliseconds: the app's memory is split up by
//! walking its VM regions, and every process under it is asked for its
//! footprint. So a background thread measures about once a second while
//! someone keeps asking, and [`latest`] hands out the newest sample without
//! waiting (except the first time, or after a pause). It stops measuring a few
//! seconds after the last ask.
//!
//! Memory is the *physical footprint*, the figure Activity Monitor shows as
//! "Memory": dirty and compressed pages, plus the GPU memory the process owns.

use std::{
    sync::{Arc, Mutex, OnceLock, PoisonError},
    thread::Thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// One measurement of the app and everything under it.
#[derive(Clone, Debug, Default)]
pub struct Sample {
    /// When it was taken, in ms since the epoch.
    pub at_ms: u64,
    pub app: AppSample,
    /// The app's descendants, parents before their children.
    pub processes: Vec<ProcSample>,
}

/// The app process, with its footprint split up.
#[derive(Clone, Copy, Debug, Default)]
pub struct AppSample {
    pub footprint: u64,
    pub footprint_peak: u64,
    pub cpu_ns: u64,
    /// Window buffers (IOSurface), GPU command memory (IOAccelerator) and
    /// GPU memory the process owns but hasn't mapped (textures, buffers).
    pub graphics: u64,
    /// Dirty pages in malloc's regions: in use, or freed and kept.
    pub heap: u64,
    /// Bytes malloc has handed out and not had back.
    pub heap_in_use: u64,
}

/// A process under the app.
#[derive(Clone, Debug, Default)]
pub struct ProcSample {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub footprint: u64,
    pub cpu_ns: u64,
}

/// How often the sampler measures while it's being asked.
const INTERVAL: Duration = Duration::from_secs(1);
/// How long after the last ask it keeps measuring.
const LINGER: Duration = Duration::from_secs(5);
struct Shared {
    /// The newest sample, and when it was taken.
    latest: Option<(Arc<Sample>, Instant)>,
    asked: Option<Instant>,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared { latest: None, asked: None });
static SAMPLER: OnceLock<Option<Thread>> = OnceLock::new();

fn shared() -> std::sync::MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The newest sample; asking keeps the sampler going. The first ask (or the
/// first after a pause, when what was measured before is out of date)
/// measures right here, which takes a few milliseconds, and wakes the
/// sampler to carry on from there.
pub fn latest() -> Arc<Sample> {
    let (latest, was_idle) = {
        let mut shared = shared();
        let was_idle = shared.asked.is_none_or(|at| at.elapsed() >= LINGER);
        shared.asked = Some(Instant::now());
        (shared.latest.as_ref().map(|(s, _)| s.clone()), was_idle)
    };
    let latest = match latest {
        Some(latest) if !was_idle => latest,
        _ => {
            let fresh = Arc::new(sample());
            shared().latest = Some((fresh.clone(), Instant::now()));
            fresh
        }
    };
    let sampler = SAMPLER.get_or_init(|| {
        std::thread::Builder::new()
            .name("usage-sampler".into())
            .spawn(run_sampler)
            .inspect_err(|err| log!("[usage] can't start the sampler: {err}"))
            .ok()
            .map(|handle| handle.thread().clone())
    });
    if was_idle && let Some(thread) = sampler {
        thread.unpark();
    }
    latest
}

fn run_sampler() {
    loop {
        let (asked, taken) = {
            let shared = shared();
            (shared.asked, shared.latest.as_ref().map(|(_, at)| *at))
        };
        if asked.is_none_or(|at| at.elapsed() >= LINGER) {
            // Idle until `latest` unparks it.
            std::thread::park();
            continue;
        }
        // `latest` may have just measured: wait out the rest of the interval.
        let age = taken.map_or(INTERVAL, |at| at.elapsed());
        if age < INTERVAL {
            std::thread::park_timeout(INTERVAL - age);
            continue;
        }
        let sample = Arc::new(sample());
        shared().latest = Some((sample, Instant::now()));
        std::thread::park_timeout(INTERVAL);
    }
}

/// Whether `pid` is a process under this app (not the app itself).
pub fn is_descendant(pid: u32) -> bool {
    sys::is_descendant(pid)
}

/// Measure now (a few milliseconds). Missing figures are 0.
pub fn sample() -> Sample {
    let at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let pid = std::process::id();
    Sample { at_ms, app: sys::app_sample(pid), processes: sys::descendants(pid) }
}

/// What the system says: macOS's process and VM calls.
#[cfg(target_os = "macos")]
mod sys {
    use std::{collections::VecDeque, ffi::c_void, mem::MaybeUninit, sync::OnceLock};

    use super::{AppSample, ProcSample};

    /// The most descendants it lists (a runaway fork loop shouldn't make it work forever).
    const MAX_PROCESSES: usize = 2000;

    pub(super) fn app_sample(pid: u32) -> AppSample {
        let rusage = rusage(pid);
        let regions = regions();
        let vm = task_vm_info();
        // GPU memory the process owns: what's mapped (IOAccelerator regions) and
        // what isn't (textures, buffers), as the kernel tags it.
        let gpu = vm.map_or(0, |vm| {
            ledger(vm.ledger_tag_graphics_footprint, vm.ledger_tag_graphics_footprint_compressed)
        });
        // The window's frame buffers: IOSurfaces the process owns, which the
        // kernel counts as purgeable memory that's in use (as it does the odd
        // purgeable cache, which this takes in too). Not from the regions,
        // which also hold surfaces other processes own (WebKit's layers, which
        // its GPU process pays for) and surfaces the system may empty at will.
        let surfaces = vm.map_or(0, |vm| {
            ledger(vm.ledger_purgeable_nonvolatile, vm.ledger_purgeable_novolatile_compressed)
        });
        AppSample {
            footprint: rusage.map_or(0, |r| r.footprint),
            footprint_peak: rusage.map_or(0, |r| r.footprint_peak),
            cpu_ns: rusage.map_or(0, |r| r.cpu_ns),
            graphics: surfaces + gpu.max(regions.accelerator),
            heap: regions.heap,
            heap_in_use: heap_in_use(),
        }
    }

    /// A ledger's resident and compressed bytes.
    fn ledger(resident: i64, compressed: i64) -> u64 {
        u64::try_from(resident.saturating_add(compressed)).unwrap_or(0)
    }

    /// The app's descendants, breadth first, so each parent comes before its children.
    pub(super) fn descendants(root: u32) -> Vec<ProcSample> {
        let mut out = Vec::new();
        let mut queue = VecDeque::from([root]);
        while let Some(parent) = queue.pop_front() {
            for pid in child_pids(parent) {
                if out.len() >= MAX_PROCESSES {
                    return out;
                }
                // Gone since it was listed: leave it out.
                let Some(usage) = rusage(pid) else { continue };
                out.push(ProcSample {
                    pid,
                    ppid: parent,
                    name: name(pid),
                    footprint: usage.footprint,
                    cpu_ns: usage.cpu_ns,
                });
                queue.push_back(pid);
            }
        }
        out
    }

    /// Whether `pid` is a process under this app (not the app itself).
    pub(super) fn is_descendant(pid: u32) -> bool {
        let me = std::process::id();
        let mut current = pid;
        // A chain of parents is short; the bound guards against a pid reused mid-walk.
        for _ in 0..64 {
            match parent_pid(current) {
                Some(parent) if parent == me => return current != me,
                Some(parent) if parent > 1 && parent != current => current = parent,
                _ => return false,
            }
        }
        false
    }

    // ---- The system calls ----------------------------------------------------------------

    #[derive(Clone, Copy, Debug)]
    struct Rusage {
        footprint: u64,
        footprint_peak: u64,
        cpu_ns: u64,
    }

    fn rusage(pid: u32) -> Option<Rusage> {
        let pid = i32::try_from(pid).ok()?;
        let mut info = MaybeUninit::<libc::rusage_info_v4>::zeroed();
        // SAFETY: `info` is a `rusage_info_v4`, the size the V4 flavor writes;
        // the kernel fills it in or fails without touching it.
        let rc =
            unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast()) };
        if rc != 0 {
            return None;
        }
        // SAFETY: zeroed is a valid `rusage_info_v4` (plain integers), and the call succeeded.
        let info = unsafe { info.assume_init() };
        Some(Rusage {
            footprint: info.ri_phys_footprint,
            // The kernel updates its lifetime maximum lazily, so the current footprint
            // can be read above it for a moment while memory grows. The peak is never
            // below the present.
            footprint_peak: info.ri_lifetime_max_phys_footprint.max(info.ri_phys_footprint),
            cpu_ns: mach_ticks_to_ns(info.ri_user_time.saturating_add(info.ri_system_time)),
        })
    }

    /// `rusage_info` times are in Mach absolute time units, not nanoseconds (on
    /// Apple silicon a tick is 125/3 ns).
    pub(super) fn mach_ticks_to_ns(ticks: u64) -> u64 {
        static TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
        let &(numer, denom) = TIMEBASE.get_or_init(|| {
            let mut info = mach2::mach_time::mach_timebase_info { numer: 0, denom: 0 };
            // SAFETY: writes the two fields of `info`.
            let rc = unsafe { mach2::mach_time::mach_timebase_info(&mut info) };
            if rc == 0 && info.denom != 0 {
                (u64::from(info.numer), u64::from(info.denom))
            } else {
                (1, 1)
            }
        });
        u64::try_from(u128::from(ticks) * u128::from(numer) / u128::from(denom)).unwrap_or(u64::MAX)
    }

    fn child_pids(parent: u32) -> Vec<u32> {
        let Ok(parent) = i32::try_from(parent) else {
            return Vec::new();
        };
        // Children can appear between asking how many and listing them: leave room.
        let mut capacity = 64usize;
        loop {
            let mut pids = vec![0 as libc::pid_t; capacity];
            let bytes = i32::try_from(capacity * size_of::<libc::pid_t>()).unwrap_or(i32::MAX);
            // SAFETY: `pids` has room for `bytes` bytes of pids.
            let count = unsafe {
                libc::proc_listchildpids(parent, pids.as_mut_ptr().cast::<c_void>(), bytes)
            };
            let Ok(count) = usize::try_from(count) else {
                return Vec::new();
            };
            if count >= capacity && capacity < 1 << 16 {
                capacity *= 4;
                continue;
            }
            pids.truncate(count.min(capacity));
            return pids
                .into_iter()
                .filter_map(|pid| u32::try_from(pid).ok().filter(|&p| p > 0))
                .collect();
        }
    }

    fn parent_pid(pid: u32) -> Option<u32> {
        let pid = i32::try_from(pid).ok()?;
        let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let size = i32::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
        // SAFETY: `info` has room for a `proc_bsdinfo`, the size passed.
        let written = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size)
        };
        if written != size {
            return None;
        }
        // SAFETY: a zeroed `proc_bsdinfo` is valid (integers and byte arrays), and it was filled in.
        Some(unsafe { info.assume_init() }.pbi_ppid)
    }

    /// The process's name (its executable's, up to 32 bytes), else its path's last part.
    fn name(pid: u32) -> String {
        let Ok(pid) = i32::try_from(pid) else {
            return String::new();
        };
        let mut buf = [0u8; 256];
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        // SAFETY: `buf` has room for `len` bytes.
        let n = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), len) };
        if let Ok(n) = usize::try_from(n)
            && n > 0
        {
            return String::from_utf8_lossy(&buf[..n.min(buf.len())]).into_owned();
        }
        let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let len = u32::try_from(path.len()).unwrap_or(u32::MAX);
        // SAFETY: `path` has room for `len` bytes.
        let n = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), len) };
        let Ok(n) = usize::try_from(n) else {
            return String::new();
        };
        let path = String::from_utf8_lossy(&path[..n.min(path.len())]).into_owned();
        path.rsplit('/').next().unwrap_or_default().to_owned()
    }

    fn task_vm_info() -> Option<mach2::task_info::task_vm_info> {
        let mut info = mach2::task_info::task_vm_info::default();
        let mut count = mach2::message::mach_msg_type_number_t::try_from(
            size_of::<mach2::task_info::task_vm_info>() / size_of::<mach2::vm_types::natural_t>(),
        )
        .ok()?;
        // SAFETY: reads the process's own task port, set up before `main`.
        let task = unsafe { mach2::traps::mach_task_self() };
        // SAFETY: `info` has room for `count` naturals; the kernel writes at most
        // that many and says how many it wrote. Fields it didn't write stay 0.
        let rc = unsafe {
            mach2::task::task_info(
                task,
                mach2::task_info::TASK_VM_INFO,
                (&raw mut info).cast(),
                &mut count,
            )
        };
        (rc == mach2::kern_return::KERN_SUCCESS).then_some(info)
    }

    #[derive(Default)]
    struct Regions {
        /// IOAccelerator: GPU memory mapped into the process.
        accelerator: u64,
        heap: u64,
    }

    /// Dirty (and compressed) bytes in this process's IOAccelerator and malloc
    /// regions, less what's reusable. Submaps (the shared dyld cache) are skipped.
    fn regions() -> Regions {
        use mach2::{vm_region::vm_region_submap_info_64, vm_statistics as tag};
        let page = u64::try_from(page_size()).unwrap_or(16384);
        // SAFETY: reads the process's own task port, set up before `main`.
        let task = unsafe { mach2::traps::mach_task_self() };
        let mut out = Regions::default();
        let mut address: mach2::vm_types::mach_vm_address_t = 0;
        // A process has a few thousand top-level regions; the bound guards against a
        // walk that never ends.
        for _ in 0..1_000_000 {
            let mut size: mach2::vm_types::mach_vm_size_t = 0;
            let mut depth: mach2::vm_types::natural_t = 0;
            let mut info = vm_region_submap_info_64::default();
            let mut count = vm_region_submap_info_64::count();
            // SAFETY: `info` has room for `count` ints of `vm_region_submap_info_64`;
            // the kernel writes at most that many.
            let rc = unsafe {
                mach2::vm::mach_vm_region_recurse(
                    task,
                    &mut address,
                    &mut size,
                    &mut depth,
                    (&raw mut info).cast(),
                    &mut count,
                )
            };
            if rc != mach2::kern_return::KERN_SUCCESS || size == 0 {
                break;
            }
            if info.is_submap == 0 {
                // As `footprint` counts it: dirty pages, less those malloc marked
                // reusable (the system takes them back as it likes), plus compressed.
                let dirty =
                    u64::from(info.pages_dirtied).saturating_sub(u64::from(info.pages_reusable));
                let bytes = (dirty + u64::from(info.pages_swapped_out)) * page;
                match info.user_tag {
                    tag::VM_MEMORY_IOACCELERATOR => out.accelerator += bytes,
                    tag::VM_MEMORY_MALLOC..=tag::VM_MEMORY_MALLOC_LARGE_REUSED
                    | tag::VM_MEMORY_MALLOC_NANO
                    | tag::VM_MEMORY_MALLOC_MEDIUM => out.heap += bytes,
                    _ => {}
                }
            }
            let Some(next) = address.checked_add(size) else {
                break;
            };
            address = next;
        }
        out
    }

    fn page_size() -> usize {
        // SAFETY: plain sysconf query.
        usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(16384)
    }

    /// Bytes malloc has handed out across all its zones and not had back.
    fn heap_in_use() -> u64 {
        let mut stats = libc::malloc_statistics_t {
            blocks_in_use: 0,
            size_in_use: 0,
            max_size_in_use: 0,
            size_allocated: 0,
        };
        // SAFETY: a null zone means every zone; `stats` is written in full.
        unsafe { libc::malloc_zone_statistics(std::ptr::null_mut(), &mut stats) };
        stats.size_in_use as u64
    }
}

/// What the system says on Windows and Linux: the process list, then each
/// descendant's own figures. There's no split of the app's memory here, so
/// the graphics and heap figures stay 0.
#[cfg(any(target_os = "linux", windows))]
mod sys {
    use std::collections::{HashMap, VecDeque};

    use super::{AppSample, ProcSample};

    /// The most descendants it lists (a runaway fork loop shouldn't make it work forever).
    const MAX_PROCESSES: usize = 2000;

    /// A process as the system lists it.
    pub(super) struct Listed {
        pub(super) pid: u32,
        pub(super) ppid: u32,
        pub(super) name: String,
    }

    /// A process's own figures.
    #[derive(Clone, Copy, Debug, Default)]
    pub(super) struct Measured {
        /// When it started, in the system's own units: only compared.
        pub(super) start: u64,
        pub(super) footprint: u64,
        pub(super) footprint_peak: u64,
        pub(super) cpu_ns: u64,
    }

    pub(super) fn app_sample(pid: u32) -> AppSample {
        let measured = os::measure(pid).unwrap_or_default();
        AppSample {
            footprint: measured.footprint,
            footprint_peak: measured.footprint_peak,
            cpu_ns: measured.cpu_ns,
            ..AppSample::default()
        }
    }

    pub(super) fn descendants(root: u32) -> Vec<ProcSample> {
        let out = tree(root, os::list(), os::measure);
        // Linux cuts names short in its process list: look up the full ones.
        #[cfg(target_os = "linux")]
        let out = {
            let mut out = out;
            for p in &mut out {
                os::full_name(p);
            }
            out
        };
        out
    }

    /// Whether `pid` is a process under this app (not the app itself).
    pub(super) fn is_descendant(pid: u32) -> bool {
        descendants(std::process::id()).iter().any(|p| p.pid == pid)
    }

    /// `root`'s descendants in `listed`, breadth first, so each parent comes
    /// before its children.
    pub(super) fn tree(
        root: u32,
        listed: Vec<Listed>,
        mut measure: impl FnMut(u32) -> Option<Measured>,
    ) -> Vec<ProcSample> {
        let Some(root_start) = measure(root).map(|m| m.start) else {
            return Vec::new();
        };
        let mut children: HashMap<u32, Vec<Listed>> = HashMap::new();
        for p in listed.into_iter().filter(|p| p.pid != p.ppid) {
            children.entry(p.ppid).or_default().push(p);
        }
        let mut out = Vec::new();
        let mut queue = VecDeque::from([(root, root_start)]);
        while let Some((parent, parent_start)) = queue.pop_front() {
            // Taken out, so a pid seen twice can't loop.
            for child in children.remove(&parent).unwrap_or_default() {
                if out.len() >= MAX_PROCESSES {
                    return out;
                }
                // Gone since it was listed, or not ours to read: leave it out.
                let Some(m) = measure(child.pid) else { continue };
                // Started before its parent: Windows keeps a dead parent's pid in
                // its children's entries, and this pid has been reused since.
                if m.start < parent_start {
                    continue;
                }
                out.push(ProcSample {
                    pid: child.pid,
                    ppid: parent,
                    name: child.name,
                    footprint: m.footprint,
                    cpu_ns: m.cpu_ns,
                });
                queue.push_back((child.pid, m.start));
            }
        }
        out
    }

    /// Linux: `/proc`. Memory is anonymous resident pages plus swap, the
    /// nearest to the Mac's footprint; there's no peak of that.
    #[cfg(target_os = "linux")]
    pub(super) mod os {
        use std::sync::OnceLock;

        use super::{Listed, Measured};

        pub(super) fn list() -> Vec<Listed> {
            let Ok(dir) = std::fs::read_dir("/proc") else {
                return Vec::new();
            };
            dir.flatten()
                .filter_map(|entry| {
                    let pid = entry.file_name().to_str()?.parse().ok()?;
                    let stat = read(pid, "stat").and_then(|text| parse_stat(&text))?;
                    Some(Listed { pid, ppid: stat.ppid, name: stat.name })
                })
                .collect()
        }

        pub(super) fn measure(pid: u32) -> Option<Measured> {
            let stat = parse_stat(&read(pid, "stat")?)?;
            let status = read(pid, "status")?;
            Some(Measured {
                start: stat.start,
                footprint: status_bytes(&status, "RssAnon:")
                    .saturating_add(status_bytes(&status, "VmSwap:")),
                footprint_peak: 0,
                cpu_ns: stat.cpu_ticks.saturating_mul(1_000_000_000) / ticks_per_second(),
            })
        }

        /// `stat` cuts a name at 15 bytes: a cut one is completed from the
        /// executable's name, when that starts the same.
        pub(in super::super) fn full_name(p: &mut super::ProcSample) {
            if p.name.len() < 15 {
                return;
            }
            let Ok(exe) = std::fs::read_link(format!("/proc/{}/exe", p.pid)) else { return };
            if let Some(name) = exe.file_name().and_then(|n| n.to_str())
                && name.starts_with(p.name.as_str())
            {
                name.clone_into(&mut p.name);
            }
        }

        fn read(pid: u32, file: &str) -> Option<String> {
            std::fs::read_to_string(format!("/proc/{pid}/{file}")).ok()
        }

        #[derive(Debug, PartialEq)]
        pub(in super::super) struct Stat {
            pub(in super::super) name: String,
            pub(in super::super) ppid: u32,
            pub(in super::super) cpu_ticks: u64,
            pub(in super::super) start: u64,
        }

        /// `/proc/<pid>/stat`: "pid (name) state ppid …". The name may hold
        /// spaces and parentheses, so it ends at the last ')'.
        pub(in super::super) fn parse_stat(text: &str) -> Option<Stat> {
            let name = text.get(text.find('(')? + 1..text.rfind(')')?)?.to_owned();
            let fields: Vec<&str> = text.get(text.rfind(')')? + 1..)?.split_whitespace().collect();
            // `n` is the field's number in proc(5); these start at the third.
            let field = |n: usize| fields.get(n - 3)?.parse::<u64>().ok();
            Some(Stat {
                name,
                ppid: u32::try_from(field(4)?).ok()?,
                cpu_ticks: field(14)?.saturating_add(field(15)?),
                start: field(22)?,
            })
        }

        /// A "Key:   123 kB" line of `/proc/<pid>/status`, in bytes; 0 if missing.
        pub(in super::super) fn status_bytes(status: &str, key: &str) -> u64 {
            status
                .lines()
                .find_map(|line| {
                    line.strip_prefix(key)?.trim().strip_suffix("kB")?.trim().parse().ok()
                })
                .map_or(0, |kb: u64| kb.saturating_mul(1024))
        }

        fn ticks_per_second() -> u64 {
            static TICKS: OnceLock<u64> = OnceLock::new();
            *TICKS.get_or_init(|| {
                // SAFETY: a plain query with no pointers.
                let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
                u64::try_from(ticks).ok().filter(|&t| t > 0).unwrap_or(100)
            })
        }
    }

    /// Windows: a Toolhelp snapshot, then each process's own handle. Memory is
    /// its private bytes (commit charge), and the peak of that.
    #[cfg(windows)]
    mod os {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

        use windows_sys::Win32::{
            Foundation::{FILETIME, INVALID_HANDLE_VALUE, STILL_ACTIVE},
            System::{
                Diagnostics::ToolHelp::{
                    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                    TH32CS_SNAPPROCESS,
                },
                ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
                Threading::{
                    GetExitCodeProcess, GetProcessTimes, OpenProcess,
                    PROCESS_QUERY_LIMITED_INFORMATION,
                },
            },
        };

        use super::{Listed, Measured};

        pub(super) fn list() -> Vec<Listed> {
            // SAFETY: plain call; the handle is checked and owned right after.
            let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
            if snapshot == INVALID_HANDLE_VALUE {
                return Vec::new();
            }
            // SAFETY: just created, and ours alone.
            let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
            // SAFETY: a plain C struct, valid zeroed; its size is set before use.
            let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
            #[expect(clippy::cast_possible_truncation, reason = "a small struct's size")]
            {
                entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            }
            let mut out = Vec::new();
            // SAFETY: a valid snapshot and entry.
            let mut more =
                unsafe { Process32FirstW(snapshot.as_raw_handle(), &raw mut entry) } != 0;
            while more {
                let name = &entry.szExeFile;
                let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
                out.push(Listed {
                    pid: entry.th32ProcessID,
                    ppid: entry.th32ParentProcessID,
                    name: String::from_utf16_lossy(&name[..len]),
                });
                // SAFETY: as above.
                more = unsafe { Process32NextW(snapshot.as_raw_handle(), &raw mut entry) } != 0;
            }
            out
        }

        pub(super) fn measure(pid: u32) -> Option<Measured> {
            // SAFETY: plain call; the handle is checked and owned right after.
            let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if process.is_null() {
                // Gone, or access denied.
                return None;
            }
            // SAFETY: just opened, and ours alone.
            let process = unsafe { OwnedHandle::from_raw_handle(process) };
            let handle = process.as_raw_handle();
            let mut code = 0u32;
            // SAFETY: a valid process handle and out-pointer.
            let ok = unsafe { GetExitCodeProcess(handle, &raw mut code) };
            if ok == 0 || i64::from(code) != i64::from(STILL_ACTIVE) {
                // Exited, though someone still holds its handle.
                return None;
            }
            let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
            // SAFETY: a valid process handle and four out-pointers.
            let ok = unsafe {
                GetProcessTimes(
                    handle,
                    &raw mut created,
                    &raw mut exited,
                    &raw mut kernel,
                    &raw mut user,
                )
            };
            if ok == 0 {
                return None;
            }
            // SAFETY: a plain C struct, valid zeroed; its size is passed.
            let mut memory: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
            #[expect(clippy::cast_possible_truncation, reason = "a small struct's size")]
            let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            // SAFETY: a valid process handle; `memory` has room for `size` bytes.
            // On failure it stays zeroed: memory unknown, times still good.
            unsafe { K32GetProcessMemoryInfo(handle, (&raw mut memory).cast(), size) };
            let bytes = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
            Some(Measured {
                start: ticks(created),
                footprint: bytes(memory.PrivateUsage),
                footprint_peak: bytes(memory.PeakPagefileUsage.max(memory.PrivateUsage)),
                // FILETIME counts 100 ns.
                cpu_ns: ticks(kernel).saturating_add(ticks(user)).saturating_mul(100),
            })
        }

        fn ticks(time: FILETIME) -> u64 {
            u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
        }
    }
}

/// Elsewhere there's nothing to measure.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod sys {
    use super::{AppSample, ProcSample};

    pub(super) fn app_sample(_pid: u32) -> AppSample {
        AppSample::default()
    }
    pub(super) fn descendants(_root: u32) -> Vec<ProcSample> {
        Vec::new()
    }
    pub(super) fn is_descendant(_pid: u32) -> bool {
        false
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::{sys::mach_ticks_to_ns, *};

    #[test]
    fn the_app_measures_itself() {
        let sample = sample();
        let app = sample.app;
        assert!(app.footprint > 1 << 20, "footprint {}", app.footprint);
        assert!(app.footprint_peak >= app.footprint, "peak {}", app.footprint_peak);
        assert!(app.heap > 0 && app.heap_in_use > 0);
        assert!(app.cpu_ns > 0);
    }

    #[test]
    fn children_are_listed_with_their_parent() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("spawn sleep");
        let pid = child.id();
        let sample = sample();
        let found = sample.processes.iter().find(|p| p.pid == pid).cloned();
        assert!(is_descendant(pid));
        assert!(!is_descendant(std::process::id()));
        assert!(!is_descendant(1));
        child.kill().ok();
        child.wait().ok();
        let found = found.expect("the child is listed");
        assert_eq!(found.ppid, std::process::id());
        assert_eq!(found.name, "sleep");
        assert!(found.footprint > 0);
    }

    #[test]
    fn mach_ticks_convert_to_nanoseconds() {
        // A second of ticks is a second, whatever the timebase.
        let mut info = mach2::mach_time::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: writes the two fields.
        unsafe { mach2::mach_time::mach_timebase_info(&mut info) };
        let ticks_per_second = 1_000_000_000 * u64::from(info.denom) / u64::from(info.numer);
        let ns = mach_ticks_to_ns(ticks_per_second);
        assert!(ns.abs_diff(1_000_000_000) < 1_000, "{ns}");
    }
}

#[cfg(all(test, any(target_os = "linux", windows)))]
mod tests {
    use super::{
        sys::{Listed, Measured, tree},
        *,
    };

    fn listed(pid: u32, parent: u32) -> Listed {
        Listed { pid, ppid: parent, name: format!("p{pid}") }
    }

    #[test]
    fn the_tree_skips_reused_pids_gone_processes_and_loops() {
        // 1 is the app; 2 and 3 its children; 4 is 2's child; 5 started before
        // the app, so its parent pid 1 is a dead process's, reused; 6 is gone
        // by the time it's measured; 7 and 8 name each other.
        let all = [1, 2, 3, 4, 5, 6, 7, 8].map(|pid| match pid {
            1 => listed(1, 0),
            2 | 3 | 5 | 6 => listed(pid, 1),
            4 => listed(4, 2),
            7 => listed(7, 8),
            _ => listed(8, 7),
        });
        let measure = |pid: u32| match pid {
            6 => None,
            5 => Some(Measured { start: 5, ..Measured::default() }),
            _ => Some(Measured { start: 10 + u64::from(pid), cpu_ns: 1, ..Measured::default() }),
        };
        let out = tree(1, all.into(), measure);
        let got: Vec<(u32, u32)> = out.iter().map(|p| (p.pid, p.ppid)).collect();
        assert_eq!(got, [(2, 1), (3, 1), (4, 2)]);
        assert_eq!(out[2].name, "p4");
        // A root that can't be measured has no tree.
        assert!(tree(1, vec![listed(2, 1)], |_| None).is_empty());
    }

    #[test]
    fn the_app_measures_itself() {
        // Linux counts CPU time in ticks (10 ms): work until one is counted.
        let started = Instant::now();
        let mut app = sample().app;
        while app.cpu_ns == 0 && started.elapsed() < Duration::from_secs(2) {
            app = sample().app;
        }
        // A test binary's own memory is small (a few hundred KB on Linux).
        assert!(app.footprint > 0, "footprint {}", app.footprint);
        assert!(app.cpu_ns > 0);
        assert_eq!((app.graphics, app.heap, app.heap_in_use), (0, 0, 0));
    }

    #[test]
    fn children_are_listed_with_their_parent() {
        #[cfg(windows)]
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn ping");
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("spawn sleep");
        let pid = child.id();
        let sample = sample();
        let found = sample.processes.iter().find(|p| p.pid == pid).cloned();
        assert!(is_descendant(pid));
        assert!(!is_descendant(std::process::id()));
        assert!(!is_descendant(1));
        child.kill().ok();
        child.wait().ok();
        let found = found.expect("the child is listed");
        assert_eq!(found.ppid, std::process::id());
        let expected = if cfg!(windows) { "ping" } else { "sleep" };
        assert!(found.name.to_ascii_lowercase().starts_with(expected), "{}", found.name);
        assert!(found.footprint > 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_long_name_is_listed_in_full() {
        let dir = std::env::temp_dir().join(format!("hal-usage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let exe = dir.join("a-sleeper-with-a-long-name");
        std::fs::copy("/bin/sleep", &exe).expect("copy sleep");
        // Another test forking while the copy was open for writing leaves the
        // child holding it open until it execs: running it fails with "text
        // file busy" until then. Try again for a while.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut child = loop {
            match std::process::Command::new(&exe).arg("30").spawn() {
                Err(err)
                    if err.kind() == std::io::ErrorKind::ExecutableFileBusy
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                spawned => break spawned.expect("spawn"),
            }
        };
        let found = sample().processes.into_iter().find(|p| p.pid == child.id());
        child.kill().ok();
        child.wait().ok();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(found.expect("listed").name, "a-sleeper-with-a-long-name");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_files_parse() {
        use super::sys::os::{parse_stat, status_bytes};
        let stat = "42 (a (b) c) S 7 42 42 0 -1 4194560 100 0 0 0 30 12 0 0 20 0 1 0 9876 100 50";
        let stat = parse_stat(stat).expect("parses");
        assert_eq!(
            (stat.name.as_str(), stat.ppid, stat.cpu_ticks, stat.start),
            ("a (b) c", 7, 42, 9876)
        );
        assert!(parse_stat("42 (cut").is_none());
        let status = "Name:\tx\nRssAnon:\t    1200 kB\nVmSwap:\t       0 kB\n";
        assert_eq!(status_bytes(status, "RssAnon:"), 1200 * 1024);
        assert_eq!(status_bytes(status, "VmPeak:"), 0);
    }
}
