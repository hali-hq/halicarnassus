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

use std::collections::{BTreeSet, HashMap, HashSet};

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
/// Its setting "Start new threads with Orchestrate on" (each project's).
const ORCHESTRATE_NEW_SETTING: &str = "orchestrate-new";

/// The run's icon: a conductor and the players (Agents has the robot).
const ICON: &str = "orchestra";
/// The conversation's drawer, where the run pane is a section.
const DRAWER: &str = "hal.conversation/drawer";
/// A reading older than this is asked for again at a checkpoint.
const STALE_SECS: u64 = 120;
/// How long after a checkpoint the run is looked at once more.
const LOOK_AGAIN_MS: u32 = 45_000;
/// Where the composer reads which projects' new threads start with
/// Orchestrate on: key `projects`, a JSON array of folders.
#[cfg_attr(test, expect(dead_code, reason = "tests keep what would be published"))]
const ORCHESTRATE_NEW: &str = "hal.orchestrator.orchestrate-new/v1";

#[derive(Default)]
pub struct Orchestrator {
    /// The computer's roles, with the two thresholds every list uses.
    roles: Roles,
    /// Projects' own roles by folder, as read on first use (`None`: it
    /// has none, and uses the computer's).
    projects: HashMap<String, Option<Roles>>,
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
    /// The projects whose new threads start with Orchestrate on (Settings →
    /// Roles), published on [`ORCHESTRATE_NEW`] for the composer.
    orchestrate_new: BTreeSet<String>,
}

impl Orchestrator {
    /// What the app knows now. Shipped roles get their default models the
    /// first time the catalog has them, in the computer's list and in
    /// `project`'s own.
    fn world(&mut self, project: Option<&str>) -> World {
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
        self.fill(project, &world);
        world
    }

    /// Give shipped roles their default models from `world`'s catalog, in
    /// the computer's list and in `project`'s own.
    fn fill(&mut self, project: Option<&str>, world: &World) {
        if resolve::fill_defaults(&mut self.roles, world) {
            store::save(&self.roles);
        }
        if let Some(project) = project
            && self.has_own(project)
            && let Some(Some(own)) = self.projects.get_mut(project)
            && resolve::fill_defaults(own, world)
        {
            store::save_project(project, Some(own));
        }
    }

    /// Whether `project` has roles of its own (read on first use).
    fn has_own(&mut self, project: &str) -> bool {
        if !self.projects.contains_key(project) {
            self.projects.insert(project.to_owned(), store::load_project(project));
        }
        matches!(self.projects.get(project), Some(Some(_)))
    }

    /// The roles `project` uses (`None`: the computer's): its own, else
    /// the computer's. The thresholds are always the computer's.
    fn list(&mut self, project: Option<&str>) -> &mut Roles {
        let (floor, warn) = (self.roles.floor, self.roles.warn);
        if let Some(project) = project
            && self.has_own(project)
            && let Some(Some(own)) = self.projects.get_mut(project)
        {
            (own.floor, own.warn) = (floor, warn);
            return own;
        }
        &mut self.roles
    }

    /// Keep `roles` as `project`'s own (`None`: as the computer's).
    fn keep(&mut self, project: Option<&str>, roles: Roles) {
        match project {
            Some(project) => {
                store::save_project(project, Some(&roles));
                self.projects.insert(project.to_owned(), Some(roles));
            }
            None => {
                self.roles = roles;
                store::save(&self.roles);
            }
        }
    }

    /// Pages that show `project`'s roles (`None`: the computer's, and
    /// those of every project that uses them), but `except`'s, fill their
    /// inputs again at their next draw.
    fn refill_pages(&mut self, project: Option<&str>, except: Option<u64>) {
        let projects = &self.projects;
        let inherits = |f: &str| !matches!(projects.get(f), Some(Some(_)));
        self.ui.refill_where(except, |s| {
            s == project || (project.is_none() && s.is_some_and(inherits))
        });
    }

    /// `project` goes back to the computer's roles. Whether it had its own.
    fn drop_own(&mut self, project: &str) -> bool {
        if !self.has_own(project) {
            return false;
        }
        store::save_project(project, None);
        self.projects.insert(project.to_owned(), None);
        true
    }

    /// Whether `project`'s new threads start with Orchestrate on.
    fn orchestrates_new(&self, project: &str) -> bool {
        self.orchestrate_new.contains(project)
    }

    /// Set whether `project`'s new threads start with Orchestrate on: kept
    /// and told to the composer. Its roles stay as they are.
    fn set_orchestrate_new(&mut self, project: &str, on: bool) {
        let changed = if on {
            self.orchestrate_new.insert(project.to_owned())
        } else {
            self.orchestrate_new.remove(project)
        };
        if changed {
            store::save_orchestrate_new(&self.orchestrate_new);
            publish_orchestrate_new(&self.orchestrate_new);
        }
    }

    /// Show the Run section on coordinators only: the live threads whose
    /// record says so, and `started`, which may not be listed yet. Called at
    /// start, when a thread is recorded and on [`moves_coordinators`].
    pub fn limit_run(started: Option<&str>) {
        let live = host::threads().into_iter().map(|t| t.id);
        let threads = run::coordinators(live.chain(started.map(str::to_owned)), store::record);
        if let Err(err) = channels::limit_panel(pane::SECTION, &threads) {
            host::log(&format!("couldn't say which threads have a run: {err}"));
        }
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
        // The roles of the coordinator's project.
        let project = notes::project_of(coordinator);
        let world = self.world(project.as_deref());
        let roles = self.list(project.as_deref());
        match alerts::plan(coordinator, &members, &world, roles, store::warned) {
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
            .setting(
                ORCHESTRATE_NEW_SETTING,
                "Start new threads with Orchestrate on",
                "orchestrate orchestrator coordinator default new thread project start on",
            )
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
        self.world(None);
        // The approved notes again: channel values don't outlive a run.
        self.notes = notes::load();
        self.notes_ui.errors =
            notes::publish_all(&self.notes, &notes::publish).into_iter().collect();
        self.orchestrate_new = store::orchestrate_new();
        publish_orchestrate_new(&self.orchestrate_new);
        // First, so the section never shows on another thread.
        Self::limit_run(None);
        host::extend(&[Extension {
            point: DRAWER.into(),
            panel: pane::SECTION.into(),
            title: "Run".into(),
            icon: ICON.into(),
            summary: pane::SUMMARY.into(),
            order: 2,
        }]);
        // Turns starting and ending, threads made, questions answered;
        // threads restored from the archive; and this plugin turned on again.
        interests::subscribe(&[
            Interest::all(Topic::Threads),
            Interest::all(Topic::Plugins),
            Interest::channels([channels::ARCHIVE_CHANNEL]),
        ]);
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
                // The project list, for the selector: no thread's own changes.
                interests::Interest::threads(Topic::Threads, std::iter::empty::<&str>()),
            ],
        );
        ui::render(self, view)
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
            // The Run section's Roles…: the page shows the run's project.
            UiEvent::Action(a) if let Some(project) = a.strip_prefix("roles:") => {
                let section = format!("{ID}/{SETTINGS}");
                host::open_modal(
                    hal_sdk::SETTINGS,
                    &props(&[("section", &section), ("project", project)]),
                );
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
        if moves_coordinators(&event, store::record) {
            Self::limit_run(None);
        }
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

/// Whether `event` can change which live threads are coordinators: one of
/// them deleted (its `record` outlives it; removing a project deletes many
/// threads one by one), the archive changed, or this plugin turned on again.
/// It heard of neither while it was off, and turning it on runs no `init`.
fn moves_coordinators(event: &HostEvent, record: impl Fn(&str) -> Option<store::Record>) -> bool {
    match event {
        HostEvent::ThreadDeleted(thread) => run::is_coordinator(record(thread).as_ref()),
        HostEvent::PluginsChanged => true,
        HostEvent::ChannelChanged(name) => name == channels::ARCHIVE_CHANNEL,
        _ => false,
    }
}

/// Tell the composer which projects' new threads start with Orchestrate on.
#[cfg(not(test))]
fn publish_orchestrate_new(projects: &BTreeSet<String>) {
    let done = match orchestrate_new_value(projects) {
        Some(value) => channels::publish(ORCHESTRATE_NEW, "projects", &value),
        None => channels::withdraw(ORCHESTRATE_NEW, "projects"),
    };
    if let Err(err) = done {
        host::log(&format!("couldn't publish the Orchestrate default: {err}"));
    }
}

/// In tests: what would be published, kept to read back.
#[cfg(test)]
fn publish_orchestrate_new(projects: &BTreeSet<String>) {
    tests::PUBLISHED.with_borrow_mut(|p| p.push(orchestrate_new_value(projects)));
}

/// The channel's value for `projects`: a JSON array of folders, or none
/// (withdrawn) when there are none.
fn orchestrate_new_value(projects: &BTreeSet<String>) -> Option<String> {
    let list = projects.iter().map(|p| json::Value::String(p.clone())).collect();
    (!projects.is_empty()).then(|| json::Value::Array(list).to_string())
}

/// The Run section of `thread`'s drawer: this plugin's own, or for a
/// thread on another computer that computer's, by the reference its drawer
/// lists. Why there's none, if there isn't.
fn run_section(thread: &str) -> Result<String, String> {
    if !hal_sdk::is_remote(thread) {
        return local_section(store::record(thread).as_ref());
    }
    let sections = host::computer_panels(thread, DRAWER)?;
    remote_section(&sections).ok_or_else(|| {
        format!("{NOT_ORCHESTRATED} Or the Orchestrator plugin is off on its computer.")
    })
}

/// Why a conversation has no run.
const NOT_ORCHESTRATED: &str = "This conversation wasn't started with Orchestrate.";

/// The Run section of a thread here with this record: a coordinator's only.
fn local_section(record: Option<&store::Record>) -> Result<String, String> {
    if run::is_coordinator(record) {
        Ok(format!("{ID}/{}", pane::SECTION))
    } else {
        Err(NOT_ORCHESTRATED.to_owned())
    }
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
    use std::cell::RefCell;

    use super::*;

    thread_local! {
        /// What was published on `ORCHESTRATE_NEW`, in order (`None`: withdrawn).
        pub static PUBLISHED: RefCell<Vec<Option<String>>> = RefCell::default();
    }

    /// A project's "Start new threads with Orchestrate on" is kept and
    /// published apart from the roles: setting it gives the project no
    /// roles of its own. Off again withdraws it when no project is On.
    #[test]
    fn the_orchestrate_default_is_kept_apart_from_the_roles() {
        let mut p = Orchestrator::default();
        ui::handle(&mut p, Some(1), UiEvent::Action("scope:/work/a".into()));
        ui::handle(&mut p, Some(1), UiEvent::Action(format!("{ORCHESTRATE_NEW_SETTING}:")));
        assert!(p.orchestrates_new("/work/a"));
        assert!(!p.has_own("/work/a"), "no copy of the roles");
        assert_eq!(store::kv_get("roles:/work/a"), None);
        let published = PUBLISHED.with_borrow(Clone::clone);
        assert_eq!(published, [Some(r#"["/work/a"]"#.to_owned())]);
        // Read back as after a reload or a restart.
        assert_eq!(store::orchestrate_new(), BTreeSet::from(["/work/a".to_owned()]));
        p.set_orchestrate_new("/work/b", true);
        p.set_orchestrate_new("/work/a", false);
        assert_eq!(store::orchestrate_new(), BTreeSet::from(["/work/b".to_owned()]));
        p.set_orchestrate_new("/work/b", false);
        let published = PUBLISHED.with_borrow(Clone::clone);
        assert_eq!(published.len(), 4);
        assert_eq!(published[2].as_deref(), Some(r#"["/work/b"]"#));
        assert_eq!(published[3], None, "withdrawn");
        assert_eq!(store::kv_get("orchestrate-new"), None);
        // With this computer's roles shown there's nothing to set.
        ui::handle(&mut p, Some(1), UiEvent::Action("scope:".into()));
        ui::handle(&mut p, Some(1), UiEvent::Action(format!("{ORCHESTRATE_NEW_SETTING}:")));
        assert!(p.orchestrate_new.is_empty());
    }

    /// A stored value that doesn't read counts as Off everywhere.
    #[test]
    fn an_unreadable_orchestrate_default_is_off() {
        for bad in ["{not json", r#"{"projects":["/work/a"]}"#, r#""/work/a""#] {
            store::kv_set("orchestrate-new", Some(bad));
            assert!(store::orchestrate_new().is_empty(), "{bad}");
        }
        store::kv_set("orchestrate-new", Some(r#"["/work/a", 3]"#));
        assert_eq!(store::orchestrate_new(), BTreeSet::from(["/work/a".to_owned()]));
    }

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

    /// A run in project A while Settings shows project B: the run's stages
    /// come from A's roles (`list` of the coordinator's project, as
    /// `pane::section` and `check` ask), not from the list on screen.
    #[test]
    fn a_run_reads_its_projects_roles_whatever_settings_shows() {
        let mut p = Orchestrator::default();
        let mut a = p.roles.clone();
        a.add("Docs writer");
        p.keep(Some("/work/a"), a);
        let mut b = p.roles.clone();
        b.remove("design-challenger");
        p.keep(Some("/work/b"), b);
        ui::handle(&mut p, Some(1), UiEvent::Action("scope:/work/b".into()));
        let coordinator = run::Member {
            id: "c".into(),
            title: "Plan".into(),
            parent: None,
            archived: false,
            record: Some(store::Record { role: "coordinator".into(), ..Default::default() }),
            status: None,
            running: false,
            waits: false,
            model: String::new(),
        };
        let stages = |roles: &Roles| {
            let run = run::build("c", roles, std::slice::from_ref(&coordinator), |_| String::new());
            run.stages.into_iter().map(|s| s.title).collect::<Vec<_>>()
        };
        let in_a = stages(p.list(Some("/work/a")));
        assert!(in_a.contains(&"Docs writer".to_owned()), "{in_a:?}");
        assert!(in_a.contains(&"Design challenger".to_owned()), "{in_a:?}");
        // The alerts read the same list, with the computer's levels.
        p.roles.set_thresholds(5, 40).unwrap();
        let a = p.list(Some("/work/a"));
        assert_eq!((a.floor, a.warn, a.get("docs-writer").is_some()), (5, 40, true));
    }

    /// The list of coordinators is worked out again when one of them is
    /// deleted, the archive changes or the plugin is turned on again; not for
    /// another thread's deletion, its own publish, nor each turn.
    #[test]
    fn the_coordinators_are_listed_again_when_they_can_have_changed() {
        let role = |role: &str| store::Record { role: role.into(), ..Default::default() };
        let record = |thread: &str| match thread {
            "lead" => Some(role("coordinator")),
            "worker" => Some(role("builder")),
            _ => None,
        };
        let moves = |event: HostEvent| moves_coordinators(&event, record);
        let channel = |name: &str| HostEvent::ChannelChanged(name.into());
        assert!(moves(HostEvent::ThreadDeleted("lead".into())));
        assert!(!moves(HostEvent::ThreadDeleted("worker".into())));
        assert!(!moves(HostEvent::ThreadDeleted("plain".into())));
        assert!(moves(HostEvent::PluginsChanged));
        assert!(moves(channel(channels::ARCHIVE_CHANNEL)));
        assert!(!moves(channel(channels::PANEL_THREADS)));
        assert!(!moves(HostEvent::TurnFinished("lead".into())));
    }

    /// "Show the run" on a thread here: a coordinator's section, else why not.
    #[test]
    fn show_the_run_says_why_a_conversation_has_none() {
        let role = |role: &str| store::Record { role: role.into(), ..Default::default() };
        assert_eq!(local_section(Some(&role("coordinator"))).unwrap(), "hal.orchestrator/run");
        for record in [None, Some(role("builder"))] {
            let why = local_section(record.as_ref()).unwrap_err();
            assert_eq!(why, "This conversation wasn't started with Orchestrate.");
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
