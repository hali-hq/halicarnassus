//! Claude accounts, as the Claude plugin publishes them: a name and a config
//! folder each. A thread runs on its account's folder, pinned at its first
//! launch ([`Accounts::pin`]); one whose account is gone runs on the default.
//! A thread's first launch also copies its account's variables into it
//! ([`env_for`]).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use gpui::App;
use serde::Deserialize;

use super::config_dir;

/// Where the Claude plugin publishes its list (`plugins/claude/src/accounts.rs`).
const CHANNEL: &str = "hal.claude.accounts/v1";

#[derive(Debug, Default, Deserialize, PartialEq)]
pub struct Account {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub initials: String,
    pub dir: String,
    /// The variables its new threads start with.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The model ids its folder's CLI lists (bare: `opus`).
    #[serde(default)]
    pub models: Vec<String>,
}

#[derive(Debug, Default, Deserialize, PartialEq)]
pub struct Accounts {
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub list: Vec<Account>,
}

impl Accounts {
    /// The account `id`, else the default, else the first.
    pub fn resolve(&self, id: Option<&str>) -> Option<&Account> {
        let find = |id: &str| self.list.iter().find(|a| a.id == id);
        id.and_then(find).or_else(|| find(&self.default)).or_else(|| self.list.first())
    }

    /// The account a thread naming `id` is pinned to: `id` itself when set,
    /// else the account whose folder `last` (the folder its session last ran
    /// in) is, else the default. Changing the default never moves a thread
    /// that has run: only one with no account and no folder yet takes it.
    pub fn pin(&self, id: Option<&str>, last: Option<&Path>) -> Option<String> {
        if let Some(id) = id {
            return Some(id.to_owned());
        }
        let ran_in = |a: &&Account| last.is_some_and(|l| config_dir::expand(&a.dir) == l);
        self.list.iter().find(ran_in).or_else(|| self.resolve(None)).map(|a| a.id.clone())
    }

    /// [`for_remote`] of this list.
    fn for_remote(&self, value: impl Fn(&str) -> String) -> Vec<hal_remote_proto::Account> {
        if self.list.len() < 2 {
            return Vec::new();
        }
        let first = self.resolve(None).map(|a| a.id.as_str());
        let with_models = |a: &Account| hal_remote_proto::Account {
            models: a.models.iter().map(|m| value(m)).collect(),
            ..a.to_proto()
        };
        let mut list: Vec<_> = self.list.iter().map(with_models).collect();
        list.sort_by_key(|a| Some(a.id.as_str()) != first);
        list
    }

    /// The config folder for account `id` ([`Self::resolve`]); with no
    /// accounts, the one Claude uses with no `CLAUDE_CONFIG_DIR`.
    pub fn dir(&self, id: Option<&str>) -> PathBuf {
        self.resolve(id).map(|a| config_dir::expand(&a.dir)).unwrap_or_else(config_dir::default_dir)
    }
}

impl Account {
    /// As a remote client sees it.
    pub fn to_proto(&self) -> hal_remote_proto::Account {
        hal_remote_proto::Account {
            id: self.id.clone(),
            name: self.name.clone(),
            initials: self.initials.clone(),
            models: Vec::new(),
        }
    }
}

/// The accounts to offer a remote client, the default first: none unless
/// there's more than one. Each lists its models as `value` turns a bare id
/// (`opus`) into the phone's [`hal_remote_proto::Model::value`].
pub fn for_remote(cx: &App, value: impl Fn(&str) -> String) -> Vec<hal_remote_proto::Account> {
    published(cx).map(|a| a.for_remote(value)).unwrap_or_default()
}

/// The account a thread naming `id`, whose session last ran in `last`, runs
/// on ([`Accounts::pin`]), as a remote client sees it: none unless there's
/// more than one.
pub fn remote_account(
    id: Option<&str>,
    last: Option<&Path>,
    cx: &App,
) -> Option<hal_remote_proto::Account> {
    let accounts = published(cx).filter(|a| a.list.len() > 1)?;
    accounts.resolve(accounts.pin(id, last).as_deref()).map(Account::to_proto)
}

/// The list the Claude plugin published, if it's running.
pub fn published(cx: &App) -> Option<Accounts> {
    let values = crate::plugins::channels::published(CHANNEL, None, cx);
    let value = values.iter().find(|v| v.plugin == crate::agent::CLAUDE)?;
    serde_json::from_str(&value.value).ok()
}

/// The account a thread naming `account`, whose session last ran in `last`,
/// is pinned to ([`Accounts::pin`]); none while the Claude plugin isn't
/// publishing a list.
pub fn pinned(account: Option<&str>, last: Option<&Path>, cx: &App) -> Option<String> {
    published(cx).and_then(|accounts| accounts.pin(account, last))
}

/// The variables account `account` ([`Accounts::resolve`]) gives a new
/// thread; none while the Claude plugin isn't publishing a list.
pub fn env_for(account: Option<&str>, cx: &App) -> BTreeMap<String, String> {
    published(cx)
        .and_then(|accounts| Some(accounts.resolve(account)?.env.clone()))
        .unwrap_or_default()
}

/// The config folder a thread on `account` runs in.
pub fn dir_for(account: Option<&str>, cx: &App) -> PathBuf {
    published(cx).map_or_else(config_dir::default_dir, |accounts| accounts.dir(account))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_runs_on_its_account_else_the_default() {
        let accounts: Accounts = serde_json::from_str(
            r#"{"default":"work","list":[
                {"id":"main","name":"Main","initials":"M","dir":"/a"},
                {"id":"work","name":"Work","initials":"W","dir":"/b","extra":1,
                 "models":["opus","qwen3:8b"],"env":{"EXAMPLE_FLAG":"1"}}]}"#,
        )
        .unwrap();
        assert!(accounts.resolve(Some("main")).unwrap().env.is_empty(), "stored before env");
        assert_eq!(accounts.resolve(None).unwrap().env["EXAMPLE_FLAG"], "1");
        assert_eq!(accounts.dir(Some("main")), PathBuf::from("/a"));
        assert_eq!(accounts.dir(None), PathBuf::from("/b"));
        assert_eq!(accounts.dir(Some("removed")), PathBuf::from("/b"));
        let none = Accounts::default();
        assert_eq!(none.dir(Some("main")), config_dir::default_dir());

        // A phone gets them the default first, with their initials and
        // their own models as it names them.
        let remote = accounts.for_remote(|m| format!("hal.claude:{m}"));
        let ids: Vec<_> = remote.iter().map(|a| (a.id.as_str(), a.initials.as_str())).collect();
        assert_eq!(ids, [("work", "W"), ("main", "M")]);
        assert_eq!(remote[0].models, ["hal.claude:opus", "hal.claude:qwen3:8b"]);
        assert!(remote[1].models.is_empty());
        assert!(none.for_remote(|m| m.to_owned()).is_empty());
    }

    /// A thread keeps the account it ran on when the default changes; one
    /// that never ran takes the default; an explicit account stays.
    #[test]
    fn a_thread_is_pinned_where_it_last_ran() {
        let accounts: Accounts = serde_json::from_str(
            r#"{"default":"work","list":[
                {"id":"main","name":"Main","dir":"/a"},
                {"id":"work","name":"Work","dir":"/b"}]}"#,
        )
        .unwrap();
        let a = Path::new("/a");
        assert_eq!(accounts.pin(None, Some(a)).as_deref(), Some("main"));
        assert_eq!(accounts.pin(None, None).as_deref(), Some("work"));
        assert_eq!(accounts.pin(None, Some(Path::new("/gone"))).as_deref(), Some("work"));
        assert_eq!(accounts.pin(Some("work"), Some(a)).as_deref(), Some("work"));
        assert_eq!(Accounts::default().pin(None, Some(a)), None);
    }
}
