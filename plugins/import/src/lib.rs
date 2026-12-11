//! Import conversations (`hal.import`): bring conversations from other apps
//! in as threads that carry on where they left off.
//!
//! Two halves, which talk only through the host:
//!
//! - **An importer** (`sdk::import`) for Claude Code, Claude Desktop and T3
//!   Code (see `sources`): every Claude Code session in the config folders,
//!   labeled with the app that ran it. It lists them on `import.list` and
//!   reads one on `import.load` (see `transcript`). Once reading files is
//!   allowed that runs in a worker, off the main thread (see `background`);
//!   until then, here, a few files or a few MB per timer tick so no call
//!   runs long.
//! - **The window** (⌘K, *Import conversations…*), which lists what every
//!   importer offers, this one or another plugin, and imports what you
//!   pick. Keyboard first: ↑↓ move, ⇧↑↓ or ⇧Space mark, ⌘A marks all shown,
//!   ↵ imports (or opens one imported already), ⇥ switches app. Every key
//!   can be rebound in Settings.

mod background;
mod sources;
mod time;
mod transcript;

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    fmt::Write as _,
};

use hal_sdk::{
    import::{self, Conversation, Importable, Listed, Request},
    interests::{Interest, Topic},
    process::{Output, Spawn},
    *,
};
use sources::{Places, Scanner, Session};
use transcript::Reader;

const ID: &str = "hal.import";
const WINDOW: &str = "import";
const INPUT: &str = "query";
const LIST: &str = "offers";
const T3_PROCESS: &str = "t3-query";
/// Transcripts summarized per tick while listing.
const FILES_PER_TICK: usize = 24;
/// A scan not done in the worker after this long is taken as lost.
const SCAN_LOST_SECS: u64 = 60;
/// Bytes of a transcript read per tick while importing it.
const LOAD_CHUNK: u32 = 4 << 20;

/// The keys the window takes, by name (rebindable), and their defaults.
const KEYS: &[(&str, &str, &[&str])] = &[
    ("up", "Previous conversation", &["up", "ctrl-p"]),
    ("down", "Next conversation", &["down", "ctrl-n"]),
    ("mark-up", "Mark and move up", &["shift-up"]),
    ("mark-down", "Mark and move down", &["shift-down"]),
    ("mark", "Mark or unmark", &["shift-space"]),
    ("mark-all", "Mark all shown, or none", &["cmd-a"]),
    ("import", "Import (or open)", &["enter"]),
    ("next-source", "Next app", &["tab"]),
    ("previous-source", "Previous app", &["shift-tab"]),
    ("rescan", "Look again", &["cmd-r"]),
];

/// A transcript being read for `import.load`.
struct Loading {
    id: String,
    session: Session,
    offset: u64,
    reader: Reader,
}

/// A row of the window: an importer's offer.
#[derive(Clone)]
struct Row {
    plugin: String,
    listed: Listed,
}

impl Row {
    fn key(&self) -> (String, String) {
        (self.plugin.clone(), self.listed.offer.id.clone())
    }
}

#[derive(Default)]
struct Import {
    // The importer.
    scanner: Scanner,
    loads: VecDeque<Loading>,
    /// The scan stopped for want of a capability: start again once the
    /// user answers.
    retry_scan: bool,
    /// The pending scan and load timers' tokens: one chain each. Asking
    /// for the list while it's scanning doesn't start another, and one an
    /// earlier instance armed (timers outlive a reload) is dropped.
    scan_timer: Option<String>,
    load_timer: Option<String>,

    // The window.
    query: String,
    /// The app shown; `None`: all.
    source: Option<String>,
    importable: Importable,
    rows: Vec<Row>,
    /// Rows by their list key.
    row_keys: HashMap<String, usize>,
    highlighted: usize,
    marked: BTreeSet<(String, String)>,
    /// Open this one's thread once it's imported.
    open_after: Option<(String, String)>,
    /// Why the last import couldn't start.
    error: Option<String>,

    // The worker (see `background`).
    /// It failed: work here from now on.
    worker_failed: bool,
    /// Offers it was asked to load and hasn't delivered yet.
    worker_loads: Vec<String>,
    /// A scan is with it (since when): one at a time.
    worker_scan: Option<u64>,
    /// Asked to scan again while one was out: scan once it's done.
    rescan: bool,
}

impl Import {
    // ---- The importer ----------------------------------------------------------------

    /// Read files in the worker: once reading is allowed (a worker can't
    /// ask), and while it works.
    fn use_worker(&self) -> bool {
        !self.worker_failed && host::capability("read-files") == CapabilityState::Allowed
    }

    fn list(&mut self) -> Result<(), String> {
        let mut places = Places::find();
        if self.use_worker() {
            // One scan at a time: one asked for meanwhile runs once it's
            // done (unless it's lost: its worker was stopped, say).
            let now = host::now();
            if self.worker_scan.is_some_and(|at| now.saturating_sub(at) < SCAN_LOST_SECS) {
                self.rescan = true;
                return Ok(());
            }
            // T3 Code's rows go to the worker when `sqlite3` is done; it
            // says the list is complete only once they're in.
            self.start_t3(&places);
            let scan = background::scan(&places, self.scanner.t3_running);
            if worker::post(background::WORKER, &scan).is_ok() {
                self.retry_scan = false;
                self.worker_scan = Some(now);
                return Ok(());
            }
        }
        if let Err(err) = self.scanner.start(&mut places) {
            self.retry_scan = true;
            return Err(err);
        }
        self.retry_scan = false;
        self.start_t3(&places);
        host::log(&format!(
            "[import] looking in {} ({} transcripts to read)",
            places.config_dirs.join(", "),
            self.scanner.pending_len()
        ));
        self.arm_scan();
        Ok(())
    }

    fn arm_scan(&mut self) {
        if self.scan_timer.is_none() {
            let token = timer_token("scan");
            host::set_timer(0, &token);
            self.scan_timer = Some(token);
        }
    }

    fn arm_load(&mut self) {
        if self.load_timer.is_none() {
            let token = timer_token("load");
            host::set_timer(0, &token);
            self.load_timer = Some(token);
        }
    }

    /// Ask T3 Code's database for its threads, if it has one.
    fn start_t3(&mut self, places: &Places) {
        let db = places.t3_db();
        let (folder, name) = db.rsplit_once('/').unwrap_or_default();
        let exists = host::read_folder(folder).is_ok_and(|e| e.iter().any(|e| e.name == name));
        if !exists || process::is_running(T3_PROCESS) {
            return;
        }
        process::forget(T3_PROCESS);
        let spawn =
            Spawn::new(["/usr/bin/sqlite3", "-readonly", "-json", db.as_str(), sources::T3_QUERY]);
        match spawn.start(T3_PROCESS) {
            Ok(()) => self.scanner.t3_running = true,
            Err(err) => host::log(&format!("[import] T3 Code's database: {err}")),
        }
    }

    fn t3_done(&mut self) {
        let json = Output::new(T3_PROCESS).read_string();
        process::forget(T3_PROCESS);
        if self.use_worker() {
            self.scanner.t3_running = false;
            if worker::post(background::WORKER, &background::t3(&json)).is_ok() {
                return;
            }
        }
        self.scanner.t3_rows(&json);
        self.scanner.step(0);
        self.offer();
    }

    fn scan_tick(&mut self) {
        self.scan_timer = None;
        let more = self.scanner.step(FILES_PER_TICK);
        self.offer();
        if more {
            self.arm_scan();
        }
    }

    fn offer(&self) {
        if let Err(err) = import::offer(&self.scanner.offers(), !self.scanner.running) {
            host::log(&format!("[import] offer: {err}"));
        }
    }

    fn load(&mut self, id: String) -> Result<(), String> {
        if self.use_worker() {
            if self.worker_loads.contains(&id) {
                return Ok(());
            }
            if worker::post(background::WORKER, &background::load(&id)).is_ok() {
                self.worker_loads.push(id);
                return Ok(());
            }
        }
        let session = self
            .scanner
            .session(&id)
            .cloned()
            .ok_or_else(|| format!("No Claude Code session {id} was found."))?;
        if self.loads.iter().any(|l| l.id == id) {
            return Ok(());
        }
        self.loads.push_back(Loading { id, session, offset: 0, reader: Reader::default() });
        self.arm_load();
        Ok(())
    }

    fn load_tick(&mut self) {
        self.load_timer = None;
        let Some(loading) = self.loads.front_mut() else {
            return;
        };
        match host::read_file_range(&loading.session.path, loading.offset, LOAD_CHUNK) {
            Ok(chunk) => {
                loading.offset += chunk.len() as u64;
                loading.reader.feed(&chunk);
                if chunk.len() as u64 == u64::from(LOAD_CHUNK) {
                    self.arm_load();
                    return;
                }
                if let Some(loading) = self.loads.pop_front() {
                    let conversation =
                        Self::conversation(&self.scanner, loading.session, loading.reader);
                    if let Err(err) =
                        import::deliver(&loading.id, conversation.as_ref().map_err(Clone::clone))
                    {
                        host::log(&format!("[import] deliver {}: {err}", loading.id));
                    }
                }
            }
            Err(err) => {
                if let Some(loading) = self.loads.pop_front()
                    && let Err(err) = import::deliver(&loading.id, Err(err))
                {
                    host::log(&format!("[import] deliver {}: {err}", loading.id));
                }
            }
        }
        if !self.loads.is_empty() {
            self.arm_load();
        }
    }

    /// What the worker sent back: offers and conversations pass to the host
    /// as they came (see `background`).
    fn worker_answered(&mut self, message: &str) {
        match background::Answer::parse(message) {
            Some(background::Answer::Offers(json, done)) => {
                if let Err(err) = host::import_offer(json, done) {
                    host::log(&format!("[import] offer: {err}"));
                }
                if done {
                    self.scan_done();
                }
            }
            Some(background::Answer::Blocked(err)) => {
                host::log(&format!("[import] listing: {err}"));
                self.retry_scan = true;
                self.worker_scan = None;
                self.rescan = false;
            }
            Some(background::Answer::Deliver(id, conversation)) => {
                self.worker_loads.retain(|l| l != id);
                if let Err(err) = host::import_deliver(id, conversation) {
                    host::log(&format!("[import] deliver {id}: {err}"));
                }
            }
            None => {}
        }
    }

    /// The worker's scan is done: run the one asked for meanwhile.
    fn scan_done(&mut self) {
        self.worker_scan = None;
        if std::mem::take(&mut self.rescan)
            && let Err(err) = self.list()
        {
            host::log(&format!("[import] listing: {err}"));
        }
    }

    /// The worker failed: carry on here, and stop it, so nothing queued for
    /// it runs (and answers) in a fresh one. The imports it had fail (the
    /// next try reads here), and the listing starts over here, since what
    /// the worker found went with it.
    fn worker_failed(&mut self, error: &str) {
        if self.worker_failed {
            return;
        }
        host::log(&format!("[import] the worker failed: {error}"));
        worker::stop(background::WORKER);
        self.worker_failed = true;
        self.worker_scan = None;
        self.rescan = false;
        // The whole text is in the log; a row shows a line.
        let error = error.lines().next().unwrap_or_default();
        for id in std::mem::take(&mut self.worker_loads) {
            let err = format!("Reading it failed ({error}). Try again.");
            if let Err(err) = import::deliver(&id, Err(err)) {
                host::log(&format!("[import] deliver {id}: {err}"));
            }
        }
        if let Err(err) = self.list() {
            host::log(&format!("[import] listing: {err}"));
        }
    }

    /// A transcript, read, as the conversation to deliver (here, or in the
    /// worker).
    fn conversation(
        scanner: &Scanner,
        session: Session,
        reader: Reader,
    ) -> Result<Conversation, String> {
        let read = reader.finish();
        let record = scanner.records.get(&session.id);
        if session.cwd.is_empty() {
            return Err("The transcript doesn't say which folder it ran in.".into());
        }
        if read.items.is_empty() {
            return Err("There's nothing in it to import.".into());
        }
        let title = record
            .and_then(|r| r.title.clone())
            .or(session.title)
            .unwrap_or_else(|| sources::one_line(&session.first_prompt, 80));
        Ok(Conversation {
            title: Some(title),
            project: record.and_then(|r| r.project.clone()).filter(|p| *p != session.cwd),
            created: Some(session.created),
            updated: Some(session.updated.max(record.map_or(0, |r| r.updated))),
            model: record.and_then(|r| r.model.clone()).or(read.model),
            effort: record.and_then(|r| r.effort.clone()),
            provider: None,
            session: Some(session.id),
            // Both: a host that hasn't restarted since this importer was
            // swapped in reads only the first.
            claude_config_dir: Some(session.config_dir.clone()),
            session_state: Some(json::Value::Object(std::collections::BTreeMap::from([(
                "config_dir".to_owned(),
                json::Value::String(session.config_dir),
            )]))),
            cwd: session.cwd,
            items: read.items,
        })
    }

    // ---- The window ------------------------------------------------------------------

    fn open(&mut self) {
        self.query.clear();
        self.highlighted = 0;
        self.marked.clear();
        import::refresh();
        host::open_modal(&format!("{ID}/{WINDOW}"), "{}");
        host::set_input_text(INPUT, "");
        // The input exists once the window has drawn.
        host::set_timer(30, "focus");
    }

    /// Re-read what's offered and work out the rows shown.
    fn refresh_rows(&mut self) {
        self.importable = import::importable();
        let query = self.query.trim().to_lowercase();
        let mut rows: Vec<(i32, Row)> = Vec::new();
        for importer in &self.importable.importers {
            for listed in &importer.offers {
                let offer = &listed.offer;
                if self.source.as_ref().is_some_and(|s| *s != offer.source) {
                    continue;
                }
                let score = if query.is_empty() {
                    0
                } else {
                    let haystack = format!("{} {} {}", offer.title, offer.cwd, offer.preview);
                    match util::fuzzy_score(&query, &haystack.to_lowercase()) {
                        Some(score) => score,
                        None => continue,
                    }
                };
                rows.push((score, Row { plugin: importer.plugin.clone(), listed: listed.clone() }));
            }
        }
        // Best match first, then the most recent.
        rows.sort_by(|(a, ra), (b, rb)| {
            b.cmp(a).then(rb.listed.offer.updated.cmp(&ra.listed.offer.updated))
        });
        self.rows = rows.into_iter().map(|(_, row)| row).collect();
        self.highlighted = self.highlighted.min(self.rows.len().saturating_sub(1));
    }

    /// The apps offered, with how many from each, in a steady order.
    fn sources(&self) -> Vec<(String, usize)> {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for offer in self.importable.importers.iter().flat_map(|i| &i.offers) {
            match counts.iter_mut().find(|(s, _)| *s == offer.offer.source) {
                Some((_, n)) => *n += 1,
                None => counts.push((offer.offer.source.clone(), 1)),
            }
        }
        counts.sort_by(|(a, _), (b, _)| a.cmp(b));
        counts
    }

    fn cycle_source(&mut self, forward: bool) {
        let mut choices: Vec<Option<String>> = vec![None];
        choices.extend(self.sources().into_iter().map(|(s, _)| Some(s)));
        let at = choices.iter().position(|c| *c == self.source).unwrap_or(0);
        let next = if forward {
            (at + 1) % choices.len()
        } else {
            (at + choices.len() - 1) % choices.len()
        };
        self.source.clone_from(&choices[next]);
        self.highlighted = 0;
        host::scroll_to_child(LIST, 0);
    }

    fn move_to(&mut self, ix: usize) {
        self.highlighted = ix.min(self.rows.len().saturating_sub(1));
        host::scroll_to_child(LIST, self.highlighted as u32);
    }

    fn toggle_mark(&mut self, ix: usize) {
        let Some(row) = self.rows.get(ix) else { return };
        if row.listed.thread.is_some() {
            return;
        }
        let key = row.key();
        if !self.marked.remove(&key) {
            self.marked.insert(key);
        }
    }

    /// Mark every row shown that can be imported, or clear the marks if
    /// they're all marked.
    fn mark_all(&mut self) {
        let shown: Vec<(String, String)> =
            self.rows.iter().filter(|r| r.listed.thread.is_none()).map(Row::key).collect();
        if shown.iter().all(|k| self.marked.contains(k)) {
            self.marked.clear();
        } else {
            self.marked.extend(shown);
        }
    }

    /// Import the marked rows, else the highlighted one (or open it, if it's
    /// imported already).
    fn import(&mut self, ix: Option<usize>) {
        let marked: Vec<(String, String)> = std::mem::take(&mut self.marked).into_iter().collect();
        if ix.is_none() && !marked.is_empty() {
            for (plugin, id) in marked {
                self.start_import(&plugin, &id);
            }
            return;
        }
        let Some(row) = self.rows.get(ix.unwrap_or(self.highlighted)).cloned() else {
            return;
        };
        match &row.listed.thread {
            Some(thread) => self.show(thread),
            None => {
                self.open_after = Some(row.key());
                self.start_import(&row.plugin, &row.listed.offer.id);
            }
        }
    }

    fn start_import(&mut self, plugin: &str, id: &str) {
        self.error = import::import(plugin, id).err();
    }

    fn show(&self, thread: &str) {
        host::close_modal();
        host::open(&Ref::thread(thread).as_string(), Placement::Auto);
    }

    /// A single import asked for has finished: show its thread.
    fn maybe_open_imported(&mut self) {
        let Some((plugin, id)) = self.open_after.clone() else {
            return;
        };
        let importable = import::importable();
        let listed = importable
            .importers
            .iter()
            .filter(|i| i.plugin == plugin)
            .flat_map(|i| &i.offers)
            .find(|l| l.offer.id == id);
        match listed {
            Some(Listed { thread: Some(thread), .. }) => {
                self.open_after = None;
                let thread = thread.clone();
                self.show(&thread);
            }
            Some(Listed { failed: Some(_), .. }) | None => self.open_after = None,
            _ => {}
        }
    }

    /// Which of the window's keys `key` is bound to.
    fn key_name(key: &str) -> Option<&'static str> {
        KEYS.iter()
            .map(|(name, _, _)| *name)
            .find(|name| host::keys_for(name).iter().any(|k| k == key))
    }

    fn keys(name: &str) -> String {
        host::keys_for(name).first().map(|k| util::pretty_keys(k)).unwrap_or_default()
    }

    fn render_row(&self, ix: usize) -> El {
        let Some(row) = self.rows.get(ix) else {
            return div();
        };
        let offer = &row.listed.offer;
        let selected = ix == self.highlighted;
        let marked = self.marked.contains(&row.key());
        let now = host::now();
        let (status, color) = if row.listed.thread.is_some() {
            ("Imported".to_owned(), "accent")
        } else if row.listed.importing {
            ("Importing…".to_owned(), "text-muted")
        } else if let Some(err) = &row.listed.failed {
            (format!("Failed: {err}"), "danger")
        } else {
            (String::new(), "text-faint")
        };
        let mark = if row.listed.thread.is_some() {
            icon("check").size(14.).text_color("accent")
        } else if marked {
            icon("circle-check").size(14.).text_color("accent")
        } else {
            icon("circle").size(14.).text_color("text-faint")
        };
        div()
            .w_full()
            .flex_row()
            .items_center()
            .gap(10.)
            .mx(6.)
            .px(10.)
            .py(6.)
            .rounded(8.)
            .when(selected, |d| d.bg("accent-soft"))
            .hover(|s| s.bg("surface-hover"))
            .on_click(action("import", ix))
            .on_cmd_click(action("mark", ix))
            .child(div().flex_none().on_click(action("mark", ix)).child(mark))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(2.)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex_row()
                            .items_center()
                            .gap(8.)
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .text_color("text")
                                    .child(offer.title.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .px(6.)
                                    .rounded(4.)
                                    .bg("surface")
                                    .text_xs()
                                    .text_color("text-muted")
                                    .child(offer.source.clone()),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color("text-faint")
                            .child(format!("{} · {}", sources::tidy(&offer.cwd), offer.preview)),
                    ),
            )
            .when(!status.is_empty(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .max_w(260.)
                        .truncate()
                        .text_xs()
                        .text_color(color)
                        .child(status),
                )
            })
            .child(div().flex_none().w(56.).text_xs().text_color("text-faint").child(
                if offer.updated > 0 {
                    util::short_age(now.saturating_sub(offer.updated))
                } else {
                    String::new()
                },
            ))
    }

    /// `hal call hal.import list`: what can be imported, one per line.
    fn list_text(&self) -> String {
        let importable = import::importable();
        let mut out = String::new();
        for importer in &importable.importers {
            let looking = if importer.looking { " (still looking)" } else { "" };
            let _ = writeln!(out, "{} — {}{looking}", importer.plugin, importer.name);
            if let Some(err) = &importer.error {
                let _ = writeln!(out, "  couldn't look: {err}");
            }
            for listed in &importer.offers {
                let o = &listed.offer;
                let state = match (&listed.thread, listed.importing, &listed.failed) {
                    (Some(t), _, _) => format!("  [thread {t}]"),
                    (_, true, _) => "  [importing]".into(),
                    (_, _, Some(err)) => format!("  [failed: {err}]"),
                    _ => String::new(),
                };
                let _ = writeln!(
                    out,
                    "  {}  {:<16} {}  ({}){state}",
                    o.id,
                    o.source,
                    o.title,
                    sources::tidy(&o.cwd)
                );
            }
        }
        out
    }
}

impl Plugin for Import {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Import conversations")
            .description(
                "Bring conversations from Claude Code, Claude Desktop and T3 Code in as threads",
            )
            .window(WINDOW, "Import conversations", WindowSize::Dialog)
            .command("open", "Import conversations…", None)
            .capability(import::CAPABILITY)
            .capability("read-files")
            .capability("process")
            .capability("threads");
        for (name, title, defaults) in KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, _previous: Option<String>) {
        interests::subscribe(&[
            // What every importer offers (`importable`), and the user
            // answering a capability question it waits on.
            Interest::all(Topic::Plugins),
            // The window's keys (`keys_for`).
            Interest::all(Topic::Keybindings),
            // A thread made: the one an import asked to open may be it.
            Interest::all(Topic::Threads),
        ]);
    }

    fn render(&mut self, _view: &ViewInfo) -> El {
        self.refresh_rows();
        self.row_keys.clear();
        let keys: Vec<String> = self
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                // Rows are cached by key: put in everything they show.
                let l = &row.listed;
                let key = format!(
                    "{ix}\u{1}{}\u{1}{}\u{1}{}{}{}{}{}",
                    row.plugin,
                    l.offer.id,
                    u8::from(ix == self.highlighted),
                    u8::from(self.marked.contains(&row.key())),
                    u8::from(l.thread.is_some()),
                    u8::from(l.importing),
                    l.failed.as_deref().unwrap_or_default(),
                );
                self.row_keys.insert(key.clone(), ix);
                key
            })
            .collect();
        let looking = self.importable.importers.iter().any(|i| i.looking);
        let total: usize = self.importable.importers.iter().map(|i| i.offers.len()).sum();
        let errors: Vec<String> = self
            .importable
            .importers
            .iter()
            .filter_map(|i| i.error.as_ref().map(|e| format!("{}: {e}", i.name)))
            .chain(self.error.clone())
            .collect();
        let status = if looking {
            format!("Looking… {total} found")
        } else {
            format!("{total} conversations")
        };
        let mut intercept: Vec<String> =
            KEYS.iter().flat_map(|(name, _, _)| host::keys_for(name)).collect();
        intercept.push("escape".into());
        let intercept: Vec<&str> = intercept.iter().map(String::as_str).collect();

        let tab = |label: String, n: usize, on: bool, act: String| {
            div()
                .px(8.)
                .py(3.)
                .rounded(6.)
                .text_xs()
                .when(on, |d| d.bg("accent-soft").text_color("accent"))
                .when(!on, |d| d.text_color("text-muted"))
                .hover(|s| s.bg("surface-hover"))
                .on_click(act)
                .child(format!("{label} {n}"))
        };
        let mut tabs = vec![tab("All".into(), total, self.source.is_none(), action("source", ""))];
        for (source, n) in self.sources() {
            let on = self.source.as_deref() == Some(&source);
            tabs.push(tab(source.clone(), n, on, action("source", &source)));
        }
        let marked = self.marked.len();
        let hint = [
            format!("{} {} move", Self::keys("up"), Self::keys("down")),
            format!("{} {} mark", Self::keys("mark-down"), Self::keys("mark")),
            format!("{} all", Self::keys("mark-all")),
            format!(
                "{} {}",
                Self::keys("import"),
                if marked > 0 { format!("import {marked} marked") } else { "import".into() }
            ),
            format!("{} app", Self::keys("next-source")),
            format!("{} look again", Self::keys("rescan")),
            "esc close".into(),
        ]
        .join("   ");

        div()
            .size_full()
            .flex_col()
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(10.)
                    .px(16.)
                    .py(12.)
                    .border_b(1.)
                    .border_color("border")
                    .child(icon("search").size(16.).text_color("text-faint"))
                    .child(
                        div().flex_1().text_base().child(
                            text_input(INPUT, "Search conversations to import…")
                                .intercept(&intercept)
                                .max_lines(1),
                        ),
                    )
                    .child(div().flex_none().text_xs().text_color("text-faint").child(status)),
            )
            .child(div().flex_row().flex_wrap().gap(4.).px(12.).py(8.).children(tabs))
            .when(!errors.is_empty(), |d| {
                d.child(
                    div().px(16.).pb(6.).text_xs().text_color("danger").child(errors.join("\n")),
                )
            })
            .child(if self.rows.is_empty() {
                div()
                    .flex_1()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color("text-faint")
                    .child(if looking {
                        "Looking for conversations…"
                    } else {
                        "Nothing to import here."
                    })
            } else {
                div().flex_1().min_h_0().child(list(LIST, keys, false))
            })
            .child(
                div()
                    .px(16.)
                    .py(8.)
                    .border_t(1.)
                    .border_color("border")
                    .text_xs()
                    .text_color("text-faint")
                    .child(hint),
            )
    }

    fn render_item(&mut self, _view: &ViewInfo, _list: &str, key: &str) -> El {
        match self.row_keys.get(key) {
            Some(&ix) => self.render_row(ix),
            None => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(c) if c == "open" => self.open(),
            UiEvent::Timer(t) => match t.as_str() {
                "focus" => host::focus_input(INPUT),
                t if self.scan_timer.as_deref() == Some(t) => self.scan_tick(),
                t if self.load_timer.as_deref() == Some(t) => self.load_tick(),
                _ => {}
            },
            UiEvent::InputChanged(state) if state.id == INPUT => {
                if state.text != self.query {
                    self.query = state.text;
                    self.highlighted = 0;
                    host::scroll_to_child(LIST, 0);
                }
            }
            UiEvent::InputSubmit(_) => self.import(None),
            UiEvent::InputKey((_, key)) => {
                if key == "escape" {
                    host::close_modal();
                    return;
                }
                let last = self.rows.len().saturating_sub(1);
                match Self::key_name(&key) {
                    Some("up") => self.move_to(self.highlighted.saturating_sub(1)),
                    Some("down") => self.move_to((self.highlighted + 1).min(last)),
                    Some("mark-up") => {
                        self.toggle_mark(self.highlighted);
                        self.move_to(self.highlighted.saturating_sub(1));
                    }
                    Some("mark-down") => {
                        self.toggle_mark(self.highlighted);
                        self.move_to((self.highlighted + 1).min(last));
                    }
                    Some("mark") => self.toggle_mark(self.highlighted),
                    Some("mark-all") => self.mark_all(),
                    Some("import") => self.import(None),
                    Some("next-source") => self.cycle_source(true),
                    Some("previous-source") => self.cycle_source(false),
                    Some("rescan") => import::refresh(),
                    _ => {}
                }
            }
            UiEvent::Action(a) => {
                let (name, arg) = a.split_once(':').unwrap_or((&a, ""));
                match name {
                    "source" => {
                        self.source = (!arg.is_empty()).then(|| arg.to_owned());
                        self.highlighted = 0;
                    }
                    "import" | "mark" => {
                        let Ok(ix) = arg.parse::<usize>() else { return };
                        self.highlighted = ix;
                        if name == "mark" {
                            self.toggle_mark(ix);
                        } else {
                            self.import(Some(ix));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessExited((id, _)) if id == T3_PROCESS => self.t3_done(),
            HostEvent::WorkerMessage((name, message)) if name == background::WORKER => {
                self.worker_answered(&message);
            }
            HostEvent::WorkerError((name, error)) if name == background::WORKER => {
                self.worker_failed(&error);
            }
            // The user answered a capability question: look again.
            HostEvent::PluginsChanged if self.retry_scan => {
                if let Err(err) = self.list() {
                    host::log(&format!("[import] {err}"));
                }
            }
            HostEvent::ThreadCreated(_) => self.maybe_open_imported(),
            _ => {}
        }
    }

    fn call(
        &mut self,
        method: &str,
        args: Vec<String>,
        _caller: &Caller,
    ) -> Result<String, String> {
        match Request::parse(method, &args) {
            Some(Ok(Request::List)) => return self.list().map(|()| String::new()),
            Some(Ok(Request::Load { id })) => return self.load(id).map(|()| String::new()),
            Some(Err(err)) => return Err(err),
            None => {}
        }
        // For people and Claude: `hal call hal.import …`.
        match method {
            "list" => Ok(self.list_text()),
            "scan" => {
                import::refresh();
                Ok("Asked every importer to look again; `hal call hal.import list` shows what they found.".into())
            }
            "import" => {
                let [plugin, id] = args.as_slice() else {
                    return Err("usage: import <importer plugin> <offer id>".into());
                };
                import::import(plugin, id)?;
                Ok(format!(
                    "Importing {id}; `hal call hal.import list` shows its thread once it's made."
                ))
            }
            "open" => {
                self.open();
                Ok(String::new())
            }
            _ => Err(format!(
                "No method \"{method}\": try list, scan, import <plugin> <id> or open."
            )),
        }
    }
}

export_plugin!(Import, worker: background::Background);

#[cfg(test)]
mod tests {
    use super::*;

    /// The session's config folder goes to the host as the session's state,
    /// as it is: a folder outside the home folder too.
    #[test]
    fn a_session_hands_over_its_config_folder_as_its_state() {
        let mut reader = Reader::default();
        reader.feed(
            br#"{"parentUuid":null,"type":"user","message":{"role":"user","content":"hi"},"uuid":"u1","cwd":"/p"}"#,
        );
        let session = Session {
            id: "s1".into(),
            cwd: "/p".into(),
            config_dir: "/Volumes/Work/claude-config".into(),
            first_prompt: "hi".into(),
            ..Session::default()
        };
        let conversation = Import::conversation(&Scanner::default(), session, reader).unwrap();
        let state = conversation.session_state.expect("a state");
        let dir = state.get("config_dir").and_then(json::Value::as_str);
        assert_eq!(dir, Some("/Volumes/Work/claude-config"));
        assert_eq!(conversation.claude_config_dir.as_deref(), Some("/Volumes/Work/claude-config"));
        assert_eq!(conversation.session.as_deref(), Some("s1"));
    }
}
