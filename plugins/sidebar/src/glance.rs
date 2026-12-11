//! "At a glance" (⌘J): a window over everything that lists every active
//! thread, here and on the paired computers, grouped as "Now" groups them
//! (needs you, asked you, working, finished not seen). Each row says in one
//! line what the thread is doing or waits on (`thread-lines`). Type to
//! filter; ↑↓ and ↵ open; 1-9 jump; ⌘↵ opens in a pane you place; ⌫
//! dismisses a question or marks a finished thread seen; Esc or ⌘J closes.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
};

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

use super::now::{Bucket, Candidate, Grouped};

/// The window's panel, and the command that opens it.
pub(super) const PANEL: &str = "glance";
/// Its filter field.
pub(super) const INPUT: &str = "glance-filter";
/// Its rows' scrolling box.
const ROWS: &str = "glance-rows";
/// The timer that focuses the field once the window is up.
pub(super) const FOCUS: &str = "glance-focus";
/// The timer that draws running turns' times again, once a minute.
pub(super) const TICK: &str = "glance-tick";
/// Rows the digits jump to.
const JUMPS: usize = 9;

/// The groups shown, in order: what, its heading and color, and its index
/// in [`Grouped::groups`].
const GROUPS: [(Bucket, &str, &str, usize); 4] = [
    (Bucket::NeedsYou, "Needs you", "warning", 0),
    (Bucket::Asked, "Asked you", super::asks::COLOR, 1),
    (Bucket::Working, "Working", "info", 3),
    (Bucket::Finished, "Finished, not seen", "success", 2),
];

/// The window's state while it's open.
#[derive(Default)]
pub(super) struct Glance {
    /// What the filter field holds.
    pub query: String,
    /// The row the keys are on.
    pub selected: usize,
    /// The rows as last drawn, in order: each thread and its group.
    pub rows: Vec<(String, Bucket)>,
    /// The question each listed thread ended on (`thread-asked`).
    pub questions: HashMap<String, u64>,
    /// The tick timer set (its token), while a running row is drawn.
    pub ticking: Option<String>,
    /// The keys that show or hide the background workers (the sidebar's
    /// `workers` key, as bound when the window opened).
    pub workers_keys: Vec<String>,
    /// The list as last built. Built again when the threads or what they
    /// do changed; a change to their items alone only reads the lines again.
    built: Option<Built>,
}

/// The list, as built from the threads ([`Glance::built`]).
struct Built {
    /// What it was built from ([`fingerprint`]).
    key: u64,
    /// "2 need you · 1 asked · …".
    counts: String,
    /// The groups shown, in order: each [`GROUPS`] index and its rows.
    groups: Vec<(usize, Vec<Listed>)>,
}

/// One row of the list.
pub(super) struct Listed {
    pub id: String,
    pub title: String,
    /// Its project's name.
    pub project: String,
    /// "project · branch".
    pub place: String,
    pub bucket: Bucket,
    pub need: Option<InputNeed>,
    /// Its live subthreads that work.
    pub subthreads: u32,
    pub updated_at: u64,
    /// While its turn runs: how long it had run (ms) when built, and when
    /// that was (`host::now`).
    pub turn: Option<(u64, u64)>,
    /// Its running background workers: id and title.
    pub workers: Vec<(String, String)>,
}

/// What a key in the window does.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Act {
    /// Open the row's thread; `true`: in a pane the user places.
    Open(String, bool),
    /// Dismiss its question, or mark it seen.
    Clear(String, Bucket),
    Close,
    /// The selection moved (redraw).
    Moved,
    /// Show the background workers, or hide them.
    ToggleWorkers,
    Nothing,
}

impl Glance {
    /// The keys the field takes for the list: the digits and ⌫ only while
    /// it's empty, so they still type a filter.
    pub fn intercepted(&self) -> Vec<&str> {
        let mut keys = vec!["up", "down", "enter", "cmd-enter", "escape", "cmd-j"];
        if self.query.is_empty() {
            keys.extend(["backspace", "1", "2", "3", "4", "5", "6", "7", "8", "9"]);
        }
        keys.extend(self.workers_keys.iter().map(String::as_str));
        keys
    }

    /// What `key`, pressed in the field, does.
    pub fn key(&mut self, key: &str) -> Act {
        let row = |ix: usize| self.rows.get(ix).cloned();
        if self.workers_keys.iter().any(|k| k == key) {
            return Act::ToggleWorkers;
        }
        match key {
            "up" => {
                self.selected = self.selected.saturating_sub(1);
                Act::Moved
            }
            "down" => {
                self.selected = (self.selected + 1).min(self.rows.len().saturating_sub(1));
                Act::Moved
            }
            "enter" | "cmd-enter" => {
                row(self.selected).map_or(Act::Nothing, |(id, _)| Act::Open(id, key != "enter"))
            }
            "backspace" => row(self.selected).map_or(Act::Nothing, |(id, b)| Act::Clear(id, b)),
            "escape" | "cmd-j" => Act::Close,
            digit => match digit.parse::<usize>() {
                Ok(n @ 1..=JUMPS) => {
                    row(n - 1).map_or(Act::Nothing, |(id, _)| Act::Open(id, false))
                }
                _ => Act::Nothing,
            },
        }
    }

    /// Keep the selection on a row after the list changed.
    pub fn clamp(&mut self) {
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
    }

    /// Build the list again at the next render (the user changed it here).
    pub fn invalidate(&mut self) {
        self.built = None;
    }
}

/// The groups to show, in order, each with its rows; empty groups left out.
pub(super) fn sections<'a, 'b>(grouped: &Grouped<'a, 'b>) -> Vec<(usize, Vec<&'b Candidate<'a>>)> {
    GROUPS
        .iter()
        .enumerate()
        .map(|(ix, (.., group))| (ix, grouped.groups[*group].clone()))
        .filter(|(_, rows)| !rows.is_empty())
        .collect()
}

/// Whether the filter's `words` (lowercase) are all in the row's title or
/// its project's name.
pub(super) fn matches(row: &Listed, words: &[String]) -> bool {
    let title = row.title.to_lowercase();
    let project = row.project.to_lowercase();
    words.iter().all(|w| title.contains(w.as_str()) || project.contains(w.as_str()))
}

/// What the list is built from, in one number: the threads here and on
/// the paired computers, and what each does. Equal: the list is the same,
/// though the lines may have moved.
fn fingerprint(
    threads: &[ThreadSummary],
    shares: &[Option<host::RemoteShare>],
    activity: &HashMap<String, host::ThreadState>,
    tasks: impl Fn(&str) -> Option<(usize, usize)>,
) -> u64 {
    // Unkeyed, so equal inputs hash equal.
    let mut hasher = DefaultHasher::new();
    let remote = shares.iter().flatten().flat_map(|s| s.threads.iter().map(|t| &t.summary));
    for t in threads.iter().chain(remote) {
        format!("{t:?}").hash(&mut hasher);
        format!("{:?}", activity.get(&t.id)).hash(&mut hasher);
        // A finished thread's own background work: its status says
        // "Finished" whether or not that work still runs.
        tasks(&t.id).hash(&mut hasher);
    }
    for share in shares {
        share.as_ref().map(|s| s.threads.len()).hash(&mut hasher);
    }
    hasher.finish()
}

/// What a row of each group says when its thread has no line (an older
/// Mac, or nothing to say yet).
pub(super) fn fallback(bucket: Bucket, need: Option<InputNeed>) -> &'static str {
    match (bucket, need) {
        (Bucket::NeedsYou, Some(InputNeed::Question)) => "Asks you a question",
        (Bucket::NeedsYou, Some(InputNeed::Decision)) => "A message to check",
        (Bucket::NeedsYou, _) => "Needs permission",
        (Bucket::Asked, _) => "Asked a question",
        (Bucket::Working, _) => "Working",
        _ => "Finished",
    }
}

/// A running turn's time, as the app's other times read: "now", "3m", "1h".
pub(super) fn elapsed(ms: u64) -> String {
    util::short_age(ms / 1000)
}

/// The time a row shows at `now`: its turn's running time, else its age.
pub(super) fn time(row: &Listed, now: u64) -> String {
    match row.turn {
        Some((ms, at)) => elapsed(ms + now.saturating_sub(at) * 1000),
        None => util::short_age(now.saturating_sub(row.updated_at)),
    }
}

/// A top-level row: mark, title and place, the line, the time and key hint.
fn row(r: &Listed, ix: usize, selected: bool, line: Option<&str>, now: u64) -> El {
    let mark = match (r.bucket, r.need) {
        (Bucket::NeedsYou, Some(need)) => Some(thread_need_mark(need)),
        (Bucket::Asked, _) => Some(super::asks::asked_mark()),
        (Bucket::Finished, _) => Some(thread_done_mark()),
        (Bucket::Working, _) if r.subthreads > 0 => {
            Some(thread_subthreads_working_mark(r.subthreads as usize))
        }
        (Bucket::Working, _) => Some(thread_working_mark()),
        _ => None,
    };
    let line = line.map_or_else(|| fallback(r.bucket, r.need).to_owned(), str::to_owned);
    let line_color = if r.bucket == Bucket::NeedsYou { "warning" } else { "text-muted" };
    div()
        .id(format!("glance-row-{ix}"))
        .flex_row()
        .items_start()
        .gap(10.)
        .px(10.)
        .py(6.)
        .rounded(6.)
        .text_sm()
        .when(selected, |d| d.bg("selection"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(action("glance-open", &r.id))
        .on_cmd_click(action("glance-open-choosing", &r.id))
        .child(div().flex_none().min_w(14.).h(20.).flex_row().items_center().children(mark))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .min_h(20.)
                        .child(
                            div()
                                .flex_none()
                                .max_w(320.)
                                .truncate()
                                .text_color("text")
                                .child(r.title.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color("text-faint")
                                .child(r.place.clone()),
                        ),
                )
                .child(div().min_w_0().truncate().text_xs().text_color(line_color).child(line)),
        )
        .child(
            div()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(8.)
                .h(20.)
                .child(div().text_xs().text_color("text-faint").child(time(r, now)))
                .when(ix < JUMPS, |d| d.child(key_hint(&(ix + 1).to_string()))),
        )
}

/// A coordinator's live worker, nested under it: compact, one line.
fn worker_row(id: &str, title: &str, line: Option<&str>) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(2.)
        .rounded(6.)
        .text_xs()
        .text_color("text-muted")
        .hover(|s| s.bg("surface-hover"))
        .on_click(action("glance-open", id))
        .child(div().flex_none().child(thread_working_mark()))
        .child(div().flex_none().max_w(220.).truncate().child(title.to_owned()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color("text-faint")
                .child(line.unwrap_or("Working").to_owned()),
        )
}

/// A key's name in a small frame.
fn key_hint(key: &str) -> El {
    div()
        .px(4.)
        .rounded(3.)
        .border_1()
        .border_color("border")
        .text_xs()
        .text_color("text-faint")
        .child(key.to_owned())
}

/// A group's heading: its name in its color, and how many.
fn heading(ix: usize, count: usize) -> El {
    let (_, label, color, _) = GROUPS[ix];
    div()
        .flex_row()
        .gap(6.)
        .px(10.)
        .pt(10.)
        .pb(2.)
        .text_xs()
        .child(div().text_color(color).child(label.to_uppercase()))
        .child(div().text_color("text-faint").child(count.to_string()))
}

/// The footer's hint for the workers' key: its key and what it does now.
pub(super) fn workers_hint(keys: &[String], shown: bool) -> Option<(String, &'static str)> {
    let key = keys.first()?;
    Some((util::pretty_keys(key), if shown { "hide workers" } else { "show workers" }))
}

/// How tall the window grows with its content, unless the user made it taller.
const MAX_H: f32 = 560.;

/// The window: the field and the counts, the groups, the key hints.
/// `shown`: whether the background workers are listed. As tall as its rows
/// up to [`MAX_H`], or filling a window the user gave a height (`height`,
/// the view's), with the footer at its bottom and the rows scrolling above it.
fn window(glance: &Glance, counts: &str, body: Vec<El>, shown: bool, height: f32) -> El {
    let hints = [("↵", "open"), ("⌘↵", "open in a pane"), ("1–9", "jump"), ("⌫", "dismiss")];
    let workers = workers_hint(&glance.workers_keys, shown).map(|(k, what)| {
        div()
            .flex_row()
            .items_center()
            .gap(4.)
            .hover(|s| s.text_color("text-muted"))
            .on_click("toggle-workers")
            .child(key_hint(&k))
            .child(what)
    });
    let el = div().w_full().h_full().flex_col();
    // A window as tall as its content is never taller than the cap; one
    // the user made taller fills its height.
    let el = if height > MAX_H + 1. { el } else { el.max_h(MAX_H) };
    el.child(
        div()
            .flex_row()
            .items_center()
            .gap(10.)
            .px(16.)
            .py(12.)
            .border_b(1.)
            .border_color("border")
            .child(div().flex_none().text_sm().text_color("text").child("At a glance"))
            .child(
                div().flex_1().min_w_0().text_sm().child(
                    text_input(INPUT, "Filter active threads…")
                        .intercept(&glance.intercepted())
                        .max_lines(1),
                ),
            )
            .child(div().flex_none().text_xs().text_color("text-faint").child(counts.to_owned())),
    )
    .child(div().id(ROWS).flex_1().min_h_0().scroll_y().px(6.).pb(6.).flex_col().children(body))
    .child(
        div()
            .flex_row()
            .items_center()
            .gap(14.)
            .px(16.)
            .py(8.)
            .border_t(1.)
            .border_color("border")
            .text_xs()
            .text_color("text-faint")
            .children(hints.iter().map(|(k, what)| {
                div().flex_row().items_center().gap(4.).child(key_hint(k)).child(*what)
            }))
            .children(workers)
            .child(div().flex_1())
            .child(div().flex_row().items_center().gap(4.).child(key_hint("⌘J")).child("closes")),
    )
}

/// What the window says when nothing is active, or nothing matches.
fn empty(filtering: bool) -> El {
    div().px(12.).py(20.).text_sm().text_color("text-faint").child(if filtering {
        "No active thread matches"
    } else {
        "Nothing needs you, and nothing is working."
    })
}

/// Keep the selected row in view.
fn scroll_to(ix: usize) {
    host::scroll_to_node(&format!("glance-row-{ix}"));
}

/// Whether the window is on screen.
fn is_open() -> bool {
    host::views().iter().any(|v| v.plugin == "hal.sidebar" && v.surface == PANEL)
}

impl super::Sidebar {
    /// ⌘J: open the window, or close it when it's open.
    pub(super) fn toggle_glance(&mut self) {
        if is_open() {
            host::close_modal();
            return;
        }
        self.glance = Glance { workers_keys: host::keys_for("workers"), ..Glance::default() };
        host::open_modal(&format!("hal.sidebar/{PANEL}"), "{}");
        host::set_input_text(INPUT, "");
        // The field exists once the window has drawn.
        host::set_timer(30, FOCUS);
    }

    /// Handles `event` if it's the window's; else hands it back.
    pub(super) fn glance_event(&mut self, event: UiEvent) -> Option<UiEvent> {
        match event {
            UiEvent::Timer(t) if t == FOCUS => host::focus_input(INPUT),
            // Drawing again (after this) sets the next one while a turn runs.
            UiEvent::Timer(t) if t.starts_with(TICK) => {
                if self.glance.ticking.as_ref() == Some(&t) {
                    self.glance.ticking = None;
                }
            }
            UiEvent::InputChanged(state) if state.id == INPUT => {
                if state.text != self.glance.query {
                    self.glance.query = state.text;
                    self.glance.selected = 0;
                    scroll_to(0);
                }
            }
            UiEvent::InputKey((state, key)) if state.id == INPUT => {
                let act = self.glance.key(&key);
                self.glance_act(act);
            }
            UiEvent::InputSubmit(state) if state.id == INPUT => {
                let act = self.glance.key("enter");
                self.glance_act(act);
            }
            other => return Some(other),
        }
        None
    }

    /// Does what a key or click in the window asked.
    pub(super) fn glance_act(&mut self, act: Act) {
        match act {
            Act::Open(id, choosing) => {
                host::close_modal();
                let reference = Ref::thread(&id).as_string();
                if choosing {
                    host::open_choosing(&reference);
                } else {
                    host::open_navigate(&reference);
                }
            }
            Act::Clear(id, Bucket::Asked) => {
                let question = self.glance.questions.get(&id).copied();
                if self.asks.set_dismissed(&id, question, true) {
                    self.save_asks();
                    self.glance.invalidate();
                }
            }
            Act::Clear(id, Bucket::Finished) => host::mark_seen(&id),
            Act::Close => host::close_modal(),
            Act::Moved => scroll_to(self.glance.selected),
            Act::ToggleWorkers => self.set_show_workers(!self.show_workers),
            Act::Clear(..) | Act::Nothing => {}
        }
    }

    /// Build the list from the threads here and on the paired computers,
    /// unless it was built from the same ([`fingerprint`]).
    fn build_glance(&mut self) {
        let servers = host::remote_servers();
        let threads = host::threads();
        let shares: Vec<Option<host::RemoteShare>> =
            servers.iter().map(|s| host::remote_threads(&s.id)).collect();
        let all = threads.iter().map(|t| t.id.as_str()).chain(
            shares.iter().flatten().flat_map(|s| s.threads.iter().map(|t| t.summary.id.as_str())),
        );
        let activity = hal_sdk::thread_activity(all);
        // A local thread that finished unseen: whether its background work
        // still runs (it keeps the row in Working) isn't in its activity.
        let tasks = |id: &str| {
            activity
                .get(id)
                .filter(|s| s.idle_unseen && !s.running && !hal_sdk::is_remote(id))
                .map(|_| count_background_tasks(&host::thread_tasks(id)))
        };
        let key = fingerprint(&threads, &shares, &activity, tasks);
        if self.glance.built.as_ref().is_some_and(|b| b.key == key) {
            return;
        }
        let projects = host::projects();
        let projectless = host::projectless();
        let branches: HashMap<&str, &str> = shares
            .iter()
            .flatten()
            .flat_map(|s| s.threads.iter())
            .filter_map(|rt| Some((rt.summary.id.as_str(), rt.branch.as_deref()?)))
            .collect();
        let found =
            super::now_candidates(Some(&projectless), &projects, threads.iter(), &shares, None);
        let ids: Vec<String> = found.iter().map(|c| c.thread.id.clone()).collect();
        let asked = host::thread_asked(&ids);
        self.glance.questions =
            ids.into_iter().zip(asked).filter_map(|(id, q)| Some((id, q?))).collect();
        let candidates: Vec<Candidate> = found
            .into_iter()
            .map(|c| {
                let id = c.thread.id.as_str();
                let count = || count_background_tasks(&host::thread_tasks(id));
                let counts: Option<&dyn Fn() -> (usize, usize)> =
                    (!hal_sdk::is_remote(id)).then_some(&count);
                Candidate {
                    asked: self.asks.asked(id, self.glance.questions.get(id).copied()),
                    tasks: super::now::Tasks::of(activity.get(id), counts),
                    ..c
                }
            })
            .collect();
        let now = host::now();
        let today = super::now::start_of_today(now, host::utc_offset());
        let grouped = super::now::group(&candidates, &activity, today, self.show_workers);
        let counts = [(0, "need you"), (1, "asked"), (3, "working"), (2, "new")]
            .iter()
            .filter(|(g, _)| !grouped.groups[*g].is_empty())
            .map(|(g, what)| format!("{} {what}", grouped.groups[*g].len()))
            .collect::<Vec<_>>()
            .join(" · ");
        let runs = |id: &str| activity.get(id).is_some_and(|s| s.running && s.need().is_none());
        let listed = |c: &Candidate, bucket: Bucket| {
            let id = c.thread.id.as_str();
            let state = activity.get(id);
            let branch = match branches.get(id) {
                Some(b) => Some((*b).to_owned()),
                None if hal_sdk::is_remote(id) => None,
                None => host::thread_location(id).filter(|l| l.worktree).and_then(|l| l.branch),
            };
            let turn = state
                .is_some_and(|s| s.running)
                .then(|| host::thread(id)?.turn_elapsed_ms)
                .flatten()
                .map(|ms| (ms, now));
            let live = grouped.workers.get(id).map_or(&[][..], Vec::as_slice);
            let workers = super::now::nested(bucket, live, self.show_workers)
                .iter()
                .filter(|t| runs(&t.id))
                .map(|t| (t.id.clone(), t.title.clone().unwrap_or_else(|| "New thread".into())))
                .collect();
            Listed {
                id: id.to_owned(),
                title: c.thread.title.clone().unwrap_or_else(|| "New thread".into()),
                project: c.project.to_owned(),
                place: branch
                    .map_or_else(|| c.project.to_owned(), |b| format!("{} · {b}", c.project)),
                bucket,
                need: state.and_then(host::ThreadState::need),
                subthreads: state.map_or(0, |s| s.subthreads_working),
                updated_at: c.thread.updated_at,
                turn,
                workers,
            }
        };
        let groups = sections(&grouped)
            .into_iter()
            .map(|(g, rows)| (g, rows.iter().map(|c| listed(c, GROUPS[g].0)).collect()))
            .collect();
        self.glance.built = Some(Built { key, counts, groups });
    }

    /// The window: every active thread here and on the paired computers.
    pub(super) fn render_glance(&mut self, view: &ViewInfo) -> El {
        // Threads and their items (a running line follows its tool calls),
        // the paired computers and their threads. Only while it's open:
        // the interests go with the view.
        let mut wanted = vec![
            Interest::all(Topic::Threads),
            Interest::all(Topic::ThreadItems),
            Interest::channels([hal_sdk::remote::SERVERS_CHANNEL]),
        ];
        if self.subscribed_catalog {
            wanted.push(Interest::all(Topic::Catalog));
        }
        interests::subscribe_view(view.id, &wanted);
        self.build_glance();
        let Some(built) = self.glance.built.take() else {
            return window(&self.glance, "", Vec::new(), self.show_workers, view.height);
        };
        let words: Vec<String> =
            self.glance.query.split_whitespace().map(str::to_lowercase).collect();
        let shown: Vec<(usize, Vec<&Listed>)> = built
            .groups
            .iter()
            .map(|(g, rows)| (*g, rows.iter().filter(|r| matches(r, &words)).collect::<Vec<_>>()))
            .filter(|(_, rows)| !rows.is_empty())
            .collect();
        // One read for every line drawn: what changes between builds.
        let drawn: Vec<String> = shown
            .iter()
            .flat_map(|(_, rows)| rows.iter())
            .flat_map(|r| {
                std::iter::once(r.id.clone()).chain(r.workers.iter().map(|w| w.0.clone()))
            })
            .collect();
        let lines: HashMap<String, String> = drawn
            .iter()
            .cloned()
            .zip(host::thread_lines(&drawn))
            .filter_map(|(id, line)| Some((id, line?)))
            .collect();
        self.glance.rows = shown
            .iter()
            .flat_map(|(_, rows)| rows.iter().map(|r| (r.id.clone(), r.bucket)))
            .collect();
        self.glance.clamp();
        let body = draw_groups(&shown, &lines, self.glance.selected, host::now());
        let ticks = shown.iter().flat_map(|(_, rows)| rows.iter()).any(|r| r.turn.is_some());
        let body = if body.is_empty() { vec![empty(!words.is_empty())] } else { body };
        // Running times count in minutes: draw again in one, while open.
        if ticks && self.glance.ticking.is_none() {
            let token = timer_token(TICK);
            host::set_timer(60_000, &token);
            self.glance.ticking = Some(token);
        }
        let drawn = window(&self.glance, &built.counts, body, self.show_workers, view.height);
        self.glance.built = Some(built);
        drawn
    }
}

/// The groups' headings and rows, workers nested under their coordinator.
fn draw_groups(
    shown: &[(usize, Vec<&Listed>)],
    lines: &HashMap<String, String>,
    selected: usize,
    now: u64,
) -> Vec<El> {
    let line = |id: &str| lines.get(id).map(String::as_str);
    let mut body = Vec::new();
    let mut ix = 0;
    for (g, rows) in shown {
        body.push(heading(*g, rows.len()));
        for r in rows {
            body.push(row(r, ix, ix == selected, line(&r.id), now));
            ix += 1;
            if !r.workers.is_empty() {
                body.push(
                    div().ml(24.).pl(6.).border_l(1.).border_color("border").flex_col().children(
                        r.workers.iter().map(|(id, title)| worker_row(id, title, line(id))),
                    ),
                );
            }
        }
    }
    body
}

#[cfg(test)]
#[path = "glance_tests.rs"]
mod tests;
