//! The local-network path's pieces apart from the listener (which is the
//! same server as Tailscale's, `server::Listen::Lan`): which of the Mac's
//! addresses to give a phone, and the Bonjour advertisement a phone finds
//! the Mac by when that address changes.
//!
//! Bonjour goes through the system's mDNSResponder (`dns_sd`), never a
//! socket of our own on port 5353. A thread waits on the daemon's socket for
//! its answers (and on a pipe to be told to stop), so nothing polls.

use std::net::IpAddr;

/// The address a phone on the same network reaches this Mac at: a private
/// IPv4 address, else a unique-local IPv6 one (what the proto's
/// `lan_addr_ok` accepts), on the primary Wi-Fi/Ethernet interface first.
pub fn local_address() -> Option<IpAddr> {
    choose(&interfaces())
}

/// Whether an IPv6 address is Tailscale's own (`fd7a:115c:a1e0::/48`):
/// unique-local, but the tailnet, not the local network.
pub fn tailscale_v6(ip: &std::net::Ipv6Addr) -> bool {
    let s = ip.segments();
    s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
}

/// Interfaces that are tunnels (Tailscale's `utun`, VPNs), not the
/// local network.
fn tunnel(name: &str) -> bool {
    ["utun", "ipsec", "ppp"].iter().any(|prefix| name.starts_with(prefix))
}

/// The pick among `(interface, address)` pairs of up, non-loopback
/// interfaces: `en*` (Wi-Fi and Ethernet; `en0` first) before others,
/// IPv4 before IPv6, and only private ones, never a tunnel's or Tailscale's.
pub fn choose(addrs: &[(String, IpAddr)]) -> Option<IpAddr> {
    let private = |ip: &IpAddr| match ip {
        IpAddr::V4(ip) => ip.is_private(),
        IpAddr::V6(ip) => (ip.segments()[0] & 0xfe00) == 0xfc00 && !tailscale_v6(ip),
    };
    let rank = |(name, ip): &(String, IpAddr)| {
        let wired_or_wifi = name.starts_with("en");
        let number: u32 = name.trim_start_matches(char::is_alphabetic).parse().unwrap_or(u32::MAX);
        (!wired_or_wifi, ip.is_ipv6(), number)
    };
    addrs
        .iter()
        .filter(|(name, ip)| !tunnel(name) && private(ip))
        .min_by_key(|a| rank(a))
        .map(|(_, ip)| *ip)
}

/// The up, non-loopback interfaces' addresses (`getifaddrs`).
fn interfaces() -> Vec<(String, IpAddr)> {
    let mut out = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` fills `list` with a linked list it allocates,
    // freed below with `freeifaddrs` once read; on failure it's untouched.
    if unsafe { libc::getifaddrs(&raw mut list) } != 0 {
        return out;
    }
    let mut next = list;
    while !next.is_null() {
        // SAFETY: a node of the list `getifaddrs` returned, alive until
        // `freeifaddrs`; its fields are as `ifaddrs(3)` documents.
        let ifa = unsafe { &*next };
        next = ifa.ifa_next;
        let up = ifa.ifa_flags & libc::IFF_UP as u32 != 0;
        let loopback = ifa.ifa_flags & libc::IFF_LOOPBACK as u32 != 0;
        if !up || loopback || ifa.ifa_addr.is_null() || ifa.ifa_name.is_null() {
            continue;
        }
        // SAFETY: a non-null `sockaddr`, owned by the list.
        let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
        // SAFETY: a non-null, NUL-terminated name, owned by the list.
        let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) };
        let name = name.to_string_lossy().into_owned();
        let ip = match family {
            libc::AF_INET => {
                // SAFETY: `AF_INET`: the address is a `sockaddr_in`.
                let sin = unsafe { &*ifa.ifa_addr.cast::<libc::sockaddr_in>() };
                IpAddr::from(u32::from_be(sin.sin_addr.s_addr).to_be_bytes())
            }
            libc::AF_INET6 => {
                // SAFETY: `AF_INET6`: the address is a `sockaddr_in6`.
                let sin6 = unsafe { &*ifa.ifa_addr.cast::<libc::sockaddr_in6>() };
                IpAddr::from(sin6.sin6_addr.s6_addr)
            }
            _ => continue,
        };
        out.push((name, ip));
    }
    // SAFETY: the list `getifaddrs` returned, freed once, not used after.
    unsafe { libc::freeifaddrs(list) };
    out
}

/// The Bonjour instance name: "Hali on <Mac name>", cut to DNS-SD's 63
/// bytes on a character boundary.
pub fn service_name(mac_name: &str) -> String {
    let mut name = format!("Hali on {mac_name}");
    let mut end = name.len().min(63);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name.truncate(end);
    name
}

/// A TXT record of `key=value` strings, each prefixed with its length.
/// `None` if one is too long for a TXT string (255 bytes).
pub fn txt_record(entries: &[(&str, &str)]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for (key, value) in entries {
        let entry = format!("{key}={value}");
        out.push(u8::try_from(entry.len()).ok()?);
        out.extend_from_slice(entry.as_bytes());
    }
    Some(out)
}

pub use bonjour::Advertisement;

/// How long to wait before re-registering after mDNSResponder went away,
/// for the `tries`-th time; `None` once it has had enough tries.
#[cfg(any(target_os = "macos", test))]
pub fn retry_delay(tries: u32) -> Option<std::time::Duration> {
    (tries < 8).then(|| std::time::Duration::from_secs((1u64 << tries).min(60)))
}

#[cfg(target_os = "macos")]
mod bonjour {
    //! `DNSServiceRegister` and friends (`<dns_sd.h>`, in libSystem).

    use std::{
        ffi::{CStr, CString, c_char, c_int, c_void},
        io::{PipeReader, PipeWriter},
        os::fd::AsRawFd as _,
        thread::JoinHandle,
        time::Duration,
    };

    type DnsServiceRef = *mut c_void;
    type RegisterReply = extern "C" fn(
        sd_ref: DnsServiceRef,
        flags: u32,
        error: i32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        context: *mut c_void,
    );

    unsafe extern "C" {
        fn DNSServiceRegister(
            sd_ref: *mut DnsServiceRef,
            flags: u32,
            interface_index: u32,
            name: *const c_char,
            regtype: *const c_char,
            domain: *const c_char,
            host: *const c_char,
            port: u16,
            txt_len: u16,
            txt_record: *const c_void,
            callback: Option<RegisterReply>,
            context: *mut c_void,
        ) -> i32;
        fn DNSServiceRefSockFD(sd_ref: DnsServiceRef) -> c_int;
        fn DNSServiceProcessResult(sd_ref: DnsServiceRef) -> i32;
        fn DNSServiceRefDeallocate(sd_ref: DnsServiceRef);
    }

    /// The daemon's answer to the registration: logged (a rename after a
    /// name conflict, or an error).
    extern "C" fn registered(
        _sd_ref: DnsServiceRef,
        _flags: u32,
        error: i32,
        name: *const c_char,
        _regtype: *const c_char,
        _domain: *const c_char,
        _context: *mut c_void,
    ) {
        let name = if name.is_null() {
            String::new()
        } else {
            // SAFETY: the daemon's NUL-terminated name, valid for the call.
            unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned()
        };
        if error == 0 {
            log!("[remote] advertised on the local network as “{name}”");
        } else {
            log!("[remote] Bonjour registration failed ({error})");
        }
    }

    /// A registered Bonjour service, served by a thread of its own until
    /// dropped (which deregisters it). If mDNSResponder goes away (it
    /// restarts), the thread registers it again with backoff, telling
    /// `notify` while it's down (`Some(why)`) and once it's back (`None`).
    pub struct Advertisement {
        wake: Option<PipeWriter>,
        thread: Option<JoinHandle<()>>,
    }

    /// The service ref, owned: deallocated (deregistering the service) when
    /// dropped, exactly once.
    struct Ref(DnsServiceRef);

    // SAFETY: `dns_sd` refs aren't thread-safe but may move between threads:
    // this one is used by one thread at a time (made on the caller's, then
    // only processed and dropped by the serving thread, or dropped unused).
    unsafe impl Send for Ref {}

    impl Drop for Ref {
        fn drop(&mut self) {
            // SAFETY: a live ref from a successful `DNSServiceRegister`, owned
            // by this value alone and freed only here.
            unsafe { DNSServiceRefDeallocate(self.0) };
        }
    }

    /// What to register, kept to register again.
    struct Registration {
        name: CString,
        regtype: CString,
        port: u16,
        txt: Vec<u8>,
        txt_len: u16,
    }

    impl Registration {
        fn register(&self) -> Result<Ref, String> {
            let mut sd_ref: DnsServiceRef = std::ptr::null_mut();
            // SAFETY: valid C strings and TXT bytes for the call's length (the
            // daemon copies them); `sd_ref` gets a ref we own; the callback
            // is a plain function with `DNSServiceRegisterReply`'s signature,
            // called only from `DNSServiceProcessResult` on the serving
            // thread; the context is unused (null). The port is in network
            // byte order, as the API takes it.
            let error = unsafe {
                DNSServiceRegister(
                    &raw mut sd_ref,
                    0,
                    0,
                    self.name.as_ptr(),
                    self.regtype.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    self.port.to_be(),
                    self.txt_len,
                    self.txt.as_ptr().cast(),
                    Some(registered),
                    std::ptr::null_mut(),
                )
            };
            if error != 0 || sd_ref.is_null() {
                return Err(format!("Couldn't advertise on the local network (Bonjour {error})."));
            }
            Ok(Ref(sd_ref))
        }
    }

    impl Advertisement {
        /// Register `name` as `regtype` on `port`, with `txt`.
        pub fn register(
            name: &str,
            regtype: &str,
            port: u16,
            txt: &[u8],
            notify: impl Fn(Option<String>) + Send + 'static,
        ) -> Result<Self, String> {
            let registration = Registration {
                name: CString::new(name).map_err(|err| format!("A bad service name: {err}"))?,
                regtype: CString::new(regtype)
                    .map_err(|err| format!("A bad service type: {err}"))?,
                port,
                txt_len: u16::try_from(txt.len())
                    .map_err(|err| format!("A TXT record too long: {err}"))?,
                txt: txt.to_vec(),
            };
            // Owned from here: any early return deregisters it.
            let sd_ref = registration.register()?;
            let (wake_rx, wake_tx) =
                std::io::pipe().map_err(|err| format!("Couldn't start Bonjour: {err}"))?;
            let thread = std::thread::Builder::new()
                .name("remote-bonjour".into())
                .spawn(move || serve(sd_ref, &registration, &wake_rx, &notify))
                .map_err(|err| format!("Couldn't start Bonjour: {err}"))?;
            Ok(Advertisement { wake: Some(wake_tx), thread: Some(thread) })
        }
    }

    /// How waiting ended.
    enum Woke {
        /// Told to stop (the wake pipe closed).
        Stop,
        /// The daemon went away, or the wait ran out.
        Daemon,
    }

    /// Answer the daemon whenever it writes, until told to stop; when it
    /// goes away, register again with backoff ([`super::retry_delay`]).
    fn serve(
        first: Ref,
        registration: &Registration,
        wake: &PipeReader,
        notify: &dyn Fn(Option<String>),
    ) {
        let mut current = Some(first);
        let mut tries = 0;
        loop {
            if let Some(sd_ref) = current.take() {
                match answer(&sd_ref, wake) {
                    Woke::Stop => return,
                    Woke::Daemon => {
                        log!("[remote] Bonjour went away: registering again");
                        notify(Some("Bonjour stopped answering: trying again…".into()));
                    }
                }
                // Dropped here: the dead registration goes.
            }
            let Some(delay) = super::retry_delay(tries) else {
                notify(Some(
                    "Bonjour isn't answering, so phones can't find this Mac by name. Turn \
                     the local network off and on to try again."
                        .into(),
                ));
                // Nothing more to try: wait to be told to stop.
                let _ = wait(None, wake, None);
                return;
            };
            tries += 1;
            // Woken (told to stop) before the delay is up.
            if let Ok(false) = wait(None, wake, Some(delay)) {
                return;
            }
            match registration.register() {
                Ok(sd_ref) => {
                    current = Some(sd_ref);
                    tries = 0;
                    notify(None);
                }
                Err(err) => log!("[remote] {err}"),
            }
        }
    }

    /// Process the daemon's answers until it goes away or we're told to stop.
    fn answer(sd_ref: &Ref, wake: &PipeReader) -> Woke {
        // SAFETY: the live ref, used only by this thread.
        let fd = unsafe { DNSServiceRefSockFD(sd_ref.0) };
        if fd < 0 {
            return Woke::Daemon;
        }
        loop {
            match wait(Some(fd), wake, None) {
                Ok(true) => {
                    // SAFETY: the live ref; readable, so this doesn't block.
                    if unsafe { DNSServiceProcessResult(sd_ref.0) } != 0 {
                        return Woke::Daemon;
                    }
                }
                Ok(false) => return Woke::Stop,
                Err(woke) => return woke,
            }
        }
    }

    /// Wait (blocking, not polling) until `fd` is readable (`Ok(true)`), the
    /// wake pipe closes (`Ok(false)`), or `timeout` passes (`Err(Daemon)`).
    fn wait(fd: Option<c_int>, wake: &PipeReader, timeout: Option<Duration>) -> Result<bool, Woke> {
        let timeout_ms =
            timeout.map_or(-1, |t| c_int::try_from(t.as_millis()).unwrap_or(c_int::MAX));
        loop {
            let mut fds = [
                libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: fd.unwrap_or(-1), events: libc::POLLIN, revents: 0 },
            ];
            // SAFETY: two valid `pollfd`s (a negative fd is ignored).
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout_ms) };
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(Woke::Daemon);
            }
            if fds[0].revents != 0 {
                return Ok(false);
            }
            if fds[1].revents != 0 {
                return Ok(true);
            }
            return Err(Woke::Daemon);
        }
    }

    impl Drop for Advertisement {
        fn drop(&mut self) {
            // A byte down the pipe wakes the thread, which deregisters.
            // Written, not only closed: a process spawned meanwhile may hold
            // the write end open.
            if let Some(mut wake) = self.wake.take() {
                let _ = std::io::Write::write_all(&mut wake, &[1]);
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod bonjour {
    /// No Bonjour off the Mac: the link's address is the only way in.
    pub struct Advertisement;

    impl Advertisement {
        pub fn register(
            _: &str,
            _: &str,
            _: u16,
            _: &[u8],
            _: impl Fn(Option<String>) + Send + 'static,
        ) -> Result<Self, String> {
            Ok(Advertisement)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(name: &str, ip: &str) -> (String, IpAddr) {
        (name.into(), ip.parse().unwrap())
    }

    #[test]
    fn picks_the_primary_private_address() {
        let addrs = [
            at("utun3", "100.101.102.103"),
            at("bridge0", "192.168.64.1"),
            at("en1", "10.0.0.7"),
            at("en0", "fd12::5"),
            at("en0", "192.168.1.20"),
            at("en0", "203.0.113.9"),
        ];
        assert_eq!(choose(&addrs), Some("192.168.1.20".parse().unwrap()));
        // Only IPv6 on Wi-Fi: its unique-local address before another
        // interface's IPv4.
        let v6 = [at("bridge0", "192.168.64.1"), at("en0", "fd12::5")];
        assert_eq!(choose(&v6), Some("fd12::5".parse().unwrap()));
        // No private address: nothing to give a phone (Tailscale's CGNAT
        // range and public ones aren't).
        assert_eq!(choose(&[at("utun3", "100.64.0.1"), at("en0", "203.0.113.9")]), None);
        // Tailscale's own unique-local range, on its tunnel or anywhere, and
        // other tunnels' private addresses, aren't the local network.
        let tunnels = [
            at("utun3", "fd7a:115c:a1e0::1"),
            at("en5", "fd7a:115c:a1e0::2"),
            at("ipsec0", "10.8.0.2"),
            at("ppp0", "192.168.50.2"),
        ];
        assert_eq!(choose(&tunnels), None);
        let with_lan = [tunnels.as_slice(), &[at("en0", "fd12::7")]].concat();
        assert_eq!(choose(&with_lan), Some("fd12::7".parse().unwrap()));
    }

    #[test]
    fn re_registering_backs_off_and_gives_up() {
        let delays: Vec<u64> = (0..).map_while(retry_delay).map(|d| d.as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 32, 60, 60]);
    }

    #[test]
    fn the_real_interfaces_can_be_read() {
        // Whatever this machine has: only that it runs and picks a private one.
        if let Some(ip) = local_address() {
            assert!(proto_ok(&ip));
        }
    }

    fn proto_ok(ip: &IpAddr) -> bool {
        hal_remote_proto::lan_addr_ok(&std::net::SocketAddr::new(*ip, 47442).to_string())
    }

    #[test]
    fn names_and_txt_records_fit_dns_sd() {
        assert_eq!(service_name("Studio"), "Hali on Studio");
        let long = service_name(&"é".repeat(40));
        assert!(long.len() <= 63 && long.starts_with("Hali on é"));
        assert_eq!(txt_record(&[("id", "0123")]).unwrap(), b"\x07id=0123");
        assert!(txt_record(&[("id", &"x".repeat(300))]).is_none());
    }
}
