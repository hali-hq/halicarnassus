//! Browsing history and fuzzy matching for the address bar and Start page.

use hal_sdk::{persist, util};

/// Maximum unique URLs kept in history (pruned by most recent visit).
const MAX_ENTRIES: usize = 500;

/// One visited page in browser history.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    /// Unix seconds of the most recent visit.
    pub last_visited: u64,
    /// Number of visits recorded.
    pub visits: u32,
}
persist!(HistoryEntry { url, title, last_visited, visits });

/// Persistent browser history, stored most-recently-visited first.
#[derive(Default, Clone, Debug)]
pub struct History {
    pub entries: Vec<HistoryEntry>,
}
persist!(History { entries });

impl History {
    /// Record a visit or title update for `url`.
    ///
    /// Ignores internal/blank schemes (`about:`, `data:`, `javascript:`).
    /// When `is_new_visit` is false, updates the title if it improved without
    /// incrementing the visit counter. Returns whether history changed.
    pub fn record(&mut self, url: &str, title: &str, now: u64, is_new_visit: bool) -> bool {
        let url = url.trim();
        if !recordable(url) {
            return false;
        }
        let title = title.trim();
        if let Some(pos) = self.entries.iter().position(|e| e.url == url) {
            let entry = &mut self.entries[pos];
            let mut changed = false;
            if !title.is_empty() && entry.title != title {
                title.clone_into(&mut entry.title);
                changed = true;
            }
            if is_new_visit {
                entry.visits = entry.visits.saturating_add(1);
                entry.last_visited = now.max(entry.last_visited);
                let item = self.entries.remove(pos);
                self.entries.insert(0, item);
                changed = true;
            }
            return changed;
        }
        if !is_new_visit {
            return false;
        }
        self.entries.insert(
            0,
            HistoryEntry {
                url: url.to_owned(),
                title: title.to_owned(),
                last_visited: now,
                visits: 1,
            },
        );
        self.entries.truncate(MAX_ENTRIES);
        true
    }

    /// Remove a single URL from history. Returns whether it existed.
    pub fn remove(&mut self, url: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.url != url);
        self.entries.len() != before
    }

    /// Remove all entries. Returns whether history was non-empty.
    pub fn clear(&mut self) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        self.entries.clear();
        true
    }

    /// Up to `limit` most recently visited pages.
    pub fn recent(&self, limit: usize) -> Vec<&HistoryEntry> {
        self.entries.iter().take(limit).collect()
    }

    /// Fuzzy-match `query` against history entries, returning up to `limit`
    /// results ordered best-first (prefix/host matches, fuzzy match quality,
    /// visit count, and recency).
    pub fn search(&self, query: &str, limit: usize) -> Vec<&HistoryEntry> {
        let query = query.trim();
        if query.is_empty() {
            return self.recent(limit);
        }
        let lower_q = query.to_lowercase();
        let mut scored: Vec<(i32, usize, &HistoryEntry)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(rank, entry)| {
                let display = display_url(&entry.url);
                let url_score = util::fuzzy_score(query, display)
                    .or_else(|| util::fuzzy_score(query, &entry.url));
                let title_score = (!entry.title.is_empty())
                    .then(|| util::fuzzy_score(query, &entry.title))
                    .flatten();
                let mut best = match (url_score, title_score) {
                    (Some(u), Some(t)) => u.max(t),
                    (Some(u), None) => u,
                    (None, Some(t)) => t,
                    (None, None) => return None,
                };
                // Real-browser omnibox feel: direct prefix on host/path ranks
                // cleanly above loose subsequence matches.
                let lower_display = display.to_lowercase();
                if lower_display.starts_with(&lower_q) {
                    best = best.saturating_add(4_000);
                } else if lower_display.contains(&lower_q) {
                    best = best.saturating_add(1_500);
                } else if !entry.title.is_empty() && entry.title.to_lowercase().contains(&lower_q) {
                    best = best.saturating_add(1_000);
                }
                let freq = i32::try_from(entry.visits.min(50)).unwrap_or(50) * 15;
                let recency = util::recency_bonus(Some(rank));
                Some((best.saturating_add(freq).saturating_add(recency), rank, entry))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().take(limit).map(|(_, _, e)| e).collect()
    }
}

/// Whether `url` should be saved in browsing history.
pub fn recordable(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file://")
}

/// Shorten a URL for display (`https://www.example.com/docs/` → `example.com/docs`).
pub fn display_url(url: &str) -> &str {
    let stripped =
        url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
    let stripped = stripped.strip_prefix("www.").unwrap_or(stripped);
    stripped.strip_suffix('/').unwrap_or(stripped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_dedupes_and_updates_titles() {
        let mut h = History::default();
        assert!(!h.record("about:blank#1", "", 10, true));
        assert!(h.record("https://docs.rs/gpui", "", 100, true));
        assert_eq!(h.entries.len(), 1);
        assert_eq!(h.entries[0].visits, 1);

        // Title arriving after load doesn't double-count the visit.
        assert!(h.record("https://docs.rs/gpui", "gpui - Rust", 101, false));
        assert_eq!(h.entries[0].title, "gpui - Rust");
        assert_eq!(h.entries[0].visits, 1);

        // Visiting another site moves it to the top.
        assert!(h.record("https://github.com/zed-industries/zed", "Zed", 200, true));
        assert_eq!(h.entries[0].url, "https://github.com/zed-industries/zed");

        // Revisiting docs.rs bumps visits and moves it back to the top.
        assert!(h.record("https://docs.rs/gpui", "gpui - Rust", 300, true));
        assert_eq!(h.entries[0].url, "https://docs.rs/gpui");
        assert_eq!(h.entries[0].visits, 2);
    }

    #[test]
    fn fuzzy_search_ranks_prefix_and_title_matches() {
        let mut h = History::default();
        h.record("https://news.ycombinator.com/", "Hacker News", 100, true);
        h.record("https://github.com/rust-lang/rust", "The Rust Programming Language", 200, true);
        h.record("https://docs.rs/gpui/latest", "gpui - Rust", 300, true);

        let gh = h.search("git", 5);
        assert_eq!(gh.first().map(|e| e.url.as_str()), Some("https://github.com/rust-lang/rust"));

        let hn = h.search("hack", 5);
        assert_eq!(hn.first().map(|e| e.url.as_str()), Some("https://news.ycombinator.com/"));

        let empty = h.search("", 2);
        assert_eq!(empty.len(), 2);
        assert_eq!(empty[0].url, "https://docs.rs/gpui/latest");
    }

    #[test]
    fn display_url_strips_scheme_www_and_trailing_slash() {
        assert_eq!(display_url("https://www.github.com/"), "github.com");
        assert_eq!(display_url("http://localhost:3000/app"), "localhost:3000/app");
    }

    #[test]
    fn title_updates_do_not_resurrect_removed_or_cleared_entries() {
        let mut h = History::default();
        assert!(h.record("https://mail.example.com", "Inbox", 100, true));
        assert!(h.remove("https://mail.example.com"));
        assert!(!h.record("https://mail.example.com", "(1) Inbox", 105, false));
        assert!(h.entries.is_empty());

        assert!(h.record("https://chat.example.com", "Chat", 200, true));
        assert!(h.clear());
        assert!(!h.record("https://chat.example.com", "(2) Chat", 205, false));
        assert!(h.entries.is_empty());
    }
}
