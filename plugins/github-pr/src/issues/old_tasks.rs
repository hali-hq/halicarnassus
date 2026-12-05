//! Ids of the repo-local tracker this repository used before GitHub Issues
//! (`T-k3f9`), and the issue each became, from `docs/tasks-to-issues.md`
//! (built in: the map is final). Old conversations and notes name issues
//! that way.

use super::Repo;

/// The repository the old tasks were imported into.
pub(crate) const REPO: &str = "hali-hq/halicarnassus";

/// The map's markdown table: `| T-058q | [#5](…) |` a row.
const MAP: &str = include_str!("../../../../docs/tasks-to-issues.md");

/// Whether `s` is written like an old task id: `T-` and 4 lowercase letters
/// or digits.
pub(crate) fn is_task_id(s: &str) -> bool {
    s.strip_prefix("T-").is_some_and(|rest| {
        rest.len() == 4 && rest.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}

/// The issue the old task `id` became.
pub(crate) fn issue_of(id: &str) -> Option<u64> {
    issue_in(MAP, id)
}

/// The repository and issue the old task `id` became.
pub(crate) fn resolve(id: &str) -> Option<(Repo, u64)> {
    Some((Repo::parse(REPO)?, issue_of(id)?))
}

fn issue_in(map: &str, id: &str) -> Option<u64> {
    if !is_task_id(id) {
        return None;
    }
    map.lines().find_map(|line| {
        let mut cells = line.split('|').map(str::trim).skip(1);
        if cells.next()? != id {
            return None;
        }
        cells.next()?.strip_prefix("[#")?.split(']').next()?.parse().ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_resolve_and_others_dont() {
        let map = "| Task | Issue |\n|---|---|\n| T-ab12 | [#5](https://x/5) |\n| T-cd34 | \
                   [#40](https://x/40) |\n";
        assert_eq!(issue_in(map, "T-ab12"), Some(5));
        assert_eq!(issue_in(map, "T-cd34"), Some(40));
        assert_eq!(issue_in(map, "T-zz99"), None);
        assert_eq!(issue_in(map, "Task"), None);
        assert_eq!(issue_in(map, "T-AB12"), None);
    }

    #[test]
    fn the_built_in_map_is_whole() {
        let rows = MAP.lines().filter(|l| l.starts_with("| T-")).count();
        assert!(rows > 300, "{rows} rows");
        for line in MAP.lines().filter(|l| l.starts_with("| T-")) {
            let id = line.split('|').nth(1).unwrap().trim();
            assert!(issue_of(id).is_some(), "{line}");
        }
    }
}
