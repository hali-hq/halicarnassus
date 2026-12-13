//! Claude accounts: a name and a config folder each. A thread runs on one
//! (the default if it names none, or one that's gone), with
//! `CLAUDE_CONFIG_DIR` set to its folder.
//!
//! Kept in storage under `accounts` as `{"default": id, "list": [{"id",
//! "name", "initials", "dir", "env"}]}`, and published on the shared
//! accounts channel (`hal_sdk::accounts`, without the folders) for the host,
//! the composer and schedules, each with the `models` its folder's CLI lists
//! (ids, from [`MODELS`]); also on [`OLD_CHANNEL`] for a release. With nothing stored yet there's one account, `main`,
//! on the folder Claude used before accounts.
//!
//! An account's `env` is the variables its new threads start with: the
//! host copies them into a thread at its first launch, under the thread's
//! own (`src/thread.rs`), so changing them later moves no thread.

use std::collections::BTreeMap;

use hal_sdk::{
    accounts,
    agent::Model,
    channels,
    json::{Persist, Value},
    *,
};

const KEY: &str = "accounts";
/// `hal call claude help`: the account commands.
pub(super) const HELP: &str = "\
Claude accounts (Settings → Claude Code → Accounts), for a run with no window:
  hal call claude accounts                        id, name, folder; which is the default
  hal call claude account-add <name> <folder>     a full path (/… or ~/…)
  hal call claude account-default <id>            threads naming no account run on it
  hal call claude account-rename <id> <name>
  hal call claude account-remove <id>             its threads move to the default
  hal call claude account-env <id> [KEY=VALUE…] [--clear]
                                                  show the variables its new threads start
                                                  with, or replace them (--clear: none)
Also: provider.set-enabled on|off, provider.detect.";
/// Storage: each account's models, `{account id: [Model]}`.
pub(super) const MODELS: &str = "models";
/// The list with each account's folder, as builds before the shared
/// channel (`hal_sdk::accounts::CHANNEL`) read it: an older host's own
/// copy for an older hal.claude reads the folders here. Remove after one
/// release.
pub(super) const OLD_CHANNEL: &str = "hal.claude.accounts/v1";

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Account {
    pub id: String,
    pub name: String,
    pub initials: String,
    pub dir: String,
    /// The variables its new threads start with.
    pub env: BTreeMap<String, String>,
}
persist!(Account { id, name, initials, dir, env });

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Accounts {
    pub default: String,
    pub list: Vec<Account>,
}
persist!(Accounts { default, list });

impl Accounts {
    /// What's stored, or the one account Claude had before accounts.
    pub(super) fn load() -> Self {
        Self::from_stored(host::kv_get(KEY).as_deref(), host::kv_get("config-dir").as_deref())
    }

    /// Resolve stored accounts, falling back to the legacy `config-dir`
    /// preference (empty means no `CLAUDE_CONFIG_DIR`, so a fresh Main uses
    /// plain `claude`'s login rather than exporting `~/.claude`).
    fn from_stored(stored: Option<&str>, legacy_config_dir: Option<&str>) -> Self {
        Self::parse(stored)
            .unwrap_or_else(|| Self::first(legacy_config_dir.unwrap_or_default().to_owned()))
    }

    fn parse(stored: Option<&str>) -> Option<Self> {
        Self::from_json(&Value::parse(stored?)?)
    }

    pub(super) fn first(dir: String) -> Self {
        let main = Account {
            id: "main".into(),
            name: "Main".into(),
            initials: "M".into(),
            dir,
            env: BTreeMap::new(),
        };
        Self { default: main.id.clone(), list: vec![main] }
    }

    pub(super) fn save(&self) {
        let json = self.to_json().to_string();
        host::kv_set(KEY, Some(&json));
        self.publish();
    }

    /// Publish the list on the shared channel (without the folders,
    /// which are ours) and on the old one (with them).
    pub(super) fn publish(&self) {
        let old = self.with_models(&stored_models());
        let shared = without_dirs(old.clone());
        for (channel, json) in [(accounts::CHANNEL, shared), (OLD_CHANNEL, old)] {
            if let Err(err) = channels::publish(channel, accounts::KEY, &json.to_string()) {
                host::log(&format!("[claude] couldn't publish the accounts on {channel}: {err}"));
            }
        }
    }

    /// The list as published: each account with its models' ids.
    fn with_models(&self, catalogs: &BTreeMap<String, Vec<Model>>) -> Value {
        let mut json = self.to_json();
        if let Value::Object(fields) = &mut json
            && let Some(Value::Array(list)) = fields.get_mut("list")
        {
            for (entry, account) in list.iter_mut().zip(&self.list) {
                let ids = catalogs.get(&account.id).into_iter().flatten();
                let ids = ids.map(|m| Value::String(m.value.clone())).collect();
                if let Value::Object(entry) = entry {
                    entry.insert("models".into(), Value::Array(ids));
                }
            }
        }
        json
    }

    /// The account `id`, else the default, else the first.
    pub(super) fn resolve(&self, id: Option<&str>) -> Option<&Account> {
        let find = |id: &str| self.list.iter().find(|a| a.id == id);
        id.and_then(find).or_else(|| find(&self.default)).or_else(|| self.list.first())
    }

    /// The folder for account `id` ([`Self::resolve`]); empty with no
    /// accounts or a default account whose folder is empty, for no
    /// `CLAUDE_CONFIG_DIR` override.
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
            env: BTreeMap::new(),
        });
        Ok(())
    }

    /// Give account `id` the variables `env` for its new threads.
    pub(super) fn set_env(&mut self, id: &str, env: Vec<(String, String)>) {
        if let Some(a) = self.list.iter_mut().find(|a| a.id == id) {
            a.env = env.into_iter().collect();
        }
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

    /// The `hal call claude` account commands ([`HELP`]), for a computer
    /// with no window to open Settings in: what to print, with `self`
    /// changed (and to be saved) unless it's `accounts`.
    pub(super) fn cli(&mut self, method: &str, args: &[String]) -> Result<String, String> {
        let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or_default();
        let known = |id: &str| {
            if self.list.iter().any(|a| a.id == id) {
                Ok(())
            } else {
                Err(format!("There's no account `{id}`; `hal call claude accounts` lists them."))
            }
        };
        match (method, args.len()) {
            ("accounts", _) => Ok(self.describe()),
            ("account-add", 2) => self.add(arg(0), arg(1)).map(|()| {
                let added = self.list.last().map(|a| a.id.as_str()).unwrap_or_default();
                format!("Added `{added}`.\n{}", self.describe())
            }),
            ("account-default", 1) => known(arg(0)).map(|()| {
                arg(0).clone_into(&mut self.default);
                self.describe()
            }),
            ("account-remove", 1) => known(arg(0)).map(|()| {
                self.remove(arg(0));
                self.describe()
            }),
            ("account-rename", 2) if !arg(1).trim().is_empty() => known(arg(0)).map(|()| {
                self.rename(arg(0), arg(1));
                self.describe()
            }),
            ("account-env", 1..) => known(arg(0)).and_then(|()| {
                let words = &args[1..];
                if words.is_empty() {
                    let env = self.resolve(Some(arg(0))).map(|a| &a.env);
                    let lines = env.into_iter().flatten().map(|(k, v)| format!("{k}={v}"));
                    let lines = lines.collect::<Vec<_>>().join("\n");
                    return Ok(if lines.is_empty() { "No variables.".into() } else { lines });
                }
                let env = if words == ["--clear"] { Vec::new() } else { parse_env(words)? };
                self.set_env(arg(0), env);
                Ok(self.describe())
            }),
            ("account-add", _) => Err("account-add <name> <folder>".into()),
            ("account-default", _) => Err("account-default <id>".into()),
            ("account-remove", _) => Err("account-remove <id>".into()),
            ("account-rename", _) => Err("account-rename <id> <name>".into()),
            ("account-env", _) => Err("account-env <id> [KEY=VALUE…] [--clear]".into()),
            _ => Err(format!("There's no method `{method}`.")),
        }
    }

    /// One line per account: id, name, folder, and which is the default.
    fn describe(&self) -> String {
        if self.list.is_empty() {
            return "No accounts: Claude Code runs without CLAUDE_CONFIG_DIR.".into();
        }
        let lines = self.list.iter().map(|a| {
            let default = if a.id == self.default { "  (default)" } else { "" };
            let env = if a.env.is_empty() {
                String::new()
            } else {
                format!("  env: {}", a.env.keys().cloned().collect::<Vec<_>>().join(" "))
            };
            let dir = if a.dir.is_empty() { "(default folder)" } else { a.dir.as_str() };
            format!("{}  {}  {}{default}{env}", a.id, a.name, dir)
        });
        lines.collect::<Vec<_>>().join("\n")
    }
}

/// `KEY=VALUE` arguments, one variable each (a value may have spaces).
fn parse_env(words: &[String]) -> Result<Vec<(String, String)>, String> {
    words
        .iter()
        .map(|word| match word.split_once('=') {
            Some((key, value)) if !key.is_empty() && !word.contains('\0') => {
                Ok((key.to_owned(), value.to_owned()))
            }
            _ => Err(format!("`{word}` isn't KEY=VALUE.")),
        })
        .collect()
}

/// `list` without its accounts' folders.
fn without_dirs(mut list: Value) -> Value {
    if let Value::Object(fields) = &mut list
        && let Some(Value::Array(entries)) = fields.get_mut("list")
    {
        for entry in entries {
            if let Value::Object(entry) = entry {
                entry.remove("dir");
            }
        }
    }
    list
}

/// Each account's models, as last listed ([`MODELS`]).
pub(super) fn stored_models() -> BTreeMap<String, Vec<Model>> {
    host::kv_get(MODELS)
        .and_then(|json| Persist::from_json(&Value::parse(&json)?))
        .unwrap_or_default()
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
    fn default_account_leaves_config_dir_empty_unless_chosen() {
        let fresh = Accounts::from_stored(None, None);
        assert_eq!(fresh.dir(None), "");
        assert_eq!(fresh.describe(), "main  Main  (default folder)  (default)");

        let empty_legacy = Accounts::from_stored(None, Some(""));
        assert_eq!(empty_legacy.dir(None), "");

        let custom_legacy = Accounts::from_stored(None, Some("~/.claude-work"));
        assert_eq!(custom_legacy.dir(None), "~/.claude-work");

        // An account explicitly saved on ~/.claude keeps its folder.
        let explicit =
            r#"{"default":"main","list":[{"id":"main","name":"Main","dir":"~/.claude"}]}"#;
        let saved = Accounts::from_stored(Some(explicit), Some(""));
        assert_eq!(saved.dir(None), "~/.claude");
    }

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

    /// Variables are kept per account and published with it; a record
    /// stored before they existed has none.
    #[test]
    fn each_account_keeps_its_own_variables() {
        let old = r#"{"default":"main","list":[{"id":"main","name":"Main","dir":"~/.claude"}]}"#;
        assert!(Accounts::parse(Some(old)).unwrap().list[0].env.is_empty());
        let mut accounts = Accounts::first("~/.claude".into());
        accounts.add("Work", "~/.claude-work").unwrap();
        assert!(accounts.list.iter().all(|a| a.env.is_empty()));
        let env = vec![("B".to_owned(), "2".to_owned()), ("A".to_owned(), "1".to_owned())];
        accounts.set_env("work", env);
        accounts.set_env("gone", vec![("C".into(), "3".into())]);
        let again = Accounts::parse(Some(&accounts.to_json().to_string())).unwrap();
        assert_eq!(again, accounts);
        let work = &again.list[1].env;
        assert_eq!(
            work.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
            ["A=1", "B=2"]
        );
        assert!(again.list[0].env.is_empty());
        let published = accounts.with_models(&BTreeMap::new());
        let list = published.get("list").and_then(Value::as_array).unwrap();
        assert_eq!(list[1].get("env").and_then(|e| e.get("A")).and_then(Value::as_str), Some("1"));
        accounts.set_env("work", Vec::new());
        assert!(accounts.list[1].env.is_empty());
    }

    #[test]
    fn each_account_is_published_with_its_own_models() {
        let model = |value: &str| Model { value: value.into(), ..Model::default() };
        let mut accounts = Accounts::first("~/.claude".into());
        accounts.add("Local", "~/.claude-local").unwrap();
        accounts.add("Fresh", "~/.claude-fresh").unwrap();
        let catalogs = BTreeMap::from([
            ("main".to_owned(), vec![model("opus"), model("sonnet")]),
            ("local".to_owned(), vec![model("opus"), model("qwen3-coder:30b")]),
        ]);
        let json = accounts.with_models(&catalogs);
        let ids = |i: usize| -> Vec<String> {
            let list = json.get("list").and_then(Value::as_array).unwrap();
            let models = list[i].get("models").and_then(Value::as_array).unwrap();
            models.iter().filter_map(Value::as_str).map(str::to_owned).collect()
        };
        assert_eq!(ids(0), ["opus", "sonnet"]);
        // A model that isn't Anthropic's is kept as the folder lists it.
        assert_eq!(ids(1), ["opus", "qwen3-coder:30b"]);
        assert!(ids(2).is_empty(), "not asked yet");
        // Still the stored shape for readers that don't know `models`.
        assert_eq!(Accounts::from_json(&json).unwrap(), accounts);
        // The shared channel gets it without the folders, as every
        // provider's reader parses it.
        let shared = without_dirs(json).to_string();
        assert!(!shared.contains("claude-local"), "{shared}");
        let read = accounts::Accounts::parse("hal.claude", &shared).unwrap();
        assert_eq!(read.default, "main");
        assert_eq!(read.list[1].models, ["opus", "qwen3-coder:30b"]);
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

    #[test]
    fn the_cli_adds_lists_and_moves_accounts() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let mut accounts = Accounts::first("~/.claude".into());
        let mut run = |m: &str, a: &[&str]| accounts.cli(m, &args(a));
        assert_eq!(run("accounts", &[]).unwrap(), "main  Main  ~/.claude  (default)");
        let added = run("account-add", &["Work", "/Users/me/.claude-work"]).unwrap();
        assert!(added.starts_with("Added `work`."), "{added}");
        assert!(run("account-add", &["Work"]).is_err());
        assert!(run("account-add", &["Bad", "relative"]).is_err());
        assert!(run("account-default", &["gone"]).is_err());
        run("account-default", &["work"]).unwrap();
        run("account-rename", &["work", "Job"]).unwrap();
        assert!(run("account-rename", &["work", " "]).is_err());
        let left = run("account-remove", &["main"]).unwrap();
        assert_eq!(left, "work  Job  /Users/me/.claude-work  (default)");
        assert_eq!(run("account-remove", &[]).unwrap_err(), "account-remove <id>");
        // Variables: shown, replaced (a value may have spaces), cleared.
        assert_eq!(run("account-env", &["work"]).unwrap(), "No variables.");
        let set = run("account-env", &["work", "B=two words", "A=1"]).unwrap();
        assert!(set.ends_with("(default)  env: A B"), "{set}");
        assert_eq!(run("account-env", &["work"]).unwrap(), "A=1\nB=two words");
        assert!(run("account-env", &["work", "oops"]).is_err());
        assert!(run("account-env", &["work", "=1"]).is_err());
        assert!(run("account-env", &["gone", "A=1"]).is_err());
        assert!(run("account-env", &[]).is_err());
        run("account-env", &["work", "--clear"]).unwrap();
        assert_eq!(run("account-env", &["work"]).unwrap(), "No variables.");
        assert!(run("account-nope", &[]).is_err());
    }
}
