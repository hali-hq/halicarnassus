//! What processes need from the OS: the descriptor types and signal numbers
//! they're tracked with, signalling and waiting. Unix has them in `std` and
//! `libc`. On Windows descriptors are handles, numbered the same way so the
//! code that keeps and hands them over compiles, and each process started
//! runs in a Job Object of its own, which a "signal" ends as a whole.

#[cfg(unix)]
pub use libc::{SIGHUP, SIGINT, SIGKILL, SIGTERM};
#[cfg(unix)]
pub use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
#[cfg(windows)]
pub use windows::*;

/// Send `signal` to process `pid`, or to its whole group.
#[cfg(unix)]
pub fn kill(pid: i32, signal: i32, group: bool) -> std::io::Result<()> {
    let rc = if group {
        // SAFETY: plain syscall, no memory involved.
        unsafe { libc::killpg(pid, signal) }
    } else {
        // SAFETY: as above.
        unsafe { libc::kill(pid, signal) }
    };
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// Wait for child `pid` to exit and reap it: its exit code, `None` if a
/// signal ended it or it isn't ours to wait for.
#[cfg(unix)]
pub fn wait(pid: i32) -> Option<i32> {
    let mut status = 0;
    loop {
        // SAFETY: plain syscall; `status` is a valid out-pointer.
        if unsafe { libc::waitpid(pid, &mut status, 0) } != -1 {
            return libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status));
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return None;
        }
    }
}

/// Reap child `pid` if it has exited, without blocking: `Some(true)` if it
/// had, `Some(false)` if it's still running, `None` if it isn't our child.
#[cfg(unix)]
pub fn try_wait(pid: i32) -> Option<bool> {
    let mut status = 0;
    // SAFETY: plain syscall; `status` is a valid out-pointer.
    match unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } {
        0 => Some(false),
        -1 => None,
        _ => Some(true),
    }
}

#[cfg(windows)]
mod windows {
    use std::{
        collections::HashMap,
        ffi::OsStr,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
        path::{Path, PathBuf},
        sync::{Mutex, OnceLock, PoisonError},
    };

    use windows_sys::Win32::{
        Foundation::{HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
                QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
            },
            Threading::{
                GetExitCodeProcess, INFINITE, OpenProcess, OpenThread,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, ResumeThread,
                THREAD_SUSPEND_RESUME, TerminateProcess, WaitForSingleObject,
            },
        },
    };

    pub use std::os::windows::io::OwnedHandle as OwnedFd;

    pub fn unsupported() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::Unsupported, "not supported on Windows yet")
    }

    /// The flags a process is created with: suspended until it's in its
    /// job (see [`track`]), and without a console window of its own.
    pub const CREATION_FLAGS: u32 = windows_sys::Win32::System::Threading::CREATE_SUSPENDED
        | windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    /// A process we started: its handle, which keeps its pid from being
    /// reused, and the job it and everything it starts run in. Closing the
    /// job (once it's reaped, or when the app dies) ends whatever is left.
    struct Tracked {
        process: OwnedHandle,
        job: OwnedHandle,
        /// A terminal's pseudoconsole, closed once the process is reaped: its
        /// reader then sees the output end.
        console: Option<super::super::conpty::Console>,
    }

    static TRACKED: Mutex<Option<HashMap<i32, Tracked>>> = Mutex::new(None);

    fn with_tracked<R>(f: impl FnOnce(&mut HashMap<i32, Tracked>) -> R) -> R {
        f(TRACKED.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default())
    }

    /// A copy of `pid`'s process (or job) handle, to wait on without holding the table.
    fn handle(pid: i32, job: bool) -> Option<OwnedHandle> {
        with_tracked(|t| {
            let tracked = t.get(&pid)?;
            (if job { &tracked.job } else { &tracked.process }).try_clone().ok()
        })
    }

    fn check(ok: windows_sys::core::BOOL) -> std::io::Result<()> {
        if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
    }

    /// Put `process` (`pid`), created suspended, in a job of its own that
    /// ends with its last handle, then let it run: its main `thread`, or
    /// every thread it has. It's tracked by pid from here on, so `kill`,
    /// `wait` and `try_wait` reach it.
    pub fn track(
        process: OwnedHandle,
        pid: u32,
        thread: Option<OwnedHandle>,
        console: Option<super::super::conpty::Console>,
    ) -> std::io::Result<()> {
        // SAFETY: no attributes and no name; the handle is checked and owned right after.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: just created, and ours alone.
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        // SAFETY: a plain C struct, valid zeroed.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        #[expect(clippy::cast_possible_truncation, reason = "a small struct's size")]
        let size = size_of_val(&limits) as u32;
        // SAFETY: a valid job handle and a struct of the class and size given.
        check(unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size,
            )
        })?;
        // SAFETY: valid job and process handles.
        check(unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) })?;
        // On failure the job's handle closes here, which ends the process.
        match thread {
            Some(thread) => {
                // SAFETY: a valid thread handle.
                let resumed = unsafe { ResumeThread(thread.as_raw_handle()) } != u32::MAX;
                check(i32::from(resumed))?;
            }
            None => resume(pid)?,
        }
        #[expect(clippy::cast_possible_wrap, reason = "process ids fit in 31 bits")]
        with_tracked(|t| t.insert(pid as i32, Tracked { process, job, console }));
        Ok(())
    }

    /// Resize process `pid`'s pseudoconsole, if it has one.
    pub fn resize_console(pid: i32, rows: u16, cols: u16) {
        with_tracked(|t| {
            if let Some(console) = t.get_mut(&pid).and_then(|t| t.console.as_mut()) {
                console.resize(rows, cols);
            }
        });
    }

    /// Close process `pid`'s pseudoconsole, if it has one: it has exited,
    /// and nothing else is left to write to it. Its reader then sees the
    /// output end. Closed outside the table's lock, as it waits for the
    /// last output to be read.
    pub fn close_console(pid: i32) {
        let console = with_tracked(|t| t.get_mut(&pid).and_then(|t| t.console.take()));
        drop(console);
    }

    /// Resume the threads of process `pid`, started suspended: just its main one.
    fn resume(pid: u32) -> std::io::Result<()> {
        // SAFETY: plain call; the handle is checked and owned right after.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: just created, and ours alone.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        // SAFETY: a plain C struct, valid zeroed; its size is set before use.
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        #[expect(clippy::cast_possible_truncation, reason = "a small struct's size")]
        {
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
        }
        let mut resumed = false;
        // SAFETY: a valid snapshot and entry.
        let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &raw mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: plain call; the handle is checked and owned right after.
                let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if !thread.is_null() {
                    // SAFETY: just opened, and ours alone.
                    let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
                    // SAFETY: a valid thread handle.
                    resumed |= unsafe { ResumeThread(thread.as_raw_handle()) } != u32::MAX;
                }
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(snapshot.as_raw_handle(), &raw mut entry) } != 0;
        }
        if resumed { Ok(()) } else { Err(std::io::Error::other("couldn't resume the process")) }
    }

    /// The exit code of a process its job was terminated with
    /// (`STATUS_CONTROL_C_EXIT`): as Unix's killed by a signal.
    pub const KILLED: u32 = 0xC000_013A;

    /// End process `pid` and everything it started (its job) for SIGHUP,
    /// SIGTERM and SIGKILL. Other signals are only logged: piped programs
    /// here get no Ctrl+C (turns are interrupted through their provider's
    /// protocol). A pid no job tracks (one we didn't start) ends just that
    /// process. As on Unix, callers pass only a pid they know is still theirs.
    pub fn kill(pid: i32, signal: i32, _group: bool) -> std::io::Result<()> {
        if !matches!(signal, SIGHUP | SIGTERM | SIGKILL) {
            log!("[processes] signal {signal} for {pid} ignored: Windows has no signals for it");
            return Ok(());
        }
        let Some(job) = handle(pid, true) else {
            // Not one we started (a process under one: the task manager's
            // "End process"): end just that process.
            let pid = u32::try_from(pid).map_err(|_| std::io::ErrorKind::NotFound)?;
            // SAFETY: plain call; the handle is checked and owned right after.
            let process = unsafe {
                OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
            };
            if process.is_null() {
                let err = std::io::Error::last_os_error();
                // Windows says a gone pid is an "incorrect parameter".
                let gone = err.raw_os_error()
                    == i32::try_from(windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER).ok();
                return Err(if gone { std::io::ErrorKind::NotFound.into() } else { err });
            }
            // SAFETY: just opened, and ours alone.
            let process = unsafe { OwnedHandle::from_raw_handle(process) };
            // Exited, though something (its console) still holds it.
            if exit_code(process.as_raw_handle()) != Some(STILL_ACTIVE) {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            // SAFETY: a valid process handle.
            return check(unsafe { TerminateProcess(process.as_raw_handle(), KILLED) });
        };
        // SAFETY: a valid job handle.
        check(unsafe { TerminateJobObject(job.as_raw_handle(), KILLED) })
    }

    /// Wait for process `pid` to exit, without forgetting it: its exit code
    /// (NTSTATUS codes come out negative), `None` if it isn't ours.
    pub fn wait_exit(pid: i32) -> Option<i32> {
        let process = handle(pid, false)?;
        // SAFETY: a valid process handle.
        if unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
            return None;
        }
        exit_code(process.as_raw_handle())
    }

    fn exit_code(process: HANDLE) -> Option<i32> {
        let mut code = 0u32;
        // SAFETY: a valid process handle and out-pointer.
        check(unsafe { GetExitCodeProcess(process, &raw mut code) }).ok()?;
        #[expect(clippy::cast_possible_wrap, reason = "NTSTATUS codes read as negative")]
        Some(code as i32)
    }

    /// Whether `pid`'s job still has processes running: what it started,
    /// once it exited itself.
    pub fn job_has_others(pid: i32) -> bool {
        let Some(job) = handle(pid, true) else { return false };
        // SAFETY: a plain C struct, valid zeroed.
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        #[expect(clippy::cast_possible_truncation, reason = "a small struct's size")]
        let size = size_of_val(&info) as u32;
        // SAFETY: a valid job handle and a struct of the class and size given.
        let ok = unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size,
                std::ptr::null_mut(),
            )
        };
        ok != 0 && info.ActiveProcesses > 0
    }

    /// Wait for process `pid` to exit and forget it, closing its job (which
    /// ends whatever it left running): its exit code, `None` if it isn't ours.
    pub fn wait(pid: i32) -> Option<i32> {
        let code = wait_exit(pid);
        with_tracked(|t| t.remove(&pid));
        code
    }

    /// Forget process `pid` if it has exited: `Some(true)` if it had,
    /// `Some(false)` if it's still running, `None` if it isn't ours.
    pub fn try_wait(pid: i32) -> Option<bool> {
        let process = handle(pid, false)?;
        // SAFETY: a valid process handle.
        if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_TIMEOUT {
            return Some(false);
        }
        with_tracked(|t| t.remove(&pid));
        Some(true)
    }

    /// Whether `name` means Git for Windows' `sh.exe` ([`program`]).
    fn is_git_sh(name: &str) -> bool {
        matches!(name, "sh" | "/bin/sh" | "/bin/zsh")
    }

    /// The program `name` names, as Windows runs it: Git for Windows' `sh.exe`
    /// for `sh`, `/bin/sh` and `/bin/zsh`, a bare name looked up on `PATH`
    /// with `PATHEXT` (so `codex` finds `codex.cmd`), any other path as it is.
    pub fn program(name: &str) -> PathBuf {
        // Found once: every `sh` spawn asks, on the main thread.
        static GIT_SH: OnceLock<Option<PathBuf>> = OnceLock::new();
        if is_git_sh(name) {
            return GIT_SH.get_or_init(git_sh).clone().unwrap_or_else(|| name.into());
        }
        std::env::var_os("PATH")
            .and_then(|path| find_on_path(name, &path))
            .unwrap_or_else(|| name.into())
    }

    /// Add `args` to `cmd`, which runs `name` ([`program`]). Git's `sh` reads
    /// its command line by MSYS's rules, not Windows': it globs and
    /// brace-expands an argument outside quotes (`--mcp-config={…}` came
    /// through empty) and takes `\\` inside quotes as `\`. So each argument
    /// goes to it in double quotes, with `\` and `"` escaped.
    pub fn add_args(cmd: &mut std::process::Command, name: &str, args: &[String]) {
        use std::os::windows::process::CommandExt;
        if !is_git_sh(name) {
            cmd.args(args);
            return;
        }
        for arg in args {
            cmd.raw_arg(format!(r#""{}""#, arg.replace('\\', r"\\").replace('"', r#"\""#)));
        }
    }

    /// A terminal's shell: PowerShell 7 (`pwsh`) if it's installed, else
    /// Windows PowerShell.
    pub fn default_shell() -> String {
        std::env::var_os("PATH")
            .and_then(|path| find_on_path("pwsh", &path))
            .map_or_else(|| "powershell.exe".into(), |p| p.display().to_string())
    }

    /// `name` in one of `path`'s folders, trying each of `PATHEXT`'s
    /// extensions after the name as it is. Only bare names are looked up.
    pub fn find_on_path(name: &str, path: &OsStr) -> Option<PathBuf> {
        if name.is_empty() || name.contains(['/', '\\', ':']) {
            return None;
        }
        let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        let names: Vec<String> = Path::new(name)
            .extension()
            .map(|_| name.to_owned())
            .into_iter()
            .chain(exts.split(';').filter(|e| !e.is_empty()).map(|ext| format!("{name}{ext}")))
            .collect();
        std::env::split_paths(path)
            .filter(|dir| dir.is_absolute())
            .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
            .find(|p| p.is_file())
    }

    /// Git for Windows' `sh.exe`, found from `git` on `PATH`: it's in
    /// `<git>\bin`, and `git.exe` in `<git>\cmd` (or `bin`, or `mingw64\bin`).
    pub fn git_sh() -> Option<PathBuf> {
        let git = find_on_path("git", &std::env::var_os("PATH")?)?;
        git.ancestors()
            .skip(2)
            .take(2)
            .map(|root| root.join("bin").join("sh.exe"))
            .find(|p| p.is_file())
    }

    /// A handle's value: Windows keeps them within 32 bits.
    pub type RawFd = i32;

    /// The POSIX numbers the WIT uses for signals.
    pub const SIGHUP: i32 = 1;
    pub const SIGINT: i32 = 2;
    pub const SIGKILL: i32 = 9;
    pub const SIGTERM: i32 = 15;

    pub trait AsRawFd {
        fn as_raw_fd(&self) -> RawFd;
    }

    impl<T: AsRawHandle> AsRawFd for T {
        #[expect(clippy::cast_possible_truncation, reason = "handles fit in 32 bits")]
        fn as_raw_fd(&self) -> RawFd {
            self.as_raw_handle() as isize as RawFd
        }
    }

    pub trait FromRawFd {
        /// # Safety
        /// As `FromRawHandle::from_raw_handle`: `fd` is an open handle nothing else owns.
        unsafe fn from_raw_fd(fd: RawFd) -> Self;
    }

    impl<T: FromRawHandle> FromRawFd for T {
        unsafe fn from_raw_fd(fd: RawFd) -> Self {
            // SAFETY: the caller's promise, passed on.
            unsafe { T::from_raw_handle(fd as isize as RawHandle) }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn an_untracked_process_is_ended_alone_and_then_not_found() {
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn ping");
        let pid = i32::try_from(child.id()).expect("pid");
        kill(pid, SIGKILL, false).expect("ended");
        let status = child.wait().expect("waited");
        assert_eq!(status.code().map(i32::cast_unsigned), Some(KILLED));
        // Exited: not found, though `child` still holds it. Asked after
        // `child` lets go, the pid could already be another process's.
        let err = kill(pid, SIGKILL, false).expect_err("gone");
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound, "{err}");
        drop(child);
    }

    #[test]
    fn bare_names_are_found_with_pathext() {
        let dir = std::env::temp_dir().join(format!("hal-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tool.cmd"), "@echo off\n").unwrap();
        let path = dir.as_os_str();
        // PATHEXT's extensions are upper case; the file system doesn't mind.
        let found = |name| find_on_path(name, path).map(|p| p.display().to_string().to_lowercase());
        let tool = Some(dir.join("tool.cmd").display().to_string().to_lowercase());
        assert_eq!(found("tool"), tool);
        assert_eq!(found("tool.cmd"), tool);
        assert_eq!(find_on_path("other", path), None);
        assert_eq!(find_on_path("sub/tool", path), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn arguments_reach_gits_sh_unchanged() {
        let arg = r#"--x={"a":["b c","*"],"p":"C:\\hal\\x"} 'q' \ end\"#;
        let mut cmd = std::process::Command::new(program("sh"));
        add_args(
            &mut cmd,
            "sh",
            &[
                "-c".into(),
                r#"printf '%s|%s|%s' "$#" "$1" "$2""#.into(),
                "sh".into(),
                arg.into(),
                String::new(),
            ],
        );
        let out = cmd.output().unwrap();
        // The empty argument comes through too, as an argument of its own.
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("2|{arg}|"));
    }

    #[test]
    fn sh_is_gits() {
        let sh = program("sh");
        assert!(sh.ends_with("bin/sh.exe") && sh.is_file(), "{}", sh.display());
    }
}
