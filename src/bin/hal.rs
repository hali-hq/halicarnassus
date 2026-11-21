//! `hal`: drive the running Halicarnassus app from a terminal, or from a
//! Claude thread inside it (the `halicarnassus:ui-plugins` skill teaches it).
//!
//! It's a thin client: it sends its arguments to the app's socket and prints
//! the reply. `hal help` lists the commands.

#[path = "../locations.rs"]
mod locations;

use std::{
    io::{BufRead as _, BufReader, Write as _},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::ExitCode,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // An explicit data dir names an instance (a test one, usually), so it wins
    // over the `HAL_SOCKET` a thread inherits from the app it runs in.
    let socket = match (std::env::var_os("HAL_DATA_DIR"), std::env::var_os("HAL_SOCKET")) {
        (None, Some(socket)) => PathBuf::from(socket),
        _ => locations::socket_path(&locations::data_dir()),
    };
    let mut stream = match UnixStream::connect(&socket) {
        Ok(stream) => stream,
        Err(err) => {
            eprintln!(
                "Halicarnassus isn't running (nothing is listening on {}: {err}). Open the app and \
                 try again.",
                socket.display()
            );
            return ExitCode::from(2);
        }
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let request = serde_json::json!({ "args": args, "cwd": cwd });
    if let Err(err) = writeln!(stream, "{request}").and_then(|()| stream.flush()) {
        eprintln!("Couldn't talk to Halicarnassus: {err}");
        return ExitCode::from(2);
    }
    let mut line = String::new();
    if let Err(err) = BufReader::new(stream).read_line(&mut line) {
        eprintln!("Couldn't read Halicarnassus's reply: {err}");
        return ExitCode::from(2);
    }
    let reply: serde_json::Value = match serde_json::from_str(&line) {
        Ok(reply) => reply,
        Err(_) => {
            eprintln!("Halicarnassus closed the connection without replying.");
            return ExitCode::from(2);
        }
    };
    let output = reply["output"].as_str().unwrap_or_default().trim_end();
    if reply["ok"].as_bool().unwrap_or(false) {
        if !output.is_empty() {
            println!("{output}");
        }
        ExitCode::SUCCESS
    } else {
        eprintln!("{output}");
        ExitCode::FAILURE
    }
}
