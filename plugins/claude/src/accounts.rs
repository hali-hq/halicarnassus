//! Claude Code's accounts (docs/design/provider-accounts.md §1, §7): each
//! one a config folder, in this plugin's own kv storage.
//!
//! - **The list** is kv `accounts` ([`Accounts`], its challenge left out),
//!   with the removed ids, whose ids are never used again. The first load
//!   turns today's `config-dir` setting into `main`, the default. kv
//!   `config-dir` stays equal to `main`'s folder, so an older build rolled
//!   back to still runs in it.
//! - **The handshake.** The list goes to the host in the private
//!   `agent-provide` JSON, with a challenge made fresh on each load. The host
//!   acks a revision with it (`provider.accounts-ack`) once the store's
//!   downgrade guard is durable. Only accounts in an acked revision start
//!   anything; until an ack, nothing but `main` runs, and only for a host
//!   that names no account.
//! - **`accounts_used`** (kv) is set when a second account is first added
//!   and never cleared. With it, a host that names no account (one older
//!   than accounts) gets no session: it can't say which account a thread is
//!   bound to.
//! - **Changes** (add, rename, make default) take a [`UserEvent`]: only
//!   the host's own call of [`hal_sdk::agent::ACCOUNTS_CHANGE`], which it makes for the
//!   user's own click or key in Settings, in this window, and which no
//!   plugin, thread, `hal` input or paired computer can make. Removing an
//!   account is stage 2's.
//! - **The channel** [`ACCOUNTS_CHANNEL`] shows names and badges, never a
//!   folder.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

use super::*;
use hal_sdk::agent::{
    ACCOUNTS_API, ACCOUNTS_CHANNEL, Account, AccountEntry, Accounts, AccountsView, RemovedAccount,
};

/// kv: the list ([`Accounts`], without the challenge).
const KV: &str = "accounts";
/// kv: `1` once a second account has existed. Never cleared.
const USED: &str = "accounts_used";
/// kv: `1` while the storage was lost and the host hasn't taken a list
/// rebuilt since: a file written meanwhile (the lost one moved aside)
/// reads as lost too, rather than as a first load.
const LOST: &str = "accounts_lost";
/// kv: the folder setting from before accounts, kept equal to `main`'s.
const CONFIG_DIR: &str = "config-dir";
/// Every provider's first account: the folder it used before accounts.
pub(super) const MAIN: &str = "main";

/// The variables that sign the CLI in from the environment, overriding the
/// folder's own login. Removed for an account without `env_auth`.
pub(super) const AUTH_VARS: [&str; 4] =
    ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL", "CLAUDE_CODE_OAUTH_TOKEN"];

/// Why nothing runs while the list of accounts that were used can't be read.
const UNUSABLE: &str = "Claude Code's account list can't be read, so whose login its folder is \
                        isn't known: nothing runs until it can be read again.";
/// Why work waits for the host's ack. A host that never acks is older than
/// accounts; built-ins ship with their host, so only a mismatched install
/// stays here.
const NOT_ACKED: &str = "The app hasn't taken in Claude Code's accounts yet. If this doesn't \
                         pass, update Halicarnassus.";
/// What a host older than accounts gets once accounts were used.
const OLDER_HOST: &str = "This Halicarnassus is older than your Claude Code accounts setup: \
                          update it to start Claude Code threads.";

/// How one process is launched: its config folder (as [`Account::dir`]
/// has it) and whether the environment's auth variables reach it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Launch {
    pub dir: String,
    pub env_auth: bool,
}

/// Proof that a change to the list comes from the user: the host's own
/// call of [`hal_sdk::agent::ACCOUNTS_CHANGE`] (no plugin, no thread), which the host
/// reserves and makes only for the user's local click or key in Settings.
/// A plugin's own UI event can't vouch for that: it can't tell `hal` input,
/// a call made for another plugin or a paired computer's view from the
/// user.
pub(super) struct UserEvent(());

impl UserEvent {
    /// The call being handled is the host's own (`caller` names no plugin
    /// and no thread).
    pub(super) fn from_host(caller: &Caller) -> Result<Self, String> {
        if caller.plugin.is_some() || caller.thread.is_some() {
            return Err("Only you can change Claude Code's accounts, in Settings.".into());
        }
        Ok(Self(()))
    }

    #[cfg(test)]
    pub(super) fn for_test() -> Self {
        Self(())
    }
}

/// The list, this load's challenge and what the host acked.
#[derive(Debug, Default)]
pub(super) struct Registry {
    saved: Accounts,
    challenge: String,
    /// The revision the host acked in this load.
    acked: Option<u64>,
    /// The accounts in that revision: only these start anything.
    enabled: Vec<String>,
    /// The accounts the host holds in that revision: their folder is
    /// another account's (it checks with links resolved). Nothing runs on
    /// them, work for no thread included.
    held: Vec<String>,
    /// Changed since [`Self::store`] last wrote it.
    dirty: bool,
    /// The stored list couldn't be read: it's never written over (its ids
    /// must never come back as new accounts), nothing about it changes,
    /// and only `main`, from `config-dir`, runs.
    unreadable: bool,
    /// The host couldn't read this storage at all
    /// ([`hal_sdk::KV_UNREADABLE`]): the handshake says so, and the host
    /// takes the rebuilt list only where main's folder is the one it knew.
    lost: bool,
}

impl Registry {
    /// Read the list, migrating `config-dir` to `main` the first time, with
    /// a fresh challenge.
    pub(super) fn load() -> Self {
        let config_dir = host::kv_get(CONFIG_DIR).unwrap_or_default();
        let used = host::kv_get(USED).as_deref() == Some("1");
        // This load's, or one's since whose list the host hasn't taken.
        let lost = host::kv_get(hal_sdk::KV_UNREADABLE).is_some()
            || host::kv_get(LOST).as_deref() == Some("1");
        let mut registry = Self::from_kv(host::kv_get(KV).as_deref(), used, lost, &config_dir);
        if registry.unreadable {
            host::log("[claude] the stored accounts can't be read: left as they are");
        }
        // An older build (or the legacy folder setting) moved the folder
        // meanwhile: while there's only ever been `main`, it's main's.
        registry.adopt_config_dir(&config_dir);
        registry.store();
        registry
    }

    /// What the storage holds: the list (`stored`), whether
    /// `accounts_used` is set, and whether the host couldn't read the
    /// storage at all (`lost`: [`hal_sdk::KV_UNREADABLE`]).
    /// - A used mark without its list: the list can't be read, and accounts
    ///   were used, so nothing runs ([`Self::unusable`]).
    /// - Lost storage: main only, as a first load, but nothing is written
    ///   over what may still be read at the next load. Whether accounts were
    ///   used is the host's to say: it keeps that apart from this storage,
    ///   and refuses this list then, and nothing runs without its ack.
    fn from_kv(stored: Option<&str>, used: bool, lost: bool, config_dir: &str) -> Self {
        let stored = match stored {
            None if used || lost => Some(""),
            stored => stored,
        };
        let mut registry = Self::from_stored(stored, config_dir);
        registry.saved.used |= used;
        registry.lost = lost;
        registry
    }

    /// The list as stored (`None`: never), with a fresh challenge. The
    /// first load writes the migrated one. One that can't be read isn't
    /// written over ([`Self::unreadable`]).
    fn from_stored(stored: Option<&str>, config_dir: &str) -> Self {
        let parsed = stored.map(|json| {
            Value::parse(json)
                .and_then(|v| Accounts::from_json(&v))
                // `main` listed, or removed (another account replaced it).
                .filter(|a| {
                    a.list.iter().any(|x| x.id == MAIN) || a.removed.iter().any(|r| r.id == MAIN)
                })
                .filter(|a| a.list.iter().any(|x| x.id == a.default))
        });
        let (saved, dirty, unreadable) = match parsed {
            None => (migrate(config_dir), true, false),
            Some(Some(saved)) => (saved, false, false),
            Some(None) => (migrate(config_dir), false, true),
        };
        Self { saved, challenge: challenge(), dirty, unreadable, ..Self::default() }
    }

    /// While only `main` has ever existed, the legacy folder setting
    /// (`config-dir`, which Settings' folder picker writes) is main's
    /// folder: adopt a change to it as a new revision. Whether it did.
    pub(super) fn adopt_config_dir(&mut self, config_dir: &str) -> bool {
        if self.used() || self.unreadable {
            return false;
        }
        let Some(main) = self.saved.list.iter_mut().find(|a| a.id == MAIN) else { return false };
        if main.dir == config_dir {
            return false;
        }
        config_dir.clone_into(&mut main.dir);
        self.changed();
        true
    }

    /// [`Self::adopt_config_dir`] with what kv `config-dir` says now, then
    /// written.
    pub(super) fn config_changed(&mut self) {
        if self.adopt_config_dir(&host::kv_get(CONFIG_DIR).unwrap_or_default()) {
            self.store();
        }
    }

    /// Write what changed: the list, `accounts_used` and `config-dir`.
    /// Nothing while the list can't be read: what's stored stays as it is,
    /// but for the [`LOST`] mark of lost storage.
    pub(super) fn store(&mut self) {
        let marked = host::kv_get(LOST).as_deref() == Some("1");
        if self.lost != marked {
            host::kv_set(LOST, self.lost.then_some("1"));
        }
        if self.unreadable {
            return;
        }
        if self.dirty {
            save(&self.saved);
            self.dirty = false;
        }
        if self.saved.used && host::kv_get(USED).as_deref() != Some("1") {
            host::kv_set(USED, Some("1"));
        }
        // Main's folder, for an older build rolled back to: none to keep
        // once main was removed.
        let main = self.saved.list.iter().find(|a| a.id == MAIN).map(|a| a.dir.clone());
        if let Some(main) = main
            && host::kv_get(CONFIG_DIR).as_deref() != Some(main.as_str())
        {
            host::kv_set(CONFIG_DIR, Some(&main));
        }
    }

    /// The handshake for `agent-provide`: the list, or, when accounts were
    /// used and the list can't be read, that it's unusable (no list: the
    /// host holds every start, and keeps the last list it took in).
    pub(super) fn handshake(&self) -> Accounts {
        if self.unusable() {
            return Accounts {
                api: self.saved.api,
                challenge: self.challenge.clone(),
                used: true,
                unusable: true,
                ..Accounts::default()
            };
        }
        Accounts { challenge: self.challenge.clone(), lost: self.lost, ..self.saved.clone() }
    }

    /// Accounts were used, and the list can't be read: whose login any
    /// folder is isn't known, so nothing runs.
    fn unusable(&self) -> bool {
        self.unreadable && self.used()
    }

    /// Whether more than one account has ever existed.
    pub(super) fn used(&self) -> bool {
        self.saved.used
    }

    /// The host's ack, `[challenge, revision]` and, from a host that checks
    /// folders, the held accounts (comma-separated): only the host's own
    /// call (no plugin, no thread), with this load's challenge, for the
    /// revision published now.
    pub(super) fn ack(&mut self, args: &[String], caller: &Caller) -> Result<(), String> {
        if caller.plugin.is_some() || caller.thread.is_some() {
            return Err("Only the app confirms accounts.".into());
        }
        if self.unusable() {
            return Err(UNUSABLE.into());
        }
        let (challenge, revision, held) = match args {
            [challenge, revision] => (challenge, revision, ""),
            [challenge, revision, held] => (challenge, revision, held.as_str()),
            _ => return Err("Expected a challenge and a revision.".into()),
        };
        if self.challenge.is_empty() || !same(challenge, &self.challenge) {
            return Err("That isn't this load's challenge.".into());
        }
        let revision: u64 =
            revision.parse().map_err(|err| format!("The revision isn't a number: {err}"))?;
        if revision != self.saved.revision {
            return Err(format!(
                "Revision {revision} isn't the current one ({}).",
                self.saved.revision
            ));
        }
        self.acked = Some(revision);
        if self.lost {
            // The host took the list rebuilt from lost storage (main's
            // folder is the one it knew, or it knew none): it's the list
            // now, written at the next `store`.
            self.lost = false;
            self.unreadable = false;
            self.dirty = true;
        }
        self.held = held.split(',').filter(|id| !id.is_empty()).map(str::to_owned).collect();
        self.enabled = self
            .saved
            .list
            .iter()
            .map(|a| a.id.clone())
            .filter(|id| !self.held.contains(id))
            .collect();
        Ok(())
    }

    /// Whether the host has taken the list in, in this load.
    pub(super) fn acked(&self) -> bool {
        self.acked.is_some()
    }

    /// How a session for a thread bound to `account` starts, the host
    /// having admitted it at `revision` (the one it acked in this load).
    /// `None`: the host names no account, as one older than accounts does.
    pub(super) fn session(
        &self,
        account: Option<&str>,
        revision: Option<u64>,
    ) -> Result<Launch, String> {
        if self.unusable() {
            return Err(UNUSABLE.into());
        }
        match account {
            None if self.used() => Err(OLDER_HOST.into()),
            None => self.background(),
            Some(id) => self.admitted(id, revision),
        }
    }

    /// How a helper (a title, a summary) for a thread on `account` runs:
    /// as its session would, `main` when no account is named.
    pub(super) fn helper(
        &self,
        account: Option<&str>,
        revision: Option<u64>,
    ) -> Result<Launch, String> {
        if self.unusable() {
            return Err(UNUSABLE.into());
        }
        match account {
            None => self.background(),
            Some(id) => self.admitted(id, revision),
        }
    }

    /// How work for no thread runs (model probes, usage, the limit reset):
    /// on `main`, or the default once `main` was removed. Only once the
    /// host acked this load's list, even one with only `main` ever (the
    /// host refuses one from storage that was reset), and only on an
    /// account it doesn't hold (its folder is another's). Never while the
    /// list of a provider that had accounts can't be read: whose login the
    /// folder is isn't known then.
    pub(super) fn background(&self) -> Result<Launch, String> {
        let main = self.saved.list.iter().any(|a| a.id == MAIN);
        let id = if main { MAIN } else { self.saved.default.as_str() };
        if self.unusable() {
            return Err(UNUSABLE.into());
        }
        // Even a list that says accounts were never used: the host may know
        // better (this storage was reset) and refuse it, and only its ack
        // says it didn't. It acks a first list at once.
        if self.acked.is_none() {
            return Err(NOT_ACKED.into());
        }
        if self.held.iter().any(|h| h == id) {
            let name = self.saved.list.iter().find(|a| a.id == id).map_or(id, |a| &a.name);
            return Err(format!(
                "The {name} account's folder is another account's: choose another folder for \
                 one of them in Settings."
            ));
        }
        Ok(self.launch_of(id))
    }

    /// [`Self::enabled_account`], for a request the host admitted at
    /// `revision`: the revision acked in this load, nothing older or newer.
    fn admitted(&self, id: &str, revision: Option<u64>) -> Result<Launch, String> {
        let launch = self.enabled_account(id)?;
        if revision.is_none() || revision != self.acked {
            return Err(format!(
                "The app's account list (revision {}) isn't the one confirmed here: try again \
                 in a moment.",
                revision.map_or_else(|| "none".to_owned(), |r| r.to_string())
            ));
        }
        Ok(launch)
    }

    fn enabled_account(&self, id: &str) -> Result<Launch, String> {
        if let Some(removed) = self.saved.removed.iter().find(|r| r.id == id) {
            return Err(format!("The Claude Code account {} was removed.", removed.name));
        }
        let Some(account) = self.saved.list.iter().find(|a| a.id == id) else {
            return Err(format!("Claude Code has no account “{id}”."));
        };
        if self.held.iter().any(|h| h == id) {
            return Err(format!(
                "The {} account's folder is another account's: choose another folder for one \
                 of them in Settings.",
                account.name
            ));
        }
        if !self.enabled.iter().any(|e| e == id) {
            return Err(format!(
                "The app hasn't taken in the {} account yet: try again in a moment.",
                account.name
            ));
        }
        Ok(Launch { dir: account.dir.clone(), env_auth: account.env_auth })
    }

    fn launch_of(&self, id: &str) -> Launch {
        self.saved.list.iter().find(|a| a.id == id).map_or(
            Launch { dir: String::new(), env_auth: true },
            |a| Launch { dir: a.dir.clone(), env_auth: a.env_auth },
        )
    }

    /// Add an account for the existing folder `dir` (absolute), named
    /// `name`. Its id comes from the name and is never one used before.
    /// It starts nothing until the host acks the new revision.
    pub(super) fn add(&mut self, _: &UserEvent, name: &str, dir: &str) -> Result<String, String> {
        self.manageable()?;
        let name = self.free_name(name, None)?;
        let dir = dir.trim();
        if !dir.starts_with('/') || dir.split('/').any(|part| part == "..") {
            return Err("Choose the account's folder by its full path.".into());
        }
        if dir.chars().any(char::is_control) {
            return Err("That folder's name can't be used.".into());
        }
        if self.saved.list.iter().any(|a| a.dir.trim_end_matches('/') == dir.trim_end_matches('/'))
        {
            return Err("Another account already uses that folder.".into());
        }
        let id = self.new_id(&name);
        self.saved.list.push(Account {
            id: id.clone(),
            initials: initials(&name),
            name,
            dir: dir.to_owned(),
            env_auth: false,
        });
        self.saved.used = true;
        self.changed();
        Ok(id)
    }

    /// Rename account `id`.
    pub(super) fn rename(&mut self, _: &UserEvent, id: &str, name: &str) -> Result<(), String> {
        self.manageable()?;
        let name = self.free_name(name, Some(id))?;
        let account = self.saved.list.iter_mut().find(|a| a.id == id).ok_or("No such account.")?;
        account.initials = initials(&name);
        account.name = name;
        self.changed();
        Ok(())
    }

    /// Make account `id` the default.
    pub(super) fn make_default(&mut self, _: &UserEvent, id: &str) -> Result<(), String> {
        self.manageable()?;
        if !self.saved.list.iter().any(|a| a.id == id) {
            return Err("No such account.".into());
        }
        if self.saved.default != id {
            id.clone_into(&mut self.saved.default);
            self.changed();
        }
        Ok(())
    }

    /// [`hal_sdk::agent::ACCOUNTS_CHANGE`]'s `args`: `["add", name, folder]`, `["rename",
    /// id, name]` or `["default", id]`. What it answers: the new account's
    /// id for `add`, else nothing. Written at once; the caller publishes.
    pub(super) fn change(&mut self, event: &UserEvent, args: &[String]) -> Result<String, String> {
        let answer = match args {
            [op, name, dir] if op == "add" => self.add(event, name, dir)?,
            [op, id, name] if op == "rename" => {
                self.rename(event, id, name).map(|()| String::new())?
            }
            [op, id] if op == "default" => self.make_default(event, id).map(|()| String::new())?,
            _ => return Err("Expected add, rename or default.".into()),
        };
        self.store();
        Ok(answer)
    }

    /// The list can change only once the host has taken it in: a host that
    /// never acks (one older than accounts) gets no account management.
    fn manageable(&self) -> Result<(), String> {
        if self.unreadable {
            Err("Claude Code's stored accounts can't be read, so they can't change here.".into())
        } else if self.acked() {
            Ok(())
        } else {
            Err("This Halicarnassus can't manage Claude Code accounts yet.".into())
        }
    }

    /// `name`, trimmed, if no other account has it (case aside).
    fn free_name(&self, name: &str, except: Option<&str>) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 40 || name.chars().any(char::is_control) {
            return Err("Give the account a name (up to 40 characters).".into());
        }
        let taken = self
            .saved
            .list
            .iter()
            .any(|a| Some(a.id.as_str()) != except && a.name.eq_ignore_ascii_case(name));
        if taken {
            return Err(format!("There's already an account named {name}."));
        }
        Ok(name.to_owned())
    }

    /// An id from `name` that no account, current or removed, ever had.
    fn new_id(&self, name: &str) -> String {
        let base = slug(name);
        let used = |id: &str| {
            self.saved.list.iter().any(|a| a.id == id)
                || self.saved.removed.iter().any(|r| r.id == id)
        };
        if !used(&base) {
            return base;
        }
        (2_u32..)
            .map(|n| {
                let suffix = format!("-{n}");
                let keep = 32 - suffix.len();
                // The slug is ASCII: any byte is a boundary.
                let stem = base.get(..keep).unwrap_or(&base);
                format!("{}{suffix}", stem.trim_end_matches('-'))
            })
            .find(|id| !used(id))
            .unwrap_or_default()
    }

    /// The list changed: a new revision, for [`Self::store`] to write.
    /// Nothing it adds starts until the host acks it.
    fn changed(&mut self) {
        if self.unreadable {
            return;
        }
        self.saved.revision += 1;
        self.dirty = true;
    }

    /// What [`ACCOUNTS_CHANNEL`] shows: names and badges, no folders.
    pub(super) fn view(&self) -> AccountsView {
        AccountsView {
            provider: ID.to_owned(),
            // An unusable list shows nothing: its one entry is made up.
            accounts: self
                .saved
                .list
                .iter()
                .filter(|_| !self.unusable())
                .map(|a| AccountEntry {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    initials: a.initials.clone(),
                    default: a.id == self.saved.default,
                    state: if self.enabled.contains(&a.id) { "ready" } else { "unconfirmed" }
                        .to_owned(),
                })
                .collect(),
        }
    }

    /// Publish [`Self::view`] (not from `render`).
    pub(super) fn publish_view(&self) {
        if let Err(err) =
            channels::publish(ACCOUNTS_CHANNEL, ID, &self.view().to_json().to_string())
        {
            host::log(&format!("[claude] accounts channel: {err}"));
        }
    }

    #[cfg(test)]
    pub(super) fn for_test(saved: Accounts) -> Self {
        Self { saved, challenge: "0123456789abcdef0123456789abcdef".into(), ..Self::default() }
    }
}

/// The first list: today's folder setting as `main`, the default.
fn migrate(config_dir: &str) -> Accounts {
    Accounts {
        api: ACCOUNTS_API,
        revision: 1,
        default: MAIN.to_owned(),
        challenge: String::new(),
        used: false,
        list: vec![Account {
            id: MAIN.to_owned(),
            name: "Main".to_owned(),
            initials: "M".to_owned(),
            dir: config_dir.to_owned(),
            env_auth: true,
        }],
        removed: Vec::<RemovedAccount>::new(),
        unusable: false,
        lost: false,
    }
}

fn save(accounts: &Accounts) {
    let saved = Accounts { challenge: String::new(), ..accounts.clone() };
    host::kv_set(KV, Some(&saved.to_json().to_string()));
}

/// A fresh challenge: 32 hex digits from the host's random seed.
fn challenge() -> String {
    let state = RandomState::new();
    format!("{:016x}{:016x}", state.hash_one(1_u8), state.hash_one(2_u8))
}

/// Equal, without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0_u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// An id from a name: `[a-z0-9][a-z0-9-]{0,31}`.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 28 {
            break;
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() { "account".to_owned() } else { out.to_owned() }
}

/// Up to two initials, from the name's first words.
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

    fn registry() -> Registry {
        Registry::for_test(migrate(""))
    }

    fn host() -> Caller {
        Caller { plugin: None, thread: None, cwd: String::new() }
    }

    fn acked(mut r: Registry) -> Registry {
        let args = [r.challenge.clone(), r.saved.revision.to_string()];
        r.ack(&args, &host()).unwrap();
        r
    }

    #[test]
    fn the_first_list_is_main_in_todays_folder() {
        let list = migrate("/Users/me/.claude-old");
        assert_eq!(list.default, MAIN);
        assert_eq!(list.list.len(), 1);
        assert_eq!(list.list[0].dir, "/Users/me/.claude-old");
        assert!(list.list[0].env_auth);
        assert!(!list.used);
        // Empty: the app's environment decides, as before.
        assert_eq!(migrate("").list[0].dir, "");
    }

    #[test]
    fn only_the_hosts_ack_with_this_loads_challenge_counts() {
        let mut r = registry();
        let good = [r.challenge.clone(), "1".to_owned()];
        let plugin = Caller { plugin: Some("evil".into()), ..host() };
        assert!(r.ack(&good, &plugin).is_err(), "a plugin's call");
        let thread = Caller { thread: Some("t".into()), ..host() };
        assert!(r.ack(&good, &thread).is_err(), "a thread's call");
        assert!(r.ack(&["0".repeat(32), "1".into()], &host()).is_err(), "another load's");
        assert!(r.ack(&[r.challenge.clone(), "2".into()], &host()).is_err(), "another revision");
        assert!(!r.acked());
        r.ack(&good, &host()).unwrap();
        assert!(r.acked());
    }

    #[test]
    fn nothing_starts_on_an_account_before_its_revision_is_acked() {
        let mut r = acked(registry());
        let work = r.add(&UserEvent::for_test(), "Work", "/Users/me/.claude-work").unwrap();
        assert_eq!(work, "work");
        assert!(r.used());
        // Added after the ack: not yet.
        assert!(r.session(Some("work"), Some(1)).unwrap_err().contains("hasn't taken in"));
        assert!(r.helper(Some("work"), Some(1)).is_err());
        // Main runs at the acked revision, and the new revision's ack
        // enables Work.
        let main = Launch { dir: String::new(), env_auth: true };
        assert_eq!(r.session(Some(MAIN), Some(1)).unwrap(), main);
        let r = acked(r);
        let launch = r.session(Some("work"), Some(2)).unwrap();
        assert_eq!(launch, Launch { dir: "/Users/me/.claude-work".into(), env_auth: false });
        // Unknown ids never fall back to another account.
        assert!(r.session(Some("personal"), Some(2)).unwrap_err().contains("no account"));
    }

    /// A start or helper runs only at the revision acked in this load: an
    /// older one (admitted before a change), a newer one, or none (a host
    /// that names an account but no revision) is refused.
    #[test]
    fn a_request_runs_only_at_the_acked_revision() {
        let mut r = acked(registry());
        r.add(&UserEvent::for_test(), "Work", "/Users/me/.claude-work").unwrap();
        let r = acked(r);
        assert!(r.session(Some("work"), Some(2)).is_ok());
        for stale in [Some(1), Some(3), None] {
            assert!(r.session(Some("work"), stale).is_err(), "{stale:?}");
            assert!(r.helper(Some(MAIN), stale).is_err(), "{stale:?}");
        }
    }

    /// The accounts the host holds (their folder is another's) run
    /// nothing, and once accounts were used, work for no thread (probes,
    /// usage, the limit reset) waits for the ack and never runs on a held
    /// account.
    #[test]
    fn held_accounts_run_nothing_work_for_no_thread_included() {
        let mut r = acked(registry());
        r.add(&UserEvent::for_test(), "Work", "/Users/me/.claude-work").unwrap();
        // A new load: nothing acked yet.
        r.acked = None;
        assert!(r.background().unwrap_err().contains("update Halicarnassus"));
        let args = [r.challenge.clone(), r.saved.revision.to_string(), MAIN.to_owned()];
        r.ack(&args, &host()).unwrap();
        let revision = Some(r.saved.revision);
        assert!(r.background().unwrap_err().contains("another account's"));
        assert!(r.session(Some(MAIN), revision).unwrap_err().contains("another account's"));
        assert!(r.helper(None, None).is_err());
        assert!(r.session(Some("work"), revision).is_ok(), "only main is held");
        // Acked again with nothing held.
        let args = [r.challenge.clone(), r.saved.revision.to_string(), String::new()];
        r.ack(&args, &host()).unwrap();
        assert_eq!(r.background().unwrap().dir, "");
    }

    /// A request naming no account runs on main once the host acked the
    /// list, until accounts were used; a host that never acks (one older
    /// than accounts) runs nothing.
    #[test]
    fn a_request_naming_no_account_runs_main_until_accounts_were_used() {
        let mut r = registry();
        assert!(r.session(None, None).unwrap_err().contains("hasn't taken in"));
        assert!(r.add(&UserEvent::for_test(), "Work", "/w").is_err(), "no management unacked");
        r = acked(r);
        assert_eq!(r.session(None, None).unwrap().dir, "");
        r.add(&UserEvent::for_test(), "Work", "/Users/me/.claude-work").unwrap();
        assert_eq!(r.session(None, None).unwrap_err(), OLDER_HOST);
        // Helpers on no account still run on main.
        assert_eq!(r.helper(None, None).unwrap().dir, "");
    }

    #[test]
    fn ids_are_never_reused_and_names_stay_unique() {
        let mut r = acked(registry());
        let event = UserEvent::for_test();
        r.saved.removed.push(RemovedAccount { id: "work".into(), name: "Work".into() });
        assert_eq!(r.add(&event, "Work", "/a").unwrap(), "work-2");
        assert_eq!(r.add(&event, "Work Two", "/b").unwrap(), "work-two");
        assert!(r.add(&event, "work", "/c").is_err(), "a taken name");
        assert!(r.add(&event, "Other", "/a").is_err(), "a taken folder");
        assert!(r.add(&event, "Rel", "relative").is_err());
        assert!(r.add(&event, "Up", "/a/../b").is_err());
        assert!(r.session(Some("work"), Some(1)).unwrap_err().contains("removed"));
        r.rename(&event, "work-2", "Day job").unwrap();
        assert_eq!(r.saved.list.iter().find(|a| a.id == "work-2").unwrap().initials, "DJ");
        let before = r.saved.revision;
        r.make_default(&event, "work-2").unwrap();
        assert_eq!((r.saved.default.as_str(), r.saved.revision), ("work-2", before + 1));
        assert!(r.make_default(&event, "nope").is_err());
    }

    /// A list whose `main` was removed (another account replaced it) is
    /// read as it is, never migrated over; work for no thread runs on the
    /// default then. One that can't be read is never written over, and
    /// nothing about it changes.
    #[test]
    fn the_stored_list_is_kept_as_it_is() {
        let mut list = migrate("/Users/me/.claude");
        list.list[0].id = "work".into();
        list.list[0].dir = "/Users/me/.claude-work".into();
        list.default = "work".into();
        list.removed.push(RemovedAccount { id: MAIN.into(), name: "Main".into() });
        list.used = true;
        let json = list.to_json().to_string();
        let r = Registry::from_stored(Some(&json), "/Users/me/.claude");
        assert_eq!(r.saved, list, "not migrated over");
        assert!(!r.dirty && !r.unreadable);
        assert!(r.background().is_err(), "accounts were used: it waits for the ack");
        let r = acked(r);
        assert_eq!(r.background().unwrap().dir, "/Users/me/.claude-work");
        // Unreadable: main only, nothing written, nothing managed.
        let mut r = Registry::from_stored(Some("{not json"), "/Users/me/.claude");
        assert!(r.unreadable && !r.dirty);
        assert!(r.background().is_err(), "it waits for the ack");
        let args = [r.challenge.clone(), r.saved.revision.to_string()];
        r.ack(&args, &host()).unwrap();
        assert!(r.background().is_ok(), "accounts never used: main's folder is main's");
        r.acked = None;
        r.saved.used = true;
        // Used: unusable. It lists nothing, takes no ack, and runs nothing,
        // a session or helper naming main included.
        let shake = r.handshake();
        assert!(shake.unusable && shake.list.is_empty());
        let args = [r.challenge.clone(), r.saved.revision.to_string()];
        assert!(r.ack(&args, &host()).is_err());
        let revision = Some(r.saved.revision);
        assert!(r.background().unwrap_err().contains("can't be read"));
        assert!(r.session(Some(MAIN), revision).unwrap_err().contains("can't be read"));
        assert!(r.helper(Some(MAIN), revision).unwrap_err().contains("can't be read"));
        assert!(r.helper(None, None).is_err());
        assert!(!r.dirty, "the stored list is never written over");
        r.saved.used = false;
        assert_eq!(r.saved.list.len(), 1);
        r = acked(r);
        assert!(r.add(&UserEvent::for_test(), "Work", "/w").is_err());
        let before = r.saved.revision;
        r.changed();
        assert_eq!(r.saved.revision, before, "never written over");
        // Never stored: migrated, and written.
        let r = Registry::from_stored(None, "/Users/me/.claude-old");
        assert!(r.dirty);
        assert_eq!(r.saved.list[0].dir, "/Users/me/.claude-old");
    }

    /// Storage reset to nothing (a fresh-looking list) while the host knew
    /// of Work: the host refuses that list (`agent::accounts`), so it's
    /// never acked, and nothing runs on main's folder meanwhile: no probe,
    /// no usage, no helper or session naming no account.
    #[test]
    fn a_reset_list_runs_nothing_until_the_host_acks_it() {
        let r = Registry::from_kv(None, false, false, "");
        assert!(!r.handshake().unusable, "it looks like a first load");
        assert!(r.background().unwrap_err().contains("update Halicarnassus"));
        assert!(r.helper(None, None).is_err());
        assert!(r.session(None, None).is_err());
        assert!(r.session(Some(MAIN), Some(r.saved.revision)).is_err());
        assert!(r.helper(Some(MAIN), Some(r.saved.revision)).is_err());
    }

    /// A used mark without its list, or one that can't be read, holds
    /// everything, main included, and nothing is written.
    #[test]
    fn a_used_mark_without_a_readable_list_holds() {
        for stored in [None, Some("{x")] {
            let r = Registry::from_kv(stored, true, false, "/Users/me/.claude");
            assert!(r.unreadable && r.used() && !r.dirty, "{stored:?}");
            assert!(r.handshake().unusable);
            assert!(r.session(Some(MAIN), Some(r.saved.revision)).is_err());
            assert!(r.helper(Some(MAIN), Some(r.saved.revision)).is_err());
            assert!(r.background().is_err());
        }
    }

    /// Storage the host couldn't read, with no evidence of accounts here,
    /// is a first load (the host refuses it if it knows better): main runs
    /// once acked, and nothing is written over the storage, so a read that
    /// failed once reads back whole at the next load.
    #[test]
    fn lost_storage_is_a_first_load_that_writes_nothing() {
        let mut r = Registry::from_kv(None, false, true, "");
        assert!(r.unreadable && !r.used() && !r.dirty);
        let shake = r.handshake();
        assert!(!shake.unusable && !shake.used && shake.lost, "it says its storage was lost");
        assert_eq!(shake.list.len(), 1);
        assert!(r.background().is_err(), "until the host acks it");
        assert!(!r.adopt_config_dir("/Users/me/.claude-other"), "nothing changes unacked");
        assert!(!r.dirty);
        // The host took it (main's folder is the one it knew): it's the
        // list now, written at the next store, and no longer lost.
        r = acked(r);
        assert!(!r.lost && !r.unreadable && r.dirty);
        assert!(!r.handshake().lost);
        assert_eq!(r.background().unwrap().dir, "");
        assert!(r.session(Some(MAIN), Some(r.saved.revision)).is_ok());
        // The next load reads it whole again.
        let mut list = migrate("/Users/me/.claude");
        list.used = true;
        let json = list.to_json().to_string();
        let r = Registry::from_kv(Some(&json), true, false, "/Users/me/.claude");
        assert!(!r.unreadable && r.used());
    }

    /// Settings' legacy folder picker moves `main` while it's the only
    /// account there's been, as a new revision; once a second existed,
    /// never.
    #[test]
    fn the_legacy_folder_setting_moves_main_until_accounts_are_used() {
        let mut r = acked(registry());
        assert!(r.adopt_config_dir("/Users/me/.claude-other"));
        assert_eq!(r.saved.revision, 2);
        assert_eq!(r.launch_of(MAIN).dir, "/Users/me/.claude-other");
        assert!(!r.adopt_config_dir("/Users/me/.claude-other"), "no change");
        let mut r = acked(r);
        r.add(&UserEvent::for_test(), "Work", "/Users/me/.claude-work").unwrap();
        assert!(!r.adopt_config_dir("/Users/me/.claude-third"));
        assert_eq!(r.launch_of(MAIN).dir, "/Users/me/.claude-other");
    }

    #[test]
    fn the_channel_names_no_folders() {
        let mut r = acked(registry());
        r.add(&UserEvent::for_test(), "Work", "/Users/me/.claude-work").unwrap();
        let json = r.view().to_json().to_string();
        assert!(!json.contains(".claude-work"), "{json}");
        let view = r.view();
        assert_eq!(view.accounts[0].state, "ready");
        assert_eq!(view.accounts[1].state, "unconfirmed");
        assert!(view.accounts[0].default);
    }

    /// Changes come only through the host's own call: a plugin's or a
    /// thread's is refused before anything changes.
    #[test]
    fn only_the_hosts_call_changes_the_list() {
        let plugin = Caller { plugin: Some("evil".into()), ..host() };
        let thread = Caller { thread: Some("t".into()), ..host() };
        assert!(UserEvent::from_host(&plugin).is_err());
        assert!(UserEvent::from_host(&thread).is_err());
        assert!(UserEvent::from_host(&host()).is_ok());
    }

    #[test]
    fn slugs_and_initials() {
        assert_eq!(slug("Work"), "work");
        assert_eq!(slug("  Day job! "), "day-job");
        assert_eq!(slug("Ünïcode"), "n-code");
        assert_eq!(slug("!!!"), "account");
        assert_eq!(initials("ada lovelace"), "AL");
        assert_eq!(initials(""), "?");
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab"));
    }
}
