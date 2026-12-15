//! Pi (the `pi` coding agent) as an agent provider (`hal.pi`): each thread's
//! agent is a `pi --mode rpc` process holding one Pi session, spoken to in
//! JSON lines (see `session`).
//!
//! - **Off until the user turns it on** in Settings › Providers › Pi. While
//!   off, Pi isn't run and the picker leaves its models out.
//! - **Back ends and models:** Pi routes to many back ends. `probe` finds
//!   `pi`, which back ends are signed in and the models they offer. The user
//!   ticks the models the picker lists (kept in `host::kv`), grouped by back
//!   end. Sign-in runs `pi auth login <back end>` in Terminal; accounts stay
//!   in Pi. Overlap with other providers' models is wanted: Pi's harness on
//!   the same model gives different results.
//! - **Full access only:** Pi has no permission prompts, so it declares only
//!   Full access ([`ProviderInfo::modes`]) and refuses any other mode.
//! - **The `hal` tool:** `extension/hal.ts`, loaded with `-e`, registers the
//!   thread's `hal` MCP server from `HAL_PI_MCP`; the user's `mcp.json`
//!   isn't touched.
//! - **Sessions** resume in their own folder with `--session <file>`, and
//!   only if Pi opens the same session id. Pi resumes a session in the folder
//!   it began in, so a thread that moved to another folder forks its session
//!   there (`--fork`, a copy with a new id; the original stays).
//!
//! What we know about each session is in session storage, with the offset
//! of its next unread line, so a fresh instance (after a crash, a reload or
//! a restart in place) carries on.

mod import;
mod probe;
mod session;
mod settings;

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    PermissionMode,
    agent::{self, Command, Event, ProviderInfo, Request, StartRequest},
    json::{Persist, Value},
    process::{self, Lines, Output, Spawn},
    *,
};
use probe::PiModel;
use session::{Out, Sess, object};

const ID: &str = "hal.pi";
const NAME: &str = "Pi";
/// Our icon, registered in `init`.
const ICON: &str = "hal.pi/pi";
const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7.5c1.2-1.6 2.6-2 4.2-2H20"/><path d="M9.5 5.5c0 5.2-.8 9.8-3 13"/><path d="M15 5.5c-.4 4.4-.3 8.6.6 11.2.5 1.4 1.6 2 2.9 1.4"/></svg>"#;
/// Settings › Providers › Pi.
const SETTINGS: &str = "settings";
/// `host::kv`: `on` once the user turned Pi on.
const ENABLED_KEY: &str = "enabled";
/// `host::kv`: the ticked model values, a JSON list.
const TICKED_KEY: &str = "ticked";
/// `host::kv`: every Pi session id our threads used, a JSON list: the
/// import list leaves them out (the host hides only a thread's current one).
const USED_KEY: &str = "used-sessions";
const TOGGLE: &str = "toggle";
/// Processes outside threads.
const DETECT: &str = "detect";
const MODELS: &str = "models";
const AUTH: &str = "auth";
/// Imports: listing Pi's sessions, and reading one (`import-load:<n>`).
const IMPORT_LIST: &str = "import-list";
const IMPORT_LOAD: &str = "import-load:";
/// Timers: a start that hasn't answered; a stopped process to kill.
const START_TIMER: &str = "start:";
const KILL_TIMER: &str = "kill:";
const START_TIMEOUT_MS: u32 = 30_000;
const KILL_AFTER_MS: u32 = 5_000;
const TERMINAL: &str = "hal.terminal";
pub(crate) const INSTALL: &str = "npm install -g @earendil-works/pi-coding-agent";
/// The extension every Pi process loads, written next to the app's data.
const EXTENSION: &str = include_str!("../extension/hal.ts");

/// Writes the extension to `$1` (once per start: the same text, renamed into
/// place), checks a resumed or forked session's file is there, and runs `pi`
/// with the rest. A file that's missing would make Pi start a new session silently.
const LAUNCH: &str = r#"
d=$1; shift
(umask 077 && mkdir -p "$d") &&
  printf '%s' "$HAL_PI_EXTENSION" > "$d/.hal.ts.$$" &&
  mv -f "$d/.hal.ts.$$" "$d/hal.ts" || { echo "Couldn't write Pi's hal extension to $d." >&2; exit 1; }
unset HAL_PI_EXTENSION
if [ -n "${HAL_PI_SESSION:-}" ]; then
  [ -s "$HAL_PI_SESSION" ] || { echo "Pi's session file $HAL_PI_SESSION is missing or empty, so this conversation can't resume. Start a new thread to go on." >&2; exit 3; }
  set -- "$@" --session "$HAL_PI_SESSION"
  unset HAL_PI_SESSION
fi
if [ -n "${HAL_PI_FORK:-}" ]; then
  [ -s "$HAL_PI_FORK" ] && [ -r "$HAL_PI_FORK" ] || { echo "Pi's session file $HAL_PI_FORK is missing, empty or unreadable, so this conversation can't be forked or moved to another folder." >&2; exit 3; }
  set -- "$@" --fork "$HAL_PI_FORK"
  unset HAL_PI_FORK
fi
command -v pi >/dev/null 2>&1 || { echo "pi isn't on PATH. Install it with: npm install -g @earendil-works/pi-coding-agent" >&2; exit 127; }
exec pi --mode rpc -e "$d/hal.ts" "$@"
"#;

/// Where Pi stands, as Settings shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Status {
    /// Turned off: Pi isn't run.
    #[default]
    Off,
    /// Looking for `pi` and its models.
    Looking,
    /// `pi` isn't there (why).
    Missing(String),
    /// `pi` is there but couldn't list its models (why: an extension that
    /// failed to load, say).
    Broken(String),
    /// `pi` answered.
    Ready,
}

#[derive(Default)]
pub(crate) struct Pi {
    pub(crate) enabled: bool,
    /// Why turning off was refused.
    pub(crate) refused: Option<String>,
    pub(crate) status: Status,
    /// `pi --version`, once known.
    pub(crate) version: Option<String>,
    /// Whether `pi` is there, once known (for onboarding, even while off).
    installed: Option<bool>,
    /// Every model Pi offers now, ticked or not.
    pub(crate) catalog: Vec<PiModel>,
    /// Back end → signed in, from `pi auth check`.
    pub(crate) auth: BTreeMap<String, bool>,
    /// The model values the picker lists, kept while a back end is away.
    pub(crate) ticked: BTreeSet<String>,
    sessions: BTreeMap<String, Sess>,
    lines: BTreeMap<String, Lines>,
    probe: Option<Lines>,
    detect: Option<Output>,
    auth_out: Option<Output>,
    /// What the import list has printed so far, while it runs.
    import_list: Option<(Output, String)>,
    /// Sessions being read for import, by process: the offer (its file),
    /// and what was read so far.
    import_loads: BTreeMap<String, (String, Output, String)>,
    import_next: u64,
    /// Every Pi session our threads used (see [`USED_KEY`]).
    used: BTreeSet<String>,
    pub(crate) ui: settings::Ui,
}

fn emit(session: &str, events: &[Event]) {
    if !events.is_empty()
        && let Err(err) = agent::emit(session, events)
    {
        host::log(&format!("[pi] events for {session}: {err}"));
    }
}

/// Where the extension is written.
fn extension_dir() -> String {
    format!("{}/pi", host::app_info().data_dir.trim_end_matches('/'))
}

/// `pi --mode rpc` through [`LAUNCH`], with `args` after; the extension
/// goes to `dir`.
fn launch(dir: &str, args: &[String]) -> Spawn {
    let mut cmd: Vec<String> = ["/bin/sh", "-c", LAUNCH, "pi", dir].map(str::to_owned).into();
    cmd.extend_from_slice(args);
    Spawn::new(cmd).env("HAL_PI_EXTENSION", EXTENSION)
}

/// The thread's agent: its folder, environment, system prompt, `hal` MCP
/// server and (resumed, or forked into a new one) session file. `moved`:
/// the session forks into the thread's new folder (see [`moved`]).
fn command(dir: &str, config: &StartRequest, session_file: Option<&str>, moved: bool) -> Spawn {
    let mut args = Vec::new();
    if let Some(prompt) = config.append_system_prompt.as_deref().filter(|p| !p.is_empty()) {
        args.extend(["--append-system-prompt".to_owned(), prompt.to_owned()]);
    }
    let mut spawn =
        config.env.iter().fold(launch(dir, &args).cwd(&config.cwd), |s, (k, v)| s.env(k, v));
    let mcp = &config.hal.mcp;
    if !mcp.command.is_empty() {
        let json = object([
            ("name", Value::String(mcp.name.clone())),
            ("command", Value::String(mcp.command.clone())),
            ("args", mcp.args.to_json()),
            ("env", mcp.env.to_json()),
        ]);
        spawn = spawn.env("HAL_PI_MCP", &json.to_string());
    }
    if let Some(file) = session_file {
        // A fork from a point opens the original; `/hal-fork` forks it.
        // A moved one is copied into the new folder first (and `/hal-fork`
        // forks the copy, for a fork from a point).
        let fork = moved || (config.fork_session && config.resume_at.is_none());
        let key = if fork { "HAL_PI_FORK" } else { "HAL_PI_SESSION" };
        spawn = spawn.env(key, file);
    }
    spawn
}

/// What every model Pi offers costs, ticked or not, keyed as turns record
/// it (`<back end>/<id>`). One without prices has none (no cost shown).
fn prices(catalog: &[PiModel]) -> Vec<agent::ModelPrice> {
    catalog.iter().filter_map(|m| Some(agent::ModelPrice::new(&m.value(), &[], m.rate?))).collect()
}

/// A turn's cost per model is Pi's figure only for a model Pi has prices
/// for: Pi says $0 for one it doesn't, which would read as free.
/// An empty catalog (before the first probe after a restart) keeps Pi's.
fn unprice(catalog: &[PiModel], events: &mut [Event]) {
    if catalog.is_empty() {
        return;
    }
    for event in events {
        if let Event::TurnUsage { models } = event {
            for usage in models {
                let priced = catalog.iter().any(|m| m.rate.is_some() && m.value() == usage.model);
                if !priced {
                    usage.cost_usd = None;
                }
            }
        }
    }
}

/// The session file a resumed thread's state names.
fn session_file(config: &StartRequest) -> Option<String> {
    config.session_state.as_ref()?.get("session_file")?.as_str().map(str::to_owned)
}

/// Whether a resumed thread moved away from the folder its session `file`
/// works in: its state's `cwd`, or (a state from before it said) Pi's
/// folder for the file. Pi resumes a session in its own folder, so a moved
/// one is forked into the new folder instead.
fn moved(config: &StartRequest, file: &str) -> bool {
    // A whole fork (`--fork`) starts in the thread's folder already.
    if config.resume.is_none() || (config.fork_session && config.resume_at.is_none()) {
        return false;
    }
    let cwd = config.session_state.as_ref().and_then(|s| s.get("cwd")).and_then(Value::as_str);
    if let Some(cwd) = cwd {
        return cwd != config.cwd;
    }
    let group = config.cwd.trim_start_matches('/').replace(['/', '\\', ':'], "-");
    file.rsplit('/')
        .nth(1)
        .filter(|dir| dir.len() > 4 && dir.starts_with("--") && dir.ends_with("--"))
        .is_some_and(|dir| dir != format!("--{group}--"))
}

impl Pi {
    // ---- What we offer ---------------------------------------------------------------

    /// The ticked models Pi offers now, by back end.
    pub(crate) fn published(&self) -> Vec<agent::Model> {
        let mut models: Vec<&PiModel> =
            self.catalog.iter().filter(|m| self.ticked.contains(&m.value())).collect();
        models.sort_by(|a, b| (&a.backend, &a.name).cmp(&(&b.backend, &b.name)));
        models.into_iter().map(PiModel::to_model).collect()
    }

    fn report(&mut self, status: Status) {
        self.status = status;
        if matches!(self.status, Status::Ready | Status::Broken(_)) {
            self.installed = Some(true);
        } else if matches!(self.status, Status::Missing(_)) {
            self.installed = Some(false);
        }
        let models = if self.enabled && self.status == Status::Ready {
            self.published()
        } else {
            Vec::new()
        };
        let note = match &self.status {
            Status::Off => format!("Off: {}.", agent::turn_on_hint(NAME, ID)),
            Status::Looking => "Looking for Pi…".into(),
            Status::Missing(why) | Status::Broken(why) => why.clone(),
            Status::Ready if models.is_empty() => {
                "No Pi models are ticked: tick some in Settings › Providers › Pi.".into()
            }
            Status::Ready => String::new(),
        };
        let backends = probe::backends(&self.catalog, &self.ticked);
        let info = ProviderInfo {
            name: NAME.into(),
            available: self.status == Status::Ready && !models.is_empty(),
            note,
            models,
            loading: self.status == Status::Looking,
            echoes: true,
            off: !self.enabled,
            installed: self.installed,
            blurb: "A small coding agent that runs on many model back ends.".into(),
            install_url: Some(
                "https://www.npmjs.com/package/@earendil-works/pi-coding-agent".into(),
            ),
            resume_hint: Some("Resumes with pi --session".into()),
            icon: Some(ICON.into()),
            sign_in: backends.iter().map(|b| probe::sign_in(b)).collect(),
            prices: prices(&self.catalog),
            modes: vec![PermissionMode::FullAccess],
            picks_models: true,
            ..ProviderInfo::default()
        };
        if let Err(err) = agent::provide(&info) {
            host::log(&format!("[pi] {err}"));
        }
    }

    /// Say what we offer again (the ticks changed).
    pub(crate) fn republish(&mut self) {
        let status = self.status.clone();
        self.report(status);
    }

    pub(crate) fn set_ticked(&mut self, ticked: BTreeSet<String>) {
        self.ticked = ticked;
        let list: Vec<String> = self.ticked.iter().cloned().collect();
        host::kv_set(TICKED_KEY, Some(&list.to_json().to_string()));
        self.republish();
    }

    pub(crate) fn set_enabled(&mut self, on: bool) -> Result<(), String> {
        self.refused = None;
        if on == self.enabled {
            return Ok(());
        }
        if !on && !agent::others_on(ID) {
            self.refused = Some(agent::LAST_ONE.to_owned());
            return Err(agent::LAST_ONE.to_owned());
        }
        self.enabled = on;
        host::kv_set(ENABLED_KEY, on.then_some("on"));
        if on {
            self.look();
        } else {
            self.stop_probes();
            self.report(Status::Off);
        }
        Ok(())
    }

    // ---- Finding Pi ------------------------------------------------------------------

    fn stop_probes(&mut self) {
        for id in [DETECT, MODELS, AUTH] {
            process::kill(id);
            process::forget(id);
        }
        self.probe = None;
        self.detect = None;
        self.auth_out = None;
    }

    /// Look for `pi`, then (when on) its models and back ends.
    pub(crate) fn look(&mut self) {
        self.stop_probes();
        self.spawn_detect();
        // Off (onboarding's detect): only whether pi is there matters.
        if self.enabled {
            self.report(Status::Looking);
            self.check_auth();
        }
    }

    /// Look again without showing it (Settings opened again: a sign-in in
    /// Terminal may have changed what's there).
    pub(crate) fn refresh(&mut self) {
        if self.probe.is_none() && self.detect.is_none() {
            self.spawn_detect();
        }
    }

    fn spawn_detect(&mut self) {
        match Spawn::new(["pi", "--version"]).cwd(&process::temp_dir()).start(DETECT) {
            Ok(()) => self.detect = Some(Output::new(DETECT)),
            Err(err) => self.detected(None, &err),
        }
    }

    fn detected(&mut self, code: Option<i32>, output: &str) {
        process::forget(DETECT);
        self.detect = None;
        self.version = (code == Some(0)).then(|| probe::version(output)).flatten();
        if self.version.is_none() {
            let why = if code == Some(127) || output.contains("not found") || output.is_empty() {
                "Couldn't find pi on PATH.".to_owned()
            } else {
                format!("pi --version failed: {}", output.trim())
            };
            self.installed = Some(false);
            return self.report(if self.enabled { Status::Missing(why) } else { Status::Off });
        }
        self.installed = Some(true);
        if !self.enabled {
            return self.report(Status::Off);
        }
        let start = launch(&extension_dir(), &["--no-session".to_owned()])
            .cwd(&process::temp_dir())
            .start(MODELS);
        match start {
            Ok(()) => {
                self.probe = Some(Lines::from_offset(MODELS, 0));
                let ask = object([
                    ("id", Value::String("models".into())),
                    ("type", Value::String("get_available_models".into())),
                ]);
                if let Err(err) = process::write(MODELS, &format!("{ask}\n")) {
                    host::log(&format!("[pi] models: {err}"));
                }
            }
            Err(err) => self.report(Status::Broken(format!("Couldn't run pi: {err}"))),
        }
    }

    /// Ask every back end whether it's signed in.
    fn check_auth(&mut self) {
        let mut cmd: Vec<String> =
            ["/bin/sh", "-c", probe::AUTH_SCRIPT, "sh"].map(str::to_owned).into();
        cmd.extend(probe::backends(&self.catalog, &self.ticked));
        process::kill(AUTH);
        process::forget(AUTH);
        match Spawn::new(cmd).cwd(&process::temp_dir()).start(AUTH) {
            Ok(()) => self.auth_out = Some(Output::new(AUTH)),
            Err(err) => host::log(&format!("[pi] auth check: {err}")),
        }
    }

    fn probe_output(&mut self) {
        let Some(probe) = &mut self.probe else { return };
        let lines = probe.read();
        if lines.iter().any(|l| l.contains("\"get_available_models\"")) {
            // The answer came: nothing more to ask.
            process::close_stdin(MODELS);
        }
        let found = probe::models(&lines);
        if let Ok(models) = found {
            self.probe = None;
            self.catalog = models;
            self.open_first_group();
            // Settings shows sign-in state: a back end new to it gets checked.
            let backends = probe::backends(&self.catalog, &self.ticked);
            if self.ui.view.is_some() && backends.iter().any(|b| !self.auth.contains_key(b)) {
                self.check_auth();
            }
            self.report(Status::Ready);
        } else if let Err(other) = found {
            self.ui.probe_errors.extend(other);
        }
    }

    fn probe_exited(&mut self) {
        self.probe_output();
        process::forget(MODELS);
        if self.probe.take().is_some() && self.status != Status::Ready {
            let said = std::mem::take(&mut self.ui.probe_errors);
            let tail: Vec<&str> = said.iter().rev().take(3).rev().map(String::as_str).collect();
            let why = if tail.is_empty() {
                "Pi exited without listing its models.".to_owned()
            } else {
                tail.join(" ")
            };
            self.report(Status::Broken(why));
        }
        self.ui.probe_errors.clear();
    }

    fn auth_exited(&mut self) {
        if let Some(out) = &mut self.auth_out {
            let text = out.read_string();
            self.auth.extend(probe::auth(&text));
        }
        self.auth_out = None;
        process::forget(AUTH);
    }

    /// Sign in to `backend` in a terminal.
    pub(crate) fn sign_in(backend: &str) {
        if host::refuse_hal_input("open a Pi sign-in terminal") {
            return;
        }
        let mut args = vec![format!("Pi sign-in: {backend}")];
        args.extend(probe::sign_in(backend));
        host::close_modal();
        host::call_plugin(TERMINAL, "run", &args);
    }

    // ---- Importing -------------------------------------------------------------------

    fn import_request(&mut self, request: hal_sdk::import::Request) -> Result<(), String> {
        use hal_sdk::import::{self as importer, Request as Import};
        match request {
            Import::List if !self.enabled => importer::offer(&[], true),
            Import::List if self.import_list.is_some() => Ok(()),
            Import::List => {
                let dir = format!("{}/.pi/agent/sessions", host::home_dir().trim_end_matches('/'));
                let cmd = ["/bin/sh", "-c", import::LIST_SCRIPT, "sh", dir.as_str()];
                process::forget(IMPORT_LIST);
                Spawn::new(cmd).cwd(&process::temp_dir()).start(IMPORT_LIST)?;
                self.import_list = Some((Output::new(IMPORT_LIST), String::new()));
                Ok(())
            }
            Import::Load { .. } if !self.enabled => Err(format!("{NAME} is off.")),
            Import::Load { id } => {
                self.import_next += 1;
                let proc = format!("{IMPORT_LOAD}{}", self.import_next);
                Spawn::new(["/bin/cat", id.as_str()]).cwd(&process::temp_dir()).start(&proc)?;
                self.import_loads.insert(proc.clone(), (id, Output::new(&proc), String::new()));
                Ok(())
            }
        }
    }

    /// Note sessions our threads use, for the import list to leave out.
    fn use_sessions(&mut self, ids: impl IntoIterator<Item = Option<String>>) {
        let before = self.used.len();
        self.used.extend(ids.into_iter().flatten());
        if self.used.len() != before {
            let list: Vec<String> = self.used.iter().cloned().collect();
            host::kv_set(USED_KEY, Some(&list.to_json().to_string()));
        }
    }

    /// An import process printed more, or ended (`exited`, with `code`).
    fn import_output(&mut self, proc: &str, exited: bool, code: Option<i32>) {
        use hal_sdk::import as importer;
        if proc == IMPORT_LIST {
            let Some((out, text)) = &mut self.import_list else {
                // From before a reload: nobody waits for it.
                if exited {
                    process::forget(proc);
                }
                return;
            };
            text.push_str(&out.read_string());
            let missed = out.missed > 0;
            if exited && let Some((_, text)) = self.import_list.take() {
                process::forget(IMPORT_LIST);
                // Part of the list was lost: offer none rather than some.
                let offers = if missed {
                    host::log("[pi] the import list was too long to read whole");
                    Vec::new()
                } else {
                    import::offers(&text, &self.used)
                };
                if let Err(err) = importer::offer(&offers, true) {
                    host::log(&format!("[pi] import offers: {err}"));
                }
            }
            return;
        }
        let Some((_, out, text)) = self.import_loads.get_mut(proc) else {
            if exited {
                process::forget(proc);
            }
            return;
        };
        text.push_str(&out.read_string());
        let missed = out.missed > 0;
        if !exited {
            return;
        }
        let Some((file, _, text)) = self.import_loads.remove(proc) else { return };
        process::forget(proc);
        let conversation = if missed {
            Err(format!("{file} is too big to import."))
        } else if code != Some(0) {
            Err(format!("Couldn't read {file}: {}", text.trim()))
        } else {
            import::conversation(&file, &text)
        };
        if let Err(err) = importer::deliver(&file, conversation.as_ref().map_err(Clone::clone)) {
            host::log(&format!("[pi] import of {file}: {err}"));
        }
    }

    // ---- Threads ---------------------------------------------------------------------

    fn save(&self) {
        session::save_all(&self.sessions);
    }

    fn start(&mut self, id: &str, config: &StartRequest) -> Result<(), String> {
        if config.permission_mode != PermissionMode::FullAccess {
            return Err(session::FULL_ACCESS_ONLY.into());
        }
        let file = session_file(config);
        if config.resume.is_some() && file.is_none() {
            return Err("This conversation's Pi session file isn't known, so it can't resume \
                        or fork. Start a new thread to go on."
                .into());
        }
        let model = config.model.as_deref().filter(|m| *m != "default");
        if let Some(model) = model
            && session::split_model(model).is_none()
        {
            return Err(format!(
                "{model} isn't a Pi model (it needs a back end, as in openai/gpt-5)."
            ));
        }
        // A process this id ran before and that hasn't gone yet (stopped a
        // moment ago): end it, so the id is free.
        if process::info(id).is_some() {
            process::kill(id);
            process::forget(id);
        }
        let moved = file.as_deref().is_some_and(|f| moved(config, f));
        command(&extension_dir(), config, file.as_deref(), moved).start(id)?;
        self.lines.remove(id);
        session::clear_offset(id);
        let mut sess = Sess::new(config);
        if moved {
            // A copy in the new folder, under a new id Pi chooses.
            sess.resume = None;
        }
        let out = sess.open();
        self.sessions.insert(id.to_owned(), sess);
        if let Err(err) = Self::apply(id, &out) {
            self.stop(id);
            return Err(err);
        }
        if let Some(pid) = host::process_pid(id).and_then(|p| i32::try_from(p).ok()) {
            emit(id, &[Event::ProcessStarted { pid }]);
        }
        self.arm(id);
        self.save();
        Ok(())
    }

    /// Time a start or a switch: one that doesn't answer fails visibly. An
    /// earlier timer, still to fire, is ignored.
    fn arm(&mut self, id: &str) {
        let token = timer_token(&format!("{START_TIMER}{id}"));
        if let Some(sess) = self.sessions.get_mut(id) {
            sess.start_timer.clone_from(&token);
        }
        host::set_timer(START_TIMEOUT_MS, &token);
    }

    /// Emit a step's events and write its records, in order.
    fn apply(id: &str, out: &Out) -> Result<(), String> {
        emit(id, &out.events);
        for record in &out.writes {
            process::write(id, &format!("{record}\n"))?;
        }
        Ok(())
    }

    fn command(&mut self, id: &str, command: Command) -> Result<(), String> {
        let sess = self.sessions.get_mut(id).ok_or("There's no such session.")?;
        let switch = matches!(command, Command::SetModel { .. } | Command::SetEffort { .. });
        let out = match command {
            Command::Send { content } => {
                let out = sess.send(content);
                if let Err(err) = Self::apply(id, &out) {
                    // Pi never read it: the app keeps it.
                    if let Some(sess) = self.sessions.get_mut(id) {
                        sess.unsend();
                    }
                    self.save();
                    return Err(err);
                }
                self.save();
                return Ok(());
            }
            Command::Interrupt => sess.interrupt(),
            Command::SetModel { model } => sess.set_model(&model),
            Command::SetEffort { effort } => sess.set_effort(effort),
            Command::SetMode { mode } => {
                sess.mode = Some(mode);
                let mut out = Out::default();
                if mode != PermissionMode::FullAccess {
                    out.events.push(Event::CommandFailed {
                        command: "set_mode".into(),
                        error: session::FULL_ACCESS_ONLY.into(),
                    });
                }
                out
            }
            Command::ContextUsage => sess.context(),
            Command::StopTask { .. } => return Err("Pi doesn't run background tasks.".into()),
            Command::Allow { .. } | Command::Deny { .. } => {
                return Err("Pi doesn't ask before using tools.".into());
            }
        };
        if switch && !out.writes.is_empty() {
            self.arm(id);
        }
        let result = Self::apply(id, &out);
        self.save();
        result
    }

    /// The thread is done with it: close its input, and kill it if it lingers.
    fn stop(&mut self, id: &str) {
        process::close_stdin(id);
        host::set_timer(KILL_AFTER_MS, &format!("{KILL_TIMER}{id}"));
        self.sessions.remove(id);
        self.lines.remove(id);
        session::clear_offset(id);
        self.save();
    }

    fn read(&mut self, id: &str) {
        let Some(sess) = self.sessions.get(id) else { return };
        let offset = sess.offset;
        let lines =
            self.lines.entry(id.to_owned()).or_insert_with(|| Lines::from_offset(id, offset));
        let read = lines.read();
        if read.is_empty() {
            return;
        }
        let start = lines.start();
        let Some(sess) = self.sessions.get_mut(id) else { return };
        let mut out = Out::default();
        // Streamed text alone doesn't need the whole state saved.
        let mut dirty = false;
        for line in read.iter().filter(|l| !l.trim().is_empty()) {
            dirty |= !line.contains("\"type\":\"message_update\"");
            let step = sess.line(line);
            out.events.extend(step.events);
            out.writes.extend(step.writes);
            out.kill |= step.kill;
        }
        sess.offset = start;
        session::save_offset(id, start);
        let seen = sess.ours();
        self.use_sessions(seen);
        let Some(sess) = self.sessions.get_mut(id) else { return };
        unprice(&self.catalog, &mut out.events);
        if let Err(err) = Self::apply(id, &out) {
            // A message that waited for the start never reached Pi.
            let events = sess.fail(&format!("Couldn't write to Pi: {err}"));
            emit(id, &events);
            dirty = true;
        }
        if out.kill {
            process::kill(id);
        }
        if dirty {
            self.save();
        }
    }

    fn start_timed_out(&mut self, id: &str, token: &str) {
        let Some(sess) = self.sessions.get_mut(id) else { return };
        let out = sess.start_timed_out(token);
        if out.events.is_empty() {
            return;
        }
        emit(id, &out.events);
        if out.kill {
            process::kill(id);
        }
        self.save();
    }
}

impl Plugin for Pi {
    fn manifest(&self) -> Manifest {
        manifest(ID, NAME)
            .description("Runs threads on Pi, a coding agent for many model back ends")
            .capability("agent-provider")
            .capability("process")
            .capability(hal_sdk::import::CAPABILITY)
            .settings(SETTINGS, NAME, ICON)
            .setting("enabled", "Use Pi", "pi coding agent provider enable disable turn on off")
            .setting(
                "backends",
                "Back ends",
                "pi back ends sign in login logout account openrouter anthropic openai copilot",
            )
            .setting(
                "models",
                "Models in the picker",
                "pi models tick hide show list picker filter",
            )
            .command(TOGGLE, "Pi: Turn on or off", None)
            .build()
    }

    fn init(&mut self, previous: Option<String>) {
        interests::subscribe(&[interests::Interest::all(interests::Topic::Plugins)]);
        if let Err(err) = register_icon("pi", ICON_SVG) {
            host::log(&format!("[pi] icon: {err}"));
        }
        host::extend(&[settings_subsection(SETTINGS_PROVIDERS, SETTINGS, NAME, ICON, 4)]);
        self.sessions = previous
            .as_deref()
            .and_then(Value::parse)
            .and_then(|v| BTreeMap::<String, Sess>::from_json(&v))
            .unwrap_or_else(session::load_all);
        self.ticked = host::kv_get(TICKED_KEY)
            .and_then(|t| Value::parse(&t))
            .and_then(|v| Vec::<String>::from_json(&v))
            .map(|v| v.into_iter().collect())
            .unwrap_or_default();
        self.enabled = host::kv_get(ENABLED_KEY).is_some_and(|v| v == "on");
        self.used = host::kv_get(USED_KEY)
            .and_then(|t| Value::parse(&t))
            .and_then(|v| Vec::<String>::from_json(&v))
            .map(|v| v.into_iter().collect())
            .unwrap_or_default();
        if self.enabled {
            // Sign-in state waits for Settings.
            self.stop_probes();
            self.report(Status::Looking);
            self.spawn_detect();
        } else {
            self.stop_probes();
            self.report(Status::Off);
        }
        // What happened while no instance was running (a crash, a reload).
        for info in process::list() {
            if [DETECT, MODELS, AUTH].contains(&info.id.as_str()) {
                continue;
            }
            if !self.sessions.contains_key(&info.id) {
                if !info.running {
                    process::forget(&info.id);
                }
                continue;
            }
            self.read(&info.id);
            if !info.running {
                emit(&info.id, &[Event::Exited { code: info.exit_code }]);
            }
        }
        self.save();
    }

    fn save_state(&self) -> Option<String> {
        Some(self.sessions.to_json().to_string())
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            SETTINGS => self.settings(view),
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Timer(token) => {
                if token == settings::REOPENED {
                    self.refresh();
                    self.check_auth();
                } else if let Some((id, _)) =
                    token.strip_prefix(START_TIMER).and_then(|t| t.rsplit_once(':'))
                {
                    self.start_timed_out(id, &token);
                } else if let Some(id) = token.strip_prefix(KILL_TIMER)
                    && !self.sessions.contains_key(id)
                {
                    process::kill(id);
                }
            }
            UiEvent::Command(c) if c == TOGGLE => drop(self.set_enabled(!self.enabled)),
            other => self.settings_event(other),
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessOutput((id, _)) if id == DETECT => {}
            HostEvent::ProcessExited((id, code)) if id == DETECT => {
                let text = self.detect.as_mut().map(Output::read_string).unwrap_or_default();
                self.detected(code, &text);
            }
            HostEvent::ProcessOutput((id, _)) if id == MODELS => self.probe_output(),
            HostEvent::ProcessExited((id, _)) if id == MODELS => self.probe_exited(),
            HostEvent::ProcessOutput((id, _)) if id == AUTH => {}
            HostEvent::ProcessExited((id, _)) if id == AUTH => self.auth_exited(),
            HostEvent::ProcessOutput((id, _)) if id.starts_with("import-") => {
                self.import_output(&id, false, None);
            }
            HostEvent::ProcessExited((id, code)) if id.starts_with("import-") => {
                self.import_output(&id, true, code);
            }
            HostEvent::ProcessOutput((id, _)) if self.sessions.contains_key(&id) => self.read(&id),
            HostEvent::ProcessExited((id, code)) if self.sessions.contains_key(&id) => {
                // Its last records first, then the exit.
                self.read(&id);
                if let Some(sess) = self.sessions.get_mut(&id) {
                    sess.exited();
                }
                emit(&id, &[Event::Exited { code }]);
                self.save();
            }
            // A session we stopped: let its output go.
            HostEvent::ProcessExited((id, _)) => process::forget(&id),
            _ => {}
        }
    }

    fn call(
        &mut self,
        method: &str,
        args: Vec<String>,
        _caller: &Caller,
    ) -> Result<String, String> {
        if let Some(request) = hal_sdk::import::Request::parse(method, &args) {
            self.import_request(request?)?;
            return Ok(String::new());
        }
        match Request::parse(method, &args) {
            Some(Ok(Request::Start { session, config })) => self.start(&session, &config)?,
            Some(Ok(Request::Command { session, command })) => self.command(&session, command)?,
            Some(Ok(Request::Stop { session })) => self.stop(&session),
            Some(Err(err)) => return Err(err),
            None if method == agent::DETECT => self.look(),
            None if method == agent::SET_ENABLED => match args.first().map(String::as_str) {
                Some("on") => self.set_enabled(true)?,
                Some("off") => self.set_enabled(false)?,
                _ => return Err("Say `on` or `off`.".into()),
            },
            None if method == "refresh" => {
                if !self.enabled {
                    return Err(format!("{NAME} is off: {}.", agent::turn_on_hint(NAME, ID)));
                }
                self.look();
            }
            None => return Err(format!("There's no method `{method}`.")),
        }
        Ok(String::new())
    }
}

export_plugin!(Pi);

#[cfg(test)]
mod tests {
    use std::process::Command as Run;

    use super::*;

    fn env<'a>(spawn: &'a Spawn, key: &str) -> Option<&'a str> {
        spawn.options().env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    fn at_moved() -> StartRequest {
        StartRequest {
            fork_session: true,
            resume: Some("s-1".into()),
            resume_at: Some("e-1".into()),
            ..StartRequest::default()
        }
    }

    #[test]
    fn a_thread_gets_its_folder_prompt_mcp_server_and_session_file() {
        let mut config = StartRequest {
            cwd: "/work/example-app".into(),
            append_system_prompt: Some("Be brief.".into()),
            ..Default::default()
        };
        config.env.insert("HAL_THREAD".into(), "t1".into());
        config.hal.mcp = agent::McpServer {
            name: "hal".into(),
            command: "/Applications/Example.app/Contents/MacOS/hal".into(),
            args: vec!["mcp".into()],
            env: BTreeMap::new(),
        };
        let spawn = command("/data/pi", &config, Some("/sessions/s-1.jsonl"), false);
        let options = spawn.options();
        assert_eq!(options.cwd, "/work/example-app");
        assert_eq!(&options.command[..5], ["/bin/sh", "-c", LAUNCH, "pi", "/data/pi"]);
        assert_eq!(&options.command[5..], ["--append-system-prompt", "Be brief."]);
        assert_eq!(env(&spawn, "HAL_THREAD"), Some("t1"));
        assert_eq!(env(&spawn, "HAL_PI_SESSION"), Some("/sessions/s-1.jsonl"));
        assert_eq!(env(&spawn, "HAL_PI_EXTENSION"), Some(EXTENSION));
        assert_eq!(
            env(&spawn, "HAL_PI_MCP"),
            Some(
                r#"{"args":["mcp"],"command":"/Applications/Example.app/Contents/MacOS/hal","env":{},"name":"hal"}"#
            )
        );
        // A fork names the file to fork, not to resume.
        let fork = StartRequest { fork_session: true, ..config.clone() };
        let spawn = command("/data/pi", &fork, Some("/sessions/s-1.jsonl"), false);
        assert_eq!(env(&spawn, "HAL_PI_FORK"), Some("/sessions/s-1.jsonl"));
        assert_eq!(env(&spawn, "HAL_PI_SESSION"), None);
        // A fork from a point opens the original: `/hal-fork` forks it.
        let at = StartRequest { resume_at: Some("e-1".into()), ..fork };
        let spawn = command("/data/pi", &at, Some("/sessions/s-1.jsonl"), false);
        assert_eq!(env(&spawn, "HAL_PI_SESSION"), Some("/sessions/s-1.jsonl"));
        assert_eq!(env(&spawn, "HAL_PI_FORK"), None);
        // A move forks the session into the new folder.
        let spawn = command("/data/pi", &config, Some("/sessions/s-1.jsonl"), true);
        assert_eq!(env(&spawn, "HAL_PI_FORK"), Some("/sessions/s-1.jsonl"));
        assert_eq!(env(&spawn, "HAL_PI_SESSION"), None);
        // A fork from a point that moved: the copy in the new folder is forked.
        let spawn = command("/data/pi", &at_moved(), Some("/sessions/s-1.jsonl"), true);
        assert_eq!(env(&spawn, "HAL_PI_FORK"), Some("/sessions/s-1.jsonl"));
        // No server, no file: neither is set.
        let plain = command("/data/pi", &StartRequest::default(), None, false);
        assert_eq!((env(&plain, "HAL_PI_MCP"), env(&plain, "HAL_PI_SESSION")), (None, None));
    }

    /// Runs [`LAUNCH`] with a fake `pi` (or none) on PATH.
    fn run_launch(
        name: &str,
        fake_pi: bool,
        session: Option<&str>,
    ) -> (Option<i32>, String, std::path::PathBuf) {
        run_launch_with(name, fake_pi, session.map(|f| ("HAL_PI_SESSION", f)))
    }

    fn run_launch_with(
        name: &str,
        fake_pi: bool,
        session: Option<(&str, &str)>,
    ) -> (Option<i32>, String, std::path::PathBuf) {
        let root =
            std::env::temp_dir().join(format!("hal-pi-launch-{name}-{}", std::process::id()));
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        if fake_pi {
            let pi = bin.join("pi");
            std::fs::write(
                &pi,
                "#!/bin/sh
echo \"pi $*\"
",
            )
            .unwrap();
            Run::new("chmod").arg("+x").arg(&pi).status().unwrap();
        }
        let dir = root.join("ext");
        let mut run = Run::new("/bin/sh");
        run.args(["-c", LAUNCH, "pi", dir.to_str().unwrap(), "--no-session"])
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HAL_PI_EXTENSION", "// ext");
        if let Some((key, file)) = session {
            run.env(key, file);
        }
        let out = run.output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code(), text, root)
    }

    #[test]
    fn the_launcher_writes_the_extension_and_runs_pi() {
        let (code, out, root) = run_launch("ok", true, None);
        let ext = root.join("ext/hal.ts");
        assert_eq!(code, Some(0), "{out}");
        assert_eq!(out.trim(), format!("pi --mode rpc -e {} --no-session", ext.display()));
        assert_eq!(std::fs::read_to_string(&ext).unwrap(), "// ext");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_launcher_says_why_it_cant_start() {
        let (code, out, root) = run_launch("missing", false, None);
        assert_eq!(code, Some(127));
        assert!(out.contains("npm install -g @earendil-works/pi-coding-agent"), "{out}");
        std::fs::remove_dir_all(root).unwrap();

        // A resumed session's file that's gone: Pi would start a new one.
        let (code, out, root) = run_launch("gone", true, Some("/nowhere/s-1.jsonl"));
        assert_eq!(code, Some(3));
        assert!(out.contains("/nowhere/s-1.jsonl") && out.contains("can't resume"), "{out}");
        let file = root.join("s.jsonl");
        std::fs::write(&file, "{}\n").unwrap();
        let (code, out, _) = run_launch("gone", true, file.to_str());
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains(&format!("--session {}", file.display())), "{out}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_launcher_forks_a_session_file_that_is_there() {
        let (code, out, root) =
            run_launch_with("fork", true, Some(("HAL_PI_FORK", "/nowhere/s.jsonl")));
        assert_eq!(code, Some(3));
        assert!(out.contains("/nowhere/s.jsonl") && out.contains("can't be forked"), "{out}");
        let file = root.join("s.jsonl");
        std::fs::write(&file, "{}\n").unwrap();
        let (code, out, _) =
            run_launch_with("fork", true, Some(("HAL_PI_FORK", file.to_str().unwrap())));
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains(&format!("--fork {}", file.display())), "{out}");
        assert!(!out.contains("--session"), "{out}");
        // Unreadable: refused too.
        Run::new("chmod").arg("000").arg(&file).status().unwrap();
        let (code, out, _) =
            run_launch_with("fork", true, Some(("HAL_PI_FORK", file.to_str().unwrap())));
        Run::new("chmod").arg("600").arg(&file).status().unwrap();
        assert_eq!(code, Some(3), "{out}");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A thread resumed in another folder than its session's moved: by its
    /// state's `cwd`, or (an older state) by Pi's folder for the file.
    #[test]
    fn a_session_moved_when_the_thread_resumes_in_another_folder() {
        let state = |cwd: Option<&str>| {
            let mut fields = vec![("session_file", Value::String("/s/x.jsonl".into()))];
            fields.extend(cwd.map(|c| ("cwd", Value::String(c.into()))));
            Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
        };
        let resume = |cwd: &str, state: Value| StartRequest {
            cwd: cwd.into(),
            resume: Some("s-1".into()),
            session_state: Some(state),
            ..Default::default()
        };
        let file = "/home/me/.pi/agent/sessions/--work-app--/t_s-1.jsonl";
        assert!(!moved(&resume("/work/app", state(Some("/work/app"))), file));
        assert!(moved(&resume("/work/other", state(Some("/work/app"))), file));
        // An older state: Pi's folder for the file decides.
        assert!(!moved(&resume("/work/app", state(None)), file));
        assert!(moved(&resume("/work/other", state(None)), file));
        // Sessions kept elsewhere (a custom session folder) aren't grouped.
        assert!(!moved(&resume("/work/other", state(None)), "/sessions/t_s-1.jsonl"));
        // Whole forks start in the new folder anyway; new threads never move.
        let fork = StartRequest { fork_session: true, ..resume("/work/other", state(Some("/w"))) };
        assert!(!moved(&fork, file));
        // A fork from a point opens the original: in another folder, it moved.
        let at = StartRequest { resume_at: Some("e-1".into()), ..fork };
        assert!(moved(&at, file));
        assert!(!moved(&StartRequest { cwd: "/w".into(), ..at }, file));
        assert!(!moved(&StartRequest { cwd: "/work/other".into(), ..Default::default() }, file));
    }

    fn model(backend: &str, id: &str, name: &str) -> PiModel {
        PiModel { backend: backend.into(), id: id.into(), name: name.into(), ..PiModel::default() }
    }

    #[test]
    fn every_model_with_cost_fields_has_a_price_and_others_show_no_cost() {
        let mut priced = model("openai-codex", "gpt-6-luna", "GPT-6 Luna");
        priced.rate = Some(hal_sdk::usage::ModelRate::new(0.1, 0.5, Some(0.01), None, None));
        let unticked_free = PiModel {
            rate: Some(hal_sdk::usage::ModelRate::default()),
            ..model("openrouter", "org/model:free", "")
        };
        let catalog = [priced, unticked_free, model("local", "llama", "")];
        let list: Vec<String> = prices(&catalog).into_iter().map(|p| p.model).collect();
        assert_eq!(list, ["openai-codex/gpt-6-luna", "openrouter/org/model:free"]);

        let usage = |model: &str| agent::ModelUsage {
            model: model.into(),
            tokens: agent::TokenCounts::default(),
            cost_usd: Some(0.0),
        };
        let mut events = [Event::TurnUsage {
            models: vec![usage("openrouter/org/model:free"), usage("local/llama")],
        }];
        let mut before_probe = events.clone();
        unprice(&catalog, &mut events);
        let Event::TurnUsage { models } = &events[0] else { panic!() };
        assert_eq!(models[0].cost_usd, Some(0.0), "free is free");
        assert_eq!(models[1].cost_usd, None, "unknown isn't $0");
        // No catalog yet (a restart, before the probe): Pi's figure stays.
        unprice(&[], &mut before_probe);
        let Event::TurnUsage { models } = &before_probe[0] else { panic!() };
        assert_eq!(models[1].cost_usd, Some(0.0));
    }

    /// The picker gets the ticked models only, under their back end, with
    /// overlap kept; a ticked model Pi no longer offers waits, still ticked.
    #[test]
    fn only_ticked_models_are_published_by_back_end() {
        let pi = Pi {
            catalog: vec![
                model("openrouter", "anthropic/claude-x:free", "Claude X (free)"),
                model("anthropic", "claude-x", "Claude X"),
                model("anthropic", "claude-y", "Claude Y"),
            ],
            ticked: ["anthropic/claude-x", "openrouter/anthropic/claude-x:free", "gone/model"]
                .map(str::to_owned)
                .into(),
            ..Pi::default()
        };
        let published: Vec<(String, Option<String>)> =
            pi.published().into_iter().map(|m| (m.value, m.group)).collect();
        assert_eq!(
            published,
            [
                ("anthropic/claude-x".to_owned(), Some("anthropic".to_owned())),
                ("openrouter/anthropic/claude-x:free".to_owned(), Some("openrouter".to_owned())),
            ]
        );
        assert!(pi.ticked.contains("gone/model"));
    }
}
