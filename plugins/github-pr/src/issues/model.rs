//! Issues as GitHub has them, and how the tracker's fields map onto labels:
//! `priority: urgent|high|medium|low`, `size: xs|s|m|l|xl`, `backlog` (open,
//! not wanted yet) and `in progress` (a thread holds it). Blockers are
//! GitHub's own issue dependencies.

use hal_sdk::json::Value;

use crate::gh;

pub(crate) const BACKLOG: &str = "backlog";
pub(crate) const IN_PROGRESS: &str = "in progress";
pub(crate) const PRIORITIES: [&str; 4] = ["urgent", "high", "medium", "low"];
pub(crate) const SIZES: [&str; 5] = ["xs", "s", "m", "l", "xl"];

/// A repository, `owner/repo`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Repo {
    pub(crate) owner: String,
    pub(crate) name: String,
}

impl Repo {
    pub(crate) fn parse(s: &str) -> Option<Repo> {
        let s = s.trim();
        gh::is_repo(s).then(|| {
            let (owner, name) = s.split_once('/').unwrap_or_default();
            Repo { owner: owner.to_owned(), name: name.to_owned() }
        })
    }

    /// The key of issue `n` in it (`owner/repo#n`), as claims are stored.
    pub(crate) fn issue_key(&self, n: u64) -> String {
        format!("{self}#{n}")
    }
}

impl std::fmt::Display for Repo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// A blocker of an issue, as far as it can be read.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Link {
    pub(crate) number: u64,
    pub(crate) title: String,
    /// `owner/repo`, when it's another repository's.
    pub(crate) repo: String,
    pub(crate) open: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Comment {
    pub(crate) author: String,
    pub(crate) at: u64,
    pub(crate) body: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Issue {
    pub(crate) number: u64,
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) open: bool,
    /// `COMPLETED`, `NOT_PLANNED`, `REOPENED`, `DUPLICATE` (GitHub's words).
    pub(crate) reason: String,
    pub(crate) author: String,
    pub(crate) created: u64,
    pub(crate) updated: u64,
    pub(crate) labels: Vec<String>,
    pub(crate) blocked_by: Vec<Link>,
    /// Blockers GitHub counts but didn't list (no access, or past the page).
    pub(crate) unread_blockers: u64,
    pub(crate) blocking: Vec<Link>,
    /// Only in a full read (`issue-show`).
    pub(crate) body: Option<String>,
    pub(crate) comments: Vec<Comment>,
    /// Comments before the ones read.
    pub(crate) earlier_comments: u64,
}

impl Issue {
    pub(crate) fn has_label(&self, name: &str) -> bool {
        self.labels.iter().any(|l| l.eq_ignore_ascii_case(name))
    }

    /// 1 urgent … 4 low, 0 none.
    pub(crate) fn priority(&self) -> u8 {
        label_value(&self.labels, "priority").and_then(|p| priority_of(&p)).unwrap_or(0)
    }

    pub(crate) fn size(&self) -> Option<String> {
        label_value(&self.labels, "size").filter(|s| SIZES.contains(&s.as_str()))
    }

    pub(crate) fn backlog(&self) -> bool {
        self.has_label(BACKLOG)
    }

    /// Labels other than the tracker's own fields.
    pub(crate) fn plain_labels(&self) -> impl Iterator<Item = &str> {
        self.labels
            .iter()
            .map(String::as_str)
            .filter(|l| label_field(l).is_none() && !l.eq_ignore_ascii_case(BACKLOG))
            .filter(|l| !l.eq_ignore_ascii_case(IN_PROGRESS))
    }

    /// Blockers still holding it up: open, or unreadable.
    pub(crate) fn open_blockers(&self) -> usize {
        self.blocked_by.iter().filter(|b| b.open).count()
            + usize::try_from(self.unread_blockers).unwrap_or(usize::MAX)
    }
}

/// `priority: high` → `("priority", "high")`.
pub(crate) fn label_field(label: &str) -> Option<(&str, &str)> {
    let (k, v) = label.split_once(':')?;
    let k = k.trim();
    (k.eq_ignore_ascii_case("priority") || k.eq_ignore_ascii_case("size")).then(|| (k, v.trim()))
}

fn label_value(labels: &[String], field: &str) -> Option<String> {
    labels.iter().find_map(|l| {
        let (k, v) = label_field(l)?;
        k.eq_ignore_ascii_case(field).then(|| v.to_lowercase())
    })
}

pub(crate) fn priority_of(name: &str) -> Option<u8> {
    PRIORITIES.iter().position(|p| p.eq_ignore_ascii_case(name)).map(|i| i as u8 + 1)
}

pub(crate) fn priority_name(p: u8) -> &'static str {
    match p {
        1..=4 => PRIORITIES[usize::from(p - 1)],
        _ => "none",
    }
}

pub(crate) fn priority_label(name: &str) -> String {
    format!("priority: {name}")
}

pub(crate) fn size_label(name: &str) -> String {
    format!("size: {name}")
}

/// The hidden line a write puts in what it creates (an issue's body, a
/// comment), so a check can find it after its outcome went unknown.
pub(crate) fn marker(op: &str) -> String {
    format!("<!-- hal-op: {op} -->")
}

/// `text` with an operation's marker appended (none without an op).
pub(crate) fn with_marker(text: &str, op: &str) -> String {
    if op.is_empty() {
        return text.to_owned();
    }
    if text.is_empty() { marker(op) } else { format!("{text}\n\n{}", marker(op)) }
}

/// `text` without the markers writes left in it, for showing.
pub(crate) fn strip_markers(text: &str) -> String {
    let kept: Vec<&str> = text
        .lines()
        .filter(|l| !(l.trim_start().starts_with("<!-- hal-op: ") && l.trim_end().ends_with("-->")))
        .collect();
    kept.join("\n").trim_end().to_owned()
}

// ---- GraphQL -------------------------------------------------------------------------

pub(super) const FIELDS: &str = "number title url state stateReason createdAt updatedAt author { login } \
     labels(first: 50) { nodes { name } } \
     blockedBy(first: 50) { totalCount nodes { number title state repository { nameWithOwner } } } \
     blocking(first: 50) { totalCount nodes { number title state repository { nameWithOwner } } }";

/// A page of a repository's issues (pull requests aren't issues here).
pub(crate) fn list_query() -> String {
    format!(
        "query($owner: String!, $name: String!, $states: [IssueState!], $after: String) {{ \
         repository(owner: $owner, name: $name) {{ \
         issues(states: $states, first: 100, after: $after, \
         orderBy: {{field: UPDATED_AT, direction: DESC}}) {{ \
         totalCount pageInfo {{ hasNextPage endCursor }} nodes {{ {FIELDS} }} }} }} }}"
    )
}

/// One issue with its body and latest comments.
pub(crate) fn show_query() -> String {
    format!(
        "query($owner: String!, $name: String!, $number: Int!) {{ \
         repository(owner: $owner, name: $name) {{ issue(number: $number) {{ {FIELDS} body \
         comments(last: 100) {{ totalCount nodes {{ author {{ login }} createdAt body }} }} }} }} }}"
    )
}

/// `gh` arguments for a page of [`list_query`]: `states` is `OPEN`,
/// `CLOSED`, or both comma-separated.
pub(crate) fn list_args(repo: &Repo, states: &str, after: Option<&str>) -> Vec<String> {
    let mut args = graphql(&list_query());
    args.extend(["-f".into(), format!("owner={}", repo.owner)]);
    args.extend(["-f".into(), format!("name={}", repo.name)]);
    for state in states.split(',') {
        args.extend(["-f".into(), format!("states[]={state}")]);
    }
    if let Some(after) = after {
        args.extend(["-f".into(), format!("after={after}")]);
    }
    args
}

pub(crate) fn show_args(repo: &Repo, number: u64) -> Vec<String> {
    let mut args = graphql(&show_query());
    args.extend(["-f".into(), format!("owner={}", repo.owner)]);
    args.extend(["-f".into(), format!("name={}", repo.name)]);
    args.extend(["-F".into(), format!("number={number}")]);
    args
}

pub(super) fn graphql(query: &str) -> Vec<String> {
    vec![
        "gh".into(),
        "api".into(),
        "--include".into(),
        "graphql".into(),
        "-f".into(),
        format!("query={query}"),
    ]
}

/// A page of issues: them, whether there's more, and where it goes on.
#[derive(Debug, Default)]
pub(crate) struct Page {
    pub(crate) issues: Vec<Issue>,
    pub(crate) total: u64,
    pub(crate) next: Option<String>,
}

/// GraphQL's own error, if it gave one (with a 200).
fn graphql_error(json: &Value) -> Option<String> {
    let first = json.get("errors")?.as_array()?.first()?;
    let message = first.get("message").and_then(Value::as_str).unwrap_or("GitHub refused it.");
    Some(match first.get("type").and_then(Value::as_str) {
        Some("RATE_LIMITED") => format!("GitHub's rate limit: {message}"),
        _ => message.to_owned(),
    })
}

pub(crate) fn parse_page(body: &str) -> Result<Page, String> {
    let json = Value::parse(body).ok_or("GitHub's answer wasn't JSON.")?;
    if let Some(err) = graphql_error(&json) {
        return Err(err);
    }
    let repo = json.get("data").and_then(|d| d.get("repository"));
    let issues = repo
        .and_then(|r| r.get("issues"))
        .or_else(|| json.get("data")?.get("search"))
        .ok_or("GitHub didn't find that repository (or gh can't see it).")?;
    let info = issues.get("pageInfo");
    let more = info.and_then(|i| i.get("hasNextPage")).and_then(Value::as_bool) == Some(true);
    Ok(Page {
        issues: nodes(issues).filter_map(issue).collect(),
        total: num(issues, "totalCount"),
        next: more
            .then(|| info.and_then(|i| i.get("endCursor")).and_then(Value::as_str))
            .flatten()
            .map(str::to_owned),
    })
}

pub(crate) fn parse_show(body: &str) -> Result<Issue, String> {
    let json = Value::parse(body).ok_or("GitHub's answer wasn't JSON.")?;
    if let Some(err) = graphql_error(&json) {
        return Err(err);
    }
    let node = json
        .get("data")
        .and_then(|d| d.get("repository"))
        .and_then(|r| r.get("issue"))
        .filter(|n| !n.is_null())
        .ok_or("There's no such issue (it may be a pull request).")?;
    let mut issue = issue(node).ok_or("GitHub's answer had no issue in it.")?;
    issue.body = Some(str_of(node, "body"));
    if let Some(comments) = node.get("comments") {
        issue.comments = nodes(comments)
            .map(|c| Comment {
                author: login(c),
                at: gh::parse_time(&str_of(c, "createdAt")).unwrap_or(0),
                body: str_of(c, "body"),
            })
            .collect();
        issue.earlier_comments =
            num(comments, "totalCount").saturating_sub(issue.comments.len() as u64);
    }
    Ok(issue)
}

fn issue(node: &Value) -> Option<Issue> {
    let number = node.get("number")?.as_f64()? as u64;
    let links = |field: &str| -> (Vec<Link>, u64) {
        let Some(list) = node.get(field) else { return (Vec::new(), 0) };
        let mut unread = 0;
        let links: Vec<Link> = list
            .get("nodes")
            .and_then(Value::as_array)
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            .filter_map(|n| {
                if n.is_null() {
                    // No access: GitHub hides it.
                    unread += 1;
                    return None;
                }
                Some(Link {
                    number: n.get("number")?.as_f64()? as u64,
                    title: str_of(n, "title"),
                    repo: n
                        .get("repository")
                        .and_then(|r| r.get("nameWithOwner"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    open: n.get("state").and_then(Value::as_str) != Some("CLOSED"),
                })
            })
            .collect();
        let listed = links.len() as u64 + unread;
        (links, unread + num(list, "totalCount").saturating_sub(listed))
    };
    let (blocked_by, unread_blockers) = links("blockedBy");
    let (blocking, _) = links("blocking");
    Some(Issue {
        number,
        title: str_of(node, "title"),
        url: str_of(node, "url"),
        open: node.get("state").and_then(Value::as_str) != Some("CLOSED"),
        reason: str_of(node, "stateReason"),
        author: login(node),
        created: gh::parse_time(&str_of(node, "createdAt")).unwrap_or(0),
        updated: gh::parse_time(&str_of(node, "updatedAt")).unwrap_or(0),
        labels: node
            .get("labels")
            .map(|l| nodes(l).map(|n| str_of(n, "name")).filter(|n| !n.is_empty()).collect())
            .unwrap_or_default(),
        blocked_by,
        unread_blockers,
        blocking,
        ..Issue::default()
    })
}

fn nodes(v: &Value) -> impl Iterator<Item = &Value> {
    v.get("nodes").and_then(Value::as_array).into_iter().flatten().filter(|n| !n.is_null())
}

fn str_of(v: &Value, field: &str) -> String {
    v.get(field).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn num(v: &Value, field: &str) -> u64 {
    v.get(field).and_then(Value::as_f64).map_or(0, |n| n as u64)
}

fn login(v: &Value) -> String {
    v.get("author")
        .and_then(|a| a.get("login"))
        .and_then(Value::as_str)
        .unwrap_or("ghost")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) const PAGE: &str = r#"{"data":{"repository":{"issues":{"totalCount":3,
      "pageInfo":{"hasNextPage":true,"endCursor":"CUR"},"nodes":[
      {"number":7,"title":"Sidebar flickers","url":"https://github.com/o/r/issues/7","state":"OPEN",
       "stateReason":null,"createdAt":"2026-01-02T00:00:00Z","updatedAt":"2026-02-01T00:00:00Z",
       "author":{"login":"ada"},"labels":{"nodes":[{"name":"priority: high"},{"name":"size: m"},{"name":"ui"}]},
       "blockedBy":{"totalCount":3,"nodes":[{"number":5,"title":"Old","state":"CLOSED","repository":{"nameWithOwner":"o/r"}},null]},
       "blocking":{"totalCount":0,"nodes":[]}}]}}}}"#;

    #[test]
    fn pages_read_issues_labels_and_blockers() {
        let page = parse_page(PAGE).unwrap();
        assert_eq!(page.total, 3);
        assert_eq!(page.next.as_deref(), Some("CUR"));
        let i = &page.issues[0];
        assert_eq!((i.number, i.open, i.author.as_str()), (7, true, "ada"));
        assert_eq!(i.priority(), 2);
        assert_eq!(i.size().as_deref(), Some("m"));
        assert_eq!(i.plain_labels().collect::<Vec<_>>(), ["ui"]);
        assert_eq!(i.blocked_by.len(), 1);
        assert!(!i.blocked_by[0].open);
        // One hidden (null) and one past the page: both still block.
        assert_eq!(i.unread_blockers, 2);
        assert_eq!(i.open_blockers(), 2);
    }

    #[test]
    fn graphql_errors_and_missing_issues_are_errors() {
        let limited = r#"{"errors":[{"type":"RATE_LIMITED","message":"API rate limit exceeded"}]}"#;
        assert!(parse_page(limited).unwrap_err().contains("rate limit"));
        let none = r#"{"data":{"repository":{"issue":null}}}"#;
        assert!(parse_show(none).unwrap_err().contains("no such issue"));
        assert!(parse_page("not json").is_err());
    }

    #[test]
    fn shows_read_the_body_and_comments() {
        let body = r#"{"data":{"repository":{"issue":{"number":2,"title":"T","url":"u","state":"CLOSED",
          "stateReason":"COMPLETED","createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-01T00:00:00Z",
          "author":null,"labels":{"nodes":[]},"blockedBy":{"totalCount":0,"nodes":[]},
          "blocking":{"totalCount":1,"nodes":[{"number":9,"title":"Next","state":"OPEN","repository":{"nameWithOwner":"o/r"}}]},
          "body":"Hello","comments":{"totalCount":101,"nodes":[{"author":{"login":"bo"},"createdAt":"2026-01-01T00:00:00Z","body":"hi"}]}}}}}"#;
        let i = parse_show(body).unwrap();
        assert!(!i.open);
        assert_eq!(i.reason, "COMPLETED");
        assert_eq!(i.author, "ghost");
        assert_eq!(i.body.as_deref(), Some("Hello"));
        assert_eq!(i.comments.len(), 1);
        assert_eq!(i.earlier_comments, 100);
        assert_eq!(i.blocking[0].number, 9);
    }

    #[test]
    fn markers_go_in_and_come_out() {
        let body = with_marker("Fix it", "fix-k3f9");
        assert_eq!(body, "Fix it\n\n<!-- hal-op: fix-k3f9 -->");
        assert_eq!(strip_markers(&body), "Fix it");
        assert_eq!(with_marker("", "a-1"), "<!-- hal-op: a-1 -->");
        assert_eq!(with_marker("x", ""), "x");
    }

    #[test]
    fn priorities_and_sizes_round_trip_through_labels() {
        assert_eq!(priority_of("Urgent"), Some(1));
        assert_eq!(priority_name(4), "low");
        assert_eq!(priority_name(0), "none");
        let i =
            Issue { labels: vec!["Priority:LOW".into(), "size: huge".into()], ..Issue::default() };
        assert_eq!(i.priority(), 4);
        assert_eq!(i.size(), None);
    }
}
