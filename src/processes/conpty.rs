//! Terminals on Windows: a pseudoconsole (ConPTY) between the program and two
//! pipes, where Unix has a PTY. The program runs in a job like any other
//! (`sys::track`); its pseudoconsole is closed once it's reaped, which ends
//! the output its reader drains.

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString, c_void},
    os::windows::{
        ffi::OsStrExt as _,
        io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
    },
    process::Command,
};

use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    System::{
        Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole},
        Threading::{
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
            STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
        },
    },
};

/// A pseudoconsole, closed when dropped.
pub struct Console {
    handle: HPCON,
}

impl Console {
    pub fn resize(&mut self, rows: u16, cols: u16) {
        // SAFETY: an open pseudoconsole.
        unsafe { ResizePseudoConsole(self.handle, coord(rows, cols)) };
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: open, and closed only here.
        unsafe { ClosePseudoConsole(self.handle) };
    }
}

fn coord(rows: u16, cols: u16) -> COORD {
    let clamp = |n: u16| i16::try_from(n.max(1)).unwrap_or(i16::MAX);
    COORD { X: clamp(cols), Y: clamp(rows) }
}

fn check(ok: windows_sys::core::BOOL) -> std::io::Result<()> {
    if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// Start `cmd` (its program, arguments, folder and environment) on a new
/// pseudoconsole of `rows` × `cols`: its pid, output and input.
pub fn spawn(
    cmd: &Command,
    rows: u16,
    cols: u16,
) -> std::io::Result<(i32, std::fs::File, std::fs::File)> {
    let (in_read, in_write) = std::io::pipe()?;
    let (out_read, out_write) = std::io::pipe()?;
    let mut handle: HPCON = 0;
    // SAFETY: open pipe ends and a valid out-pointer.
    let hr = unsafe {
        CreatePseudoConsole(
            coord(rows, cols),
            in_read.as_raw_handle(),
            out_write.as_raw_handle(),
            0,
            &raw mut handle,
        )
    };
    if hr < 0 {
        return Err(std::io::Error::from_raw_os_error(hr));
    }
    let console = Console { handle };
    // The pseudoconsole has copies of its ends: ours would keep the output open.
    drop((in_read, out_write));
    let (process, thread, pid) = create(cmd, console.handle)?;
    // Kept to end it if tracking fails: it may not be in its job yet.
    let suspended = process.try_clone()?;
    if let Err(err) = super::sys::track(process, pid, Some(thread), Some(console)) {
        // SAFETY: a valid process handle.
        unsafe { TerminateProcess(suspended.as_raw_handle(), 1) };
        return Err(err);
    }
    #[expect(clippy::cast_possible_wrap, reason = "process ids fit in 31 bits")]
    let pid = pid as i32;
    Ok((pid, OwnedHandle::from(out_read).into(), OwnedHandle::from(in_write).into()))
}

/// Create `cmd`'s process, suspended, attached to `console`: its process and
/// main thread handles and its pid.
fn create(cmd: &Command, console: HPCON) -> std::io::Result<(OwnedHandle, OwnedHandle, u32)> {
    let mut size = 0usize;
    // SAFETY: with no list, it only says how big one must be (and "fails").
    unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &raw mut size) };
    let mut list = vec![0u64; size.div_ceil(8)];
    let attrs: LPPROC_THREAD_ATTRIBUTE_LIST = list.as_mut_ptr().cast();
    // SAFETY: a buffer of at least `size` bytes, 8-byte aligned.
    check(unsafe { InitializeProcThreadAttributeList(attrs, 1, 0, &raw mut size) })?;
    let created = (|| {
        // SAFETY: an initialized list; the pseudoconsole attribute's value
        // is the handle itself, which outlives the call.
        check(unsafe {
            UpdateProcThreadAttribute(
                attrs,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                console as *const c_void,
                size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        })?;
        let mut info = STARTUPINFOEXW::default();
        #[expect(clippy::cast_possible_truncation, reason = "a small struct's size")]
        {
            info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        }
        // Not the app's own (a log file, say): the console's.
        info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        info.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
        info.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
        info.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
        info.lpAttributeList = attrs;
        let mut line = command_line(cmd);
        let env = environment(cmd);
        let cwd = cmd.get_current_dir().map(|dir| wide(dir.as_os_str()));
        let mut process = PROCESS_INFORMATION::default();
        // SAFETY: a mutable, nul-terminated command line; a double-nul-terminated
        // UTF-16 environment; an optional nul-terminated folder; the start-up
        // info with its attribute list; a valid out-pointer. No handles inherited.
        check(unsafe {
            CreateProcessW(
                std::ptr::null(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
                env.as_ptr().cast(),
                cwd.as_ref().map_or(std::ptr::null(), Vec::as_ptr),
                (&raw const info).cast(),
                &raw mut process,
            )
        })?;
        // SAFETY: just created, and ours alone.
        let handles = unsafe {
            (
                OwnedHandle::from_raw_handle(process.hProcess),
                OwnedHandle::from_raw_handle(process.hThread),
            )
        };
        Ok((handles.0, handles.1, process.dwProcessId))
    })();
    // SAFETY: initialized above, and not used again.
    unsafe { DeleteProcThreadAttributeList(attrs) };
    created
}

/// `s`, nul-terminated UTF-16.
fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

/// The program and its arguments as one command line, quoted as the C
/// runtime splits it again, nul-terminated.
fn command_line(cmd: &Command) -> Vec<u16> {
    let mut line = Vec::new();
    for (i, arg) in std::iter::once(cmd.get_program()).chain(cmd.get_args()).enumerate() {
        if i > 0 {
            line.push(u16::from(b' '));
        }
        quote(arg, &mut line);
    }
    line.push(0);
    line
}

fn quote(arg: &OsStr, line: &mut Vec<u16>) {
    let (space, tab, quote, backslash) =
        (u16::from(b' '), u16::from(b'\t'), u16::from(b'"'), u16::from(b'\\'));
    let arg: Vec<u16> = arg.encode_wide().collect();
    if !arg.is_empty() && !arg.iter().any(|&c| c == space || c == tab || c == quote) {
        line.extend(arg);
        return;
    }
    line.push(quote);
    let mut backslashes = 0;
    for c in arg {
        if c == backslash {
            backslashes += 1;
        } else {
            if c == quote {
                // The backslashes before a quote are doubled, and it's escaped.
                line.extend(std::iter::repeat_n(backslash, backslashes + 1));
            }
            backslashes = 0;
        }
        line.push(c);
    }
    // And so are those before the closing quote.
    line.extend(std::iter::repeat_n(backslash, backslashes));
    line.push(quote);
}

/// The app's environment with `cmd`'s changes, as a UTF-16 block.
fn environment(cmd: &Command) -> Vec<u16> {
    // Names are case-insensitive.
    let name = |k: &OsStr| k.to_string_lossy().to_uppercase();
    let mut vars: BTreeMap<String, (OsString, OsString)> =
        std::env::vars_os().map(|(k, v)| (name(&k), (k, v))).collect();
    for (k, v) in cmd.get_envs() {
        match v {
            Some(v) => vars.insert(name(k), (k.to_owned(), v.to_owned())),
            None => vars.remove(&name(k)),
        };
    }
    let mut block = Vec::new();
    for (k, v) in vars.values() {
        block.extend(k.encode_wide());
        block.push(u16::from(b'='));
        block.extend(v.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(args: &[&str]) -> String {
        let mut cmd = Command::new(args[0]);
        cmd.args(&args[1..]);
        let line = command_line(&cmd);
        String::from_utf16(&line[..line.len() - 1]).unwrap()
    }

    #[test]
    fn arguments_are_quoted_as_the_c_runtime_reads_them() {
        assert_eq!(line(&["pwsh.exe", "-NoLogo"]), "pwsh.exe -NoLogo");
        assert_eq!(line(&[r"C:\Program Files\x.exe", ""]), r#""C:\Program Files\x.exe" """#);
        assert_eq!(line(&["x", r#"say "hi""#]), r#"x "say \"hi\"""#);
        assert_eq!(line(&["x", r"a b\"]), r#"x "a b\\""#);
        assert_eq!(line(&["x", r"a\b"]), r"x a\b");
    }
}
