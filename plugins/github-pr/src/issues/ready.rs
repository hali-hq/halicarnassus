//! Ready work: what a thread can pick up next.
//!
//! An issue is ready when it's open, not `backlog`, not claimed (by a thread
//! here, or by the `in progress` label someone else's claim left on it) and
//! nothing blocks it: every blocker is closed. A blocker that can't be read
//! (hidden from this account, or past the first page) counts as open.
//! Ready issues go most urgent first (no priority last), then oldest first.

use super::claims::Claims;
use super::model::{IN_PROGRESS, Issue, Repo};

pub(crate) fn is_ready(issue: &Issue, repo: &Repo, claims: &Claims) -> bool {
    issue.open
        && !issue.backlog()
        && !issue.has_label(IN_PROGRESS)
        && claims.get(&repo.issue_key(issue.number)).is_none()
        && issue.open_blockers() == 0
}

/// Priority rank: urgent 1 … low 4, none after them.
fn rank(issue: &Issue) -> u8 {
    match issue.priority() {
        0 => 5,
        p => p,
    }
}

/// The ready issues of `issues`, in the order to take them.
pub(crate) fn ready<'a>(issues: &'a [Issue], repo: &Repo, claims: &Claims) -> Vec<&'a Issue> {
    let mut out: Vec<&Issue> = issues.iter().filter(|i| is_ready(i, repo, claims)).collect();
    out.sort_by_key(|i| order(i));
    out
}

/// Where a ready issue goes in the order to take them.
pub(crate) fn order(issue: &Issue) -> (u8, u64, u64) {
    (rank(issue), issue.created, issue.number)
}

#[cfg(test)]
mod tests {
    use super::super::model::Link;
    use super::*;

    fn issue(number: u64, labels: &[&str], created: u64) -> Issue {
        Issue {
            number,
            open: true,
            created,
            labels: labels.iter().map(|l| (*l).to_owned()).collect(),
            ..Issue::default()
        }
    }

    fn link(number: u64, open: bool) -> Link {
        Link { number, title: String::new(), repo: String::new(), open }
    }

    #[test]
    fn the_ready_rule() {
        let repo = Repo::parse("o/r").unwrap();
        let mut claims = Claims::default();
        claims.claim("o/r#3", "t", 1).unwrap();
        let mut closed = issue(1, &[], 1);
        closed.open = false;
        let mut blocked = issue(5, &[], 1);
        blocked.blocked_by = vec![link(9, true)];
        let mut unblocked = issue(6, &[], 1);
        unblocked.blocked_by = vec![link(8, false)];
        let mut hidden = issue(7, &[], 1);
        hidden.unread_blockers = 1;
        let issues = [
            closed,
            issue(2, &["backlog"], 1),
            issue(3, &[], 1),
            issue(4, &["in progress"], 1),
            blocked,
            unblocked,
            hidden,
        ];
        let ready: Vec<u64> = ready(&issues, &repo, &claims).iter().map(|i| i.number).collect();
        assert_eq!(ready, [6]);
    }

    #[test]
    fn priority_first_then_oldest() {
        let repo = Repo::parse("o/r").unwrap();
        let issues = [
            issue(1, &[], 1),
            issue(2, &["priority: low"], 5),
            issue(3, &["priority: urgent"], 9),
            issue(4, &["priority: low"], 2),
            issue(5, &["priority: high"], 3),
        ];
        let order: Vec<u64> =
            ready(&issues, &repo, &Claims::default()).iter().map(|i| i.number).collect();
        assert_eq!(order, [3, 5, 4, 2, 1]);
    }
}
