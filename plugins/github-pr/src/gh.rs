//! Talking to GitHub through the `gh` CLI: what to run, and reading what it
//! says. One GraphQL query gets a pull request with its checks and timeline
//! ([`QUERY`], [`parse_pr`]); the REST files endpoint lists its changed
//! files ([`files_args`]) and gives one file's patch ([`patch_args`]).

use hal_sdk::json::Value;

/// A pull request, by repository and number.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl Key {
    /// `owner/repo#123`, or a pull request's URL on github.com
    /// (`https://github.com/owner/repo/pull/123`, with anything after it).
    pub fn parse(s: &str) -> Option<Key> {
        let s = s.trim();
        if let Some(rest) = s
            .strip_prefix("https://github.com/")
            .or_else(|| s.strip_prefix("http://github.com/"))
            .or_else(|| s.strip_prefix("github.com/"))
        {
            let mut parts = rest.split('/');
            let (owner, repo) = (parts.next()?, parts.next()?);
            if parts.next()? != "pull" {
                return None;
            }
            let number = parts.next()?;
            let number = number.split(['#', '?']).next()?.parse().ok()?;
            return Key::new(owner, repo, number);
        }
        let (repo, number) = s.split_once('#')?;
        let (owner, repo) = repo.split_once('/')?;
        Key::new(owner, repo, number.parse().ok()?)
    }

    fn new(owner: &str, repo: &str, number: u64) -> Option<Key> {
        let name_ok = |s: &str| {
            !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        };
        (name_ok(owner) && name_ok(repo) && number > 0).then(|| Key {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
        })
    }

    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    pub fn url(&self) -> String {
        format!("https://github.com/{}/{}/pull/{}", self.owner, self.repo, self.number)
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}#{}", self.owner, self.repo, self.number)
    }
}

// ---- The pull request ---------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Open,
    Draft,
    Merged,
    Closed,
}

impl State {
    /// Open or a draft: it can still change.
    pub fn is_open(self) -> bool {
        matches!(self, State::Open | State::Draft)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mergeable {
    Yes,
    Conflicting,
    /// GitHub hasn't worked it out yet.
    Unknown,
}

/// Where a reviewer stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Requested,
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

impl Verdict {
    fn parse(state: &str) -> Verdict {
        match state {
            "APPROVED" => Verdict::Approved,
            "CHANGES_REQUESTED" => Verdict::ChangesRequested,
            "DISMISSED" => Verdict::Dismissed,
            _ => Verdict::Commented,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reviewer {
    pub name: String,
    pub verdict: Verdict,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub name: String,
    /// `0xRRGGBB`.
    pub color: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    Running,
    Passed,
    Failed,
    /// Skipped, neutral or cancelled by a newer run: neither good nor bad.
    Skipped,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: String,
    pub state: CheckState,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InlineComment {
    /// GitHub's node id: which [`ReviewThread`] holds it.
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    pub body: String,
}

/// A conversation on a line of the diff: the comment that started it and
/// its replies, which GitHub keeps out of the timeline when they come on
/// their own.
#[derive(Clone, Debug, PartialEq)]
pub struct ReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    pub resolved: bool,
    /// Who resolved it, "" when unresolved or unknown.
    pub resolved_by: String,
    /// The code it's on has changed since.
    pub outdated: bool,
    /// Oldest first.
    pub comments: Vec<ThreadComment>,
    /// Comments GitHub has; more than [`ReviewThread::comments`] holds when long.
    pub comments_total: u64,
}

impl ReviewThread {
    /// The id of the review whose comment started it, "" when unknown.
    pub fn review(&self) -> &str {
        self.comments.first().map_or("", |c| c.review.as_str())
    }

    /// `path:line`, or the path for a comment on the whole file.
    pub fn place(&self) -> String {
        match self.line {
            Some(line) => format!("{}:{line}", self.path),
            None => self.path.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThreadComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub at: u64,
    pub url: String,
    /// The id of the review it was posted in.
    pub review: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Commit {
        oid: String,
        headline: String,
        author: String,
        at: u64,
    },
    Comment {
        author: String,
        body: String,
        at: u64,
        url: String,
    },
    Review {
        /// GitHub's node id, which [`ThreadComment::review`] names.
        id: String,
        author: String,
        verdict: Verdict,
        body: String,
        at: u64,
        url: String,
        comments: Vec<InlineComment>,
    },
}

impl Event {
    pub fn at(&self) -> u64 {
        match self {
            Event::Commit { at, .. } | Event::Comment { at, .. } | Event::Review { at, .. } => *at,
        }
    }
}

/// Which merge strategies the repository allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergeMethods {
    pub merge: bool,
    pub squash: bool,
    pub rebase: bool,
}

impl Default for MergeMethods {
    fn default() -> Self {
        Self { merge: true, squash: true, rebase: true }
    }
}

impl MergeMethods {
    pub fn any(self) -> bool {
        self.merge || self.squash || self.rebase
    }

    pub fn allows(self, method: MergeMethod) -> bool {
        match method {
            MergeMethod::Merge => self.merge,
            MergeMethod::Squash => self.squash,
            MergeMethod::Rebase => self.rebase,
        }
    }

    pub fn first(self) -> Option<MergeMethod> {
        MergeMethod::ALL.into_iter().find(|m| self.allows(*m))
    }
}

/// How a pull request is merged (`gh pr merge`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MergeMethod {
    #[default]
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    pub const ALL: [MergeMethod; 3] =
        [MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase];

    pub fn name(self) -> &'static str {
        match self {
            MergeMethod::Merge => "merge",
            MergeMethod::Squash => "squash",
            MergeMethod::Rebase => "rebase",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MergeMethod::Merge => "Merge commit",
            MergeMethod::Squash => "Squash and merge",
            MergeMethod::Rebase => "Rebase and merge",
        }
    }

    pub fn flag(self) -> &'static str {
        match self {
            MergeMethod::Merge => "--merge",
            MergeMethod::Squash => "--squash",
            MergeMethod::Rebase => "--rebase",
        }
    }

    pub fn parse(s: &str) -> Option<MergeMethod> {
        MergeMethod::ALL.into_iter().find(|m| m.name() == s)
    }
}

/// What a pull request review submits (`gh pr review`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReviewKind {
    #[default]
    Approve,
    RequestChanges,
    Comment,
}

impl ReviewKind {
    pub const ALL: [ReviewKind; 3] =
        [ReviewKind::Approve, ReviewKind::RequestChanges, ReviewKind::Comment];

    pub fn name(self) -> &'static str {
        match self {
            ReviewKind::Approve => "approve",
            ReviewKind::RequestChanges => "request-changes",
            ReviewKind::Comment => "comment",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ReviewKind::Approve => "Approve",
            ReviewKind::RequestChanges => "Request changes",
            ReviewKind::Comment => "Comment",
        }
    }

    pub fn flag(self) -> &'static str {
        match self {
            ReviewKind::Approve => "--approve",
            ReviewKind::RequestChanges => "--request-changes",
            ReviewKind::Comment => "--comment",
        }
    }

    /// GitHub requires a non-empty body for these review kinds.
    pub fn needs_body(self) -> bool {
        self.empty_body_error().is_some()
    }

    /// Error message when submitting this review kind with an empty body.
    pub fn empty_body_error(self) -> Option<&'static str> {
        match self {
            ReviewKind::Approve => None,
            ReviewKind::RequestChanges => Some("Explain the changes requested before submitting."),
            ReviewKind::Comment => Some("Write a review comment before submitting."),
        }
    }

    pub fn parse(s: &str) -> Option<ReviewKind> {
        ReviewKind::ALL.into_iter().find(|k| k.name() == s)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pr {
    /// Who `gh` is logged in as.
    pub viewer: String,
    /// Whether the viewer has write/maintain/admin rights on the repository.
    pub viewer_can_merge: bool,
    /// Which merge strategies the repository allows.
    pub merge_methods: MergeMethods,
    pub title: String,
    pub url: String,
    pub state: State,
    pub body: String,
    pub author: String,
    pub updated: u64,
    pub base: String,
    pub head: String,
    /// The head commit: files and patches are read again when it moves.
    pub head_oid: String,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
    pub mergeable: Mergeable,
    pub reviewers: Vec<Reviewer>,
    pub labels: Vec<Label>,
    pub checks: Vec<Check>,
    /// Newest first.
    pub timeline: Vec<Event>,
    /// Events GitHub has; more than [`Pr::timeline`] holds when it's long.
    pub timeline_total: u64,
    /// Conversations on the diff, oldest first.
    pub threads: Vec<ReviewThread>,
    /// Threads GitHub has; more than [`Pr::threads`] holds when there are many.
    pub threads_total: u64,
}

impl Pr {
    /// (running, failed, total) checks.
    pub fn check_counts(&self) -> (usize, usize, usize) {
        let count = |s| self.checks.iter().filter(|c| c.state == s).count();
        (count(CheckState::Running), count(CheckState::Failed), self.checks.len())
    }

    /// Whether the PR's author is the signed-in `gh` user.
    pub fn is_authored_by_viewer(&self) -> bool {
        !self.viewer.is_empty() && self.author.eq_ignore_ascii_case(&self.viewer)
    }

    /// The review bar shows only when the pull request is open and wasn't
    /// opened by the viewer.
    pub fn can_review(&self) -> bool {
        self.state.is_open()
            && !self.viewer.is_empty()
            && !self.author.is_empty()
            && !self.author.eq_ignore_ascii_case(&self.viewer)
    }

    /// Merge shows when you have repository write rights, the pull request is
    /// open (not a draft, merged or closed) and not conflicting.
    pub fn can_merge(&self) -> bool {
        self.state == State::Open
            && self.viewer_can_merge
            && self.mergeable != Mergeable::Conflicting
            && self.merge_methods.any()
    }

    /// How many of [`Pr::threads`] are still unresolved.
    pub fn unresolved_threads(&self) -> usize {
        self.threads.iter().filter(|t| !t.resolved).count()
    }

    /// The threads the review `review_id` took part in: those it started,
    /// then those it replied to. None for an unknown ("") review.
    pub fn threads_of<'a>(&'a self, review_id: &'a str) -> impl Iterator<Item = &'a ReviewThread> {
        let threads = if review_id.is_empty() { &[][..] } else { &self.threads[..] };
        let started = threads.iter().filter(move |t| t.review() == review_id);
        let replied = threads.iter().filter(move |t| {
            t.review() != review_id && t.comments.iter().any(|c| c.review == review_id)
        });
        started.chain(replied)
    }

    pub fn has_conflicts(&self) -> bool {
        self.state.is_open() && self.mergeable == Mergeable::Conflicting
    }
}

pub const QUERY: &str = "\
query($owner: String!, $name: String!, $number: Int!) {
  viewer { login }
  repository(owner: $owner, name: $name) {
    viewerPermission mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed
    pullRequest(number: $number) {
      title url state isDraft body updatedAt
      author { login }
      baseRefName headRefName headRefOid
      additions deletions changedFiles mergeable
      reviewRequests(first: 30) { nodes { requestedReviewer {
        __typename ... on User { login } ... on Team { name } ... on Bot { login } ... on Mannequin { login }
      } } }
      latestReviews(first: 30) { nodes { author { login } state } }
      labels(first: 30) { nodes { name color } }
      commits(last: 1) { nodes { commit { statusCheckRollup { contexts(first: 100) { nodes {
        __typename
        ... on CheckRun { name status conclusion detailsUrl }
        ... on StatusContext { context state targetUrl }
      } } } } } }
      timelineItems(last: 100, itemTypes: [PULL_REQUEST_COMMIT, ISSUE_COMMENT, PULL_REQUEST_REVIEW]) {
        filteredCount
        nodes {
          __typename
          ... on PullRequestCommit { commit { abbreviatedOid messageHeadline committedDate author { name user { login } } } }
          ... on IssueComment { author { login } body createdAt url }
          ... on PullRequestReview { id author { login } state body submittedAt createdAt url
            comments(first: 50) { nodes { id path line originalLine body } } }
        }
      }
      reviewThreads(first: 100) { totalCount nodes {
        id isResolved isOutdated resolvedBy { login } path line originalLine
        comments(first: 50) { totalCount nodes {
          id author { login } body createdAt url pullRequestReview { id }
        } }
      } }
    }
  }
}";

/// `gh` arguments that fetch `key` ([`QUERY`]).
pub fn pr_args(key: &Key) -> Vec<String> {
    vec![
        "gh".into(),
        "api".into(),
        "graphql".into(),
        "-f".into(),
        format!("owner={}", key.owner),
        "-f".into(),
        format!("name={}", key.repo),
        "-F".into(),
        format!("number={}", key.number),
        "-f".into(),
        format!("query={QUERY}"),
    ]
}

/// Read [`QUERY`]'s answer. `Err` says what went wrong in words.
pub fn parse_pr(out: &str) -> Result<Pr, String> {
    // On failure `gh` prints the answer and then its error, with no line
    // break between: read the JSON up to its last brace.
    let json = match (out.find('{'), out.rfind('}')) {
        (Some(start), Some(end)) if start < end => Value::parse(&out[start..=end]),
        _ => None,
    };
    let Some(json) = json else { return Err(failure(out)) };
    if let Some(message) = json
        .get("errors")
        .and_then(Value::as_array)
        .and_then(|e| e.first())
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
    {
        return Err(message.to_owned());
    }
    let data = json.get("data").ok_or_else(|| failure(out))?;
    let repo = data.get("repository");
    let pr = repo
        .and_then(|r| r.get("pullRequest"))
        .filter(|p| !p.is_null())
        .ok_or("GitHub has no such pull request.")?;
    let viewer = str_at(data, &["viewer", "login"]);
    let viewer_can_merge = repo.is_some_and(|r| {
        matches!(str_at(r, &["viewerPermission"]).as_str(), "ADMIN" | "MAINTAIN" | "WRITE")
    });
    let merge_methods = repo.map_or_else(MergeMethods::default, |r| MergeMethods {
        merge: bool_at_or(r, "mergeCommitAllowed", true),
        squash: bool_at_or(r, "squashMergeAllowed", true),
        rebase: bool_at_or(r, "rebaseMergeAllowed", true),
    });
    let state = match (str_at(pr, &["state"]).as_str(), bool_at(pr, "isDraft")) {
        ("MERGED", _) => State::Merged,
        ("CLOSED", _) => State::Closed,
        (_, true) => State::Draft,
        _ => State::Open,
    };
    let mergeable = match str_at(pr, &["mergeable"]).as_str() {
        "MERGEABLE" => Mergeable::Yes,
        "CONFLICTING" => Mergeable::Conflicting,
        _ => Mergeable::Unknown,
    };
    let mut reviewers: Vec<Reviewer> = nodes(pr, "latestReviews")
        .filter_map(|r| {
            let name = str_at(r, &["author", "login"]);
            (!name.is_empty())
                .then(|| Reviewer { name, verdict: Verdict::parse(&str_at(r, &["state"])) })
        })
        .collect();
    for request in nodes(pr, "reviewRequests") {
        let who = request.get("requestedReviewer");
        let name = who
            .map(|w| {
                let login = str_at(w, &["login"]);
                if login.is_empty() { str_at(w, &["name"]) } else { login }
            })
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        // Asked again after reviewing: what's wanted now is a new review.
        match reviewers.iter_mut().find(|r| r.name == name) {
            Some(r) => r.verdict = Verdict::Requested,
            None => reviewers.push(Reviewer { name, verdict: Verdict::Requested }),
        }
    }
    let labels = nodes(pr, "labels")
        .map(|l| Label {
            name: str_at(l, &["name"]),
            color: u32::from_str_radix(&str_at(l, &["color"]), 16).unwrap_or(0x888888),
        })
        .collect();
    let checks = nodes(pr, "commits")
        .last()
        .and_then(|c| c.get("commit"))
        .and_then(|c| c.get("statusCheckRollup"))
        .map(|rollup| nodes(rollup, "contexts").filter_map(check).collect())
        .unwrap_or_default();
    let timeline_items = pr.get("timelineItems");
    let pending: Vec<String> = timeline_items
        .into_iter()
        .flat_map(nodes_of)
        .filter(|n| str_at(n, &["state"]) == "PENDING")
        .map(|n| str_at(n, &["id"]))
        .filter(|id| !id.is_empty())
        .collect();
    // The viewer's draft review isn't part of the conversation yet: leave
    // out the threads it started and its replies in others'.
    let is_pending = |review: &str| pending.iter().any(|p| p == review);
    let mut fetched = 0;
    let threads: Vec<ReviewThread> = nodes(pr, "reviewThreads")
        .map(thread)
        .inspect(|_| fetched += 1)
        .filter(|t| !is_pending(t.review()))
        .map(|mut t| {
            let before = t.comments.len();
            t.comments.retain(|c| !is_pending(&c.review));
            t.comments_total = t.comments_total.saturating_sub((before - t.comments.len()) as u64);
            t
        })
        .collect();
    let mut timeline: Vec<Event> =
        timeline_items.map(|t| nodes_of(t).filter_map(event).collect()).unwrap_or_default();
    // Newest first; the sort is stable, so events of the same second keep
    // GitHub's order, reversed.
    timeline.reverse();
    timeline.sort_by_key(|e| std::cmp::Reverse(e.at()));
    Ok(Pr {
        viewer,
        viewer_can_merge,
        merge_methods,
        title: str_at(pr, &["title"]),
        url: str_at(pr, &["url"]),
        state,
        body: str_at(pr, &["body"]).replace("\r\n", "\n"),
        author: str_at(pr, &["author", "login"]),
        updated: time_at(pr, "updatedAt"),
        base: str_at(pr, &["baseRefName"]),
        head: str_at(pr, &["headRefName"]),
        head_oid: str_at(pr, &["headRefOid"]),
        additions: num_at(pr, "additions"),
        deletions: num_at(pr, "deletions"),
        changed_files: num_at(pr, "changedFiles"),
        mergeable,
        reviewers,
        labels,
        checks,
        timeline,
        timeline_total: timeline_items.map_or(0, |t| num_at(t, "filteredCount")),
        threads_total: pr
            .get("reviewThreads")
            .map_or(0, |t| num_at(t, "totalCount"))
            .saturating_sub((fetched - threads.len()) as u64),
        threads,
    })
}

fn check(node: &Value) -> Option<Check> {
    match str_at(node, &["__typename"]).as_str() {
        "CheckRun" => {
            let state = if str_at(node, &["status"]) != "COMPLETED" {
                CheckState::Running
            } else {
                match str_at(node, &["conclusion"]).as_str() {
                    "SUCCESS" => CheckState::Passed,
                    "FAILURE" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE" => {
                        CheckState::Failed
                    }
                    _ => CheckState::Skipped,
                }
            };
            Some(Check { name: str_at(node, &["name"]), state, url: str_at(node, &["detailsUrl"]) })
        }
        "StatusContext" => {
            let state = match str_at(node, &["state"]).as_str() {
                "SUCCESS" => CheckState::Passed,
                "FAILURE" | "ERROR" => CheckState::Failed,
                _ => CheckState::Running,
            };
            Some(Check {
                name: str_at(node, &["context"]),
                state,
                url: str_at(node, &["targetUrl"]),
            })
        }
        _ => None,
    }
}

fn thread(node: &Value) -> ReviewThread {
    let comments = node.get("comments");
    ReviewThread {
        id: str_at(node, &["id"]),
        path: str_at(node, &["path"]),
        line: line_at(node),
        resolved: bool_at(node, "isResolved"),
        resolved_by: str_at(node, &["resolvedBy", "login"]),
        outdated: bool_at(node, "isOutdated"),
        comments: comments
            .map(|c| {
                nodes_of(c)
                    .map(|c| ThreadComment {
                        id: str_at(c, &["id"]),
                        author: str_at(c, &["author", "login"]),
                        body: str_at(c, &["body"]).replace("\r\n", "\n"),
                        at: time_at(c, "createdAt"),
                        url: str_at(c, &["url"]),
                        review: str_at(c, &["pullRequestReview", "id"]),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        comments_total: comments.map_or(0, |c| num_at(c, "totalCount")),
    }
}

/// A diff comment's line now, or the one it was made on when the code has
/// moved since.
fn line_at(node: &Value) -> Option<u64> {
    node.get("line")
        .and_then(Value::as_f64)
        .or_else(|| node.get("originalLine").and_then(Value::as_f64))
        .map(|l| l as u64)
}

fn event(node: &Value) -> Option<Event> {
    match str_at(node, &["__typename"]).as_str() {
        "PullRequestCommit" => {
            let commit = node.get("commit")?;
            let login = str_at(commit, &["author", "user", "login"]);
            Some(Event::Commit {
                oid: str_at(commit, &["abbreviatedOid"]),
                headline: str_at(commit, &["messageHeadline"]),
                author: if login.is_empty() { str_at(commit, &["author", "name"]) } else { login },
                at: time_at(commit, "committedDate"),
            })
        }
        "IssueComment" => Some(Event::Comment {
            author: str_at(node, &["author", "login"]),
            body: str_at(node, &["body"]).replace("\r\n", "\n"),
            at: time_at(node, "createdAt"),
            url: str_at(node, &["url"]),
        }),
        "PullRequestReview" => {
            let at = match time_at(node, "submittedAt") {
                0 => time_at(node, "createdAt"),
                at => at,
            };
            // A pending review is the viewer's draft: not part of the
            // conversation yet.
            if str_at(node, &["state"]) == "PENDING" {
                return None;
            }
            let comments: Vec<InlineComment> = nodes(node, "comments")
                .map(|c| InlineComment {
                    id: str_at(c, &["id"]),
                    path: str_at(c, &["path"]),
                    line: line_at(c),
                    body: str_at(c, &["body"]).replace("\r\n", "\n"),
                })
                .collect();
            let body = str_at(node, &["body"]).replace("\r\n", "\n");
            Some(Event::Review {
                id: str_at(node, &["id"]),
                author: str_at(node, &["author", "login"]),
                verdict: Verdict::parse(&str_at(node, &["state"])),
                body,
                at,
                url: str_at(node, &["url"]),
                comments,
            })
        }
        _ => None,
    }
}

/// `value[field].nodes[]`.
fn nodes<'a>(value: &'a Value, field: &str) -> impl Iterator<Item = &'a Value> {
    value.get(field).into_iter().flat_map(nodes_of)
}

fn nodes_of(value: &Value) -> impl Iterator<Item = &Value> {
    value.get("nodes").and_then(Value::as_array).into_iter().flatten().filter(|n| !n.is_null())
}

/// The string at a path of fields, or "".
fn str_at(value: &Value, path: &[&str]) -> String {
    path.iter()
        .try_fold(value, |v, field| v.get(field))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn num_at(value: &Value, field: &str) -> u64 {
    value.get(field).and_then(Value::as_f64).map_or(0, |n| n.max(0.) as u64)
}

fn bool_at(value: &Value, field: &str) -> bool {
    bool_at_or(value, field, false)
}

fn bool_at_or(value: &Value, field: &str, default: bool) -> bool {
    value.get(field).and_then(Value::as_bool).unwrap_or(default)
}

fn time_at(value: &Value, field: &str) -> u64 {
    value.get(field).and_then(Value::as_str).and_then(parse_time).unwrap_or(0)
}

/// Unix seconds of a GitHub timestamp, `2024-04-25T14:33:55Z`.
pub fn parse_time(s: &str) -> Option<u64> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.splitn(3, '-').map(str::parse::<i64>);
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let time = time.trim_end_matches('Z');
    let mut t = time.splitn(3, ':');
    let h: i64 = t.next()?.parse().ok()?;
    let min: i64 = t.next()?.parse().ok()?;
    let sec: i64 = t.next()?.split('.').next()?.parse().ok()?;
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + min * 60 + sec).ok()
}

// ---- Files and patches ---------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct FileChange {
    pub path: String,
    /// GitHub's: added, removed, modified, renamed, copied, changed, unchanged.
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    /// Where a renamed file was.
    pub from: Option<String>,
}

fn files_endpoint(key: &Key) -> String {
    format!("repos/{}/{}/pulls/{}/files?per_page=100", key.owner, key.repo, key.number)
}

/// `gh` arguments listing the changed files, one per line ([`parse_files`]).
pub fn files_args(key: &Key) -> Vec<String> {
    vec![
        "gh".into(),
        "api".into(),
        "--paginate".into(),
        files_endpoint(key),
        "--jq".into(),
        ".[] | [.filename, .status, (.additions|tostring), (.deletions|tostring), \
         (.previous_filename // \"\")] | @tsv"
            .into(),
    ]
}

pub fn parse_files(out: &str) -> Result<Vec<FileChange>, String> {
    let mut files = Vec::new();
    for line in out.lines().filter(|l| !l.is_empty()) {
        let mut f = line.split('\t');
        let (Some(path), Some(status), Some(add), Some(del)) =
            (f.next(), f.next(), f.next(), f.next())
        else {
            return Err(failure(out));
        };
        let (Ok(additions), Ok(deletions)) = (add.parse(), del.parse()) else {
            return Err(failure(out));
        };
        files.push(FileChange {
            path: unescape_tsv(path),
            status: status.to_owned(),
            additions,
            deletions,
            from: f.next().filter(|s| !s.is_empty()).map(unescape_tsv),
        });
    }
    Ok(files)
}

/// jq's `@tsv` escapes `\t`, `\n`, `\r` and `\\`.
fn unescape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// What [`patch_args`] prints when GitHub has no patch for the file (too
/// big, or binary).
pub const NO_PATCH: &str = "\u{0}no-patch";

/// `gh` arguments printing one file's patch (its hunks, no header). Lists
/// every page: the endpoint can't be asked for one file.
pub fn patch_args(key: &Key, path: &str) -> Vec<String> {
    let path = Value::String(path.to_owned()).to_string();
    vec![
        "gh".into(),
        "api".into(),
        "--paginate".into(),
        files_endpoint(key),
        "--jq".into(),
        format!(".[] | select(.filename == {path}) | (.patch // \"\\u0000no-patch\")"),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Hunk,
    Context,
    Added,
    Removed,
    Note,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

/// A patch's hunks as lines with their numbers.
pub fn parse_patch(patch: &str) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    let (mut old, mut new) = (0u32, 0u32);
    for line in patch.lines() {
        let (kind, text) = if line.starts_with("@@") {
            (old, new) = hunk_starts(line).unwrap_or((1, 1));
            (LineKind::Hunk, line)
        } else if let Some(text) = line.strip_prefix('+') {
            (LineKind::Added, text)
        } else if let Some(text) = line.strip_prefix('-') {
            (LineKind::Removed, text)
        } else if line.starts_with('\\') {
            (LineKind::Note, line)
        } else {
            (LineKind::Context, line.strip_prefix(' ').unwrap_or(line))
        };
        let (o, n) = match kind {
            LineKind::Context => (Some(old), Some(new)),
            LineKind::Added => (None, Some(new)),
            LineKind::Removed => (Some(old), None),
            LineKind::Hunk | LineKind::Note => (None, None),
        };
        match kind {
            LineKind::Context => (old, new) = (old + 1, new + 1),
            LineKind::Added => new += 1,
            LineKind::Removed => old += 1,
            LineKind::Hunk | LineKind::Note => {}
        }
        lines.push(DiffLine { kind, old: o, new: n, text: text.to_owned() });
    }
    lines
}

/// The old and new start lines of `@@ -a,b +c,d @@`.
fn hunk_starts(line: &str) -> Option<(u32, u32)> {
    let mut parts = line.trim_start_matches('@').split_whitespace();
    let old = parts.next()?.strip_prefix('-')?.split(',').next()?.parse().ok()?;
    let new = parts.next()?.strip_prefix('+')?.split(',').next()?.parse().ok()?;
    Some((old, new))
}

/// Event emitted by `gh event listen` when a review is submitted.
pub const REVIEW_SUBMITTED_EVENT: &str = "com.github.pull_request.review.submitted.v1";
/// Event emitted by `gh event listen` when a pull request's state changes
/// (merged, closed, reopened, ready for review, converted to draft).
pub const STATE_CHANGED_EVENT: &str = "com.github.pull_request.state.changed.v1";

/// What a pull request's listener follows: everything `gh event listen`
/// offers.
pub const EVENTS: &str = "com.github.pull_request.review.submitted.v1,\
com.github.pull_request.state.changed.v1,\
com.github.pull_request.head.changed.v1,\
com.github.pull_request.merge_conflict.v1,\
com.github.pull_request.check_suite.status.changed.v1";

/// Reviews present in `after`'s timeline that weren't in `before`'s, excluding
/// reviews authored by `after.viewer` (self-reviews). Returned newest first.
pub fn new_reviews<'a>(before: &Pr, after: &'a Pr) -> Vec<&'a Event> {
    fn review_id(ev: &Event) -> Option<(&str, &str, u64)> {
        match ev {
            Event::Review { author, at, url, .. } => Some((url.as_str(), author.as_str(), *at)),
            _ => None,
        }
    }
    let existed = |url: &str, author: &str, at: u64| {
        before.timeline.iter().filter_map(review_id).any(|(b_url, b_author, b_at)| {
            if !url.is_empty() && !b_url.is_empty() {
                url == b_url
            } else {
                b_author.eq_ignore_ascii_case(author) && b_at == at
            }
        })
    };
    after
        .timeline
        .iter()
        .filter(|ev| {
            let Some((url, author, at)) = review_id(ev) else { return false };
            if !after.viewer.is_empty() && author.eq_ignore_ascii_case(&after.viewer) {
                return false;
            }
            !existed(url, author, at)
        })
        .collect()
}

/// How [`listen_args`] prints an event (`event <type>`)…
pub const EVENT_LINE: &str = "event ";
/// …and what `gh` says each time it's attached to the stream.
pub const LISTENING: &str = "Listening for events";

/// `gh` arguments that follow a pull request's events until stopped, one
/// [`EVENT_LINE`] each. Its status messages go to stderr.
pub fn listen_args(key: &Key) -> Vec<String> {
    vec![
        "gh".into(),
        "event".into(),
        "listen".into(),
        "--resource".into(),
        key.url(),
        "--follow".into(),
        "--event".into(),
        EVENTS.into(),
        "--jq".into(),
        format!("\"{EVENT_LINE}\" + .type"),
    ]
}

// ---- Lists of pull requests -------------------------------------------------------

/// One search for the list: open pull requests, newest activity first.
pub const SEARCH: &str = "\
query($q: String!) {
  search(query: $q, type: ISSUE, first: 50) {
    issueCount
    nodes { ... on PullRequest {
      number title url isDraft updatedAt reviewDecision headRefName
      author { login }
      commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
    } }
  }
}";

/// `gh` arguments that run the search `q` ([`SEARCH`], [`parse_search`]).
pub fn search_args(q: &str) -> Vec<String> {
    vec![
        "gh".into(),
        "api".into(),
        "graphql".into(),
        "-f".into(),
        format!("q={q}"),
        "-f".into(),
        format!("query={SEARCH}"),
    ]
}

/// A pull request in a list.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: Key,
    pub title: String,
    pub author: String,
    pub head: String,
    pub updated: u64,
    pub draft: bool,
    /// Its checks, all told (none: it has none).
    pub checks: Option<CheckState>,
    /// What its reviews add up to (none: no review needed).
    pub review: Option<Verdict>,
}

/// Read [`SEARCH`]'s answer: the rows, and how many matched in all.
pub fn parse_search(out: &str) -> Result<(Vec<Row>, u64), String> {
    let json = match (out.find('{'), out.rfind('}')) {
        (Some(start), Some(end)) if start < end => Value::parse(&out[start..=end]),
        _ => None,
    };
    let Some(json) = json else { return Err(failure(out)) };
    if let Some(message) = json
        .get("errors")
        .and_then(Value::as_array)
        .and_then(|e| e.first())
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
    {
        return Err(message.to_owned());
    }
    let search = json.get("data").and_then(|d| d.get("search")).ok_or_else(|| failure(out))?;
    let rows = nodes_of(search)
        .filter_map(|n| {
            let key = Key::parse(&str_at(n, &["url"]))?;
            let checks = n
                .get("commits")
                .and_then(|c| nodes_of(c).last())
                .map(|c| str_at(c, &["commit", "statusCheckRollup", "state"]))
                .and_then(|state| match state.as_str() {
                    "SUCCESS" => Some(CheckState::Passed),
                    "FAILURE" | "ERROR" => Some(CheckState::Failed),
                    "PENDING" | "EXPECTED" => Some(CheckState::Running),
                    _ => None,
                });
            let review = match str_at(n, &["reviewDecision"]).as_str() {
                "APPROVED" => Some(Verdict::Approved),
                "CHANGES_REQUESTED" => Some(Verdict::ChangesRequested),
                "REVIEW_REQUIRED" => Some(Verdict::Requested),
                _ => None,
            };
            Some(Row {
                key,
                title: str_at(n, &["title"]),
                author: str_at(n, &["author", "login"]),
                head: str_at(n, &["headRefName"]),
                updated: time_at(n, "updatedAt"),
                draft: bool_at(n, "isDraft"),
                checks,
                review,
            })
        })
        .collect();
    Ok((rows, num_at(search, "issueCount")))
}

/// `gh` arguments that print the `owner/repo` of the checkout they run in.
pub fn repo_args() -> Vec<String> {
    ["gh", "repo", "view", "--json", "nameWithOwner", "--jq", ".nameWithOwner"]
        .map(str::to_owned)
        .to_vec()
}

/// Whether `s` is an `owner/repo`.
pub fn is_repo(s: &str) -> bool {
    Key::parse(&format!("{s}#1")).is_some_and(|k| k.slug() == s)
}

/// `gh` arguments that post a comment on `key`.
pub fn comment_args(key: &Key, body: &str) -> Vec<String> {
    vec![
        "gh".into(),
        "pr".into(),
        "comment".into(),
        key.number.to_string(),
        "-R".into(),
        key.slug(),
        format!("--body={body}"),
    ]
}

/// `gh` arguments that submit a review on `key`.
pub fn review_args(key: &Key, kind: ReviewKind, body: &str) -> Vec<String> {
    let mut args = vec![
        "gh".into(),
        "pr".into(),
        "review".into(),
        key.number.to_string(),
        "-R".into(),
        key.slug(),
        kind.flag().into(),
    ];
    if !body.trim().is_empty() {
        args.push(format!("--body={body}"));
    }
    args
}

/// `gh` arguments that merge `key` using `method`. Passing `head_oid` guards
/// against merging a commit pushed while confirming.
pub fn merge_args(key: &Key, method: MergeMethod, head_oid: &str) -> Vec<String> {
    let mut args = vec![
        "gh".into(),
        "pr".into(),
        "merge".into(),
        key.number.to_string(),
        "-R".into(),
        key.slug(),
        method.flag().into(),
    ];
    if !head_oid.is_empty() {
        args.push("--match-head-commit".into());
        args.push(head_oid.to_owned());
    }
    args
}

/// `gh` arguments that print the URL of the pull request `which` names (a
/// number, URL or branch; none: the checked-out branch's), run in a checkout.
pub fn resolve_args(which: Option<&str>) -> Vec<String> {
    let mut args = vec!["gh".to_owned(), "pr".to_owned(), "view".to_owned()];
    args.extend(which.map(str::to_owned));
    args.extend(["--json".to_owned(), "url".to_owned(), "--jq".to_owned(), ".url".to_owned()]);
    args
}

/// Run `args` so that what it writes to stderr is kept only when it fails:
/// the host merges stderr into the output, and `gh` prints hints there even
/// when all is well.
pub fn quiet(args: Vec<String>) -> Vec<String> {
    const WRAP: &str = "exec 3>&1; err=$(\"$@\" 2>&1 1>&3 3>&-); s=$?; exec 3>&-; \
                        [ $s -eq 0 ] || printf '%s\\n' \"$err\"; exit $s";
    let mut wrapped = vec!["sh".to_owned(), "-c".to_owned(), WRAP.to_owned(), "sh".to_owned()];
    wrapped.extend(args);
    wrapped
}

/// Errors that warrant checking the plugin prerequisites again.
pub fn setup_failure(out: &str) -> bool {
    let lower = out.to_ascii_lowercase();
    [
        "gh: command not found",
        "command not found: gh",
        "no such file or directory: gh",
        "gh auth login",
        "http 401",
        "bad credentials",
        "env: gh:",
        "gh: not found",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

/// Whether a failed `gh repo view` output confirms the folder is not a GitHub
/// checkout (not a git repo or no GitHub remote), as opposed to a transient
/// auth, network, timeout or spawn failure that should be retried later.
pub fn is_no_remote_error(out: &str) -> bool {
    let lower = out.to_ascii_lowercase();
    [
        "not a git repository",
        "none of the git remotes configured for this repository point to a known github host",
        "no git remotes",
        "no git remote",
        "not a github repository",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

/// Explain a failed operation using the relevant diagnostic from gh.
pub fn failure(out: &str) -> String {
    let lower = out.to_lowercase();
    if lower.contains("command not found") || lower.contains("no such file or directory: gh") {
        return NO_GH.to_owned();
    }
    // `gh pr view` on a branch with none: no pull requests found for branch
    // "main". (Searched in `out` itself: it's lowercase, and an offset into
    // `lower` needn't fall on a character of `out`.)
    if let Some(at) = out.find("no pull requests found for branch") {
        let branch = out[at..].split('"').nth(1).unwrap_or_default();
        return format!(
            "No pull request is open for the branch “{branch}” here. Give a number, a URL or \
             owner/repo#123."
        );
    }
    if lower.contains("gh auth login") {
        return "gh isn't logged in to GitHub: run `gh auth login` in a terminal, then refresh (r)."
            .to_owned();
    }
    // `gh`'s own words, after whatever answer it printed first.
    if let Some(at) = out.rfind("gh: ") {
        return out[at + 4..].trim().to_owned();
    }
    let lines: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    match lines.len() {
        0 => "gh failed without saying why.".to_owned(),
        n => lines[n.saturating_sub(3)..].join("\n"),
    }
}

pub const NO_GH: &str = "Pull requests need GitHub's `gh` CLI. Install it (`brew install gh`), \
     log in with `gh auth login`, then refresh (r).";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_from_urls_and_slugs() {
        let key = Key { owner: "cli".into(), repo: "cli".into(), number: 9000 };
        assert_eq!(Key::parse("cli/cli#9000"), Some(key.clone()));
        assert_eq!(Key::parse(" https://github.com/cli/cli/pull/9000 "), Some(key.clone()));
        assert_eq!(Key::parse("https://github.com/cli/cli/pull/9000/files#diff-1"), Some(key));
        assert_eq!(Key::parse("https://github.com/cli/cli/issues/9000"), None);
        assert_eq!(Key::parse("cli#9"), None);
        assert_eq!(Key::parse("a b/c#1"), None);
        assert_eq!(Key::parse("o/r#0"), None);
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2024-04-25T14:33:55Z"), Some(1_714_055_635));
        assert_eq!(parse_time("2000-03-01T00:00:00.5Z"), Some(951_868_800));
        assert_eq!(parse_time("nonsense"), None);
    }

    const ANSWER: &str = r#"{"data":{"viewer":{"login":"me"},"repository":{
        "viewerPermission":"WRITE","mergeCommitAllowed":true,"squashMergeAllowed":true,"rebaseMergeAllowed":false,
        "pullRequest":{
        "title":"Add judges","url":"https://github.com/o/r/pull/4","state":"OPEN","isDraft":false,
        "body":"Why\r\nBecause","updatedAt":"2024-04-25T14:33:55Z","author":{"login":"ann"},
        "baseRefName":"main","headRefName":"ann/judges","headRefOid":"abc",
        "additions":10,"deletions":2,"changedFiles":3,"mergeable":"CONFLICTING",
        "reviewRequests":{"nodes":[{"requestedReviewer":{"__typename":"User","login":"bob"}},
            {"requestedReviewer":{"__typename":"Team","name":"core"}}]},
        "latestReviews":{"nodes":[{"author":{"login":"bob"},"state":"APPROVED"},
            {"author":{"login":"cy"},"state":"CHANGES_REQUESTED"}]},
        "labels":{"nodes":[{"name":"bug","color":"d73a4a"}]},
        "commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"nodes":[
            {"__typename":"CheckRun","name":"test","status":"IN_PROGRESS","conclusion":null,"detailsUrl":"u1"},
            {"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"u2"},
            {"__typename":"CheckRun","name":"skip","status":"COMPLETED","conclusion":"SKIPPED","detailsUrl":"u3"},
            {"__typename":"StatusContext","context":"ci/x","state":"SUCCESS","targetUrl":"u4"}]}}}}]},
        "timelineItems":{"filteredCount":4,"nodes":[
            {"__typename":"PullRequestCommit","commit":{"abbreviatedOid":"abc","messageHeadline":"First",
                "committedDate":"2024-04-25T10:00:00Z","author":{"name":"Ann","user":null}}},
            {"__typename":"IssueComment","author":{"login":"bob"},"body":"Nice","createdAt":"2024-04-25T11:00:00Z","url":"c"},
            {"__typename":"PullRequestReview","id":"R1","author":{"login":"cy"},"state":"CHANGES_REQUESTED","body":"",
                "submittedAt":"2024-04-25T12:00:00Z","createdAt":"2024-04-25T11:59:00Z","url":"r",
                "comments":{"nodes":[{"id":"C1","path":"a.rs","line":null,"originalLine":7,"body":"Why?"}]}},
            {"__typename":"PullRequestReview","id":"P1","author":{"login":"me"},"state":"PENDING","body":"",
                "submittedAt":null,"createdAt":"2024-04-25T13:00:00Z","url":"p","comments":{"nodes":[]}}
        ]},
        "reviewThreads":{"totalCount":3,"nodes":[
            {"id":"T1","isResolved":true,"isOutdated":true,"resolvedBy":{"login":"ann"},
                "path":"a.rs","line":null,"originalLine":7,"comments":{"totalCount":2,"nodes":[
                {"id":"C1","author":{"login":"cy"},"body":"Why?","createdAt":"2024-04-25T12:00:00Z",
                    "url":"r1","pullRequestReview":{"id":"R1"}},
                {"id":"C2","author":{"login":"ann"},"body":"Fixed\r\nnow","createdAt":"2024-04-25T12:30:00Z",
                    "url":"r2","pullRequestReview":{"id":"R2"}}]}},
            {"id":"T2","isResolved":false,"isOutdated":false,"resolvedBy":null,
                "path":"b.rs","line":3,"originalLine":2,"comments":{"totalCount":2,"nodes":[
                {"id":"C3","author":{"login":"bob"},"body":"Hm","createdAt":"2024-04-25T12:40:00Z",
                    "url":"r3","pullRequestReview":{"id":"R3"}},
                {"id":"C5","author":{"login":"me"},"body":"Draft reply","createdAt":"2024-04-25T13:01:00Z",
                    "url":"r5","pullRequestReview":{"id":"P1"}}]}},
            {"id":"T3","isResolved":false,"isOutdated":false,"resolvedBy":null,
                "path":"c.rs","line":1,"originalLine":1,"comments":{"totalCount":1,"nodes":[
                {"id":"C4","author":{"login":"me"},"body":"Draft","createdAt":"2024-04-25T13:00:00Z",
                    "url":"r4","pullRequestReview":{"id":"P1"}}]}}
        ]}}}}}"#;

    #[test]
    fn reads_a_pull_request() {
        let pr = parse_pr(ANSWER).unwrap();
        assert_eq!(pr.viewer, "me");
        assert_eq!(pr.author, "ann");
        assert_eq!(pr.state, State::Open);
        assert_eq!(pr.mergeable, Mergeable::Conflicting);
        assert_eq!(pr.body, "Why\nBecause");
        assert_eq!(pr.updated, 1_714_055_635);
        let reviewers: Vec<(&str, Verdict)> =
            pr.reviewers.iter().map(|r| (r.name.as_str(), r.verdict)).collect();
        assert_eq!(
            reviewers,
            [
                ("bob", Verdict::Requested),
                ("cy", Verdict::ChangesRequested),
                ("core", Verdict::Requested)
            ]
        );
        assert_eq!(pr.labels, [Label { name: "bug".into(), color: 0xd73a4a }]);
        assert_eq!(pr.check_counts(), (1, 1, 4));
        assert_eq!(pr.checks[3].state, CheckState::Passed);
        // Newest first; the pending review is left out.
        let kinds: Vec<u64> = pr.timeline.iter().map(Event::at).collect();
        assert_eq!(kinds.len(), 3);
        assert!(kinds.windows(2).all(|w| w[0] >= w[1]));
        match &pr.timeline[0] {
            Event::Review { verdict, comments, .. } => {
                assert_eq!(*verdict, Verdict::ChangesRequested);
                assert_eq!(comments[0].line, Some(7));
            }
            other => panic!("expected the review first, got {other:?}"),
        }
        match &pr.timeline[2] {
            Event::Commit { author, .. } => assert_eq!(author, "Ann"),
            other => panic!("expected the commit last, got {other:?}"),
        }
        // Threads, with replies GitHub keeps out of the timeline.
        // The viewer's draft thread (T3) and draft reply (C5) are left out,
        // and not counted as threads GitHub has beyond those fetched.
        assert_eq!(pr.threads.len(), 2);
        assert_eq!(pr.threads_total, 2);
        assert_eq!(pr.threads[1].comments.len(), 1);
        assert_eq!(pr.threads[1].comments_total, 1);
        assert_eq!(pr.unresolved_threads(), 1);
        let t1 = &pr.threads[0];
        assert!(t1.resolved && t1.outdated);
        assert_eq!(t1.resolved_by, "ann");
        assert_eq!(t1.place(), "a.rs:7");
        assert_eq!(t1.review(), "R1");
        assert_eq!(t1.comments_total, 2);
        assert_eq!(t1.comments[1].body, "Fixed\nnow");
        assert_eq!(pr.threads[1].place(), "b.rs:3");
        let ids = |review| pr.threads_of(review).map(|t| t.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids("R1"), ["T1"]);
        // A reply's review lists the thread it answered.
        assert_eq!(ids("R2"), ["T1"]);
        assert_eq!(ids("R3"), ["T2"]);
        assert!(ids("R9").is_empty());
        assert!(ids("").is_empty());
    }

    #[test]
    fn says_what_went_wrong() {
        assert_eq!(
            parse_pr(r#"{"data":{"viewer":{"login":"me"},"repository":{"pullRequest":null}}}"#),
            Err("GitHub has no such pull request.".into())
        );
        assert_eq!(
            parse_pr(r#"{"errors":[{"message":"Could not resolve"}]}"#),
            Err("Could not resolve".into())
        );
        assert_eq!(parse_pr("sh: gh: command not found"), Err(NO_GH.into()));
        assert_eq!(
            failure("no pull requests found for branch \"main\""),
            "No pull request is open for the branch “main” here. Give a number, a URL or \
             owner/repo#123."
        );
        // On failure, the answer and gh's error run together.
        assert_eq!(
            parse_pr(r#"{"data":null,"errors":[{"message":"No PR 9002."}]}gh: No PR 9002."#),
            Err("No PR 9002.".into())
        );
        assert_eq!(
            failure(r#"{"message":"Not Found"}gh: Not Found (HTTP 404)"#),
            "Not Found (HTTP 404)"
        );
        let merged = ANSWER.replace(r#""state":"OPEN""#, r#""state":"MERGED""#);
        assert_eq!(parse_pr(&merged).unwrap().state, State::Merged);
    }

    #[test]
    fn reads_a_list() {
        let answer = r#"{"data":{"search":{"issueCount":117,"nodes":[
            {"number":1,"title":"Events","url":"https://github.com/o/r/pull/1","isDraft":false,
             "updatedAt":"2024-04-25T14:33:55Z","reviewDecision":"APPROVED","headRefName":"feat/events","author":{"login":"me"},
             "commits":{"nodes":[{"commit":{"statusCheckRollup":{"state":"PENDING"}}}]}},
            {"number":2,"title":"Draft","url":"https://github.com/o/r/pull/2","isDraft":true,
             "updatedAt":"2024-04-25T14:33:55Z","reviewDecision":null,"author":{"login":"ann"},
             "commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]}},
            {}
        ]}}}"#;
        let (rows, total) = parse_search(answer).unwrap();
        assert_eq!(total, 117);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key.to_string(), "o/r#1");
        assert_eq!(rows[0].head, "feat/events");
        assert_eq!(rows[0].checks, Some(CheckState::Running));
        assert_eq!(rows[0].review, Some(Verdict::Approved));
        assert!(rows[1].draft && rows[1].checks.is_none() && rows[1].review.is_none());
        assert!(parse_search("gh: Bad credentials (HTTP 401)").is_err());
        assert!(is_repo("hali-hq/halicarnassus") && !is_repo("feature/x y") && !is_repo("main"));
    }

    #[test]
    fn listens_for_every_event() {
        let args = listen_args(&Key::parse("o/r#7").unwrap());
        assert_eq!(
            args[..5],
            ["gh", "event", "listen", "--resource", "https://github.com/o/r/pull/7"]
        );
        assert_eq!(EVENTS.split(',').count(), 5);
        assert!(
            EVENTS
                .split(',')
                .all(|e| e.starts_with("com.github.pull_request.") && !e.contains(' '))
        );
        assert_eq!(args.last().map(String::as_str), Some(r#""event " + .type"#));
        assert!(State::Draft.is_open() && !State::Merged.is_open());
    }

    #[test]
    fn quiet_keeps_stderr_only_on_failure() {
        let run = |status: u8| {
            let script = format!("echo out; echo err >&2; exit {status}");
            let args = quiet(vec!["sh".into(), "-c".into(), script]);
            let out = std::process::Command::new(&args[0]).args(&args[1..]).output().unwrap();
            (String::from_utf8_lossy(&out.stdout).into_owned(), out.status.code())
        };
        assert_eq!(run(0), ("out\n".into(), Some(0)));
        assert_eq!(run(3), ("out\nerr\n".into(), Some(3)));
    }

    #[test]
    fn files_and_patches() {
        let files = parse_files("src/a.rs\tmodified\t3\t1\t\nb\\tc\trenamed\t0\t0\told\n").unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].from, None);
        assert_eq!(files[1].path, "b\tc");
        assert_eq!(files[1].from.as_deref(), Some("old"));
        assert!(parse_files("HTTP 404: Not Found").is_err());

        let lines =
            parse_patch("@@ -3,2 +3,3 @@ fn x\n a\n-b\n+c\n+d\n\\ No newline at end of file");
        let got: Vec<(LineKind, Option<u32>, Option<u32>)> =
            lines.iter().map(|l| (l.kind, l.old, l.new)).collect();
        assert_eq!(
            got,
            [
                (LineKind::Hunk, None, None),
                (LineKind::Context, Some(3), Some(3)),
                (LineKind::Removed, Some(4), None),
                (LineKind::Added, None, Some(4)),
                (LineKind::Added, None, Some(5)),
                (LineKind::Note, None, None),
            ]
        );
        let args = patch_args(&Key::parse("o/r#1").unwrap(), "a \"b\".rs");
        assert!(args[5].contains(r#"select(.filename == "a \"b\".rs")"#), "{}", args[5]);
    }

    #[test]
    fn review_and_merge_permissions_and_args() {
        let pr = parse_pr(ANSWER).unwrap();
        assert!(pr.viewer_can_merge);
        assert!(pr.merge_methods.merge && pr.merge_methods.squash && !pr.merge_methods.rebase);
        assert!(pr.can_review());
        assert!(pr.has_conflicts());
        // Conflicting PRs can't be merged directly.
        assert!(!pr.can_merge());

        let clean = parse_pr(&ANSWER.replace("CONFLICTING", "MERGEABLE")).unwrap();
        assert!(clean.can_merge());
        assert!(!clean.has_conflicts());

        let draft = parse_pr(
            &ANSWER
                .replace("CONFLICTING", "MERGEABLE")
                .replace(r#""isDraft":false"#, r#""isDraft":true"#),
        )
        .unwrap();
        assert!(!draft.can_merge());
        assert!(draft.can_review());

        let own =
            parse_pr(&ANSWER.replace(r#""author":{"login":"ann"}"#, r#""author":{"login":"ME"}"#))
                .unwrap();
        assert!(!own.can_review());

        let readonly = parse_pr(
            &ANSWER
                .replace("CONFLICTING", "MERGEABLE")
                .replace(r#""viewerPermission":"WRITE""#, r#""viewerPermission":"READ""#),
        )
        .unwrap();
        assert!(!readonly.can_merge());

        let key = Key::parse("o/r#4").unwrap();
        assert_eq!(
            comment_args(&key, "- bullet\nsecond"),
            ["gh", "pr", "comment", "4", "-R", "o/r", "--body=- bullet\nsecond"]
        );
        assert_eq!(
            review_args(&key, ReviewKind::Approve, "   "),
            ["gh", "pr", "review", "4", "-R", "o/r", "--approve"]
        );
        assert_eq!(
            review_args(&key, ReviewKind::RequestChanges, "Needs a test"),
            ["gh", "pr", "review", "4", "-R", "o/r", "--request-changes", "--body=Needs a test"]
        );
        assert_eq!(
            merge_args(&key, MergeMethod::Squash, "abc123"),
            ["gh", "pr", "merge", "4", "-R", "o/r", "--squash", "--match-head-commit", "abc123"]
        );
    }

    #[test]
    fn detects_newly_submitted_reviews_and_skips_self_reviews() {
        let mut before = parse_pr(ANSWER).unwrap();
        assert!(!before.is_authored_by_viewer());
        before.viewer = before.author.clone();
        assert!(before.is_authored_by_viewer());

        let mut after = before.clone();
        // Self-review must be ignored.
        after.timeline.insert(
            0,
            Event::Review {
                id: String::new(),
                author: before.viewer.clone(),
                verdict: Verdict::Commented,
                body: "self note".into(),
                at: 999,
                url: "https://github.com/o/r/pull/1#pullrequestreview-self".into(),
                comments: vec![],
            },
        );
        assert!(new_reviews(&before, &after).is_empty());

        // Another reviewer's approval is detected.
        after.timeline.insert(
            0,
            Event::Review {
                id: String::new(),
                author: "reviewer".into(),
                verdict: Verdict::Approved,
                body: "Ship it!".into(),
                at: 1000,
                url: "https://github.com/o/r/pull/1#pullrequestreview-99".into(),
                comments: vec![],
            },
        );
        let found = new_reviews(&before, &after);
        assert_eq!(found.len(), 1);
        assert!(matches!(
            found[0],
            Event::Review { author, verdict: Verdict::Approved, .. } if author == "reviewer"
        ));
    }

    #[test]
    fn distinguishes_no_remote_from_transient_repo_probe_errors() {
        assert!(is_no_remote_error(
            "failed to run git: fatal: not a git repository (or any of the parent directories): .git"
        ));
        assert!(is_no_remote_error(
            "none of the git remotes configured for this repository point to a known GitHub host"
        ));
        assert!(is_no_remote_error("no git remotes found"));
        assert!(!is_no_remote_error("gh: Bad credentials (HTTP 401)"));
        assert!(!is_no_remote_error("dial tcp: lookup api.github.com: no such host"));
        assert!(!is_no_remote_error("could not determine base repository"));
        assert!(!is_no_remote_error("gh: command not found"));
        assert!(!is_no_remote_error(""));
    }
}
