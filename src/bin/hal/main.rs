//! `hal`: drive the running Halicarnassus app from a terminal, or from a
//! Claude thread inside it (the `halicarnassus:ui-plugins` skill teaches it).
//!
//! It's a thin client: it sends its arguments to the app's socket and prints
//! the reply. `hal help` lists the commands.

#[path = "../../locations.rs"]
mod locations;
mod send_message_hook;

use std::{
    io::{BufRead as _, BufReader, Write as _},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::ExitCode,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Claude Code hooks (not in `hal help`: sessions run them, people don't).
    if args == ["hook", "send-message"] {
        send_message_hook::run();
        return ExitCode::SUCCESS;
    }
    match ask(&args) {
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
/// what it said. `Err` if it couldn't be reached.
pub fn ask(args: &[String]) -> Result<(bool, String), String> {
    // An explicit data dir names an instance (a test one, usually), so it wins
    // over the `HAL_SOCKET` a thread inherits from the app it runs in.
    let socket = match (std::env::var_os("HAL_DATA_DIR"), std::env::var_os("HAL_SOCKET")) {
        (None, Some(socket)) => PathBuf::from(socket),
        _ => locations::socket_path(&locations::data_dir()),
    };
    let mut stream = UnixStream::connect(&socket).map_err(|err| {
        format!(
            "Halicarnassus isn't running (nothing is listening on {}: {err}). Open the app and try \
             again.",
            socket.display()
        )
    })?;
    let cwd = std::env::current_dir().unwrap_or_default();
    // Set in each thread's Claude session, so plugins know who's calling.
    let thread = std::env::var("HAL_THREAD").ok();
    let request = serde_json::json!({ "args": args, "cwd": cwd, "thread": thread });
    writeln!(stream, "{request}")
        .and_then(|()| stream.flush())
        .map_err(|err| format!("Couldn't talk to Halicarnassus: {err}"))?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(|err| format!("Couldn't read Halicarnassus's reply: {err}"))?;
    let reply: serde_json::Value = serde_json::from_str(&line)
        .map_err(|_| "Halicarnassus closed the connection without replying.".to_owned())?;
    let output = reply["output"].as_str().unwrap_or_default().trim_end().to_owned();
    Ok((reply["ok"].as_bool().unwrap_or(false), output))
}
