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
    pub dir: String,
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

    /// The config folder for account `id` ([`Self::resolve`]); with no
    /// accounts, the one Claude uses with no `CLAUDE_CONFIG_DIR`.
    pub fn dir(&self, id: Option<&str>) -> PathBuf {
        self.resolve(id).map(|a| config_dir::expand(&a.dir)).unwrap_or_else(config_dir::default_dir)
    }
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
                {"id":"work","name":"Work","initials":"W","dir":"/b","extra":1}]}"#,
        )
        .unwrap();
        assert_eq!(accounts.dir(Some("main")), PathBuf::from("/a"));
        assert_eq!(accounts.dir(None), PathBuf::from("/b"));
        assert_eq!(accounts.dir(Some("removed")), PathBuf::from("/b"));
        let none = Accounts::default();
        assert_eq!(none.dir(Some("main")), config_dir::default_dir());
    }
}
