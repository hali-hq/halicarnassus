//! Claude accounts, as the Claude plugin publishes them: a name and a config
//! folder each. A thread runs on its account's folder; one that names none,
//! or one that's gone, runs on the default.

use std::path::PathBuf;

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

/// The account a thread naming `id` runs on, as a remote client sees it:
/// none unless there's more than one.
pub fn remote_account(id: Option<&str>, cx: &App) -> Option<hal_remote_proto::Account> {
    let accounts = published(cx).filter(|a| a.list.len() > 1)?;
    accounts.resolve(id).map(Account::to_proto)
}

/// The list the Claude plugin published, if it's running.
pub fn published(cx: &App) -> Option<Accounts> {
    let values = crate::plugins::channels::published(CHANNEL, None, cx);
    let value = values.iter().find(|v| v.plugin == crate::agent::CLAUDE)?;
    serde_json::from_str(&value.value).ok()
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
                 "models":["opus","qwen3:8b"]}]}"#,
        )
        .unwrap();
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
}
