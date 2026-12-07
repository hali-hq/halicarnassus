//! The providers' last account lists on disk: `accounts.json` in the data
//! dir, beside the store and not in it, since `hal query` reads every table
//! there and these name each account's folder.
//!
//! Each provider's list carries the number of the publication it came from
//! ([`super::publish`]); a write that isn't newer than what's on disk
//! changes nothing, so a slow worker for an older list (of this load or an
//! earlier one) never overwrites a newer one.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use super::Handshake;

/// Its name in the data dir.
const FILE: &str = "accounts.json";

/// Where this app keeps it: set by [`super::restore`].
static PATH: OnceLock<PathBuf> = OnceLock::new();

/// One write at a time, so each reads what the last one wrote. Taken
/// before [`RECORDED`], never while holding it.
static WRITING: Mutex<()> = Mutex::new(());

/// The last publication's number ([`next_publication`]): it orders the
/// writes, across loads, and across launches from what the file had.
static PUBLICATIONS: AtomicU64 = AtomicU64::new(0);

/// By provider, the entry this run last read at launch or wrote: an entry
/// on disk that isn't it came from a file this run couldn't read
/// ([`write_at`]). Taken last: [`super::restore_lists`] takes it holding
/// `last`, `unchecked` and `known`, `write_at` holding [`WRITING`]; nothing
/// is taken while it's held.
static RECORDED: Mutex<BTreeMap<String, Entry>> = Mutex::new(BTreeMap::new());

fn recorded() -> std::sync::MutexGuard<'static, BTreeMap<String, Entry>> {
    RECORDED.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A new publication's number: after every one given out this run and
/// every one this run has seen on disk.
pub(super) fn next_publication() -> u64 {
    PUBLICATIONS.fetch_add(1, Ordering::AcqRel) + 1
}

/// Note `provider`'s entry read at launch: later publications come after
/// it, and it's this run's record of what's on disk.
pub(super) fn seen(provider: &str, entry: &Entry) {
    PUBLICATIONS.fetch_max(entry.publication, Ordering::AcqRel);
    recorded().insert(provider.to_owned(), entry.clone());
}

/// A provider's last list, and the publication it came from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Entry {
    pub publication: u64,
    pub shake: Handshake,
}

/// The file in `data_dir`.
pub(super) fn path_in(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

/// Keep `path` for [`write`]: once, at launch.
pub(super) fn use_path(path: PathBuf) {
    // A second launch in one process (tests) keeps the first.
    PATH.set(path).ok();
}

/// What's at `path`: `None` if there's no file.
pub(super) fn read(path: &Path) -> anyhow::Result<Option<BTreeMap<String, Entry>>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("{} can't be read", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("couldn't read {}", path.display())),
    }
}

/// Keep `entry` as `provider`'s list in this app's file, unless what's
/// there came from a later publication: whether it was written. Waits for
/// the disk: never on the main thread.
pub(super) fn write(provider: &str, entry: &Entry) -> anyhow::Result<bool> {
    let path = PATH.get().context("the accounts file isn't known yet")?;
    write_at(path, provider, entry)
}

/// [`write`] to `path`.
pub(super) fn write_at(path: &Path, provider: &str, entry: &Entry) -> anyhow::Result<bool> {
    let _one = WRITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // A file that couldn't be read (a transient error, say) isn't written
    // over: this write fails, and the caller retries or logs it. One that
    // won't parse is kept aside whole, then started over, rather than
    // blocking every account added from now on: the guard is in the store,
    // and the providers publish their lists again at each load.
    let mut lists = match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<BTreeMap<String, Entry>>(&bytes) {
            Ok(lists) => lists,
            Err(err) => {
                let aside = crate::store::keep_aside(path)?;
                log!(
                    "[accounts] {} can't be read ({err}): kept at {}, written anew",
                    path.display(),
                    aside.map_or_else(
                        || "nowhere (it's gone)".to_owned(),
                        |a| a.display().to_string()
                    )
                );
                BTreeMap::new()
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(err) => {
            return Err(err).with_context(|| {
                format!("couldn't read {}, so it isn't written over", path.display())
            });
        }
    };
    let lists = &mut lists;
    for on_disk in lists.values() {
        // Later publications come after every one on disk.
        PUBLICATIONS.fetch_max(on_disk.publication, Ordering::AcqRel);
    }
    // Only the entry this run read or wrote can be newer than this one: any
    // other (from a file the launch couldn't read) is replaced, whatever its
    // number.
    let ours = recorded().get(provider).cloned();
    if lists.get(provider).is_some_and(|on_disk| {
        ours.as_ref() == Some(on_disk) && on_disk.publication >= entry.publication
    }) {
        return Ok(false);
    }
    lists.insert(provider.to_owned(), entry.clone());
    crate::store::write_durable(path, &serde_json::to_vec(&*lists)?)?;
    recorded().insert(provider.to_owned(), entry.clone());
    Ok(true)
}

/// Forget this run's record of `provider`'s entry (tests).
#[cfg(test)]
pub(super) fn forget_for_test(provider: &str) {
    recorded().remove(provider);
}
