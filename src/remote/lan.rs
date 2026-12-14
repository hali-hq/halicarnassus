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

/// A network adapter on Windows, as `GetAdaptersAddresses` gives it.
#[cfg(any(windows, test))]
#[derive(Clone, Debug)]
struct Adapter {
    /// Its friendly name ("Wi-Fi", "Ethernet 2").
    name: String,
    up: bool,
    kind: AdapterKind,
    gateway: bool,
    /// Its unicast addresses, each with whether it's preferred (not
    /// tentative, duplicate or deprecated).
    addresses: Vec<(IpAddr, bool)>,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdapterKind {
    Ethernet,
    Wifi,
    Other,
}

/// The `(adapter, address)` pairs [`choose`] picks from, in Windows' order
/// (by route metric), those of adapters with a gateway first. Hyper-V, WSL
/// and Docker adapters are up, Ethernet and private too, but have no
/// gateway: Ethernet without one is left out. Wi-Fi without one stays, last
/// (a network without a router).
#[cfg(any(windows, test))]
fn usable(adapters: &[Adapter]) -> Vec<(String, IpAddr)> {
    let kept = |a: &&Adapter| a.up && a.kind != AdapterKind::Other;
    let with_gateway = adapters.iter().filter(kept).filter(|a| a.gateway);
    let wifi_without =
        adapters.iter().filter(kept).filter(|a| !a.gateway && a.kind == AdapterKind::Wifi);
    with_gateway
        .chain(wifi_without)
        .flat_map(|a| {
            a.addresses
                .iter()
                .filter(|(_, preferred)| *preferred)
                .map(|(ip, _)| (a.name.clone(), *ip))
        })
        .collect()
}

#[cfg(windows)]
fn interfaces() -> Vec<(String, IpAddr)> {
    usable(&adapters::list())
}

#[cfg(windows)]
mod adapters {
    use std::net::IpAddr;

    use windows_sys::Win32::{
        Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS},
        NetworkManagement::{
            IpHelper::{
                GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
                GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IF_TYPE_ETHERNET_CSMACD,
                IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH,
            },
            Ndis::IfOperStatusUp,
        },
        Networking::WinSock::{
            AF_INET, AF_INET6, AF_UNSPEC, IpDadStatePreferred, SOCKADDR_IN, SOCKADDR_IN6,
            SOCKET_ADDRESS,
        },
    };

    use super::{Adapter, AdapterKind};

    /// The adapters, in the order Windows gives them; empty if it can't.
    pub(super) fn list() -> Vec<Adapter> {
        let flags = GAA_FLAG_INCLUDE_GATEWAYS
            | GAA_FLAG_SKIP_ANYCAST
            | GAA_FLAG_SKIP_MULTICAST
            | GAA_FLAG_SKIP_DNS_SERVER;
        // 15 KB, as Microsoft suggests, in `u64`s for the structs'
        // alignment; grown if Windows asks for more (adapters can come
        // between two calls, hence a few tries).
        let mut buf: Vec<u64> = vec![0; 15 * 1024 / 8];
        for _ in 0..3 {
            let mut size = u32::try_from(buf.len() * 8).unwrap_or(u32::MAX);
            let first = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
            // SAFETY: `first` points at `size` writable bytes, aligned for
            // the struct; Windows writes the list there (or the size it
            // needs to `size`).
            let result = unsafe {
                GetAdaptersAddresses(
                    u32::from(AF_UNSPEC),
                    flags,
                    std::ptr::null(),
                    first,
                    &raw mut size,
                )
            };
            if result == ERROR_BUFFER_OVERFLOW {
                buf = vec![0; usize::try_from(size).unwrap_or(0).div_ceil(8)];
                continue;
            }
            if result != ERROR_SUCCESS {
                log!("[remote] couldn't list the network adapters: error {result}");
                return Vec::new();
            }
            // SAFETY: on success the buffer starts with the list's first
            // node, all of it inside `buf`, which outlives this.
            return unsafe { read(first) };
        }
        Vec::new()
    }

    /// The list `GetAdaptersAddresses` filled in, from `next`.
    ///
    /// # Safety
    ///
    /// `next` is null or the first node of a list it filled in, alive for
    /// this call.
    unsafe fn read(mut next: *const IP_ADAPTER_ADDRESSES_LH) -> Vec<Adapter> {
        let mut out = Vec::new();
        while !next.is_null() {
            // SAFETY: a node of the list (the caller's promise).
            let a = unsafe { &*next };
            next = a.Next;
            let kind = match a.IfType {
                IF_TYPE_ETHERNET_CSMACD => AdapterKind::Ethernet,
                IF_TYPE_IEEE80211 => AdapterKind::Wifi,
                _ => AdapterKind::Other,
            };
            let mut addresses = Vec::new();
            let mut unicast = a.FirstUnicastAddress.cast_const();
            while !unicast.is_null() {
                // SAFETY: a node of the adapter's unicast list, in the
                // same buffer.
                let u = unsafe { &*unicast };
                unicast = u.Next;
                // SAFETY: the address the node holds, in the same buffer.
                if let Some(ip) = unsafe { ip_of(&u.Address) } {
                    addresses.push((ip, u.DadState == IpDadStatePreferred));
                }
            }
            out.push(Adapter {
                // SAFETY: a NUL-terminated wide string in the same buffer.
                name: unsafe { wide(a.FriendlyName) },
                up: a.OperStatus == IfOperStatusUp,
                kind,
                gateway: !a.FirstGatewayAddress.is_null(),
                addresses,
            });
        }
        out
    }

    /// The IP address in `address`, if it's IPv4 or IPv6.
    ///
    /// # Safety
    ///
    /// `address` points at a `sockaddr` of `iSockaddrLength` bytes, or
    /// null.
    unsafe fn ip_of(address: &SOCKET_ADDRESS) -> Option<IpAddr> {
        let sa = address.lpSockaddr;
        let len = usize::try_from(address.iSockaddrLength).ok()?;
        if sa.is_null() {
            return None;
        }
        // SAFETY: a `sockaddr` (the caller's promise): its family first.
        match unsafe { (*sa).sa_family } {
            AF_INET if len >= size_of::<SOCKADDR_IN>() => {
                // SAFETY: `AF_INET`, long enough: a `sockaddr_in`.
                let sin = unsafe { &*sa.cast::<SOCKADDR_IN>() };
                // SAFETY: every bit pattern is valid bytes.
                let b = unsafe { sin.sin_addr.S_un.S_un_b };
                Some(IpAddr::from([b.s_b1, b.s_b2, b.s_b3, b.s_b4]))
            }
            AF_INET6 if len >= size_of::<SOCKADDR_IN6>() => {
                // SAFETY: `AF_INET6`, long enough: a `sockaddr_in6`.
                let sin6 = unsafe { &*sa.cast::<SOCKADDR_IN6>() };
                // SAFETY: every bit pattern is valid bytes.
                Some(IpAddr::from(unsafe { sin6.sin6_addr.u.Byte }))
            }
            _ => None,
        }
    }

    /// A NUL-terminated wide string, or "" for null.
    ///
    /// # Safety
    ///
    /// `text` is null or NUL-terminated and readable to its end.
    unsafe fn wide(text: *const u16) -> String {
        if text.is_null() {
            return String::new();
        }
        let mut len = 0;
        // SAFETY: NUL-terminated (the caller's promise): read up to it.
        while unsafe { *text.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` units, all read above.
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) })
    }
}

/// The up, non-loopback interfaces' addresses (`getifaddrs`).
#[cfg(unix)]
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

/// The value of `key` in a TXT record (`key=value` strings, each prefixed
/// with its length). `None` if it's not there, or the record is malformed.
#[cfg(any(target_os = "macos", test))]
pub fn txt_value(txt: &[u8], key: &str) -> Option<String> {
    let mut rest = txt;
    while let Some((&len, tail)) = rest.split_first() {
        let entry = tail.get(..usize::from(len))?;
        rest = &tail[usize::from(len)..];
        if let Some(value) = entry.strip_prefix(key.as_bytes()).and_then(|v| v.strip_prefix(b"=")) {
            return String::from_utf8(value.to_vec()).ok();
        }
    }
    None
}

/// Whether an address is one Tailscale gives this computer: CGNAT IPv4
/// (`100.64.0.0/10`) or its own IPv6 range, on a tunnel.
#[cfg(any(target_os = "macos", test))]
fn tailscale_addr(name: &str, ip: &IpAddr) -> bool {
    tunnel(name)
        && match ip {
            IpAddr::V4(ip) => ip.octets()[0] == 100 && (ip.octets()[1] & 0xc0) == 64,
            IpAddr::V6(ip) => tailscale_v6(ip),
        }
}

/// Whether Tailscale is up here: a tunnel has one of its addresses. (For
/// the network monitor, which only the Mac has.)
#[cfg(target_os = "macos")]
pub fn tailscale_up() -> bool {
    interfaces().iter().any(|(name, ip)| tailscale_addr(name, ip))
}

pub use bonjour::{Advertisement, Browser};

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

    type BrowseReply = extern "C" fn(
        sd_ref: DnsServiceRef,
        flags: u32,
        interface_index: u32,
        error: i32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        context: *mut c_void,
    );
    type ResolveReply = extern "C" fn(
        sd_ref: DnsServiceRef,
        flags: u32,
        interface_index: u32,
        error: i32,
        fullname: *const c_char,
        host_target: *const c_char,
        port: u16,
        txt_len: u16,
        txt: *const u8,
        context: *mut c_void,
    );
    type AddrReply = extern "C" fn(
        sd_ref: DnsServiceRef,
        flags: u32,
        interface_index: u32,
        error: i32,
        hostname: *const c_char,
        address: *const libc::sockaddr,
        ttl: u32,
        context: *mut c_void,
    );

    /// `kDNSServiceFlagsAdd`: an answer that came, not one that went.
    const FLAG_ADD: u32 = 0x2;
    /// `kDNSServiceFlagsShareConnection`: on the browser's one connection.
    const FLAG_SHARE: u32 = 0x4000;
    /// `kDNSServiceProtocol_IPv4 | kDNSServiceProtocol_IPv6`.
    const BOTH_PROTOCOLS: u32 = 0x3;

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
        fn DNSServiceCreateConnection(sd_ref: *mut DnsServiceRef) -> i32;
        fn DNSServiceBrowse(
            sd_ref: *mut DnsServiceRef,
            flags: u32,
            interface_index: u32,
            regtype: *const c_char,
            domain: *const c_char,
            callback: Option<BrowseReply>,
            context: *mut c_void,
        ) -> i32;
        fn DNSServiceResolve(
            sd_ref: *mut DnsServiceRef,
            flags: u32,
            interface_index: u32,
            name: *const c_char,
            regtype: *const c_char,
            domain: *const c_char,
            callback: Option<ResolveReply>,
            context: *mut c_void,
        ) -> i32;
        fn DNSServiceGetAddrInfo(
            sd_ref: *mut DnsServiceRef,
            flags: u32,
            interface_index: u32,
            protocol: u32,
            hostname: *const c_char,
            callback: Option<AddrReply>,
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

    /// A primary ref, owned: an advertisement's registration, or the
    /// browser's shared connection. Deallocated (deregistering the service,
    /// or closing the connection) when dropped, exactly once.
    struct Ref(DnsServiceRef);

    // SAFETY: `dns_sd` refs aren't thread-safe but may move between threads:
    // each is used by one thread at a time. A registration is made on the
    // caller's thread, then only processed and dropped by the serving thread
    // (or dropped unused); the browser's connection never leaves its thread.
    unsafe impl Send for Ref {}

    impl Drop for Ref {
        fn drop(&mut self) {
            // SAFETY: a live primary ref from a successful
            // `DNSServiceRegister` or `DNSServiceCreateConnection`, owned by
            // this value alone and freed only here. Deallocating a shared
            // connection frees every subordinate ref made on it too, so no
            // [`Child`] may outlive it: [`browse`] drops them all first.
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
                    "Bonjour isn't answering, so other devices can't find this device by name. Turn \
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

    /// Browsing for computers that advertise the remote service, until
    /// dropped: a thread waits on mDNSResponder's socket (one connection
    /// shared by every query) and on a pipe to be told to stop. Each
    /// instance found is resolved (its TXT id and port) and its host's
    /// addresses looked up; `report(id, Some(addr))` says where a computer
    /// is, `report(id, None)` that it's gone. If the daemon goes away it
    /// starts again with backoff ([`super::retry_delay`]).
    pub struct Browser {
        wake: Option<PipeWriter>,
        thread: Option<JoinHandle<()>>,
    }

    /// Where answers go: `(computer id, Some(address) or None)`.
    type Report = std::sync::Arc<dyn Fn(String, Option<String>) + Send + Sync>;

    impl Browser {
        /// `report` runs on the browser's thread, from inside the daemon's
        /// callbacks: it mustn't panic (that aborts) or block.
        pub fn start(
            report: impl Fn(String, Option<String>) + Send + Sync + 'static,
        ) -> Result<Self, String> {
            let report: Report = std::sync::Arc::new(report);
            let (wake_rx, wake_tx) =
                std::io::pipe().map_err(|err| format!("Couldn't start Bonjour: {err}"))?;
            let thread = std::thread::Builder::new()
                .name("computers-bonjour".into())
                .spawn(move || browse_until_stopped(&report, &wake_rx))
                .map_err(|err| format!("Couldn't start Bonjour: {err}"))?;
            Ok(Browser { wake: Some(wake_tx), thread: Some(thread) })
        }
    }

    impl Drop for Browser {
        fn drop(&mut self) {
            if let Some(mut wake) = self.wake.take() {
                let _ = std::io::Write::write_all(&mut wake, &[1]);
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn browse_until_stopped(report: &Report, wake: &PipeReader) {
        let mut tries = 0;
        loop {
            match browse(report, wake) {
                Ok(Woke::Stop) => return,
                Ok(Woke::Daemon) => tries = 0,
                Err(err) => log!("[computers] {err}"),
            }
            let Some(delay) = super::retry_delay(tries) else {
                log!("[computers] Bonjour isn't answering: not looking for computers nearby");
                let _ = wait(None, wake, None);
                return;
            };
            tries += 1;
            if let Ok(false) = wait(None, wake, Some(delay)) {
                return;
            }
        }
    }

    /// One query a computer found needs: its own ref on the shared
    /// connection, deallocated when dropped. Must be dropped before the
    /// connection ([`browse`]'s order guarantees it).
    struct Child(DnsServiceRef);

    impl Drop for Child {
        fn drop(&mut self) {
            // SAFETY: a live subordinate ref of the browser's connection,
            // which is still alive (children go first), owned by this value
            // alone. It may be dropped from a callback of the connection
            // (another query's, or its own): the client library finds each
            // reply's query by id, so replies for a freed one are dropped and
            // its context is never reached. Never from an error callback:
            // those run for every subordinate in turn (see `browsed`).
            unsafe { DNSServiceRefDeallocate(self.0) };
        }
    }

    /// What the browser knows: one per browse session, owned through a
    /// raw pointer (the browse callback's context) by [`browse`].
    struct Browsing {
        report: Report,
        main: DnsServiceRef,
        /// By instance name and interface: what's being looked up for each.
        /// Owned (`Box::into_raw`): each is its own queries' context.
        found: std::collections::HashMap<(Vec<u8>, u32), *mut Instance>,
    }

    /// An advertised instance on one interface.
    struct Instance {
        report: Report,
        main: DnsServiceRef,
        interface: u32,
        resolve: Option<Child>,
        addresses: Option<Child>,
        /// Its TXT id, once resolved (and well formed).
        id: Option<String>,
        port: u16,
        /// The address last reported for it.
        reported: Option<String>,
    }

    impl Instance {
        fn gone(&mut self) {
            self.addresses = None;
            self.resolve = None;
            if let (Some(id), Some(_)) = (&self.id, self.reported.take()) {
                (self.report)(id.clone(), None);
            }
        }
    }

    /// Browse on a new connection until told to stop or the daemon goes.
    ///
    /// The order of what's dropped at the end matters for soundness: the
    /// browse query, then every instance (each drops its queries), then the
    /// connection. A query outliving the connection would be freed twice.
    /// Keep every return after the queries are made going through the end.
    fn browse(report: &Report, wake: &PipeReader) -> Result<Woke, String> {
        let mut main: DnsServiceRef = std::ptr::null_mut();
        // SAFETY: `main` gets a connection ref we own on success.
        let error = unsafe { DNSServiceCreateConnection(&raw mut main) };
        if error != 0 || main.is_null() {
            return Err(format!("Couldn't reach Bonjour ({error})."));
        }
        let connection = Ref(main);
        let browsing = Box::into_raw(Box::new(Browsing {
            report: report.clone(),
            main,
            found: std::collections::HashMap::new(),
        }));
        let regtype = CString::new(hal_remote_proto::MDNS_SERVICE).unwrap_or_default();
        let mut browse_ref = main;
        // SAFETY: a live connection ref (copied into `browse_ref` as the
        // shared-connection flag asks); a valid C string the daemon
        // copies; the callback has `DNSServiceBrowseReply`'s signature and
        // is called only from `DNSServiceProcessResult` below, on this
        // thread, while `browsing` (its context) lives.
        let error = unsafe {
            DNSServiceBrowse(
                &raw mut browse_ref,
                FLAG_SHARE,
                0,
                regtype.as_ptr(),
                std::ptr::null(),
                Some(browsed),
                browsing.cast(),
            )
        };
        let result = if error == 0 {
            let _browse = Child(browse_ref);
            Ok(answer(&connection, wake))
        } else {
            Err(format!("Couldn't browse with Bonjour ({error})."))
        };
        // SAFETY: made above with `Box::into_raw` and freed once, here,
        // after the last `DNSServiceProcessResult` (no callback runs now).
        let mut browsing = unsafe { Box::from_raw(browsing) };
        for (_, instance) in browsing.found.drain() {
            // SAFETY: each made with `Box::into_raw` and owned by the map.
            let mut instance = unsafe { Box::from_raw(instance) };
            instance.gone();
        }
        // Children are gone: the connection can go.
        drop(connection);
        result
    }

    /// A C string the daemon passed, as bytes (empty if null).
    fn bytes(text: *const c_char) -> Vec<u8> {
        if text.is_null() {
            return Vec::new();
        }
        // SAFETY: a non-null NUL-terminated string the daemon passed,
        // valid for the callback.
        unsafe { CStr::from_ptr(text) }.to_bytes().to_vec()
    }

    extern "C" fn browsed(
        _sd_ref: DnsServiceRef,
        flags: u32,
        interface: u32,
        error: i32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        context: *mut c_void,
    ) {
        // On an error (the daemon went away) the library calls back for
        // every query on the connection in turn: this must stay first, as
        // freeing a query from an error callback would free one it's
        // about to call.
        if error != 0 || name.is_null() || context.is_null() {
            return;
        }
        // SAFETY: the context is the `Browsing` [`browse`] owns; callbacks
        // run one at a time on its thread, inside `DNSServiceProcessResult`,
        // while nothing else holds a reference to it.
        let browsing = unsafe { &mut *context.cast::<Browsing>() };
        let key = (bytes(name), interface);
        if let Some(old) = browsing.found.remove(&key) {
            // SAFETY: made with `Box::into_raw`, owned by the map, removed
            // from it: freed once. Its queries go with it.
            let mut old = unsafe { Box::from_raw(old) };
            old.gone();
        }
        if flags & FLAG_ADD == 0 {
            return;
        }
        let instance = Box::into_raw(Box::new(Instance {
            report: browsing.report.clone(),
            main: browsing.main,
            interface,
            resolve: None,
            addresses: None,
            id: None,
            port: 0,
            reported: None,
        }));
        let mut resolve_ref = browsing.main;
        // SAFETY: the live connection; the name, type and domain are the
        // daemon's own strings for this call (it copies them); the callback
        // has `DNSServiceResolveReply`'s signature, and its context (the
        // instance) lives until its ref is deallocated.
        let error = unsafe {
            DNSServiceResolve(
                &raw mut resolve_ref,
                FLAG_SHARE,
                interface,
                name,
                regtype,
                domain,
                Some(resolved),
                instance.cast(),
            )
        };
        if error == 0 {
            // SAFETY: the instance just made, not yet shared with anything
            // but its resolve query, which can't run until we return.
            unsafe { (*instance).resolve = Some(Child(resolve_ref)) };
            browsing.found.insert(key, instance);
        } else {
            // SAFETY: made above, never stored: freed once.
            drop(unsafe { Box::from_raw(instance) });
        }
    }

    extern "C" fn resolved(
        _sd_ref: DnsServiceRef,
        _flags: u32,
        _interface: u32,
        error: i32,
        _fullname: *const c_char,
        host_target: *const c_char,
        port: u16,
        txt_len: u16,
        txt: *const u8,
        context: *mut c_void,
    ) {
        // On an error (the daemon went away) the library calls back for
        // every query on the connection in turn: this must stay first, as
        // freeing a query from an error callback would free one it's
        // about to call.
        if error != 0 || host_target.is_null() || context.is_null() {
            return;
        }
        // SAFETY: the context is a live `Instance` (its queries are dropped
        // before it is), reached only from callbacks on the browser's
        // thread, one at a time.
        let instance = unsafe { &mut *context.cast::<Instance>() };
        let txt = if txt.is_null() {
            &[][..]
        } else {
            // SAFETY: the daemon's TXT record, `txt_len` bytes, valid for the call.
            unsafe { std::slice::from_raw_parts(txt, usize::from(txt_len)) }
        };
        let id = super::txt_value(txt, hal_remote_proto::MDNS_ID_KEY)
            .filter(|id| hal_remote_proto::mac_id_ok(id));
        if id != instance.id {
            // Another computer (or none) now: the old one's address goes.
            instance.addresses = None;
            if let (Some(old), Some(_)) = (&instance.id, instance.reported.take()) {
                (instance.report)(old.clone(), None);
            }
            instance.id = id;
        }
        instance.port = u16::from_be(port);
        if instance.id.is_none() {
            return;
        }
        // Look its host's addresses up afresh.
        instance.addresses = None;
        let mut addr_ref = instance.main;
        // SAFETY: the live connection; the host name is the daemon's string
        // for this call (it copies it); the callback has
        // `DNSServiceGetAddrInfoReply`'s signature, and its context (the
        // instance) lives until this ref is deallocated.
        let error = unsafe {
            DNSServiceGetAddrInfo(
                &raw mut addr_ref,
                FLAG_SHARE,
                instance.interface,
                BOTH_PROTOCOLS,
                host_target,
                Some(addressed),
                context,
            )
        };
        if error == 0 {
            instance.addresses = Some(Child(addr_ref));
        }
    }

    extern "C" fn addressed(
        _sd_ref: DnsServiceRef,
        flags: u32,
        _interface: u32,
        error: i32,
        _hostname: *const c_char,
        address: *const libc::sockaddr,
        _ttl: u32,
        context: *mut c_void,
    ) {
        // On an error (the daemon went away) the library calls back for
        // every query on the connection in turn: this must stay first, as
        // freeing a query from an error callback would free one it's
        // about to call.
        if error != 0 || address.is_null() || context.is_null() {
            return;
        }
        // SAFETY: as in `resolved`.
        let instance = unsafe { &mut *context.cast::<Instance>() };
        // SAFETY: a non-null `sockaddr` the daemon passed, valid for the
        // call; its family says which struct it is.
        let ip = match i32::from(unsafe { (*address).sa_family }) {
            libc::AF_INET => {
                // SAFETY: `AF_INET`: a `sockaddr_in`.
                let sin = unsafe { &*address.cast::<libc::sockaddr_in>() };
                std::net::IpAddr::from(u32::from_be(sin.sin_addr.s_addr).to_be_bytes())
            }
            libc::AF_INET6 => {
                // SAFETY: `AF_INET6`: a `sockaddr_in6`.
                let sin6 = unsafe { &*address.cast::<libc::sockaddr_in6>() };
                std::net::IpAddr::from(sin6.sin6_addr.s6_addr)
            }
            _ => return,
        };
        let Some(id) = instance.id.clone() else { return };
        let addr = std::net::SocketAddr::new(ip, instance.port).to_string();
        if !hal_remote_proto::lan_addr_ok(&addr) {
            return;
        }
        if flags & FLAG_ADD == 0 {
            if instance.reported.as_deref() == Some(addr.as_str()) {
                instance.reported = None;
                (instance.report)(id, None);
            }
            return;
        }
        // IPv4 first: an IPv6 address doesn't replace one.
        let have_v4 = instance.reported.as_deref().is_some_and(|r| !r.starts_with('['));
        if instance.reported.as_deref() == Some(addr.as_str()) || (have_v4 && ip.is_ipv6()) {
            return;
        }
        instance.reported = Some(addr.clone());
        (instance.report)(id, Some(addr));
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
    /// No browsing off the Mac: a paired computer is reached at the address
    /// its link (or its last welcome) gave.
    pub struct Browser;

    impl Browser {
        pub fn start(
            _: impl Fn(String, Option<String>) + Send + Sync + 'static,
        ) -> Result<Self, String> {
            Ok(Browser)
        }
    }

    #[cfg(any(target_os = "linux", windows))]
    pub use super::mdns::Advertisement;

    /// No Bonjour here: the link's address is the only way in.
    #[cfg(not(any(target_os = "linux", windows)))]
    pub struct Advertisement;

    #[cfg(not(any(target_os = "linux", windows)))]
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

/// mDNS advertising where there's no Bonjour daemon to ask (a Linux
/// server, Windows), with `mdns-sd`: its own thread answers queries on
/// port 5353 (sharing it, on Windows, with the DNS Client service) and
/// announces the service, with every interface's addresses. The Mac uses
/// mDNSResponder instead (`bonjour`); this builds there for a test.
#[cfg(any(target_os = "linux", windows, test))]
mod mdns {
    use mdns_sd::{ServiceDaemon, ServiceInfo};

    /// How often (seconds) the daemon looks at the interfaces' addresses,
    /// to announce new ones: its default is 5, which wakes a server that
    /// should be idle. A move to another address is rare on a server, and
    /// the link's address (or Tailscale) still works meanwhile.
    const ADDRESS_CHECK_SECS: u32 = 60;

    /// The service, advertised until dropped.
    pub struct Advertisement {
        daemon: ServiceDaemon,
        fullname: String,
    }

    impl Advertisement {
        /// Advertise `name` as `regtype` (`_x._tcp`) on `port`, with `txt`
        /// (as [`super::txt_record`] makes it). `notify` is never called:
        /// the daemon is ours, so it can't go away under us.
        pub fn register(
            name: &str,
            regtype: &str,
            port: u16,
            txt: &[u8],
            _notify: impl Fn(Option<String>) + Send + 'static,
        ) -> Result<Self, String> {
            let fail =
                |err: mdns_sd::Error| format!("Couldn't advertise on the local network: {err}");
            let entries = super::txt_entries(txt);
            let properties: Vec<(&str, &str)> =
                entries.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let host = format!("{}.local.", host_label(&super::super::server::host_name()));
            let info = ServiceInfo::new(
                &format!("{regtype}.local."),
                name,
                &host,
                (),
                port,
                properties.as_slice(),
            )
            .map_err(fail)?
            .enable_addr_auto();
            let fullname = info.get_fullname().to_owned();
            let daemon = ServiceDaemon::new().map_err(fail)?;
            let _ = daemon.set_ip_check_interval(ADDRESS_CHECK_SECS);
            daemon.register(info).map_err(fail)?;
            log!("[remote] advertised on the local network as “{name}” (mDNS)");
            Ok(Advertisement { daemon, fullname })
        }
    }

    impl Drop for Advertisement {
        fn drop(&mut self) {
            // Says goodbye on the network, then stops the daemon's thread.
            if let Ok(done) = self.daemon.unregister(&self.fullname) {
                let _ = done.recv_timeout(std::time::Duration::from_secs(2));
            }
            if let Ok(done) = self.daemon.shutdown() {
                let _ = done.recv_timeout(std::time::Duration::from_secs(2));
            }
        }
    }

    /// A host name as one DNS label: lowercase letters, digits and `-`.
    pub(super) fn host_label(name: &str) -> String {
        let label: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
            .collect();
        let label = label.trim_matches('-');
        let label: String = label.chars().take(63).collect();
        if label.is_empty() { "halicarnassus".to_owned() } else { label }
    }
}

/// A TXT record's `key=value` entries (as [`txt_record`] makes them).
#[cfg(any(target_os = "linux", windows, test))]
fn txt_entries(txt: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = txt;
    while let Some((&len, tail)) = rest.split_first() {
        let Some(entry) = tail.get(..usize::from(len)) else { break };
        rest = &tail[usize::from(len)..];
        let entry = String::from_utf8_lossy(entry);
        if let Some((key, value)) = entry.split_once('=') {
            out.push((key.to_owned(), value.to_owned()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(name: &str, ip: &str) -> (String, IpAddr) {
        (name.into(), ip.parse().unwrap())
    }

    fn adapter(name: &str, kind: AdapterKind, gateway: bool, ips: &[&str]) -> Adapter {
        Adapter {
            name: name.into(),
            up: true,
            kind,
            gateway,
            addresses: ips.iter().map(|ip| (ip.parse().unwrap(), true)).collect(),
        }
    }

    fn pick(adapters: &[Adapter]) -> Option<IpAddr> {
        choose(&usable(adapters))
    }

    #[test]
    fn windows_offers_the_real_network_not_wsl_or_docker() {
        use AdapterKind::{Ethernet, Other, Wifi};
        let wsl = adapter("vEthernet (WSL)", Ethernet, false, &["172.24.80.1"]);
        let docker = adapter("vEthernet (Default Switch)", Ethernet, false, &["172.30.0.1"]);
        let tailscale = adapter("Tailscale", Other, false, &["100.101.102.103"]);
        // WSL alone (offline): nothing to give a phone.
        assert_eq!(pick(&[wsl.clone(), docker.clone(), tailscale.clone()]), None);
        // Wi-Fi with a router, even after WSL in Windows' list.
        let wifi = adapter("Wi-Fi", Wifi, true, &["fd12::5", "192.168.1.20"]);
        let all = [wsl.clone(), wifi.clone(), docker, tailscale];
        assert_eq!(pick(&all), Some("192.168.1.20".parse().unwrap()));
        // Wi-Fi without a router (a phone's hotspot without internet): still
        // offered, after any adapter with one.
        let bare = adapter("Wi-Fi", Wifi, false, &["192.168.137.5"]);
        assert_eq!(pick(&[wsl.clone(), bare.clone()]), Some("192.168.137.5".parse().unwrap()));
        let wired = adapter("Ethernet", Ethernet, true, &["10.0.0.7"]);
        assert_eq!(pick(&[bare, wired]), Some("10.0.0.7".parse().unwrap()));
        // Down, or not Wi-Fi or Ethernet: left out.
        let mut down = wifi;
        down.up = false;
        let vpn = adapter("VPN", Other, true, &["10.8.0.2"]);
        assert_eq!(pick(&[down, vpn, wsl]), None);
    }

    #[test]
    fn windows_keeps_its_own_order_and_preferred_addresses() {
        use AdapterKind::{Ethernet, Wifi};
        // Windows lists adapters by route metric: the first wins, whichever
        // kind or name.
        let wifi = adapter("Wi-Fi", Wifi, true, &["192.168.1.20"]);
        let wired = adapter("Ethernet 2", Ethernet, true, &["10.0.0.7"]);
        assert_eq!(pick(&[wifi.clone(), wired.clone()]), Some("192.168.1.20".parse().unwrap()));
        assert_eq!(pick(&[wired, wifi.clone()]), Some("10.0.0.7".parse().unwrap()));
        // A tentative or duplicate address isn't one yet.
        let mut tentative = wifi;
        tentative.addresses =
            vec![("192.168.1.21".parse().unwrap(), false), ("fd12::5".parse().unwrap(), true)];
        assert_eq!(pick(&[tentative.clone()]), Some("fd12::5".parse().unwrap()));
        assert_eq!(usable(&[tentative]), [at("Wi-Fi", "fd12::5")]);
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
    fn txt_values_are_read_back() {
        let txt = txt_record(&[("v", "1"), ("id", "0123456789abcdef")]).unwrap();
        assert_eq!(txt_value(&txt, "id").as_deref(), Some("0123456789abcdef"));
        assert_eq!(txt_value(&txt, "v").as_deref(), Some("1"));
        assert_eq!(txt_value(&txt, "x"), None);
        assert_eq!(txt_value(b"\x09id=01", "id"), None, "a length past the end");
        assert_eq!(txt_value(b"", "id"), None);
    }

    #[test]
    fn mdns_names_and_entries() {
        assert_eq!(mdns::host_label("Ada's Server"), "ada-s-server");
        assert_eq!(mdns::host_label("---"), "halicarnassus");
        let txt = txt_record(&[("id", "0123456789abcdef"), ("v", "1")]).unwrap();
        assert_eq!(
            txt_entries(&txt),
            [("id".to_owned(), "0123456789abcdef".to_owned()), ("v".to_owned(), "1".to_owned())]
        );
    }

    /// What `mdns-sd` advertises (as a Linux server does), Bonjour's
    /// browser finds, with its id and a local address. Ignored: it
    /// announces a service on the network this machine is on (run it by
    /// hand: `cargo test --bin halicarnassus a_linux_servers_advertisement
    /// -- --ignored`).
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "announces on the local network"]
    fn a_linux_servers_advertisement_is_found_by_the_browser() {
        let id = "fedcba9876543210";
        let txt = txt_record(&[(hal_remote_proto::MDNS_ID_KEY, id)]).unwrap();
        let ad = mdns::Advertisement::register(
            "Hali on mdns test",
            hal_remote_proto::MDNS_SERVICE,
            47999,
            &txt,
            |_| {},
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let browser = Browser::start(move |server, addr| {
            let _ = tx.send((server, addr));
        })
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut found = None;
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            match rx.recv_timeout(left) {
                Ok((server, Some(addr))) if server == id => {
                    found = Some(addr);
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let addr = found.expect("the browser found it");
        assert!(addr.ends_with(":47999") && hal_remote_proto::lan_addr_ok(&addr), "{addr}");
        drop(ad);
        drop(browser);
    }

    #[test]
    fn tailscale_addresses_are_told_apart() {
        assert!(tailscale_addr("utun4", &"100.101.1.2".parse().unwrap()));
        assert!(tailscale_addr("utun4", &"fd7a:115c:a1e0::9".parse().unwrap()));
        assert!(!tailscale_addr("en0", &"100.101.1.2".parse().unwrap()));
        assert!(!tailscale_addr("utun4", &"100.128.0.1".parse().unwrap()));
        assert!(!tailscale_addr("utun4", &"10.0.0.1".parse().unwrap()));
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
