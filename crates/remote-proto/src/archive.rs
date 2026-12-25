//! The archive by conversation ([`crate::Request::Archived`]'s `families`):
//! which archived threads go together, and where. Here so that the host and
//! the phone apps' stand-in for it answer alike.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::{ArchivedUnder, MAX_ARCHIVED_PAGE};

/// An archived thread, as [`archived_families`] looks at it.
#[derive(Clone, Copy, Debug)]
pub struct ArchivedNode<'a> {
    pub id: &'a str,
    /// The thread that started it, archived or not.
    pub parent: Option<&'a str>,
    /// It's what the query asks for (without a query, all are).
    pub matches: bool,
}

/// Which conversations [`archived_families`] picks.
#[derive(Clone, Copy, Debug, Default)]
pub struct FamiliesAsked<'a> {
    /// There's a query: conversations under live threads go with the others,
    /// each with only its matches and the threads those are under.
    pub searching: bool,
    /// Only those under this live thread.
    pub under: Option<&'a str>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

/// A page of conversations, and the counts of [`crate::Response::Archived`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Families {
    /// The page's threads, as places in the list given: each conversation's
    /// top thread, then the rest of it.
    pub threads: Vec<usize>,
    pub has_more: bool,
    pub total: u32,
    pub under: Vec<ArchivedUnder>,
}

/// The conversations in `nodes` (one project's archived threads, the last
/// archived first) that `asked` picks. `live`: the project's live threads.
pub fn archived_families(
    nodes: &[ArchivedNode<'_>],
    live: &HashSet<&str>,
    asked: FamiliesAsked<'_>,
) -> Families {
    let by_id: HashMap<&str, usize> = nodes.iter().enumerate().map(|(ix, n)| (n.id, ix)).collect();
    let parents: Vec<Option<usize>> =
        nodes.iter().map(|n| n.parent.and_then(|p| by_id.get(p).copied())).collect();
    // What matches, and what that is under.
    let mut kept = HashSet::new();
    for (ix, _) in nodes.iter().enumerate().filter(|(_, n)| n.matches) {
        let mut at = Some(ix);
        while let Some(ix) = at.filter(|ix| kept.insert(*ix)) {
            at = parents[ix];
        }
    }
    let mut families: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for ix in (0..nodes.len()).filter(|ix| kept.contains(ix)) {
        let top = top_of(&parents, ix);
        let family = families.entry(top).or_insert_with(|| vec![top]);
        if ix != top {
            family.push(ix);
        }
    }

    let mut under: BTreeMap<&str, ArchivedUnder> = BTreeMap::new();
    let mut picked = Vec::new();
    for (top, family) in families {
        let home = nodes[top].parent.filter(|p| live.contains(p));
        if asked.under.is_some() {
            if home == asked.under {
                picked.push(family);
            }
        } else if let Some(home) = home.filter(|_| !asked.searching) {
            let counts = under.entry(home).or_insert_with(|| ArchivedUnder {
                thread: home.to_owned(),
                ..ArchivedUnder::default()
            });
            counts.conversations += 1;
            counts.threads = counts.threads.saturating_add(count(family.len()));
        } else {
            picked.push(family);
        }
    }

    let total = count(picked.len());
    let limit = asked.limit.unwrap_or(MAX_ARCHIVED_PAGE).min(MAX_ARCHIVED_PAGE) as usize;
    let mut rest = picked.into_iter().skip(asked.offset.unwrap_or(0) as usize).peekable();
    let mut threads = Vec::new();
    for _ in 0..limit {
        // Whole, however many threads the first one has.
        let fits = |family: &Vec<usize>| {
            threads.is_empty() || threads.len() + family.len() <= MAX_ARCHIVED_PAGE as usize
        };
        let Some(family) = rest.next_if(fits) else { break };
        threads.extend(family);
    }
    Families {
        threads,
        has_more: rest.peek().is_some(),
        total,
        under: under.into_values().collect(),
    }
}

/// The thread `ix` is under in the end, or itself. One whose parents loop
/// (none should) stands on its own.
fn top_of(parents: &[Option<usize>], ix: usize) -> usize {
    let mut at = ix;
    for _ in 0..parents.len() {
        match parents[at] {
            Some(parent) => at = parent,
            None => return at,
        }
    }
    ix
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node<'a>(id: &'a str, parent: Option<&'a str>) -> ArchivedNode<'a> {
        ArchivedNode { id, parent, matches: true }
    }

    fn ids<'a>(nodes: &[ArchivedNode<'a>], families: &Families) -> Vec<&'a str> {
        families.threads.iter().map(|ix| nodes[*ix].id).collect()
    }

    fn under(thread: &str, conversations: u32, threads: u32) -> ArchivedUnder {
        ArchivedUnder { thread: thread.into(), conversations, threads }
    }

    #[test]
    fn conversations_come_whole_and_those_under_live_threads_apart() {
        let nodes = [
            node("child", Some("top")),
            node("worker", Some("live")),
            node("top", None),
            node("deep", Some("child")),
            node("orphan", Some("deleted")),
            node("helper", Some("worker")),
        ];
        let live = HashSet::from(["live", "other"]);
        let ask = |asked| archived_families(&nodes, &live, asked);

        let all = ask(FamiliesAsked::default());
        assert_eq!(ids(&nodes, &all), ["top", "child", "deep", "orphan"]);
        assert_eq!((all.total, all.has_more), (2, false));
        assert_eq!(all.under, [under("live", 1, 2)]);

        // Only the counts.
        let counts = ask(FamiliesAsked { limit: Some(0), ..Default::default() });
        assert_eq!((counts.threads.len(), counts.total, counts.has_more), (0, 2, true));
        assert_eq!(counts.under, all.under);

        // A page of one: the whole conversation, and the next starts after it.
        let page = |offset| {
            let asked =
                FamiliesAsked { limit: Some(1), offset: Some(offset), ..Default::default() };
            let page = ask(asked);
            (ids(&nodes, &page), page.has_more)
        };
        assert_eq!(page(0), (vec!["top", "child", "deep"], true));
        assert_eq!(page(1), (vec!["orphan"], false));
        assert_eq!(page(2), (vec![], false), "the archive shrank meanwhile");

        let below = ask(FamiliesAsked { under: Some("live"), ..Default::default() });
        assert_eq!(ids(&nodes, &below), ["worker", "helper"]);
        assert_eq!((below.total, below.under.len()), (1, 0));
        let none = ask(FamiliesAsked { under: Some("other"), ..Default::default() });
        assert_eq!((none.threads.len(), none.total), (0, 0));
    }

    #[test]
    fn a_search_keeps_matches_and_what_they_are_under() {
        let mut nodes = [
            node("sibling", Some("top")),
            node("top", None),
            node("deep", Some("child")),
            node("child", Some("top")),
            node("other", None),
            node("worker", Some("live")),
        ];
        for n in &mut nodes {
            n.matches = matches!(n.id, "deep" | "worker");
        }
        let live = HashSet::from(["live"]);
        let asked = FamiliesAsked { searching: true, ..Default::default() };
        let found = archived_families(&nodes, &live, asked);
        assert_eq!(ids(&nodes, &found), ["top", "deep", "child", "worker"]);
        assert_eq!((found.total, found.under.len()), (2, 0));
    }

    #[test]
    fn a_page_ends_early_but_never_inside_a_conversation() {
        let names: Vec<String> = (0..300).map(|n| format!("t{n}")).collect();
        // t0 and t1 alone, then t2 with 249 under it, then 49 alone.
        let nodes: Vec<ArchivedNode<'_>> = names
            .iter()
            .enumerate()
            .map(|(n, id)| node(id, (3..252).contains(&n).then_some("t2")))
            .collect();
        let page = |offset| {
            let asked =
                FamiliesAsked { limit: Some(50), offset: Some(offset), ..Default::default() };
            let page = archived_families(&nodes, &HashSet::new(), asked);
            (page.threads.len(), page.has_more, page.total)
        };
        assert_eq!(page(0), (2, true, 51), "the big one doesn't fit after them");
        assert_eq!(page(2), (250, true, 51), "larger than a page, and whole");
        assert_eq!(page(3), (48, false, 51));
    }

    #[test]
    fn threads_whose_parents_loop_stand_alone() {
        let nodes = [
            node("hanger", Some("b")),
            node("a", Some("c")),
            node("b", Some("a")),
            node("c", Some("b")),
            node("own", Some("own")),
        ];
        let all = archived_families(&nodes, &HashSet::new(), FamiliesAsked::default());
        assert_eq!(ids(&nodes, &all), ["hanger", "a", "b", "c", "own"]);
        assert_eq!(all.total, 5);
    }
}
