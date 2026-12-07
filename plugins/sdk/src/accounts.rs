//! Providers' accounts, for showing (docs/design/provider-accounts.md §6):
//! read from [`ACCOUNTS_CHANNEL`], which each provider with accounts
//! publishes under its own id. Display only: nothing here carries authority,
//! and a value another plugin publishes under a provider's name is ignored.
//!
//! An account shows only where its provider has more than one, or where a
//! thread's account was removed ("Work (removed)").
//!
//! ```ignore
//! use hal_sdk::{accounts, interests::Interest};
//!
//! // In `render`: read the channel (say so in an interest first).
//! let views = accounts::views();
//! if let Some(shown) = accounts::shown(info.account.as_ref(), provider.as_deref(), &views) {
//!     // shown.initials, shown.label() ("Work", "Work (removed)")
//! }
//! ```

use crate::agent::{ACCOUNTS_CHANNEL, AccountEntry, AccountsView};
use crate::json::{Persist, Value};
use crate::{AccountRef, El, Styled, channels, div};

/// Every provider's accounts, as each publishes them on [`ACCOUNTS_CHANNEL`]
/// under its own id (a value published by anyone else for it is dropped).
/// List the channel in an interest so views render again when it changes.
pub fn views() -> Vec<AccountsView> {
    channels::published(ACCOUNTS_CHANNEL, None)
        .into_iter()
        .filter(|v| v.plugin == v.key)
        .filter_map(|v| {
            let view = AccountsView::from_json(&Value::parse(&v.value)?)?;
            (view.provider == v.plugin).then_some(view)
        })
        .collect()
}

/// `provider`'s accounts in `views`, when it has more than one: the ones a
/// menu groups its models by. `None` for one account or none.
pub fn several<'a>(views: &'a [AccountsView], provider: &str) -> Option<&'a [AccountEntry]> {
    views
        .iter()
        .find(|v| v.provider == provider)
        .map(|v| v.accounts.as_slice())
        .filter(|a| a.len() > 1)
}

/// What a thread's account looks like where it's shown ([`shown`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    /// The account's id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Its badge.
    pub initials: String,
    /// The account was removed: the thread asks where to go on.
    pub removed: bool,
}

impl Shown {
    /// "Work", or "Work (removed)".
    pub fn label(&self) -> String {
        if self.removed { format!("{} (removed)", self.name) } else { self.name.clone() }
    }
}

/// The account to show for a thread bound to `account` on `provider` (its
/// own, else the provider's default), if one should show: its provider has more than one, or it
/// was removed (even with one left). A thread that hasn't bound to one yet
/// shows its provider's default, where it will start.
pub fn shown(
    account: Option<&AccountRef>,
    provider: Option<&str>,
    views: &[AccountsView],
) -> Option<Shown> {
    if let Some(bound) = account {
        let entry = views
            .iter()
            .find(|v| v.provider == bound.provider)
            .and_then(|v| v.accounts.iter().find(|a| a.id == bound.id));
        let removed = bound.removed;
        if !removed && several(views, &bound.provider).is_none() {
            return None;
        }
        return Some(Shown {
            id: bound.id.clone(),
            name: entry.map_or_else(|| bound.name.clone(), |e| e.name.clone()),
            initials: entry.map_or_else(|| initials(&bound.name), |e| e.initials.clone()),
            removed,
        });
    }
    let default = several(views, provider?)?.iter().find(|a| a.default)?;
    Some(Shown {
        id: default.id.clone(),
        name: default.name.clone(),
        initials: default.initials.clone(),
        removed: false,
    })
}

/// The id of the account a thread bound to `account` is on (or, before it binds, will
/// start on) for `provider`: what a model menu ticks. `None` when its
/// provider has one account, or the thread's was removed (no other account
/// is ticked for it then).
pub fn ticked(
    account: Option<&AccountRef>,
    provider: &str,
    views: &[AccountsView],
) -> Option<String> {
    match account {
        Some(bound) if bound.provider == provider => (!bound.removed).then(|| bound.id.clone()),
        Some(_) => None,
        None => several(views, provider)?.iter().find(|a| a.default).map(|a| a.id.clone()),
    }
}

/// An account's initials badge, as small as a 14 px icon beside its
/// provider's icon at the default text size, growing with the text. A
/// removed account's is faint, with a warning edge.
pub fn badge(shown: &Shown) -> El {
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .min_h(14.)
        .min_w(14.)
        .px(2.)
        .py(1.)
        .rounded(4.)
        .bg(if shown.removed { "surface" } else { "accent-soft" })
        .border_1()
        .border_color(if shown.removed { "warning" } else { "accent" })
        .text_size(9.)
        .line_height(1.1)
        .nowrap()
        .medium()
        .text_color(if shown.removed { "text-faint" } else { "text" })
        .child(shown.initials.clone())
}

/// A badge from a name when the provider's view doesn't say (a removed
/// account's): the first letters of its first two words, as providers make
/// them.
fn initials(name: &str) -> String {
    let words: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    if words.is_empty() { "?".to_owned() } else { words }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, name: &str, default: bool) -> AccountEntry {
        AccountEntry {
            id: id.into(),
            name: name.into(),
            initials: name[..1].into(),
            default,
            state: "ready".into(),
        }
    }

    fn view(accounts: Vec<AccountEntry>) -> Vec<AccountsView> {
        vec![AccountsView { provider: "hal.claude".into(), accounts }]
    }

    fn bound(id: &str, name: &str, removed: bool) -> Option<AccountRef> {
        Some(AccountRef {
            provider: "hal.claude".into(),
            id: id.into(),
            name: name.into(),
            removed,
        })
    }

    #[test]
    fn one_account_shows_nothing() {
        let views = view(vec![entry("main", "Main", true)]);
        assert_eq!(shown(bound("main", "Main", false).as_ref(), Some("hal.claude"), &views), None);
        assert_eq!(
            ticked(bound("main", "Main", false).as_ref(), "hal.claude", &views),
            Some("main".into())
        );
    }

    #[test]
    fn several_accounts_show_the_threads_own() {
        let views = view(vec![entry("main", "Main", true), entry("work", "Work", false)]);
        let got = shown(bound("work", "Work", false).as_ref(), Some("hal.claude"), &views).unwrap();
        assert_eq!(got.label(), "Work");
        assert_eq!(got.initials, "W");
        assert_eq!(
            ticked(bound("work", "Work", false).as_ref(), "hal.claude", &views),
            Some("work".into())
        );
    }

    #[test]
    fn a_removed_account_shows_even_alone_and_ticks_nothing() {
        let views = view(vec![entry("main", "Main", true)]);
        let info = bound("work", "Work", true);
        let got = shown(info.as_ref(), Some("hal.claude"), &views).unwrap();
        assert_eq!(got.label(), "Work (removed)");
        assert_eq!(ticked(info.as_ref(), "hal.claude", &views), None, "Main isn't ticked for it");
    }

    #[test]
    fn a_removed_accounts_badge_keeps_its_two_letters() {
        assert_eq!(initials("Enterprise Client Workspace"), "EC");
        assert_eq!(initials("work"), "W");
        assert_eq!(initials("  "), "?");
        let got = shown(bound("ec", "Enterprise Client", true).as_ref(), None, &[]).unwrap();
        assert_eq!(got.initials, "EC");
    }

    #[test]
    fn a_draft_shows_and_ticks_the_default() {
        let views = view(vec![entry("main", "Main", false), entry("work", "Work", true)]);
        assert_eq!(shown(None, Some("hal.claude"), &views).unwrap().id, "work");
        assert_eq!(ticked(None, "hal.claude", &views), Some("work".into()));
        assert_eq!(shown(None, None, &views), None);
    }

    #[test]
    fn another_providers_account_ticks_nothing_here() {
        let views = view(vec![entry("main", "Main", true), entry("work", "Work", false)]);
        let mut info = bound("work", "Work", false);
        if let Some(a) = info.as_mut() {
            a.provider = "hal.codex".into();
        }
        assert_eq!(ticked(info.as_ref(), "hal.claude", &views), None);
    }
}
