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
#[expect(
    clippy::struct_excessive_bools,
    reason = "dirty, unreadable, lost and staged_kept are independent: any mix can hold"
)]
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
    /// A list handed over whole ([`Self::replace`]), waiting to be on disk
    /// before it's taken: until then the list as it was goes on.
    staged: Option<Staged>,
    /// A list staged in an earlier load is in storage ([`STAGED`]) and no
    /// commit of this load has taken it: it may be on disk while the list
    /// beside it is older (a crash before that was written), so neither is
    /// published ([`Self::unusable`]) until one is.
    staged_kept: bool,
}

/// What [`Registry::restage`] found of a list staged in an earlier load.
#[derive(Debug, PartialEq, Eq)]
enum Restage {
    /// None was waiting.
    Nothing,
    /// Waited on again: its commit's action, to commit again.
    Commit(String),
    /// One is there and can't be read: held, and the save it belonged to
    /// is over, unkept.
    Unreadable,
}

/// A list handed over whole, waiting on its storage commit. It's kept in
/// storage of its own ([`STAGED`]), never in the list's: storage carried
/// over to a reloaded instance, or one the app couldn't write, may hold it
/// without it being on disk, so only a commit answered in this load takes
/// it ([`Registry::load`] commits it again).
#[derive(Debug)]
struct Staged {
    accounts: Accounts,
    /// Its commit's action ([`REPLACED`]).
    token: String,
    /// Handed over in this load (a change the user just made here), not
    /// one waited on again from an earlier load: Settings shows it saving.
    here: bool,
}

/// Where a list handed over whole waits for its commit ([`Staged`]).
const STAGED: &str = "accounts-staged";

/// The storage commit's action a list handed over whole waits on
/// (`accounts-replaced:<revision>`).
pub(super) const REPLACED: &str = "accounts-replaced:";

/// Why a session on an account removed since takes no more turns.
pub(super) const NOT_LIVE: &str = "This thread's Claude Code account was removed, or can't be \
     used now: choose where it goes on.";

/// A stored list (the list, or one staged), checked as a whole: the
/// decoder fills in what's missing and drops rows it can't read, so `{}`
/// would read as a list of nothing, and a damaged row as one account
/// fewer. Every field is there with its type, every row (live and
/// removed) reads whole with an id, `main` is listed or removed (another
/// account replaced it), and the default is listed. `None`: it can't be
/// read, and nothing in it is taken.
fn stored_list(json: &str) -> Option<Accounts> {
    let value = Value::parse(json)?;
    let fields = value.as_object()?;
    let field = |key: &str| fields.get(key);
    let revision = field("revision")?.as_f64()?;
    if revision < 0.0 || revision.fract() != 0.0 {
        return None;
    }
    field("default")?.as_str()?;
    let optional = |key: &str, ok: fn(&Value) -> bool| field(key).is_none_or(ok);
    if !optional("used", |v| v.as_bool().is_some())
        || !optional("api", |v| v.as_f64().is_some())
        || !optional("challenge", |v| v.as_str().is_some())
    {
        return None;
    }
    let rows = |key: &str, row: fn(&BTreeMap<String, Value>) -> bool| -> Option<()> {
        let items = match field(key) {
            Some(items) => items.as_array()?,
            None if key == "removed" => return Some(()),
            None => return None,
        };
        items.iter().all(|item| item.as_object().is_some_and(row)).then_some(())
    };
    rows("list", |row| {
        has_id(row)
            && row.get("dir").and_then(Value::as_str).is_some()
            && is_text(row, "name")
            && is_text(row, "initials")
            && row.get("env_auth").is_none_or(|v| v.as_bool().is_some())
    })?;
    rows("removed", |row| has_id(row) && is_text(row, "name"))?;
    Accounts::from_json(&value)
        .filter(ids_unique)
        .filter(|a| a.list.iter().any(|x| x.id == MAIN) || a.removed.iter().any(|r| r.id == MAIN))
        .filter(|a| a.list.iter().any(|x| x.id == a.default))
}

/// A stored row's id is there, and one an account can have.
fn has_id(row: &BTreeMap<String, Value>) -> bool {
    row.get("id").and_then(Value::as_str).is_some_and(valid_id)
}

/// `[a-z0-9][a-z0-9-]{0,31}`: what [`slug`] makes, and the host takes.
fn valid_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.first().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.len() <= 32
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Every id in `list`, live and removed, is one an account can have, and
/// none is there twice: the host refuses a list otherwise.
fn ids_unique(list: &Accounts) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    list.list
        .iter()
        .map(|a| a.id.as_str())
        .chain(list.removed.iter().map(|r| r.id.as_str()))
        .all(|id| valid_id(id) && seen.insert(id))
}

/// A stored row's `key`, if there, is text.
fn is_text(row: &BTreeMap<String, Value>, key: &str) -> bool {
    row.get(key).is_none_or(|v| v.as_str().is_some())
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
        // `config-dir` is read once, at the first load, for main's folder
        // (§4: an account's folder is fixed, and only the user moves Main,
        // in Settings): one an older build wrote since is put back below.
        // A list handed over before this load, not known to be on disk:
        // committed again, and taken only once that's answered.
        match registry.restage(host::kv_get(STAGED).as_deref()) {
            Restage::Nothing => {}
            Restage::Commit(token) => host::kv_commit(&token),
            // No commit will answer for it: a save the host waits on ends
            // here, and Settings offers the recovery instead of "Saving…".
            Restage::Unreadable => tell_unkept(),
        }
        registry.store();
        registry
    }

    /// Wait again on `stored`, a list handed over whole in an earlier load
    /// ([`STAGED`]): its commit's action, to commit again. One that can't
    /// be read may still be the list on disk, so it stays as it is and
    /// everything is held ([`Self::staged_kept`]) until Restore or Start
    /// over replaces it.
    fn restage(&mut self, stored: Option<&str>) -> Restage {
        let Some(stored) = stored else { return Restage::Nothing };
        self.staged_kept = true;
        let Some(accounts) = stored_list(stored) else { return Restage::Unreadable };
        let token = format!("{REPLACED}{}", accounts.revision);
        self.staged = Some(Staged { accounts, token: token.clone(), here: false });
        Restage::Commit(token)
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
        let parsed = stored.map(stored_list);
        let (saved, dirty, unreadable) = match parsed {
            None => (migrate(config_dir), true, false),
            Some(Some(saved)) => (saved, false, false),
            Some(None) => (migrate(config_dir), false, true),
        };
        Self { saved, challenge: challenge(), dirty, unreadable, ..Self::default() }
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
        // Not over a list waiting to be on disk.
        if self.dirty && self.staged.is_none() {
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
        // A list that's there but can't be read, with no used mark, is
        // main rebuilt as much as lost storage is: the host takes it only on
        // the folder it knew main on, and asks the user to confirm one when
        // it knew none. What's stored stays as it is all the same.
        let lost = self.lost || self.unreadable;
        Accounts { challenge: self.challenge.clone(), lost, ..self.saved.clone() }
    }

    /// Accounts were used, and the list can't be read: whose login any
    /// folder is isn't known, so nothing runs.
    /// Or a list handed over whole waits on its commit: the list as it was
    /// may already be gone from disk, so the host holds until it's taken.
    fn unusable(&self) -> bool {
        (self.unreadable && self.used()) || self.staged.is_some() || self.staged_kept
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
    /// id, name]`, `["default", id]`, or `["replace", json]` (the user's
    /// recovery of a held list in Settings: the list the host built). What
    /// it answers: the new account's id for `add`, else nothing. Written at
    /// once; the caller publishes.
    pub(super) fn change(&mut self, event: &UserEvent, args: &[String]) -> Result<String, String> {
        let answer = match args {
            [op, name, dir] if op == "add" => self.add(event, name, dir)?,
            [op, id, name] if op == "rename" => {
                self.rename(event, id, name).map(|()| String::new())?
            }
            [op, id] if op == "default" => self.make_default(event, id).map(|()| String::new())?,
            [op, json] if op == "replace" => self.replace(event, json).map(|()| String::new())?,
            _ => return Err("Expected add, rename, default or replace.".into()),
        };
        self.store();
        Ok(answer)
    }

    /// Take `json` (an [`Accounts`] list the host built from what it last
    /// knew, main alone on the folder the user confirmed, or main on
    /// another folder) as the list, for the user's recovery of a held list
    /// (#466) or Main's folder: even over one that can't be read now, or
    /// was lost. Its revision moves past both, and it's marked used, so the
    /// host takes it over the one it held. It's taken only once it's on
    /// disk ([`Self::replaced`]): a list kept in memory alone would be
    /// gone at the next load, and the one before back.
    pub(super) fn replace(&mut self, _: &UserEvent, json: &str) -> Result<(), String> {
        if self.staged.is_some() {
            return Err("Claude Code's accounts are still being saved: try again.".into());
        }
        let accounts = self.replacement(json)?;
        let staged = Accounts { challenge: String::new(), ..accounts.clone() };
        host::kv_set(STAGED, Some(&staged.to_json().to_string()));
        let token = format!("{REPLACED}{}", accounts.revision);
        host::kv_commit(&token);
        self.staged = Some(Staged { accounts, token, here: true });
        Ok(())
    }

    /// What [`Self::replace`] would take `json` as, checked.
    fn replacement(&self, json: &str) -> Result<Accounts, String> {
        let list = Value::parse(json)
            .and_then(|v| Accounts::from_json(&v))
            .ok_or("That account list can't be read.")?;
        if !ids_unique(&list) {
            return Err("That account list names an account twice, or one with a bad id.".into());
        }
        let has_main =
            list.list.iter().any(|a| a.id == MAIN) || list.removed.iter().any(|r| r.id == MAIN);
        if !has_main || !list.list.iter().any(|a| a.id == list.default) {
            return Err("That account list has no main account or no default.".into());
        }
        if list.list.iter().any(|a| {
            a.dir.chars().any(char::is_control) || !(a.dir.is_empty() || a.dir.starts_with('/'))
        }) {
            return Err("That account list names a folder that can't be used.".into());
        }
        let revision = self.saved.revision.max(list.revision) + 1;
        // Used as the host's list says, or this one: Main's folder moving
        // alone leaves a list that never had a second account as it was.
        let used = list.used || list.list.len() > 1 || !list.removed.is_empty() || self.saved.used;
        Ok(Accounts {
            api: ACCOUNTS_API,
            revision,
            challenge: String::new(),
            used,
            unusable: false,
            lost: false,
            ..list
        })
    }

    /// The storage commit `token` was answered: the list waiting on it is
    /// taken (written as the list, its staging dropped), or, if it couldn't
    /// be written, dropped, and the host told the recovery is off (its
    /// hold stays); the list as it was goes on. `None`: not the one waited
    /// on, or not answered yet.
    pub(super) fn replaced(&mut self, token: &str) -> Option<Result<(), String>> {
        if self.staged.as_ref()?.token != token {
            return None;
        }
        let answer = host::kv_commit_result(token)?;
        let result = self.settle(answer);
        // Kept while a list from an earlier load may be the one on disk.
        if !self.staged_kept {
            host::kv_set(STAGED, None);
        }
        match &result {
            Ok(()) => save(&self.saved),
            Err(_) => tell_unkept(),
        }
        Some(result)
    }

    /// [`Self::replaced`]'s outcome, given the commit's `answer`: why it
    /// wasn't kept, if it wasn't.
    fn settle(&mut self, answer: Result<(), String>) -> Result<(), String> {
        let Some(staged) = self.staged.take() else { return Ok(()) };
        if let Err(err) = answer {
            host_log_unkept(&err);
            return Err(format!(
                "Claude Code's accounts couldn't be saved, so nothing changed: {err}"
            ));
        }
        self.saved = staged.accounts;
        self.staged_kept = false;
        self.unreadable = false;
        self.lost = false;
        self.dirty = false;
        // What was acked was another list.
        self.acked = None;
        self.enabled.clear();
        self.held.clear();
        Ok(())
    }

    /// Whether accounts were used and the stored list can't be read now:
    /// nothing runs until the user recovers it in Settings.
    pub(super) fn is_unusable(&self) -> bool {
        self.unreadable_here()
    }

    /// Whether a list waits for its storage commit: nothing runs on it, and
    /// messages to live sessions wait for it.
    pub(super) fn staging(&self) -> bool {
        self.staged.is_some()
    }

    /// Whether `id` is an account in the list now, and the list can run
    /// anything: a session started on one removed since takes no turns.
    pub(super) fn is_live(&self, id: &str) -> bool {
        !self.unusable() && self.saved.list.iter().any(|a| a.id == id)
    }

    /// Main's folder and sign-in, if it's listed: where its sessions,
    /// probes and usage run.
    pub(super) fn main_identity(&self) -> Option<(String, bool)> {
        self.saved.list.iter().find(|a| a.id == MAIN).map(|a| (a.dir.clone(), a.env_auth))
    }

    /// Whether a change the user just made here is waiting to be saved:
    /// Settings shows the list and the change saving, not the hold the
    /// host keeps meanwhile.
    pub(super) fn saving(&self) -> bool {
        self.staged.as_ref().is_some_and(|s| s.here)
    }

    /// Main and Work, `used`; or Main alone, never used (tests).
    #[cfg(test)]
    pub(super) fn listed_for_test(used: bool) -> Self {
        let mut list = migrate("/Users/me/.claude");
        if used {
            list.used = true;
            list.list.push(Account {
                id: "work".into(),
                name: "Work".into(),
                initials: "W".into(),
                dir: "/Users/me/.claude-work".into(),
                env_auth: false,
            });
        }
        Self::from_kv(Some(&list.to_json().to_string()), used, false, "/Users/me/.claude")
    }

    /// A registry saving a change made in this load (tests).
    #[cfg(test)]
    pub(super) fn saving_for_test() -> Self {
        let mut r = Self::from_kv(None, false, false, "/Users/me/.claude");
        let mut moved = migrate("/Users/me/.claude-other");
        moved.revision = 2;
        let accounts = r.replacement(&moved.to_json().to_string()).unwrap();
        r.staged = Some(Staged { accounts, token: format!("{REPLACED}2"), here: true });
        r
    }

    /// This registry with its save taken (tests).
    #[cfg(test)]
    pub(super) fn settled_for_test(mut self) -> Self {
        assert_eq!(self.settle(Ok(())), Ok(()));
        self
    }

    /// The list Settings can't show: one that can't be read, or one staged
    /// in an earlier load (which list is on disk isn't known). A change
    /// being saved in this load isn't one.
    fn unreadable_here(&self) -> bool {
        (self.unreadable && self.used()) || self.staged_kept
    }

    /// The list, for Settings: each account with its folder, whether it's
    /// the default, and how it stands with the host.
    pub(super) fn rows(&self) -> Vec<Row> {
        if self.unreadable_here() {
            return Vec::new();
        }
        self.saved
            .list
            .iter()
            .map(|a| Row {
                id: a.id.clone(),
                name: a.name.clone(),
                initials: a.initials.clone(),
                dir: a.dir.clone(),
                env_auth: a.env_auth,
                default: a.id == self.saved.default,
                state: if self.held.contains(&a.id) {
                    RowState::Held
                } else if self.enabled.contains(&a.id) {
                    RowState::Ready
                } else {
                    RowState::Waiting
                },
            })
            .collect()
    }

    /// Whether Settings can change the list now ([`Self::manageable`]).
    pub(super) fn can_manage(&self) -> bool {
        self.manageable().is_ok()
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

/// One account as Settings lists it ([`Registry::rows`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub id: String,
    pub name: String,
    pub initials: String,
    /// Its folder; empty for the one the app's environment names.
    pub dir: String,
    /// It keeps the app's environment's sign-in variables.
    pub env_auth: bool,
    pub default: bool,
    pub state: RowState,
}

/// How an account stands with the app ([`Row::state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowState {
    /// Taken in: threads start on it.
    Ready,
    /// Not taken in yet (just added, or the app hasn't answered).
    Waiting,
    /// Its folder is another account's: nothing runs on it.
    Held,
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

/// Tell the host a list handed over whole wasn't kept: the save it waits
/// on is over, and Settings offers the recovery.
fn tell_unkept() {
    if let Err(err) = host::change_accounts(&["unkept".to_owned()]) {
        host::log(&format!("[claude] couldn't say the list wasn't kept: {err}"));
    }
}

/// Log that a list handed over whole wasn't kept (not in tests: no host).
fn host_log_unkept(err: &str) {
    #[cfg(not(test))]
    host::log(&format!("[claude] the account list handed over wasn't saved: {err}"));
    #[cfg(test)]
    let _ = err;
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
        assert!(r.handshake().lost, "main rebuilt: the host checks it as lost storage");
        assert!(r.background().is_err(), "it waits for the ack");
        let args = [r.challenge.clone(), r.saved.revision.to_string()];
        r.ack(&args, &host()).unwrap();
        assert!(r.background().is_ok(), "the host knew main on this folder: main's");
        assert!(r.unreadable && !r.dirty, "nothing written over it");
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

    /// The legacy folder setting is read once, for main's folder at the
    /// first load: one written since (an older build rolled back to) moves
    /// nothing (§4), and main's folder is written back over it.
    #[test]
    fn the_legacy_folder_setting_is_read_only_at_the_first_load() {
        let first = Registry::from_kv(None, false, false, "/Users/me/.claude-custom");
        assert_eq!(first.launch_of(MAIN).dir, "/Users/me/.claude-custom");
        let json = first.saved.to_json().to_string();
        let later = Registry::from_kv(Some(&json), false, false, "/Users/me/.claude-other");
        assert_eq!(later.launch_of(MAIN).dir, "/Users/me/.claude-custom");
        assert_eq!(later.saved.revision, first.saved.revision);
    }

    /// A session on an account removed since takes no more turns, nor any
    /// while the list can't run anything.
    #[test]
    fn only_a_listed_account_takes_turns() {
        let mut r = acked(registry());
        r.add(&UserEvent::for_test(), "Work", "/Users/me/.claude-work").unwrap();
        assert!(r.is_live(MAIN) && r.is_live("work"));
        r.saved.list.retain(|a| a.id != "work");
        assert!(!r.is_live("work") && r.is_live(MAIN));
        r.staged_kept = true;
        assert!(!r.is_live(MAIN), "held");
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

    /// Settings' recovery (#466): an unreadable list that was used runs
    /// nothing until the user restores the list the host knew, which is
    /// then the list, ids and removed ids included, past both revisions.
    #[test]
    fn a_restored_list_replaces_one_that_cant_be_read() {
        let mut r = Registry::from_kv(Some("not json"), true, false, "/Users/me/.claude");
        assert!(r.is_unusable());
        assert!(r.rows().is_empty());
        let mut known = migrate("/Users/me/.claude");
        known.revision = 9;
        known.list.push(Account {
            id: "work".into(),
            name: "Work".into(),
            initials: "W".into(),
            dir: "/Users/me/.claude-work".into(),
            env_auth: false,
        });
        known.removed.push(RemovedAccount { id: "old".into(), name: "Old".into() });
        let json = known.to_json().to_string();
        // Waiting on its storage commit: the list as it was goes on.
        let stage = |r: &mut Registry, json: &str| {
            let accounts = r.replacement(json)?;
            let token = format!("{REPLACED}{}", accounts.revision);
            r.staged = Some(Staged { accounts, token, here: true });
            Ok::<(), String>(())
        };
        stage(&mut r, &json).unwrap();
        assert!(r.is_unusable(), "not taken before it's on disk");
        // Not written: nothing changes.
        let kept = r.settle(Err("its storage couldn't be read".into()));
        assert!(kept.unwrap_err().contains("nothing changed"));
        assert!(r.is_unusable() && r.staged.is_none());
        // Written: taken.
        stage(&mut r, &json).unwrap();
        assert_eq!(r.settle(Ok(())), Ok(()));
        assert!(!r.is_unusable());
        assert!(r.used());
        assert_eq!(r.saved.revision, 10);
        assert_eq!(r.rows().len(), 2);
        assert_eq!(r.new_id("Old"), "old-2", "a removed id never comes back");
        assert!(!r.acked(), "the host acks the new list");
        // Not a list, or one with no main or default: refused.
        assert!(r.replacement("[]").is_err());
        let mut no_default = known.clone();
        no_default.default = "gone".into();
        assert!(r.replacement(&no_default.to_json().to_string()).is_err());
        let mut relative = known;
        relative.list[1].dir = "claude-work".into();
        assert!(r.replacement(&relative.to_json().to_string()).is_err());
    }

    /// A list handed over in an earlier load (storage carried over to a
    /// reload, or one the app couldn't write) isn't taken as it is: the
    /// load waits on a commit of its own, and the list as it was goes on.
    #[test]
    fn a_list_staged_before_a_reload_waits_for_its_own_commit() {
        let mut r = Registry::from_kv(None, false, false, "/Users/me/.claude");
        let mut handed = migrate("/Users/me/.claude-other");
        handed.revision = 4;
        // The image a crash after a commit can leave: the old list beside
        // the staged one. Neither is published until this load commits.
        let restaged = r.restage(Some(&handed.to_json().to_string()));
        assert_eq!(restaged, Restage::Commit(format!("{REPLACED}4")));
        assert!(!r.saving(), "not a change made here: held, not saving");
        assert!(r.handshake().unusable && r.handshake().list.is_empty(), "held, not the old list");
        assert!(r.ack(&[r.challenge.clone(), "1".into()], &host()).is_err());
        // Its commit failed: still held, the old list never comes back.
        assert!(r.settle(Err("its storage can't be written".into())).is_err());
        assert!(r.handshake().unusable && r.staged_kept);
        // Committed in this load: taken.
        assert!(matches!(r.restage(Some(&handed.to_json().to_string())), Restage::Commit(_)));
        assert_eq!(r.settle(Ok(())), Ok(()));
        let taken = r.handshake();
        assert!(!taken.unusable);
        assert_eq!(taken.list[0].dir, "/Users/me/.claude-other");
        // Nothing waiting: nothing held.
        let mut fresh = Registry::from_kv(None, false, false, "/Users/me/.claude");
        assert_eq!(fresh.restage(None), Restage::Nothing);
        assert!(!fresh.staged_kept);
        assert!(!fresh.handshake().unusable);
        // A staged list that can't be read may be the one on disk: held,
        // the older list never published, until a recovery replaces it.
        // No commit will answer for it, so the load says the save is over
        // (`tell_unkept`): Settings shows the recovery, not "Saving…".
        assert_eq!(fresh.restage(Some("not json")), Restage::Unreadable);
        assert!(fresh.handshake().unusable && fresh.staged.is_none() && fresh.staged_kept);
        assert!(!fresh.saving(), "not shown saving");
        let mut main = migrate("/Users/me/.claude-confirmed");
        main.revision = 7;
        let json = main.to_json().to_string();
        let accounts = fresh.replacement(&json).unwrap();
        fresh.staged = Some(Staged { accounts, token: format!("{REPLACED}8"), here: true });
        // A recovery begun here over it: shown saving, still held.
        assert!(fresh.saving() && fresh.staged_kept && fresh.handshake().unusable);
        assert_eq!(fresh.settle(Ok(())), Ok(()));
        assert!(!fresh.handshake().unusable);
    }

    /// A staged value that's JSON but not a whole list (`{}`, or one
    /// missing its accounts or default) can't be read either: held, kept,
    /// and never committed over the active list. The same for the list.
    #[test]
    fn a_staged_value_that_isnt_a_whole_list_stays_held() {
        // The active list: Main and Work, one removed.
        let mut active = migrate("/Users/me/.claude");
        active.revision = 3;
        active.used = true;
        active.list.push(Account {
            id: "work".into(),
            name: "Work".into(),
            initials: "W".into(),
            dir: "/Users/me/.claude-work".into(),
            env_auth: false,
        });
        active.removed.push(RemovedAccount { id: "old".into(), name: "Old".into() });
        let active_json = active.to_json().to_string();
        let mut staged = active.clone();
        staged.revision = 4;
        let json = staged.to_json().to_string();
        let Value::Object(fields) = Value::parse(&json).unwrap() else { panic!("an object") };
        let with = |key: &str, value: Option<Value>| {
            let mut kept = fields.clone();
            match value {
                Some(value) => kept.insert(key.to_owned(), value),
                None => kept.remove(key),
            };
            Value::Object(kept).to_string()
        };
        // `list` with its second row (or one of its fields) damaged.
        let row = |i: usize, damage: fn(&mut BTreeMap<String, Value>)| {
            let mut list = fields["list"].as_array().unwrap().clone();
            let Value::Object(mut item) = list[i].clone() else { panic!("a row") };
            damage(&mut item);
            list[i] = Value::Object(item);
            with("list", Some(Value::Array(list)))
        };
        let mut no_main = staged;
        no_main.list[0].id = "other".into();
        no_main.default = "other".into();
        for broken in [
            "{}".to_owned(),
            with("list", None),
            with("default", None),
            with("revision", None),
            with("revision", Some(Value::String("4".into()))),
            with("revision", Some(Value::Number(-1.0))),
            with("used", Some(Value::String("yes".into()))),
            with("removed", Some(Value::Array(vec![Value::Number(1.0)]))),
            with("removed", Value::parse(r#"[{"id":"","name":"Old"}]"#)),
            row(1, |r| *r = BTreeMap::new()),
            row(1, |r| {
                r.insert("id".into(), Value::Number(2.0));
            }),
            // Work damaged into a second Main, a bad id, Old both live and
            // removed: the host would refuse each, after it was promoted.
            row(1, |r| {
                r.insert("id".into(), Value::String(MAIN.into()));
            }),
            row(1, |r| {
                r.insert("id".into(), Value::String("Work Two".into()));
            }),
            row(1, |r| {
                r.insert("id".into(), Value::String("old".into()));
            }),
            row(1, |r| {
                r.remove("dir");
            }),
            row(1, |r| {
                r.insert("env_auth".into(), Value::String("no".into()));
            }),
            no_main.to_json().to_string(),
        ] {
            let mut r = Registry::from_kv(Some(&active_json), true, false, "/Users/me/.claude");
            assert_eq!(r.restage(Some(&broken)), Restage::Unreadable, "{broken}");
            assert!(r.staged_kept && r.staged.is_none(), "{broken}");
            assert!(r.handshake().unusable && r.rows().is_empty(), "{broken}");
            assert_eq!(r.saved, active, "the active list as it was: {broken}");
            let read = Registry::from_kv(Some(&broken), true, false, "/Users/me/.claude");
            assert!(read.unreadable, "the list itself: {broken}");
        }
        // A second row that isn't an object at all.
        let mut list = fields["list"].as_array().unwrap().clone();
        list[1] = Value::Number(1.0);
        let broken = with("list", Some(Value::Array(list)));
        let mut r = Registry::from_kv(Some(&active_json), true, false, "/Users/me/.claude");
        assert_eq!(
            r.restage(Some(&broken)),
            Restage::Unreadable,
            "a row dropped is the list refused"
        );
        assert_eq!(r.saved, active);
        let mut r = Registry::from_kv(Some(&active_json), true, false, "/Users/me/.claude");
        assert!(matches!(r.restage(Some(&json)), Restage::Commit(_)), "a whole one is waited on");
    }

    /// A change made in this load keeps its rows in Settings while it
    /// saves, held from the host all the same; one staged in an earlier
    /// load shows none.
    #[test]
    fn a_change_saving_here_keeps_its_rows() {
        let r = Registry::saving_for_test();
        let mut moved = migrate("/Users/me/.claude-other");
        moved.revision = 2;
        assert!(r.saving() && !r.is_unusable());
        let before = r.main_identity();
        assert_eq!(before.clone().map(|(dir, _)| dir).as_deref(), Some("/Users/me/.claude"));
        let taken = Registry::saving_for_test().settled_for_test();
        assert_ne!(taken.main_identity(), before, "main moved: probes and usage start over");
        assert_eq!(r.rows().len(), 1, "no flash of an empty list");
        assert!(r.handshake().unusable, "the host waits for the commit");
        let mut reloaded = Registry::from_kv(None, false, false, "/Users/me/.claude");
        let restaged = reloaded.restage(Some(&moved.to_json().to_string()));
        assert!(matches!(restaged, Restage::Commit(_)));
        assert!(!reloaded.saving() && reloaded.is_unusable());
        assert!(reloaded.rows().is_empty());
    }

    /// Main's folder moving while it's the only account leaves a list that
    /// never had a second account unused: its threads resume as before.
    #[test]
    fn mains_folder_alone_doesnt_mark_accounts_used() {
        let r = Registry::from_kv(None, false, false, "/Users/me/.claude");
        let mut moved = migrate("/Users/me/.claude-other");
        moved.revision = 2;
        let taken = r.replacement(&moved.to_json().to_string()).unwrap();
        assert!(!taken.used);
        // A list with another account, or a removed one, is used.
        let mut two = moved;
        two.removed.push(RemovedAccount { id: "work".into(), name: "Work".into() });
        assert!(r.replacement(&two.to_json().to_string()).unwrap().used);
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
