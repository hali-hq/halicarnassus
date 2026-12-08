//! Where the user went lately, most recent first, shared by every plugin
//! (`host::visit` / `host::recent`), so ⌘K and the tiling layout's pane
//! picker agree on what "recent" means. Keys are references (`thread:…`,
//! `file:…`, `panel:…`) or a plugin's own (`command:<id>`).
//!
//! The host notes what it sees: the thread that becomes active, and the place
//! behind the focused view (see `screen::place_at`). Plugins note the rest.
//!
//! Saved to `recent.json` in the data dir. Moving between panes visits
//! often, so saving waits for a quiet moment ([`SAVE_DELAY`]) and writes off
//! the main thread, one write at a time; quitting and `hal restart` save
//! whatever is still pending, synchronously.

use std::{
    sync::{Mutex, PoisonError},
    time::Duration,
};

use gpui::{App, AppContext as _, Global};

use crate::store;

/// Keys kept at most.
const MAX: usize = 200;
/// Longer keys are ignored: a reference is far shorter, and every plugin is
/// handed the whole list.
const MAX_KEY_BYTES: usize = 1024;
/// How long the list has to stay unchanged before it's saved.
const SAVE_DELAY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Recent {
    /// Most recent first, no duplicates.
    keys: Vec<String>,
    /// Bumped on every change; `queued` is the one last handed to a write.
    generation: u64,
    queued: u64,
    /// A save is waiting for its delay or writing.
    saving: bool,
}

impl Global for Recent {}

/// Writes go one at a time, and an older list never replaces a newer one:
/// a background write can still be running when quitting saves the latest.
/// Holds the generation last written.
#[expect(
    clippy::mutex_integer,
    reason = "the lock is held across the file write, so writes go one at a time"
)]
static WRITTEN: Mutex<u64> = Mutex::new(0);

fn path() -> std::path::PathBuf {
    store::data_dir().join("recent.json")
}

/// Read the saved list (at startup), and save what's pending on quit.
#[cfg_attr(
    dylint_lib = "hal_lints",
    expect(
        blocking_io_on_foreground,
        reason = "startup: reads the saved list once, before anything shows it"
    )
)]
pub fn init(cx: &mut App) {
    let keys = match std::fs::read(path()) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            log!("[recent] {} is unreadable, starting afresh: {err}", path().display());
            Vec::new()
        }),
        // Not saved yet.
        Err(_) => Vec::new(),
    };
    cx.set_global(Recent { keys, ..Recent::default() });
    cx.on_app_quit(|cx| {
        flush(cx);
        async {}
    })
    .detach();
}

/// Most recent first.
pub fn keys(cx: &App) -> Vec<String> {
    cx.try_global::<Recent>().map(|r| r.keys.clone()).unwrap_or_default()
}

/// The user went to `key`: it moves to the front, and a save is scheduled
/// if that changed anything.
pub fn visit(key: &str, cx: &mut App) {
    if key.is_empty() || key == "thread:" || key.len() > MAX_KEY_BYTES {
        return;
    }
    let recent = cx.default_global::<Recent>();
    if !bump(&mut recent.keys, key) {
        return;
    }
    changed(cx);
}

/// Drop the keys `gone` says went with what they named (a computer that was
/// forgotten), and save if any did.
pub fn forget(gone: impl Fn(&str) -> bool, cx: &mut App) {
    let Some(recent) = cx.try_global::<Recent>() else { return };
    if !recent.keys.iter().any(|k| gone(k)) {
        return;
    }
    cx.global_mut::<Recent>().keys.retain(|k| !gone(k));
    changed(cx);
}

/// The list changed: tell pickers, and schedule a save.
fn changed(cx: &mut App) {
    let recent = cx.default_global::<Recent>();
    recent.generation += 1;
    let saving = std::mem::replace(&mut recent.saving, true);
    // Pickers and ⌘K list what's recent first.
    super::interests::bump(
        super::interests::Change::topic(super::runtime::wit::hal::plugin::host::Topic::Catalog),
        cx,
    );
    if saving {
        return;
    }
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(SAVE_DELAY).await;
            // Changed again while waiting: wait for it to settle.
            let Some((generation, bytes)) = cx.update(|cx| {
                let recent = cx.default_global::<Recent>();
                if recent.queued == recent.generation {
                    recent.saving = false;
                    return None;
                }
                recent.queued = recent.generation;
                Some((recent.generation, snapshot(&recent.keys)?))
            }) else {
                break;
            };
            cx.background_spawn(async move { write(generation, &bytes) }).await;
        }
    })
    .detach();
}

/// Save what's pending now, on this thread (quitting, `hal restart`).
pub fn flush(cx: &mut App) {
    let Some(recent) = cx.try_global::<Recent>() else {
        return;
    };
    if let Some(bytes) = snapshot(&recent.keys) {
        write(recent.generation, &bytes);
    }
}

fn snapshot(keys: &[String]) -> Option<Vec<u8>> {
    serde_json::to_vec(keys).map_err(|err| log!("[recent] couldn't serialize: {err}")).ok()
}

/// Write generation `generation` of the list unless a newer one is there.
fn write(generation: u64, bytes: &[u8]) {
    let mut written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
    if generation <= *written {
        return;
    }
    match store::write_atomic(&path(), bytes) {
        Ok(()) => *written = generation,
        Err(err) => log!("[recent] couldn't save {}: {err:#}", path().display()),
    }
}

/// Move `key` to the front of `keys`, keeping at most [`MAX`]. False if it
/// was there already. Allocates only for a key that's new to the list.
fn bump(keys: &mut Vec<String>, key: &str) -> bool {
    match keys.iter().position(|k| k == key) {
        Some(0) => false,
        Some(ix) => {
            keys[..=ix].rotate_right(1);
            true
        }
        None => {
            keys.truncate(MAX - 1);
            keys.insert(0, key.to_owned());
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bump_moves_to_the_front_and_caps() {
        let mut keys: Vec<String> = Vec::new();
        assert!(bump(&mut keys, "a"));
        assert!(bump(&mut keys, "b"));
        assert!(bump(&mut keys, "c"));
        assert!(!bump(&mut keys, "c"));
        assert!(bump(&mut keys, "a"));
        assert_eq!(keys, ["a", "c", "b"]);
        for n in 0..MAX + 5 {
            bump(&mut keys, &n.to_string());
        }
        assert_eq!(keys.len(), MAX);
        assert_eq!(keys[0], (MAX + 4).to_string());
        assert_eq!(keys[MAX - 1], 5.to_string());
    }
}
