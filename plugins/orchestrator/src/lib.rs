//! Orchestrator: roles for work bigger than one thread (a coordinator with
//! builder and reviewer threads, `docs/agents/coordination.md`).
//!
//! A role has a prompt and an ordered list of models, each on an account
//! with an effort ([`store`]). `hal thread new --role <id>` asks this
//! plugin which one a new thread gets ([`resolve`]): the first that can be
//! used and has allowance above the floor, with the reason. The host then
//! records the thread here. The user edits the roles in Settings → Roles
//! ([`ui`]); `hal call orchestrator …` reads them ([`cli`]).

mod alerts;
mod cli;
mod edit;
mod notes;
mod notes_pane;
mod pane;
mod phone;
mod prompts;
mod resolve;
mod run;
mod store;
mod ui;

use std::collections::{HashMap, HashSet};

use hal_sdk::{
    accounts::Accounts,
    allowance::{self, Emitted},
    interests::{self, Interest, Topic},
    models::Providers,
    *,
};
use resolve::World;
use store::Roles;

const ID: &str = "hal.orchestrator";
/// The Settings section's panel.
const SETTINGS: &str = "roles";

/// The run's icon: a conductor and the players (Agents has the robot).
const ICON: &str = "orchestra";
/// The conversation's drawer, where the run pane is a section.
const DRAWER: &str = "hal.conversation/drawer";
/// A reading older than this is asked for again at a checkpoint.
const STALE_SECS: u64 = 120;
/// How long after a checkpoint the run is looked at once more.
const LOOK_AGAIN_MS: u32 = 45_000;

#[derive(Default)]
pub struct Orchestrator {
    roles: Roles,
    ui: ui::Ui,
    /// Coordinators with an alert held until they stop asking the user.
    held: HashSet<String>,
    /// Coordinators checked since the last look again, and its timer.
    again: HashSet<String>,
    again_timer: Option<String>,
    /// When each source was last asked for a fresh reading.
    asked: HashMap<String, u64>,
    notes: notes::Notes,
    notes_ui: notes_pane::Ui,
}

impl Orchestrator {
    /// What the app knows now. Shipped roles get their default models the
    /// first time the catalog has them.
    fn world(&mut self) -> World {
        let sources = channels::published(allowance::CHANNEL, None)
            .into_iter()
            .filter_map(|v| Emitted::decode(&v.plugin, &v.key, &v.value))
            .map(|e| e.source)
            .collect();
        let world = World {
            models: host::models(),
            providers: Providers::load(),
            accounts: Accounts::load_all(),
            sources,
            now: host::now(),
        };
        if resolve::fill_defaults(&mut self.roles, &world) {
            store::save(&self.roles);
        }
        world
    }

    /// The coordinator of the run `thread` is in: itself or the nearest
    /// thread above it with the coordinator role.
    fn coordinator_of(thread: &str) -> Option<String> {
        let parents: HashMap<String, String> = host::threads()
            .into_iter()
            .filter_map(|t| match t.parent {
                Some(ThreadParent::Thread(p)) => Some((t.id, p)),
                _ => None,
            })
            .collect();
        let mut at = thread.to_owned();
        for _ in 0..32 {
            if run::is_coordinator(store::record(&at).as_ref()) {
                return Some(at);
            }
            parents.get(&at)?.clone_into(&mut at);
        }
        None
    }

    /// A checkpoint of `thread`'s run: a worker started or a turn ended.
    /// Stale readings are asked for again; the run is checked now and once
    /// more a little later.
    fn checkpoint(&mut self, thread: &str) {
        let Some(coordinator) = Self::coordinator_of(thread) else { return };
        let now = host::now();
        for v in channels::published(allowance::CHANNEL, None) {
            let Some(e) = Emitted::decode(&v.plugin, &v.key, &v.value) else { continue };
            let fresh = e.source.fetched_at.is_some_and(|t| now.saturating_sub(t) < STALE_SECS);
            let asked =
                self.asked.get(&e.source.id).is_some_and(|t| now.saturating_sub(*t) < STALE_SECS);
            if !fresh && !asked {
                self.asked.insert(e.source.id.clone(), now);
                let (method, args) =
                    allowance::Request::Refresh { source: Some(e.source.id) }.to_call();
                host::call_plugin(&e.plugin, method, &args);
            }
        }
        self.check(&coordinator);
        self.again.insert(coordinator);
        if self.again_timer.is_none() {
            let token = timer_token("look-again");
            host::set_timer(LOOK_AGAIN_MS, &token);
            self.again_timer = Some(token);
        }
    }

    /// Tell `coordinator` of the buckets its run uses that are low, once
    /// each: not while it asks the user something (held until then), and
    /// not when it's gone or its run is over.
    fn check(&mut self, coordinator: &str) {
        let live: Vec<_> =
            host::threads().into_iter().map(|t| (t.id, String::new(), t.parent)).collect();
        let family = run::family(coordinator, &live, &[]);
        let activity = thread_activity(family.iter().map(|(id, ..)| id.as_str()));
        let members: Vec<alerts::Member> = family
            .into_iter()
            .map(|(id, ..)| {
                let state = activity.get(&id);
                alerts::Member {
                    running: state.is_some_and(|s| s.running),
                    waits: state.is_some_and(|s| s.waiting.is_some() || s.asked()),
                    used: used(&id),
                    id,
                }
            })
            .collect();
        let world = self.world();
        match alerts::plan(coordinator, &members, &world, &self.roles, store::warned) {
            alerts::Plan::Nothing => {
                self.held.remove(coordinator);
            }
            alerts::Plan::Hold => {
                self.held.insert(coordinator.to_owned());
            }
            alerts::Plan::Send { text, keys } => {
                self.held.remove(coordinator);
                let options = SendOptions { as_plugin: true, ..Default::default() };
                host::send_with(coordinator, &text, &[], &options);
                for key in keys {
                    store::set_warned(&key);
                }
            }
        }
    }
}

/// The model and account thread `id` runs on, and its role: as recorded,
/// else as it runs now.
fn used(id: &str) -> Option<alerts::Used> {
    let record = store::record(id);
    let model = match record.as_ref().and_then(|r| r.model.clone()) {
        Some(model) => model,
        None => host::thread(id)?.model?,
    };
    let model = match (model.contains(':'), host::thread_provider(id)) {
        (false, Some(provider)) => format!("{provider}:{model}"),
        _ => model,
    };
    let account =
        record.as_ref().and_then(|r| r.account.clone()).or_else(|| host::thread_account(id));
    Some(alerts::Used { role: record.map(|r| r.role), model, account })
}

impl Plugin for Orchestrator {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Orchestrator")
            .description(
                "Roles for coordinated work: which model each role runs on, by allowance, and \
                 its prompt",
            )
            .settings(SETTINGS, "Roles", "bot")
            .setting(
                "roles",
                "Roles",
                "orchestrator orchestrate coordinator builder reviewer challenger worker role \
                 subthread agents",
            )
            .setting("models", "Models of a role", "model order fallback account effort allowance")
            .setting(
                "floor",
                "Skip a model at or under",
                "floor threshold allowance left low quota limit",
            )
            .setting("prompt", "Role prompt", "prompt instructions system reset default")
            .capability("threads")
            .panel(pane::SECTION, "Run")
            .on_phone_in(pane::SECTION, PanelScope::Thread)
            .panel_icon(pane::SECTION, ICON)
            .panel(pane::SUMMARY, "Run: summary")
            // Drawn in the conversation's drawer, for its thread.
            .embedded(pane::SECTION)
            .panel(notes_pane::PANEL, "Notes")
            .on_phone(notes_pane::PANEL)
            .panel_icon(notes_pane::PANEL, "pencil")
            // The panel bound to one project, as the Run section opens it.
            .panel(notes_pane::BOUND, "Notes")
            .viewer(notes_pane::KIND, notes_pane::BOUND)
            .command(notes_pane::COMMAND, "Orchestrator: Project notes", None)
            .command_keywords(
                notes_pane::COMMAND,
                &["notes", "project", "approve", "proposed", "memory", "instructions", "prompt"],
            )
            .command("open-run", "Orchestrator: Show the run", None)
            .command_keywords(
                "open-run",
                &["run", "orchestrate", "coordinator", "workers", "stages", "roles", "pane"],
            )
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        self.roles = store::load();
        self.world();
        // The approved notes again: channel values don't outlive a run.
        self.notes = notes::load();
        self.notes_ui.errors =
            notes::publish_all(&self.notes, &notes::publish).into_iter().collect();
        host::extend(&[Extension {
            point: DRAWER.into(),
            panel: pane::SECTION.into(),
            title: "Run".into(),
            icon: ICON.into(),
            summary: pane::SUMMARY.into(),
            order: 2,
        }]);
        // Turns starting and ending, threads made, questions answered.
        interests::subscribe(&[Interest::all(Topic::Threads)]);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            pane::SECTION => return pane::section(self, view),
            pane::SUMMARY => return pane::summary(view),
            notes_pane::PANEL | notes_pane::BOUND => return notes_pane::render(self, view),
            SETTINGS => {}
            _ => return div(),
        }
        interests::subscribe_view(
            view.id,
            &[
                interests::Interest::all(interests::Topic::Models),
                interests::Interest::channels([allowance::CHANNEL, hal_sdk::accounts::CHANNEL]),
            ],
        );
        let world = self.world();
        ui::render(self, &world, view)
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        match &event {
            UiEvent::Action(a) if let Some(thread) = a.strip_prefix("open:") => {
                host::open(&Ref::thread(thread.to_owned()).as_string(), Placement::Auto);
            }
            // An archived worker comes back first: its transcript is there then.
            UiEvent::Action(a) if let Some(thread) = a.strip_prefix("unarchive:") => {
                host::unarchive_thread(thread);
                host::open(&Ref::thread(thread.to_owned()).as_string(), Placement::Auto);
            }
            UiEvent::Action(a) if a.starts_with("roles:") => {
                open_settings(Some(&format!("{ID}/{SETTINGS}")));
            }
            UiEvent::Action(a) if notes_pane::act(self, view.map_or(0, |v| v.id), a) => {}
            UiEvent::InputChanged(s) if s.id.starts_with(notes_pane::INPUT) => {
                notes_pane::typed(self, &s.id, &s.text);
            }
            UiEvent::Command(c) if c == notes_pane::COMMAND => {
                host::open(&notes_pane::reference(), Placement::Auto);
            }
            UiEvent::Command(c) if c == "open-run" => {
                let Some(thread) = host::active_thread() else { return };
                match run_section(&thread) {
                    Ok(section) => {
                        host::call_plugin("hal.conversation", "drawer-open", &[thread, section]);
                    }
                    Err(why) => no_run(why),
                }
            }
            UiEvent::Timer(t) if self.again_timer.as_ref() == Some(t) => {
                self.again_timer = None;
                for coordinator in std::mem::take(&mut self.again) {
                    self.check(&coordinator);
                }
            }
            _ => ui::handle(self, view.map(|v| v.id), event),
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            // A new turn clears what the worker said of itself.
            HostEvent::TurnStarted(thread) => {
                if store::set_status(&thread, None) {
                    host::request_render();
                }
            }
            HostEvent::ThreadCreated(thread) | HostEvent::TurnFinished(thread) => {
                self.checkpoint(&thread);
            }
            // A held alert goes once the coordinator's question is answered.
            HostEvent::ThreadInput(e) if !e.pending && self.held.contains(&e.thread) => {
                self.check(&e.thread);
            }
            HostEvent::ThreadStatusChanged(e)
                if !e.needs_input && self.held.contains(&e.thread) =>
            {
                self.check(&e.thread);
            }
            _ => {}
        }
    }

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        cli::call(self, method, &args, caller)
    }
}

/// The Run section of `thread`'s drawer: this plugin's own, or for a
/// thread on another computer that computer's, by the reference its drawer
/// lists. Why there's none, if there isn't.
fn run_section(thread: &str) -> Result<String, String> {
    if !hal_sdk::is_remote(thread) {
        return Ok(format!("{ID}/{}", pane::SECTION));
    }
    let sections = host::computer_panels(thread, DRAWER)?;
    remote_section(&sections).ok_or_else(|| {
        "That computer's drawer has no Run section: its Orchestrator plugin is off, or its \
         app is older than this one."
            .to_owned()
    })
}

/// The Run section among another computer's drawer sections.
fn remote_section(sections: &[ExtensionRef]) -> Option<String> {
    sections.iter().find(|s| s.plugin == ID).map(|s| s.panel.clone())
}

/// "Show the run" found nothing to show: say why.
fn no_run(why: String) {
    let spec = NotificationSpec {
        key: "orchestrator.no-run".into(),
        kind: "orchestrator.no-run".into(),
        title: "No run to show".into(),
        body: Some(why),
        ..Default::default()
    };
    if let Err(err) = host::notify(&spec) {
        host::log(&format!("couldn't say why there's no run: {err}"));
    }
}

export_plugin!(Orchestrator);

#[cfg(test)]
mod tests {
    use super::*;

    fn section(plugin: &str, panel: &str) -> ExtensionRef {
        ExtensionRef {
            plugin: plugin.into(),
            plugin_name: plugin.into(),
            panel: panel.into(),
            title: String::new(),
            icon: String::new(),
            summary: String::new(),
            order: 0,
        }
    }

    /// Another computer's Run section is found by its plugin, whatever the
    /// reference: none when its plugin is off there.
    #[test]
    fn the_remote_run_section_is_found_by_its_plugin() {
        let run = "remote:0123456789abcdef:panel:hal.orchestrator/run?thread=t";
        let listed = [section("hal.conversation", "hal.conversation/session"), section(ID, run)];
        assert_eq!(remote_section(&listed).as_deref(), Some(run));
        assert_eq!(remote_section(&listed[..1]), None);
    }
}
