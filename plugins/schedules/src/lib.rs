//! Schedules: run a prompt on a schedule, in a new background thread each
//! time, like a cron job for Claude.
//!
//! Each schedule has a prompt, a folder, when it runs (a short form such as
//! "weekdays 9:00" or a cron expression), and how its threads are set up:
//! model and effort (a `<provider>:<model>` runs on another agent),
//! permission rules (runs always start in auto mode), and optionally a new
//! git worktree per run. Its runs nest in the sidebar under a thread of its
//! own, titled with its name, which the plugin starts empty; the newest
//! `keep` runs stay there and older ones are archived.
//!
//! How it keeps time: it wakes for the next run due, but never waits longer
//! than [`MAX_WAIT_SECS`], because the host's timers stop while the Mac
//! sleeps. Each wake compares the clock with each schedule's `anchor` (the
//! last time it was handled), so runs that came due while the app was closed
//! or the Mac asleep run once when it's back, logged as missed. A schedule
//! whose last run is still going (working, or waiting on a prompt) skips.
//!
//! Runs are unattended: their system prompt says so and asks Claude to begin
//! its final reply with `ALERT:` when the user should look. A toast comes
//! only then, when a run fails or can't start, or when one waits on a
//! permission prompt or question.
//!
//! Driven by Claude through `hal call schedules …` (see [`cli`] and the
//! `halicarnassus:schedules` skill), and by the user in the Schedules pane
//! ([`ui`]).

mod cli;
mod cron;
mod store;
mod ui;

use hal_sdk::{
    interests::{Interest, Topic},
    *,
};
use store::{Run, Schedule, Status};

const ID: &str = "hal.schedules";
const PANE: &str = "pane";
/// The longest wait between looks at the clock. Host timers stop while the
/// Mac sleeps, so a run due during a nap starts at most this late after it.
const MAX_WAIT_SECS: u64 = 300;
/// A run that starts later than this after it was due is a catch-up: the
/// times it came due are logged as missed.
const LATE_SECS: u64 = 120;
/// How soon to look again for threads just started (they exist once the
/// call that started them returns).
const FOLLOW_UP_MS: u32 = 50;
/// How long to wait for a thread just started to appear before giving up.
const APPEAR_SECS: u64 = 60;
/// A run whose thread sits idle this long without a turn ending never
/// started (its agent failed to spawn, its message is stuck): it failed.
const START_SECS: u64 = 600;
/// What a run's final reply starts with when the user should look.
const ALERT: &str = "ALERT";
/// With `skip_late`, a run missed by more than this is skipped, not caught up.
const SKIP_LATE_SECS: u64 = 86_400;
/// The longest note kept for a run.
const NOTE_CHARS: usize = 160;

#[derive(Default)]
pub struct Schedules {
    list: Vec<Schedule>,
    runs: Vec<Run>,
    /// Everything paused (Pause all).
    paused: bool,
    /// The pending wake's token (timers outlive reloads; an older one is
    /// ignored).
    wake: Option<String>,
    /// The pending follow-up's token.
    follow_up: Option<String>,
    /// What waits for a thread to appear (carried over a hot reload).
    pending: Pending,
    ui: ui::Ui,
    /// When the plugin loaded (unix seconds): runs on an account wait for
    /// their provider's accounts until [`APPEAR_SECS`] after it.
    loaded_at: u64,
}

/// What waits for a thread just started to appear: they exist once the call
/// that started them returns.
#[derive(Default)]
struct Pending {
    /// Runs waiting for their schedule's header thread, or for their
    /// provider's accounts to be listed ([`holds_for_accounts`]).
    waiting: Vec<Waiting>,
    /// Header threads started and not seen yet.
    fresh_headers: Vec<String>,
    /// Run threads to move into a new worktree once they exist.
    to_move: Vec<ToMove>,
}
persist!(Pending { waiting, fresh_headers, to_move });

#[derive(Clone, Default)]
struct Waiting {
    schedule: String,
    by_hand: bool,
    /// When it started waiting (unix seconds): given up after [`APPEAR_SECS`].
    since: u64,
}
persist!(Waiting { schedule, by_hand, since });

#[derive(Clone, Default)]
struct ToMove {
    thread: String,
    /// Sent once it's moved.
    prompt: String,
    since: u64,
}
persist!(ToMove { thread, prompt, since });

impl Plugin for Schedules {
    fn manifest(&self) -> Manifest {
        let mut m = manifest(ID, "Schedules")
            .description("Run a prompt on a schedule, in a new background thread each time")
            .panel(PANE, "Schedules")
            .panel_scope(PANE, PanelScope::App)
            .panel_icon(PANE, "refresh")
            .command("open", "Schedules", None)
            .command_keywords("open", &["cron", "schedule", "timer", "recurring", "every", "loop"])
            .command("new", "Schedules: New schedule", None)
            .command_keywords("new", &["cron", "schedule", "recurring"])
            .command("pause-all", "Schedules: Pause all", None)
            // Starting run threads, moving them to worktrees, sending prompts.
            .capability("threads")
            .skill("schedules", cli::SKILL_DESCRIPTION, cli::SKILL_BODY);
        for (name, title, defaults) in ui::KEYS {
            m = m.key(name, title, defaults);
        }
        m.build()
    }

    fn init(&mut self, previous: Option<String>) {
        // A hot reload mid-start: carry on with it.
        self.pending = util::restore(previous).unwrap_or_default();
        self.list = store::load_schedules();
        self.runs = store::load_runs();
        self.paused = store::load_paused();
        self.loaded_at = host::now();
        self.sync_interests();
        self.sync_command_state();
        // Runs that ended while the plugin wasn't looking (a reload, a
        // restart) are settled now.
        self.settle_all();
        self.tick();
        self.follow_ups();
    }

    fn save_state(&self) -> Option<String> {
        util::save(&self.pending)
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            PANE => {
                interests::subscribe_view(
                    view.id,
                    &[
                        Interest::all(Topic::Keybindings),
                        Interest::all(Topic::Models),
                        Interest::all(Topic::Views),
                        Interest::channels([ui::ACCOUNTS]),
                    ],
                );
                ui::render(self, view)
            }
            _ => div(),
        }
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Timer(token) if self.wake.as_deref() == Some(token.as_str()) => {
                self.wake = None;
                self.tick();
            }
            UiEvent::Timer(token) if self.follow_up.as_deref() == Some(token.as_str()) => {
                self.follow_up = None;
                self.follow_ups();
            }
            UiEvent::Command(command) => match command.as_str() {
                "open" => open_pane(),
                "new" => {
                    open_pane();
                    ui::start_new(self);
                }
                "pause-all" => self.toggle_pause_all(),
                _ => {}
            },
            event => ui::handle(self, view, event),
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ThreadCreated(_) => self.follow_ups(),
            HostEvent::TurnFinished(thread) => self.turn_finished(&thread),
            HostEvent::ThreadInput(input) => self.thread_input(&input.thread, input.pending),
            HostEvent::ThreadDeleted(thread) => self.thread_gone(&thread),
            HostEvent::KeybindingsChanged => self.ui.keys.invalidate(),
            _ => {}
        }
    }

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        cli::call(self, method, &args, caller)
    }
}

fn open_pane() {
    host::open(&Ref::panel(format!("{ID}/{PANE}")).to_string(), Placement::Auto);
}

impl Schedules {
    fn needs_thread_events(&self) -> bool {
        !self.list.is_empty()
            || !self.runs.is_empty()
            || !self.pending.waiting.is_empty()
            || !self.pending.to_move.is_empty()
    }

    fn sync_interests(&self) {
        interests::subscribe(&plugin_interests(self.needs_thread_events()));
    }

    fn save(&self) {
        store::save_schedules(&self.list);
    }

    fn save_runs(&mut self) {
        store::trim_history(&mut self.runs);
        store::save_runs(&self.runs);
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.list.iter().position(|s| s.id == id)
    }

    /// Find a schedule by id, or by name (case-insensitive) for `hal call`.
    fn find(&self, key: &str) -> Option<usize> {
        self.index(key).or_else(|| {
            let mut hits =
                self.list.iter().enumerate().filter(|(_, s)| s.name.eq_ignore_ascii_case(key));
            match (hits.next(), hits.next()) {
                (Some((ix, _)), None) => Some(ix),
                _ => None,
            }
        })
    }

    fn sync_command_state(&self) {
        host::set_command_state(
            "pause-all",
            &CommandState {
                title: Some(
                    if self.paused { "Schedules: Resume all" } else { "Schedules: Pause all" }
                        .into(),
                ),
                on: None,
            },
        );
    }

    /// Pause all, or resume all (from the pane or ⌘K, so not for a thread
    /// driving the window with `hal`).
    fn toggle_pause_all(&mut self) {
        if self.paused && host::refuse_hal_input("resume every schedule") {
            return;
        }
        self.set_paused(!self.paused);
    }

    fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.paused = paused;
        store::save_paused(paused);
        if !paused {
            // Times that came while paused are let go, not caught up.
            let now = host::now();
            for s in &mut self.list {
                s.anchor = s.anchor.max(now);
            }
            self.save();
        }
        self.sync_command_state();
        self.tick();
    }

    // ---- Keeping time --------------------------------------------------------

    /// Start what's due, then wake for the next one (or in
    /// [`MAX_WAIT_SECS`], whichever is sooner).
    fn tick(&mut self) {
        let now = host::now();
        let offset = host::utc_offset();
        // A run that never got going is given up on here too, not only when
        // its schedule next comes due.
        if self.runs.iter().any(|r| r.status.active()) {
            self.settle_all();
        }
        let mut changed = false;
        for ix in 0..self.list.len() {
            let s = &self.list[ix];
            if !s.enabled || self.paused {
                continue;
            }
            if s.until.is_some_and(|until| now > until) {
                self.end(ix, "Past its end date");
                changed = true;
                continue;
            }
            let Ok(when) = cron::parse_when(&s.when, now, offset) else { continue };
            let Some(due) = when.next_after(s.anchor, offset) else {
                // A one-off whose time went by while it was off or paused
                // (resuming lets those times go): it won't come up again.
                if when.is_once() {
                    let id = s.id.clone();
                    self.runs.push(Run {
                        schedule: id,
                        at: now,
                        status: Status::Missed,
                        note: "Its time went by while it was off or paused".into(),
                        ..Default::default()
                    });
                    self.end(ix, "Its time has passed");
                    changed = true;
                }
                continue;
            };
            if due > now {
                continue;
            }
            // The last time it came due: the one a catch-up run stands for.
            // Counting stops at the cap: then the last is recent, and it's
            // not skipped.
            const CAP: u32 = 1000;
            let (times, last) = when.between(s.anchor, now, offset, CAP);
            let last = last.unwrap_or(due);
            let skip = s.skip_late && times < CAP && now - last > SKIP_LATE_SECS;
            if now - due > LATE_SECS {
                let mut note = if times == 1 {
                    format!(
                        "Due {}, while the app was closed or this device was asleep",
                        cron::label(due, now, offset)
                    )
                } else {
                    format!(
                        "{times} runs came due while the app was closed or this device was asleep, from {}",
                        cron::label(due, now, offset)
                    )
                };
                if skip {
                    note.push_str("; not run, as it was more than a day late");
                }
                let id = s.id.clone();
                self.runs.push(Run {
                    schedule: id,
                    at: due,
                    status: Status::Missed,
                    note,
                    ..Default::default()
                });
            }
            self.list[ix].anchor = now;
            changed = true;
            let started = !skip && self.start_run(ix, false);
            if when.is_once() {
                self.end(
                    ix,
                    match (skip, started) {
                        (true, _) => "Missed its one run",
                        (false, true) => "Ran its one run",
                        (false, false) => "Its one run didn't start (see its runs)",
                    },
                );
            }
        }
        if changed {
            self.save();
            self.save_runs();
        }
        self.arm_wake(now, offset);
    }

    fn arm_wake(&mut self, now: u64, offset: i32) {
        let next = (!self.paused)
            .then(|| {
                self.list
                    .iter()
                    .filter(|s| s.enabled)
                    .filter_map(|s| {
                        cron::parse_when(&s.when, now, offset).ok()?.next_after(s.anchor, offset)
                    })
                    .min()
            })
            .flatten();
        let Some(next) = next else {
            self.wake = None;
            return;
        };
        let wait = next.saturating_sub(now).clamp(1, MAX_WAIT_SECS);
        let token = timer_token("wake");
        host::set_timer(u32::try_from(wait * 1000).unwrap_or(u32::MAX), &token);
        self.wake = Some(token);
    }

    /// The next time a schedule runs, if it's on.
    fn next_run(&self, s: &Schedule) -> Option<u64> {
        if !s.enabled || self.paused {
            return None;
        }
        let offset = host::utc_offset();
        let next =
            cron::parse_when(&s.when, host::now(), offset).ok()?.next_after(s.anchor, offset)?;
        if s.until.is_some_and(|until| next > until) {
            return None;
        }
        Some(next)
    }

    /// Stop a schedule by itself (its runs used up, its end date past).
    fn end(&mut self, ix: usize, why: &str) {
        let s = &mut self.list[ix];
        s.enabled = false;
        s.ended = Some(why.to_owned());
    }

    // ---- Starting runs -------------------------------------------------------

    /// Start a run of the schedule at `ix` now, unless its last one is still
    /// going. Whether it started (or waits for its sidebar thread to be
    /// made, and starts then); false if it was skipped or couldn't start.
    /// Saves nothing: the caller does.
    fn start_run(&mut self, ix: usize, by_hand: bool) -> bool {
        let now = host::now();
        let id = self.list[ix].id.clone();
        let starting = self.pending.waiting.iter().any(|w| w.schedule == id);
        let busy = self.busy_run(&id);
        if starting || busy.is_some() {
            let note = match busy.map(|ix| self.runs[ix].status) {
                Some(Status::NeedsInput) => "The previous run is waiting on you",
                Some(_) => "The previous run was still going",
                None => "The previous run was still starting",
            };
            self.runs.push(Run {
                schedule: id,
                at: now,
                status: Status::Skipped,
                note: note.into(),
                by_hand,
                ..Default::default()
            });
            return false;
        }
        let s = &self.list[ix];
        let waiting = Waiting { schedule: id.clone(), by_hand, since: now };
        // At launch, its provider may not have listed its accounts yet:
        // without them, the host would start it on the default account.
        let listed = !ui::accounts(s.model.as_deref(), ui::project_model(&s.cwd)).is_empty();
        if holds_for_accounts(s, listed, now.saturating_sub(self.loaded_at)) {
            self.pending.waiting.push(waiting);
            self.arm_follow_up();
            return true;
        }
        // Its runs nest under its header thread, which has to exist first.
        let header = s
            .header
            .clone()
            .filter(|h| host::thread(h).is_some() || self.pending.fresh_headers.contains(h));
        let header = match header {
            Some(h) if host::thread(&h).is_some() => h,
            Some(_) => {
                self.pending.waiting.push(waiting);
                self.arm_follow_up();
                return true;
            }
            None => {
                let options = ThreadOptions {
                    title: Some(s.name.clone()),
                    instructions: Some(header_instructions(s)),
                    mode: Some(PermissionMode::Plan),
                    account: s.account.clone(),
                    ..Default::default()
                };
                return match start(s, "", &options) {
                    Ok(h) => {
                        self.list[ix].header = Some(h.clone());
                        self.pending.fresh_headers.push(h);
                        self.pending.waiting.push(waiting);
                        self.arm_follow_up();
                        true
                    }
                    Err(err) => {
                        self.failed_to_start(&id, by_hand, &err);
                        false
                    }
                };
            }
        };
        let s = &self.list[ix];
        let options = run_options(s, header, now, host::utc_offset());
        // In a worktree, the thread has to exist before it moves there, and
        // the prompt goes after the move.
        let first = if s.worktree { "" } else { s.prompt.as_str() };
        match start(s, first, &options) {
            Ok(thread) => {
                if s.worktree {
                    let prompt = s.prompt.clone();
                    self.pending.to_move.push(ToMove {
                        thread: thread.clone(),
                        prompt,
                        since: now,
                    });
                    self.arm_follow_up();
                }
                self.runs.push(Run {
                    schedule: id,
                    at: now,
                    status: Status::Running,
                    thread: Some(thread),
                    by_hand,
                    ..Default::default()
                });
                if !by_hand && let Some(left) = self.list[ix].remaining {
                    let left = left.saturating_sub(1);
                    self.list[ix].remaining = Some(left);
                    if left == 0 {
                        self.end(ix, "Ran as many times as it was set to");
                    }
                }
                true
            }
            Err(err) => {
                self.failed_to_start(&id, by_hand, &err);
                false
            }
        }
    }

    fn failed_to_start(&mut self, schedule: &str, by_hand: bool, err: &str) {
        let name = self.index(schedule).map(|ix| self.list[ix].name.clone()).unwrap_or_default();
        self.runs.push(Run {
            schedule: schedule.to_owned(),
            at: host::now(),
            status: Status::Error,
            note: clip(err),
            by_hand,
            ..Default::default()
        });
        toast(
            &format!("schedules:error:{schedule}"),
            NotificationLevel::Error,
            &format!("“{name}” couldn't start"),
            err,
            None,
        );
    }

    fn arm_follow_up(&mut self) {
        if self.follow_up.is_none() {
            let token = timer_token("follow-up");
            host::set_timer(FOLLOW_UP_MS, &token);
            self.follow_up = Some(token);
        }
    }

    /// Carry on with what waited for a thread to exist: runs waiting for
    /// their header, run threads to move into a worktree.
    fn follow_ups(&mut self) {
        if self.pending.waiting.is_empty() && self.pending.to_move.is_empty() {
            return;
        }
        let now = host::now();
        let gave_up = |since: u64| now.saturating_sub(since) > APPEAR_SECS;
        self.pending.fresh_headers.retain(|h| host::thread(h).is_none());
        for item in std::mem::take(&mut self.pending.to_move) {
            if host::thread(&item.thread).is_none() {
                if gave_up(item.since) {
                    self.run_failed(&item.thread, "Its thread never appeared", true);
                } else {
                    self.pending.to_move.push(item);
                }
                continue;
            }
            match host::move_to_new_worktree(&item.thread, &item.prompt) {
                Ok(_) => host::send_with(
                    &item.thread,
                    &item.prompt,
                    &[],
                    &SendOptions { as_plugin: true, ..Default::default() },
                ),
                Err(err) => self.run_failed(
                    &item.thread,
                    &format!("Couldn't make its worktree: {err}"),
                    true,
                ),
            }
        }
        for item in std::mem::take(&mut self.pending.waiting) {
            let Some(ix) = self.index(&item.schedule) else { continue };
            // No header yet: it waited for the accounts, and makes one.
            let Some(header) = self.list[ix].header.clone() else {
                self.start_run(ix, item.by_hand);
                continue;
            };
            if host::thread(&header).is_some() {
                self.start_run(ix, item.by_hand);
            } else if gave_up(item.since) {
                self.pending.fresh_headers.retain(|h| *h != header);
                self.list[ix].header = None;
                self.failed_to_start(
                    &item.schedule,
                    item.by_hand,
                    "Its thread in the sidebar never appeared",
                );
            } else {
                self.pending.waiting.push(item);
            }
        }
        self.save();
        self.save_runs();
        if !self.pending.waiting.is_empty() || !self.pending.to_move.is_empty() {
            self.arm_follow_up();
        }
    }

    // ---- Following runs ------------------------------------------------------

    fn run_of(&self, thread: &str) -> Option<usize> {
        self.runs.iter().rposition(|r| r.thread.as_deref() == Some(thread))
    }

    /// The schedule's run that's still going, if one is. A run whose turn
    /// ended unseen is settled on the way.
    fn busy_run(&mut self, schedule: &str) -> Option<usize> {
        let ix = self.runs.iter().rposition(|r| r.schedule == schedule && r.status.active())?;
        self.settle(ix);
        self.runs[ix].status.active().then_some(ix)
    }

    /// Bring an active run up to date with its thread: ended, gone, waiting,
    /// or never started. Returns whether `self.runs[ix]` changed.
    fn settle(&mut self, ix: usize) -> bool {
        let Some(thread) = self.runs[ix].thread.clone() else { return false };
        let Some(info) = host::thread(&thread) else {
            self.run_failed(&thread, "Its thread went away while it ran", false);
            return true;
        };
        if info.needs_input {
            if self.runs[ix].status != Status::NeedsInput {
                self.runs[ix].status = Status::NeedsInput;
                return true;
            }
            return false;
        }
        if info.status != ThreadStatus::Idle {
            return false;
        }
        let moving = self.pending.to_move.iter().any(|m| m.thread == thread);
        if !moving && info.outbox.is_empty() {
            let last = last_turn(&thread);
            if last.end.is_some() {
                self.finish_with(ix, last);
                return true;
            }
        }
        if host::now().saturating_sub(self.runs[ix].at) > START_SECS {
            // Idle with nothing to show for it: it never got going.
            self.run_failed(&thread, "Its turn never started", true);
            return true;
        }
        false
    }

    fn settle_all(&mut self) {
        let active: Vec<usize> =
            (0..self.runs.len()).filter(|ix| self.runs[*ix].status.active()).collect();
        let mut changed = false;
        for ix in active {
            changed |= self.settle(ix);
        }
        if changed {
            self.save_runs();
        }
    }

    fn turn_finished(&mut self, thread: &str) {
        let Some(ix) = self.run_of(thread) else { return };
        if self.runs[ix].status.active() {
            self.finish(ix);
            self.save_runs();
        }
    }

    fn thread_input(&mut self, thread: &str, pending: bool) {
        let Some(ix) = self.run_of(thread) else { return };
        let run = &mut self.runs[ix];
        if !run.status.active() {
            return;
        }
        if pending && run.status != Status::NeedsInput {
            run.status = Status::NeedsInput;
            let name = self.schedule_name(&self.runs[ix].schedule);
            toast(
                &format!("schedules:input:{thread}"),
                NotificationLevel::Warning,
                &format!("“{name}” needs you"),
                "A scheduled run is waiting on a permission prompt or a question.",
                Some(thread),
            );
        } else if !pending {
            run.status = Status::Running;
            host::withdraw_notification(&format!("schedules:input:{thread}"));
        }
        self.save_runs();
    }

    fn thread_gone(&mut self, thread: &str) {
        if let Some(ix) = self.run_of(thread)
            && self.runs[ix].status.active()
        {
            // The user archived or deleted it: no need to tell them.
            self.run_failed(thread, "Its thread went away while it ran", false);
            self.save_runs();
            return;
        }
        // A header archived or deleted: the next run starts a new one.
        let mut changed = false;
        for s in &mut self.list {
            if s.header.as_deref() == Some(thread) {
                s.header = None;
                changed = true;
            }
        }
        if changed {
            self.save();
        }
    }

    /// Mark the run in `thread` failed, with a toast if `tell`.
    fn run_failed(&mut self, thread: &str, why: &str, tell: bool) {
        let Some(ix) = self.run_of(thread) else { return };
        let run = &mut self.runs[ix];
        run.status = Status::Failed;
        run.note = clip(why);
        run.ended = Some(host::now());
        if tell {
            let name = self.schedule_name(&self.runs[ix].schedule);
            toast(
                &format!("schedules:{thread}"),
                NotificationLevel::Error,
                &format!("“{name}” failed"),
                why,
                Some(thread),
            );
        }
    }

    /// A run's turn ended: read how it went, tell the user if they should
    /// look, and archive old runs.
    fn finish(&mut self, ix: usize) {
        let Some(thread) = self.runs[ix].thread.clone() else { return };
        let last = last_turn(&thread);
        self.finish_with(ix, last);
    }

    fn finish_with(&mut self, ix: usize, last: LastTurn) {
        let Some(thread) = self.runs[ix].thread.clone() else { return };
        let (status, note) = outcome_of(last);
        let run = &mut self.runs[ix];
        run.status = status;
        run.note.clone_from(&note);
        run.ended = Some(host::now());
        host::withdraw_notification(&format!("schedules:input:{thread}"));
        let schedule = run.schedule.clone();
        let name = self.schedule_name(&schedule);
        match status {
            Status::Flagged => toast(
                &format!("schedules:{thread}"),
                NotificationLevel::Warning,
                &format!("“{name}”"),
                &note,
                Some(&thread),
            ),
            Status::Failed => toast(
                &format!("schedules:{thread}"),
                NotificationLevel::Error,
                &format!("“{name}” failed"),
                &note,
                Some(&thread),
            ),
            _ => {}
        }
        self.archive_old(&schedule);
    }

    /// Archive the schedule's run threads past the newest `keep`, except
    /// ones still going or on screen.
    fn archive_old(&self, schedule: &str) {
        let Some(s) = self.index(schedule).map(|ix| &self.list[ix]) else { return };
        let threads = self
            .runs
            .iter()
            .rev()
            .filter(|r| r.schedule == schedule)
            .filter_map(|r| Some((r.thread.as_deref()?, r.status)))
            .skip(s.keep as usize);
        for (thread, status) in threads {
            if status.active() || shown(&Ref::thread(thread).to_string()) {
                continue;
            }
            if host::thread(thread)
                .is_some_and(|t| t.status == ThreadStatus::Idle && !t.needs_input)
            {
                host::archive_thread(thread);
            }
        }
    }

    fn schedule_name(&self, id: &str) -> String {
        self.index(id).map(|ix| self.list[ix].name.clone()).unwrap_or_else(|| "A schedule".into())
    }

    // ---- Changing schedules --------------------------------------------------

    /// Add a schedule, or replace the one with its id. Checks it first.
    fn put(&mut self, mut s: Schedule) -> Result<String, String> {
        let now = host::now();
        check(&mut s, now, host::utc_offset())?;
        let existing = self.index(&s.id);
        if existing.is_none() {
            s.id = new_id(&self.list);
            s.created = now;
            s.anchor = now;
        }
        let id = s.id.clone();
        match existing {
            Some(ix) => {
                let old = &self.list[ix];
                if old.name != s.name
                    && let Some(header) = &old.header
                {
                    host::rename_thread(header, &s.name);
                }
                // New timing: count from now, not from the old schedule's last run.
                if old.when != s.when || (!old.enabled && s.enabled) {
                    s.anchor = now;
                }
                if s.enabled {
                    s.ended = None;
                }
                self.list[ix] = s;
            }
            None => self.list.push(s),
        }
        self.sync_interests();
        self.save();
        self.tick();
        Ok(id)
    }

    fn set_enabled(&mut self, ix: usize, enabled: bool) {
        let s = &mut self.list[ix];
        if s.enabled == enabled {
            return;
        }
        s.enabled = enabled;
        if enabled {
            s.anchor = host::now();
            s.ended = None;
            if s.remaining == Some(0) {
                s.remaining = None;
            }
            if s.until.is_some_and(|u| u < s.anchor) {
                s.until = None;
            }
        }
        self.save();
        self.tick();
    }

    /// Run it now: the run started (or skipped, or failed), or None when it
    /// waits for its sidebar thread to be made first.
    fn run_now(&mut self, ix: usize) -> Option<Run> {
        let before = self.runs.len();
        self.start_run(ix, true);
        let run = self.runs.get(before..).and_then(<[Run]>::last).cloned();
        self.save();
        self.save_runs();
        run
    }

    fn remove(&mut self, ix: usize) {
        let s = self.list.remove(ix);
        // Its header is empty unless the user wrote in it: then it stays.
        if let Some(header) = &s.header
            && host::thread_item_count(header) == 0
        {
            host::archive_thread(header);
        }
        self.runs.retain(|r| r.schedule != s.id);
        self.sync_interests();
        self.save();
        self.save_runs();
        self.tick();
    }
}

/// Whether a run of `s` waits for its provider's accounts: it names one,
/// none are `listed`, and the plugin loaded under [`APPEAR_SECS`] ago
/// (`loaded`), so the provider may still be loading. After that, it runs on the default.
fn holds_for_accounts(s: &Schedule, listed: bool, loaded: u64) -> bool {
    s.account.is_some() && !listed && loaded <= APPEAR_SECS
}

/// A run's thread: auto, in the background, under the schedule's header
/// thread, on its model and account.
fn run_options(s: &Schedule, header: String, now: u64, offset: i32) -> ThreadOptions {
    ThreadOptions {
        model: s.model.clone(),
        effort: s.effort.clone(),
        // Always auto: plan runs can't act, and ask ones stall unattended.
        mode: Some(PermissionMode::Auto),
        title: Some(format!(
            "{} · {}",
            s.name,
            cron::label(now, now, offset).trim_start_matches("today ")
        )),
        instructions: Some(run_instructions(s)),
        rules: s.rules(),
        parent: Some(header),
        // Scheduled runs are unattended; `schedules` posts its own ALERT toast.
        background: true,
        account: s.account.clone(),
    }
}

/// Start a thread of `s` (a run, or its header) with `prompt` and
/// `options`: in its folder, or in a new one of its own if it has no project.
fn start(s: &Schedule, prompt: &str, options: &ThreadOptions) -> Result<String, String> {
    if s.projectless {
        host::start_projectless_thread(prompt, options)
    } else {
        host::start_thread_with(&s.cwd, prompt, options)
    }
}

/// Whether a schedule can be saved: it has a name, a prompt, a folder that
/// exists (or none, for one with no project, which has no worktree), and a
/// time that parses.
/// A one-off is kept with its year written in (see [`cron::When::canonical`])
/// and, if it's on, must still be to come.
fn check(s: &mut Schedule, now: u64, offset: i32) -> Result<(), String> {
    if s.name.trim().is_empty() {
        return Err("Give it a name.".into());
    }
    if s.prompt.trim().is_empty() {
        return Err("Give it a prompt.".into());
    }
    if s.projectless {
        if !s.cwd.trim().is_empty() {
            return Err("A schedule with no project has no folder.".into());
        }
        if s.worktree {
            return Err("A schedule with no project has no git repository for worktrees: give it \
                        a folder first."
                .into());
        }
    } else if s.cwd.trim().is_empty() {
        return Err("Say which folder it runs in.".into());
    }
    if hal_sdk::is_remote(&s.cwd) {
        return Err("Choose a folder on the computer that runs the schedule.".into());
    }
    let when = cron::parse_when(&s.when, now, offset)?;
    s.when = when.canonical(&s.when);
    if !s.enabled || !when.is_once() {
        return Ok(());
    }
    let shown = s.when.trim_start_matches("on ");
    match when.next_after(now, offset) {
        None => Err(format!("{shown} has passed: pick a time still to come.")),
        Some(at) if s.until.is_some_and(|until| at > until) => {
            Err(format!("{shown} is after its end date, so it would never run."))
        }
        Some(_) => Ok(()),
    }
}

/// A schedule id no other uses: `s-` and 6 letters or digits.
fn new_id(list: &[Schedule]) -> String {
    use std::hash::BuildHasher;
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    loop {
        let mut n = std::collections::hash_map::RandomState::new().hash_one(host::now());
        let id: String = (0..6)
            .map(|_| {
                let c = ALPHABET[(n % 36) as usize];
                n /= 36;
                c as char
            })
            .collect();
        let id = format!("s-{id}");
        if !list.iter().any(|s| s.id == id) {
            return id;
        }
    }
}

/// What the run's last turn left: its turn end, its reply and its last
/// error notice, back to the message that started it.
#[derive(Default)]
struct LastTurn {
    end: Option<TurnEnd>,
    reply: Option<String>,
    error: Option<String>,
}

fn plugin_interests(watch_threads: bool) -> Vec<Interest> {
    let mut interests = vec![
        Interest::all(Topic::Keybindings),
        Interest::all(Topic::Models),
        Interest::channels([ui::ACCOUNTS]),
    ];
    if watch_threads {
        // Run threads finishing, asking, going away. Not what's said in
        // them: that's read once, when a run ends.
        interests.push(Interest::all(Topic::Threads));
    }
    interests
}

const LAST_TURN_KINDS: [ItemKind; 4] =
    [ItemKind::TurnEnd, ItemKind::Assistant, ItemKind::Notice, ItemKind::User];

fn last_turn_from(keys: &[ItemKey], mut read_item: impl FnMut(u64) -> Option<Item>) -> LastTurn {
    let mut last = LastTurn::default();
    for key in keys.iter().rev() {
        match read_item(key.id) {
            Some(Item::TurnEnd(end)) if last.end.is_none() => last.end = Some(end),
            Some(Item::Assistant((text, _))) if last.reply.is_none() && !text.trim().is_empty() => {
                last.reply = Some(text);
            }
            Some(Item::Notice((text, true))) if last.error.is_none() => last.error = Some(text),
            // The message that started the turn: nothing before it is this run's.
            Some(Item::User(_)) => break,
            _ => {}
        }
    }
    last
}

fn last_turn(thread: &str) -> LastTurn {
    let keys = host::thread_items_of(thread, &LAST_TURN_KINDS, &[])
        .unwrap_or_else(|| host::thread_items(thread));
    last_turn_from(&keys, |id| host::thread_item(thread, id))
}

/// How a run's finished turn went.
fn outcome_of(last: LastTurn) -> (Status, String) {
    let Some(end) = last.end else {
        // The agent stopped without a result (it crashed, or was stopped).
        let why = last.error.unwrap_or_else(|| "It ended without a result".into());
        return (Status::Failed, clip(&why));
    };
    if end.is_error {
        let why = end.message.filter(|m| !m.trim().is_empty()).unwrap_or(end.subtype);
        return (Status::Failed, clip(&why));
    }
    judge_reply(&last.reply.unwrap_or_default())
}

/// A reply's status and note: flagged when its first line starts with
/// `ALERT` (however it's dressed: `ALERT:`, `**ALERT:**`, `ALERT -`).
fn judge_reply(reply: &str) -> (Status, String) {
    let first = reply.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let bare = first.trim_start_matches(['*', '_', '#', ' ']);
    // `get`, not slicing: the reply may start with any character.
    if bare.get(..ALERT.len()).is_some_and(|p| p.eq_ignore_ascii_case(ALERT)) {
        // The prefix matched, so it's ASCII and the cut is on a boundary.
        let rest = bare[ALERT.len()..].trim_start_matches(['*', '_', ':', '-', ' ']);
        return (Status::Flagged, clip(rest.trim_end_matches(['*', '_'])));
    }
    (Status::Ok, clip(first.trim_matches(['*', '_', '#', ' '])))
}

/// At most [`NOTE_CHARS`], on one line.
fn clip(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    if line.chars().count() <= NOTE_CHARS {
        return line.to_owned();
    }
    let mut out: String = line.chars().take(NOTE_CHARS - 1).collect();
    out.push('…');
    out
}

fn toast(key: &str, level: NotificationLevel, title: &str, body: &str, thread: Option<&str>) {
    let shown = host::notify(&NotificationSpec {
        key: key.to_owned(),
        kind: "schedule".into(),
        level,
        title: title.to_owned(),
        body: (!body.is_empty()).then(|| body.to_owned()),
        open: thread.map(|t| Ref::thread(t).to_string()),
        ..Default::default()
    });
    // Too many lately: the run's status in the pane still says it.
    if let Err(err) = shown {
        host::log(&format!("couldn't show “{title}”: {err}"));
    }
}

/// The system prompt a run gets on top of the usual one.
fn run_instructions(s: &Schedule) -> String {
    format!(
        "This is an unattended run of the scheduled prompt \u{201c}{name}\u{201d} ({when}), started by the \
         Schedules plugin. Nobody is watching while it runs, and it runs again on schedule, each time in \
         a new thread. Work on your own: don't ask questions you can settle yourself, and keep what you \
         do within what the prompt asks.\n\n\
         Begin your final reply with a one-line summary. If the user should look at the result or act \
         on it, begin that line with `ALERT:` (they get a notification); otherwise don't use that word \
         at the start.",
        name = s.name,
        when = s.when,
    )
}

/// The system prompt of a schedule's header thread, in case the user writes
/// in it.
fn header_instructions(s: &Schedule) -> String {
    format!(
        "This thread holds the runs of the scheduled prompt \u{201c}{name}\u{201d} ({when}): each run is a \
         thread nested under this one in the sidebar. The prompt is:\n\n{prompt}\n\n\
         The user can manage schedules with the halicarnassus:schedules skill.",
        name = s.name,
        when = s.when,
        prompt = s.prompt,
    )
}

export_plugin!(Schedules);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn judges_replies() {
        let judged = |r: &str| judge_reply(r);
        assert_eq!(judged("All green.\nDetails…"), (Status::Ok, "All green.".into()));
        assert_eq!(judged("ALERT: disk full"), (Status::Flagged, "disk full".into()));
        assert_eq!(judged("**ALERT:** CI red**"), (Status::Flagged, "CI red".into()));
        assert_eq!(judged("alert - look"), (Status::Flagged, "look".into()));
        assert_eq!(judged(""), (Status::Ok, String::new()));
        // Starting with any character, ASCII or not, doesn't panic.
        assert_eq!(judged("⚠️ x").0, Status::Ok);
        assert_eq!(judged("日本語の返事").0, Status::Ok);
        assert_eq!(judged("éééé").0, Status::Ok);
        assert_eq!(judged("ALER").0, Status::Ok);
    }

    #[test]
    fn clips_notes() {
        assert_eq!(clip("\n\n  first line  \nsecond"), "first line");
        let long = "x".repeat(400);
        assert_eq!(clip(&long).chars().count(), NOTE_CHARS);
        assert!(clip(&long).ends_with('…'));
    }

    #[test]
    fn runs_go_on_the_schedules_account() {
        let s = Schedule { name: "CI".into(), account: Some("work".into()), ..Default::default() };
        let options = run_options(&s, "h1".into(), 1_795_694_400, 0);
        assert_eq!(options.account.as_deref(), Some("work"));
        assert_eq!(options.parent.as_deref(), Some("h1"));
        let s = Schedule { account: None, ..s };
        assert_eq!(run_options(&s, "h1".into(), 1_795_694_400, 0).account, None);
    }

    #[test]
    fn a_run_on_an_account_waits_for_the_accounts_at_launch() {
        let on = Schedule { account: Some("work".into()), ..Default::default() };
        assert!(holds_for_accounts(&on, false, 0));
        assert!(holds_for_accounts(&on, false, APPEAR_SECS));
        // Listed, or Claude never came: it runs.
        assert!(!holds_for_accounts(&on, true, 0));
        assert!(!holds_for_accounts(&on, false, APPEAR_SECS + 1));
        // On the default, nothing to wait for.
        assert!(!holds_for_accounts(&Schedule::default(), false, 0));
    }

    #[test]
    fn checks_schedules() {
        let ok = Schedule {
            name: "n".into(),
            prompt: "p".into(),
            cwd: "/tmp".into(),
            when: "hourly".into(),
            ..Default::default()
        };
        // 2026-11-26 12:00 UTC.
        let now = 1_795_694_400;
        let check = |mut s: Schedule| check(&mut s, now, 0);
        assert!(check(ok.clone()).is_ok());
        // No folder only with no project, and then no worktree.
        assert!(check(Schedule { cwd: String::new(), ..ok.clone() }).is_err());
        let chat = Schedule { cwd: String::new(), projectless: true, ..ok.clone() };
        assert!(check(chat.clone()).is_ok());
        assert!(check(Schedule { worktree: true, ..chat.clone() }).is_err());
        assert!(check(Schedule { cwd: "/tmp".into(), ..chat }).is_err());
        assert!(check(Schedule { name: " ".into(), ..ok.clone() }).is_err());
        assert!(check(Schedule { when: "sometimes".into(), ..ok.clone() }).is_err());
        assert!(check(Schedule { prompt: String::new(), ..ok.clone() }).is_err());
        // Another computer's folder (from a remote thread): never.
        assert!(check(Schedule { cwd: "remote:s1:/srv/app".into(), ..ok.clone() }).is_err());
        // A one-off gets its year, and must be to come if it's on.
        let mut once = Schedule { when: "jan 20 9:00".into(), enabled: true, ..ok.clone() };
        assert!(super::check(&mut once, now, 0).is_ok());
        assert_eq!(once.when, "on 2027-01-20 09:00");
        let past = Schedule { when: "2026-11-26 11:00".into(), enabled: true, ..ok.clone() };
        assert!(check(past.clone()).is_err());
        // Off (it ran already): kept as it is.
        assert!(check(Schedule { enabled: false, ..past }).is_ok());
        // After its own end date: it would never run.
        let until = Some(now + 3600);
        assert!(
            check(Schedule { when: "in 2h".into(), enabled: true, until, ..ok.clone() }).is_err()
        );
        assert!(check(Schedule { when: "in 30m".into(), enabled: true, until, ..ok }).is_ok());
    }

    #[test]
    fn empty_schedules_omit_thread_interest() {
        let without = plugin_interests(false);
        assert!(!without.iter().any(|i| i.topic == Topic::Threads));
        let with = plugin_interests(true);
        assert!(with.iter().any(|i| i.topic == Topic::Threads));
    }

    #[test]
    fn last_turn_from_stops_at_user_and_reads_only_filtered_keys() {
        let keys = vec![
            ItemKey { id: 1, rev: 1 },
            ItemKey { id: 2, rev: 1 },
            ItemKey { id: 800, rev: 1 },
            ItemKey { id: 999, rev: 1 },
            ItemKey { id: 1000, rev: 1 },
        ];
        let mut calls = 0usize;
        let last = last_turn_from(&keys, |id| {
            calls += 1;
            match id {
                1000 => Some(Item::TurnEnd(TurnEnd {
                    subtype: "success".into(),
                    cost: Some(0.02),
                    duration_ms: Some(100),
                    output_tokens: Some(40),
                    is_error: false,
                    message: None,
                })),
                999 => Some(Item::Assistant(("ALERT: build failed".into(), false))),
                800 => Some(Item::User(("run checks".into(), Vec::new()))),
                _ => unreachable!("must stop at User(800)"),
            }
        });
        assert_eq!(calls, 3);
        assert_eq!(outcome_of(last), (Status::Flagged, "build failed".into()));
    }

    #[test]
    fn settle_all_does_not_save_when_no_active_runs() {
        let mut plugin = Schedules::default();
        plugin.runs.push(Run { status: Status::Ok, ..Default::default() });
        // No active runs: settle_all must not call host::kv_set (which would panic in unit tests).
        plugin.settle_all();
    }
}
