//! What a provider's own Settings panel asks of its accounts
//! (docs/design/provider-accounts.md §4, §8), and the way out of the holds
//! where the app can't tell whose login a folder is (#466).
//!
//! `HostState::change_accounts` checks that the user asked, with their own
//! click or key in the provider's panel, in this window, before anything
//! here runs: the provider's [`super::ACCOUNTS_CHANGE`] is host-only, and
//! the host's queue doesn't vet who asked. What runs here is exactly the
//! parsed [`Change`] the user confirmed. Its outcome goes back to the
//! provider as [`DONE`], for its panel to show.
//!
//! **Recovery.** A provider is held when the app's own record says accounts
//! were used but the provider's list can't be read or forgot them
//! ([`super::unknown`]), or its storage was lost and main now names another
//! folder (or one the app can't verify) ([`super::lost_storage`]). Settings
//! shows what the app last knew ([`recovery`]) and offers:
//! - **Restore** that list ([`Change::Restore`]): the provider takes it as
//!   its own, ids, folders and removed ids included.
//! - **Start over** with main on a folder the user confirms
//!   ([`Change::Reset`]): every other account the app knew is kept as
//!   removed, so its id never names another login, and its threads ask
//!   where to go on.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use gpui::{App, AppContext as _};

use crate::plugins::runtime::t::UiEvent;

use super::{API, Account, Handshake, MAIN, Removed, folder, keeps_accounts};

/// The provider's account change method (`hal_sdk::agent::ACCOUNTS_CHANGE`).
const ACCOUNTS_CHANGE: &str = "provider.accounts-change";

/// The provider's method the host tells a change's outcome with: `[op,
/// error]` (an empty error: done). Host-only, like the change itself.
pub const DONE: &str = "provider.accounts-done";

/// One change the user asked for in a provider's Settings panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// A new account on an existing folder.
    Add {
        name: String,
        dir: String,
    },
    Rename {
        id: String,
        name: String,
    },
    Default {
        id: String,
    },
    /// Take back the list the app last knew, at this revision (the one the
    /// panel showed).
    Restore {
        revision: u64,
    },
    /// Start over: main on this folder, every other account the app knew
    /// kept as removed.
    Reset {
        folder: String,
    },
    /// Main, the only account, on another folder: the Claude config folder
    /// picker's job before accounts (the retired `set-claude-config-dir`).
    MainFolder {
        folder: String,
    },
}

impl Change {
    /// From `change-accounts`' `op`.
    pub fn parse(op: &[String]) -> Result<Self, String> {
        let text = |s: &String| -> Result<String, String> {
            let s = s.trim();
            if s.is_empty() || s.chars().any(char::is_control) {
                return Err("That can't be used here.".into());
            }
            Ok(s.to_owned())
        };
        let id = |s: &String| -> Result<String, String> {
            if super::valid_id(s) {
                Ok(s.clone())
            } else {
                Err(format!("“{s}” isn't an account."))
            }
        };
        Ok(match op {
            [op, name, dir] if op == "add" => Self::Add { name: text(name)?, dir: text(dir)? },
            [op, account, name] if op == "rename" => {
                Self::Rename { id: id(account)?, name: text(name)? }
            }
            [op, account] if op == "default" => Self::Default { id: id(account)? },
            [op, revision] if op == "restore" => Self::Restore {
                revision: revision
                    .parse()
                    .map_err(|e: std::num::ParseIntError| format!("That isn't a revision: {e}."))?,
            },
            [op, folder] if op == "reset" => Self::Reset { folder: text(folder)? },
            [op, folder] if op == "main-folder" => Self::MainFolder { folder: text(folder)? },
            _ => return Err("Expected add, rename, default, restore, reset or main-folder.".into()),
        })
    }

    /// Its name, as the outcome ([`DONE`]) gives it back.
    pub fn op(&self) -> &'static str {
        match self {
            Self::Add { .. } => "add",
            Self::Rename { .. } => "rename",
            Self::Default { .. } => "default",
            Self::Restore { .. } => "restore",
            Self::Reset { .. } => "reset",
            Self::MainFolder { .. } => "main-folder",
        }
    }
}

/// The provider's Accounts form in its Settings panel, as the host reads
/// it (§8): what a click or key there confirms is read from the element the
/// user clicked (its action) and the text the host holds in that view's
/// own fields, never from what the plugin passes. A field's id is its name
/// here, `@`, and the view's id, so each view has its own
/// (`hal_sdk::agent::account_form` has the same names).
pub mod form {
    /// `accounts-default:<id>`: Make default.
    pub const DEFAULT: &str = "accounts-default";
    /// `accounts-restore:<revision>`: Restore this list.
    pub const RESTORE: &str = "accounts-restore";
    /// `accounts-rename-save:<id>`, with field `accounts-rename:<id>`.
    pub const RENAME_SAVE: &str = "accounts-rename-save";
    pub const RENAME_FIELD: &str = "accounts-rename";
    /// `accounts-add-save`, with fields `accounts-add-name` and
    /// `accounts-add-folder`.
    pub const ADD_SAVE: &str = "accounts-add-save";
    pub const ADD_NAME_FIELD: &str = "accounts-add-name";
    pub const ADD_FOLDER_FIELD: &str = "accounts-add-folder";
    /// `accounts-reset-confirm`, with field `accounts-reset-folder`.
    pub const RESET_CONFIRM: &str = "accounts-reset-confirm";
    pub const RESET_FIELD: &str = "accounts-reset-folder";
    /// `accounts-main-folder-save`, with field `accounts-main-folder`.
    pub const MAIN_FOLDER_SAVE: &str = "accounts-main-folder-save";
    pub const MAIN_FOLDER_FIELD: &str = "accounts-main-folder";

    /// Field `name`'s id in view `view`.
    pub fn field(name: &str, view: u64) -> String {
        format!("{name}@{view}")
    }
}

/// The change `event`, the user's own click or key in a provider's Settings
/// view `view`, confirms ([`form`]): `text(id)` is the text the host holds
/// in that view's field `id`, and `home` expands a typed `~/`. `None`: it
/// confirms none.
pub fn confirmed(
    event: &UiEvent,
    view: u64,
    text: impl Fn(&str) -> Option<String>,
    home: &str,
) -> Option<Change> {
    use form::*;
    let field = |name: &str| text(&form::field(name, view));
    let folder = |name: &str| field(name).map(|f| expand_home(f.trim(), home));
    let rename = |id: &str| {
        Some(vec!["rename".to_owned(), id.to_owned(), field(&format!("{RENAME_FIELD}:{id}"))?])
    };
    let add = || Some(vec!["add".to_owned(), field(ADD_NAME_FIELD)?, folder(ADD_FOLDER_FIELD)?]);
    let reset = || Some(vec!["reset".to_owned(), folder(RESET_FIELD)?]);
    let main = || Some(vec!["main-folder".to_owned(), folder(MAIN_FOLDER_FIELD)?]);
    let op = match event {
        UiEvent::Action(action) => {
            let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
            match (name, arg) {
                (DEFAULT, id) => vec!["default".to_owned(), id.to_owned()],
                (RESTORE, revision) => vec!["restore".to_owned(), revision.to_owned()],
                (RENAME_SAVE, id) => rename(id)?,
                (ADD_SAVE, "") => add()?,
                (RESET_CONFIRM, "") => reset()?,
                (MAIN_FOLDER_SAVE, "") => main()?,
                _ => return None,
            }
        }
        // Enter in one of the view's own fields.
        UiEvent::InputSubmit(state) => {
            let name = state.id.strip_suffix(&format!("@{view}"))?;
            match name {
                ADD_NAME_FIELD | ADD_FOLDER_FIELD => add()?,
                RESET_FIELD => reset()?,
                MAIN_FOLDER_FIELD => main()?,
                _ => rename(name.strip_prefix(RENAME_FIELD)?.strip_prefix(':')?)?,
            }
        }
        _ => return None,
    };
    Change::parse(&op).ok()
}

/// A typed `~/…` (or `~`) under `home`.
fn expand_home(dir: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    match dir.strip_prefix("~/") {
        Some(rest) if !home.is_empty() => format!("{home}/{rest}"),
        None if dir == "~" && !home.is_empty() => home.to_owned(),
        _ => dir.to_owned(),
    }
}

/// Carry out `change` for `provider` (the user asked, as
/// `HostState::change_accounts` checked), then tell the provider how it
/// went ([`DONE`]). Folders and saved threads are read off the main
/// thread. A list it's handed whole (restore, start over, Main's folder)
/// is the provider's to report: it does once the list is on its disk.
pub fn apply(provider: String, change: Change, cx: &mut App) {
    let op = change.op();
    // Nothing overlaps a save: its ack ends it, and a list built while
    // it's in flight would be published over it.
    if let Err(why) = not_saving(&provider) {
        done(&provider, op, &Err(why), cx);
        return;
    }
    match change {
        Change::Add { name, dir } => {
            let task = super::add_account(&provider, name, dir, cx);
            cx.spawn(async move |cx| {
                let result = task.await.map(drop);
                cx.update(|cx| done(&provider, op, &result, cx));
            })
            .detach();
        }
        Change::Rename { id, name } => {
            let args = ["rename".to_owned(), id, name];
            let result = call(&provider, &args, cx);
            done(&provider, op, &result, cx);
        }
        Change::Default { id } => {
            let args = ["default".to_owned(), id];
            let result = call(&provider, &args, cx);
            done(&provider, op, &result, cx);
        }
        Change::Restore { revision } => {
            let result = restore(&provider, revision, cx);
            if result.is_err() {
                done(&provider, op, &result, cx);
            }
        }
        Change::Reset { folder } | Change::MainFolder { folder } => {
            let reset = op == "reset";
            // Starting over keeps every id threads, schedules and settings
            // still name: the settings and a running schedules plugin's
            // storage read here, the rest off the main thread. One that
            // can't be read refuses it.
            let named = reset.then(|| (settings_json(), live_schedules(cx)));
            let vetted = cx.background_spawn(async move {
                let real = real_folder(&folder)?;
                let Some((settings, live)) = named else {
                    return Ok::<_, String>((real, BTreeSet::new()));
                };
                let schedules = live
                    .unwrap_or_else(|| schedules_in(&crate::plugins::config::load_kv(SCHEDULES)))?;
                let bound = crate::store::database::bound_accounts().map_err(|err| {
                    format!(
                        "The app couldn't read its threads' accounts, so nothing changed: {err}"
                    )
                })?;
                let named = [Some(settings), schedules].into_iter().flatten().collect::<Vec<_>>();
                Ok((real, reserved(bound, &named)?))
            });
            cx.spawn(async move |cx| {
                let vetted = vetted.await;
                cx.update(|cx| {
                    let result = vetted.and_then(|(real, reserved)| {
                        if reset {
                            self::reset(&provider, &real, &reserved, cx)
                        } else {
                            main_folder(&provider, &real, cx)
                        }
                    });
                    if result.is_err() {
                        done(&provider, op, &result, cx);
                    }
                });
            })
            .detach();
        }
    }
}

/// The settings as JSON (saved defaults name accounts).
fn settings_json() -> String {
    crate::settings::get(|s| serde_json::to_string(s).unwrap_or_default())
}

/// The schedules (`schedules-v2`) as the running schedules plugin holds
/// them: `None` when it isn't running (its file is read off the main
/// thread then, [`schedules_in`]).
fn live_schedules(cx: &App) -> Option<Result<Option<String>, String>> {
    let instance = crate::plugins::registry::instance(SCHEDULES, cx)?;
    let Ok(mut instance) = instance.try_borrow_mut() else {
        return Some(Err(UNREAD_SCHEDULES.to_owned()));
    };
    Some(schedules_in(&instance.state().kv))
}

/// The schedules in a schedules plugin's storage `kv` (`None`: there are
/// none), or why they can't be read: a storage that couldn't be read could
/// hold schedules naming any account.
fn schedules_in(kv: &BTreeMap<String, String>) -> Result<Option<String>, String> {
    if kv.contains_key(crate::plugins::config::KV_UNREADABLE) {
        return Err(UNREAD_SCHEDULES.to_owned());
    }
    Ok(kv.get(SCHEDULES_KEY).cloned())
}

const UNREAD_SCHEDULES: &str =
    "The app couldn't read its schedules, which may name accounts, so nothing changed: try again.";

/// The plugin keeping schedules, and its key for them (`schedules-v2`).
const SCHEDULES: &str = "hal.schedules";
const SCHEDULES_KEY: &str = "schedules-v2";

/// The account ids saved threads are `bound` to, and those `named` JSON
/// values give (any `account` or `…_account` string, at any depth): a
/// list started over keeps them removed, whichever provider's they are.
fn reserved(bound: BTreeSet<String>, named: &[String]) -> Result<BTreeSet<String>, String> {
    fn walk(value: &serde_json::Value, out: &mut BTreeSet<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    if (key == "account" || key.ends_with("_account"))
                        && let Some(id) = value.as_str()
                    {
                        out.insert(id.to_owned());
                    }
                    walk(value, out);
                }
            }
            serde_json::Value::Array(list) => list.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = bound;
    for json in named {
        // One that can't be read could name any account.
        let value = serde_json::from_str::<serde_json::Value>(json).map_err(|err| {
            format!("The app couldn't read what names accounts, so nothing changed: {err}")
        })?;
        walk(&value, &mut out);
    }
    out.retain(|id| super::valid_id(id) && id != MAIN);
    Ok(out)
}

fn call(provider: &str, args: &[String], cx: &mut App) -> Result<(), String> {
    crate::plugins::registry::call_as_host(provider, ACCOUNTS_CHANGE, args, cx).map(drop)
}

/// Tell `provider` how its `op` went. A provider without the method only
/// misses the message.
fn done(provider: &str, op: &str, result: &Result<(), String>, cx: &mut App) {
    let error = result.as_ref().err().cloned().unwrap_or_default();
    #[cfg(test)]
    OUTCOMES.with_borrow_mut(|d| d.push((op.to_owned(), error.clone())));
    if !error.is_empty() {
        plugin_log!(provider, "[accounts] {provider}'s {op} from Settings: {error}");
    }
    let args = [op.to_owned(), error];
    if let Err(err) = crate::plugins::registry::call_as_host(provider, DONE, &args, cx) {
        plugin_log!(provider, "[accounts] couldn't tell {provider} how its {op} went: {err}");
    }
}

/// Why `provider`'s accounts are held, if they are: `lost` (its storage was
/// lost, and main names another folder than the app knew, or one it can't
/// verify), `missing` (the app's record of the lists wasn't found),
/// `changed` (its list brought back an account the app has as removed, or
/// put one on another folder), or `unknown` (the provider can't read its
/// list, or it forgot accounts the app knows it had).
fn reason(provider: &str) -> Option<&'static str> {
    if super::lost_storage().contains(provider) {
        Some("lost")
    } else if !super::unknown().contains(provider) {
        None
    } else if super::broke_its_record(provider) {
        Some("changed")
    } else if super::lists_missing().contains(provider) && known(provider).is_none() {
        Some("missing")
    } else {
        Some("unknown")
    }
}

/// The list the app last knew for `provider`: the one it took in, else the
/// last published.
fn known(provider: &str) -> Option<Handshake> {
    let trusted = super::trusted().get(provider).cloned();
    trusted.or_else(|| super::last().get(provider).cloned())
}

/// What `provider`'s Settings shows to recover a held list
/// (`account-recovery`): `None` when nothing is held. Only ever given to
/// the provider itself, which knows these folders already.
pub fn recovery(provider: &str) -> Option<serde_json::Value> {
    if !keeps_accounts(provider) {
        return None;
    }
    // A change the user just made, up to its ack: shown as saving, never
    // as a hold to recover from, whatever the provider's own state says.
    if super::saving(provider) || super::recovery_pending(provider) {
        return Some(serde_json::json!({ "saving": true }));
    }
    let reason = reason(provider)?;
    let known = known(provider).map(|k| {
        serde_json::json!({
            "revision": k.revision,
            "default": k.default,
            "list": k.list.iter().map(|a| serde_json::json!({
                "id": a.id, "name": a.name, "initials": a.initials, "dir": a.dir,
            })).collect::<Vec<_>>(),
            "removed": k.removed.iter().map(|r| serde_json::json!({
                "id": r.id, "name": r.name,
            })).collect::<Vec<_>>(),
        })
    });
    let main = folder(provider, "").map(|p| p.display().to_string()).unwrap_or_default();
    Some(serde_json::json!({ "reason": reason, "known": known, "main": main }))
}

/// Give `provider` back the list the app last knew, the one shown at
/// `revision`. The hold lifts once the provider has it on disk and
/// publishes it ([`super::recovering`]).
fn restore(provider: &str, revision: u64, cx: &mut App) -> Result<(), String> {
    if reason(provider).is_none() {
        return Err("Nothing is held: there's nothing to restore.".into());
    }
    let known = known(provider)
        .filter(|k| k.revision == revision)
        .ok_or("The app's record changed since it was shown: look again.")?;
    let mut list = Handshake { challenge: String::new(), unusable: false, lost: false, ..known };
    // Ids removed since that list stay removed: one it has live would
    // start its threads on whatever login its folder has now. Every other
    // id the app knew stays too, removed.
    let record = super::record(provider);
    if record.removed.iter().any(|id| list.account(id).is_some()) {
        return Err("That list has an account that was removed since: start over instead.".into());
    }
    keep_removed(provider, &mut list, &record.known);
    recover(provider, &list, cx)
}

/// Start `provider` over with main on `folder` (its real path): every
/// other account the app knew, and every id still `reserved` (threads,
/// schedules and settings name them), stays removed, so no id comes back
/// on another login.
fn reset(
    provider: &str,
    folder: &str,
    reserved: &BTreeSet<String>,
    cx: &mut App,
) -> Result<(), String> {
    if reason(provider).is_none() {
        return Err("Nothing is held: there's nothing to start over.".into());
    }
    let mut list = fresh_list(known(provider).as_ref(), folder, reserved);
    keep_removed(provider, &mut list, &super::record(provider).known);
    recover(provider, &list, cx)
}

/// Main, `provider`'s only account, on `folder` (its real path): what the
/// Claude config folder picker did before accounts.
fn main_folder(provider: &str, folder: &str, cx: &mut App) -> Result<(), String> {
    if reason(provider).is_some() {
        return Err("The accounts are on hold: restore the list or start over first.".into());
    }
    let mut list = super::trusted()
        .get(provider)
        .cloned()
        .ok_or("The accounts aren't ready yet: try again in a moment.")?;
    // The only account the app knows of, in any list: moving it drops no
    // other's record.
    let alone = super::record(provider).known.iter().all(|id| id == MAIN);
    if list.list.len() != 1 || list.list[0].id != MAIN || !alone {
        return Err("Main's folder changes here only while it's the only account.".into());
    }
    folder.clone_into(&mut list.list[0].dir);
    list.revision += 1;
    list.challenge.clear();
    recover(provider, &list, cx)
}

/// Change folder… to `folder` for `provider`, as Settings does once the
/// folder is vetted: the list handed over, which the provider would publish
/// (tests).
#[cfg(test)]
pub fn change_main_folder_for_test(provider: &str, folder: &str, cx: &mut App) -> Handshake {
    REPLACED.with_borrow_mut(|r| *r = Some(Ok(Vec::new())));
    main_folder(provider, folder, cx).unwrap();
    let mut lists = REPLACED.with_borrow_mut(Option::take).unwrap().unwrap();
    lists.pop().unwrap()
}

/// [`change_main_folder_for_test`], refused or not (tests).
#[cfg(test)]
pub fn try_change_main_folder_for_test(
    provider: &str,
    folder: &str,
    cx: &mut App,
) -> Result<(), String> {
    REPLACED.with_borrow_mut(|r| *r = Some(Ok(Vec::new())));
    let result = main_folder(provider, folder, cx);
    REPLACED.with_borrow_mut(|r| *r = None);
    result
}

/// `ids` added to `list`'s removed ones (by the names `provider`'s lists
/// give them), but those it has live or removed already.
fn keep_removed(provider: &str, list: &mut Handshake, ids: &BTreeSet<String>) {
    for id in ids {
        if list.account(id).is_none() && !list.removed.iter().any(|r| r.id == *id) {
            list.removed.push(Removed { id: id.clone(), name: super::name(provider, id) });
        }
    }
}

/// Hand `provider` `list` to take as its own, and lift its hold once it
/// publishes it from its disk ([`super::recovering`]).
///
/// One at a time: while an earlier change is still being saved (not
/// published, or not acked yet) this refuses before touching anything, so
/// a failure undoes only its own change.
fn recover(provider: &str, list: &Handshake, cx: &mut App) -> Result<(), String> {
    not_saving(provider)?;
    super::recovering().insert(provider.to_owned(), list.clone());
    super::begin_saving(provider);
    let result = replace(provider, list, cx);
    if result.is_err() {
        super::recovering().remove(provider);
        super::saving_lists().remove(provider);
    }
    result
}

/// Refused while `provider`'s last change from Settings is still being
/// saved: confirmed and not yet published, or published and not acked.
pub(super) fn not_saving(provider: &str) -> Result<(), String> {
    if super::saving(provider) || super::recovery_pending(provider) {
        return Err(format!(
            "{}'s last change to its accounts is still being saved: try again in a moment.",
            crate::agent::plugins::name(Some(provider))
        ));
    }
    Ok(())
}

/// Main alone on `folder`, after `known`: its other accounts (and those it
/// had removed), and every `reserved` id, removed; its revision moved on.
fn fresh_list(known: Option<&Handshake>, folder: &str, reserved: &BTreeSet<String>) -> Handshake {
    let mut removed: Vec<Removed> = Vec::new();
    if let Some(known) = known {
        let others = known
            .list
            .iter()
            .filter(|a| a.id != MAIN)
            .map(|a| Removed { id: a.id.clone(), name: a.name.clone() });
        removed.extend(others);
        removed.extend(known.removed.iter().filter(|r| r.id != MAIN).cloned());
    }
    for id in reserved {
        if id != MAIN && !removed.iter().any(|r| r.id == *id) {
            removed.push(Removed { id: id.clone(), name: id.clone() });
        }
    }
    Handshake {
        api: API,
        revision: known.map_or(0, |k| k.revision) + 1,
        default: MAIN.to_owned(),
        challenge: String::new(),
        used: true,
        list: vec![Account {
            id: MAIN.to_owned(),
            name: "Main".to_owned(),
            initials: "M".to_owned(),
            dir: folder.to_owned(),
            env_auth: true,
        }],
        removed,
        unusable: false,
        lost: false,
    }
}

#[cfg(test)]
thread_local! {
    /// How each change went, as [`done`] told the provider (tests).
    static OUTCOMES: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// How each change went since the last call: (op, error), as [`done`]
/// told the provider (tests).
#[cfg(test)]
pub fn done_for_test() -> Vec<(String, String)> {
    OUTCOMES.with_borrow_mut(std::mem::take)
}

#[cfg(test)]
thread_local! {
    /// What [`replace`] hands over instead of calling a provider (tests):
    /// the lists, or that the provider refuses.
    static REPLACED: std::cell::RefCell<Option<Result<Vec<Handshake>, String>>> =
        const { std::cell::RefCell::new(None) };
}

/// Have `provider` take `list` as its own (`["replace", json]`).
fn replace(provider: &str, list: &Handshake, cx: &mut App) -> Result<(), String> {
    #[cfg(test)]
    if let Some(result) = REPLACED.with_borrow_mut(|r| {
        r.as_mut().map(|r| match r {
            Ok(lists) => {
                lists.push(list.clone());
                Ok(())
            }
            Err(err) => Err(err.clone()),
        })
    }) {
        return result;
    }
    let json = serde_json::to_string(list).map_err(|err| err.to_string())?;
    call(provider, &["replace".to_owned(), json], cx)
}

/// The real path of the folder the user confirmed for main: absolute, and
/// a folder. Reads the filesystem: never on the main thread.
fn real_folder(dir: &str) -> Result<String, String> {
    let path = Path::new(dir);
    if !path.is_absolute() {
        return Err("Choose Main's folder by its full path.".into());
    }
    let real = std::fs::canonicalize(path)
        .map_err(|err| format!("{} can't be used: {err}", path.display()))?;
    if !real.is_dir() {
        return Err(format!("{} isn't a folder.", path.display()));
    }
    real.into_os_string()
        .into_string()
        .map_err(|raw| format!("{}: that folder's name can't be used.", raw.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn only_the_known_shapes_parse() {
        assert_eq!(
            Change::parse(&op(&["add", " Work ", "/Users/me/.claude-work"])),
            Ok(Change::Add { name: "Work".into(), dir: "/Users/me/.claude-work".into() })
        );
        assert_eq!(
            Change::parse(&op(&["rename", "work", "Job"])),
            Ok(Change::Rename { id: "work".into(), name: "Job".into() })
        );
        assert_eq!(
            Change::parse(&op(&["default", "work"])),
            Ok(Change::Default { id: "work".into() })
        );
        assert_eq!(Change::parse(&op(&["restore", "4"])), Ok(Change::Restore { revision: 4 }));
        assert!(Change::parse(&op(&["default", "Not An Id"])).is_err());
        assert!(Change::parse(&op(&["add", "Work"])).is_err());
        assert!(Change::parse(&op(&["add", "", "/x"])).is_err());
        assert!(Change::parse(&op(&["rename", "work", "a\nb"])).is_err());
        assert!(Change::parse(&op(&["restore", "x"])).is_err());
        assert!(Change::parse(&op(&["remove", "work"])).is_err(), "stage 2's");
        assert!(Change::parse(&op(&["replace", "{}"])).is_err(), "the host builds a list");
    }

    #[test]
    fn starting_over_keeps_every_other_id_removed() {
        let known =
            super::super::handshake_for_test(7, "work", &[("main", "Main"), ("work", "Work")]);
        let mut known = known;
        known.removed.push(Removed { id: "old".into(), name: "Old".into() });
        let list = fresh_list(Some(&known), "/Users/me/.claude-main", &BTreeSet::new());
        assert_eq!(list.revision, 8);
        assert_eq!(list.default, MAIN);
        assert!(list.used);
        assert_eq!(list.list.len(), 1);
        assert_eq!(list.list[0].dir, "/Users/me/.claude-main");
        let removed: Vec<&str> = list.removed.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(removed, ["work", "old"]);
        let challenged = Handshake { challenge: "0".repeat(32), ..list.clone() };
        assert_eq!(challenged.check(), Ok(()));
        // Nothing known: main alone, still marked used.
        let alone = fresh_list(None, "/Users/me/.claude", &BTreeSet::new());
        assert!(alone.used && alone.removed.is_empty());
    }

    #[test]
    fn a_click_or_key_confirms_only_what_its_view_shows() {
        let texts = [
            ("accounts-rename:work@7", " Job "),
            ("accounts-add-name@7", "Work"),
            ("accounts-add-folder@7", "~/.claude-work"),
            ("accounts-reset-folder@7", "/Users/me/.claude"),
            ("accounts-main-folder@7", "~"),
            ("accounts-reset-folder@8", "/Users/me/.claude-other"),
        ];
        let text = |id: &str| texts.iter().find(|(i, _)| *i == id).map(|(_, t)| (*t).to_owned());
        let at = |event: UiEvent| confirmed(&event, 7, text, "/Users/me/");
        let click = |action: &str| at(UiEvent::Action(action.into()));
        let enter = |id: &str| {
            let state = crate::plugins::runtime::t::InputState {
                id: id.into(),
                text: String::new(),
                cursor: 0,
            };
            at(UiEvent::InputSubmit(state))
        };
        assert_eq!(click("accounts-default:work"), Some(Change::Default { id: "work".into() }));
        assert_eq!(click("accounts-restore:4"), Some(Change::Restore { revision: 4 }));
        let rename = Some(Change::Rename { id: "work".into(), name: "Job".into() });
        assert_eq!(click("accounts-rename-save:work"), rename);
        assert_eq!(enter("accounts-rename:work@7"), rename);
        let add = Some(Change::Add { name: "Work".into(), dir: "/Users/me/.claude-work".into() });
        assert_eq!(click("accounts-add-save"), add);
        assert_eq!(enter("accounts-add-name@7"), add);
        let reset = Some(Change::Reset { folder: "/Users/me/.claude".into() });
        assert_eq!(click("accounts-reset-confirm"), reset, "this view's field, not view 8's");
        assert_eq!(enter("accounts-reset-folder@7"), reset);
        assert_eq!(
            click("accounts-main-folder-save"),
            Some(Change::MainFolder { folder: "/Users/me".into() })
        );
        // Another view's field, a field it doesn't have, or what isn't a
        // change: none.
        assert_eq!(enter("accounts-reset-folder@8"), None);
        assert_eq!(click("accounts-rename-save:personal"), None);
        assert_eq!(click("accounts-add-save:x"), None);
        assert_eq!(click("accounts-rename:work Job"), None, "opens the field; changes nothing");
        assert_eq!(at(UiEvent::Command("accounts-default:work".into())), None);
    }

    #[test]
    fn ids_named_anywhere_stay_reserved() {
        let bound: BTreeSet<String> = ["work".to_owned(), "main".to_owned()].into();
        let named = [
            r#"{"new_thread_account":"personal","projects":{"/x":{"account":"client-a"}}}"#
                .to_owned(),
            r#"{"schedules":[{"model":"hal.claude:opus","account":"night"},{"account":null}]}"#
                .to_owned(),
            r#"{"account":"Not An Id"}"#.to_owned(),
        ];
        let got: Vec<String> = reserved(bound.clone(), &named).unwrap().into_iter().collect();
        assert_eq!(got, ["client-a", "night", "personal", "work"]);
        // What can't be read could name any account: nothing starts over.
        assert!(reserved(bound, &["not json".to_owned()]).is_err());
        // Started over with nothing known: each stays removed, so a new
        // Work never gets "work".
        let list = fresh_list(
            None,
            "/Users/me/.claude",
            &reserved(BTreeSet::from(["work".to_owned()]), &[]).unwrap(),
        );
        assert_eq!(list.removed, [Removed { id: "work".into(), name: "work".into() }]);
    }

    #[test]
    fn schedules_that_cant_be_read_refuse_a_start_over() {
        let kv = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
        };
        let stored = r#"[{"account":"night"}]"#;
        assert_eq!(schedules_in(&kv(&[(SCHEDULES_KEY, stored)])), Ok(Some(stored.to_owned())));
        assert_eq!(schedules_in(&kv(&[])), Ok(None), "no schedules: none named");
        // The storage was there but couldn't be read this load.
        let unread = kv(&[(crate::plugins::config::KV_UNREADABLE, "unread 1: busy")]);
        assert_eq!(schedules_in(&unread), Err(UNREAD_SCHEDULES.to_owned()));
    }

    /// What the provider publishes once it has `list` on its disk: its
    /// revision moved on, with a challenge.
    fn as_published(list: &Handshake) -> Handshake {
        Handshake {
            revision: list.revision + 1,
            challenge: "0123456789abcdef0123".into(),
            ..list.clone()
        }
    }

    /// Hold `p` (`hold`), recover it with `recover`, then publish the
    /// list the provider took: the hold lifts only then, and `account`
    /// runs.
    fn lifts(
        p: &str,
        hold: impl FnOnce(&mut gpui::TestAppContext),
        recover: impl FnOnce(&mut App) -> Result<(), String>,
        account: &str,
    ) {
        let mut app = gpui::TestAppContext::single();
        super::super::forget_for_test(p);
        super::super::fake_acks_for_test(Some(false));
        hold(&mut app);
        assert!(reason(p).is_some(), "held");
        REPLACED.with_borrow_mut(|r| *r = Some(Ok(Vec::new())));
        app.update(|cx| recover(cx)).unwrap();
        let replaced = REPLACED.with_borrow_mut(Option::take).unwrap().unwrap();
        assert_eq!(replaced.len(), 1);
        assert!(reason(p).is_some(), "still held until the provider publishes it");
        let published = as_published(&replaced[0]);
        let ack = super::super::publish(p, None, Some(published.clone())).expect("taken");
        // Published again before its ack (a model refresh does): still the
        // list the user confirmed, so its ack goes on.
        assert!(super::super::publish(p, None, Some(published)).is_none());
        assert!(super::super::live().contains_key(p), "not held again");
        app.update(|cx| super::super::send_ack(ack, cx));
        app.run_until_parked();
        assert_eq!(reason(p), None, "the hold lifted");
        assert!(matches!(
            super::super::admission_at(p, account, None),
            super::super::Admission::Ready(Some(_))
        ));
        super::super::fake_acks_for_test(None);
        super::super::forget_for_test(p);
    }

    fn acked(app: &mut gpui::TestAppContext, p: &str, shake: Handshake) {
        let ack = super::super::publish(p, None, Some(shake)).unwrap();
        app.update(|cx| super::super::send_ack(ack, cx));
        app.run_until_parked();
    }

    fn two(revision: u64) -> Handshake {
        super::super::handshake_for_test(revision, MAIN, &[(MAIN, "Main"), ("work", "Work")])
    }

    #[test]
    fn restoring_a_list_that_forgot_accounts_lifts_its_hold() {
        let p = "test.accounts.lift-unknown";
        lifts(
            p,
            |app| {
                acked(app, p, two(1));
                // Forgot them: used no more.
                let forgot = super::super::handshake_for_test(2, MAIN, &[(MAIN, "Main")]);
                assert!(
                    super::super::publish(p, None, Some(Handshake { used: false, ..forgot }))
                        .is_none()
                );
                assert_eq!(reason(p), Some("unknown"));
            },
            |cx| restore(p, 1, cx),
            "work",
        );
    }

    #[test]
    fn restoring_after_lost_storage_lifts_its_hold() {
        let p = "test.accounts.lift-lost";
        lifts(
            p,
            |app| {
                acked(app, p, two(1));
                let mut lost = two(1);
                lost.lost = true;
                lost.list[0].dir = "/tmp/hal-accounts-test/elsewhere".into();
                assert!(super::super::publish(p, None, Some(lost)).is_none());
                assert_eq!(reason(p), Some("lost"));
            },
            |cx| restore(p, 1, cx),
            "work",
        );
    }

    /// A known list whose main was removed (Work replaced it): its lost
    /// storage has no main folder to check, and restoring it still lifts.
    #[test]
    fn restoring_a_list_without_main_lifts_its_hold() {
        let p = "test.accounts.lift-no-main";
        let without_main = || {
            let mut list = super::super::handshake_for_test(1, "work", &[("work", "Work")]);
            list.used = true;
            list.removed.push(Removed { id: MAIN.into(), name: "Main".into() });
            list
        };
        lifts(
            p,
            |app| {
                acked(app, p, without_main());
                let lost = Handshake { lost: true, ..without_main() };
                assert!(super::super::publish(p, None, Some(lost)).is_none());
                assert_eq!(reason(p), Some("lost"));
            },
            |cx| restore(p, 1, cx),
            "work",
        );
    }

    /// Start over over a record whose Main was removed brings Main back:
    /// that list, published again before its ack, isn't a revival.
    #[test]
    fn starting_over_where_main_was_removed_lifts_its_hold() {
        let p = "test.accounts.lift-reset-no-main";
        let without_main = || {
            let mut list = super::super::handshake_for_test(1, "work", &[("work", "Work")]);
            list.used = true;
            list.removed.push(Removed { id: MAIN.into(), name: "Main".into() });
            list
        };
        lifts(
            p,
            |app| {
                acked(app, p, without_main());
                let lost = Handshake { lost: true, ..without_main() };
                assert!(super::super::publish(p, None, Some(lost)).is_none());
            },
            |cx| reset(p, "/tmp/hal-accounts-test/main", &BTreeSet::new(), cx),
            MAIN,
        );
    }

    #[test]
    fn starting_over_after_lost_storage_with_no_main_known_lifts_its_hold() {
        let p = "test.accounts.lift-lost-unknown";
        lifts(
            p,
            |_| {
                let lost = Handshake { lost: true, ..two(1) };
                assert!(super::super::publish(p, None, Some(lost)).is_none());
                assert_eq!(reason(p), Some("lost"));
            },
            |cx| reset(p, "/tmp/hal-accounts-test/main", &BTreeSet::from(["work".to_owned()]), cx),
            MAIN,
        );
    }

    #[test]
    fn starting_over_with_the_record_missing_lifts_its_hold() {
        let p = "test.accounts.lift-missing";
        lifts(
            p,
            |_| {
                super::super::lists_missing().insert(p.to_owned());
                let fresh = super::super::handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
                assert!(
                    super::super::publish(p, None, Some(Handshake { used: false, ..fresh }))
                        .is_none()
                );
                assert_eq!(reason(p), Some("missing"));
            },
            |cx| reset(p, "/tmp/hal-accounts-test/main", &BTreeSet::new(), cx),
            MAIN,
        );
    }

    /// The provider refuses the list (or can't keep it on disk, and
    /// publishes what it had): the hold stays.
    #[test]
    fn a_recovery_the_provider_doesnt_keep_leaves_the_hold() {
        let p = "test.accounts.lift-refused";
        let mut app = gpui::TestAppContext::single();
        super::super::forget_for_test(p);
        super::super::fake_acks_for_test(Some(false));
        let lost = Handshake { lost: true, ..two(1) };
        assert!(super::super::publish(p, None, Some(lost.clone())).is_none());
        REPLACED.with_borrow_mut(|r| *r = Some(Err("its storage can't be written".into())));
        let got = app.update(|cx| reset(p, "/tmp/hal-accounts-test/main", &BTreeSet::new(), cx));
        assert!(got.is_err());
        assert_eq!(reason(p), Some("lost"));
        assert!(super::super::recovering().get(p).is_none());
        // Kept, but its write failed: it publishes its old list again.
        REPLACED.with_borrow_mut(|r| *r = Some(Ok(Vec::new())));
        app.update(|cx| reset(p, "/tmp/hal-accounts-test/main", &BTreeSet::new(), cx)).unwrap();
        assert!(super::super::publish(p, None, Some(lost)).is_none());
        assert_eq!(reason(p), Some("lost"), "still held");
        REPLACED.with_borrow_mut(|r| *r = None);
        super::super::fake_acks_for_test(None);
        super::super::forget_for_test(p);
        let _ = &mut app;
    }

    /// While a held provider's recovery waits, only the list the user
    /// confirmed lifts the hold: another it publishes (one it would take
    /// otherwise) keeps it held. Once the provider says it couldn't keep
    /// the list, nothing lifts it but a new recovery.
    #[test]
    fn only_the_confirmed_list_lifts_a_pending_recovery() {
        let p = "test.accounts.lift-bound";
        let mut app = gpui::TestAppContext::single();
        super::super::forget_for_test(p);
        super::super::fake_acks_for_test(Some(false));
        acked(&mut app, p, two(1));
        let forgot = super::super::handshake_for_test(2, MAIN, &[(MAIN, "Main")]);
        assert!(super::super::publish(p, None, Some(forgot)).is_none());
        assert_eq!(reason(p), Some("unknown"));
        REPLACED.with_borrow_mut(|r| *r = Some(Ok(Vec::new())));
        app.update(|cx| restore(p, 1, cx)).unwrap();
        let replaced = REPLACED.with_borrow_mut(Option::take).unwrap().unwrap();
        // Another list, one an ordinary publication would take: held.
        let mut other = two(7);
        other.default = "work".into();
        assert!(super::super::publish(p, None, Some(other)).is_none());
        assert_eq!(reason(p), Some("unknown"));
        // The same accounts with another sign-in: not what was confirmed.
        let mut signed = as_published(&replaced[0]);
        signed.list[1].env_auth = !signed.list[1].env_auth;
        assert!(super::super::publish(p, None, Some(signed)).is_none());
        assert_eq!(reason(p), Some("changed"), "Work signing in another way is another login");
        // The provider couldn't keep it: the recovery is over, still held.
        super::super::recovery_unkept(p);
        assert!(!super::super::recovery_pending(p));
        assert!(reason(p).is_some());
        REPLACED.with_borrow_mut(|r| *r = None);
        super::super::fake_acks_for_test(None);
        super::super::forget_for_test(p);
    }

    /// A list removed an account since the one shown: restoring it would
    /// bring that account back on whatever login its folder has now.
    #[test]
    fn restore_never_brings_back_an_account_removed_since() {
        let p = "test.accounts.restore-revives";
        let mut app = gpui::TestAppContext::single();
        super::super::forget_for_test(p);
        super::super::fake_acks_for_test(Some(false));
        acked(&mut app, p, two(1));
        // Work removed later, in a list never taken in (it's the last one).
        let mut gone = super::super::handshake_for_test(2, MAIN, &[(MAIN, "Main")]);
        gone.used = true;
        gone.removed = vec![Removed { id: "work".into(), name: "Work".into() }];
        super::super::last().insert(p.to_owned(), gone);
        super::super::unknown().insert(p.to_owned());
        REPLACED.with_borrow_mut(|r| *r = Some(Ok(Vec::new())));
        let got = app.update(|cx| restore(p, 1, cx));
        assert!(got.unwrap_err().contains("removed since"));
        // Starting over keeps it removed, by its name.
        app.update(|cx| reset(p, "/tmp/hal-accounts-test/main", &BTreeSet::new(), cx)).unwrap();
        let replaced = REPLACED.with_borrow_mut(Option::take).unwrap().unwrap();
        assert_eq!(replaced[0].removed, [Removed { id: "work".into(), name: "Work".into() }]);
        super::super::fake_acks_for_test(None);
        super::super::forget_for_test(p);
    }

    /// Main's folder changes in Settings only while it's the only account,
    /// and nothing is held.
    #[test]
    fn mains_folder_moves_only_while_its_alone() {
        let p = "test.accounts.main-folder";
        let mut app = gpui::TestAppContext::single();
        super::super::forget_for_test(p);
        super::super::fake_acks_for_test(Some(false));
        acked(&mut app, p, super::super::handshake_for_test(1, MAIN, &[(MAIN, "Main")]));
        REPLACED.with_borrow_mut(|r| *r = Some(Ok(Vec::new())));
        app.update(|cx| main_folder(p, "/tmp/hal-accounts-test/other", cx)).unwrap();
        let replaced =
            REPLACED.with_borrow_mut(|r| r.as_mut().unwrap().as_mut().unwrap().pop()).unwrap();
        assert_eq!(replaced.list[0].dir, "/tmp/hal-accounts-test/other");
        assert_eq!(replaced.revision, 2);
        let ack = super::super::publish(p, None, Some(as_published(&replaced))).unwrap();
        // Published again before its ack (a model refresh does): still the
        // move the user confirmed, not held.
        assert!(super::super::publish(p, None, Some(as_published(&replaced))).is_none());
        assert!(!super::super::is_held(p), "not held as a move");
        assert!(super::super::live().contains_key(p));
        app.update(|cx| super::super::send_ack(ack, cx));
        app.run_until_parked();
        assert_eq!(super::super::trusted()[p].list[0].dir, "/tmp/hal-accounts-test/other");
        // Main moved, nothing else: accounts still weren't used, so its
        // threads resume as they did (no strict folder ownership).
        assert!(!replaced.used && !super::super::accounts_used(p));
        // Moving Main any other way isn't taken (§4).
        assert!(super::super::publish(p, None, Some(two(5))).is_none());
        let mut stays = two(5);
        stays.list[0].dir = "/tmp/hal-accounts-test/other".into();
        super::super::forget_for_test(p);
        super::super::fake_acks_for_test(Some(false));
        acked(&mut app, p, stays);
        let got = app.update(|cx| main_folder(p, "/tmp/hal-accounts-test/x", cx));
        assert!(got.unwrap_err().contains("only account"));
        REPLACED.with_borrow_mut(|r| *r = None);
        super::super::fake_acks_for_test(None);
        super::super::forget_for_test(p);
    }

    #[test]
    fn a_held_provider_shows_what_the_app_knew() {
        let provider = "test.accounts.recovery";
        assert!(recovery(provider).is_none(), "nothing held");
        let known =
            super::super::handshake_for_test(3, "main", &[("main", "Main"), ("work", "Work")]);
        super::super::trusted().insert(provider.to_owned(), known);
        super::super::unknown().insert(provider.to_owned());
        let shown = recovery(provider).unwrap();
        assert_eq!(shown["reason"], "unknown");
        assert_eq!(shown["known"]["revision"], 3);
        assert_eq!(shown["known"]["list"][1]["dir"], "/tmp/hal-accounts-test/work");
        super::super::lost_storage().insert(provider.to_owned());
        assert_eq!(recovery(provider).unwrap()["reason"], "lost");
        assert!(recovery("hal.antigravity").is_none(), "keeps no accounts");
        super::super::forget_for_test(provider);
    }
}
