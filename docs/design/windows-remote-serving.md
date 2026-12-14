# Serving remote access from Windows

Status: design, revised after the design challenge (2026-12-13). Follows `windows-desktop.md`, which
left "serving remote access *from* Windows" out of the first version.

## Goal

A phone (or another computer) pairs with a Windows PC and uses it as it uses a
Mac: over Tailscale and over the local network. Same protocol, same pairing,
same Noise channel, same limits. Nothing in `hal-remote-proto`, the phone apps
or the persisted formats changes.

Out of scope: browsing for other computers *from* Windows (it already connects
to a paired Mac or Linux server by address), the browser pane, Windows on ARM.

## What stops it today

| Where | Today on Windows |
|---|---|
| `Server::start` (`src/remote/server.rs`) | returns "isn't supported on Windows yet" first thing |
| `wait_for` (accept loop) | stub: returns `false`, so the loop would end at once |
| `Server.wake` | a `std::io::pipe`, which `poll` can wait on but Winsock can't |
| `Listen::Unix` / `bind_unix` | stub; Tailscale can't proxy to `unix:` on Windows anyway |
| `lan::interfaces` | empty: no address for the pairing link |
| `bonjour::Advertisement` | no-op (Linux uses `mdns-sd`) |
| `netwatch::Watch` | no-op off the Mac (Linux too) |
| `tailscale::cli` | looks only at Mac and Homebrew paths, and `tailscale` without `.exe` |
| `server::host_name` | runs `/usr/sbin/scutil`, then `/bin/hostname`: falls back to "Computer" |
| server tests | `#[cfg(unix)]` (#530) |

Everything above the socket (handshake, pairing, `Outbox`, budgets, timeouts,
`lan_peer_ok`, the Tailscale login check) is plain `std` and already builds.

## Research findings that shape the design

1. **Tailscale can't proxy to a Unix socket on Windows.** `tailscale serve
   unix:<path>` errors there (its own tests expect it to). So Windows always
   uses the existing `Listen::Tcp` path: `127.0.0.1:<free port>` behind the
   random `PathSecret` prefix, which already guards against other local users
   posing as `tailscale serve`. No new listener kind.
2. **`[::]` is IPv6-only on Windows.** `IPV6_V6ONLY` defaults to on, unlike
   macOS and Linux. `TcpListener::bind("[::]:p")` would refuse every IPv4
   phone. The option must be cleared *before* `bind`, so std's
   `TcpListener::bind` can't do it: build the socket with `socket2` (already
   in the tree through `mio`), `set_only_v6(false)`, bind, listen, convert to
   `TcpListener`.
3. **Waking the accept loop.** Winsock's `WSAPoll` waits on sockets only, not
   pipes. A listening socket reports a pending connection as `POLLRDNORM`.
   `WSAEventSelect` would also work, but it makes accepted sockets inherit the
   event selection, and they can't go back to blocking until it's cleared: more
   traps for no gain.
4. **Receive timeouts on Windows.** `shutdown` disables later receives but
   doesn't promise to cancel a pending one. Every read has a timeout, so the
   worst case is a reader that holds its slot until the idle timeout (up to
   540 s for a notifications-only phone). And Microsoft says a connection whose
   blocking receive timed out (`SO_RCVTIMEO`) is in an indeterminate state and
   should be closed, yet the pairing wait reads with a 250 ms timeout over and
   over on the same socket (`ReadHalf::waiting`, `pair`).
5. **Choosing the LAN address.** Windows adapters have GUID names and friendly
   names ("Wi-Fi", "Ethernet"), not `en0`. Hyper-V/WSL ("vEthernet (WSL)") and
   Docker adapters are up, Ethernet-typed and have private addresses, so they
   would win a naive pick. *Has a default gateway* filters them out, though a
   router-less Wi-Fi network has none either. `GetAdaptersAddresses` with
   `GAA_FLAG_INCLUDE_GATEWAYS` gives type, status and gateways, and on
   Windows 10+ already returns adapters in route-metric order.
6. **mDNS.** `mdns-sd` supports Windows; Windows' DNS Client (and Chrome,
   Teams, Edge) already hold UDP 5353, and sharing it works because they all
   use address reuse. The native alternative, `DnsServiceRegister` (Windows
   10+, `dnsapi`), hands advertising to the system like mDNSResponder on the
   Mac, but it has few users, scattered reliability reports and needs the host
   name and addresses given explicitly.
7. **Windows Firewall.** The first time the app listens on a non-loopback
   address, Windows asks whether to allow it. For an admin, the dialog's
   default allows private networks only; Cancel or a standard user's answer
   creates *block* rules, and the prompt never comes back. New networks are
   **Public** by default on Windows 11. Block rules win over allow rules. So the
   LAN path may silently get no connections, and the Settings text today
   ("allow them") assumes a prompt. Loopback listeners (the Tailscale path) never prompt and
   tailscaled reaches them regardless.

## The plain version

1. **Turn it on.** Drop the `cfg!(windows)` refusal in `Server::start`.
   `Listen::Unix` on Windows returns an error ("Tailscale can't pass
   connections to a socket on Windows"); `Choice::Auto` and `Choice::Unix`
   pick `Listen::Tcp { port: 0, prefix }` on Windows, as the Mac's sandboxed
   Tailscale fallback already does. The socket target stays in `earlier` (it
   never matches anything there).
2. **Wake.** Replace `wake: PipeWriter` with a small `Wake` pair per OS: the
   pipe on Unix (unchanged), and on Windows two `UdpSocket`s on
   `127.0.0.1:0`, each `connect`ed to the other, so the kernel drops datagrams
   from anyone else. `stop` sends one byte; `wait_for` on Windows is the Unix
   one with `WSAPoll` over `[wake, listener]` and a timeout of `-1`. Error-only
   events (`POLLERR`, `POLLHUP`, `POLLNVAL`) on the listener end the loop
   with a log line instead of spinning on `accept`.
3. **Dual-stack LAN listener, Windows only.** On Windows, `Listen::Lan` with
   an IPv6 address binds through `socket2` with `only_v6(false)`, no
   `SO_REUSEADDR` (on Windows it would let us bind over another live
   listener). Unix keeps std's `TcpListener::bind`, which sets
   `SO_REUSEADDR` there and already takes IPv4 on `[::]`. `lan_peer_ok`
   already unmaps `::ffff:a.b.c.d`.
4. **Pairing wait without receive timeouts (Windows).** While waiting for
   Allow, `ReadHalf::read` on Windows first waits for the socket to be
   readable with `WSAPoll` for `PAIR_POLL` (250 ms) and returns
   `WouldBlock` when nothing came, without calling `recv`. The pairing loop
   already treats `WouldBlock` as "look for the answer again", and
   tungstenite keeps partial frames across `WouldBlock`. Any real
   `TimedOut` from `recv` on Windows ends the connection. Unix is unchanged.
   A `Socket::wait_readable(timeout)` method carries it (`TcpStream` only on
   Windows).
5. **Hang-up: `shutdown(Both)`, then `CancelIoEx` on Windows.** No
   `closesocket` on a clone: the reader's and writer's handles would stay
   open, and Rust would own a closed handle. The hang-up test proved that
   `shutdown` does not wake a blocked `recv` on Windows (a silent phone's
   reader waited for the idle timeout). So `hang_up` on Windows also calls
   `CancelIoEx(socket, NULL)`: the clones share one socket object, so this
   cancels the reader's pending `recv` too, and later receives fail at
   once. This is smaller than the planned fallback (a `WSAPoll` wait plus a
   wake per connection).
6. **Interfaces.** `lan::interfaces` on Windows: `GetAdaptersAddresses`
   (`AF_UNSPEC`, gateways included, no multicast/anycast/DNS lists), in the
   order Windows returns them (route metric). Keep adapters that are
   `IfOperStatusUp`, Ethernet or 802.11, and unicast addresses that are
   preferred (not tentative or duplicate). Adapters with a gateway come
   first; a Wi-Fi adapter without one is still offered after them (router-less
   networks), Ethernet without a gateway (Hyper-V, WSL, Docker) never.
   `choose` keeps the first private IPv4, then IPv6, as returned: the names
   it gets don't start with `en`, so every rank ties and `min_by_key` keeps
   Windows' order. No synthetic names, no second sort.
7. **Network changes.** `netwatch::Watch` on Windows:
   `NotifyUnicastIpAddressChange` (`AF_UNSPEC`), its callback sending the
   existing `Inbound::NetworkChanged` through the existing debounce and
   bounded follow-up; `CancelMibChangeNotify2` on drop. The initial
   notification is ignored. Without it, a PC started offline with remote
   access on never notices Tailscale coming up (no listener, so no phone can
   trigger a look), and the LAN address and pairing link stay stale after a
   Wi-Fi change. No timer: the OS calls us.
8. **Advertising.** Widen the Linux `mdns` module to `any(linux, windows)`
   (its inner `cfg(unix)` gates, the `bonjour` stub's `cfg`s and
   `txt_entries` included) and add `mdns-sd` to the Windows dependencies.
   Its address check runs once a minute (`ADDRESS_CHECK_SECS`), as on
   Linux. If it fails, `bind_lan` already logs it and keeps the listener, so
   pairing by the link's address still works.
9. **Tailscale CLI.** `tailscale::cli` on Windows:
   `%ProgramFiles%\\Tailscale\\tailscale.exe`, then `tailscale.exe` on `PATH`.
   `tailscale::run` sets `CREATE_NO_WINDOW` on Windows (the release build
   is a GUI app, so each status check would flash a console otherwise).
   `serve --bg --http=<port> http://127.0.0.1:<port>/<secret>` needs write
   access to Tailscale's prefs but no admin rights (only path handlers do);
   Tailscale's errors are shown as today.
10. **Host name.** `host_name` on Windows:
    `GetComputerNameExW(ComputerNamePhysicalDnsHostname)`, else `COMPUTERNAME`,
    never the Unix commands.
11. **Firewall text.** On Windows, the LAN lines in Settings
    (`plugins/remote/src/access.rs`, `lan_lines`) replace "If a system
    prompt asks about incoming connections, allow them" with: "Windows asks
    whether Halicarnassus may use this network: choose Allow. If you chose
    Cancel, or no phone connects, an administrator can allow Halicarnassus in
    Windows Firewall, or use Tailscale." (Windows 11's prompt asks about
    "public and private networks" and, unless "Show more" is opened, allows
    the current network's type; Cancel adds Block rules for it.) No firewall
    API calls, no elevation, no detection.

## Tests

- `server/tests.rs` runs on Windows: Unix-socket fixtures and the pipe-dup
  test (`server/tests.rs:842`) stay `cfg(unix)`, the rest use
  `Listen::Tcp`/`Listen::Lan` on loopback.
- `devices::forget_kind` becomes `cfg(test)` instead of Unix-only (the
  tests call it).
- `mod.rs`: the `Choice` test asserts a fresh prefixed TCP port 0 for
  `Auto` and `Unix` on Windows; drop the `cfg_attr(windows, ignore)` on the
  serving test.
- `Cargo.toml`: `windows-sys` features `Win32_Networking_WinSock`,
  `Win32_NetworkManagement_IpHelper`, `Win32_NetworkManagement_Ndis`;
  `socket2` and `mdns-sd` for Windows.

## Failure paths to test

- **Pairing pause:** a client stays silent for several seconds before Allow,
  then sends a request on the same connection (Windows: the `WSAPoll` wait).
- **Hang-up:** the client stays open and silent; after `hang_up_now` the
  server sees `Inbound::Closed` and gives the slot back well before the idle
  timeout.
- **Off and on:** a client kept connected across `stop`, then a real
  restart on the production wildcard address (`[::]`); the bind succeeds.
- **IPv4 on `[::]`:** an IPv4 client reaches the dual-stack listener (raw
  accept, since the wildcard listener refuses loopback peers).
- **Port taken:** the LAN bind fails with the port in the message; Tailscale
  still works.
- **Tailscale** not installed, logged out, or serve refused: today's messages.
- **No usable adapter** (offline, WSL only): no LAN address, Settings says so.
- **Network change:** started offline with remote access on and Settings
  closed, then Tailscale comes up: its path starts. After a Wi-Fi change, a
  fresh QR has the new address and a paired phone finds the PC again.

## Testing

- Unit and server tests in Windows CI and the Windows VM (#501).
- The VM's QEMU user networking hides it from the LAN, so these run on the
  user's own Windows PC with the real phone before merging: LAN pairing with
  Tailscale off (firewall prompt included), deny, retry with a new code,
  reconnect after a host restart, revoke and refused reconnect, mDNS
  rediscovery after an address change, and a full phone connected to a
  release build (no console flashes).
- Tailscale path: the VM if it can join a tailnet, else the user's PC.

## Size

About 400 to 450 lines of Rust: `GetAdaptersAddresses` (~90), the network
watch (~70), the `WSAPoll` wake and accept wait (~60), the pairing wait
(~40), the rest small, plus the test changes.

## Not in the plain version

- Adding firewall rules ourselves (`INetFwPolicy2`): needs elevation.
- `DnsServiceRegister` instead of `mdns-sd`: only if `mdns-sd` fails on
  real Windows.

## Risks

- `shutdown` not ending a blocked reader on Windows (item 5): the test
  showed it doesn't; `CancelIoEx` after it does, on the Windows VM.
- `mdns-sd` sharing 5353 with the DNS Client service on some builds:
  discovery fails, pairing by address still works.
- The firewall: after a Cancel, the LAN path stays blocked until an admin
  removes the block rule. Tailscale still works.

## Design challenge (2026-12-13)

GPT-6.3-Astra, high. Taken: the pairing wait without receive timeouts, no
`closesocket` fallback, the missed test and `cfg` sites, `socket2` on Windows
only, the network watch (moved in from "not in the plain version"), the
firewall text, `CREATE_NO_WINDOW`, Windows' own adapter order and Wi-Fi
without a gateway, and the real-phone checks. Confirmed: prefixed loopback TCP
for Tailscale, dual-stack before `bind`, the connected-UDP wake, no protocol,
phone, persistence or firewall-API change, and no new periodic timer.

During the build (2026-12-14), the hang-up test settled item 5's open
question: `CancelIoEx` after `shutdown`, not the readiness-wait fallback.
