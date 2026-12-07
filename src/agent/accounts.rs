//! Provider accounts (docs/design/provider-accounts.md): the live handshake
//! each provider with accounts publishes, the host's ack, and what the rest
//! of the app asks of it.
//!
//! An account is one CLI config folder. The provider owns its list (its own
//! kv storage) and publishes it in its private `agent-provide` JSON
//! ([`Handshake`]), with a challenge made fresh on each load. The host acks
//! a revision with that challenge (`provider.accounts-ack`, which nobody else
//! may call), after it has made the store's downgrade guard durable
//! (`requires:accounts`, with the list itself) for any revision that needs
//! it. The provider enables an account, and starts on it, only once its
//! revision is acked.
//!
//! Threads bind to an account id (`Thread::account`); a provider resolves
//! the folder from its own list. Folders here are only for the host's own
//! work on the built-ins' sessions (copying a transcript) and for checking
//! that no two accounts share one, never for a launch.
//!
//! What must survive a restart: the store's guard (whether accounts were
//! ever used), and each provider's last list, in a file of its own beside
//! the store ([`lists`]), since `hal query` reads every table in it
//! ([`restore`]). Nothing here reads "not published yet" as "not used".
//!
//! None of this is shown to other plugins: [`super::plugins::provide`] takes
//! the handshake out of the description it keeps.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use gpui::{App, AppContext as _};
use serde::{Deserialize, Serialize};

mod lists;

/// Every provider's first account: the folder it used before accounts.
/// Saved choices and old threads without an account mean it.
pub const MAIN: &str = "main";

/// The handshake format this host knows ([`Handshake::api`]).
pub const API: u32 = 1;

/// The private method the host acks a handshake with (`[challenge,
/// revision]`): reserved, so no plugin, thread or paired computer reaches it
/// (`registry::HOST_ONLY_PROVIDER_METHODS`).
pub const ACK: &str = "provider.accounts-ack";

/// Providers whose threads bind to an account. Their rows from before
/// accounts bind to [`MAIN`]; other providers' rows get none.
pub const PROVIDERS: [&str; 2] = [super::CLAUDE, CODEX];

const CODEX: &str = "hal.codex";

/// Whether threads on `provider` bind to an account.
pub fn keeps_accounts(provider: &str) -> bool {
    PROVIDERS.contains(&provider) || (cfg!(test) && provider.starts_with(TEST_PREFIX))
}

/// Providers the tests make up keep accounts too, each test its own, so
/// tests running at once don't share the live lists.
const TEST_PREFIX: &str = "test.accounts.";

/// The longest wait between two tries at a guard write or an ack that
/// failed ([`retry`]).
const MAX_RETRY: Duration = Duration::from_secs(60);

/// A provider's accounts, as its loaded instance publishes them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Handshake {
    pub api: u32,
    /// Moves on with every change to the list or the default.
    pub revision: u64,
    /// The account a model without one runs on, where the resolution rule
    /// asks for the current default.
    pub default: String,
    /// Fresh on each load: the ack must name it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub challenge: String,
    /// More than one account has ever existed (never cleared).
    pub used: bool,
    pub list: Vec<Account>,
    /// Removed accounts: their ids are never used again.
    pub removed: Vec<Removed>,
    /// The provider had accounts but can't read its list now: it lists
    /// none, runs nothing, and the host holds its starts ([`unknown`])
    /// and keeps what it had of its list.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unusable: bool,
    /// The provider's storage couldn't be read at this load: the list is
    /// one it rebuilt from nothing. Taken only where main's folder is the
    /// one the host knew, or it knew none ([`publish`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lost: bool,
}

/// One account ([`Handshake::list`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub initials: String,
    /// Its config folder, absolute; empty for the folder the app's
    /// environment names (`main` only).
    pub dir: String,
    pub env_auth: bool,
}

/// A removed account ([`Handshake::removed`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Removed {
    pub id: String,
    pub name: String,
}

impl Handshake {
    /// Whether more than one account has ever existed in it.
    fn used(&self) -> bool {
        self.used || self.list.len() > 1 || !self.removed.is_empty()
    }

    /// Whether acking it needs the store's downgrade guard first: it has a
    /// second account (now or ever), or a default other than `main`, so a
    /// binding other than `main` can follow.
    fn needs_guard(&self) -> bool {
        self.used() || self.default != MAIN
    }

    /// Why it can't be taken, if it can't.
    fn check(&self) -> Result<(), String> {
        if self.api != API {
            return Err(format!("accounts format {} (this app knows {API})", self.api));
        }
        if self.challenge.len() < 16 {
            return Err("no challenge".into());
        }
        let mut seen = std::collections::HashSet::new();
        for id in self
            .list
            .iter()
            .map(|a| a.id.as_str())
            .chain(self.removed.iter().map(|r| r.id.as_str()))
        {
            if !valid_id(id) {
                return Err(format!("“{id}” isn't an account id"));
            }
            if !seen.insert(id) {
                return Err(format!("“{id}” is listed twice"));
            }
        }
        if !self.list.iter().any(|a| a.id == self.default) {
            return Err(format!("the default “{}” isn't listed", self.default));
        }
        if !self.list.iter().any(|a| a.id == MAIN) && !self.removed.iter().any(|r| r.id == MAIN) {
            return Err("there's no main account".into());
        }
        Ok(())
    }

    fn account(&self, id: &str) -> Option<&Account> {
        self.list.iter().find(|a| a.id == id)
    }

    /// Its folders, by account, as [`check_folders`] takes them.
    fn folders(&self, plugin: &str) -> Vec<(String, PathBuf)> {
        self.list.iter().filter_map(|a| Some((a.id.clone(), folder(plugin, &a.dir)?))).collect()
    }
}

/// `[a-z0-9][a-z0-9-]{0,31}`.
pub fn valid_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_lowercase() | bytes[0].is_ascii_digit()
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Guard writes or acks that fail in a row before the user hears of it
/// (once per load).
const TELL_AFTER: u32 = 3;

/// A provider's handshake and how far the host is with it.
#[derive(Debug)]
struct Live {
    shake: Handshake,
    /// Its publication's number ([`PUBLICATIONS`]).
    publication: u64,
    /// The plugin instance that published it (`HostState::serial`): what
    /// it acked counts only while that instance is the one serving.
    serial: Option<u64>,
    /// The handshake last acked for this load: only its accounts start
    /// anything, at its revision, while a newer one waits for its ack.
    acked: Option<Handshake>,
    /// The revision an ack is on its way for.
    acking: Option<u64>,
    /// Guard writes or acks that failed in a row ([`retry`]'s backoff).
    failures: u32,
    /// The user was told this load's acks keep failing.
    told: bool,
}

/// A registry of this module's: one for the app, and one per test thread
/// in tests, so tests running at once can publish for the same provider.
macro_rules! registry {
    ($(#[$doc:meta])* $name:ident: $ty:ty) => {
        $(#[$doc])*
        fn $name() -> MutexGuard<'static, $ty> {
            #[cfg(not(test))]
            {
                static CELL: std::sync::LazyLock<Mutex<$ty>> =
                    std::sync::LazyLock::new(Default::default);
                lock(&CELL)
            }
            #[cfg(test)]
            {
                thread_local! {
                    static CELL: &'static Mutex<$ty> = Box::leak(Box::default());
                }
                lock(CELL.with(|cell| *cell))
            }
        }
    };
}

registry!(
    /// The live handshakes, by provider.
    live: BTreeMap<String, Live>
);

registry!(
    /// Each provider's last handshake, without its challenge: from the
    /// store at launch ([`restore`]), then from each publication, and kept
    /// after the live one is cleared (an older build replaced the
    /// provider). Names for the accounts threads are bound to, whether
    /// accounts were ever used, and the folders to check a compatibility
    /// start against.
    last: BTreeMap<String, Handshake>
);

registry!(
    /// Accounts whose folder is another account's, by the last check
    /// ([`check_folders`]), by provider: (account, the one it shares with).
    /// They hold their starts until that's resolved (§1).
    colliding: BTreeMap<String, BTreeMap<String, String>>
);

registry!(
    /// Providers whose restored list's folders haven't been checked yet
    /// ([`init`]): a compatibility start, and who owns a folder, wait for
    /// that. Cleared only when a check's results are in: the launch
    /// check's, or an acked list's ([`deliver_ack`]), never by a
    /// publication alone.
    unchecked: BTreeSet<String>
);

registry!(
    /// The store's downgrade guard is durable: found at launch, or written
    /// this run.
    guard_state: bool
);

registry!(
    /// Providers whose accounts aren't known: the store's guard says
    /// accounts were used, but their lists weren't found with it (a backup
    /// restored without `accounts.json`, or one that can't be read), or
    /// the provider's own publication was refused ([`publish`]). Their
    /// folder could be any account's login, so nothing starts on them
    /// until the provider's own list is acked ([`deliver_ack`]).
    unknown: BTreeSet<String>
);

registry!(
    /// Providers whose storage was lost and whose rebuilt main named
    /// another folder than the host knew ([`publish`]): until a list of
    /// theirs naming main's known folder again is acked ([`deliver_ack`];
    /// or the user recovers it, #466), main is held, whatever later loads
    /// of a file written since say.
    lost_storage: BTreeSet<String>
);

registry!(
    /// Providers whose lists weren't found under the store's guard at
    /// launch ([`restore_lists`]): accounts were used, maybe theirs, so a
    /// list that says they never were isn't taken ([`publish`]). Unlike
    /// [`unknown`], a hold of a publication's own doesn't add to it.
    lists_missing: BTreeSet<String>
);

registry!(
    /// Each provider's last list the host took in: acked, or kept on disk
    /// at launch. Who owns a folder is decided from it alone
    /// ([`owner_of_folder`]).
    trusted: BTreeMap<String, Handshake>
);

registry!(
    /// Each provider's accounts' folders with links resolved, by the last
    /// check ([`resolve`]: an ack's, or the one at launch): which spellings
    /// name one folder.
    real_folders: BTreeMap<String, Vec<(String, PathBuf)>>
);

registry!(
    /// Each provider's accounts that the host took in: from an ack, or the
    /// list on disk at launch. An account that shares its folder with
    /// another is held when both were (a folder moved); one that wasn't
    /// arrives on another's login, and its list isn't acked.
    known: BTreeMap<String, BTreeSet<String>>
);

fn lock<T>(mutex: &'static Mutex<T>) -> MutexGuard<'static, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The store's downgrade guard is durable: written for an import waiting
/// for its folder's account, before its row (`import::create`).
pub fn guard_written() {
    *guard_state() = true;
}

/// Whether the store's downgrade guard is durable: only then may a binding
/// other than `main` be kept (§7 "The guard marker comes first").
pub fn guarded() -> bool {
    *guard_state()
}

/// What was kept at launch ([`crate::store::database::initialize`]):
/// whether the store's guard is set, and the providers' last lists from
/// the file in `data_dir` ([`lists`]). Before any provider publishes, these
/// answer [`accounts_used`], [`check_named`] and a compatibility start's
/// folder check.
pub fn restore(guarded: bool, data_dir: &Path) {
    let path = lists::path_in(data_dir);
    let kept = lists::read(&path).unwrap_or_else(|err| {
        log!("[accounts] the last account lists can't be read: {err:#}");
        None
    });
    lists::use_path(path);
    restore_lists(guarded, kept);
}

/// [`restore`], with the lists read (`None`: no file, or one that can't be
/// read). A guarded store without them leaves every provider's accounts
/// unknown ([`unknown`]).
fn restore_lists(guarded: bool, kept: Option<BTreeMap<String, lists::Entry>>) {
    if guarded && kept.is_none() {
        log!("[accounts] the account lists weren't found: starts wait for each provider's own");
        unknown().extend(PROVIDERS.iter().map(|p| (*p).to_owned()));
        lists_missing().extend(PROVIDERS.iter().map(|p| (*p).to_owned()));
    }
    let kept = kept.unwrap_or_default();
    *guard_state() = guarded;
    let mut last = last();
    let mut unchecked = unchecked();
    let mut known = known();
    for (provider, entry) in kept.into_iter().filter(|(p, _)| keeps_accounts(p)) {
        lists::seen(&provider, &entry);
        if entry.shake.list.len() > 1 {
            unchecked.insert(provider.clone());
        }
        known
            .entry(provider.clone())
            .or_default()
            .extend(entry.shake.list.iter().map(|a| a.id.clone()));
        trusted().insert(provider.clone(), entry.shake.clone());
        last.entry(provider).or_insert(entry.shake);
    }
}

/// Check the restored lists' folders off the main thread (§1: `main`
/// follows the environment, so it can land on another account's folder at
/// a launch). Call once, at startup.
#[expect(
    clippy::needless_collect,
    reason = "copied out so `unchecked` isn't held while `last` is taken"
)]
pub fn init(cx: &mut App) {
    let waiting: Vec<String> = unchecked().iter().cloned().collect();
    let pending: Vec<(String, Vec<(String, PathBuf)>)> = {
        let last = last();
        waiting.into_iter().filter_map(|p| Some((p.clone(), last.get(&p)?.folders(&p)))).collect()
    };
    if pending.is_empty() {
        return;
    }
    let work = cx.background_spawn(async move {
        pending.into_iter().map(|(p, folders)| (p, resolve(&folders))).collect::<Vec<_>>()
    });
    cx.spawn(async move |cx| {
        let checked = work.await;
        cx.update(|cx| {
            for (provider, reals) in checked {
                launch_checked(provider, reals);
            }
            crate::app_state::providers_changed(cx);
        });
    })
    .detach();
}

/// The launch check of `provider`'s restored list found these real
/// folders: they stand, unless an acked list's check is in since (newer,
/// and it cleared `unchecked`).
fn launch_checked(provider: String, reals: Vec<(String, PathBuf)>) {
    if unchecked().remove(&provider) {
        set_colliding(&provider, collisions(&reals));
        real_folders().insert(provider, reals);
    }
}

fn set_colliding(provider: &str, found: BTreeMap<String, String>) {
    let mut colliding = colliding();
    if found.is_empty() {
        colliding.remove(provider);
    } else {
        colliding.insert(provider.to_owned(), found);
    }
}

/// An ack the host owes a provider ([`publish`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ack {
    pub plugin: String,
    pub challenge: String,
    pub revision: u64,
    /// The store's downgrade guard must be durable first, with
    /// [`Ack::kept`].
    pub guard: bool,
    /// The list to keep on disk with the guard ([`lists`]).
    kept: lists::Entry,
    /// The folders to check for two accounts on one folder.
    pub folders: Vec<(String, PathBuf)>,
    /// The accounts the host took in before ([`known`]).
    known: BTreeSet<String>,
    /// The provider's accounts weren't known ([`unknown`]): a shared folder
    /// can't be blamed on either account.
    unknown: bool,
}

/// `plugin`'s instance `serial` said what it offers: its handshake, or none
/// (an older build, or a provider without accounts), which clears the one
/// it had. The ack it's owed, if any: hand it to [`send_ack`].
pub fn publish(plugin: &str, serial: Option<u64>, shake: Option<Handshake>) -> Option<Ack> {
    // What the host knows says accounts were used (a list it took in, or
    // the store's guard with no lists to say whose): a list that says they
    // never were lost its record (its storage was reset or couldn't be
    // read), and whose login its folder is isn't known. Each copied out
    // alone.
    let had_accounts = lists_missing().contains(plugin)
        || trusted().get(plugin).is_some_and(Handshake::used)
        || last().get(plugin).is_some_and(Handshake::used);
    // Main's folder as the host knew it: a list rebuilt from lost storage
    // that names another would run main on another login.
    let main_of = |s: &Handshake| s.account(MAIN).and_then(|a| folder(plugin, &a.dir));
    let trusted_main = trusted().get(plugin).and_then(main_of);
    let known_main = trusted_main.or_else(|| last().get(plugin).and_then(main_of));
    let was_lost = lost_storage().contains(plugin);
    let mut live = live();
    let Some(shake) = shake else {
        live.remove(plugin);
        return None;
    };
    if !keeps_accounts(plugin) {
        // Only Claude Code and Codex bind threads to accounts: anyone
        // else's list would only impose the store's guard.
        plugin_log!(plugin, "[accounts] {plugin} isn't a provider with accounts: ignored");
        return None;
    }
    // Lost storage, this load's or one's since that wasn't recovered:
    // main is taken only on the folder the host knew.
    let main_moved = known_main.is_some_and(|known| main_of(&shake) != Some(known));
    let lost = (shake.lost || was_lost) && main_moved;
    let forgot = !shake.unusable && ((had_accounts && !shake.used()) || lost);
    if shake.unusable || forgot {
        let why = if forgot {
            "lists none of the accounts it had, or main on another folder after its storage was lost"
        } else {
            "can't read its accounts"
        };
        plugin_log!(plugin, "[accounts] {plugin} {why}: its starts wait");
        live.remove(plugin);
        drop(live);
        unknown().insert(plugin.to_owned());
        if lost {
            lost_storage().insert(plugin.to_owned());
        }
        return None;
    }
    if let Err(err) = shake.check() {
        plugin_log!(plugin, "[accounts] {plugin}'s accounts aren't usable: {err}");
        live.remove(plugin);
        return None;
    }
    // The launch check stays outstanding (`unchecked`) until its own
    // results, or an acked list's, are in.
    last().insert(plugin.to_owned(), Handshake { challenge: String::new(), ..shake.clone() });
    let publication = lists::next_publication();
    let entry = match live.get_mut(plugin) {
        // The same load: what it acked still stands.
        Some(entry) if entry.shake.challenge == shake.challenge && entry.serial == serial => {
            entry.shake = shake;
            entry.publication = publication;
            entry
        }
        // A new load (or none before): nothing of it is acked yet.
        _ => {
            let fresh = Live {
                shake,
                publication,
                serial,
                acked: None,
                acking: None,
                failures: 0,
                told: false,
            };
            live.insert(plugin.to_owned(), fresh);
            live.get_mut(plugin)?
        }
    };
    let revision = entry.shake.revision;
    if entry.acked.as_ref().is_some_and(|a| a.revision == revision)
        || entry.acking == Some(revision)
    {
        return None;
    }
    entry.acking = Some(revision);
    Some(owed(plugin, entry))
}

/// The ack `entry`'s current revision is owed.
fn owed(plugin: &str, entry: &Live) -> Ack {
    Ack {
        plugin: plugin.to_owned(),
        challenge: entry.shake.challenge.clone(),
        revision: entry.shake.revision,
        guard: entry.shake.needs_guard(),
        kept: lists::Entry {
            publication: entry.publication,
            shake: Handshake { challenge: String::new(), ..entry.shake.clone() },
        },
        folders: entry.shake.folders(plugin),
        known: known().get(plugin).cloned().unwrap_or_default(),
        unknown: unknown().contains(plugin),
    }
}

/// The folder an account's `dir` names: `~/` expanded, and empty meaning
/// the one the app's environment names.
fn folder(plugin: &str, dir: &str) -> Option<PathBuf> {
    let home = || std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    if dir.is_empty() {
        return match plugin {
            super::CLAUDE => Some(crate::claude::config_dir::default_dir()),
            CODEX => Some(
                std::env::var_os("CODEX_HOME")
                    .filter(|v| !v.is_empty())
                    .map_or_else(|| home().join(".codex"), PathBuf::from),
            ),
            _ => None,
        };
    }
    let path = match dir.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None => PathBuf::from(dir),
    };
    path.is_absolute().then_some(path)
}

/// The accounts whose folder is another's, symlinks resolved, each with
/// the account it shares it with: `main` when it's one of them (it follows
/// the environment, so it's the one that moved), else both. Reads the
/// filesystem: call it off the main thread.
#[cfg(test)]
fn check_folders(folders: &[(String, PathBuf)]) -> BTreeMap<String, String> {
    collisions(&resolve(folders))
}

/// `folders` with links resolved (as they are when they can't be). Reads
/// the filesystem: never on the main thread.
fn resolve(folders: &[(String, PathBuf)]) -> Vec<(String, PathBuf)> {
    folders
        .iter()
        .map(|(id, p)| (id.clone(), std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())))
        .collect()
}

/// [`check_folders`], from folders [`resolve`]d.
fn collisions(real: &[(String, PathBuf)]) -> BTreeMap<String, String> {
    let real: Vec<(&str, &PathBuf)> = real.iter().map(|(id, p)| (id.as_str(), p)).collect();
    let mut found = BTreeMap::new();
    for (i, (a, path)) in real.iter().enumerate() {
        for (b, other) in &real[i + 1..] {
            if path != other {
                continue;
            }
            for (held, with) in [(a, b), (b, a)] {
                // Main yields to the account that owns the folder; two
                // others both hold.
                if *with == MAIN && *held != MAIN {
                    continue;
                }
                found.entry((*held).to_owned()).or_insert_with(|| (*with).to_owned());
            }
        }
    }
    found
}

/// Add an account named `name` on the folder `dir` to `provider`, for the
/// user's own action in Settings: the folder must exist, and be no other
/// account's, links resolved (off the main thread), before the provider
/// hears of it; it's given the folder's real path. The provider's answer:
/// the new account's id. The ack checks the list again ([`send_ack`]).
pub fn add_account(
    provider: &str,
    name: String,
    dir: String,
    cx: &mut App,
) -> gpui::Task<Result<String, String>> {
    let taken = live().get(provider).map(|l| l.shake.folders(provider)).unwrap_or_default();
    let names: BTreeMap<String, String> =
        taken.iter().map(|(id, _)| (id.clone(), display(provider, id).0)).collect();
    let provider = provider.to_owned();
    let vetted = cx.background_spawn(async move { vet_folder(&dir, &taken, &names) });
    cx.spawn(async move |cx| {
        let dir = vetted.await?;
        // `hal_sdk::agent::ACCOUNTS_CHANGE`, which only the host may call.
        let args = ["add".to_owned(), name, dir];
        cx.update(|cx| {
            crate::plugins::registry::call_as_host(&provider, "provider.accounts-change", &args, cx)
        })
    })
}

/// The real path of `dir` for a new account, if it can be one: an existing
/// folder that isn't one of `taken`'s (accounts and their folders), links
/// resolved. Reads the filesystem: never on the main thread.
fn vet_folder(
    dir: &str,
    taken: &[(String, PathBuf)],
    names: &BTreeMap<String, String>,
) -> Result<String, String> {
    let path = Path::new(dir.trim());
    if !path.is_absolute() {
        return Err("Choose the account's folder by its full path.".into());
    }
    let real = std::fs::canonicalize(path)
        .map_err(|err| format!("{} can't be used: {err}", path.display()))?;
    if !real.is_dir() {
        return Err(format!("{} isn't a folder.", path.display()));
    }
    for (id, other) in taken {
        if std::fs::canonicalize(other).unwrap_or_else(|_| other.clone()) == real {
            let name = names.get(id).map_or(id.as_str(), String::as_str);
            return Err(format!("That's the {name} account's folder."));
        }
    }
    real.into_os_string()
        .into_string()
        .map_err(|raw| format!("{}: that folder's name can't be used.", raw.to_string_lossy()))
}

/// Make the store's downgrade guard durable if `ack` needs it, check the
/// folders, then ack it, off the main thread up to the ack itself. A
/// failure leaves it unacked and tries again later ([`retry`]); what was
/// acked before keeps running meanwhile.
pub fn send_ack(ack: Ack, cx: &mut App) {
    let work = cx.background_spawn(async move {
        let reals = resolve(&ack.folders);
        let collides = collisions(&reals);
        if let Some((new, with)) = arrived_on_another(&collides, &ack.known) {
            return (ack, Err(Refused::Shares(new, with)));
        }
        let guarded = guard(&ack);
        (ack, guarded.map(|()| (collides, reals)).map_err(Refused::Guard))
    });
    cx.spawn(async move |cx| {
        let (ack, result) = work.await;
        cx.update(|cx| match result {
            Ok((collides, reals)) => {
                if ack.guard {
                    *guard_state() = true;
                }
                deliver_ack(&ack, collides, reals, cx);
            }
            Err(Refused::Guard(err)) => {
                log!("[accounts] couldn't mark the store as needing accounts: {err:#}");
                failed(&ack, &format!("The app couldn't save its account list: {err:#}"), cx);
            }
            Err(Refused::Shares(new, with)) => shares(&ack, &new, &with, cx),
        });
    })
    .detach();
}

/// Why an ack wasn't sent.
enum Refused {
    /// The guard or the list couldn't be written.
    Guard(anyhow::Error),
    /// A new account's folder is another's: (the new one, the other).
    Shares(String, String),
}

/// The first account in `collides` the host hadn't taken in (`known`),
/// with the one whose folder it has: an account added onto another's
/// folder, which would start on that one's login. Two known accounts that
/// share one now moved there (`main` follows the environment) and are only
/// held.
fn arrived_on_another(
    collides: &BTreeMap<String, String>,
    known: &BTreeSet<String>,
) -> Option<(String, String)> {
    collides.iter().find_map(|(a, b)| {
        let new = [a, b].into_iter().find(|id| *id != MAIN && !known.contains(*id))?;
        let other = if new == a { b } else { a };
        Some((new.clone(), other.clone()))
    })
}

/// `ack`'s list adds an account on another's folder: it isn't acked, now
/// or on a retry, so the new account never runs; what was acked before
/// keeps running. The user hears of it.
fn shares(ack: &Ack, new: &str, with: &str, cx: &mut App) {
    {
        let mut live = live();
        let Some(entry) = live.get_mut(&ack.plugin).filter(|l| l.shake.challenge == ack.challenge)
        else {
            return;
        };
        if entry.acking == Some(ack.revision) {
            entry.acking = None;
        }
    }
    let (new, with) = (display(&ack.plugin, new).0, display(&ack.plugin, with).0);
    let label = super::plugins::name(Some(&ack.plugin));
    let message = if ack.unknown {
        // Which of them moved can't be told without the lists.
        format!(
            "The app's record of {label}'s accounts wasn't found, and its {new} and {with} \
             accounts now use the same folder, so neither can start until each has a folder \
             of its own. Check {label}'s config folder (CLAUDE_CONFIG_DIR) and its accounts \
             in Settings."
        )
    } else {
        format!(
            "{label}'s {new} account uses the {with} account's folder, so it would sign in as \
             {with}. Choose another folder for {new}."
        )
    };
    plugin_log!(ack.plugin, "[accounts] {message}");
    tell(&ack.plugin, &message, cx);
}

/// Tell the user about `plugin`'s accounts (a notification).
fn tell(plugin: &str, message: &str, cx: &mut App) {
    #[cfg(test)]
    {
        let _ = cx;
        TOLD.with_borrow_mut(|told| told.push((plugin.to_owned(), message.to_owned())));
    }
    #[cfg(not(test))]
    {
        use crate::plugins::{notifications, runtime::t};
        let spec = t::NotificationSpec {
            key: format!("accounts.{plugin}"),
            kind: "app.accounts".into(),
            level: t::NotificationLevel::Error,
            title: format!("{} accounts", super::plugins::name(Some(plugin))),
            body: Some(message.to_owned()),
            open: None,
            actions: Vec::new(),
            sticky: false,
        };
        let id = notifications::next_id();
        notifications::notify(id, notifications::HAL, notifications::HAL, spec, cx);
    }
}

#[cfg(test)]
thread_local! {
    /// What [`tell`] told, in tests.
    static TOLD: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Write the list ([`lists`]), then, if `ack` needs it, the store's
/// downgrade guard (`requires:accounts`): a list on disk is only ever one
/// the guard covers or will. Every acked list is kept, a single `main`
/// too, so a cold start knows main's folder ([`publish`]); for one that
/// needs no guard a failed write is only logged. Waits for the disk.
fn guard(ack: &Ack) -> anyhow::Result<()> {
    #[cfg(test)]
    if let Some(result) = FAKE.with_borrow_mut(|fake| {
        fake.as_mut().map(|fake| {
            if !ack.guard {
                return Ok(());
            }
            fake.calls.push("guard");
            if fake.guard_fails { Err(anyhow::anyhow!("disk full")) } else { Ok(()) }
        })
    }) {
        return result;
    }
    if !ack.guard {
        if let Err(err) = lists::write(&ack.plugin, &ack.kept) {
            log!("[accounts] couldn't keep {}'s list: {err:#}", ack.plugin);
        }
        return Ok(());
    }
    lists::write(&ack.plugin, &ack.kept)?;
    crate::store::database::require_accounts()
}

/// What the tests have the guard and the ack do instead ([`fake_acks_for_test`]).
#[cfg(test)]
#[derive(Default)]
struct Fake {
    guard_fails: bool,
    ack_fails: bool,
    calls: Vec<&'static str>,
    /// The held accounts the last ack named.
    held: Option<String>,
}

#[cfg(test)]
thread_local! {
    static FAKE: std::cell::RefCell<Option<Fake>> = const { std::cell::RefCell::new(None) };
}

fn deliver_ack(
    ack: &Ack,
    collides: BTreeMap<String, String>,
    reals: Vec<(String, PathBuf)>,
    cx: &mut App,
) {
    // Still the load and revision it was for: else what it found is stale,
    // and the newer one's own check says.
    let shake = live()
        .get(&ack.plugin)
        .filter(|l| l.shake.challenge == ack.challenge && l.acking == Some(ack.revision))
        .map(|l| l.shake.clone());
    let Some(shake) = shake else { return };
    // The held accounts go with the ack: the provider runs nothing on
    // them, work for no thread included.
    let held = collides.keys().cloned().collect::<Vec<_>>().join(",");
    set_colliding(&ack.plugin, collides);
    let args = [ack.challenge.clone(), ack.revision.to_string(), held];
    let result = call_ack(&ack.plugin, &args, cx);
    {
        let mut live = live();
        let Some(entry) = live.get_mut(&ack.plugin).filter(|l| l.shake.challenge == ack.challenge)
        else {
            return;
        };
        if entry.acking != Some(ack.revision) {
            return;
        }
        entry.acking = None;
        match &result {
            Ok(()) => {
                unknown().remove(&ack.plugin);
                // Main's known folder is back, and taken.
                lost_storage().remove(&ack.plugin);
                trusted().insert(ack.plugin.clone(), shake.clone());
                real_folders().insert(ack.plugin.clone(), reals);
                // Its check stands in for the one at launch.
                unchecked().remove(&ack.plugin);
                known()
                    .entry(ack.plugin.clone())
                    .or_default()
                    .extend(shake.list.iter().map(|a| a.id.clone()));
                entry.acked = Some(shake);
                entry.failures = 0;
            }
            Err(err) => {
                plugin_log!(ack.plugin, "[accounts] {} refused the ack: {err}", ack.plugin);
            }
        }
    }
    match result {
        Ok(()) => cx.defer(crate::app_state::providers_changed),
        Err(err) => failed(ack, &format!("It didn't take the app's confirmation: {err}"), cx),
    }
}

/// `ack` failed (its guard write, or the ack itself, for `why`): try again
/// after a while, longer each time, as long as it's still owed. The user
/// hears of it once a load, when it keeps failing.
fn failed(ack: &Ack, why: &str, cx: &mut App) {
    let (failures, tell_now) = {
        let mut live = live();
        let Some(entry) = live.get_mut(&ack.plugin).filter(|l| l.shake.challenge == ack.challenge)
        else {
            return;
        };
        if entry.acking == Some(ack.revision) {
            entry.acking = None;
        }
        entry.failures = entry.failures.saturating_add(1);
        let tell_now = entry.failures >= TELL_AFTER && !std::mem::replace(&mut entry.told, true);
        (entry.failures, tell_now)
    };
    if tell_now {
        let label = super::plugins::name(Some(&ack.plugin));
        tell(
            &ack.plugin,
            &format!(
                "{label}'s accounts other than the ones already running wait: {why}. The app \
                 keeps trying."
            ),
            cx,
        );
    }
    let wait = Duration::from_secs(1 << failures.min(6)).min(MAX_RETRY);
    let (plugin, challenge, revision) = (ack.plugin.clone(), ack.challenge.clone(), ack.revision);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        cx.update(|cx| retry(&plugin, &challenge, revision, cx));
    })
    .detach();
}

/// Try `plugin`'s ack again, if that load still owes one for `revision`
/// and nothing else is on its way.
fn retry(plugin: &str, challenge: &str, revision: u64, cx: &mut App) {
    let ack = {
        let mut live = live();
        let Some(entry) = live.get_mut(plugin) else { return };
        let owed_now = entry.shake.challenge == challenge
            && entry.shake.revision == revision
            && entry.acking.is_none()
            && entry.acked.as_ref().is_none_or(|a| a.revision != revision);
        if !owed_now {
            return;
        }
        entry.acking = Some(revision);
        owed(plugin, entry)
    };
    send_ack(ack, cx);
}

fn call_ack(plugin: &str, args: &[String], cx: &mut App) -> Result<(), String> {
    #[cfg(test)]
    if let Some(result) = FAKE.with_borrow_mut(|fake| {
        fake.as_mut().map(|fake| {
            fake.calls.push("ack");
            fake.held = args.get(2).cloned();
            if fake.ack_fails { Err("refused".to_owned()) } else { Ok(()) }
        })
    }) {
        let _ = (plugin, args, cx);
        return result;
    }
    crate::plugins::registry::call_as_host(plugin, ACK, args, cx).map(drop)
}

/// Whether a thread bound to `account` on `provider` may start now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admission {
    /// It may, at this revision (`None`: a provider without a handshake,
    /// on `main`).
    Ready(Option<u64>),
    /// Not yet: the provider's handshake isn't acked yet.
    Pending,
    /// It can't, for this reason: the message waits for the user.
    Hold(String),
}

/// Whether a start or helper on `account` of `provider` may go to the
/// instance serving it now (§7 "Live provider required"): checked when a
/// thread's message would start a session, and again right before the
/// start or helper is delivered.
pub fn admission(provider: &str, account: &str, cx: &App) -> Admission {
    admission_at(provider, account, crate::plugins::registry::serving_serial(provider, cx))
}

/// [`admission`] off the main thread, against the instance that served
/// `provider` when `serving` was read there
/// ([`crate::plugins::registry::serving_serial`]): another one since is
/// [`Admission::Pending`].
pub fn admission_for(provider: &str, account: &str, serving: Option<u64>) -> Admission {
    admission_at(provider, account, serving)
}

/// [`admission`], with the instance serving `provider` now (`serving`).
fn admission_at(provider: &str, account: &str, serving: Option<u64>) -> Admission {
    if !keeps_accounts(provider) {
        return Admission::Ready(None);
    }
    let live = live();
    let Some(entry) = live.get(provider) else {
        drop(live);
        if lost_storage().contains(provider) {
            return Admission::Hold(format!(
                "{0}'s settings couldn't be read, and its Main account now names another \
                 folder than before, so it could sign in as someone else. Your message is still \
                 queued: choose Main's folder again in Settings ({0}), then restart the app.",
                super::plugins::name(Some(provider))
            ));
        }
        if unknown().contains(provider) {
            return Admission::Hold(format!(
                "{}'s accounts aren't known now (the app's record of them wasn't found, or the \
                 provider can't read its list), so the app can't tell whose login its folder \
                 is. Your message is still queued: it goes once the {0} provider lists its \
                 accounts again.",
                super::plugins::name(Some(provider))
            ));
        }
        // A provider built without accounts: its one folder is `main`'s.
        if account != MAIN {
            return Admission::Hold(format!(
                "Update the {} provider to use the {} account. Your message is still queued.",
                super::plugins::name(Some(provider)),
                name(provider, account)
            ));
        }
        if unchecked().contains(provider) {
            return Admission::Pending;
        }
        return match held(provider, MAIN) {
            Some(note) => Admission::Hold(note),
            None => Admission::Ready(None),
        };
    };
    // Another instance loaded since: what this one acked isn't its.
    if entry.serial.is_some() && entry.serial != serving {
        return Admission::Pending;
    }
    // Nothing of this load confirmed yet.
    if entry.acked.is_none() {
        return Admission::Pending;
    }
    let current = entry.shake.account(account).is_some();
    if let Some(acked) = entry.acked.as_ref().filter(|a| current && a.account(account).is_some()) {
        let revision = acked.revision;
        drop(live);
        return match held(provider, account) {
            Some(note) => Admission::Hold(note),
            None => Admission::Ready(Some(revision)),
        };
    }
    if current {
        // Added in a revision that isn't acked yet.
        return Admission::Pending;
    }
    let listing = listing_of(&entry.shake);
    if let Some(gone) = entry.shake.removed.iter().find(|r| r.id == account) {
        return Admission::Hold(format!(
            "This thread's account, {}, was removed. Your message is still queued: pick \
             another account ({listing}) in its model menu to carry on.",
            gone.name
        ));
    }
    Admission::Hold(format!(
        "{} has no account “{account}” (it has {listing}). Your message is still queued.",
        super::plugins::name(Some(provider))
    ))
}

/// Why `account` holds its starts, if its folder is another account's.
fn held(provider: &str, account: &str) -> Option<String> {
    let other = colliding().get(provider)?.get(account)?.clone();
    let label = super::plugins::name(Some(provider));
    Some(if account == MAIN {
        format!(
            "{label}'s Main account now uses the same folder as its {} account. Your message is \
             still queued: point the app's environment at Main's own folder, then send it again.",
            name(provider, &other)
        )
    } else {
        format!(
            "{label}'s {} account uses the same folder as its {} account. Your message is still \
             queued: give each account its own folder in Settings, then send it again.",
            name(provider, account),
            name(provider, &other)
        )
    })
}

/// "Main (main), Work (work)".
fn listing_of(shake: &Handshake) -> String {
    shake.list.iter().map(|a| format!("{} ({})", a.name, a.id)).collect::<Vec<_>>().join(", ")
}

/// The account a model without one runs on, where the resolution rule asks
/// for the current default (§2), and the revision it was read at: from the
/// provider's acked handshake, never one the host hasn't taken in.
/// `Some((main, None))` for a provider that said what it offers without
/// accounts. `None` while it's not known yet (the provider hasn't said, or
/// its list isn't acked).
pub fn live_default(provider: &str) -> Option<(String, Option<u64>)> {
    if !keeps_accounts(provider) {
        return None;
    }
    if let Some(entry) = live().get(provider) {
        return entry.acked.as_ref().map(|a| (a.default.clone(), Some(a.revision)));
    }
    super::plugins::has_provided(provider).then(|| (MAIN.to_owned(), None))
}

/// Whether `provider` has ever had more than one account (§3: a legacy
/// cross-provider change can't tell which one a bound thread should go to;
/// §7: an old schedules copy's launch without one is a saved one). Durable:
/// before the provider says this run, the store answers ([`restore`]).
pub fn accounts_used(provider: &str) -> bool {
    if !keeps_accounts(provider) {
        return false;
    }
    if let Some(entry) = live().get(provider) {
        return entry.shake.used();
    }
    if let Some(last) = last().get(provider) {
        return last.used();
    }
    // It said it has no accounts (a build from before them), and the store
    // knows of none for it.
    if super::plugins::has_provided(provider) {
        return false;
    }
    // Not said yet this run: as the store's guard says.
    guarded()
}

/// Whether `provider` publishes accounts now (its loaded instance does).
#[cfg(test)]
pub fn has_accounts(provider: &str) -> bool {
    live().contains_key(provider)
}

/// Check an account a request names for `provider` (§2 "Naming an
/// account"): refused if the provider keeps no accounts, if its list
/// doesn't have it (removed included), or if the host hasn't taken that
/// account in yet. Before the provider says this run, only `main`, or an
/// account the store's last list has under a durable guard (checked again
/// when the thread starts).
pub fn check_named(provider: &str, account: &str) -> Result<(), String> {
    let label = super::plugins::name(Some(provider));
    if !keeps_accounts(provider) {
        return Err(format!("{label} has no accounts."));
    }
    if !valid_id(account) {
        return Err(format!("“{account}” isn't an account id."));
    }
    let not_ready =
        || format!("{label}'s “{account}” account isn't ready yet: try again in a moment.");
    if let Some(entry) = live().get(provider) {
        let current = entry.shake.account(account).is_some();
        return match &entry.acked {
            Some(acked) if current && acked.account(account).is_some() => Ok(()),
            _ if current => Err(not_ready()),
            _ => Err(format!(
                "{label} has no account “{account}”. Its accounts: {}.",
                listing_of(&entry.shake)
            )),
        };
    }
    if account == MAIN {
        return Ok(());
    }
    if let Some(last) = last().get(provider) {
        return if last.account(account).is_none() {
            Err(format!("{label} has no account “{account}”. Its accounts: {}.", listing_of(last)))
        } else if guarded() {
            Ok(())
        } else {
            Err(not_ready())
        };
    }
    if super::plugins::has_provided(provider) {
        return Err(format!("Update the {label} provider to use accounts other than main."));
    }
    Err(not_ready())
}

/// What to call `provider`'s account `id`, and whether it was removed.
pub fn display(provider: &str, id: &str) -> (String, bool) {
    let from = |s: &Handshake| {
        s.account(id)
            .map(|a| (a.name.clone(), false))
            .or_else(|| s.removed.iter().find(|r| r.id == id).map(|r| (r.name.clone(), true)))
    };
    let live = live().get(provider).and_then(|l| from(&l.shake));
    if let Some(found) = live {
        return found;
    }
    let last = last().get(provider).and_then(from);
    if let Some(found) = last {
        return found;
    }
    (if id == MAIN { "Main".to_owned() } else { id.to_owned() }, false)
}

/// What to call `provider`'s account `id`.
pub fn name(provider: &str, id: &str) -> String {
    display(provider, id).0
}

/// The folder of `provider`'s account `id`, from its live handshake: where
/// a thread bound to it keeps its session. `None` when it's not known.
pub fn folder_of(provider: &str, id: &str) -> Option<PathBuf> {
    let dir = live().get(provider)?.shake.account(id)?.dir.clone();
    folder(provider, &dir)
}

/// The folders of `provider`'s accounts other than `account`, from its
/// live list, else its last: where a session of `account` must never be
/// copied from. An account held on `account`'s folder isn't one of them.
pub fn other_folders(provider: &str, account: &str) -> Vec<PathBuf> {
    // An account held because its folder moved onto `account`'s (main on
    // Work's) has no folder of its own: that one is `account`'s.
    let yields: BTreeSet<String> = colliding()
        .get(provider)
        .map(|c| c.iter().filter(|(_, with)| *with == account).map(|(id, _)| id.clone()).collect())
        .unwrap_or_default();
    let from = |s: &Handshake| -> Vec<PathBuf> {
        s.list
            .iter()
            .filter(|a| a.id != account && !yields.contains(&a.id))
            .filter_map(|a| folder(provider, &a.dir))
            .collect()
    };
    if let Some(entry) = live().get(provider) {
        return from(&entry.shake);
    }
    last().get(provider).map(from).unwrap_or_default()
}

/// Whose a folder is ([`owner_of_folder`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    /// This account's, by a list the host took in.
    Account(String),
    /// No account's, by a list the host took in (or accounts were never
    /// used): a session there binds to `main`, and its resume holds once
    /// accounts were used.
    Nobody,
    /// Not known yet: the provider's list isn't acked (or durably kept)
    /// yet, its accounts are [`unknown`], or the folder is an account's
    /// still waiting for its ack. Nothing binds until it is.
    Unknown,
}

/// The account of `provider` whose folder is `dir` (§3 "Imports"), by its
/// path as the list names it (trailing `/` aside), only from a list the
/// host took in: the acked one, else the one kept under a durable guard.
/// Of two accounts on one folder, the one that isn't held owns it (`main`
/// that moved onto Work's folder yields to Work). No file is read: a folder
/// reached through a link isn't matched here, and the resume, which
/// resolves links, refuses it then ([`crate::claude::config_dir::prepare_resume`]).
pub fn owner_of_folder(provider: &str, dir: &Path) -> Owner {
    // Each registry is copied under its own short lock, and decided on
    // after: none is held while another (or the same) is taken.
    if unknown().contains(provider) || unchecked().contains(provider) {
        // Not known, or the folders found at launch aren't checked yet.
        return Owner::Unknown;
    }
    let held: BTreeSet<String> =
        colliding().get(provider).map(|c| c.keys().cloned().collect()).unwrap_or_default();
    let live_lists = live().get(provider).map(|l| (l.acked.clone(), l.shake.clone()));
    let kept = trusted().get(provider).cloned();
    let reals = real_folders().get(provider).cloned().unwrap_or_default();
    let guarded = guarded();
    let list = match live_lists {
        // Not acked yet, but a list with only main ever and main the
        // default: the host took it in as it came (`publish` refuses one
        // when it knows of accounts) and acks it without a guard.
        Some((None, offered)) if !offered.needs_guard() => offered,
        Some((None, _)) => return Owner::Unknown,
        Some((Some(acked), offered)) => {
            // An account still waiting for its ack may own it.
            let waiting = owners(provider, &offered, dir, &reals);
            if waiting.iter().any(|id| acked.account(id).is_none()) {
                return Owner::Unknown;
            }
            acked
        }
        // Taken in: kept under the guard, or one that needed none.
        None => match kept {
            Some(kept) if guarded || !kept.needs_guard() => kept,
            Some(_) => return Owner::Unknown,
            None if guarded => return Owner::Unknown,
            None => return Owner::Nobody,
        },
    };
    let found = owners(provider, &list, dir, &reals);
    // The owner: an account on it that isn't held (main that moved onto
    // Work's folder yields to Work).
    match found.iter().find(|id| !held.contains(*id)) {
        Some(id) => Owner::Account(id.clone()),
        None if found.is_empty() => Owner::Nobody,
        None => Owner::Unknown,
    }
}

/// The accounts in `list` whose folder is `dir`: by the path the list
/// names (trailing `/` aside), or by its real path as the last check found
/// it (`reals`), and every account whose folder that check found to be the
/// same one.
fn owners(
    provider: &str,
    list: &Handshake,
    dir: &Path,
    reals: &[(String, PathBuf)],
) -> Vec<String> {
    let trimmed = |p: &Path| p.to_string_lossy().trim_end_matches('/').to_owned();
    let wanted = trimmed(dir);
    let real_of = |id: &str| reals.iter().find(|(r, _)| r == id).map(|(_, p)| p);
    let named: Vec<&Account> = list
        .list
        .iter()
        .filter(|a| {
            folder(provider, &a.dir).is_some_and(|f| trimmed(&f) == wanted)
                || real_of(&a.id).is_some_and(|r| trimmed(r) == wanted)
        })
        .collect();
    let same: BTreeSet<&PathBuf> = named.iter().filter_map(|a| real_of(&a.id)).collect();
    list.list
        .iter()
        .filter(|a| {
            named.iter().any(|n| n.id == a.id) || real_of(&a.id).is_some_and(|r| same.contains(r))
        })
        .map(|a| a.id.clone())
        .collect()
}

/// One provider's accounts, for `hal models`: (id, name, default).
pub fn listing(provider: &str) -> Option<Vec<(String, String, bool)>> {
    live().get(provider).map(|l| {
        let shake = &l.shake;
        shake.list.iter().map(|a| (a.id.clone(), a.name.clone(), a.id == shake.default)).collect()
    })
}

/// Have the host write no guard and call no plugin (this test thread):
/// each guard succeeds unless `guard_fails`, each ack is taken, and the
/// calls are kept, in order, for [`fake_calls_for_test`]. `None`: as the
/// app does.
#[cfg(test)]
pub fn fake_acks_for_test(guard_fails: Option<bool>) {
    FAKE.with_borrow_mut(|fake| {
        *fake = guard_fails.map(|guard_fails| Fake { guard_fails, ..Fake::default() });
    });
}

/// Have the fake ack refused (or taken again).
#[cfg(test)]
pub fn fake_ack_fails_for_test(fails: bool) {
    FAKE.with_borrow_mut(|fake| {
        if let Some(fake) = fake {
            fake.ack_fails = fails;
        }
    });
}

/// The guard writes and acks made since [`fake_acks_for_test`].
#[cfg(test)]
pub fn fake_calls_for_test() -> Vec<&'static str> {
    FAKE.with_borrow(|fake| fake.as_ref().map(|f| f.calls.clone()).unwrap_or_default())
}

/// Publish `shake` for `plugin` and count it acked at once (tests).
#[cfg(test)]
pub fn publish_acked_for_test(plugin: &str, shake: Handshake) {
    publish_acked_by_for_test(plugin, None, shake);
}

/// [`publish_acked_for_test`], as instance `serial` published it.
#[cfg(test)]
pub fn publish_acked_by_for_test(plugin: &str, serial: Option<u64>, shake: Handshake) {
    publish(plugin, serial, Some(shake));
    let acked = live().get_mut(plugin).map(|entry| {
        entry.acked = Some(entry.shake.clone());
        entry.acking = None;
        entry.shake.clone()
    });
    if let Some(acked) = acked {
        trusted().insert(plugin.to_owned(), acked);
    }
    *guard_state() = true;
}

/// Keep a list for Claude Code with a Work account on `dir` in
/// `data_dir`, as an ack does (tests).
#[cfg(test)]
pub fn keep_list_for_test(data_dir: &Path, dir: &str) {
    let mut shake = handshake_for_test(1, MAIN, &[(MAIN, "Main"), ("work", "Work")]);
    shake.challenge.clear();
    shake.list[1].dir = dir.to_owned();
    let entry = lists::Entry { publication: 1, shake };
    lists::write_at(&lists::path_in(data_dir), super::CLAUDE, &entry).unwrap();
}

/// Hold `account` of `plugin` as sharing `with`'s folder (tests).
#[cfg(test)]
pub fn hold_for_test(plugin: &str, account: &str, with: &str) {
    colliding().entry(plugin.to_owned()).or_default().insert(account.to_owned(), with.to_owned());
}

/// Forget everything about `plugin`'s accounts, and the store's guard
/// (tests).
#[cfg(test)]
pub fn forget_for_test(plugin: &str) {
    trusted().remove(plugin);
    real_folders().remove(plugin);
    unknown().remove(plugin);
    lists_missing().remove(plugin);
    lost_storage().remove(plugin);
    known().remove(plugin);
    live().remove(plugin);
    last().remove(plugin);
    colliding().remove(plugin);
    unchecked().remove(plugin);
    *guard_state() = false;
}

/// A handshake with these accounts ((id, name)), `default` the default
/// (tests).
#[cfg(test)]
pub fn handshake_for_test(revision: u64, default: &str, accounts: &[(&str, &str)]) -> Handshake {
    Handshake {
        api: API,
        revision,
        default: default.to_owned(),
        challenge: "0123456789abcdef0123".to_owned(),
        used: accounts.len() > 1,
        list: accounts
            .iter()
            .map(|(id, name)| Account {
                id: (*id).to_owned(),
                name: (*name).to_owned(),
                initials: name.chars().next().map(String::from).unwrap_or_default(),
                dir: format!("/tmp/hal-accounts-test/{id}"),
                env_auth: *id == MAIN,
            })
            .collect(),
        removed: Vec::new(),
        unusable: false,
        lost: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A provider of this test's own that keeps accounts.
    fn provider(test: &str) -> String {
        let id = format!("{TEST_PREFIX}{test}");
        forget_for_test(&id);
        id
    }

    fn two(revision: u64) -> Handshake {
        handshake_for_test(revision, MAIN, &[(MAIN, "Main"), ("work", "Work")])
    }

    fn admission(p: &str, account: &str) -> Admission {
        admission_at(p, account, None)
    }

    /// §7: the store's guard is durable before the first ack that needs
    /// it, and an ack never goes without it: a failed write leaves the
    /// list waiting, nothing new enabled, and the host tries again on its
    /// own, without another publication.
    #[test]
    fn the_guard_is_written_before_the_ack_and_retried() {
        let p = &provider("guard_before_ack");
        let app = gpui::TestAppContext::single();
        fake_acks_for_test(Some(true));
        app.update(|cx| send_ack(publish(p, None, Some(two(1))).unwrap(), cx));
        app.run_until_parked();
        assert_eq!(fake_calls_for_test(), ["guard"], "no ack without the guard");
        assert_eq!(admission(p, "work"), Admission::Pending);
        assert!(!guarded());
        // The write works next time: the retry acks it.
        FAKE.with_borrow_mut(|f| f.as_mut().unwrap().guard_fails = false);
        app.executor().advance_clock(MAX_RETRY);
        app.run_until_parked();
        assert_eq!(fake_calls_for_test(), ["guard", "guard", "ack"]);
        assert_eq!(admission(p, "work"), Admission::Ready(Some(1)));
        assert!(guarded());
        fake_acks_for_test(None);
        forget_for_test(p);
    }

    /// A refused ack is retried too, and while a newer revision waits for
    /// its ack (or fails it), the accounts of the one acked before keep
    /// running: `main` never stalls behind a second account.
    #[test]
    fn a_pending_revision_doesnt_stall_what_was_acked() {
        let p = &provider("pending_revision");
        let app = gpui::TestAppContext::single();
        fake_acks_for_test(Some(false));
        let one = handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
        app.update(|cx| send_ack(publish(p, None, Some(one)).unwrap(), cx));
        app.run_until_parked();
        assert_eq!(admission(p, MAIN), Admission::Ready(Some(1)));
        fake_ack_fails_for_test(true);
        app.update(|cx| send_ack(publish(p, None, Some(two(2))).unwrap(), cx));
        app.run_until_parked();
        assert_eq!(admission(p, MAIN), Admission::Ready(Some(1)), "main runs at 1");
        assert_eq!(admission(p, "work"), Admission::Pending, "work waits for 2");
        assert_eq!(live_default(p), Some((MAIN.into(), Some(1))));
        fake_ack_fails_for_test(false);
        app.executor().advance_clock(MAX_RETRY);
        app.run_until_parked();
        assert_eq!(admission(p, "work"), Admission::Ready(Some(2)));
        assert_eq!(admission(p, MAIN), Admission::Ready(Some(2)));
        fake_acks_for_test(None);
        forget_for_test(p);
    }

    #[test]
    fn ids_are_slugs() {
        for ok in ["main", "work", "work-2", "a", "0x", &"a".repeat(32)] {
            assert!(valid_id(ok), "{ok}");
        }
        for bad in ["", "-a", "Work", "a b", "a_b", "a/..", "ä", &"a".repeat(33)] {
            assert!(!valid_id(bad), "{bad}");
        }
    }

    #[test]
    fn a_new_load_owes_an_ack_and_the_guard_comes_with_a_second_account() {
        let p = &provider("a_new_load_owes_an_ack_and_the_guard_comes_with_a_second_account");
        let one = handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
        let ack = publish(p, None, Some(one.clone())).expect("owed an ack");
        assert!(!ack.guard, "main alone needs no guard");
        assert_eq!(publish(p, None, Some(one)), None, "already on its way");
        let ack = publish(p, None, Some(two(2))).expect("a new revision");
        assert!(ack.guard);
        assert_eq!(ack.revision, 2);
        // The list is kept with the guard, without its challenge, and
        // numbered after the one before.
        assert_eq!(ack.kept.shake.list.len(), 2);
        assert!(ack.kept.shake.challenge.is_empty());
        let earlier = ack.kept.publication;
        // Only `main`, but another default: a guard too.
        let mut moved = handshake_for_test(3, "work", &[(MAIN, "Main"), ("work", "Work")]);
        moved.used = false;
        moved.list.remove(0);
        moved.removed.push(Removed { id: MAIN.into(), name: "Main".into() });
        let ack = publish(p, None, Some(moved)).unwrap();
        assert!(ack.guard);
        assert!(ack.kept.publication > earlier);
        forget_for_test(p);
    }

    #[test]
    fn admission_waits_for_the_ack_and_holds_what_isnt_there() {
        let p = &provider("admission_waits_for_the_ack_and_holds_what_isnt_there");
        let shake = handshake_for_test(4, "work", &[(MAIN, "Main"), ("work", "Work")]);
        publish(p, None, Some(shake.clone()));
        assert_eq!(admission(p, "work"), Admission::Pending);
        assert_eq!(live_default(p), None, "an unacked default binds nothing");
        assert!(check_named(p, "work").is_err(), "nor does an unacked account");
        publish_acked_for_test(p, shake.clone());
        assert_eq!(admission(p, "work"), Admission::Ready(Some(4)));
        assert!(
            matches!(admission(p, "personal"), Admission::Hold(m) if m.contains("Main (main)"))
        );
        // Removed: never recycled, never a fallback.
        let mut later = shake;
        later.revision = 5;
        later.list.retain(|a| a.id != "work");
        later.default = MAIN.into();
        later.removed.push(Removed { id: "work".into(), name: "Work".into() });
        publish_acked_for_test(p, later);
        assert!(matches!(admission(p, "work"), Admission::Hold(m) if m.contains("removed")));
        assert_eq!(display(p, "work"), ("Work".into(), true));
        assert!(accounts_used(p));
        // Other providers have no accounts at all.
        assert_eq!(admission("hal.local", "work"), Admission::Ready(None));
        forget_for_test(p);
    }

    /// §7: an account-bound start goes only to the instance whose list was
    /// acked. Another instance loaded since (a rebuild from older source
    /// that hasn't said anything yet) gets nothing until it publishes.
    #[test]
    fn what_was_acked_counts_only_for_the_instance_that_published_it() {
        let p = &provider("instance");
        publish(p, Some(1), Some(two(1)));
        if let Some(entry) = live().get_mut(p.as_str()) {
            entry.acked = Some(entry.shake.clone());
            entry.acking = None;
        }
        assert_eq!(admission_at(p, "work", Some(1)), Admission::Ready(Some(1)));
        assert_eq!(admission_at(p, "work", Some(2)), Admission::Pending, "another instance");
        assert_eq!(admission_at(p, MAIN, None), Admission::Pending, "none serving");
        // The same challenge from another instance is a new load.
        assert!(publish(p, Some(2), Some(two(1))).is_some());
        assert_eq!(admission_at(p, "work", Some(2)), Admission::Pending);
        forget_for_test(p);
    }

    #[test]
    fn an_older_build_clears_the_handshake_and_only_main_runs() {
        let p = &provider("an_older_build_clears_the_handshake_and_only_main_runs");
        publish_acked_for_test(
            p,
            handshake_for_test(1, "work", &[(MAIN, "Main"), ("work", "Work")]),
        );
        assert!(has_accounts(p));
        assert_eq!(publish(p, None, None), None);
        assert!(!has_accounts(p));
        assert_eq!(admission(p, MAIN), Admission::Ready(None));
        assert!(matches!(admission(p, "work"), Admission::Hold(m) if m.contains("Update")));
        // Names stay known for the threads bound to them, and accounts were used.
        assert_eq!(name(p, "work"), "Work");
        assert!(accounts_used(p));
        forget_for_test(p);
    }

    #[test]
    fn a_new_challenge_is_a_new_load_with_nothing_acked() {
        let p = &provider("a_new_challenge_is_a_new_load_with_nothing_acked");
        let shake = handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
        publish_acked_for_test(p, shake.clone());
        assert_eq!(admission(p, MAIN), Admission::Ready(Some(1)));
        let reloaded = Handshake { challenge: "fedcba9876543210fedc".into(), ..shake };
        assert!(publish(p, None, Some(reloaded)).is_some(), "the new load is owed its own ack");
        assert_eq!(admission(p, MAIN), Admission::Pending);
        forget_for_test(p);
    }

    #[test]
    fn bad_handshakes_are_dropped() {
        let p = &provider("bad_handshakes_are_dropped");
        let good = two(1);
        for bad in [
            Handshake { api: 2, ..good.clone() },
            Handshake { challenge: "short".into(), ..good.clone() },
            Handshake { default: "personal".into(), ..good.clone() },
            Handshake { list: vec![good.list[0].clone(), good.list[0].clone()], ..good.clone() },
            Handshake {
                list: vec![
                    Account { id: "../x".into(), ..good.list[1].clone() },
                    good.list[0].clone(),
                ],
                ..good.clone()
            },
        ] {
            publish_acked_for_test(p, good.clone());
            assert_eq!(publish(p, None, Some(bad.clone())), None, "{bad:?}");
            assert!(!has_accounts(p), "{bad:?}");
        }
        forget_for_test(p);
    }

    /// A provider that doesn't keep accounts can't publish a list: it would
    /// only make the store refuse older builds.
    #[test]
    fn another_provider_cant_publish_accounts() {
        let ack = publish("user.provider", None, Some(two(1)));
        assert_eq!(ack, None);
        assert!(!has_accounts("user.provider"));
        assert!(!last().contains_key("user.provider"));
    }

    #[test]
    fn folders_shared_by_two_accounts_are_found() {
        let base = std::env::temp_dir().join(format!("hal-accounts-{}", uuid::Uuid::new_v4()));
        let (work, other) = (base.join("work"), base.join("other"));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&work, base.join("alias")).unwrap();
        let folders = |main: PathBuf, personal: PathBuf| {
            vec![
                (MAIN.to_owned(), main),
                ("work".to_owned(), work.clone()),
                ("personal".to_owned(), personal),
            ]
        };
        assert!(check_folders(&folders(base.join("main"), other.clone())).is_empty());
        #[cfg(unix)]
        {
            // Main moved onto Work's folder: main holds, Work doesn't.
            let found = check_folders(&folders(base.join("alias"), other.clone()));
            assert_eq!(found, BTreeMap::from([(MAIN.to_owned(), "work".to_owned())]));
            // Two others through different links: both hold.
            let found = check_folders(&folders(base.join("main"), base.join("alias")));
            assert_eq!(
                found,
                BTreeMap::from([
                    ("personal".to_owned(), "work".to_owned()),
                    ("work".to_owned(), "personal".to_owned()),
                ])
            );
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    /// The collision found for an older revision never lands after a newer
    /// one's check, and both accounts sharing a folder hold.
    #[test]
    fn a_stale_folder_check_changes_nothing() {
        let p = &provider("stale_check");
        let app = gpui::TestAppContext::single();
        fake_acks_for_test(Some(false));
        let old = publish(p, None, Some(two(1))).unwrap();
        let new = publish(p, None, Some(two(2))).unwrap();
        app.update(|cx| {
            deliver_ack(&new, BTreeMap::new(), Vec::new(), cx);
            let found = BTreeMap::from([(MAIN.to_owned(), "work".to_owned())]);
            deliver_ack(&old, found, Vec::new(), cx);
        });
        assert_eq!(admission(p, MAIN), Admission::Ready(Some(2)), "the old check is stale");
        set_colliding(p, BTreeMap::from([("work".to_owned(), "personal".to_owned())]));
        assert!(matches!(admission(p, "work"), Admission::Hold(m) if m.contains("same folder")));
        fake_acks_for_test(None);
        forget_for_test(p);
    }

    /// What [`tell`] told since the last call.
    fn told() -> Vec<String> {
        TOLD.with_borrow_mut(std::mem::take).into_iter().map(|(_, m)| m).collect()
    }

    /// `two(revision)` with Main on `main` and Work on `work`.
    fn two_on(revision: u64, main: &Path, work: &Path) -> Handshake {
        let mut shake = two(revision);
        shake.list[0].dir = main.display().to_string();
        shake.list[1].dir = work.display().to_string();
        shake
    }

    /// An account added on another's folder (through a link) would sign in
    /// as that one: its list is never acked, the guard isn't written, and
    /// the user hears of it. A folder that moved onto a known account's at
    /// a restart is only held, and the ack says which.
    #[cfg(unix)]
    #[test]
    fn an_account_added_on_anothers_folder_is_never_acked() {
        let base = std::env::temp_dir().join(format!("hal-accounts-{}", uuid::Uuid::new_v4()));
        let (mine, alias) = (base.join("main"), base.join("alias"));
        std::fs::create_dir_all(&mine).unwrap();
        std::os::unix::fs::symlink(&mine, &alias).unwrap();
        let app = gpui::TestAppContext::single();

        let p = &provider("added_on_anothers_folder");
        fake_acks_for_test(Some(false));
        let _ = told();
        app.update(|cx| send_ack(publish(p, None, Some(two_on(1, &mine, &alias))).unwrap(), cx));
        app.run_until_parked();
        assert!(fake_calls_for_test().is_empty(), "no guard, no ack");
        assert_eq!(admission(p, "work"), Admission::Pending);
        assert!(told().iter().any(|m| m.contains("Work account uses the Main account's folder")));
        // Not retried: nothing comes of waiting.
        app.executor().advance_clock(MAX_RETRY);
        app.run_until_parked();
        assert!(fake_calls_for_test().is_empty());
        forget_for_test(p);

        // Work was taken in before; main's folder moved onto it since.
        let q = &provider("main_moved_onto_work");
        let kept = lists::Entry { publication: 1, shake: two_on(1, &base.join("old"), &mine) };
        restore_lists(true, Some(BTreeMap::from([(q.clone(), kept)])));
        fake_acks_for_test(Some(false));
        app.update(|cx| send_ack(publish(q, None, Some(two_on(2, &alias, &mine))).unwrap(), cx));
        app.run_until_parked();
        assert_eq!(fake_calls_for_test(), ["guard", "ack"]);
        assert_eq!(FAKE.with_borrow(|f| f.as_ref().unwrap().held.clone()), Some(MAIN.into()));
        assert!(matches!(admission(q, MAIN), Admission::Hold(_)));
        assert_eq!(admission(q, "work"), Admission::Ready(Some(2)));
        fake_acks_for_test(None);
        forget_for_test(q);
        std::fs::remove_dir_all(base).unwrap();
    }

    /// A new account's folder must exist and be no other account's, links
    /// resolved; it's added by its real path.
    #[cfg(unix)]
    #[test]
    fn a_new_accounts_folder_is_its_own() {
        let base = std::env::temp_dir().join(format!("hal-accounts-{}", uuid::Uuid::new_v4()));
        let (mine, work, alias) = (base.join("main"), base.join("work"), base.join("alias"));
        std::fs::create_dir_all(&mine).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::os::unix::fs::symlink(&mine, &alias).unwrap();
        std::fs::write(base.join("file"), "").unwrap();
        let taken = [(MAIN.to_owned(), mine.clone())];
        let names = BTreeMap::from([(MAIN.to_owned(), "Main".to_owned())]);
        let vet = |dir: &Path| vet_folder(&dir.display().to_string(), &taken, &names);
        let real = std::fs::canonicalize(&work).unwrap();
        assert_eq!(vet(&work), Ok(real.display().to_string()));
        assert_eq!(vet(&alias).unwrap_err(), "That's the Main account's folder.");
        assert_eq!(vet(&mine).unwrap_err(), "That's the Main account's folder.");
        assert!(vet(&base.join("missing")).unwrap_err().contains("can't be used"));
        assert!(vet(&base.join("file")).unwrap_err().contains("isn't a folder"));
        assert!(vet_folder("relative", &taken, &names).is_err());
        std::fs::remove_dir_all(base).unwrap();
    }

    /// A guard write that keeps failing tells the user, once a load, and
    /// keeps trying.
    #[test]
    fn a_guard_that_keeps_failing_is_told_once() {
        let p = &provider("keeps_failing");
        let app = gpui::TestAppContext::single();
        fake_acks_for_test(Some(true));
        let _ = told();
        app.update(|cx| send_ack(publish(p, None, Some(two(1))).unwrap(), cx));
        app.run_until_parked();
        for _ in 0..6 {
            app.executor().advance_clock(MAX_RETRY);
            app.run_until_parked();
        }
        assert!(fake_calls_for_test().len() > 4, "still trying");
        let told = told();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("couldn't save its account list"), "{}", told[0]);
        fake_acks_for_test(None);
        forget_for_test(p);
    }

    /// Lists written out of order (a slow worker for an older publication)
    /// leave the newest on disk, and a launch reads it back and numbers
    /// the next publication after it.
    #[test]
    fn a_stale_list_never_overwrites_a_newer_one() {
        let dir = std::env::temp_dir().join(format!("hal-accounts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = lists::path_in(&dir);
        let p = &provider("stale_list");
        let entry = |publication, shake: Handshake| lists::Entry {
            publication,
            shake: Handshake { challenge: String::new(), ..shake },
        };
        let (older, newer) = (lists::next_publication(), lists::next_publication());
        assert!(lists::write_at(&path, p, &entry(newer, two(2))).unwrap());
        let main_only = handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
        assert!(!lists::write_at(&path, p, &entry(older, main_only.clone())).unwrap());
        // The next launch.
        restore_lists(true, lists::read(&path).unwrap());
        assert!(check_named(p, "work").is_ok(), "Work is in the list read back");
        let ack = publish(p, None, Some(two(3))).unwrap();
        assert!(ack.kept.publication > newer);
        // A file that won't parse is kept aside whole, then written anew,
        // not left to block.
        std::fs::write(&path, "{not json").unwrap();
        assert!(lists::write_at(&path, p, &entry(1, main_only)).unwrap());
        assert_eq!(lists::read(&path).unwrap().unwrap()[p.as_str()].publication, 1);
        let kept: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|f| f.to_string_lossy().contains(".json.unreadable-"))
            .map(|f| std::fs::read_to_string(f).unwrap())
            .collect();
        assert_eq!(kept, ["{not json"]);
        forget_for_test(p);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A file that couldn't be read (a transient error) is never written
    /// over: the write fails, and what was in it stays, a custom main
    /// folder included.
    #[cfg(unix)]
    #[test]
    fn a_lists_file_that_couldnt_be_read_isnt_written_over() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("hal-accounts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = lists::path_in(&dir);
        let p = &provider("lists_unread");
        let mut custom = handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
        custom.list[0].dir = "/Users/me/.claude-custom".into();
        let entry = |shake: Handshake| lists::Entry {
            publication: lists::next_publication(),
            shake: Handshake { challenge: String::new(), ..shake },
        };
        assert!(lists::write_at(&path, p, &entry(custom)).unwrap());
        let bytes = std::fs::read(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o200)).unwrap();
        if std::fs::read(&path).is_ok() {
            // Run as a user who reads anything: nothing to test here.
            std::fs::remove_dir_all(dir).unwrap();
            return;
        }
        let rebuilt = handshake_for_test(2, MAIN, &[(MAIN, "Main")]);
        let err = lists::write_at(&path, p, &entry(rebuilt)).unwrap_err();
        assert!(format!("{err:#}").contains("isn't written over"), "{err:#}");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "the custom main stays");
        forget_for_test(p);
        lists::forget_for_test(p);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A number on disk this run never gave out (the launch couldn't read
    /// the file) doesn't keep this run's lists out: the next write replaces
    /// it, and later publications are numbered after it.
    #[test]
    fn a_list_this_run_couldnt_read_at_launch_doesnt_stay_stale() {
        let _counters = COUNTERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("hal-accounts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = lists::path_in(&dir);
        let p = &provider("unread_at_launch");
        let entry = |publication| lists::Entry {
            publication,
            shake: Handshake { challenge: String::new(), ..two(2) },
        };
        let from_before = lists::next_publication() + 1_000;
        std::fs::write(
            &path,
            serde_json::to_vec(&BTreeMap::from([(p.clone(), entry(from_before))])).unwrap(),
        )
        .unwrap();
        let ours = lists::next_publication();
        assert!(ours < from_before);
        assert!(lists::write_at(&path, p, &entry(ours)).unwrap(), "replaced");
        assert!(lists::next_publication() > from_before);
        forget_for_test(p);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A guarded store whose lists weren't found (a backup restored
    /// without accounts.json): no compatibility start, no folder owner,
    /// until the provider's own list is acked. A shared folder then isn't
    /// blamed on either account.
    #[cfg(unix)]
    #[test]
    fn a_guarded_store_without_its_lists_holds_until_the_provider_lists_them() {
        let p = super::super::CLAUDE;
        forget_for_test(p);
        restore_lists(true, None);
        assert!(matches!(admission(p, MAIN), Admission::Hold(m) if m.contains("wasn't found")));
        assert_eq!(owner_of_folder(p, Path::new("/tmp/hal-accounts-test/work")), Owner::Unknown);
        assert!(accounts_used(p));

        let base = std::env::temp_dir().join(format!("hal-accounts-{}", uuid::Uuid::new_v4()));
        let (work, alias) = (base.join("work"), base.join("alias"));
        std::fs::create_dir_all(&work).unwrap();
        std::os::unix::fs::symlink(&work, &alias).unwrap();
        let app = gpui::TestAppContext::single();
        fake_acks_for_test(Some(false));
        let _ = told();
        // Main on Work's folder, nothing known: neither is blamed.
        app.update(|cx| send_ack(publish(p, None, Some(two_on(1, &alias, &work))).unwrap(), cx));
        app.run_until_parked();
        assert!(fake_calls_for_test().is_empty());
        assert!(told().iter().any(|m| m.contains("wasn't found") && !m.contains("would sign in")));
        // Its own list, with a folder each: taken in, and nothing unknown.
        app.update(|cx| {
            send_ack(publish(p, None, Some(two_on(2, &base.join("main"), &work))).unwrap(), cx);
        });
        app.run_until_parked();
        assert_eq!(admission(p, MAIN), Admission::Ready(Some(2)));
        assert_eq!(owner_of_folder(p, &work), Owner::Account("work".into()));
        fake_acks_for_test(None);
        forget_for_test(p);
        std::fs::remove_dir_all(base).unwrap();
    }

    /// No live list and nothing kept (a fresh store, a provider built
    /// before accounts): whose a folder is is decided without holding one
    /// registry while taking another, so it answers rather than locking
    /// up: nobody's when accounts were never used, unknown under a guard.
    #[test]
    fn a_folder_with_nothing_listed_has_no_owner_or_an_unknown_one() {
        let p = &provider("nothing_listed");
        let dir = Path::new("/tmp/hal-accounts-test/work");
        assert_eq!(owner_of_folder(p, dir), Owner::Nobody);
        *guard_state() = true;
        assert_eq!(owner_of_folder(p, dir), Owner::Unknown);
        forget_for_test(p);
    }

    /// While the folders found at launch aren't checked yet, no folder has
    /// an owner; after, the check's real paths decide: a link to Work's
    /// folder that's main's spelling is Work's, main being held there.
    #[cfg(unix)]
    #[test]
    fn a_folder_is_its_owners_by_the_checks_real_paths() {
        let base = std::env::temp_dir().join(format!("hal-accounts-{}", uuid::Uuid::new_v4()));
        let (work, alias) = (base.join("work"), base.join("alias"));
        std::fs::create_dir_all(&work).unwrap();
        std::os::unix::fs::symlink(&work, &alias).unwrap();
        let p = &provider("by_real_paths");
        let kept = lists::Entry { publication: 1, shake: two_on(1, &alias, &work) };
        restore_lists(true, Some(BTreeMap::from([(p.clone(), kept)])));
        assert_eq!(owner_of_folder(p, &alias), Owner::Unknown, "not checked yet");
        // What `init`'s check finds.
        launch_checked(p.clone(), resolve(&last()[p.as_str()].folders(p)));
        assert_eq!(owner_of_folder(p, &alias), Owner::Account("work".into()));
        assert_eq!(owner_of_folder(p, &work), Owner::Account("work".into()));
        let real = std::fs::canonicalize(&work).unwrap();
        assert_eq!(owner_of_folder(p, &real), Owner::Account("work".into()));
        assert_eq!(owner_of_folder(p, &base.join("other")), Owner::Nobody);
        forget_for_test(p);
        std::fs::remove_dir_all(base).unwrap();
    }

    /// A provider that had accounts but can't read its list says so: its
    /// starts hold (main's too), and what the host kept of its list stays.
    #[test]
    fn an_unusable_list_holds_and_keeps_the_last_one() {
        let p = &provider("unusable");
        publish_acked_for_test(p, two(1));
        let unusable = Handshake {
            api: API,
            challenge: "0123456789abcdef0123".into(),
            used: true,
            unusable: true,
            ..Handshake::default()
        };
        assert_eq!(publish(p, None, Some(unusable)), None, "no ack, no list written");
        assert!(matches!(admission(p, MAIN), Admission::Hold(m) if m.contains("aren't known")));
        assert!(matches!(admission(p, "work"), Admission::Hold(_)));
        assert_eq!(last()[p.as_str()].list.len(), 2, "the last list stays");
        assert_eq!(owner_of_folder(p, Path::new("/tmp/hal-accounts-test/work")), Owner::Unknown);
        forget_for_test(p);
    }

    /// With the launch's file unread, numbers one provider's write found
    /// on disk, and publications given out after it, don't make another
    /// provider's unread entry look like this run's: only the entry this
    /// run read or wrote for a provider is.
    #[test]
    fn one_providers_write_doesnt_make_anothers_unread_entry_known() {
        let _counters = COUNTERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("hal-accounts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = lists::path_in(&dir);
        let (p, q) = (&provider("n5_p"), &provider("n5_q"));
        let entry = |publication| lists::Entry {
            publication,
            shake: Handshake { challenge: String::new(), ..two(2) },
        };
        // Both numbered before either write, as two publications at launch.
        let (for_p, for_q) = (lists::next_publication(), lists::next_publication());
        let unread = for_q + 1_000;
        let file = BTreeMap::from([(p.clone(), entry(unread)), (q.clone(), entry(unread + 1))]);
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        assert!(lists::write_at(&path, p, &entry(for_p)).unwrap());
        // Another publication of p's, numbered past what p's write found.
        assert!(lists::next_publication() > unread + 1);
        assert!(lists::write_at(&path, q, &entry(for_q)).unwrap(), "q's unread entry replaced");
        assert_eq!(lists::read(&path).unwrap().unwrap()[q.as_str()].publication, for_q);
        forget_for_test(p);
        forget_for_test(q);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A provider that had accounts, by what the host took in, and now
    /// lists only main as if they never were (its storage was reset or
    /// lost): its starts hold, main's too, and the host keeps its list,
    /// until it lists its accounts again.
    #[test]
    fn a_list_that_forgot_its_accounts_holds() {
        let p = &provider("forgot");
        publish_acked_for_test(p, two(1));
        let fresh = handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
        assert_eq!(publish(p, None, Some(fresh)), None, "not acked");
        assert!(matches!(admission(p, MAIN), Admission::Hold(m) if m.contains("aren't known")));
        assert_eq!(last()[p.as_str()].list.len(), 2, "the last list stays");
        assert_eq!(trusted()[p.as_str()].list.len(), 2);
        assert!(publish(p, None, Some(two(2))).is_some(), "its accounts again: an ack is owed");
        // A provider that never had any takes a main-only list as before,
        // and while it waits for its ack, who owns main's folder is known.
        let q = &provider("never_had");
        let main_only = handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
        assert!(publish(q, None, Some(main_only.clone())).is_some());
        assert_eq!(owner_of_folder(q, Path::new("/Users/me/.claude-elsewhere")), Owner::Nobody);
        // A store guarded with lists that don't name it: taken too.
        let r = &provider("guarded_unnamed");
        restore_lists(true, Some(BTreeMap::new()));
        assert!(publish(r, None, Some(main_only.clone())).is_some());
        // A store guarded with no lists at all: whose accounts were used
        // isn't known, so a main-only list holds.
        let s = &provider("guarded_no_lists");
        restore_lists(true, None);
        lists_missing().insert(s.clone());
        unknown().insert(s.clone());
        assert_eq!(publish(s, None, Some(main_only)), None);
        assert!(matches!(admission(s, MAIN), Admission::Hold(_)));
        for p in [p, q, r, s] {
            forget_for_test(p);
        }
    }

    /// A single main on a folder of its own (`/Users/me/.claude-custom`),
    /// whose storage is lost at a reload and rebuilt naming the inherited
    /// folder: that would run main on another login, so it holds. Rebuilt
    /// on the same folder, or where the host knew no main folder, it's
    /// taken.
    #[test]
    fn a_lost_list_naming_another_main_folder_holds() {
        let p = &provider("lost_main");
        let mut custom = handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
        custom.list[0].dir = "/Users/me/.claude-custom".into();
        publish_acked_for_test(p, custom.clone());
        let mut rebuilt = handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
        rebuilt.lost = true;
        assert_eq!(publish(p, None, Some(rebuilt.clone())), None, "not acked");
        assert!(
            matches!(admission(p, MAIN), Admission::Hold(m) if m.contains("choose Main's folder again"))
        );
        assert_eq!(last()[p.as_str()].list[0].dir, "/Users/me/.claude-custom", "kept");
        // The same folder: taken, and so is the next load's whole list.
        let same = Handshake { lost: true, ..custom.clone() };
        assert!(publish(p, None, Some(same)).is_some());
        assert!(publish(p, Some(2), Some(Handshake { revision: 2, ..custom })).is_some());
        // Nothing known of main's folder: taken.
        let q = &provider("lost_main_unknown");
        assert!(publish(q, None, Some(rebuilt)).is_some());
        forget_for_test(p);
        forget_for_test(q);
    }

    /// A cold start that knows main's custom folder (every acked list is
    /// kept, a single main too), then storage lost: the rebuilt main on the
    /// inherited folder holds, and so does the next load's list from the
    /// file written since (no longer marked lost) until main's folder is
    /// the known one again; then a new main session is admitted.
    #[test]
    fn a_lost_main_holds_across_loads_until_its_folder_is_known_again() {
        let p = &provider("lost_across_loads");
        let mut custom = handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
        custom.list[0].dir = "/Users/me/.claude-custom".into();
        let kept = lists::Entry { publication: 1, shake: custom.clone() };
        restore_lists(false, Some(BTreeMap::from([(p.clone(), kept)])));
        let rebuilt = handshake_for_test(1, MAIN, &[(MAIN, "Main")]);
        let lost = Handshake { lost: true, ..rebuilt.clone() };
        assert_eq!(publish(p, Some(1), Some(lost)), None, "the lost load holds");
        assert!(
            matches!(admission(p, MAIN), Admission::Hold(m) if m.contains("choose Main's folder again"))
        );
        // The next load reads the file written since: not marked lost.
        assert_eq!(publish(p, Some(2), Some(rebuilt)), None, "still held");
        assert!(matches!(admission(p, MAIN), Admission::Hold(_)));
        // Main on its known folder again: taken, and a new session runs.
        let again = Handshake { revision: 2, ..custom };
        assert!(publish(p, Some(3), Some(again.clone())).is_some());
        assert_eq!(admission_at(p, MAIN, Some(3)), Admission::Pending, "until its ack");
        publish_acked_by_for_test(p, Some(3), again);
        assert_eq!(admission_at(p, MAIN, Some(3)), Admission::Ready(Some(2)));
        forget_for_test(p);
    }

    /// The launch check stays outstanding through a publication, its
    /// provider's replacement by one without accounts and the stale ack:
    /// only its own results end it, and then main on Work's folder holds.
    #[cfg(unix)]
    #[test]
    fn the_launch_check_stands_until_its_results_are_in() {
        let base = std::env::temp_dir().join(format!("hal-accounts-{}", uuid::Uuid::new_v4()));
        let (work, alias) = (base.join("work"), base.join("alias"));
        std::fs::create_dir_all(&work).unwrap();
        std::os::unix::fs::symlink(&work, &alias).unwrap();
        let p = &provider("launch_check_stands");
        let kept = lists::Entry { publication: 1, shake: two_on(1, &alias, &work) };
        restore_lists(true, Some(BTreeMap::from([(p.clone(), kept)])));
        let ack = publish(p, None, Some(two_on(2, &alias, &work))).expect("an ack is owed");
        assert!(unchecked().contains(p.as_str()), "a publication doesn't end it");
        // An older build replaces the provider, and the ack comes back stale.
        assert_eq!(publish(p, None, None), None);
        let app = gpui::TestAppContext::single();
        app.update(|cx| deliver_ack(&ack, BTreeMap::new(), Vec::new(), cx));
        assert!(unchecked().contains(p.as_str()));
        assert_eq!(admission(p, MAIN), Admission::Pending);
        assert_eq!(owner_of_folder(p, &alias), Owner::Unknown);
        // The launch check's results.
        launch_checked(p.clone(), resolve(&trusted()[p.as_str()].folders(p)));
        assert!(matches!(admission(p, MAIN), Admission::Hold(m) if m.contains("same folder")));
        assert_eq!(owner_of_folder(p, &alias), Owner::Account("work".into()));
        forget_for_test(p);
        std::fs::remove_dir_all(base).unwrap();
    }

    /// An entry on disk this run never read or wrote is replaced even
    /// when its number is the same as this write's, or higher: what's on
    /// disk after is this run's list.
    #[test]
    fn an_unread_entry_with_the_same_number_is_replaced() {
        let dir = std::env::temp_dir().join(format!("hal-accounts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = lists::path_in(&dir);
        let p = &provider("same_number");
        let ours = lists::Entry {
            publication: lists::next_publication(),
            shake: Handshake { challenge: String::new(), ..two(2) },
        };
        let mut old = ours.clone();
        old.shake.list[1].dir = "/Users/me/.claude-elsewhere".into();
        for theirs in [ours.publication, ours.publication + 1] {
            let unread = lists::Entry { publication: theirs, ..old.clone() };
            let file = BTreeMap::from([(p.clone(), unread)]);
            std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
            forget_for_test(p);
            lists::forget_for_test(p);
            assert!(lists::write_at(&path, p, &ours).unwrap(), "number {theirs}");
            assert_eq!(lists::read(&path).unwrap().unwrap()[p.as_str()], ours);
        }
        // Once it's this run's own, an older one doesn't replace it.
        let older = lists::Entry { publication: ours.publication - 1, ..old };
        assert!(!lists::write_at(&path, p, &older).unwrap());
        assert_eq!(lists::read(&path).unwrap().unwrap()[p.as_str()], ours);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The tests that number publications past what this run gave out: the
    /// counters are the process's, so one test's jump would make another's
    /// unread number look known.
    static COUNTERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// After a launch, before the provider says anything: whether accounts
    /// were used, and which accounts exist, come from the store, and a
    /// compatibility start on `main` waits for its folder check.
    #[test]
    fn a_cold_start_reads_the_store() {
        let p = &provider("cold_start");
        let kept = lists::Entry {
            publication: 1,
            shake: Handshake { challenge: String::new(), ..two(3) },
        };
        restore_lists(true, Some(BTreeMap::from([(p.clone(), kept)])));
        assert!(accounts_used(p));
        assert!(check_named(p, "work").is_ok());
        assert!(check_named(p, "personal").unwrap_err().contains("Work (work)"));
        assert_eq!(admission(p, MAIN), Admission::Pending, "its folders aren't checked yet");
        // The check found main on Work's folder: main holds.
        unchecked().remove(p.as_str());
        set_colliding(p, BTreeMap::from([(MAIN.to_owned(), "work".to_owned())]));
        assert!(matches!(admission(p, MAIN), Admission::Hold(m) if m.contains("same folder")));
        forget_for_test(p);
        // A store that never had accounts.
        let q = &provider("cold_start_none");
        restore_lists(false, None);
        assert!(!accounts_used(q));
        assert!(check_named(q, "work").is_err(), "nothing named before it's known");
        assert!(check_named(q, MAIN).is_ok());
        forget_for_test(q);
    }

    #[test]
    fn checking_a_named_account() {
        let p = &provider("checking_a_named_account");
        assert!(check_named("hal.local", MAIN).is_err(), "no accounts there");
        // Not said yet, nothing in the store: only main.
        assert!(check_named(p, MAIN).is_ok());
        assert!(check_named(p, "work").is_err());
        publish_acked_for_test(p, two(1));
        assert!(check_named(p, "work").is_ok());
        let err = check_named(p, "personal").unwrap_err();
        assert!(err.contains("Work (work)"), "{err}");
        assert!(check_named(p, "Bad Id").is_err());
        forget_for_test(p);
    }
}
