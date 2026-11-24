//! Starting a model server: when Ollama is installed but nothing answers at
//! a local URL, `ollama serve` runs as a process Halicarnassus owns, which
//! stops when the app quits. Either the user starts it from Settings (and
//! stops it there), or they let Halicarnassus run it ("managed"): started at
//! launch and whenever nothing answers, with [`retry_delay`] between quick
//! stops (decided with the user).

use hal_sdk::process::{self, Output, Spawn};

/// Our `ollama serve` process.
pub const SERVER: &str = "server";
/// The process looking for the `ollama` binary.
pub const FIND: &str = "find-ollama";
/// Timer tokens start with this while we wait for a started server to answer.
pub const POLL: &str = "server-poll";
/// How often, and how many times, to look while it starts (15 s in all).
pub const POLL_MS: u32 = 500;
pub const POLL_TRIES: u32 = 30;

/// Where Ollama gets installed, besides the user's PATH (Homebrew on Apple
/// silicon and Intel, the Ollama app's bundled binary).
const PLACES: [&str; 3] = [
    "/opt/homebrew/bin/ollama",
    "/usr/local/bin/ollama",
    "/Applications/Ollama.app/Contents/Resources/ollama",
];

/// Look for the `ollama` binary: the process prints its path, or exits 1.
pub fn find() -> Result<(), String> {
    let places = PLACES.map(|p| format!("'{p}'")).join(" ");
    let script = format!(
        "command -v ollama 2>/dev/null && exit 0; \
         for p in {places}; do [ -x \"$p\" ] && {{ echo \"$p\"; exit 0; }}; done; exit 1"
    );
    process::forget(FIND);
    Spawn::new(["/bin/sh", "-c", &script]).start(FIND)
}

/// What the finder printed: the binary's path, if it found one.
pub fn found(code: Option<i32>) -> Option<String> {
    let path = Output::new(FIND).read_string();
    process::forget(FIND);
    let path = path.lines().next().unwrap_or_default().trim().to_owned();
    (code == Some(0) && path.starts_with('/')).then_some(path)
}

/// A managed server that stops within this long of starting counts as a
/// quick stop, which [`retry_delay`] waits longer after.
pub const QUICK_STOP_SECS: u64 = 60;
/// Quick stops in a row after which a managed server isn't started again
/// until the user looks again.
pub const MAX_FAILURES: u32 = 5;

/// Quick stops in a row once a managed server has stopped after running
/// `ran_secs`: one more after a quick stop; none after a long run (it's
/// started again at once, and counting starts over).
pub fn next_failures(failures: u32, ran_secs: u64) -> u32 {
    if ran_secs < QUICK_STOP_SECS { failures + 1 } else { 0 }
}

/// How long to wait before starting a managed server that has stopped
/// `failures` times in a row (0: at once), or `None` to give up.
pub fn retry_delay(failures: u32) -> Option<u32> {
    match failures {
        0 => Some(0),
        n if n >= MAX_FAILURES => None,
        n => Some([2_000, 5_000, 15_000, 30_000][(n as usize - 1).min(3)]),
    }
}

/// Context lengths Settings offers for a server we start, in tokens.
/// Memory grows with it (Ollama's own default is 32k); our prompts are
/// 2–4k tokens, so 16k is the default.
pub const CONTEXTS: [u32; 3] = [8192, 16384, 32768];
pub const DEFAULT_CONTEXT: u32 = 16384;

/// A saved context length, if it's one of [`CONTEXTS`]; else the default.
pub fn context(saved: Option<&str>) -> u32 {
    saved.and_then(|s| s.parse().ok()).filter(|n| CONTEXTS.contains(n)).unwrap_or(DEFAULT_CONTEXT)
}

/// "16k".
pub fn context_label(tokens: u32) -> String {
    format!("{}k", tokens / 1024)
}

/// Run `<binary> serve`, listening where `url` points, with a context of
/// `context` tokens.
pub fn start(binary: &str, url: &str, context: u32) -> Result<(), String> {
    let Some(listen) = local_address(url) else {
        return Err(format!("{url} isn't on this machine, so there's nothing to start here."));
    };
    process::forget(SERVER);
    Spawn::new([binary, "serve"])
        .env("OLLAMA_HOST", &listen)
        .env("OLLAMA_CONTEXT_LENGTH", &context.to_string())
        .start(SERVER)
}

/// Why our server stopped, from what it printed: its last error line, else
/// its last line. `None` when the user stopped it (nothing to explain).
pub fn exit_note(code: Option<i32>, stopped_by_user: bool) -> Option<String> {
    let out = Output::new(SERVER).read_string();
    process::forget(SERVER);
    if stopped_by_user {
        return None;
    }
    let how = match code {
        Some(0) => "Ollama stopped".to_owned(),
        Some(code) => format!("Ollama stopped (exit {code})"),
        None => "Ollama was stopped".to_owned(),
    };
    Some(match why(&out) {
        Some(line) => format!("{how}: {line}"),
        None => format!("{how}."),
    })
}

/// The line that says why: the last one mentioning an error, else the last
/// non-empty one, shortened.
fn why(out: &str) -> Option<String> {
    let lines: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let line = lines
        .iter()
        .rev()
        .find(|l| l.to_ascii_lowercase().contains("error"))
        .or_else(|| lines.last())?;
    let mut line = (*line).to_owned();
    if line.chars().count() > 200 {
        line = line.chars().take(200).collect::<String>() + "…";
    }
    Some(line)
}

/// `host:port` for `OLLAMA_HOST`, when `url` points at this Mac.
pub fn local_address(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split('/').next().unwrap_or_default();
    let (host, port) = match authority.rsplit_once(':') {
        // `[::1]:11434`, or a host with a port.
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => {
            (host, port.to_owned())
        }
        _ => (authority, if url.starts_with("https://") { "443" } else { "80" }.to_owned()),
    };
    let host = host.to_ascii_lowercase();
    let local = matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]");
    local.then(|| format!("{host}:{port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_urls_on_this_mac_can_be_started() {
        assert_eq!(local_address("http://localhost:11434/v1").as_deref(), Some("localhost:11434"));
        assert_eq!(local_address("http://127.0.0.1:8080/v1").as_deref(), Some("127.0.0.1:8080"));
        assert_eq!(local_address("http://[::1]:11434/v1").as_deref(), Some("[::1]:11434"));
        assert_eq!(local_address("http://LOCALHOST/v1").as_deref(), Some("localhost:80"));
        assert_eq!(local_address("http://box.local:11434/v1"), None);
        assert_eq!(local_address("http://192.168.1.5:11434/v1"), None);
        assert_eq!(local_address("localhost:11434"), None);
    }

    #[test]
    fn a_managed_server_is_started_again_more_slowly_then_not_at_all() {
        let delays: Vec<Option<u32>> = (0..=MAX_FAILURES).map(retry_delay).collect();
        assert_eq!(delays, [Some(0), Some(2_000), Some(5_000), Some(15_000), Some(30_000), None]);
        assert_eq!(retry_delay(40), None);
    }

    #[test]
    fn only_quick_stops_count_towards_giving_up() {
        assert_eq!(next_failures(0, 5), 1);
        assert_eq!(next_failures(3, QUICK_STOP_SECS - 1), 4);
        assert_eq!(next_failures(3, QUICK_STOP_SECS), 0);
        // Five quick stops in a row, from a long run: given up on.
        let after = (0..MAX_FAILURES).fold(next_failures(2, 3_600), |f, _| next_failures(f, 1));
        assert_eq!(retry_delay(after), None);
    }

    #[test]
    fn context_lengths_are_one_of_the_offered() {
        assert_eq!(context(None), DEFAULT_CONTEXT);
        assert_eq!(context(Some("8192")), 8192);
        assert_eq!(context(Some("32768")), 32768);
        assert_eq!(context(Some("4096")), DEFAULT_CONTEXT);
        assert_eq!(context(Some("lots")), DEFAULT_CONTEXT);
        assert_eq!(context_label(16384), "16k");
    }

    #[test]
    fn exit_notes_say_why() {
        let log = "time=1 level=INFO msg=start\n\
                   Error: listen tcp 127.0.0.1:11434: bind: address already in use\n\
                   time=2 level=INFO msg=bye\n";
        assert_eq!(
            why(log).as_deref(),
            Some("Error: listen tcp 127.0.0.1:11434: bind: address already in use")
        );
        assert_eq!(why("a\n\nb\n").as_deref(), Some("b"));
        assert_eq!(why(""), None);
        assert!(why(&"x".repeat(300)).is_some_and(|l| l.ends_with('…')));
    }
}
