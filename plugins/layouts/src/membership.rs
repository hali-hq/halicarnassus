//! `has-terminals`: whether the layout still has a terminal, in any
//! workspace's panes, tabs or Back and Forward, under any context. The host
//! asks it before closing a terminal for good (stage 2 of
//! `docs/design/desktop-remote-terminals.md`, "Membership"), so the answer
//! comes from the layout's own state, never from what was last drawn.
//!
//! It's a bounded read: no host calls, nothing allocated per reference, and
//! past [`WORK_LIMIT`] references examined, what isn't found yet is
//! [`Membership::Unsure`].

use crate::workspaces::Workspaces;

/// The most identities one call asks about.
pub const MAX_IDENTITIES: usize = 128;

/// The most references one call examines. Past it, every identity not
/// found yet answers [`Membership::Unsure`].
pub const WORK_LIMIT: usize = 8192;

/// The answer for one identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Membership {
    Yes,
    No,
    Unsure,
}

impl Membership {
    pub fn word(self) -> &'static str {
        match self {
            Membership::Yes => "yes",
            Membership::No => "no",
            Membership::Unsure => "unsure",
        }
    }
}

/// What a reference starts with when it names this device's terminal.
const LOCAL: &str = "terminal:";
/// …and a paired computer's, after `remote:<server>:`.
const REMOTE: &str = "remote:";
/// What separates a reference from its context.
const CONTEXT: &str = "#ctx=";

/// `has-terminals [server₁, process₁, …]`: the arguments as (server,
/// process) pairs, at most [`MAX_IDENTITIES`] of them.
pub fn parse_args(args: &[String]) -> Result<Vec<(&str, &str)>, String> {
    if args.is_empty() || !args.len().is_multiple_of(2) {
        return Err("has-terminals takes (server, process) pairs.".into());
    }
    if args.len() / 2 > MAX_IDENTITIES {
        return Err(format!("has-terminals takes at most {MAX_IDENTITIES} identities."));
    }
    let (pairs, _) = args.as_chunks::<2>();
    Ok(pairs.iter().map(|[server, process]| (server.as_str(), process.as_str())).collect())
}

/// For each (server, process) asked, in order: whether a reference to that
/// terminal is anywhere in `ws`. `server` is empty for this device's own
/// `terminal:<process>`, or a paired computer's id for its
/// `remote:<server>:terminal:<process>`, with any context after either.
pub fn has_terminals(ws: &Workspaces, asked: &[(&str, &str)]) -> Vec<Membership> {
    has_terminals_within(ws, asked, WORK_LIMIT)
}

fn has_terminals_within(ws: &Workspaces, asked: &[(&str, &str)], limit: usize) -> Vec<Membership> {
    let mut found = vec![false; asked.len()];
    // The asked identities, sorted, for a binary search per reference.
    let mut sorted: Vec<usize> = (0..asked.len()).filter(|ix| !asked[*ix].1.is_empty()).collect();
    sorted.sort_unstable_by_key(|ix| asked[*ix]);
    let mut left = sorted.len();
    let mut examined = 0usize;
    let mut visit = |reference: &str| {
        if left == 0 {
            return false;
        }
        if examined == limit {
            return false;
        }
        examined += 1;
        let Some((server, rest)) = terminal_of(reference) else { return true };
        // The identity is followed by the end, or by exactly `#ctx=`: each
        // place the context could start is a candidate, so `term-run-1`
        // never matches `term-run-10`.
        let ends = rest.match_indices(CONTEXT).map(|(at, _)| at).chain([rest.len()]);
        for end in ends {
            let Some(process) = rest.get(..end) else { continue };
            let key = (server, process);
            let start = sorted.partition_point(|ix| asked[*ix] < key);
            for ix in &sorted[start..] {
                if asked[*ix] != key {
                    break;
                }
                if !found[*ix] {
                    found[*ix] = true;
                    left -= 1;
                }
            }
        }
        true
    };
    // What a thread's removal released is still the layout's until
    // hal.terminal parks it.
    let complete = ws.list.iter().all(|w| w.tiling.visit_references(&mut visit))
        && ws.released().iter().all(|r| visit(r));
    found
        .into_iter()
        .zip(asked)
        .map(|(found, (_, process))| match (found, complete || left == 0) {
            (true, _) => Membership::Yes,
            // An empty process names nothing a reference can hold.
            (false, _) if process.is_empty() => Membership::No,
            (false, true) => Membership::No,
            (false, false) => Membership::Unsure,
        })
        .collect()
}

/// Whether `reference` names a terminal, this device's or a paired
/// computer's.
pub fn is_terminal(reference: &str) -> bool {
    terminal_of(reference).is_some()
}

/// The server ("" for this device) and what follows `terminal:` in
/// `reference`, if it names a terminal.
fn terminal_of(reference: &str) -> Option<(&str, &str)> {
    if let Some(rest) = reference.strip_prefix(LOCAL) {
        return Some(("", rest));
    }
    let (server, inner) = reference.strip_prefix(REMOTE)?.split_once(':')?;
    Some((server, inner.strip_prefix(LOCAL)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiling::Tiling;

    const SERVER: &str = "0123456789abcdef";

    /// One workspace, one pane, a tab for each of `shows`.
    fn ws_showing(shows: &[&str]) -> Workspaces {
        let tabs: Vec<[&str; 1]> = shows.iter().map(|s| [*s]).collect();
        let tabs: Vec<&[&str]> = tabs.iter().map(|t| t.as_slice()).collect();
        Workspaces::from_tiling(Tiling::of_panes(&[&tabs]))
    }

    fn remote(process: &str, ctx: Option<&str>) -> String {
        let base = format!("remote:{SERVER}:terminal:{process}");
        ctx.map_or_else(|| base.clone(), |c| format!("{base}#ctx={c}"))
    }

    #[test]
    fn a_prefix_of_another_process_never_matches() {
        let ws = ws_showing(&[&remote("term-run-10", None), "terminal:term-run-20#ctx={}"]);
        let asked = [(SERVER, "term-run-1"), ("", "term-run-2"), (SERVER, "term-run-10")];
        assert_eq!(has_terminals(&ws, &asked), [Membership::No, Membership::No, Membership::Yes]);
    }

    #[test]
    fn any_context_matches_and_servers_are_kept_apart() {
        let ws = ws_showing(&[
            &remote("t1", Some(r#"{"project":"/p"}"#)),
            "terminal:t2",
            "remote:fedcba9876543210:terminal:t3",
        ]);
        let asked = [(SERVER, "t1"), ("", "t2"), (SERVER, "t3"), ("", "t1")];
        assert_eq!(
            has_terminals(&ws, &asked),
            [Membership::Yes, Membership::Yes, Membership::No, Membership::No]
        );
    }

    #[test]
    fn back_and_forward_count() {
        let kept = remote("kept", Some("{}"));
        let tab: &[&str] = &["file:/elsewhere", &kept];
        let ws = Workspaces::from_tiling(Tiling::of_panes(&[&[tab]]));
        assert_eq!(has_terminals(&ws, &[(SERVER, "kept")]), [Membership::Yes]);
    }

    #[test]
    fn past_the_work_limit_what_isnt_found_is_unsure() {
        let shows: Vec<String> = (0..20).map(|n| format!("file:/f{n}")).collect();
        let mut shows: Vec<&str> = shows.iter().map(String::as_str).collect();
        shows.insert(0, "terminal:early");
        let ws = ws_showing(&shows);
        let asked = [("", "early"), ("", "missing")];
        assert_eq!(has_terminals_within(&ws, &asked, 5), [Membership::Yes, Membership::Unsure]);
        assert_eq!(has_terminals(&ws, &asked), [Membership::Yes, Membership::No]);
    }

    #[test]
    fn arguments_are_pairs_and_bounded() {
        let args = |n: usize| (0..n).map(|n| n.to_string()).collect::<Vec<_>>();
        assert!(parse_args(&args(0)).is_err());
        assert!(parse_args(&args(3)).is_err());
        assert_eq!(parse_args(&args(256)).map(|v| v.len()), Ok(128));
        assert!(parse_args(&args(258)).is_err());
    }
}

/// The worst batch, timed: 128 identities, none there, over a layout past
/// the work limit. `cargo test --release -p layouts worst_batch -- --ignored
/// --nocapture`.
#[cfg(test)]
mod worst {
    use super::*;
    use crate::tiling::Tiling;

    /// A tab's history of `n` references like a busy pane's, terminals
    /// with context among them.
    fn history(ws: usize, pane: usize, tab: usize) -> Vec<String> {
        (0..31)
            .map(|n| match n % 3 {
                0 => format!(
                    "remote:0123456789abcdef:terminal:term-run-{ws}-{pane}-{tab}-{n}#ctx={{\"project\":\"/Users/me/src/app\",\"thread\":\"t-{n}\"}}"
                ),
                1 => format!("file:/Users/me/src/app/src/module_{ws}_{pane}_{tab}_{n}.rs"),
                _ => format!("thread:00000000-0000-0000-0000-{ws:04}{pane:04}{n:04}"),
            })
            .collect()
    }

    pub fn big_layout() -> (Workspaces, usize) {
        let mut ws = Workspaces::default();
        ws.list.clear();
        let mut count = 0;
        for w in 0..10 {
            let tabs: Vec<Vec<Vec<String>>> =
                (0..10).map(|p| (0..3).map(|t| history(w, p, t)).collect()).collect();
            count += tabs.iter().flatten().flatten().count();
            let refs: Vec<Vec<Vec<&str>>> = tabs
                .iter()
                .map(|p| p.iter().map(|t| t.iter().map(String::as_str).collect()).collect())
                .collect();
            let refs: Vec<Vec<&[&str]>> =
                refs.iter().map(|p| p.iter().map(Vec::as_slice).collect()).collect();
            let refs: Vec<&[&[&str]]> = refs.iter().map(Vec::as_slice).collect();
            ws.push_for_test(Tiling::of_panes(&refs));
        }
        (ws, count)
    }

    #[test]
    #[ignore]
    fn worst_batch() {
        let (ws, count) = big_layout();
        let asked: Vec<(String, String)> = (0..MAX_IDENTITIES)
            .map(|n| ("0123456789abcdef".into(), format!("term-run-x-{n}")))
            .collect();
        let asked: Vec<(&str, &str)> =
            asked.iter().map(|(s, p)| (s.as_str(), p.as_str())).collect();
        let runs = 200;
        let started = std::time::Instant::now();
        for _ in 0..runs {
            let answers = has_terminals(&ws, &asked);
            assert!(answers.iter().all(|a| *a == Membership::Unsure));
        }
        let each = started.elapsed() / runs;
        println!("{count} references, {} identities: {each:?} a call", asked.len());
    }
}

/// Writes the worst batch's layout as `hal.layouts`' saved storage, to time
/// it on a release host: `HAL_BIG_LAYOUT=<file> cargo test -p layouts
/// write_big_layout -- --ignored`.
#[cfg(test)]
#[test]
#[ignore]
fn write_big_layout() {
    use hal_sdk::json::Persist;
    let (ws, _) = worst::big_layout();
    let mut kv = std::collections::BTreeMap::new();
    kv.insert("workspaces".to_owned(), hal_sdk::json::Value::String(ws.to_json().to_string()));
    let path = std::env::var("HAL_BIG_LAYOUT").expect("HAL_BIG_LAYOUT");
    std::fs::write(path, hal_sdk::json::Value::Object(kv).to_string()).unwrap();
}
