//! `hal remote pair`, on a headless server (T-m53m): put a pairing code on
//! offer and show its QR code here, wait for a phone to use it, then ask the
//! person at the terminal whether the digits match before letting it in. The
//! app does the pairing (`src/plugins/cli_server.rs`); this draws and asks.

use std::{
    io::{BufRead as _, IsTerminal as _, Write as _},
    process::ExitCode,
};

/// Modules of light space around the QR code (the spec asks for 4).
const QUIET: usize = 4;

pub fn run() -> ExitCode {
    if !std::io::stdin().is_terminal() {
        eprintln!("`hal remote pair` asks you to compare digits: run it in a terminal.");
        return ExitCode::FAILURE;
    }
    let offer = match ask(&["pair-offer"]) {
        Ok(offer) => offer,
        Err(code) => return code,
    };
    let mut link = "";
    let mut expires_at = 0_u64;
    let mut rows = Vec::new();
    for line in offer.lines() {
        match line.split_once('\t') {
            Some(("link", value)) => link = value,
            Some(("expires", value)) => expires_at = value.parse().unwrap_or(0),
            Some(("qr", row)) => rows.push(row),
            _ => {}
        }
    }
    println!("{}", qr_lines(&rows).join("\n"));
    let minutes = expires_at.saturating_sub(now()).div_ceil(60);
    println!("\nIn the Halicarnassus app, add a computer and scan this, or paste this link:");
    println!("{link}");
    println!("It works once, for {minutes} minutes. Waiting for a phone… (Ctrl-C stops)");

    let asking = match ask(&["pair-wait"]) {
        Ok(asking) => asking,
        Err(code) => return code,
    };
    let fields: Vec<&str> = asking.split('\t').collect();
    let (id, name, digits, computer) = match fields[..] {
        ["asking", id, name, digits, kind] => (id, name, digits, kind == "computer"),
        ["asking", id, name, digits] => (id, name, digits, false),
        ["expired"] => {
            eprintln!("The code expired before a phone used it: run `hal remote pair` again.");
            return ExitCode::FAILURE;
        }
        _ => {
            eprintln!(
                "The code was taken back or used up (another `hal remote pair`?): run it again."
            );
            return ExitCode::FAILURE;
        }
    };
    // What pairing a computer gives it, before the question, in words a
    // headless server's terminal (maybe not a Mac's) reads right.
    if computer {
        println!(
            "\n“{name}” is another computer. It will be able to use this computer's threads and \
             panels, as if you were sitting at it. Unpair it to take that back \
             (`hal remote forget`)."
        );
    }
    let allow = yes(&format!("\n“{name}” asks to pair. It shows {digits}. Do the digits match?"));
    let answer = ["pair-answer", id, if allow { "allow" } else { "deny" }];
    match ask(&answer) {
        Ok(said) => {
            println!("{said}");
            if allow { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
        Err(code) => code,
    }
}

/// Ask `question` with `[y/N]` and read the answer: no unless it's yes
/// (an unreadable or closed stdin is no).
fn yes(question: &str) -> bool {
    print!("{question} [y/N] ");
    // Best effort: the question shows without it once the line is read.
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let read = std::io::stdin().lock().read_line(&mut answer);
    read.is_ok() && matches!(answer.trim(), "y" | "Y" | "yes" | "Yes")
}

/// `hal remote <args…>`: what the app said, or (having printed why) the
/// exit code to stop with.
fn ask(args: &[&str]) -> Result<String, ExitCode> {
    let request: Vec<String> =
        std::iter::once("remote").chain(args.iter().copied()).map(str::to_owned).collect();
    match super::ask(&request) {
        Ok((true, output)) => Ok(output),
        Ok((false, output)) => {
            eprintln!("{output}");
            Err(ExitCode::FAILURE)
        }
        Err(message) => {
            eprintln!("{message}");
            Err(ExitCode::from(2))
        }
    }
}

/// The QR code (`#` dark) in half blocks, two rows a line, black on white
/// whatever the terminal's colours, with its quiet zone.
fn qr_lines(rows: &[&str]) -> Vec<String> {
    let size = rows.len();
    let dark = |x: usize, y: usize| -> bool {
        let (Some(x), Some(y)) = (x.checked_sub(QUIET), y.checked_sub(QUIET)) else {
            return false;
        };
        rows.get(y).and_then(|row| row.as_bytes().get(x)) == Some(&b'#')
    };
    let side = size + 2 * QUIET;
    (0..side)
        .step_by(2)
        .map(|y| {
            let cells: String = (0..side)
                .map(|x| match (dark(x, y), dark(x, y + 1)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                })
                .collect();
            // Black on white: dark modules are the drawn halves.
            format!("\x1b[30;47m{cells}\x1b[0m")
        })
        .collect()
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_lines_pair_rows_and_add_the_quiet_zone() {
        let lines = qr_lines(&["# ", " #"]);
        // 2 modules + 8 of quiet zone = 10 rows, drawn 2 a line.
        assert_eq!(lines.len(), 5);
        let middle = lines[2].trim_start_matches("\x1b[30;47m").trim_end_matches("\x1b[0m");
        assert_eq!(middle.chars().count(), 10);
        // Rows 4 and 5: dark at x 4 (top only) and x 5 (bottom only).
        assert_eq!(middle.chars().nth(4), Some('▀'));
        assert_eq!(middle.chars().nth(5), Some('▄'));
    }
}
