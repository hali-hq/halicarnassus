//! `hal`: drive the running Halicarnassus app from a terminal, or from a
//! thread inside it (the `halicarnassus:ui-plugins` skill teaches it).
//!
//! It's a thin client: it sends its arguments to the app's socket and prints
//! the reply. `hal help` lists the commands. What it does itself: when the
//! app restarts in place while it's waiting on a thread (`thread wait`,
//! `--wait`), it reconnects and waits again; `hal log --follow` asks for new
//! lines; and `hal remote pair` draws a QR code and asks about the digits.
//!
//! `hal mcp` serves the same commands as one MCP tool (see [`mcp`]), which
//! providers can make available to a thread.

mod hal_tool_hook;
#[path = "../../locations.rs"]
mod locations;
mod mcp;
mod remote_pair;
mod send_message_hook;
#[cfg(unix)]
#[path = "../../skill_front.rs"]
mod skill_front;
#[cfg(unix)]
#[path = "../../skill_stage.rs"]
mod skill_stage;

use std::{
    io::{BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(windows)]
use uds_windows::UnixStream;

/// How long to keep trying to reach the app again after it went away
/// mid-wait: a restart in place takes a few seconds, a slow one longer.
const RECONNECT_FOR: Duration = Duration::from_secs(120);
const RECONNECT_EVERY: Duration = Duration::from_millis(250);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Claude Code hooks and the MCP server (not in `hal help`: sessions run
    // them, people don't).
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["hook", "send-message"] => {
            send_message_hook::run();
            return ExitCode::SUCCESS;
        }
        ["hook", "hal-tool"] => {
            hal_tool_hook::run();
            return ExitCode::SUCCESS;
        }
        ["mcp"] => {
            mcp::run();
            return ExitCode::SUCCESS;
        }
        // Run by providers' plugins, in this process: no app involved.
        #[cfg(unix)]
        ["skills", "stage", ..] => return skill_stage::run(&args[2..]),
        // No `done` line: the provider stages nothing.
        #[cfg(windows)]
        ["skills", "stage", ..] => {
            eprintln!("Staging skills isn't supported on Windows yet.");
            return ExitCode::from(2);
        }
        _ => {}
    }
    if is_follow_log(&args) {
        return follow_log(&args);
    }
    if args == ["remote", "pair"] {
        return remote_pair::run();
    }
    match ask(&args) {
        // A secret, exactly: no newline added.
        Ok((true, output)) if is_secret_get(&args) => {
            let mut out = std::io::stdout();
            match out.write_all(output.as_bytes()).and_then(|()| out.flush()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        Ok((true, output)) => {
            if !output.is_empty() {
                println!("{output}");
            }
            ExitCode::SUCCESS
        }
        Ok((false, output)) => {
            eprintln!("{output}");
            ExitCode::FAILURE
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

/// Send `args` to the app and return its reply: whether it succeeded, and
/// what it said. `Err` if it couldn't be reached, or went away before it
/// replied. A wait on a thread (`thread wait`, `--wait`) that loses the app
/// (it restarted in place) waits again once it's back.
pub fn ask(args: &[String]) -> Result<(bool, String), String> {
    ask_at(&socket(), args, false)
}

/// [`ask`], for the `hal` MCP tool: the app applies the calling thread's
/// rules for `hal` commands (it refuses what they deny).
pub fn ask_as_tool(args: &[String]) -> Result<(bool, String), String> {
    ask_at(&socket(), args, true)
}

/// `hal secret get …`: its output is a secret's value, kept exactly as it is.
pub fn is_secret_get(args: &[String]) -> bool {
    matches!(args, [secret, get, ..] if secret == "secret" && get == "get")
}

/// How often `hal log --follow` asks for new lines.
const FOLLOW_EVERY: Duration = Duration::from_millis(500);

/// `hal log … --follow` (or `-f`), before any `--`.
fn is_follow_log(args: &[String]) -> bool {
    args.first().is_some_and(|a| a == "log")
        && args.iter().take_while(|a| *a != "--").any(|a| a == "--follow" || a == "-f")
}

/// `hal log [id] --follow`: print the log, then what's new twice a second,
/// until stopped. The app answers `--cursor` requests with the newest line's
/// number last (`#cursor <seq>`), and `--after <seq>` with what came since.
/// Across a restart in place it carries on where it was: the app hands its
/// log over, numbers and all.
fn follow_log(args: &[String]) -> ExitCode {
    let mut base = Vec::new();
    let mut first = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--follow" | "-f" => {}
            // How many to start with; after that, everything new.
            "-n" | "--lines" => {
                first.extend([word.clone(), words.next().cloned().unwrap_or_default()])
            }
            _ => base.push(word.clone()),
        }
    }
    let mut request: Vec<String> =
        base.iter().chain(&first).cloned().chain(["--cursor".to_owned()]).collect();
    let mut reached = false;
    let mut lost: Option<Instant> = None;
    let mut out = std::io::stdout();
    loop {
        match ask(&request) {
            Ok((true, output)) => {
                reached = true;
                lost = None;
                let (lines, cursor) = match output.rsplit_once("#cursor ") {
                    Some((lines, cursor)) => (lines.trim_end(), cursor.trim()),
                    None => (output.as_str(), "0"),
                };
                if !lines.is_empty() && writeln!(out, "{lines}").and_then(|()| out.flush()).is_err()
                {
                    // Whatever read it has gone (`| head`).
                    return ExitCode::SUCCESS;
                }
                request.clone_from(&base);
                request.extend(["--after", cursor, "--cursor", "-n", "1000000"].map(str::to_owned));
            }
            Ok((false, output)) => {
                eprintln!("{output}");
                return ExitCode::FAILURE;
            }
            Err(why) => {
                // Gone mid-follow (a restart in place): try again for a while.
                let since = *lost.get_or_insert_with(Instant::now);
                if !reached || since.elapsed() > RECONNECT_FOR {
                    eprintln!("{why}");
                    return ExitCode::from(2);
                }
            }
        }
        std::thread::sleep(FOLLOW_EVERY);
    }
}

/// The socket of the app to talk to.
fn socket() -> PathBuf {
    // An explicit data dir names an instance (a test one, usually), so it wins
    // over the `HAL_SOCKET` a thread inherits from the app it runs in.
    match (std::env::var_os("HAL_DATA_DIR"), std::env::var_os("HAL_SOCKET")) {
        (None, Some(socket)) => PathBuf::from(socket),
        _ => locations::socket_path(&locations::data_dir()),
    }
}

/// [`ask`] the app listening on `socket`; `tool`: for the MCP tool.
fn ask_at(socket: &Path, args: &[String], tool: bool) -> Result<(bool, String), String> {
    let mut request = args.to_vec();
    // The wait in progress: its thread, its deadline (`None`: no limit), and
    // what the command had said before it (the reply starts with that).
    let mut waiting: Option<(String, Option<Instant>, String)> = None;
    // When the app went away, while we try to reach it again.
    let mut lost: Option<(Instant, String)> = None;
    loop {
        let why = match exchange(socket, &request, tool) {
            Exchange::Replied { ok, output } => {
                let before = waiting
                    .as_ref()
                    .filter(|_| request != args)
                    .map(|(_, _, before)| before.as_str());
                return Ok(match before {
                    Some(before) if !before.is_empty() => (ok, format!("{before}\n{output}")),
                    _ => (ok, output),
                });
            }
            Exchange::Dropped { waiting: news, why } => {
                if let Some((thread, timeout, output)) = news {
                    let deadline = timeout.map(|t| Instant::now() + t);
                    // Only the first command's words come first in the reply.
                    let before = waiting.take().map_or(output, |(_, _, before)| before);
                    waiting = Some((thread, deadline, before));
                    lost = None;
                }
                why
            }
            Exchange::Unreachable(why) if waiting.is_some() => why,
            Exchange::Unreachable(why) => return Err(why),
        };
        let Some((thread, deadline, _)) = &waiting else {
            return Err(format!("{} went away before replying ({why}).", locations::APP_NAME));
        };
        // Why it went away, as first seen (later tries just find nothing there).
        let (since, first) = lost.get_or_insert_with(|| (Instant::now(), why));
        if since.elapsed() > RECONNECT_FOR {
            return Err(format!(
                "Lost {app} while waiting on thread {thread} ({first}), and it didn't come back \
                 within {} s. The thread may still be working: `hal thread wait {thread}`.",
                RECONNECT_FOR.as_secs(),
                app = locations::APP_NAME,
            ));
        }
        std::thread::sleep(RECONNECT_EVERY);
        // What's left of the time limit; at least a second, so the wait
        // reports where the thread is rather than failing to parse.
        let timeout =
            deadline.map_or(0, |d| d.saturating_duration_since(Instant::now()).as_secs().max(1));
        request = ["thread", "wait", thread, "--timeout", &timeout.to_string()]
            .map(str::to_owned)
            .to_vec();
    }
}

/// How one request went.
enum Exchange {
    Replied {
        ok: bool,
        output: String,
    },
    /// Connected, but the app went away before replying (it said it's
    /// shutting down, or the connection closed). `waiting`: it had started
    /// waiting on this thread, with this time limit, having said this.
    Dropped {
        waiting: Option<(String, Option<Duration>, String)>,
        why: String,
    },
    /// Nothing is listening.
    Unreachable(String),
}

fn exchange(socket: &Path, args: &[String], tool: bool) -> Exchange {
    let mut stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(err) => {
            return Exchange::Unreachable(format!(
                "{} isn't running (nothing is listening on {}: {err}). Open the app and try \
                 again.",
                locations::APP_NAME,
                socket.display()
            ));
        }
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    // Set in each thread's agent session, so plugins know who's calling.
    let thread = std::env::var("HAL_THREAD").ok();
    // `resume`: tell us when a wait starts, so we can pick it back up.
    let mut request =
        serde_json::json!({ "args": args, "cwd": cwd, "thread": thread, "resume": true });
    if tool {
        request["tool"] = true.into();
    }
    if let Err(err) = writeln!(stream, "{request}").and_then(|()| stream.flush()) {
        return Exchange::Dropped { waiting: None, why: format!("couldn't talk to it: {err}") };
    }
    let mut waiting = None;
    for line in BufReader::new(stream).lines() {
        let line = match line {
            Ok(line) => line,
            Err(err) => {
                return Exchange::Dropped {
                    waiting,
                    why: format!("couldn't read its reply: {err}"),
                };
            }
        };
        let Ok(reply) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
        if let Some(thread) = reply["waiting"].as_str() {
            let timeout = reply["timeout"].as_u64().map(Duration::from_secs);
            let output = reply["output"].as_str().unwrap_or_default().to_owned();
            waiting = Some((thread.to_owned(), timeout, output));
            continue;
        }
        let output = reply["output"].as_str().unwrap_or_default();
        let output =
            if is_secret_get(args) { output.to_owned() } else { output.trim_end().to_owned() };
        if reply["shutdown"].as_bool() == Some(true) {
            return Exchange::Dropped { waiting, why: output };
        }
        return Exchange::Replied { ok: reply["ok"].as_bool().unwrap_or(false), output };
    }
    Exchange::Dropped { waiting, why: "it closed the connection without replying".to_owned() }
}

#[cfg(test)]
mod tests {
    use super::ask_at;
    #[cfg(unix)]
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::{
        io::{BufRead as _, BufReader, Write as _},
        path::PathBuf,
    };
    #[cfg(windows)]
    use uds_windows::{UnixListener, UnixStream};

    /// A socket path of its own for each test.
    fn socket(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("hal-test-{}-{name}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    /// Accept one connection on `listener` and return its request's args.
    fn accept(listener: &UnixListener) -> (UnixStream, Vec<String>) {
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
        let args = request["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_owned())
            .collect();
        (stream, args)
    }

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|&w| w.to_owned()).collect()
    }

    #[test]
    fn a_wait_cut_off_by_a_restart_waits_again_and_keeps_what_was_said() {
        let path = socket("resume");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, asked) = accept(&listener);
            assert_eq!(asked, args(&["thread", "new", "hi", "--wait"]));
            writeln!(stream, r#"{{"waiting":"t1","output":"Started t1.","timeout":600}}"#).unwrap();
            drop(stream);
            // The app's back: the client waits on the same thread, for what's left.
            let (mut stream, asked) = accept(&listener);
            assert_eq!(asked[..4], args(&["thread", "wait", "t1", "--timeout"]));
            let left: u64 = asked[4].parse().unwrap();
            assert!((1..=600).contains(&left), "{left}");
            writeln!(stream, r#"{{"ok":true,"output":"t1 is done."}}"#).unwrap();
        });
        let reply = ask_at(&path, &args(&["thread", "new", "hi", "--wait"]), false);
        server.join().unwrap();
        assert_eq!(reply, Ok((true, "Started t1.\nt1 is done.".to_owned())));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn no_app_and_no_wait_under_way_fails_straight_away() {
        let reply = ask_at(&socket("absent"), &args(&["views"]), false);
        assert!(reply.is_err_and(|e| {
            e.starts_with(&format!("{} isn't running", crate::locations::APP_NAME))
        }));
    }

    #[test]
    fn going_away_outside_a_wait_fails_without_retrying() {
        let path = socket("dropped");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || drop(accept(&listener)));
        let reply = ask_at(&path, &args(&["views"]), false);
        server.join().unwrap();
        assert!(
            reply.as_ref().is_err_and(|e| e
                .starts_with(&format!("{} went away before replying", crate::locations::APP_NAME))),
            "{reply:?}"
        );
        let _ = std::fs::remove_file(&path);
    }
}
