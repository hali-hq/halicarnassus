//! Hearing that the Mac's addresses changed, so remote access looks at
//! Tailscale (and the local-network address) again when they do: Tailscale
//! connecting gives its tunnel an address, Wi-Fi joining a network gives
//! `en0` one. Without this, Tailscale coming on after the app started went
//! unnoticed until Settings was opened, and phones off Wi-Fi couldn't reach
//! the Mac.
//!
//! A thread blocks on a routing socket (`PF_ROUTE`), where the kernel writes
//! a message for every address added or removed, and on a pipe to be told
//! to stop. Nothing polls: it wakes only when the network changes.

#[cfg(any(target_os = "macos", windows, test))]
use std::time::{Duration, Instant};

/// How long the addresses must stay put before telling: joining a network
/// or connecting Tailscale adds several, one after another.
#[cfg(any(target_os = "macos", windows, test))]
const SETTLE: Duration = Duration::from_secs(2);
/// Told again this long after, unless more changed meanwhile: Tailscale can
/// give its tunnel an address a moment before it says it's connected.
#[cfg(any(target_os = "macos", windows, test))]
const FOLLOW_UP: Duration = Duration::from_secs(10);

/// Whether an address change on interface `name` is one remote access
/// cares about: Wi-Fi or Ethernet (`en*`, the local-network address) or a
/// tunnel (`utun*`, Tailscale's). `None`: the interface is already gone,
/// so it may have been either. AirDrop's and other links' (`awdl*`,
/// `llw*`, `anpi*`, bridges) come and go often and matter to neither.
#[cfg(any(target_os = "macos", test))]
fn relevant(name: Option<&str>) -> bool {
    name.is_none_or(|name| name.starts_with("en") || name.starts_with("utun"))
}

/// The interface index of each address message (`RTM_NEWADDR`,
/// `RTM_DELADDR`) in what one read of the routing socket returned. Other
/// messages (routes, interface flags) are skipped.
#[cfg(any(target_os = "macos", test))]
fn address_changes(buf: &[u8]) -> Vec<u16> {
    // `ifa_msghdr`: msglen (u16), version (u8), type (u8), addrs (i32),
    // flags (i32), index (u16), …; every routing message starts with the
    // first three.
    const NEWADDR: u8 = 0xc;
    const DELADDR: u8 = 0xd;
    const INDEX_AT: usize = 12;
    let mut out = Vec::new();
    let mut rest = buf;
    while let [l0, l1, _version, kind, ..] = *rest {
        let len = usize::from(u16::from_ne_bytes([l0, l1]));
        if len < 4 || len > rest.len() {
            break;
        }
        if matches!(kind, NEWADDR | DELADDR)
            && let Some(&[i0, i1]) = rest.get(INDEX_AT..INDEX_AT + 2)
        {
            out.push(u16::from_ne_bytes([i0, i1]));
        }
        rest = &rest[len..];
    }
    out
}

/// When to tell that the addresses changed: [`SETTLE`] after the last
/// change, then once more [`FOLLOW_UP`] after that unless more changed.
#[cfg(any(target_os = "macos", windows, test))]
#[derive(Default)]
struct Debounce {
    /// When to tell, and whether that's the follow-up.
    due: Option<(Instant, bool)>,
}

#[cfg(any(target_os = "macos", windows, test))]
impl Debounce {
    /// An address changed at `now`.
    fn changed(&mut self, now: Instant) {
        self.due = Some((now + SETTLE, false));
    }

    /// How long to wait for the next message; `None`: until one comes.
    fn timeout(&self, now: Instant) -> Option<Duration> {
        self.due.map(|(at, _)| at.saturating_duration_since(now))
    }

    /// Whether to tell now (and so arm the follow-up, or finish).
    fn fire(&mut self, now: Instant) -> bool {
        let Some((at, follow_up)) = self.due else { return false };
        if now < at {
            return false;
        }
        self.due = (!follow_up).then(|| (now + FOLLOW_UP, true));
        true
    }
}

pub use imp::Watch;

#[cfg(target_os = "macos")]
mod imp {
    use std::{
        ffi::{CStr, c_char, c_int},
        fs::File,
        io::{ErrorKind, PipeReader, PipeWriter, Read as _},
        os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
        thread::JoinHandle,
        time::{Duration, Instant},
    };

    use super::{Debounce, address_changes, relevant};

    /// The watching thread, until dropped (which stops it).
    pub struct Watch {
        wake: Option<PipeWriter>,
        thread: Option<JoinHandle<()>>,
    }

    impl Watch {
        /// Call `changed` (on the watching thread) a moment after the Mac's
        /// addresses change, and once more a little later.
        pub fn start(changed: impl Fn() + Send + 'static) -> Result<Self, String> {
            // SAFETY: plain `socket(2)`; the result is checked below.
            let fd = unsafe { libc::socket(libc::PF_ROUTE, libc::SOCK_RAW, libc::AF_UNSPEC) };
            if fd < 0 {
                return Err(format!(
                    "Couldn't watch the network: {}",
                    std::io::Error::last_os_error()
                ));
            }
            // SAFETY: a socket just opened, owned by nothing else.
            let socket = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
            // Not handed to the processes the app starts, nor kept across a
            // restart in place (which execs).
            crate::processes::set_cloexec(fd, true);
            let (wake_rx, wake_tx) =
                std::io::pipe().map_err(|err| format!("Couldn't watch the network: {err}"))?;
            let thread = std::thread::Builder::new()
                .name("remote-netwatch".into())
                .spawn(move || run(socket, &wake_rx, &changed))
                .map_err(|err| format!("Couldn't watch the network: {err}"))?;
            Ok(Watch { wake: Some(wake_tx), thread: Some(thread) })
        }
    }

    impl Drop for Watch {
        /// Joins the thread, which returns at once: not on the main thread
        /// all the same.
        fn drop(&mut self) {
            // Written, not only closed: a process spawned meanwhile may hold
            // the write end open.
            if let Some(mut wake) = self.wake.take() {
                let _ = std::io::Write::write_all(&mut wake, &[1]);
            }
            if let Some(thread) = self.thread.take()
                && thread.join().is_err()
            {
                log!("[remote] the network watch panicked");
            }
        }
    }

    /// How waiting ended.
    enum Woke {
        /// The socket has a message.
        Message,
        /// The time given ran out.
        Timeout,
        /// Told to stop.
        Stop,
        /// The socket (or `poll`) failed.
        Failed(String),
    }

    fn run(mut socket: File, wake: &PipeReader, changed: &dyn Fn()) {
        let mut buf = vec![0u8; 8192];
        let mut debounce = Debounce::default();
        loop {
            match wait(socket.as_raw_fd(), wake, debounce.timeout(Instant::now())) {
                Woke::Stop => return,
                Woke::Failed(why) => {
                    log!("[remote] stopped watching the network: {why}");
                    return;
                }
                Woke::Timeout => {
                    if debounce.fire(Instant::now()) {
                        changed();
                    }
                }
                Woke::Message => match socket.read(&mut buf) {
                    Ok(read) => {
                        let indexes = address_changes(&buf[..read]);
                        if indexes.into_iter().any(|index| relevant(name_of(index).as_deref())) {
                            debounce.changed(Instant::now());
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::Interrupted => {}
                    // Messages were lost (`ENOBUFS`, a burst overflowed the
                    // socket), or none is there after all: an address may
                    // have changed among them.
                    Err(err)
                        if err.raw_os_error() == Some(libc::ENOBUFS)
                            || err.kind() == ErrorKind::WouldBlock =>
                    {
                        debounce.changed(Instant::now());
                    }
                    Err(err) => {
                        log!("[remote] stopped watching the network: {err}");
                        return;
                    }
                },
            }
        }
    }

    /// The name of interface `index`, unless it's gone.
    fn name_of(index: u16) -> Option<String> {
        let mut name = [0 as c_char; libc::IF_NAMESIZE];
        // SAFETY: `name` holds `IF_NAMESIZE` bytes, as `if_indextoname`
        // needs; it NUL-terminates what it writes, and returns null (leaving
        // it unread) when there's no such interface.
        let found = unsafe { libc::if_indextoname(u32::from(index), name.as_mut_ptr()) };
        if found.is_null() {
            return None;
        }
        // SAFETY: NUL-terminated within `name`, filled just above.
        Some(unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned())
    }

    /// Wait (blocking, not polling) for a message on `fd`, the wake pipe, or
    /// `timeout`.
    fn wait(fd: c_int, wake: &PipeReader, timeout: Option<Duration>) -> Woke {
        let timeout_ms =
            // Rounded up: woken before it's due, `run` would only wait again.
            timeout.map_or(-1, |t| {
                c_int::try_from(t.as_micros().div_ceil(1000)).unwrap_or(c_int::MAX)
            });
        loop {
            let mut fds = [
                libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd, events: libc::POLLIN, revents: 0 },
            ];
            // SAFETY: two valid `pollfd`s.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout_ms) };
            if ready < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == ErrorKind::Interrupted {
                    continue;
                }
                return Woke::Failed(format!("poll: {err}"));
            }
            if fds[0].revents != 0 {
                return Woke::Stop;
            }
            if fds[1].revents & libc::POLLIN != 0 {
                return Woke::Message;
            }
            if fds[1].revents != 0 {
                return Woke::Failed(format!("the routing socket said {:#x}", fds[1].revents));
            }
            return Woke::Timeout;
        }
    }
}

/// Windows tells a callback of ours (on a thread of its pool) about every
/// address added or removed (`NotifyUnicastIpAddressChange`); it passes
/// each on to a thread that debounces them as the Mac's does.
#[cfg(windows)]
mod imp {
    use std::{
        ffi::c_void,
        sync::mpsc::{self, RecvTimeoutError, Sender},
        thread::JoinHandle,
        time::Instant,
    };

    use windows_sys::Win32::{
        Foundation::{HANDLE, NO_ERROR},
        NetworkManagement::IpHelper::{
            CancelMibChangeNotify2, MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW,
            NotifyUnicastIpAddressChange,
        },
        Networking::WinSock::AF_UNSPEC,
    };

    use super::Debounce;

    /// The registration and the debouncing thread, until dropped (which
    /// stops both).
    pub struct Watch {
        handle: HANDLE,
        /// What the callback is given: freed once the registration is gone.
        context: *mut Sender<()>,
        thread: Option<JoinHandle<()>>,
    }

    // SAFETY: `handle` is only passed to `CancelMibChangeNotify2`, which
    // any thread may call; `context` is only freed, once, after that.
    unsafe impl Send for Watch {}

    impl Watch {
        /// Call `changed` (on the watching thread) a moment after the PC's
        /// addresses change, and once more a little later.
        pub fn start(changed: impl Fn() + Send + 'static) -> Result<Self, String> {
            let (tx, rx) = mpsc::channel();
            let thread = std::thread::Builder::new()
                .name("remote-netwatch".into())
                .spawn(move || run(&rx, &changed))
                .map_err(|err| format!("Couldn't watch the network: {err}"))?;
            let context = Box::into_raw(Box::new(tx));
            let mut handle: HANDLE = std::ptr::null_mut();
            // SAFETY: `callback` matches the type Windows calls; `context`
            // stays valid until `CancelMibChangeNotify2` has returned (in
            // `drop`, or below on failure). No initial notification.
            let result = unsafe {
                NotifyUnicastIpAddressChange(
                    AF_UNSPEC,
                    Some(callback),
                    context.cast_const().cast::<c_void>(),
                    false,
                    &raw mut handle,
                )
            };
            let mut watch = Watch { handle, context, thread: Some(thread) };
            if result != NO_ERROR {
                // Dropping it frees the context (nothing to cancel) and
                // ends the thread.
                watch.handle = std::ptr::null_mut();
                drop(watch);
                return Err(format!("Couldn't watch the network: error {result}"));
            }
            Ok(watch)
        }
    }

    impl Drop for Watch {
        /// Joins the thread, which returns at once: not on the main thread
        /// all the same.
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: the registration made in `start`, cancelled once;
                // it returns once no callback runs or will.
                let result = unsafe { CancelMibChangeNotify2(self.handle) };
                if result != NO_ERROR {
                    // A callback may still come: leak the context rather
                    // than free what it would read. The sender stays, so the
                    // thread stays too: don't wait for it.
                    log!("[remote] couldn't stop watching the network: error {result}");
                    self.thread = None;
                    return;
                }
            }
            // SAFETY: made by `Box::into_raw` in `start`, freed once, after
            // the last callback that could use it. Dropping the sender ends
            // the thread.
            drop(unsafe { Box::from_raw(self.context) });
            if let Some(thread) = self.thread.take()
                && thread.join().is_err()
            {
                log!("[remote] the network watch panicked");
            }
        }
    }

    /// Windows' call: an address was added, removed or changed.
    unsafe extern "system" fn callback(
        context: *const c_void,
        _row: *const MIB_UNICASTIPADDRESS_ROW,
        _kind: MIB_NOTIFICATION_TYPE,
    ) {
        // SAFETY: the `Sender` `start` registered, alive until the
        // registration is cancelled, which waits for this call. `Sender` is
        // `Sync`: calls on several threads at once are fine.
        let tx = unsafe { &*context.cast::<Sender<()>>() };
        let _ = tx.send(());
    }

    fn run(rx: &mpsc::Receiver<()>, changed: &dyn Fn()) {
        let mut debounce = Debounce::default();
        loop {
            let got = match debounce.timeout(Instant::now()) {
                Some(timeout) => rx.recv_timeout(timeout),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match got {
                Ok(()) => debounce.changed(Instant::now()),
                Err(RecvTimeoutError::Timeout) => {
                    if debounce.fire(Instant::now()) {
                        changed();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    /// Off the Mac nothing watches: Settings looking, a phone's
    /// connection and the next start still look at Tailscale.
    pub struct Watch;

    impl Watch {
        pub fn start(_: impl Fn() + Send + 'static) -> Result<Self, String> {
            Ok(Watch)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A routing message of `kind` for interface `index`, `len` bytes long.
    fn message(kind: u8, index: u16, len: u16) -> Vec<u8> {
        let mut m = vec![0u8; usize::from(len)];
        m[..2].copy_from_slice(&len.to_ne_bytes());
        m[2] = 5;
        m[3] = kind;
        if m.len() >= 14 {
            m[12..14].copy_from_slice(&index.to_ne_bytes());
        }
        m
    }

    #[test]
    fn finds_the_address_messages() {
        // A route added (RTM_ADD), an address added on 7, an interface's
        // flags (RTM_IFINFO), an address removed on 12.
        let buf =
            [message(0x1, 3, 92), message(0xc, 7, 20), message(0xe, 4, 112), message(0xd, 12, 20)]
                .concat();
        assert_eq!(address_changes(&buf), [7, 12]);
        // Cut short or nonsense: what was whole, and no panic.
        let whole = message(0xc, 7, 20);
        assert_eq!(address_changes(&whole[..10]), Vec::<u16>::new());
        assert_eq!(address_changes(&[0, 0, 5, 0xc]), Vec::<u16>::new());
        assert_eq!(address_changes(&[]), Vec::<u16>::new());
        let mut bad = whole.clone();
        bad[..2].copy_from_slice(&200u16.to_ne_bytes());
        assert_eq!(address_changes(&[whole, bad].concat()), [7]);
    }

    #[test]
    fn cares_about_wifi_ethernet_and_tunnels() {
        for name in ["en0", "en7", "utun4"] {
            assert!(relevant(Some(name)), "{name}");
        }
        for name in ["awdl0", "llw0", "anpi1", "bridge0", "lo0", "ap1"] {
            assert!(!relevant(Some(name)), "{name}");
        }
        assert!(relevant(None));
        assert!(SETTLE < FOLLOW_UP);
    }

    #[test]
    fn tells_once_settled_then_once_more() {
        let t0 = Instant::now();
        let mut d = Debounce::default();
        assert_eq!(d.timeout(t0), None);
        assert!(!d.fire(t0));
        // A burst: the settle starts again with each, one call at the end.
        d.changed(t0);
        d.changed(t0 + Duration::from_millis(500));
        assert!(!d.fire(t0 + SETTLE));
        let settled = t0 + Duration::from_millis(500) + SETTLE;
        assert_eq!(d.timeout(t0 + SETTLE), Some(Duration::from_millis(500)));
        assert!(d.fire(settled));
        // The follow-up, once.
        assert_eq!(d.timeout(settled), Some(FOLLOW_UP));
        assert!(d.fire(settled + FOLLOW_UP));
        assert_eq!(d.timeout(settled + FOLLOW_UP), None);
        assert!(!d.fire(settled + FOLLOW_UP * 2));
        // A change while the follow-up waits settles afresh.
        d.changed(t0);
        assert!(d.fire(t0 + SETTLE));
        d.changed(t0 + SETTLE + Duration::from_secs(1));
        assert!(!d.fire(t0 + SETTLE * 2));
        assert!(d.fire(t0 + SETTLE * 2 + Duration::from_secs(1)));
    }

    /// The layout `address_changes` reads by hand is the kernel's.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_layout_is_macos_own() {
        assert_eq!(std::mem::offset_of!(libc::ifa_msghdr, ifam_index), 12);
        assert_eq!(std::mem::offset_of!(libc::ifa_msghdr, ifam_type), 3);
        assert_eq!(libc::RTM_NEWADDR, 0xc);
        assert_eq!(libc::RTM_DELADDR, 0xd);
    }

    #[test]
    fn starts_and_stops() {
        let watch = Watch::start(|| {}).unwrap();
        // Dropping wakes the thread and joins it: this returns.
        drop(watch);
    }
}
