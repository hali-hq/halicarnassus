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

static SHARED: Mutex<Shared> = Mutex::new(Shared {
    latest: None,
    asked: None,
});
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
            .inspect_err(|err| eprintln!("[usage] can't start the sampler: {err}"))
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
    Sample {
        at_ms,
        app: sys::app_sample(pid),
        processes: sys::descendants(pid),
    }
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
            ledger(
                vm.ledger_tag_graphics_footprint,
                vm.ledger_tag_graphics_footprint_compressed,
            )
        });
        // The window's frame buffers: IOSurfaces the process owns, which the
        // kernel counts as purgeable memory that's in use (as it does the odd
        // purgeable cache, which this takes in too). Not from the regions,
        // which also hold surfaces other processes own (WebKit's layers, which
        // its GPU process pays for) and surfaces the system may empty at will.
        let surfaces = vm.map_or(0, |vm| {
            ledger(
                vm.ledger_purgeable_nonvolatile,
                vm.ledger_purgeable_novolatile_compressed,
            )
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
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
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

/// Elsewhere there's nothing to measure (yet).
#[cfg(not(target_os = "macos"))]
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
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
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
