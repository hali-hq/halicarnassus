//! Tailscale, as remote access needs it: the Mac's tailnet name and user
//! (`tailscale status --json`), whether `tailscale serve` passes our port on
//! to us (`tailscale serve status --json`), and setting that entry up and
//! taking it down again without touching the tailnet's others. Always plain
//! HTTP: the remote protocol encrypts every frame end to end itself.
//!
//! Everything here runs the CLI and waits for it: call it off the main
//! thread.

use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

use serde_json::Value;

/// How long a plain CLI call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// Where the Tailscale CLI is: the Mac app's, else a Homebrew or other
/// install on the usual paths or `PATH` (an app started from the Dock gets
/// a short `PATH`, hence the fixed places first).
#[cfg(unix)]
pub fn cli() -> Option<PathBuf> {
    let fixed = [
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
    ]
    .into_iter()
    .map(PathBuf::from);
    find(fixed, "tailscale")
}

/// Where the Tailscale CLI is on Windows: the installer's place, else
/// `PATH`.
#[cfg(windows)]
pub fn cli() -> Option<PathBuf> {
    let fixed = std::env::var_os("ProgramFiles")
        .map(|dir| PathBuf::from(dir).join("Tailscale").join("tailscale.exe"));
    find(fixed, "tailscale.exe")
}

fn find(fixed: impl IntoIterator<Item = PathBuf>, name: &str) -> Option<PathBuf> {
    let on_path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).map(|dir| dir.join(name)).collect())
        .unwrap_or_default();
    fixed.into_iter().chain(on_path).find(|path| path.is_file())
}

/// What `tailscale status --json` says about this Mac.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// `BackendState`: "Running" once it's connected.
    pub backend: String,
    /// `<mac>.<tailnet>.ts.net`, without the final dot.
    pub dns_name: Option<String>,
    /// The login of the user this Mac belongs to. `None` for a tagged Mac,
    /// which belongs to no one.
    pub login: Option<String>,
    /// The Mac is a tagged node.
    pub tagged: bool,
    /// HTTPS certificates are on for the tailnet (`CertDomains`).
    pub https: bool,
}

impl Status {
    pub fn running(&self) -> bool {
        self.backend == "Running"
    }
}

pub fn parse_status(json: &str) -> Result<Status, String> {
    let value: Value =
        serde_json::from_str(json).map_err(|err| format!("Tailscale said something odd: {err}"))?;
    let me = &value["Self"];
    let tagged = me["Tags"].as_array().is_some_and(|tags| !tags.is_empty());
    let login = me["UserID"]
        .as_u64()
        .filter(|_| !tagged)
        .and_then(|id| value["User"][id.to_string()]["LoginName"].as_str())
        .map(str::to_owned);
    Ok(Status {
        backend: value["BackendState"].as_str().unwrap_or_default().to_owned(),
        dns_name: me["DNSName"]
            .as_str()
            .map(|name| name.trim_end_matches('.').to_owned())
            .filter(|name| !name.is_empty()),
        login,
        tagged,
        https: value["CertDomains"].as_array().is_some_and(|domains| !domains.is_empty()),
    })
}

/// What `tailscale serve` does with our HTTPS port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServeAt {
    /// Nothing: ours to set up.
    Nothing,
    /// Passes it on to us, over HTTPS (`true`) or HTTP.
    Ours { https: bool },
    /// Passes it on to where this app listened before (an earlier listener,
    /// the socket before TCP, a previous secret): ours to replace.
    Stale { https: bool },
    /// Something else is there, described.
    Other(String),
}

/// What the serve config (`tailscale serve status --json`) does at
/// `<dns_name>:<port>`, given what passing it on to us looks like now
/// (`current`: `unix:<path>` or `http://127.0.0.1:<port>[/<secret>]`; `None`
/// while not listening) and the targets this app set before (`earlier`).
pub fn serve_at(
    json: &str,
    dns_name: &str,
    port: u16,
    current: Option<&str>,
    earlier: &[String],
) -> Result<ServeAt, String> {
    let value: Value =
        serde_json::from_str(json).map_err(|err| format!("Tailscale said something odd: {err}"))?;
    let host_port = format!("{dns_name}:{port}");
    // Funnel puts the port on the public internet: never ours to use.
    if value["AllowFunnel"][&host_port].as_bool() == Some(true) {
        return Ok(ServeAt::Other("Funnel makes it public on the internet".into()));
    }
    let tcp = &value["TCP"][port.to_string()];
    if let Some(forward) = tcp["TCPForward"].as_str() {
        return Ok(ServeAt::Other(format!("forwards TCP to {forward}")));
    }
    let handlers = value["Web"][&host_port]["Handlers"].as_object();
    let Some(handlers) = handlers.filter(|h| !h.is_empty()) else {
        return Ok(ServeAt::Nothing);
    };
    let https = tcp["HTTPS"].as_bool() == Some(true);
    let only = (handlers.len() == 1).then(|| handlers.get("/").and_then(|h| h["Proxy"].as_str()));
    if let Some(Some(to)) = only {
        if current == Some(to) {
            return Ok(ServeAt::Ours { https });
        }
        if earlier.iter().any(|old| old == to) {
            return Ok(ServeAt::Stale { https });
        }
    }
    let what: Vec<String> = handlers
        .iter()
        .map(|(mount, handler)| {
            let to = handler["Proxy"]
                .as_str()
                .map(shown_target)
                .or_else(|| handler["Path"].as_str().map(str::to_owned))
                .or_else(|| handler["Text"].as_str().map(|_| "text".to_owned()))
                .unwrap_or_else(|| "something".to_owned());
            format!("{mount} → {to}")
        })
        .collect();
    Ok(ServeAt::Other(what.join(", ")))
}

/// A proxy target as it may be shown: a URL without its path, which may be
/// a secret prefix (this app's, or another's).
pub fn shown_target(target: &str) -> String {
    let Some((scheme, rest)) = target.split_once("://") else { return target.to_owned() };
    match rest.split_once('/') {
        Some((host, path)) if !path.is_empty() => format!("{scheme}://{host}/…"),
        _ => target.to_owned(),
    }
}

/// The secret path prefix in a target (`http://127.0.0.1:<port>/<secret>`),
/// if it has one.
pub fn secret_of(target: &str) -> Option<&str> {
    let (_, rest) = target.split_once("://")?;
    let (_, path) = rest.split_once('/')?;
    (!path.is_empty()).then_some(path)
}

/// `text` with every one of `hide` taken out, and the path of every URL in
/// it too (a failed `serve status --json` can echo its JSON, proxy targets
/// and all).
fn hidden(text: &str, hide: &[&str]) -> String {
    let text =
        hide.iter().filter(|h| !h.is_empty()).fold(text.to_owned(), |text, h| text.replace(h, "…"));
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = rest.find("://") {
        let (before, after) = rest.split_at(at + 3);
        out.push_str(before);
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '}' | ')' | ']'))
            .unwrap_or(after.len());
        let (url, tail) = after.split_at(end);
        match url.split_once('/') {
            Some((host, path)) if !path.is_empty() => {
                out.push_str(host);
                out.push_str("/…");
            }
            _ => out.push_str(url),
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Run the CLI and return what it printed, or why it failed, with `hide`
/// (secrets in the arguments) taken out of that.
fn run(cli: &Path, args: &[&str], hide: &[&str]) -> Result<String, String> {
    let mut command = Command::new(cli);
    // The release build is a GUI app: without this, each call would flash
    // a console window.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(
        &mut command,
        windows_sys::Win32::System::Threading::CREATE_NO_WINDOW,
    );
    let mut child = command
        .args(args)
        // The Mac app's binary is the CLI only when it thinks a terminal
        // started it (it looks at `TERM`): an app opened from the Dock or
        // Spotlight has none, and without this every call failed with "The
        // Tailscale GUI failed to start". Homebrew's `tailscale` ignores it.
        .env("TAILSCALE_BE_CLI", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| hidden(&format!("Couldn't run {}: {err}", cli.display()), hide))?;
    let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err("Couldn't read what Tailscale said.".into());
    };
    // Read stderr alongside, so neither pipe fills up and stalls it.
    let errors = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let (done_tx, done_rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        let _ = done_tx.send(());
        text
    });
    if done_rx.recv_timeout(CALL_TIMEOUT).is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|err| err.to_string())?;
    let out = reader.join().unwrap_or_default();
    let err = errors.join().unwrap_or_default();
    if status.success() {
        Ok(out)
    } else {
        let said = if err.trim().is_empty() { out.trim() } else { err.trim() };
        Err(hidden(&format!("tailscale {}: {said}", args.join(" ")), hide))
    }
}

/// `tailscale status --json`.
pub fn status(cli: &Path) -> Result<Status, String> {
    run(cli, &["status", "--json"], &[]).and_then(|json| parse_status(&json))
}

/// `tailscale serve status --json`, at our port ([`serve_at`]).
pub fn serve_status(
    cli: &Path,
    dns_name: &str,
    port: u16,
    current: Option<&str>,
    earlier: &[String],
) -> Result<ServeAt, String> {
    let hide: Vec<&str> = current
        .into_iter()
        .chain(earlier.iter().map(String::as_str))
        .filter_map(secret_of)
        .collect();
    run(cli, &["serve", "status", "--json"], &hide)
        .and_then(|json| serve_at(&json, dns_name, port, current, earlier))
}

/// The flag that picks the port and scheme: `--https=<port>` or
/// `--http=<port>`.
fn port_flag(port: u16, https: bool) -> String {
    format!("--{}={port}", if https { "https" } else { "http" })
}

/// Have `tailscale serve` pass HTTP on `port` on to `target`, in the
/// background (`--bg`). Plain HTTP: the remote protocol encrypts end to end
/// itself, and it works without HTTPS certificates on the tailnet.
pub fn setup_serve(cli: &Path, port: u16, target: &str) -> Result<(), String> {
    let flag = port_flag(port, false);
    // The target's path is a secret prefix: never in what an error says.
    let hide = secret_of(target).unwrap_or_default();
    run(cli, &["serve", "--bg", "--yes", flag.as_str(), target], &[hide]).map(drop)
}

/// Take our entry down (`tailscale serve --https=<port> off`, or `--http`).
/// Not there any more counts as done.
pub fn teardown_serve(cli: &Path, port: u16, https: bool) -> Result<(), String> {
    let flag = port_flag(port, https);
    match run(cli, &["serve", "--yes", flag.as_str(), "off"], &[]) {
        Ok(_) => Ok(()),
        Err(err) if err.contains("does not exist") => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = include_str!("testdata/status-https-off.json");

    #[test]
    fn reads_the_macs_name_and_user_from_a_real_status() {
        let status = parse_status(STATUS).unwrap();
        assert!(status.running());
        assert_eq!(status.dns_name.as_deref(), Some("example-mac.tail1234.ts.net"));
        assert_eq!(status.login.as_deref(), Some("someone@example.com"));
        assert!(!status.tagged);
        // `CertDomains: null` on a tailnet without HTTPS certificates.
        assert!(!status.https);
    }

    #[test]
    fn a_tagged_mac_has_no_user_and_certificates_show() {
        let json = STATUS
            .replace("\"CertDomains\": null", "\"CertDomains\": [\"example-mac.tail1234.ts.net\"]")
            .replace("\"OS\": \"macOS\"", "\"OS\": \"macOS\", \"Tags\": [\"tag:server\"]");
        let status = parse_status(&json).unwrap();
        assert!(status.tagged);
        assert_eq!(status.login, None);
        assert!(status.https);
    }

    #[test]
    fn stopped_is_not_running() {
        let status = parse_status(r#"{"BackendState": "Stopped", "Self": {}}"#).unwrap();
        assert!(!status.running());
        assert_eq!(status.dns_name, None);
    }

    const HOST: &str = "example-mac.tail1234.ts.net";
    const OURS: &str = "unix:/Users/me/Library/Application Support/Halicarnassium/remote.sock";

    #[test]
    fn serve_status_tells_ours_from_others() {
        // This Mac's real answer with nothing served.
        let at = |json: &str, port| serve_at(json, HOST, port, Some(OURS), &[]).unwrap();
        assert_eq!(at("{}", 47443), ServeAt::Nothing);
        let ours = format!(
            r#"{{"TCP": {{"47443": {{"HTTPS": true}}, "443": {{"HTTPS": true}}}},
               "Web": {{"{HOST}:47443": {{"Handlers": {{"/": {{"Proxy": "{OURS}"}}}}}},
                        "{HOST}:443": {{"Handlers": {{"/": {{"Proxy": "http://127.0.0.1:3000"}}}}}}}}}}"#
        );
        assert_eq!(at(&ours, 47443), ServeAt::Ours { https: true });
        let http = ours.replace(r#""47443": {"HTTPS": true}"#, r#""47443": {"HTTP": true}"#);
        assert_eq!(at(&http, 47443), ServeAt::Ours { https: false });
        // Port 443 serves the user's own thing: not ours, and described.
        let ServeAt::Other(what) = at(&ours, 443) else {
            panic!("443 isn't ours");
        };
        assert_eq!(what, "/ → http://127.0.0.1:3000");
        let funnel = ours
            .replace(r#""TCP":"#, &format!(r#""AllowFunnel": {{"{HOST}:47443": true}}, "TCP":"#));
        assert!(matches!(at(&funnel, 47443), ServeAt::Other(w) if w.contains("Funnel")));
        let funnel_only = format!(r#"{{"AllowFunnel": {{"{HOST}:47443": true}}}}"#);
        assert!(matches!(at(&funnel_only, 47443), ServeAt::Other(_)));
        let tcp = r#"{"TCP": {"47443": {"TCPForward": "127.0.0.1:22"}}}"#;
        assert!(matches!(at(tcp, 47443), ServeAt::Other(_)));
        // Ours plus another mount on the same port isn't just ours.
        let mixed = format!(
            r#"{{"Web": {{"{HOST}:47443": {{"Handlers": {{"/": {{"Proxy": "{OURS}"}},
                "/docs": {{"Path": "/tmp/docs"}}}}}}}}}}"#
        );
        assert!(matches!(at(&mixed, 47443), ServeAt::Other(_)));
    }

    #[test]
    fn earlier_targets_of_ours_are_stale_and_secrets_never_shown() {
        const OLD: &str = "http://127.0.0.1:50123/0123456789abcdef0123456789abcdef";
        let json = |to: &str| {
            format!(
                r#"{{"TCP": {{"47443": {{"HTTP": true}}}},
                   "Web": {{"{HOST}:47443": {{"Handlers": {{"/": {{"Proxy": "{to}"}}}}}}}}}}"#
            )
        };
        let earlier = [OURS.to_owned(), OLD.to_owned()];
        let now = "http://127.0.0.1:50999/fedcba9876543210fedcba9876543210";
        // The socket entry from before TCP, and an earlier secret: ours to replace.
        for old in [OURS, OLD] {
            let at = serve_at(&json(old), HOST, 47443, Some(now), &earlier).unwrap();
            assert_eq!(at, ServeAt::Stale { https: false }, "{old}");
        }
        assert_eq!(
            serve_at(&json(now), HOST, 47443, Some(now), &earlier).unwrap(),
            ServeAt::Ours { https: false }
        );
        // Not listening: what we set before is still ours.
        assert_eq!(
            serve_at(&json(OLD), HOST, 47443, None, &earlier).unwrap(),
            ServeAt::Stale { https: false }
        );
        // Someone else's secret-looking target: another's, and its path not shown.
        let theirs = "http://127.0.0.1:8080/their-token";
        let ServeAt::Other(what) =
            serve_at(&json(theirs), HOST, 47443, Some(now), &earlier).unwrap()
        else {
            panic!("not ours");
        };
        assert_eq!(what, "/ → http://127.0.0.1:8080/…");
        assert_eq!(shown_target("unix:/tmp/x.sock"), "unix:/tmp/x.sock");
        assert_eq!(shown_target("http://127.0.0.1:3000"), "http://127.0.0.1:3000");
        assert_eq!(shown_target("http://127.0.0.1:3000/"), "http://127.0.0.1:3000/");
        assert_eq!(
            hidden("tailscale serve http://127.0.0.1:1/abc: abc is bad", &["abc", ""]),
            "tailscale serve http://127.0.0.1:1/… … is bad"
        );
        // A secret nobody named still goes, with every URL's path: a failed
        // `serve status --json` may echo its JSON.
        let echoed =
            r#"tailscale serve status --json: {"/": {"Proxy": "http://127.0.0.1:5/s3cr3t"}}"#;
        assert_eq!(
            hidden(echoed, &[]),
            r#"tailscale serve status --json: {"/": {"Proxy": "http://127.0.0.1:5/…"}}"#
        );
        assert_eq!(
            hidden("see https://tailscale.com and unix:/x", &[]),
            "see https://tailscale.com and unix:/x"
        );
        assert_eq!(secret_of(OLD), Some("0123456789abcdef0123456789abcdef"));
        assert_eq!(secret_of(OURS), None);
        assert_eq!(secret_of("http://127.0.0.1:3000"), None);
        assert_eq!(secret_of("http://127.0.0.1:3000/"), None);
    }

    #[test]
    fn picks_the_scheme_flag() {
        assert_eq!(port_flag(47443, true), "--https=47443");
        assert_eq!(port_flag(47443, false), "--http=47443");
    }
}
