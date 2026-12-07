//! Claude accounts: a name and a config folder each. A thread runs on one
//! (the default if it names none, or one that's gone), with
//! `CLAUDE_CONFIG_DIR` set to its folder.
//!
//! Kept in storage under `accounts` as `{"default": id, "list": [{"id",
//! "name", "initials", "dir"}]}`, and published on [`CHANNEL`] for the host
//! and the composer. With nothing stored yet there's one account, `main`,
//! on the folder Claude used before accounts.

use hal_sdk::{
    channels,
    json::{Persist, Value},
    *,
};

const KEY: &str = "accounts";
/// The list, for the host (which account folder a thread runs in) and the
/// composer (the model menu and badge).
pub(super) const CHANNEL: &str = "hal.claude.accounts/v1";

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Account {
    pub id: String,
    pub name: String,
    pub initials: String,
    pub dir: String,
}
persist!(Account { id, name, initials, dir });

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Accounts {
    pub default: String,
    pub list: Vec<Account>,
}
persist!(Accounts { default, list });

impl Accounts {
    /// What's stored, or the one account Claude had before accounts.
    pub(super) fn load() -> Self {
        Self::parse(host::kv_get(KEY).as_deref()).unwrap_or_else(|| {
            let dir = host::kv_get("config-dir").filter(|d| !d.is_empty());
            Self::first(dir.unwrap_or_else(|| host::claude_config().current))
        })
    }

    fn parse(stored: Option<&str>) -> Option<Self> {
        Self::from_json(&Value::parse(stored?)?)
    }

    fn first(dir: String) -> Self {
        let main = Account { id: "main".into(), name: "Main".into(), initials: "M".into(), dir };
        Self { default: main.id.clone(), list: vec![main] }
    }

    pub(super) fn save(&self) {
        let json = self.to_json().to_string();
        host::kv_set(KEY, Some(&json));
        self.publish();
    }

    pub(super) fn publish(&self) {
        if let Err(err) = channels::publish(CHANNEL, "list", &self.to_json().to_string()) {
            host::log(&format!("[claude] couldn't publish the accounts: {err}"));
        }
    }

    /// The account `id`, else the default, else the first.
    pub(super) fn resolve(&self, id: Option<&str>) -> Option<&Account> {
        let find = |id: &str| self.list.iter().find(|a| a.id == id);
        id.and_then(find).or_else(|| find(&self.default)).or_else(|| self.list.first())
    }

    /// The folder for account `id` ([`Self::resolve`]); empty with no
    /// accounts, for no `CLAUDE_CONFIG_DIR` at all.
    pub(super) fn dir(&self, id: Option<&str>) -> String {
        self.resolve(id).map(|a| a.dir.clone()).unwrap_or_default()
    }

    /// Add an account named `name` on folder `dir`.
    pub(super) fn add(&mut self, name: &str, dir: &str) -> Result<(), String> {
        let (name, dir) = (name.trim(), dir.trim());
        if name.is_empty() || dir.is_empty() {
            return Err("Give the account a name and a folder.".into());
        }
        if !dir.starts_with('/') && !dir.starts_with("~/") {
            return Err(format!("Use a full path, such as ~/.claude-work ({dir} isn't one)."));
        }
        let base: String =
            name.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect();
        let base = if base.is_empty() { "account".to_owned() } else { base };
        let mut id = base.clone();
        let mut n = 2;
        while self.list.iter().any(|a| a.id == id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        if self.list.is_empty() {
            self.default.clone_from(&id);
        }
        self.list.push(Account {
            id,
            name: name.into(),
            initials: initials(name),
            dir: dir.into(),
        });
        Ok(())
    }

    pub(super) fn rename(&mut self, id: &str, name: &str) {
        let name = name.trim();
        if let Some(a) = self.list.iter_mut().find(|a| a.id == id)
            && !name.is_empty()
        {
            a.name = name.into();
            a.initials = initials(name);
        }
    }

    /// Remove account `id`. Its threads start on the default from then on.
    pub(super) fn remove(&mut self, id: &str) {
        self.list.retain(|a| a.id != id);
        if !self.list.iter().any(|a| a.id == self.default) {
            self.default = self.list.first().map(|a| a.id.clone()).unwrap_or_default();
        }
    }
}

/// Up to two letters: the first of the first two words.
fn initials(name: &str) -> String {
    let letters: String =
        name.split_whitespace().filter_map(|w| w.chars().next()).take(2).collect();
    letters.to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_stored_shape_and_ignores_extras() {
        let stored = r#"{"default":"work","revision":7,"list":[
            {"id":"main","name":"Main","initials":"M","dir":"~/.claude-hub","state":"ready"},
            {"id":"work","name":"Work","initials":"W","dir":"~/.claude-work","added":1},
            {"id":"personal","name":"Personal","initials":"P","dir":"/Users/me/.claude-p"}]}"#;
        let accounts = Accounts::parse(Some(stored)).unwrap();
        assert_eq!(accounts.default, "work");
        let names: Vec<_> = accounts.list.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Main", "Work", "Personal"]);
        assert_eq!(accounts.dir(Some("personal")), "/Users/me/.claude-p");
        assert_eq!(accounts.dir(None), "~/.claude-work");
        assert_eq!(accounts.dir(Some("gone")), "~/.claude-work");
        // Written back in the same shape, without the extras.
        let again = Accounts::parse(Some(&accounts.to_json().to_string())).unwrap();
        assert_eq!(again, accounts);
    }

    #[test]
    fn removing_any_account_works_and_moves_the_default() {
        let mut accounts = Accounts::first("~/.claude".into());
        accounts.add("Work Stuff", "~/.claude-work").unwrap();
        assert_eq!(accounts.list[1].id, "workstuff");
        assert_eq!(accounts.list[1].initials, "WS");
        assert!(accounts.add("Bad", "relative").is_err());
        accounts.remove("main");
        assert_eq!(accounts.default, "workstuff");
        assert_eq!(accounts.dir(Some("main")), "~/.claude-work");
        accounts.remove("workstuff");
        assert!(accounts.list.is_empty());
        assert_eq!(accounts.dir(None), "", "no accounts: no CLAUDE_CONFIG_DIR");
        accounts.add("Main", "~/.claude").unwrap();
        assert_eq!(accounts.default, "main");
    }
}
