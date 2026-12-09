//! `hal log`: the app's log, or one plugin's (see [`crate::log`]), and
//! turning on writing it to disk.

use std::time::{Duration, Instant};

use gpui::{App, AsyncApp};

use super::{
    cli::{Reply, fail, ok},
    registry,
};
use crate::log::{self as applog, Line};

/// How many lines `hal log` prints when not told.
const DEFAULT_LINES: usize = 100;
/// How long `hal log --disk` waits for the user to answer.
const ANSWER_WAIT: Duration = Duration::from_secs(120);

/// What `hal log …` asked for.
#[derive(Debug, Default, PartialEq)]
struct Args {
    plugin: Option<String>,
    lines: Option<usize>,
    follow: bool,
    /// `--disk [minutes|off]`: `Some(0)` is off.
    disk: Option<u32>,
    /// Only lines after this `seq` (`--after`, for `hal log --follow`).
    after: u64,
    /// End with `#cursor <seq>`, the newest line so far (for `--follow`).
    cursor: bool,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut args = args.iter().map(String::as_str).peekable();
    while let Some(arg) = args.next() {
        match arg {
            "-n" | "--lines" => {
                let n = args.next().ok_or("-n needs a number of lines.")?;
                parsed.lines =
                    Some(n.parse().map_err(|_| format!("-n needs a number of lines, not “{n}”."))?);
            }
            "-f" | "--follow" => parsed.follow = true,
            "--disk" => {
                parsed.disk = Some(match args.peek().copied() {
                    Some("off") => {
                        args.next();
                        0
                    }
                    Some(n) if n.chars().all(|c| c.is_ascii_digit()) => {
                        args.next();
                        match n.parse::<u32>() {
                            Ok(m) if (1..=applog::MAX_DISK_MINUTES).contains(&m) => m,
                            _ => {
                                return Err(format!(
                                    "--disk takes 1 to {} minutes, or off.",
                                    applog::MAX_DISK_MINUTES
                                ));
                            }
                        }
                    }
                    _ => applog::DEFAULT_DISK_MINUTES,
                });
            }
            "--after" => {
                let seq = args.next().ok_or("--after needs a line number.")?;
                parsed.after = seq
                    .parse()
                    .map_err(|_| format!("--after needs a line number, not “{seq}”."))?;
            }
            "--cursor" => parsed.cursor = true,
            other if parsed.plugin.is_none() && !other.starts_with('-') => {
                parsed.plugin = Some(other.to_owned())
            }
            other => return Err(format!("`hal log` doesn't take “{other}”.")),
        }
    }
    if parsed.disk.is_some() && (parsed.plugin.is_some() || parsed.follow) {
        return Err("--disk goes on its own: it covers every log.".into());
    }
    Ok(parsed)
}

pub(super) async fn run(args: &[String], usage: &str, cx: &mut AsyncApp) -> Reply {
    let args = match parse(args) {
        Ok(args) => args,
        Err(why) => return fail(format!("{why}\n\n{usage}")),
    };
    if let Some(minutes) = args.disk {
        return disk(minutes, cx).await;
    }
    if args.follow {
        // The `hal` command follows by asking again (`--after`); the hal
        // tool can't print as lines come.
        return fail(
            "--follow keeps printing until it's stopped, so it only works in a terminal. Run `hal log` \
             again to see what's new.",
        );
    }
    cx.update(|cx| show(&args, cx))
}

fn show(args: &Args, cx: &App) -> Reply {
    let plugin = match &args.plugin {
        None => None,
        // A plugin that never loaded is logged under its crate's name.
        Some(name) => match registry::resolve_id(name, cx) {
            Ok(id) => Some(id),
            Err(_) if !applog::lines(Some(name), 0, 1).is_empty() => Some(name.clone()),
            Err(why) => return fail(why),
        },
    };
    let limit = args.lines.unwrap_or(DEFAULT_LINES);
    let (lines, cursor) = applog::follow(plugin.as_deref(), args.after, limit);
    let mut out: Vec<String> = lines.iter().map(|l| format_line(l, plugin.is_some())).collect();
    if args.cursor {
        // What `--follow` asks after next time.
        out.push(format!("#cursor {cursor}"));
        return ok(out.join("\n"));
    }
    if out.is_empty() {
        out.push(match &plugin {
            Some(id) => format!("{id} hasn't printed anything, and the app hasn't said anything about it, since it started."),
            None => "Nothing logged yet.".into(),
        });
    }
    if let Some(until) = applog::disk_until() {
        out.push(format!(
            "(Also writing to {} until {}.)",
            applog::disk_path().display(),
            applog::hh_mm(until)
        ));
    }
    ok(out.join("\n"))
}

/// The last `n` lines of plugin `id`'s log, indented for `hal status`.
pub(super) fn tail(id: &str, n: usize) -> Option<String> {
    let lines = applog::lines(Some(id), 0, n);
    let shown: Vec<String> = lines
        .iter()
        .map(|l| format!("    {}", format_line(l, true).replace('\n', "\n    ")))
        .collect();
    (!shown.is_empty()).then(|| shown.join("\n"))
}

/// "17:03:01.123  text", continuation lines under the text. In a plugin's
/// log the app's own lines say `app:`, to tell them from the plugin's.
fn format_line(line: &Line, plugin_log: bool) -> String {
    let marker = if plugin_log && line.host { "app: " } else { "" };
    let indent = " ".repeat(14);
    let text = line.text.lines().collect::<Vec<_>>().join(&format!("\n{indent}"));
    format!("{}  {marker}{text}", applog::clock(line.at_ms, false))
}

/// `--disk`: stop now (0), or ask the user to allow `minutes` of it and wait
/// for their answer.
async fn disk(minutes: u32, cx: &mut AsyncApp) -> Reply {
    let path = applog::disk_path();
    if minutes == 0 {
        return match applog::disk_until() {
            Some(_) => {
                applog::set_disk(0);
                cx.update(super::log_to_disk_changed);
                ok(format!("Stopped writing the log to {}.", path.display()))
            }
            None => ok("The log isn't being written to disk."),
        };
    }
    let before = applog::last_seq();
    cx.update(|cx| crate::processes::grants::request_disk_log(minutes, cx));
    let asked = Instant::now();
    while cx.update(|cx| crate::processes::grants::is_disk_log_pending(cx)) {
        if asked.elapsed() > ANSWER_WAIT {
            let place = if crate::headless() {
                "in Halicarnassus on each paired computer that's connected"
            } else {
                "in this app's window, and in Halicarnassus on each paired computer that's \
                 connected"
            };
            return fail(format!(
                "The user hasn't answered yet. The question waits {place}. `hal log --disk` \
                 again later says whether it's on."
            ));
        }
        cx.background_executor().timer(Duration::from_millis(250)).await;
    }
    match applog::disk_until() {
        Some(until) => ok(format!(
            "Writing the log to {} until {}. `hal log --disk off` stops it sooner.",
            path.display(),
            applog::hh_mm(until)
        )),
        // Allowed, but the file couldn't be opened or written.
        None => match applog::disk_failure(before) {
            Some(why) => fail(format!("The log can't be written to disk: {why}")),
            None => fail("The user didn't allow writing the log to disk."),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args, String> {
        parse(&list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn parses_a_plugin_and_options() {
        let parsed = args(&["hal.sidebar", "-n", "20", "--follow"]).unwrap();
        assert_eq!(parsed.plugin.as_deref(), Some("hal.sidebar"));
        assert_eq!(parsed.lines, Some(20));
        assert!(parsed.follow);
        assert_eq!(args(&[]).unwrap(), Args::default());
        assert!(args(&["a", "b"]).is_err());
        assert!(args(&["-n", "x"]).is_err());
    }

    #[test]
    fn disk_takes_minutes_or_off_on_its_own() {
        assert_eq!(args(&["--disk"]).unwrap().disk, Some(applog::DEFAULT_DISK_MINUTES));
        assert_eq!(args(&["--disk", "45"]).unwrap().disk, Some(45));
        assert_eq!(args(&["--disk", "off"]).unwrap().disk, Some(0));
        assert!(args(&["--disk", "0"]).is_err());
        assert!(args(&["--disk", "100000"]).is_err());
        assert!(args(&["hal.sidebar", "--disk"]).is_err());
    }

    #[test]
    fn plugin_logs_mark_the_apps_lines() {
        let line = |host| Line {
            seq: 1,
            at_ms: 0,
            plugin: Some("p".into()),
            host,
            text: "one\ntwo".into(),
        };
        let shown = format_line(&line(true), true);
        assert!(shown.contains("  app: one\n"));
        assert!(shown.ends_with(&format!("\n{}two", " ".repeat(14))));
        assert!(!format_line(&line(false), true).contains("app:"));
        assert!(!format_line(&line(true), false).contains("app:"));
    }
}
