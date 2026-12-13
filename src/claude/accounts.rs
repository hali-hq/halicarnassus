//! Claude's account folders, as an older `hal.claude` lists them: only for
//! the host's own session copy for a `hal.claude` that doesn't prepare
//! (`agent.prepare`), and the move divider's account name. Accounts themselves are provider-neutral
//! (`agent::accounts`). Remove with `claude_settings`.

use std::path::PathBuf;

use gpui::App;
use serde::Deserialize;

use super::config_dir;

/// Where `hal.claude` lists its accounts with their folders.
const CHANNEL: &str = "hal.claude.accounts/v1";

#[derive(Deserialize)]
struct Account {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    dir: String,
}

#[derive(Deserialize)]
struct Accounts {
    #[serde(default)]
    default: String,
    #[serde(default)]
    list: Vec<Account>,
}

/// The config folder a Claude thread on `account` runs in: its folder,
/// else the default's, else the first's; with no list or an empty folder,
/// the one Claude uses with no `CLAUDE_CONFIG_DIR`.
pub fn dir_for(account: Option<&str>, cx: &App) -> PathBuf {
    resolve(account, cx)
        .filter(|a| !a.dir.is_empty())
        .map_or_else(config_dir::default_dir, |a| config_dir::expand(&a.dir))
}

/// The name of the account a Claude thread on `account` runs on, as an
/// older `hal.claude` lists it.
pub fn name_for(account: Option<&str>, cx: &App) -> Option<String> {
    resolve(account, cx).map(|a| a.name).filter(|n| !n.is_empty())
}

/// The account `account`, else the default, else the first, from the list.
fn resolve(account: Option<&str>, cx: &App) -> Option<Account> {
    let values = crate::plugins::channels::published(CHANNEL, None, cx);
    let value = values.iter().find(|v| v.plugin == crate::agent::CLAUDE)?;
    let accounts: Accounts = serde_json::from_str(&value.value).ok()?;
    let at = |id: &str| accounts.list.iter().position(|a| a.id == id);
    let ix = account.and_then(at).or_else(|| at(&accounts.default)).unwrap_or(0);
    accounts.list.into_iter().nth(ix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_plugins_folders() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            assert_eq!(dir_for(Some("main"), cx), config_dir::default_dir(), "none listed");
            crate::plugins::channels::publish_for_test(
                crate::agent::CLAUDE,
                CHANNEL,
                "list",
                r#"{"default":"work","list":[{"id":"main","name":"Main","dir":"/a"},
                    {"id":"work","name":"Work","dir":"/b"}]}"#,
                cx,
            );
            assert_eq!(dir_for(Some("main"), cx), PathBuf::from("/a"));
            assert_eq!(name_for(Some("main"), cx).as_deref(), Some("Main"));
            assert_eq!(name_for(Some("removed"), cx).as_deref(), Some("Work"));
            assert_eq!(dir_for(None, cx), PathBuf::from("/b"));
            assert_eq!(dir_for(Some("removed"), cx), PathBuf::from("/b"));
            // An account with an empty folder uses the default folder.
            crate::plugins::channels::publish_for_test(
                crate::agent::CLAUDE,
                CHANNEL,
                "list",
                r#"{"default":"main","list":[{"id":"main","name":"Main","dir":""}]}"#,
                cx,
            );
            assert_eq!(dir_for(Some("main"), cx), config_dir::default_dir());
        });
    }
}
