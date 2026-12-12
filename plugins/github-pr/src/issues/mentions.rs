//! The workspace repository's open issues, offered to `@`-mention in the
//! composer as `@issue:<n>`. A mention sends the agent what the list knows
//! of the issue (its labels and blockers; the body needs `issue-show`), and
//! its chip opens the issue in the Issues pane (`open-issue`).

use std::fmt::Write as _;

use hal_sdk::*;

use super::claims::Claims;
use super::model::{self, Issue, Repo};
use super::{Listing, old_tasks};
use super::{ready, view};

/// How the composer writes a mention of an issue: `@issue:12`.
pub(crate) const KIND: &str = "issue";
/// The call method a chip's click runs.
pub(crate) const OPEN_METHOD: &str = "open-issue";
/// Issues offered at most: the composer shows a handful and filters these.
const MAX_OFFERED: usize = 500;
/// Title characters kept on a mention's chip.
const CHIP_TITLE_CHARS: usize = 24;

/// What's offered for `folder`, whose repository is `repo`, from its open
/// list: most urgent first, then most recently updated. Empty withdraws
/// them.
pub(crate) fn source(
    repo: &Repo,
    folder: &str,
    listing: Option<&Listing>,
    claims: &Claims,
) -> MentionSource {
    let mut issues: Vec<&Issue> = listing.map(|l| l.issues.iter().collect()).unwrap_or_default();
    // A priority of 0 (none) sorts after low.
    issues.sort_by_key(|i| (i.priority().wrapping_sub(1), std::cmp::Reverse(i.updated)));
    let items = issues
        .into_iter()
        .filter(|i| i.open)
        .take(MAX_OFFERED)
        .map(|i| Mentionable {
            token: i.number.to_string(),
            title: i.title.trim().to_owned(),
            detail: detail(i),
            label: chip_label(i),
            icon: view::state_look(i, ready::is_ready(i, repo, claims)).0.into(),
            context: context(repo, i),
        })
        .collect();
    offer(vec![folder.to_owned()], items)
}

/// Nothing offered (no repository here configured for issues).
pub(crate) fn none() -> MentionSource {
    offer(Vec::new(), Vec::new())
}

fn offer(folders: Vec<String>, items: Vec<Mentionable>) -> MentionSource {
    MentionSource {
        plugin: String::new(),
        kind: KIND.into(),
        name: "Issues".into(),
        icon: "circle".into(),
        folders,
        open_method: OPEN_METHOD.into(),
        items,
    }
}

/// `#12 · high · size m · in progress`, as the Issues pane words them.
fn detail(issue: &Issue) -> String {
    let mut parts = vec![format!("#{}", issue.number)];
    parts.extend(view::fields(issue));
    if issue.has_label(model::IN_PROGRESS) {
        parts.push(model::IN_PROGRESS.into());
    }
    parts.join(" · ")
}

/// A mention's chip: the number and the start of the title.
fn chip_label(issue: &Issue) -> String {
    let title = issue.title.trim();
    let mut short: String = title.chars().take(CHIP_TITLE_CHARS).collect();
    if short.len() < title.len() {
        // Back to the last word when one ends in the second half (unless
        // the cut already falls between words).
        let at_word = title.chars().nth(CHIP_TITLE_CHARS).is_some_and(char::is_whitespace);
        if !at_word
            && let Some((words, _)) = short.rsplit_once(' ')
            && words.chars().count() >= CHIP_TITLE_CHARS / 2
        {
            short = words.to_owned();
        }
        short = format!("{}…", short.trim_end());
    }
    format!("#{} {short}", issue.number)
}

/// What the agent gets with a message that mentions `issue`.
fn context(repo: &Repo, issue: &Issue) -> String {
    let mut out =
        format!("Issue #{} in {repo}: {}\n{}", issue.number, issue.title.trim(), detail(issue));
    let labels: Vec<&str> = issue.plain_labels().collect();
    if !labels.is_empty() {
        let _ = write!(out, "\nLabels: {}", labels.join(", "));
    }
    let blockers: Vec<String> =
        issue.blocked_by.iter().filter(|b| b.open).map(|b| format!("#{}", b.number)).collect();
    if !blockers.is_empty() {
        let _ = write!(out, "\nBlocked by: {}", blockers.join(", "));
    }
    let _ = write!(
        out,
        "\n{}\nRead it in full with `hal call github-pr issue-show {}`.",
        issue.url, issue.number
    );
    out
}

/// The issue `open-issue` is asked for: its number, or an old tracker id
/// (`T-k3f9`, as old notes and conversations name them; `hal call github-pr
/// open-issue T-k3f9`) when `repo` is the one those were imported into.
/// Old `@task:` chips aren't routed here: they stay drawn from their message.
pub(crate) fn token_issue(token: &str, repo: Option<&Repo>) -> Option<u64> {
    let token = token.trim().trim_start_matches('#');
    if let Ok(n) = token.parse::<u64>() {
        return (n > 0).then_some(n);
    }
    let (old, n) = old_tasks::resolve(token)?;
    repo.is_none_or(|r| *r == old).then_some(n)
}

/// A number goes directly to the repository, including closed issues.
/// A title searches the full index, not the pane's cached pages.
pub(super) fn query(repo: &Repo, args: &[String]) -> Result<(super::Run, bool), String> {
    use super::ops::{Cmd, For, Run, What};
    let (q, expand) = match args {
        [q] => (q.trim(), false),
        [n, expected] if expected.eq_ignore_ascii_case(&repo.to_string()) => (n.as_str(), true),
        _ => return Err("The issue belongs to a different repository. Select it again.".into()),
    };
    let run = |n| Run::new(For::Op(String::new()), repo.clone(), n);
    let fields = "number title url state";
    let (mut args, what, n) = if let Ok(n) = q.trim_start_matches('#').parse::<u64>() {
        let fields = if expand { model::FIELDS } else { fields };
        let mut args = model::graphql(&format!(
            "query($owner:String!, $name:String!, $number:Int!) {{ repository(owner:$owner, name:$name) {{ issue(number:$number) {{ {fields} }} }} }}"
        ));
        args.extend(["-F".into(), format!("number={n}")]);
        (args, What::Show, n)
    } else if expand {
        return Err("Choose an issue number.".into());
    } else if q.is_empty() {
        (
            model::graphql(&format!(
                "query($owner:String!, $name:String!) {{ repository(owner:$owner, name:$name) {{ issues(states:[OPEN], first:12, orderBy:{{field:UPDATED_AT,direction:DESC}}) {{nodes {{ {fields} }} }} }} }}"
            )),
            What::ListPage,
            0,
        )
    } else {
        let mut args = model::graphql(&format!(
            "query($q:String!) {{ search(query:$q,type:ISSUE,first:12) {{ nodes {{ ... on Issue {{ {fields} }} }} }} }}"
        ));
        let title = q.replace(['"', ':', '\n', '\r'], " ");
        args.extend(["-f".into(), format!("q=repo:{repo} is:issue in:title {title}")]);
        return Ok((run(0).then(Cmd::Graphql(args), What::ListPage), false));
    };
    args.extend([
        "-f".into(),
        format!("owner={}", repo.owner),
        "-f".into(),
        format!("name={}", repo.name),
    ]);
    Ok((run(n).then(Cmd::Graphql(args), what), expand))
}

pub(super) fn result(repo: &Repo, issues: &[Issue], expand: bool) -> String {
    use hal_sdk::json::{Persist as _, Value};
    if expand && let Some(issue) = issues.first() {
        let sent = mention::SentMention {
            kind: KIND.into(),
            token: issue.number.to_string(),
            plugin: crate::ID.into(),
            open_method: OPEN_METHOD.into(),
            title: issue.title.clone(),
            label: chip_label(issue),
            icon: "circle".into(),
        };
        let block = sent.block(&context(repo, issue));
        return if issue.open {
            block
        } else {
            block.replacen("<mention-context ", "<mention-context closed=\"true\" ", 1)
        };
    }
    Value::Array(
        issues
            .iter()
            .map(|i| {
                super::ops::object([
                    ("repo", Value::String(repo.to_string())),
                    ("number", i.number.to_json()),
                    ("title", Value::String(i.title.clone())),
                    ("closed", Value::Bool(!i.open)),
                    ("url", Value::String(i.url.clone())),
                ])
            })
            .collect(),
    )
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(number: u64, title: &str, labels: &[&str], updated: u64) -> Issue {
        Issue {
            number,
            title: title.into(),
            url: format!("https://github.com/example-org/example-app/issues/{number}"),
            open: true,
            updated,
            labels: labels.iter().map(|l| (*l).to_owned()).collect(),
            ..Issue::default()
        }
    }

    #[test]
    fn phone_reads_are_scoped_and_closed_issues_keep_their_context() {
        let repo = Repo::parse("example-org/example-app").unwrap();
        let args = |q: &str| {
            let (run, expand) = query(&repo, &[q.into()]).unwrap();
            assert!(!expand);
            run.steps[0].cmd.args().0.join(" ")
        };
        assert!(args("").contains("states:[OPEN], first:12"));
        assert!(
            args("archived").contains("repo:example-org/example-app is:issue in:title archived")
        );
        assert!(args("#7").contains("number=7"));
        assert!(query(&repo, &["7".into(), "example-org/other".into()]).is_err());
        let mut closed = issue(7, "Archived", &["bug"], 0);
        closed.open = false;
        closed.blocked_by.push(model::Link {
            number: 5,
            title: "Dependency".into(),
            repo: String::new(),
            open: true,
        });
        let rows = [closed];
        assert!(result(&repo, &rows, false).contains(r#""closed":true"#));
        let block = result(&repo, &rows, true);
        assert!(block.contains("Labels: bug"));
        assert!(block.contains("Blocked by: #5"));
        assert!(block.contains("https://github.com/example-org/example-app/issues/7"));
    }

    #[test]
    fn urgent_first_then_newest_and_closed_left_out() {
        let repo = Repo::parse("example-org/example-app").unwrap();
        let mut closed = issue(4, "Done", &[], 9);
        closed.open = false;
        let listing = Listing {
            issues: vec![
                issue(1, "Old plain", &[], 1),
                issue(2, "New plain", &[], 5),
                issue(3, "Low one", &["priority: low"], 2),
                issue(5, "Urgent one with a long title that is cut", &["priority: urgent"], 0),
                closed,
            ],
            ..Listing::default()
        };
        let src = source(&repo, "/Users/me/app", Some(&listing), &Claims::default());
        let tokens: Vec<&str> = src.items.iter().map(|i| i.token.as_str()).collect();
        assert_eq!(tokens, ["5", "3", "2", "1"]);
        assert_eq!(src.items[0].label, "#5 Urgent one with a long…");
        assert_eq!(src.items[0].detail, "#5 · urgent");
        assert_eq!(src.items[0].icon, "circle");
        // 24 characters end on a whole word: kept.
        let whole = issue(6, "aaaaaaaaaaaaaa bbbbbbbbb ccc", &[], 0);
        assert_eq!(chip_label(&whole), "#6 aaaaaaaaaaaaaa bbbbbbbbb…");
        assert!(src.items[0].context.contains("issue-show 5"));
        assert_eq!(src.kind, KIND);
        assert_eq!(src.folders, ["/Users/me/app"]);
    }

    #[test]
    fn tokens_are_numbers_or_old_ids_of_their_repository() {
        assert_eq!(token_issue("12", None), Some(12));
        assert_eq!(token_issue("#12", None), Some(12));
        assert_eq!(token_issue("0", None), None);
        let hal = Repo::parse(old_tasks::REPO).unwrap();
        let other = Repo::parse("example-org/example-app").unwrap();
        assert_eq!(token_issue("T-058q", Some(&hal)), Some(5));
        assert_eq!(token_issue("T-058q", Some(&other)), None);
        assert_eq!(token_issue("nope", Some(&hal)), None);
    }
}
