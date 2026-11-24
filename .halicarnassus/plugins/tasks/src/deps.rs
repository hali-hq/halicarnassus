//! Blocked-by links between issues, and which issues are ready to hand out.
//!
//! An issue lists the ids of the issues it waits for (`blocked-by` in its
//! file). A blocker is resolved once it's done or canceled: canceled means
//! the work won't happen, so waiting for it would stall the issue for good
//! (`show` still names a canceled blocker, so whoever picks the issue up can
//! check it still makes sense). A blocker whose file is missing (deleted, or
//! only on another branch) isn't resolved: it blocks until it's back or the
//! link is removed.
//!
//! Links are checked when they're added (no unknown ids, no self-references,
//! no loops), but files edited by hand or merged from two branches can still
//! hold a loop. Nothing here walks forever on one: readiness looks only at an
//! issue's direct blockers, and the walks keep a visited set.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::store::{Issue, Status, normalize_id};

/// Ids from `--blocked-by`/`--unblock` values: repeatable, and each may be a
/// comma- or space-separated list.
pub fn parse_ids(values: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in values.iter().flat_map(|v| v.split([',', ' '])).filter(|s| !s.trim().is_empty()) {
        let id = normalize_id(id);
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn find<'a>(issues: &'a [Issue], id: &str) -> Option<&'a Issue> {
    issues.iter().find(|i| i.id == id)
}

/// Whether a blocker no longer holds anything up (missing ids still do).
pub fn resolved(issues: &[Issue], blocker: &str) -> bool {
    find(issues, blocker).is_some_and(|b| b.status.closed())
}

/// The blockers of `issue` still holding it up, in the order it lists them.
pub fn open_blockers<'a>(issue: &'a Issue, issues: &[Issue]) -> Vec<&'a str> {
    issue.blocked_by.iter().map(String::as_str).filter(|b| !resolved(issues, b)).collect()
}

/// The issues that list `id` as a blocker.
pub fn blocks<'a>(issues: &'a [Issue], id: &str) -> Vec<&'a Issue> {
    issues.iter().filter(|i| i.blocked_by.iter().any(|b| b == id)).collect()
}

/// Ready to hand out: todo, unclaimed, and every blocker resolved.
pub fn ready(issue: &Issue, issues: &[Issue], claimed: bool) -> bool {
    issue.status == Status::Todo && !claimed && open_blockers(issue, issues).is_empty()
}

/// The shortest chain of blocked-by links from `from` to `to`, both ends
/// included (`[from, …, to]`), if there is one.
pub fn path(issues: &[Issue], from: &str, to: &str) -> Option<Vec<String>> {
    let mut came_from: BTreeMap<String, String> = BTreeMap::new();
    let mut seen = BTreeSet::from([from.to_owned()]);
    let mut queue = VecDeque::from([from.to_owned()]);
    while let Some(id) = queue.pop_front() {
        if id == to {
            let mut chain = vec![id];
            while let Some(prev) = came_from.get(chain.last()?) {
                chain.push(prev.clone());
            }
            chain.reverse();
            return Some(chain);
        }
        for next in find(issues, &id).map(|i| i.blocked_by.as_slice()).unwrap_or_default() {
            if seen.insert(next.clone()) {
                came_from.insert(next.clone(), id.clone());
                queue.push_back(next.clone());
            }
        }
    }
    None
}

/// A loop through `issue`'s blockers back to itself (`[issue, blocker, …,
/// issue]`), if its file holds one.
pub fn cycle(issue: &Issue, issues: &[Issue]) -> Option<Vec<String>> {
    issue.blocked_by.iter().find_map(|b| {
        let mut chain = path(issues, b, &issue.id)?;
        chain.insert(0, issue.id.clone());
        Some(chain)
    })
}

/// Make `issue` wait for `blocker`. Refuses ids not in `issues`, the issue
/// itself, and links that would close a loop. Adding a link it has is fine.
pub fn add(issue: &mut Issue, blocker: &str, issues: &[Issue]) -> Result<(), String> {
    if blocker == issue.id {
        return Err(format!("{blocker} can't block itself."));
    }
    if find(issues, blocker).is_none() {
        return Err(format!("There's no issue {blocker} in this checkout's .tasks/."));
    }
    if let Some(chain) = path(issues, blocker, &issue.id) {
        return Err(format!(
            "{blocker} already waits for {} ({}), so {} waiting for {blocker} would be a loop.",
            issue.id,
            chain.join(" → "),
            issue.id
        ));
    }
    if !issue.blocked_by.iter().any(|b| b == blocker) {
        issue.blocked_by.push(blocker.to_owned());
    }
    Ok(())
}

/// Stop `issue` waiting for `blocker` (which needn't exist any more).
pub fn remove(issue: &mut Issue, blocker: &str) -> Result<(), String> {
    let before = issue.blocked_by.len();
    issue.blocked_by.retain(|b| b != blocker);
    if issue.blocked_by.len() == before {
        return Err(format!("{} isn't blocked by {blocker}.", issue.id));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(id: &str, status: Status, blocked_by: &[&str]) -> Issue {
        Issue {
            id: id.into(),
            title: format!("Issue {id}"),
            status,
            priority: 0,
            size: 0,
            labels: Vec::new(),
            blocked_by: blocked_by.iter().map(|&b| b.to_owned()).collect(),
            created: 0,
            updated: 0,
            description: String::new(),
            comments: Vec::new(),
        }
    }

    #[test]
    fn ids_are_normalized_and_split() {
        assert_eq!(normalize_id(" t-K3F9 "), "T-k3f9");
        assert_eq!(normalize_id("x"), "x");
        assert_eq!(
            parse_ids(&["T-aaaa,t-BBBB", "T-cccc T-aaaa", ""]),
            ["T-aaaa", "T-bbbb", "T-cccc"]
        );
    }

    #[test]
    fn ready_needs_todo_unclaimed_and_resolved_blockers() {
        let issues = vec![
            issue("T-done", Status::Done, &[]),
            issue("T-cncl", Status::Canceled, &[]),
            issue("T-open", Status::Todo, &[]),
            issue("T-a", Status::Todo, &["T-done", "T-cncl"]),
            issue("T-b", Status::Todo, &["T-done", "T-open"]),
            issue("T-c", Status::Todo, &["T-gone"]),
            issue("T-d", Status::Backlog, &[]),
            issue("T-e", Status::InProgress, &[]),
        ];
        let ready_ids: Vec<&str> =
            issues.iter().filter(|i| ready(i, &issues, false)).map(|i| i.id.as_str()).collect();
        assert_eq!(ready_ids, ["T-open", "T-a"]);
        assert!(!ready(&issues[2], &issues, true), "claimed isn't ready");
        assert_eq!(open_blockers(&issues[4], &issues), ["T-open"]);
        assert_eq!(
            open_blockers(&issues[5], &issues),
            ["T-gone"],
            "a missing blocker still blocks"
        );
        let blocked_by_done: Vec<&str> =
            blocks(&issues, "T-done").iter().map(|i| i.id.as_str()).collect();
        assert_eq!(blocked_by_done, ["T-a", "T-b"]);
    }

    #[test]
    fn add_rejects_self_unknown_and_loops() {
        // T-a waits for T-b, which waits for T-c.
        let issues = vec![
            issue("T-a", Status::Todo, &["T-b"]),
            issue("T-b", Status::Todo, &["T-c"]),
            issue("T-c", Status::Todo, &[]),
        ];
        let mut c = issues[2].clone();
        assert!(add(&mut c, "T-c", &issues).unwrap_err().contains("itself"));
        assert!(add(&mut c, "T-zzzz", &issues).unwrap_err().contains("no issue"));
        let err = add(&mut c, "T-a", &issues).unwrap_err();
        assert!(err.contains("T-a → T-b → T-c"), "{err}");
        assert!(c.blocked_by.is_empty());

        let mut a = issues[0].clone();
        add(&mut a, "T-c", &issues).unwrap();
        add(&mut a, "T-c", &issues).unwrap();
        assert_eq!(a.blocked_by, ["T-b", "T-c"], "adding twice keeps one link");

        remove(&mut a, "T-b").unwrap();
        assert!(remove(&mut a, "T-b").is_err());
        assert_eq!(a.blocked_by, ["T-c"]);
    }

    #[test]
    fn loops_from_hand_edits_are_found_and_dont_hang() {
        let issues = vec![
            issue("T-a", Status::Todo, &["T-b"]),
            issue("T-b", Status::Todo, &["T-c", "T-gone"]),
            issue("T-c", Status::Todo, &["T-a"]),
            issue("T-d", Status::Todo, &["T-a"]),
        ];
        assert_eq!(cycle(&issues[0], &issues).unwrap(), ["T-a", "T-b", "T-c", "T-a"]);
        assert_eq!(cycle(&issues[3], &issues), None, "waits on a loop, but isn't in one");
        assert!(!ready(&issues[0], &issues, false));
        assert_eq!(path(&issues, "T-d", "T-gone").unwrap(), ["T-d", "T-a", "T-b", "T-gone"]);
    }
}
