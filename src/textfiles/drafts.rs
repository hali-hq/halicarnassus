//! The drafts of the files plugins' views edit: one per plugin and file
//! (its canonical path), whichever handles and views show it.
//!
//! A draft loads on a background thread when a view of an editable file
//! gets the keyboard, and is dropped once it's clean and no view of it has
//! the keyboard. One with changes stays until it's saved or discarded, shown
//! or not, and is handed over across a restart in place. While a draft
//! exists its file is watched: a change on disk reloads a clean draft and
//! raises the "changed on disk" bar over one with changes. Loads, saves,
//! disk checks and searches run on background threads; each result is
//! checked against the job it was for, so a stale one is dropped.
//!
//! The plugin hears `file-changed` for its handles of the file when what
//! `file-edit-state` says changes (not per keystroke).

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use gpui::{App, Global, Task};
use serde::{Deserialize, Serialize};

use super::{
    Find,
    disk::{self, Saved, Stamp},
    draft::{self, Draft, OnDisk, Pos, Sel},
};
use crate::{
    plugins::{interests, registry, runtime::t},
    watcher::{self, Scope, WatchId},
};

/// After an edit, the draft is searched again this much later.
const REFIND: Duration = Duration::from_millis(150);

/// (plugin id, canonical path).
pub type Key = (String, PathBuf);

#[derive(Default)]
pub struct Drafts {
    map: HashMap<Key, Entry>,
    /// The draft a view of which has the keyboard.
    focused: Option<Key>,
}

impl Global for Drafts {}

struct Entry {
    /// None while it loads.
    draft: Option<Box<Draft>>,
    /// The latest load or disk check; a result for another is dropped.
    job: u64,
    watch: Option<WatchId>,
    /// The search of the draft's text (`file-find` while it has one).
    find: RefCell<Option<Arc<Find>>>,
    refind: Option<Task<()>>,
}

/// What `file-edit-state` says about a draft.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub dirty: bool,
    pub saving: bool,
    pub changed_on_disk: Option<OnDisk>,
    pub error: Option<String>,
}

impl From<Info> for t::FileEditInfo {
    fn from(info: Info) -> Self {
        let changed = info.changed_on_disk.map(|c| match c {
            OnDisk::Changed => t::DiskChange::Changed,
            OnDisk::Deleted => t::DiskChange::Deleted,
        });
        t::FileEditInfo {
            dirty: info.dirty,
            saving: info.saving,
            changed_on_disk: changed,
            error: info.error,
        }
    }
}

fn next_job() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn entry<'a>(key: &Key, cx: &'a App) -> Option<&'a Entry> {
    cx.try_global::<Drafts>()?.map.get(key)
}

fn entry_mut<'a>(key: &Key, cx: &'a mut App) -> Option<&'a mut Entry> {
    cx.default_global::<Drafts>().map.get_mut(key)
}

/// `key`'s draft, once loaded.
pub fn get<'a>(key: &Key, cx: &'a App) -> Option<&'a Draft> {
    entry(key, cx)?.draft.as_deref()
}

/// `key` has a draft, loaded or loading.
pub fn exists(key: &Key, cx: &App) -> bool {
    entry(key, cx).is_some()
}

pub fn info(key: &Key, cx: &App) -> Option<Info> {
    let draft = get(key, cx)?;
    Some(Info {
        dirty: draft.dirty(),
        saving: draft.saving,
        changed_on_disk: draft.changed_on_disk.map(|(change, _)| change),
        error: draft.error.clone(),
    })
}

/// Change `key`'s draft; the plugin hears if its [`Info`] changed.
pub fn update<R>(key: &Key, cx: &mut App, f: impl FnOnce(&mut Draft) -> R) -> Option<R> {
    let before = info(key, cx);
    let result = f(entry_mut(key, cx)?.draft.as_deref_mut()?);
    if info(key, cx) != before {
        announce(key, cx);
    }
    Some(result)
}

/// Tell the plugin, once this update is over, that its handles of `key`'s
/// file changed.
fn announce(key: &Key, cx: &mut App) {
    let handles = super::handles_of(key);
    let plugin = key.0.clone();
    cx.defer(move |cx| {
        for handle in handles {
            if let Err(err) = registry::deliver(&plugin, &t::HostEvent::FileChanged(handle), cx) {
                plugin_log!(&plugin, "[files] {plugin}: {err}");
            }
        }
        interests::bump(interests::Change::plugin(&plugin), cx);
    });
}

/// A view of `key` got the keyboard: load its draft if it has none.
pub fn focus(key: &Key, cx: &mut App) {
    let drafts = cx.default_global::<Drafts>();
    // The last one's view may have closed with the keyboard: no blur came.
    let last = drafts.focused.replace(key.clone()).filter(|last| last != key);
    if !drafts.map.contains_key(key) {
        load(key.clone(), cx);
    }
    if let Some(last) = last {
        release(&last, cx);
    }
}

/// A view of `key` lost the keyboard (`still`: another view of it has it).
pub fn blur(key: &Key, still: bool, cx: &mut App) {
    let drafts = cx.default_global::<Drafts>();
    if !still && drafts.focused.as_ref() == Some(key) {
        drafts.focused = None;
    }
    release(key, cx);
}

/// Drop `key`'s draft if it's clean, not saving, and no view of it has the
/// keyboard.
fn release(key: &Key, cx: &mut App) {
    let drafts = cx.default_global::<Drafts>();
    let idle = drafts.focused.as_ref() != Some(key)
        && drafts
            .map
            .get(key)
            .is_some_and(|e| e.draft.as_ref().is_none_or(|d| !d.dirty() && !d.saving));
    if idle {
        discard(key, cx);
    }
}

/// Drop `key`'s draft, whatever it holds.
fn discard(key: &Key, cx: &mut App) {
    let loud = info(key, cx).is_some_and(|i| i != Info::default());
    let Some(entry) = cx.default_global::<Drafts>().map.remove(key) else { return };
    if let Some(find) = entry.find.take() {
        find.cancel.store(true, Ordering::Relaxed);
    }
    if let Some(id) = entry.watch {
        watcher::unwatch(id, cx);
    }
    if loud {
        announce(key, cx);
    }
    crate::ui::file_view::draft_changed(key, Some(0), cx);
}

fn load(key: Key, cx: &mut App) {
    let job = next_job();
    let entry = Entry { draft: None, job, watch: None, find: RefCell::default(), refind: None };
    cx.default_global::<Drafts>().map.insert(key.clone(), entry);
    let path = key.1.clone();
    let task = cx.background_executor().spawn(async move { draft::load(&path) });
    cx.spawn(async move |cx| {
        let loaded = task.await;
        cx.update(|cx| loaded_as(&key, job, loaded, cx));
    })
    .detach();
}

/// A load finished: keep it unless it's stale.
fn loaded_as(key: &Key, job: u64, loaded: Result<Draft, String>, cx: &mut App) {
    let Some(entry) = entry_mut(key, cx).filter(|e| e.job == job && e.draft.is_none()) else {
        return;
    };
    match loaded {
        Ok(draft) => {
            entry.draft = Some(Box::new(draft));
            watch(key, cx);
            // Carry the search the plugin had going over to the draft.
            if let Some(find) = super::files_of(key).iter().find_map(|f| f.current_find()) {
                search(key, &find.query, find.case_sensitive, cx);
            }
        }
        Err(why) => fail(key, &why, cx),
    }
    crate::ui::file_view::draft_changed(key, None, cx);
}

/// Loading `key`'s (clean) draft failed. Its content can't be edited:
/// its views go read-only. A read that failed (the file is gone for a
/// moment, say) only drops the draft: the next focus tries again.
fn fail(key: &Key, why: &str, cx: &mut App) {
    if draft::refusal(why) {
        refuse(key, why, cx);
    } else {
        log!("[files] can't load {} for editing: {why}", key.1.display());
        discard(key, cx);
    }
}

/// `key`'s file can't be edited: its views go read-only, and the plugin
/// hears (`file-edit` now says why).
fn refuse(key: &Key, why: &str, cx: &mut App) {
    for file in super::files_of(key) {
        *file.refused.lock().unwrap() = Some(why.to_owned());
    }
    discard(key, cx);
    announce(key, cx);
}

fn watch(key: &Key, cx: &mut App) {
    let handler: watcher::Handler = {
        let key = key.clone();
        Rc::new(move |change, cx| {
            if change.is_ok() {
                check(&key, cx);
            }
        })
    };
    match watcher::watch(&key.1, Scope::Path, handler, cx) {
        Ok(id) => {
            if let Some(entry) = entry_mut(key, cx) {
                entry.watch = Some(id);
            }
        }
        Err(err) => log!("[files] can't watch {} for changes: {err}", key.1.display()),
    }
}

/// Look at the file on disk (the watcher saw it change).
fn check(key: &Key, cx: &mut App) {
    let job = next_job();
    match entry_mut(key, cx) {
        // A save looks once it's done.
        Some(entry) if entry.draft.as_ref().is_some_and(|d| !d.saving) => entry.job = job,
        _ => return,
    }
    let path = key.1.clone();
    let task = cx.background_executor().spawn(async move { disk::stamp(&path) });
    let key = key.clone();
    cx.spawn(async move |cx| {
        let now = task.await;
        cx.update(|cx| checked(&key, job, now.ok(), cx));
    })
    .detach();
}

fn checked(key: &Key, job: u64, now: Option<Stamp>, cx: &mut App) {
    let Some(now) = now else { return };
    let Some(draft) = entry(key, cx).filter(|e| e.job == job).and_then(|e| e.draft.as_deref())
    else {
        return;
    };
    if now == draft.disk || Some(now) == draft.seen || draft.saving {
        return;
    }
    if draft.dirty() {
        let change = if now.missing() { OnDisk::Deleted } else { OnDisk::Changed };
        update(key, cx, |d| d.changed_on_disk = Some((change, now)));
        return;
    }
    // Clean: load it again (a newer check starts another, and this one's
    // result is dropped).
    let path = key.1.clone();
    let task = cx.background_executor().spawn(async move { draft::load(&path) });
    let key = key.clone();
    cx.spawn(async move |cx| {
        let loaded = task.await;
        cx.update(|cx| reloaded(&key, job, loaded, cx));
    })
    .detach();
}

fn reloaded(key: &Key, job: u64, loaded: Result<Draft, String>, cx: &mut App) {
    let Some(entry) = entry_mut(key, cx).filter(|e| e.job == job) else { return };
    let Some(draft) = entry.draft.as_deref_mut() else { return };
    if draft.dirty() || draft.saving {
        // Typed into meanwhile: the bar, not a reload.
        check(key, cx);
        return;
    }
    match loaded {
        Ok(mut fresh) => {
            fresh.sel = Sel::caret(fresh.clamp(Pos::new(draft.sel.head.line, 0)));
            *draft = fresh;
            edited(key, cx);
            crate::ui::file_view::draft_changed(key, Some(0), cx);
        }
        Err(why) => fail(key, &why, cx),
    }
}

/// Save `key`'s draft on a background thread (once more after the one
/// running, if one is).
pub fn save(key: &Key, cx: &mut App) -> Result<(), String> {
    let started = update(key, cx, |d| {
        if d.saving {
            d.save_again = true;
            return None;
        }
        if !d.dirty() {
            return None;
        }
        d.saving = true;
        d.error = None;
        let (rope, state) = d.start_save();
        Some((rope, state, d.disk, d.seen))
    });
    let Some((rope, state, on_disk, seen)) = started.ok_or("There are no changes to save.")? else {
        return Ok(());
    };
    let path = key.1.clone();
    let task =
        cx.background_executor().spawn(async move { disk::save(&path, &rope, on_disk, seen) });
    let key = key.clone();
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| saved(&key, state, result, cx));
    })
    .detach();
    Ok(())
}

fn saved(key: &Key, state: u64, result: Result<Saved, String>, cx: &mut App) {
    let again = update(key, cx, |d| {
        d.saving = false;
        match result {
            Ok(Saved::Written(stamp)) => {
                d.saved = Some(state);
                d.disk = stamp;
                d.seen = None;
                d.changed_on_disk = None;
            }
            Ok(Saved::Changed(stamp)) => {
                let change = if stamp.missing() { OnDisk::Deleted } else { OnDisk::Changed };
                d.changed_on_disk = Some((change, stamp));
            }
            Err(why) => d.error = Some(why),
        }
        std::mem::take(&mut d.save_again)
    });
    if again == Some(true) {
        if let Err(err) = save(key, cx) {
            log!("[files] couldn't save {} again: {err}", key.1.display());
        }
        return;
    }
    // A change while it saved.
    check(key, cx);
    release(key, cx);
}

/// The bar's answer: `keep` the text over the change on disk, or drop the
/// draft (the view shows the disk again). Not while it saves.
pub fn resolve(key: &Key, keep: bool, cx: &mut App) {
    if keep {
        update(key, cx, |d| {
            if let Some((_, stamp)) = d.changed_on_disk.take() {
                d.seen = Some(stamp);
            }
        });
        return;
    }
    if get(key, cx).is_some_and(|d| d.saving) {
        return;
    }
    discard(key, cx);
    if cx.default_global::<Drafts>().focused.as_ref() == Some(key) {
        load(key.clone(), cx);
    }
}

/// Search `key`'s draft for `query`, unless that's the search it has.
pub fn find(key: &Key, query: &str, case_sensitive: bool, cx: &App) {
    let same = entry(key, cx)
        .and_then(|e| e.find.borrow().clone())
        .is_some_and(|f| f.query == query && f.case_sensitive == case_sensitive);
    if !same {
        search(key, query, case_sensitive, cx);
    }
}

/// Search the draft's text as it is now, on a background thread.
fn search(key: &Key, query: &str, case_sensitive: bool, cx: &App) {
    let Some(entry) = entry(key, cx) else { return };
    if let Some(old) = entry.find.take() {
        old.cancel.store(true, Ordering::Relaxed);
    }
    let Some(rope) = entry.draft.as_ref().map(|d| d.rope.clone()) else { return };
    if query.is_empty() || query.len() > super::MAX_QUERY {
        return;
    }
    let find = Arc::new(Find::new(query, case_sensitive));
    *entry.find.borrow_mut() = Some(find.clone());
    let worker = find.clone();
    let spawned = std::thread::Builder::new()
        .name("draft-find".into())
        .spawn(move || worker.search_rope(&rope));
    if spawned.is_err() {
        find.progress.lock().unwrap().done = true;
    }
}

/// The search of `key`'s draft, if it has one.
pub fn current_find(key: &Key, cx: &App) -> Option<Arc<Find>> {
    entry(key, cx)?.find.borrow().clone()
}

/// `key`'s text changed: its search stops, and starts again in a moment.
pub fn edited(key: &Key, cx: &mut App) {
    let Some(find) = current_find(key, cx) else { return };
    find.cancel.store(true, Ordering::Relaxed);
    let again = key.clone();
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(REFIND).await;
        cx.update(|cx| search(&again, &find.query, find.case_sensitive, cx));
    });
    if let Some(entry) = entry_mut(key, cx) {
        entry.refind = Some(task);
    }
}

// ---- Restart in place ---------------------------------------------------------------

/// A draft with changes, handed over to the next build.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftHandoff {
    pub plugin: String,
    pub path: PathBuf,
    pub text: String,
    pub sel: Sel,
    pub disk: Stamp,
}

/// Every draft with changes, shown or not.
pub fn export(cx: &App) -> Vec<DraftHandoff> {
    let Some(drafts) = cx.try_global::<Drafts>() else { return Vec::new() };
    let dirty = drafts
        .map
        .iter()
        .filter_map(|(key, e)| Some((key, e.draft.as_deref().filter(|d| d.dirty())?)));
    dirty
        .map(|((plugin, path), d)| DraftHandoff {
            plugin: plugin.clone(),
            path: path.clone(),
            text: d.rope.to_string(),
            sel: d.sel,
            disk: d.disk,
        })
        .collect()
}

static HANDED: Mutex<Vec<DraftHandoff>> = Mutex::new(Vec::new());

/// Drafts from the previous build, put in place by [`adopt`].
pub fn import(drafts: Vec<DraftHandoff>) {
    *HANDED.lock().unwrap() = drafts;
}

/// Put the drafts handed over in place, before plugins load (their views and
/// `file-edit-state` find them). A draft whose file is gone is written to
/// `recovered/` in the data folder, and a toast says where.
pub fn adopt(cx: &mut App) {
    let handed = std::mem::take(&mut *HANDED.lock().unwrap());
    let recovered = adopt_into(handed, &crate::locations::data_dir().join("recovered"), cx);
    if recovered.is_empty() {
        return;
    }
    let names: Vec<String> = recovered.iter().map(|p| p.display().to_string()).collect();
    let spec = t::NotificationSpec {
        key: String::new(),
        kind: "files.recovered".into(),
        level: t::NotificationLevel::Warning,
        title: "Unsaved text of deleted files was kept".into(),
        body: Some(names.join("\n")),
        open: None,
        actions: Vec::new(),
        sticky: true,
    };
    if let Err(err) = crate::plugins::notifications::notify_from_hal(spec, cx) {
        log!("[files] kept unsaved text in {}: {err}", names.join(", "));
    }
}

/// [`adopt`], recovering into `folder`: the files written there.
#[cfg_attr(
    dylint_lib = "hal_lints",
    expect(
        blocking_io_on_foreground,
        reason = "once, at a restart in place, before the window shows"
    )
)]
fn adopt_into(handed: Vec<DraftHandoff>, folder: &Path, cx: &mut App) -> Vec<PathBuf> {
    let mut recovered = Vec::new();
    for h in handed {
        if !h.path.exists() {
            match recover(&h, folder) {
                Ok(path) => recovered.push(path),
                Err(err) => {
                    log!("[files] couldn't keep the unsaved text of {}: {err}", h.path.display())
                }
            }
            continue;
        }
        let mut draft = Draft::new(&h.text, h.disk);
        draft.saved = None;
        draft.sel = Sel { anchor: draft.clamp(h.sel.anchor), head: draft.clamp(h.sel.head) };
        let key = (h.plugin, h.path);
        let entry = Entry {
            draft: Some(Box::new(draft)),
            job: 0,
            watch: None,
            find: RefCell::default(),
            refind: None,
        };
        cx.default_global::<Drafts>().map.insert(key.clone(), entry);
        watch(&key, cx);
        // Changed while the app restarted: the bar shows.
        check(&key, cx);
    }
    recovered
}

fn recover(h: &DraftHandoff, folder: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    let name = h.path.file_name().map_or_else(|| "untitled".into(), |n| n.to_string_lossy());
    let path = disk::free_name(folder, &name);
    std::fs::write(&path, &h.text)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Instant};

    use gpui::TestAppContext;

    use super::*;
    use crate::textfiles::draft::Kind;

    fn temp(name: &str, text: &str) -> (PathBuf, Key) {
        let dir = std::env::temp_dir().join(format!("hal-drafts-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        let key = ("test".to_owned(), fs::canonicalize(&path).unwrap());
        (path, key)
    }

    fn text(key: &Key, app: &mut TestAppContext) -> String {
        app.update(|cx| get(key, cx).unwrap().rope.to_string())
    }

    fn info_of(key: &Key, app: &mut TestAppContext) -> Info {
        app.update(|cx| info(key, cx).unwrap())
    }

    fn type_in(key: &Key, typed: &str, app: &mut TestAppContext) {
        app.update(|cx| update(key, cx, |d| d.insert(typed, Kind::Typing, Instant::now())));
    }

    /// Change `path` on disk so its stamp differs (a time ahead, as two
    /// writes in a row can share one).
    fn rewrite(path: &Path, text: &str, ahead: u64) {
        fs::write(path, text).unwrap();
        let when = std::time::SystemTime::now() + Duration::from_secs(ahead);
        fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
    }

    fn job(key: &Key, app: &mut TestAppContext) -> u64 {
        app.update(|cx| entry(key, cx).unwrap().job)
    }

    #[test]
    fn loads_on_focus_and_drops_when_clean_and_unfocused() {
        let mut app = TestAppContext::single();
        let (_, key) = temp("focus.txt", "one\n");
        app.update(|cx| focus(&key, cx));
        assert!(app.update(|cx| exists(&key, cx) && get(&key, cx).is_none()), "loading");
        app.run_until_parked();
        assert_eq!(text(&key, &mut app), "one\n");
        app.update(|cx| blur(&key, false, cx));
        assert!(!app.update(|cx| exists(&key, cx)), "clean and unfocused: dropped");
        // Another view of it still has the keyboard: kept.
        app.update(|cx| focus(&key, cx));
        app.run_until_parked();
        app.update(|cx| blur(&key, true, cx));
        assert!(app.update(|cx| get(&key, cx).is_some()));
        // Its view closed with the keyboard (no blur): dropped once another
        // file's view gets it.
        let (_, other) = temp("focus-other.txt", "two\n");
        app.update(|cx| focus(&key, cx));
        app.update(|cx| focus(&other, cx));
        assert!(!app.update(|cx| exists(&key, cx)));
        // With changes: kept, unfocused.
        app.update(|cx| focus(&key, cx));
        app.run_until_parked();
        type_in(&key, "x", &mut app);
        app.update(|cx| blur(&key, false, cx));
        assert!(info_of(&key, &mut app).dirty);
    }

    #[test]
    fn a_stale_load_is_dropped() {
        let mut app = TestAppContext::single();
        let (_, key) = temp("stale.txt", "disk\n");
        app.update(|cx| focus(&key, cx));
        let first = job(&key, &mut app);
        app.update(|cx| blur(&key, false, cx));
        // Dropped before it loaded: its result goes nowhere.
        app.update(|cx| loaded_as(&key, first, Ok(Draft::new("stale", Stamp::MISSING)), cx));
        assert!(!app.update(|cx| exists(&key, cx)));
        app.update(|cx| focus(&key, cx));
        // An older load finishing after a newer one started is dropped too.
        app.update(|cx| loaded_as(&key, first, Ok(Draft::new("stale", Stamp::MISSING)), cx));
        assert!(app.update(|cx| get(&key, cx).is_none()));
        app.run_until_parked();
        assert_eq!(text(&key, &mut app), "disk\n");
    }

    #[test]
    fn a_file_that_cannot_be_edited_stays_read_only() {
        let app = TestAppContext::single();
        let (_, key) = temp("binary.dat", "a\0b");
        app.update(|cx| focus(&key, cx));
        app.run_until_parked();
        assert!(!app.update(|cx| exists(&key, cx)));
    }

    #[test]
    fn a_read_that_fails_only_drops_the_draft() {
        let app = TestAppContext::single();
        let (path, key) = temp("unreadable.txt", "one\n");
        let file = crate::textfiles::TextFile::open(&path).unwrap();
        crate::textfiles::open_as("test", 9701, file.clone());
        // Gone for a moment (a branch checkout): not refused, tried again
        // at the next focus.
        fs::remove_file(&path).unwrap();
        app.update(|cx| focus(&key, cx));
        app.run_until_parked();
        assert!(!app.update(|cx| exists(&key, cx)));
        assert!(file.refused.lock().unwrap().is_none());
        // Content that can't be edited is refused.
        app.update(|cx| fail(&key, draft::BINARY, cx));
        assert_eq!(file.refused.lock().unwrap().as_deref(), Some(draft::BINARY));
    }

    #[test]
    fn typing_during_a_save_leaves_it_dirty() {
        let mut app = TestAppContext::single();
        let (path, key) = temp("save.txt", "one\n");
        app.update(|cx| focus(&key, cx));
        app.run_until_parked();
        type_in(&key, "x", &mut app);
        app.update(|cx| save(&key, cx)).unwrap();
        assert!(info_of(&key, &mut app).saving);
        type_in(&key, "y", &mut app);
        app.run_until_parked();
        assert_eq!(fs::read_to_string(&path).unwrap(), "xone\n");
        let info = info_of(&key, &mut app);
        assert!(info.dirty && !info.saving && info.error.is_none(), "{info:?}");
        // Saved twice in a row: the second waits for the first.
        app.update(|cx| save(&key, cx)).unwrap();
        app.update(|cx| save(&key, cx)).unwrap();
        app.run_until_parked();
        assert_eq!(fs::read_to_string(&path).unwrap(), "xyone\n");
        assert_eq!(info_of(&key, &mut app), Info::default());
        // A clean draft isn't written.
        app.update(|cx| save(&key, cx)).unwrap();
        assert!(!info_of(&key, &mut app).saving);
        // Nothing to save without a draft.
        app.update(|cx| blur(&key, false, cx));
        assert!(app.update(|cx| save(&key, cx)).is_err());
    }

    #[test]
    fn a_failed_save_says_why_and_keeps_the_text() {
        let mut app = TestAppContext::single();
        let folder = std::env::temp_dir().join(format!("hal-drafts-folder-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("a.txt");
        fs::write(&path, "one\n").unwrap();
        let key = ("test".to_owned(), fs::canonicalize(&path).unwrap());
        app.update(|cx| focus(&key, cx));
        app.run_until_parked();
        type_in(&key, "x", &mut app);
        fs::remove_dir_all(&folder).unwrap();
        app.update(|cx| save(&key, cx)).unwrap();
        app.run_until_parked();
        let info = info_of(&key, &mut app);
        assert_eq!(info.error.as_deref(), Some("its folder no longer exists"));
        assert!(info.dirty && !info.saving);
        assert_eq!(text(&key, &mut app), "xone\n");
    }

    #[test]
    fn changes_on_disk_reload_a_clean_draft_and_raise_the_bar_over_changes() {
        let mut app = TestAppContext::single();
        let (path, key) = temp("disk.txt", "one\n");
        app.update(|cx| focus(&key, cx));
        app.run_until_parked();
        // Clean: loaded again (the watcher's wake, here by hand).
        rewrite(&path, "two\n", 5);
        app.update(|cx| check(&key, cx));
        app.run_until_parked();
        assert_eq!(text(&key, &mut app), "two\n");
        assert_eq!(info_of(&key, &mut app), Info::default());
        // With changes: the bar, and the text stays.
        type_in(&key, "mine ", &mut app);
        rewrite(&path, "three\n", 10);
        app.update(|cx| check(&key, cx));
        app.run_until_parked();
        assert_eq!(info_of(&key, &mut app).changed_on_disk, Some(OnDisk::Changed));
        assert_eq!(text(&key, &mut app), "mine two\n");
        // Saving now doesn't write over it.
        app.update(|cx| save(&key, cx)).unwrap();
        app.run_until_parked();
        assert_eq!(fs::read_to_string(&path).unwrap(), "three\n");
        // Keep mine: the bar goes, and looking again finds nothing new…
        app.update(|cx| resolve(&key, true, cx));
        app.update(|cx| check(&key, cx));
        app.run_until_parked();
        assert_eq!(info_of(&key, &mut app).changed_on_disk, None);
        // …until another change.
        rewrite(&path, "four\n", 15);
        app.update(|cx| check(&key, cx));
        app.run_until_parked();
        assert_eq!(info_of(&key, &mut app).changed_on_disk, Some(OnDisk::Changed));
        // Deleted.
        fs::remove_file(&path).unwrap();
        app.update(|cx| check(&key, cx));
        app.run_until_parked();
        assert_eq!(info_of(&key, &mut app).changed_on_disk, Some(OnDisk::Deleted));
        // Reload: my text goes, the disk's loads (it's focused).
        fs::write(&path, "five\n").unwrap();
        app.update(|cx| resolve(&key, false, cx));
        app.run_until_parked();
        assert_eq!(text(&key, &mut app), "five\n");
        assert!(!info_of(&key, &mut app).dirty);
    }

    #[test]
    fn hands_over_drafts_with_changes_and_recovers_deleted_files() {
        let mut app = TestAppContext::single();
        let (_, kept) = temp("kept.txt", "one\n");
        let (gone_path, gone) = temp("gone.txt", "two\n");
        let (_, clean) = temp("clean.txt", "three\n");
        for (key, typed) in [(&kept, "a"), (&gone, "b"), (&clean, "")] {
            app.update(|cx| focus(key, cx));
            app.run_until_parked();
            if !typed.is_empty() {
                type_in(key, typed, &mut app);
            }
        }
        app.update(|cx| update(&kept, cx, |d| d.move_to(Pos::new(0, 3), true)));
        let mut handed = app.update(|cx| export(cx));
        handed.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            handed.iter().map(|h| h.text.as_str()).collect::<Vec<_>>(),
            ["btwo\n", "aone\n"]
        );
        let json = serde_json::to_string(&handed).unwrap();
        fs::remove_file(&gone_path).unwrap();

        // The next build.
        let next = TestAppContext::single();
        let folder =
            std::env::temp_dir().join(format!("hal-drafts-recovered-{}", std::process::id()));
        fs::remove_dir_all(&folder).ok();
        let recovered =
            next.update(|cx| adopt_into(serde_json::from_str(&json).unwrap(), &folder, cx));
        assert_eq!(recovered, [folder.join("gone.txt")]);
        assert_eq!(fs::read_to_string(&recovered[0]).unwrap(), "btwo\n");
        assert!(next.update(|cx| get(&gone, cx).is_none()));
        let draft =
            next.update(|cx| get(&kept, cx).map(|d| (d.rope.to_string(), d.dirty(), d.sel)));
        let (text, dirty, sel) = draft.unwrap();
        assert_eq!((text.as_str(), dirty), ("aone\n", true));
        assert_eq!(sel, Sel { anchor: Pos::new(0, 1), head: Pos::new(0, 3) });
        next.run_until_parked();
        assert_eq!(
            next.update(|cx| info(&kept, cx)).unwrap().changed_on_disk,
            None,
            "unchanged on disk"
        );
    }
}
