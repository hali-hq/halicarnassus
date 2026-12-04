//! `hal quota`: how much of each provider's allowance is left, per account,
//! so an agent can pick a provider before it starts work.
//!
//! The Usage plugin (`hal.usage`) owns the report: it reads what emitters
//! publish on `hal.allowance/v1` (`hal_sdk::allowance`). This command asks
//! it to read stale sources again, waits a bounded while for those reads to
//! finish, and prints its report. Read-only: refreshing only reads.

use std::time::{Duration, Instant};

use gpui::AsyncApp;

use super::{
    cli::{Reply, fail, ok},
    registry,
    runtime::t::Caller,
};

/// The plugin that writes the report.
const REPORTER: &str = "hal.usage";
/// How long to wait for refreshes before printing what's there.
const REFRESH_WAIT: Duration = Duration::from_secs(10);
/// How often to look whether they're done.
const POLL: Duration = Duration::from_millis(250);

/// What `hal quota …` asked for.
#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    json: bool,
    /// Print what's published without reading anything again.
    cached: bool,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    for arg in args {
        match arg.as_str() {
            "--json" => options.json = true,
            "--cached" => options.cached = true,
            other => return Err(format!("`hal quota` takes no argument `{other}`.")),
        }
    }
    Ok(options)
}

pub(super) async fn run(args: &[String], cx: &mut AsyncApp) -> Reply {
    let options = match parse(args) {
        Ok(options) => options,
        Err(err) => return fail(err),
    };
    // The last JSON answer, once the reads are done: `--json` prints it as is.
    let mut last = None;
    if !options.cached {
        if let Err(err) = call(&["--refresh", "--json"], cx) {
            return fail(err);
        }
        // The reads run in their emitters; wait (bounded) until none is in
        // flight, then print whatever is there, still-refreshing included.
        let deadline = Instant::now() + REFRESH_WAIT;
        loop {
            cx.background_executor().timer(POLL).await;
            match call(&["--json"], cx) {
                Ok(json) if !refreshing(&json) || Instant::now() >= deadline => {
                    last = Some(json);
                    break;
                }
                Ok(_) => {}
                Err(err) => return fail(err),
            }
        }
    }
    let result = match last {
        Some(json) if options.json => Ok(json),
        _ => call(if options.json { &["--json"] } else { &[] }, cx),
    };
    match result {
        Ok(out) => ok(out),
        Err(err) => fail(err),
    }
}

fn call(args: &[&str], cx: &mut AsyncApp) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let caller = Caller { plugin: None, thread: None, cwd: String::new() };
    cx.update(|cx| registry::call_method(REPORTER, "quota", &args, &caller, cx))
        .map_err(|err| format!("Can't read quotas: {REPORTER} answered: {err}"))
}

/// Whether a JSON report says some source is still being read. One that
/// doesn't parse counts as done, so a bad answer doesn't hold the command up.
fn refreshing(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|v| v.get("refreshing")?.as_bool())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(parse(&[]), Ok(Options::default()));
        assert_eq!(parse(&args(&["--json", "--cached"])), Ok(Options { json: true, cached: true }));
        assert!(parse(&args(&["claude"])).is_err());
    }

    #[test]
    fn reads_refreshing() {
        assert!(refreshing(r#"{"now": 1, "refreshing": true, "providers": []}"#));
        assert!(!refreshing(r#"{"now": 1, "refreshing": false, "providers": []}"#));
        assert!(!refreshing("not json"));
    }
}
