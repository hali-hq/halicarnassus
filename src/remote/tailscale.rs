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
pub fn cli() -> Option<PathBuf> {
    let fixed = [
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
    ]
    .into_iter()
    .map(PathBuf::from);
    let on_path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).map(|dir| dir.join("tailscale")).collect())
        .unwrap_or_default();
    fixed.chain(on_path).find(|path| path.is_file())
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
    /// Something else is there, described.
    Other(String),
}

/// What the serve config (`tailscale serve status --json`) does at
/// `<dns_name>:<port>`, given what passing it on to us looks like
/// (`target`: `unix:<path>` or `http://127.0.0.1:<port>`).
pub fn serve_at(json: &str, dns_name: &str, port: u16, target: &str) -> Result<ServeAt, String> {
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
    let ours =
        handlers.len() == 1 && handlers.get("/").and_then(|h| h["Proxy"].as_str()) == Some(target);
    if ours {
        return Ok(ServeAt::Ours { https: tcp["HTTPS"].as_bool() == Some(true) });
    }
    let what: Vec<String> = handlers
        .iter()
        .map(|(mount, handler)| {
            let to = handler["Proxy"]
                .as_str()
                .or_else(|| handler["Path"].as_str())
                .map(str::to_owned)
                .or_else(|| handler["Text"].as_str().map(|_| "text".to_owned()))
                .unwrap_or_else(|| "something".to_owned());
            format!("{mount} → {to}")
        })
        .collect();
    Ok(ServeAt::Other(what.join(", ")))
}

/// Run the CLI and return what it printed, or why it failed.
fn run(cli: &Path, args: &[&str]) -> Result<String, String> {
    let mut child = Command::new(cli)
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
        .map_err(|err| format!("Couldn't run {}: {err}", cli.display()))?;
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
        Err(format!("tailscale {}: {said}", args.join(" ")))
    }
}

/// `tailscale status --json`.
pub fn status(cli: &Path) -> Result<Status, String> {
    run(cli, &["status", "--json"]).and_then(|json| parse_status(&json))
}

/// `tailscale serve status --json`, at our port.
pub fn serve_status(
    cli: &Path,
    dns_name: &str,
    port: u16,
    target: &str,
) -> Result<ServeAt, String> {
    run(cli, &["serve", "status", "--json"])
        .and_then(|json| serve_at(&json, dns_name, port, target))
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
    run(cli, &["serve", "--bg", "--yes", flag.as_str(), target]).map(drop)
}

/// Take our entry down (`tailscale serve --https=<port> off`, or `--http`).
/// Not there any more counts as done.
pub fn teardown_serve(cli: &Path, port: u16, https: bool) -> Result<(), String> {
    let flag = port_flag(port, https);
    match run(cli, &["serve", "--yes", flag.as_str(), "off"]) {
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
        assert_eq!(serve_at("{}", HOST, 47443, OURS).unwrap(), ServeAt::Nothing);
        let ours = format!(
            r#"{{"TCP": {{"47443": {{"HTTPS": true}}, "443": {{"HTTPS": true}}}},
               "Web": {{"{HOST}:47443": {{"Handlers": {{"/": {{"Proxy": "{OURS}"}}}}}},
                        "{HOST}:443": {{"Handlers": {{"/": {{"Proxy": "http://127.0.0.1:3000"}}}}}}}}}}"#
        );
        assert_eq!(serve_at(&ours, HOST, 47443, OURS).unwrap(), ServeAt::Ours { https: true });
        let http = ours.replace(r#""47443": {"HTTPS": true}"#, r#""47443": {"HTTP": true}"#);
        assert_eq!(serve_at(&http, HOST, 47443, OURS).unwrap(), ServeAt::Ours { https: false });
        // Port 443 serves the user's own thing: not ours, and described.
        let ServeAt::Other(what) = serve_at(&ours, HOST, 443, OURS).unwrap() else {
            panic!("443 isn't ours");
        };
        assert_eq!(what, "/ → http://127.0.0.1:3000");
        let funnel = ours
            .replace(r#""TCP":"#, &format!(r#""AllowFunnel": {{"{HOST}:47443": true}}, "TCP":"#));
        assert!(
            matches!(serve_at(&funnel, HOST, 47443, OURS).unwrap(), ServeAt::Other(w) if w.contains("Funnel"))
        );
        let funnel_only = format!(r#"{{"AllowFunnel": {{"{HOST}:47443": true}}}}"#);
        assert!(matches!(serve_at(&funnel_only, HOST, 47443, OURS).unwrap(), ServeAt::Other(_)));
        let tcp = r#"{"TCP": {"47443": {"TCPForward": "127.0.0.1:22"}}}"#;
        assert!(matches!(serve_at(tcp, HOST, 47443, OURS).unwrap(), ServeAt::Other(_)));
        // Ours plus another mount on the same port isn't just ours.
        let mixed = format!(
            r#"{{"Web": {{"{HOST}:47443": {{"Handlers": {{"/": {{"Proxy": "{OURS}"}},
                "/docs": {{"Path": "/tmp/docs"}}}}}}}}}}"#
        );
        assert!(matches!(serve_at(&mixed, HOST, 47443, OURS).unwrap(), ServeAt::Other(_)));
    }

    #[test]
    fn picks_the_scheme_flag() {
        assert_eq!(port_flag(47443, true), "--https=47443");
        assert_eq!(port_flag(47443, false), "--http=47443");
    }
}
