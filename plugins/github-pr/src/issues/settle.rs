//! Settling a write whose outcome went unknown, by reading GitHub.
//!
//! Nothing is written again, and only authoritative reads count (not search,
//! which can lag or miss an issue). A create is looked for among the
//! repository's issues changed since it was asked for, by the hidden marker
//! its body carries ([`super::model::marker`]). A comment, and a close's or
//! reopen's comment, is looked for by its marker among the issue's latest
//! comments; a close or reopen is settled by the issue's state. An edit can't
//! be told from the issue alone: the check reports what the issue says now,
//! and it stays unknown.

use hal_sdk::json::Value;

use super::cli;
use super::model::{self, Repo};
use super::ops::{Cmd, For, Run, What};
use super::optable::{Op, Status};

/// A failed check is tried again after this long (seconds) when asked.
pub(crate) const RECHECK_SECS: u64 = 15;
/// Issues read at most when looking for a create (one page).
const PAGE: usize = 100;
/// Margin for clocks (seconds) when asking for issues changed since a create.
const SLACK_SECS: u64 = 300;

/// What a check found.
#[derive(Debug, PartialEq)]
pub(crate) struct Verdict {
    /// The outcome, if it's settled, and the issue's number (0: none).
    pub(crate) found: Option<(Status, u64)>,
    /// Parts of the write it found on GitHub.
    pub(crate) wrote: Vec<String>,
    pub(crate) words: String,
}

fn verdict(found: Option<(Status, u64)>, wrote: Vec<String>, words: String) -> Verdict {
    Verdict { found, wrote, words }
}

/// The run that checks `op`, if there's a way to.
pub(crate) fn run(op: &Op) -> Option<Run> {
    let repo = Repo::parse(&op.repo)?;
    let for_ = For::Settle(op.id.clone());
    if op.method == "issue-create" && op.number == 0 {
        let since = cli::iso(op.started.saturating_sub(SLACK_SECS));
        let path = format!(
            "repos/{repo}/issues?state=all&since={since}&sort=created&direction=desc&per_page={PAGE}"
        );
        let cmd = Cmd::Api { method: "GET", path, body: None };
        return Some(Run::new(for_, repo, 0).then(cmd, What::Raw));
    }
    (op.number > 0).then(|| {
        let args = model::show_args(&repo, op.number);
        Run::new(for_, repo, op.number).then(Cmd::Graphql(args), What::Raw)
    })
}

/// What the check's answer says.
pub(crate) fn judge(op: &Op, answer: &str) -> Verdict {
    if op.method == "issue-create" && op.number == 0 {
        return judge_create(op, answer);
    }
    let issue = match model::parse_show(answer) {
        Ok(i) => i,
        Err(e) => return verdict(None, vec![], format!("Couldn't read #{}: {e}", op.number)),
    };
    let n = issue.number;
    let marker = model::marker(&op.id);
    let commented = issue.comments.iter().any(|c| c.body.contains(&marker));
    let comment = if commented { vec![format!("commented on #{n}")] } else { vec![] };
    let state = |close: bool| {
        let (verb, done) = if close { ("closed", !issue.open) } else { ("reopened", issue.open) };
        if done {
            let mut wrote = comment.clone();
            wrote.push(format!("{verb} #{n}"));
            verdict(
                Some((Status::Done, n)),
                wrote,
                format!("#{n} is {verb} on GitHub: {}", issue.url),
            )
        } else {
            let also = if commented { " Its comment is there." } else { "" };
            let now = if issue.open { "open" } else { "closed" };
            verdict(
                Some((Status::Failed, n)),
                comment.clone(),
                format!("#{n} is {now}, so it wasn't {verb}.{also}"),
            )
        }
    };
    match op.method.as_str() {
        "issue-close" => state(true),
        "issue-reopen" => state(false),
        "issue-comment" if commented => verdict(
            Some((Status::Done, n)),
            comment.clone(),
            format!("The comment is on #{n}: {}", issue.url),
        ),
        "issue-comment" if issue.earlier_comments > 0 => verdict(
            None,
            vec![],
            format!("The comment isn't among #{n}'s latest 100; it may be older."),
        ),
        "issue-comment" => verdict(
            Some((Status::Failed, n)),
            vec![],
            format!("#{n} has no comment from this operation."),
        ),
        _ => {
            let blockers: Vec<String> =
                issue.blocked_by.iter().map(|b| format!("#{}", b.number)).collect();
            let now = if issue.open { "open" } else { "closed" };
            verdict(
                None,
                vec![],
                format!(
                    "#{n} on GitHub now: “{}”, {now}, labels [{}], blocked by [{}]. Compare it \
                     with what you asked for; an edit can't be told apart otherwise.",
                    issue.title,
                    issue.labels.join(", "),
                    blockers.join(", ")
                ),
            )
        }
    }
}

fn judge_create(op: &Op, answer: &str) -> Verdict {
    let Some(Value::Array(items)) = Value::parse(answer) else {
        return verdict(None, vec![], "GitHub's list of issues wasn't readable.".into());
    };
    let marker = model::marker(&op.id);
    let found: Vec<(u64, String, String)> = items
        .iter()
        .filter(|i| i.get("pull_request").is_none())
        .filter(|i| i.get("body").and_then(Value::as_str).is_some_and(|b| b.contains(&marker)))
        .filter_map(|i| {
            let n = i.get("number")?.as_f64()? as u64;
            let state = i.get("state").and_then(Value::as_str).unwrap_or_default().to_owned();
            let url = i.get("html_url").and_then(Value::as_str).unwrap_or_default().to_owned();
            Some((n, state, url))
        })
        .collect();
    match found.as_slice() {
        [] if items.len() >= PAGE => verdict(
            None,
            vec![],
            format!(
                "More than {PAGE} issues changed since it was asked for, and none of the newest \
                 carries this operation's marker. Look for it by hand before filing it again."
            ),
        ),
        [] => verdict(
            Some((Status::Failed, 0)),
            vec![],
            "No issue changed since it was asked for carries this operation's marker: it wasn't \
             created. File it again under a new --op."
                .into(),
        ),
        [(n, state, url), rest @ ..] => {
            let dupes = if rest.is_empty() {
                String::new()
            } else {
                let others: Vec<String> = rest.iter().map(|(n, ..)| format!("#{n}")).collect();
                format!(
                    " More issues carry the same marker ({}): tell the user, they're duplicates.",
                    others.join(", ")
                )
            };
            verdict(
                Some((Status::Done, *n)),
                vec![format!("created #{n}")],
                format!("Created #{n} ({state}): {url}.{dupes}"),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(method: &str, number: u64) -> Op {
        Op {
            id: "fix-k3f9".into(),
            method: method.into(),
            repo: "o/r".into(),
            number,
            started: 1_000_000,
            write: true,
            ..Op::default()
        }
    }

    #[test]
    fn creates_are_found_by_their_marker_in_a_direct_read() {
        let o = op("issue-create", 0);
        let Some(run) = run(&o) else { panic!() };
        let (args, _) = run.steps[0].cmd.args();
        let path = args.iter().find(|a| a.starts_with("repos/o/r/issues?")).unwrap();
        assert!(
            path.contains("state=all") && path.contains("since=1970-01-12T13:41:40Z"),
            "{path}"
        );
        let one = r#"[{"number":11,"body":"other"},{"number":12,"state":"open","html_url":"u","body":"x\n<!-- hal-op: fix-k3f9 -->"}]"#;
        assert_eq!(judge(&o, one).found, Some((Status::Done, 12)));
        let pr = r#"[{"number":13,"pull_request":{},"body":"<!-- hal-op: fix-k3f9 -->"}]"#;
        assert_eq!(judge(&o, pr).found, Some((Status::Failed, 0)), "not found means not written");
        let near = r#"[{"number":9,"body":"<!-- hal-op: fix-k3f9-b -->"}]"#;
        assert_eq!(judge(&o, near).found, Some((Status::Failed, 0)), "a near match isn't it");
        let full = format!("[{}]", vec![r#"{"number":1,"body":""}"#; PAGE].join(","));
        assert_eq!(judge(&o, &full).found, None, "a full page can't rule it out");
        let m = "<!-- hal-op: fix-k3f9 -->";
        let two = format!(
            r#"[{{"number":12,"state":"open","body":"{m}"}},{{"number":13,"state":"open","body":"{m}"}}]"#
        );
        let v = judge(&o, &two);
        assert_eq!(v.found, Some((Status::Done, 12)));
        assert!(v.words.contains("#13"));
    }

    fn issue(state: &str, comment: &str) -> String {
        format!(
            r#"{{"data":{{"repository":{{"issue":{{"number":4,"title":"T","url":"u","state":"{state}",
            "labels":{{"nodes":[]}},"blockedBy":{{"totalCount":0,"nodes":[]}},"blocking":{{"totalCount":0,"nodes":[]}},
            "body":"","comments":{{"totalCount":1,"nodes":[{{"body":"{comment}"}}]}}}}}}}}}}"#
        )
    }

    #[test]
    fn closes_reopens_and_comments_settle_by_reading_the_issue() {
        let marked = "hi\\n\\n<!-- hal-op: fix-k3f9 -->";
        let closed = judge(&op("issue-close", 4), &issue("CLOSED", marked));
        assert_eq!(closed.found, Some((Status::Done, 4)));
        assert_eq!(closed.wrote, ["commented on #4", "closed #4"]);
        // Cut off after the comment, before the close: partly written.
        let open = judge(&op("issue-close", 4), &issue("OPEN", marked));
        assert_eq!(open.found, Some((Status::Failed, 4)));
        assert_eq!(open.wrote, ["commented on #4"]);
        assert!(judge(&op("issue-close", 4), &issue("OPEN", "")).wrote.is_empty());
        let reopened = judge(&op("issue-reopen", 4), &issue("OPEN", ""));
        assert_eq!(reopened.found, Some((Status::Done, 4)));
        let comment = judge(&op("issue-comment", 4), &issue("OPEN", marked));
        assert_eq!(comment.found, Some((Status::Done, 4)));
        let missing = judge(&op("issue-comment", 4), &issue("OPEN", "other"));
        assert_eq!(missing.found, Some((Status::Failed, 4)));
        let edit = judge(&op("issue-edit", 4), &issue("OPEN", ""));
        assert_eq!(edit.found, None);
        assert!(edit.words.contains("Compare it"));
    }
}
