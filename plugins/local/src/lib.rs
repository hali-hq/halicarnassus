//! Local models as an agent provider (`hal.local`): threads run on a small
//! model served on this Mac (Ollama, LM Studio, llama.cpp, an MLX server:
//! any OpenAI-compatible URL), so quick questions never leave the machine,
//! and anything bigger goes to a bigger model. See `sdk::agent` for the contract,
//! T-odye for the decisions.
//!
//! - **Not Claude Code.** Its 25–35k-token prompt costs a small model
//!   seconds to minutes. The loop is our own ([`turns`]): a short system
//!   prompt, the app's state in front of each question ([`prompt`]), the
//!   conversation read back from the thread's transcript ([`transcript`]),
//!   and typed tools ([`tools`]).
//! - **Tools:** read files and folders, search, read threads, list and show
//!   GitHub issues; filing an issue and messaging a thread ask first, as permission
//!   cards. No editing and no shell: those are a bigger model's (`escalate`).
//! - **Escalation:** `escalate(reason)` starts a thread in the same
//!   folder, nested under this one, seeded with the conversation and the
//!   reason, and opens it in the pane, on the hand-over model Settings
//!   choose. Settings choose whether that happens
//!   at once (the default) or after the user confirms on a card. A thread a
//!   plugin started (the mini-agent's) leaves escalating to that plugin: the
//!   call shows in its transcript and the turn ends.
//! - **Server:** Settings › Providers › Local models: the URL (Ollama's by
//!   default), what answers there, and its models for the picker. No model
//!   is built in: the default is the one Settings name, else the first
//!   served, and listed first. "Find the best model…" opens a thread that
//!   works out which suits this Mac ([`find`]). It can start Ollama when
//!   it's installed.
//! - **Transport:** the host's HTTP ([`transport::Http`]), behind a small
//!   interface; tests replay recorded Ollama responses.
//!
//! Sessions live in session storage, so a hot reload or a restart in place
//! carries on; a model call that was streaming is asked again.

mod chat;
mod find;
mod jobs;
mod json;
mod prompt;
mod rules;
mod server;
mod tools;
mod transcript;
mod transport;
mod turns;

use std::collections::BTreeMap;

use hal_sdk::{
    agent::{self, Command, Event, ProviderInfo, Request, StartRequest},
    interests::{self, Interest, Topic},
    json::Value,
    process, *,
};

use crate::{
    tools::{Call, Job},
    transport::{Http, Transport},
    turns::{Env, Sess, Started},
};

const ID: &str = "hal.local";
const NAME: &str = "Local models";
/// The icon for local models: in the manifest, Settings and what it announces.
const ICON: &str = "cpu";
/// A handover recap's most bytes: about 15k tokens of a small model's 32k
/// window (others get the app's 300000).
const RECAP_BYTES: usize = 60_000;
const SESSIONS: &str = "sessions";
/// Our Settings section, a tab in Settings › Providers.
const SETTINGS: &str = "settings";
/// The composer: its `models` panel lists our models to tick or untick.
const COMPOSER: &str = "hal.composer";
/// `host::kv`: the server's base URL (`…/v1`). Unset: Ollama's.
const URL_KEY: &str = "url";
/// `host::kv`: `confirm` to ask before handing over. Unset: at once.
const ESCALATE_KEY: &str = "escalate";
/// `host::kv`: the model escalations start on, any provider's but ours
/// (`hal.codex:…` for Codex's). Unset: an available non-local model. (Named from
/// when only Claude's were offered.)
const HANDOVER_MODEL_KEY: &str = "claude-model";
/// `host::kv`: the model threads use when they name none (a served model's
/// id). Unset, or no longer served: the first the server lists. Threads and
/// the mini-agent see it first in our model list.
const DEFAULT_MODEL_KEY: &str = "default-model";
/// `host::kv`: threads whose parent plugin handles their escalations, newest
/// last (`hal call local escalate-to-parent <thread>`).
const TO_PARENT_KEY: &str = "escalate-to-parent";
/// Threads kept in [`TO_PARENT_KEY`], at most.
const TO_PARENT_KEPT: usize = 64;
const DEFAULT_URL: &str = "http://localhost:11434/v1";
const URL_INPUT: &str = "local-url";
/// `UiEvent::Action`s the transport sends: the model list, a session's call.
const MODELS_TAG: &str = "models";
const CHAT_TAG: &str = "chat:";
const LOOK: &str = "look";
const TOGGLE_CONFIRM: &str = "toggle-confirm";
const START_SERVER: &str = "start-server";
const STOP_SERVER: &str = "stop-server";
const RESTART_SERVER: &str = "restart-server";
const NEXT_CONTEXT: &str = "next-context";
/// Start a thread that finds the best model for this Mac ([`find`]); also
/// the timer that ends the wait for it.
const FIND_BEST: &str = "find-best";
/// How long to wait for that thread to be the active one.
const FIND_WAIT_MS: u32 = 3_000;
/// `host::kv`: the context length (tokens) a server we start gets. Unset: 16k.
const CONTEXT_KEY: &str = "context-length";
/// `session`: the context length the server we started runs with.
const RUNNING_CONTEXT: &str = "running-context";
/// `host::kv`: `on` when Halicarnassus runs Ollama ([`Local::managed`]).
/// Unset: the user runs it (Start is a one-off).
const MANAGED_KEY: &str = "managed";
/// `host::kv_*`: `on` once the user turned local models off (Settings, or
/// onboarding). Unset: on, as before there was a switch.
const OFF_KEY: &str = "off";
/// Switch between Halicarnassus running Ollama and the user running it.
const TOGGLE_MANAGED: &str = "toggle-managed";
/// Timer tokens start with this while a managed Ollama waits to start again.
const RETRY: &str = "server-retry";

/// A managed Ollama that stopped, on its way to being started again.
#[derive(Clone, Debug, PartialEq)]
enum Retry {
    /// Waiting for this timer.
    Waiting(String),
    /// The wait is over: start once a look still finds nothing.
    Due,
}

/// What answers at the server's URL, as Settings shows it.
#[derive(Clone, Debug, PartialEq)]
enum Status {
    Looking,
    /// It listed these models.
    Ready(Vec<String>),
    /// Why there's nothing to use.
    Unavailable(String),
}

#[derive(Default)]
struct Local {
    sessions: BTreeMap<String, Sess>,
    http: Http,
    /// The model list request, and its body so far.
    probe: Option<(u32, String)>,
    status: Option<Status>,
    /// What's typed in the URL field.
    url_draft: String,
    /// Nothing answered at the URL the last time we asked (not a server
    /// that answered wrongly), so starting one may help.
    down: bool,
    /// The `ollama` binary, if it's installed ([`server::find`]).
    ollama: Option<String>,
    /// [`server::find`] has answered, so `ollama` is known.
    ollama_known: bool,
    /// Waiting for a server we started to answer: the timer's token and the
    /// looks left.
    starting: Option<(String, u32)>,
    /// Why the server we started stopped, until the next start.
    server_note: Option<String>,
    /// The user pressed Stop: its ending needs no explaining.
    stopping: bool,
    /// The user pressed Restart: start again once it has stopped.
    restarting: bool,
    /// Managed: times in a row our Ollama stopped soon after it started
    /// ([`server::retry_delay`]); it isn't started again after
    /// [`server::MAX_FAILURES`] until the user looks again. In memory only,
    /// with `started_at` and `retry`: a hot reload in a crash loop starts
    /// counting again, which costs one more start at most.
    failures: u32,
    /// When our Ollama last started (Unix seconds).
    started_at: u64,
    /// Managed: waiting to start it again.
    retry: Option<Retry>,
    /// "Find the best model…" opened a new thread: its prompt, for that
    /// thread's composer once it's the active one.
    finding: Option<String>,
    /// Why turning local models off was refused (the last provider on).
    refused: Option<String>,
    enable_after_check: bool,
}

fn utility_text(body: &str) -> Option<String> {
    let json = Value::parse(body)?;
    let message = json.get("choices")?.as_array()?.first()?.get("message")?;
    message.get("content")?.as_str().map(str::to_owned)
}

impl Local {
    fn url() -> String {
        host::kv_get(URL_KEY).filter(|u| !u.trim().is_empty()).unwrap_or_else(|| DEFAULT_URL.into())
    }

    fn confirm() -> bool {
        host::kv_get(ESCALATE_KEY).is_some_and(|v| v == "confirm")
    }

    /// The model a thread runs on when it names none: the setting's, else
    /// the first served ("" while none is known).
    fn default_model(&self) -> String {
        let saved = host::kv_get(DEFAULT_MODEL_KEY);
        match &self.status {
            Some(Status::Ready(models)) => pick_default(models, saved.as_deref()),
            _ => saved,
        }
        .unwrap_or_default()
    }

    /// Open a new thread (in the project you're in, as ⌘N does) to put
    /// [`find::prompt`] in its composer once it's active: the user reads it
    /// and sends it. Thread changes are listened to only meanwhile: until
    /// the next thread is active, or [`FIND_WAIT_MS`] if none comes
    /// (with no project, a chat with none starts once its folder is made).
    fn find_best(&mut self) {
        let context = self.ollama.is_some().then(Self::context);
        self.finding = Some(find::prompt(&Self::url(), context));
        Self::subscribe(true);
        host::set_timer(FIND_WAIT_MS, FIND_BEST);
        host::new_thread(None);
    }

    /// A thread is active: the new one, if it's empty (else another got in
    /// first, and nothing's filled). Either way, the wait is over.
    fn found_thread(&mut self, thread: &str) {
        let Some(prompt) = self.finding.take() else { return };
        Self::subscribe(false);
        if host::thread_item_count(thread) == 0 {
            host::call_plugin(COMPOSER, "insert", &[prompt]);
        }
    }

    /// No thread became active in time: stop waiting.
    fn find_timed_out(&mut self) {
        if self.finding.take().is_some() {
            Self::subscribe(false);
        }
    }

    /// Our interests: models always (Settings lists them); threads only
    /// while waiting for the thread [`Self::find_best`] opened.
    fn subscribe(threads: bool) {
        let mut interests = vec![Interest::all(Topic::Models)];
        if threads {
            interests.push(Interest::all(Topic::Threads));
        }
        interests::subscribe(&interests);
    }

    /// Make `id` the default model, and offer the list again with it first.
    fn set_default_model(&mut self, id: &str) {
        host::kv_set(DEFAULT_MODEL_KEY, Some(id).filter(|m| !m.is_empty()));
        if let Some(status @ Status::Ready(_)) = self.status.clone() {
            self.report(status);
        }
    }

    fn save(&self) {
        session::save(SESSIONS, &self.sessions);
    }

    // ---- Models ---------------------------------------------------------------------

    /// Ask the server for its models (again).
    fn look(&mut self) {
        if let Some((handle, _)) = self.probe.take() {
            self.http.forget(handle);
        }
        self.report(Status::Looking);
        let url = format!("{}/models", Self::url());
        match self.http.start(&url, None, MODELS_TAG) {
            Ok(handle) => self.probe = Some((handle, String::new())),
            Err(err) => self.report(Status::Unavailable(format!("Couldn't ask {url}: {err}"))),
        }
    }

    fn probe_news(&mut self) {
        let Some((handle, body)) = &mut self.probe else { return };
        let handle = *handle;
        let Some(poll) = self.http.poll(handle) else {
            self.probe = None;
            return self.look();
        };
        body.push_str(&String::from_utf8_lossy(&poll.body));
        if !poll.done {
            return;
        }
        let body = std::mem::take(body);
        self.probe = None;
        self.http.forget(handle);
        let url = Self::url();
        self.down = poll.error.is_some() && poll.status.is_none();
        let status = match (poll.error, poll.status) {
            // Already in words for the user ("Nothing is listening at …").
            (Some(err), _) => Status::Unavailable(err),
            (None, Some(s)) if s >= 400 => Status::Unavailable(format!(
                "{url} answered, but not with models: {}",
                hal_sdk::http::status_error(s, &body)
            )),
            _ => match chat::model_ids(&body) {
                Some(ids) if ids.is_empty() => Status::Unavailable(format!(
                    "The server at {url} has no models yet. Settings › Providers › Local models \
                     can start a thread that finds the best one for this machine."
                )),
                Some(ids) => Status::Ready(ids),
                None => Status::Unavailable(format!(
                    "{url} answered, but not as an OpenAI-compatible server (…/v1/models)."
                )),
            },
        };
        // A server we started answers: stop waiting for it.
        if !self.down {
            self.starting = None;
        }
        self.report(status);
        self.keep_running();
    }

    fn find_ollama(&mut self) {
        if let Err(err) = server::find() {
            host::log(&format!("[local] looking for ollama: {err}"));
            // Not found, as far as anyone will know.
            self.ollama_known = true;
        }
    }

    /// Look again, and for an installed Ollama too (it may have been
    /// installed since).
    fn look_again(&mut self) {
        // Managed and given up on: try again.
        self.failures = 0;
        self.find_ollama();
        self.look();
    }

    // ---- Starting a server (Settings) ---------------------------------------------

    /// Halicarnassus runs Ollama: starts it at launch and whenever nothing
    /// answers, and (as for any process it owns) stops it on quit. A server
    /// someone else runs at the URL is left alone. Unset: the user runs it.
    fn managed() -> bool {
        host::kv_get(MANAGED_KEY).is_some_and(|v| v == "on")
    }

    /// Choose who runs Ollama. Managed starts it now if nothing answers;
    /// unmanaged stops ours (decided with the user).
    fn set_managed(&mut self, on: bool) {
        host::kv_set(MANAGED_KEY, on.then_some("on"));
        self.failures = 0;
        self.retry = None;
        if on {
            self.server_note = None;
            self.keep_running();
        } else {
            // A Restart under way mustn't bring it back.
            self.restarting = false;
            self.stop_server();
        }
    }

    /// Managed: start Ollama when nothing answers at our URL (on this Mac)
    /// and ours isn't running or starting. After it stopped on its own, wait
    /// a little longer each time; give up after a few quick stops in a row.
    fn keep_running(&mut self) {
        if !self.down {
            // Something answers: a due retry isn't wanted any more.
            if self.retry == Some(Retry::Due) {
                self.retry = None;
            }
        }
        let wanted = Self::managed()
            && self.down
            && self.ollama.is_some()
            && self.starting.is_none()
            && !matches!(self.retry, Some(Retry::Waiting(_)))
            && !self.restarting
            && !self.stopping
            // Not running, and no exit waiting to be handled (one that has
            // been is forgotten): starting under the same id would lose it.
            && process::info(server::SERVER).is_none()
            && server::local_address(&Self::url()).is_some();
        if !wanted {
            return;
        }
        if self.retry.take() == Some(Retry::Due) {
            return self.start_server();
        }
        match server::retry_delay(self.failures) {
            Some(0) => self.start_server(),
            Some(ms) => {
                let token = timer_token(RETRY);
                host::set_timer(ms, &token);
                self.retry = Some(Retry::Waiting(token));
            }
            None => {}
        }
    }

    /// The wait before starting a managed Ollama again is over: look
    /// first, so a server someone started meanwhile (or another URL) is
    /// left alone; [`Self::keep_running`] starts it if nothing answers.
    fn retry_tick(&mut self, token: &str) {
        if !matches!(&self.retry, Some(Retry::Waiting(t)) if t == token) {
            return;
        }
        self.retry = Some(Retry::Due);
        self.look();
    }

    /// Stop, from Settings or ⌘K. Managed, it would only start again: it
    /// means "I run it myself" then, which stops ours.
    fn user_stop(&mut self) {
        // A Restart under way mustn't bring it back.
        self.restarting = false;
        match (Self::managed(), process::is_running(server::SERVER)) {
            (true, true) => self.set_managed(false),
            (false, true) => self.stop_server(),
            // Nothing of ours runs: nothing to stop, and no reason to
            // change who runs it.
            (_, false) => {}
        }
    }

    /// Stop the server we started.
    fn stop_server(&mut self) {
        if process::is_running(server::SERVER) {
            self.stopping = true;
            process::kill(server::SERVER);
        }
    }

    /// Settings' Restart: stop the server we started; it starts again once
    /// it has stopped ([`Self::server_process_ended`]), with the context
    /// length set now.
    fn restart_server(&mut self) {
        if process::is_running(server::SERVER) {
            self.restarting = true;
            self.stop_server();
        }
    }

    /// The context length a server we start gets (Settings).
    fn context() -> u32 {
        server::context(host::kv_get(CONTEXT_KEY).as_deref())
    }

    /// The context length the server we started is running with, if we know.
    fn running_context() -> Option<u32> {
        session::get(RUNNING_CONTEXT).and_then(|s| s.parse().ok())
    }

    /// Settings' Start: run `ollama serve` at our URL, then look until it
    /// answers.
    fn start_server(&mut self) {
        let Some(binary) = self.ollama.clone() else { return };
        if process::is_running(server::SERVER) {
            return;
        }
        self.server_note = None;
        let context = Self::context();
        match server::start(&binary, &Self::url(), context) {
            Ok(()) => {
                self.started_at = host::now();
                session::set(RUNNING_CONTEXT, &context.to_string());
                let token = timer_token(server::POLL);
                host::set_timer(server::POLL_MS, &token);
                self.starting = Some((token, server::POLL_TRIES));
            }
            Err(err) => self.server_note = Some(format!("Couldn't start Ollama: {err}")),
        }
    }

    /// While a server we started comes up: look again, until it answers or
    /// we've waited long enough.
    fn starting_tick(&mut self, token: &str) {
        let Some((current, left)) = &mut self.starting else { return };
        if current != token {
            return;
        }
        if *left == 0 || !process::is_running(server::SERVER) {
            self.starting = None;
            return;
        }
        *left -= 1;
        host::set_timer(server::POLL_MS, token);
        if self.probe.is_none() {
            self.look();
        }
    }

    /// One of the server's own processes ended (not a session's job).
    fn server_process_ended(&mut self, id: &str, code: Option<i32>) {
        if id == server::FIND {
            self.ollama = server::found(code);
            self.ollama_known = true;
            // Whether it's installed may have just become known.
            if let Some(status) = self.status.clone() {
                self.report(status);
            }
            self.keep_running();
        } else {
            self.starting = None;
            session::remove(RUNNING_CONTEXT);
            let by_user = std::mem::take(&mut self.stopping);
            self.server_note = server::exit_note(code, by_user);
            if std::mem::take(&mut self.restarting) {
                return self.start_server();
            }
            if !by_user && Self::managed() {
                // It stopped on its own: started again once the look finds
                // nothing there ([`Self::keep_running`]).
                let ran = host::now().saturating_sub(self.started_at);
                self.failures = server::next_failures(self.failures, ran);
            }
            self.look();
        }
    }

    /// Tell the host what we offer now.
    /// While looking again, the models found last stay offered: looking
    /// happens on every reload, and the mini-agent would lose its local model
    /// meanwhile.
    fn report(&mut self, status: Status) {
        let last = match &self.status {
            Some(Status::Ready(ids)) => ids.clone(),
            _ => Vec::new(),
        };
        let (ids, note) = match &status {
            Status::Looking => (last, format!("Looking for a model server at {}…", Self::url())),
            Status::Ready(ids) => (ids.clone(), String::new()),
            Status::Unavailable(why) => (Vec::new(), why.clone()),
        };
        if self.enable_after_check && !matches!(status, Status::Looking) {
            self.enable_after_check = false;
            if ids.is_empty() {
                self.refused = Some(format!(
                    "Start a model server at {} and load a model, then try again.",
                    Self::url()
                ));
            } else {
                host::kv_set(OFF_KEY, None);
            }
        }
        let off = Self::off();
        // Installed: a server answered with models, or Ollama is there to
        // start. Not known until both the server and the search for Ollama
        // have answered (onboarding switches on the first answer).
        let installed = match (&status, ids.is_empty()) {
            (Status::Ready(_), false) => Some(true),
            (Status::Looking, _) => None,
            _ => self.ollama_known.then_some(self.ollama.is_some()),
        };
        // Off, it offers nothing.
        let (ids, note) = if off {
            (Vec::new(), format!("Off: {}.", agent::turn_on_hint(NAME, ID)))
        } else {
            (ids, note)
        };
        let available = !ids.is_empty();
        // The default first: the picker, and the mini-agent, take it from there.
        let default = pick_default(&ids, host::kv_get(DEFAULT_MODEL_KEY).as_deref());
        let models = default_first(&ids, default.as_deref())
            .into_iter()
            .map(|id| model(id, default.as_deref() == Some(id)))
            .collect();
        let info = provider_info(
            off,
            !off && status == Status::Looking,
            installed,
            available,
            default,
            note,
            models,
        );
        if let Err(err) = agent::provide(&info) {
            host::log(&format!("[local] {err}"));
        }
        // Looking keeps the last list for the next report, until it's in.
        if !(status == Status::Looking && available) {
            self.status = Some(status);
        }
    }

    /// Tell the host this provider is off without probing the server.
    fn report_off(&mut self) {
        if let Some((handle, _)) = self.probe.take() {
            self.http.forget(handle);
        }
        if matches!(self.status, Some(Status::Looking)) {
            self.status = None;
        }
        let installed = match &self.status {
            Some(Status::Ready(ids)) if !ids.is_empty() => Some(true),
            _ => self.ollama_known.then_some(self.ollama.is_some()),
        };
        let info = provider_info(
            true,
            false,
            installed,
            false,
            None,
            format!("Off: {}.", agent::turn_on_hint(NAME, ID)),
            Vec::new(),
        );
        if let Err(err) = agent::provide(&info) {
            host::log(&format!("[local] {err}"));
        }
    }

    fn off() -> bool {
        host::kv_get(OFF_KEY).is_some_and(|v| v == "on")
    }

    /// Turn local models on or off. Off is refused while no other provider
    /// is on.
    fn set_enabled(&mut self, on: bool) -> Result<(), String> {
        self.refused = None;
        self.enable_after_check = false;
        if on != Self::off() {
            return Ok(());
        }
        if !on && !agent::others_on(ID) {
            self.refused = Some(agent::LAST_ONE.to_owned());
            return Err(agent::LAST_ONE.to_owned());
        }
        if on {
            self.enable_after_check = true;
            if !self.ollama_known {
                self.find_ollama();
            }
            self.look();
        } else {
            host::kv_set(OFF_KEY, Some("on"));
            self.report_off();
        }
        Ok(())
    }

    fn set_url(&mut self, url: &str) {
        let url = url.trim().trim_end_matches('/');
        let url = if url.is_empty() || url == DEFAULT_URL { None } else { Some(url) };
        host::kv_set(URL_KEY, url);
        // Another server: what the last one had doesn't count.
        self.status = None;
        self.url_draft.clear();
        host::set_input_text(URL_INPUT, "");
        self.look();
    }

    // ---- Sessions -------------------------------------------------------------------

    /// Run `f` on session `id` with the app around it, then save if it
    /// says what's saved changed.
    fn with_session(&mut self, id: &str, f: impl FnOnce(&mut Sess, &mut HostEnv<'_>) -> bool) {
        let Some(mut sess) = self.sessions.remove(id) else { return };
        let default_model = self.default_model();
        let mut env =
            HostEnv { http: &mut self.http, url: Self::url(), default_model, lost_server: false };
        let changed = f(&mut sess, &mut env);
        let lost = env.lost_server;
        self.sessions.insert(id.to_owned(), sess);
        if changed {
            self.save();
        }
        // A call found nothing at the URL: say so in Settings and the picker.
        if lost && !matches!(self.status, Some(Status::Looking)) {
            self.look();
        }
    }

    fn start_utility(request: &hal_sdk::utility::Request<'_>) -> Result<(), String> {
        if Self::off() {
            return Err("Local models are off.".into());
        }
        let message = |role, content| {
            json::object([("role", json::string(role)), ("content", json::string(content))])
        };
        let body = json::object([
            ("model", json::string(request.model)),
            (
                "messages",
                Value::Array(vec![
                    message("system", request.instructions),
                    message("user", request.input),
                ]),
            ),
            ("stream", Value::Bool(false)),
        ]);
        let response =
            http::post(&format!("{}/chat/completions", Self::url().trim_end_matches('/')))
                .json(&body)
                .timeout_ms(60_000)
                .send(request.session)?;
        session::save(request.session, &response.handle);
        Ok(())
    }

    fn utility_response(id: &str) {
        let Some(handle) = session::load::<u32>(id) else { return };
        let mut response = http::Response::from_handle(handle, 0);
        let Some(state) = response.state() else { return };
        if !state.done {
            return;
        }
        let body = response.read_string();
        response.forget();
        session::remove(id);
        let result = match (state.error, state.status) {
            (Some(error), _) => Err(error),
            (None, Some(status)) if !(200..300).contains(&status) => {
                Err(http::status_error(status, &body))
            }
            _ => utility_text(&body).ok_or_else(|| "The local model returned no text.".to_owned()),
        };
        hal_sdk::utility::finish(id, result);
    }

    fn start(&mut self, id: &str, config: &StartRequest) {
        let parent = host::thread(&config.hal.thread).and_then(|t| t.parent);
        let parent_plugin = match parent {
            Some(ThreadParent::Plugin(plugin)) => Some(plugin),
            _ => None,
        };
        self.sessions.insert(id.to_owned(), turns::new_session(id, config, parent_plugin));
        self.save();
        if !matches!(self.status, Some(Status::Ready(_)) | Some(Status::Looking)) {
            self.look();
        }
    }

    fn command(&mut self, id: &str, command: Command) -> Result<(), String> {
        if !self.sessions.contains_key(id) {
            return Err("There's no such session.".into());
        }
        let mut result = Ok(());
        self.with_session(id, |sess, env| {
            match command {
                Command::Send { content } => sess.send(env, id, message_text(&content)),
                Command::Interrupt => sess.interrupt(env, id),
                Command::SetModel { model } => sess.model = Some(model),
                Command::SetEffort { effort } => sess.effort = effort,
                Command::SetMode { mode } => sess.mode = Some(mode),
                Command::ContextUsage => env.emit(id, &[Event::ContextUsageUnsupported]),
                Command::StopTask { .. } => {
                    result = Err("Local models don't run background tasks.".into());
                }
                Command::Allow { request, remember, .. } => {
                    result = sess.answer(env, id, &request, true, remember);
                }
                Command::Deny { request } => result = sess.answer(env, id, &request, false, false),
            }
            true
        });
        result
    }

    fn stop(&mut self, id: &str) {
        if id.starts_with("utility-") {
            if let Some(handle) = session::load::<u32>(id) {
                http::Response::from_handle(handle, 0).forget();
                session::remove(id);
            }
            return;
        }
        if let Some(mut sess) = self.sessions.remove(id)
            && let Some(turn) = sess.turn.take()
        {
            if let Some(handle) = turn.request {
                self.http.forget(handle);
            }
            for process in turn.calls.iter().filter_map(|c| c.process.as_ref()) {
                process::kill(process);
            }
        }
        self.save();
    }

    /// A job's process ended: hand its output to the session waiting on it.
    fn job_done(&mut self, process: &str, code: Option<i32>) {
        let owner = self
            .sessions
            .iter()
            .find(|(_, s)| s.processes().iter().any(|p| p == process))
            .map(|(id, _)| id.clone());
        let Some(id) = owner else {
            // A job of a session that's gone.
            process::forget(process);
            return;
        };
        self.with_session(&id, |sess, env| {
            let call = sess
                .turn
                .as_ref()
                .and_then(|t| t.calls.iter().find(|c| c.process.as_deref() == Some(process)))
                .cloned();
            let approved = call.as_ref().is_some_and(|c| c.approved);
            let job = call
                .and_then(|c| Call::parse(&c.name, &c.arguments).ok())
                .and_then(|call| env.resolve(sess, &call).ok());
            let home = host::home_dir();
            // Folder-relative rules from the thread's folder as written and
            // as it really is (a link), as for `link_check`.
            let hidden = |path: &str, real_cwd: Option<&str>| {
                let cwds = sess.cwds(real_cwd);
                matches!(
                    rules::path(&sess.rules, &["Grep", "Read"], path, &cwds, &home),
                    Some(rules::Verdict::Deny(_) | rules::Verdict::Ask(_))
                )
            };
            // Where a link led: the same rules and folders, by its real path.
            let tools: &[&str] = match job {
                Some(Job::Search { .. }) => &["Grep", "Read"],
                _ => &["Read"],
            };
            let requested = match &job {
                Some(Job::Read { path, .. }) => path.clone(),
                Some(Job::Search { dir, .. }) => dir.clone(),
                _ => String::new(),
            };
            // The thread's real folder, as the read or search found it.
            let real_cwd = std::cell::RefCell::new(None);
            let check = |resolved: &str, found: &jobs::Found<'_>| {
                *real_cwd.borrow_mut() = found.cwd.map(str::to_owned);
                sess.link_check(env, tools, &requested, resolved, found, approved)
            };
            let (content, is_error) = jobs::finish(process, code, job.as_ref(), &hidden, &check);
            if let Some(real) = real_cwd.into_inner() {
                sess.real_cwd = Some(real);
            }
            sess.process_done(env, &id, process, content, is_error);
            true
        });
    }
}

/// The text of a message's content blocks (images can't be read here).
fn message_text(content: &[Value]) -> String {
    let mut text = Vec::new();
    for block in content {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                text.extend(block.get("text").and_then(Value::as_str).map(str::to_owned))
            }
            Some("image") => text.push("(An image was attached, which you can't see.)".into()),
            _ => {}
        }
    }
    text.join("\n\n")
}

/// The model threads use when they name none: `saved` (the setting) if
/// it's served, else the first the server lists.
fn pick_default(models: &[String], saved: Option<&str>) -> Option<String> {
    saved
        .filter(|s| models.iter().any(|m| m == s))
        .map(str::to_owned)
        .or_else(|| models.first().cloned())
}

/// `models` with `default` moved to the front.
fn default_first<'m>(models: &'m [String], default: Option<&str>) -> Vec<&'m String> {
    let (first, rest): (Vec<&String>, Vec<&String>) =
        models.iter().partition(|m| Some(m.as_str()) == default);
    first.into_iter().chain(rest).collect()
}

/// A model as the picker lists it: `qwen3.5:4b` as "Qwen3.5 4B",
/// `qwen3.5:4b-mtp-q4_K_M` as "Qwen3.5 4B MTP (Q4_K_M)": the tag's words
/// spaced out, its quantization in brackets so two builds stay apart.
/// `default`: it's the one threads get when they name none.
fn model(id: &str, default: bool) -> agent::Model {
    let (name, tag) = id.split_once(':').unwrap_or((id, ""));
    let mut chars = name.chars();
    let name: String =
        chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default();
    let quant = |w: &str| {
        let w = w.to_ascii_lowercase();
        let mut chars = w.chars();
        (chars.next() == Some('q') && chars.next().is_some_and(|c| c.is_ascii_digit()))
            || ["fp16", "bf16", "fp8", "nvfp4", "mxfp4", "mxfp8", "mlx"].contains(&w.as_str())
    };
    let (quants, words): (Vec<&str>, Vec<&str>) =
        tag.split('-').filter(|w| !w.is_empty() && *w != "latest").partition(|w| quant(w));
    let words = words.iter().fold(String::new(), |mut out, w| {
        out.push(' ');
        out.push_str(&w.to_uppercase());
        out
    });
    let quants = if quants.is_empty() {
        String::new()
    } else {
        format!(" ({})", quants.iter().map(|w| w.to_uppercase()).collect::<Vec<_>>().join(" "))
    };
    let tag = format!("{words}{quants}");
    agent::Model {
        value: id.to_owned(),
        display_name: format!("{name}{tag}"),
        description: if default { "On this machine · default" } else { "On this machine" }
            .to_owned(),
        effort_levels: vec![chat::THINKING.to_owned(), chat::QUICK.to_owned()],
        group: None,
    }
}

/// The app, for a session's loop.
struct HostEnv<'a> {
    http: &'a mut Http,
    /// The server's base URL.
    url: String,
    /// The model for threads that name none.
    default_model: String,
    /// A call found nothing at the URL.
    lost_server: bool,
}

impl HostEnv<'_> {
    /// The session's folder isn't a project (the mini-agent's home).
    fn no_project(sess: &Sess) -> bool {
        sess.cwd == host::app_info().data_dir
            || jobs::project_of(&sess.cwd, &jobs::projects()).is_none()
    }
}

impl Env for HostEnv<'_> {
    fn emit(&mut self, session: &str, events: &[Event]) {
        if events.is_empty() {
            return;
        }
        if let Err(err) = agent::emit(session, events) {
            host::log(&format!("[local] events for {session}: {err}"));
        }
    }

    fn transport(&mut self) -> &mut dyn Transport {
        self.http
    }

    fn chat_url(&self) -> String {
        format!("{}/chat/completions", self.url)
    }

    fn now_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }

    fn context(&mut self, sess: &Sess, focused: Option<&str>) -> (String, String) {
        let projects = jobs::projects();
        let no_project = Self::no_project(sess);
        let setting = prompt::Setting {
            cwd: sess.cwd.clone(),
            project: if no_project { None } else { jobs::project_of(&sess.cwd, &projects) },
            projects: projects.clone(),
            instructions: sess.instructions.clone(),
        };
        let threads = jobs::thread_lines(sess, &projects);
        let focused = focused.and_then(|id| jobs::focused(id, &projects));
        let now = clock(host::now(), host::utc_offset());
        let state = prompt::state(&now, &threads, focused.as_ref().map(|(t, e)| (t, e.as_str())));
        (prompt::system(&setting), state)
    }

    fn history(&mut self, sess: &Sess) -> Vec<Value> {
        transcript::history(&transcript::recent_items(&sess.thread, 80))
    }

    fn resolve(&mut self, sess: &Sess, call: &Call) -> Result<Job, String> {
        jobs::resolve(sess, call, Self::no_project(sess))
    }

    fn run(&mut self, sess: &Sess, key: &str, job: &Job) -> Started {
        jobs::run(sess, &format!("{}-{key}", sess.session_id), job)
    }

    fn kill(&mut self, process: &str) {
        process::kill(process);
    }

    fn escalate(&mut self, sess: &Sess, reason: &str) -> Result<String, String> {
        let items = transcript::recent_items(&sess.thread, 30);
        let model = sess.model.clone().unwrap_or_else(|| self.default_model.clone());
        let seed = transcript::seed(reason, &model, &transcript::entries(&items, 12_000));
        let options = ThreadOptions {
            model: Some(hand_over_model().ok_or("Enable a non-local model for hand-over.")?),
            // As the local thread's: escalating mustn't loosen it.
            mode: sess.mode,
            effort: None,
            title: None,
            instructions: None,
            rules: PermissionRules { allow: vec![], deny: vec![], ask: vec![] },
            parent: Some(sess.thread.clone()),
            background: false,
            account: None,
        };
        let thread = host::start_thread_with(&sess.cwd, &seed, &options)?;
        if !host::thread(&sess.thread).is_some_and(|t| t.background) {
            host::open(&Ref::thread(&thread).as_string(), Placement::Replace);
        }
        let to = self.hand_over_name();
        Ok(format!("Started a thread on {to} ({thread}) with the conversation and the reason."))
    }

    fn hand_over_name(&self) -> String {
        hand_over_name()
    }

    fn confirm_escalation(&self) -> bool {
        Local::confirm()
    }

    fn server_lost(&mut self) {
        self.lost_server = true;
    }

    fn default_model(&self) -> String {
        self.default_model.clone()
    }

    fn home_dir(&self) -> String {
        host::home_dir()
    }

    /// Not the home folder or `/`, even registered as projects: everything
    /// would count as inside.
    fn known_folders(&self) -> Vec<String> {
        jobs::known_folders()
    }

    fn plugin_id(&self, name: &str) -> Option<String> {
        jobs::plugin_id(name)
    }

    fn escalation_owner(&self, sess: &Sess) -> Option<String> {
        let parent = sess.parent_plugin.clone()?;
        to_parent().contains(&sess.thread).then_some(parent)
    }
}

/// Threads whose parent plugin handles their escalations ([`TO_PARENT_KEY`]).
fn to_parent() -> Vec<String> {
    util::restore(host::kv_get(TO_PARENT_KEY)).unwrap_or_default()
}

/// `escalate-to-parent <thread>`: the plugin that started `thread` handles its
/// escalations: the call shows in the transcript and the turn ends there.
/// Only from a plugin (`host::call_plugin`, which has no calling thread; a
/// thread's `hal call` has one, and mustn't silence another thread's
/// escalations), and only for a thread a plugin started. The plugin is told
/// the hand-over model ([`tell_hand_over_model`]).
fn escalate_to_parent(thread: &str, caller: &Caller) -> Result<String, String> {
    if caller.thread.is_some() {
        return Err("Only a plugin can ask for this, not a thread.".into());
    }
    let info = host::thread(thread).ok_or_else(|| format!("There's no thread {thread}."))?;
    let Some(ThreadParent::Plugin(plugin)) = info.parent else {
        return Err("Only a thread a plugin started can leave escalating to it.".into());
    };
    host::kv_set(TO_PARENT_KEY, util::save(&remember_thread(to_parent(), thread)).as_deref());
    tell_hand_over_model(&plugin);
    Ok(format!("{plugin} handles {thread}'s escalations."))
}

/// `threads` with `thread` last, keeping the newest [`TO_PARENT_KEPT`].
fn remember_thread(mut threads: Vec<String>, thread: &str) -> Vec<String> {
    threads.retain(|t| t != thread);
    threads.push(thread.to_owned());
    let excess = threads.len().saturating_sub(TO_PARENT_KEPT);
    threads.drain(..excess);
    threads
}

/// Tell `plugin` which model hand-overs use (`hand-over-model <value>`, ""
/// when none is available), so the escalations it handles go
/// to the one chosen in Settings › Providers › Local models.
fn tell_hand_over_model(plugin: &str) {
    let model = hand_over_model().unwrap_or_default();
    host::call_plugin(plugin, "hand-over-model", &[model]);
}

/// A saved hand-over model when available, otherwise the non-local default
/// for new threads or an available non-local provider’s fast model.
fn hand_over_model() -> Option<String> {
    let providers = models::Providers::load();
    let available: Vec<_> = host::models()
        .into_iter()
        .filter(|m| providers.provider_id(&m.value) != Some(ID))
        .collect();
    let find = |value: String| {
        let qualified = models::saved_model_id(&value);
        available.iter().find(|m| m.value == qualified).map(|m| m.value.clone())
    };
    host::kv_get(HANDOVER_MODEL_KEY)
        .and_then(&find)
        .or_else(|| host::new_thread_defaults().model.and_then(&find))
        .or_else(|| {
            host::providers()
                .into_iter()
                .filter(|p| p.id != ID && p.available && p.enabled)
                .filter_map(|p| host::provider_fast_model(&p.id))
                .find_map(find)
        })
        .or_else(|| available.first().map(|m| m.value.clone()))
}

fn hand_over_name() -> String {
    hand_over_model()
        .map(|value| {
            models::selected_model_name(Some(&value), &host::models(), &models::Providers::load()).1
        })
        .unwrap_or_else(|| "an available non-local model".into())
}

/// The hand-over model changed: tell every plugin that handles escalations.
fn tell_parents() {
    let mut told = Vec::new();
    for thread in to_parent() {
        if let Some(ThreadParent::Plugin(plugin)) = host::thread(&thread).and_then(|t| t.parent)
            && !told.contains(&plugin)
        {
            tell_hand_over_model(&plugin);
            told.push(plugin);
        }
    }
}

/// "Tue 24 Nov 2026, 10:31" for unix seconds `now` in the local zone.
fn clock(now: u64, utc_offset: i32) -> String {
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let secs = i64::try_from(now).unwrap_or(i64::MAX) + i64::from(utc_offset);
    let days = secs.div_euclid(86_400);
    let minutes = secs.rem_euclid(86_400) / 60;
    // Howard Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let weekday = usize::try_from((days + 4).rem_euclid(7)).unwrap_or(0);
    let month_name = usize::try_from(month - 1).ok().and_then(|m| MONTHS.get(m)).unwrap_or(&"");
    format!(
        "{} {day} {month_name} {year}, {:02}:{:02}",
        WEEKDAYS[weekday % 7],
        minutes / 60,
        minutes % 60
    )
}

impl Plugin for Local {
    fn manifest(&self) -> Manifest {
        manifest(ID, NAME)
            .description(
                "Runs threads on small models served on this machine, handing bigger work on",
            )
            .capability("agent-provider")
            .capability("local-network")
            .capability("process")
            .capability("threads")
            .settings(SETTINGS, NAME, ICON)
            .setting(
                "enabled",
                "Use local models",
                "local models provider enable disable turn on off",
            )
            .setting("server", "Model server", "local ollama lm studio llama mlx server url models")
            .setting(
                "managed",
                "Who runs Ollama",
                "local ollama run start stop managed automatic launch quit keep running",
            )
            .setting(
                "context",
                "Ollama's context length",
                "local ollama context length tokens memory ram 8k 16k 32k",
            )
            .setting(
                "models",
                "Models in the picker",
                "local qwen gemma hide show model list picker",
            )
            .setting(
                "default-model",
                "Default local model",
                "local default model qwen gemma threads mini-agent",
            )
            .setting(
                "find",
                "Find the best model for this machine",
                "local best model benchmark download pull recommend",
            )
            .setting(
                "escalation",
                "Handing over",
                "local escalate hand over claude codex ask confirm automatic",
            )
            .setting(
                "claude-model",
                "Model for hand-overs",
                "local escalate hand over claude codex model opus sonnet",
            )
            .command(LOOK, "Local models: Look for models again", None)
            .command(FIND_BEST, "Local models: Find the best model for this machine", None)
            .command(TOGGLE_CONFIRM, "Local models: Ask before handing over (on/off)", None)
            .command(START_SERVER, "Local models: Start Ollama", None)
            .command(TOGGLE_MANAGED, "Local models: Let Halicarnassus run Ollama (on/off)", None)
            .command(STOP_SERVER, "Local models: Stop the Ollama Halicarnassus started", None)
            .command(RESTART_SERVER, "Local models: Restart the Ollama Halicarnassus started", None)
            .command(NEXT_CONTEXT, "Local models: Ollama's context length (8k, 16k, 32k)", None)
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Its views are its Settings tab, which lists the models (the
        // picker's and Claude's); it hears about its own processes whatever
        // it lists, and its model calls come as its own actions.
        Self::subscribe(false);
        self.sessions = session::load(SESSIONS).unwrap_or_default();
        host::extend(&[settings_subsection(SETTINGS_PROVIDERS, SETTINGS, NAME, ICON, 2)]);
        if Self::off() {
            self.report_off();
        } else {
            self.look();
            self.find_ollama();
        }
        // What happened while no instance was running: jobs that ended, and
        // model calls whose streaming state went with the last instance.
        let ids: Vec<String> = self.sessions.keys().cloned().collect();
        for id in ids {
            self.with_session(&id, |sess, env| {
                sess.resume(env, &id);
                true
            });
        }
        for info in process::list() {
            // Our server and its finder aren't jobs: a running server is
            // picked up as ours (Settings shows Stop); one that ended meanwhile
            // says why; the finder was just started again above.
            if info.running || info.id == server::FIND {
                continue;
            }
            if info.id == server::SERVER {
                self.server_note = server::exit_note(info.exit_code, false);
                continue;
            }
            self.job_done(&info.id, info.exit_code);
        }
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        match view.surface.as_str() {
            SETTINGS => self.settings(highlighted_setting(view).as_deref()),
            _ => div(),
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Action(a) if a.starts_with("utility-") => Self::utility_response(&a),
            UiEvent::Action(a) if a == MODELS_TAG => self.probe_news(),
            UiEvent::Action(a) if a.starts_with(CHAT_TAG) => {
                let id = a.strip_prefix(CHAT_TAG).unwrap_or_default();
                let handle = self.sessions.get(id).and_then(|s| s.turn.as_ref()?.request);
                if let Some(handle) = handle {
                    self.with_session(id, |sess, env| sess.on_response(env, id, handle));
                }
            }
            UiEvent::Action(a) => match a.split_once(':').unwrap_or((a.as_str(), "")) {
                (LOOK, _) => self.look_again(),
                (START_SERVER, _) => self.start_server(),
                (STOP_SERVER, _) => self.user_stop(),
                (RESTART_SERVER, _) => self.restart_server(),
                ("context", n) => host::kv_set(CONTEXT_KEY, Some(n)),
                ("managed", on) => self.set_managed(on == "on"),
                // A refusal (the last provider on) shows in Settings.
                ("enabled", on) => drop(self.set_enabled(on == "on")),
                ("use-url", _) => {
                    let draft = self.url_draft.clone();
                    self.set_url(&draft);
                }
                ("default-url", _) => self.set_url(""),
                ("escalate", how) => {
                    host::kv_set(ESCALATE_KEY, (how == "confirm").then_some("confirm"))
                }
                ("default-model", id) => self.set_default_model(id),
                (FIND_BEST, _) => self.find_best(),
                ("claude-model", value) => {
                    host::kv_set(HANDOVER_MODEL_KEY, Some(value).filter(|v| !v.is_empty()));
                    tell_parents();
                }
                _ => {}
            },
            UiEvent::Command(c) if c == LOOK => self.look_again(),
            UiEvent::Command(c) if c == FIND_BEST => self.find_best(),
            UiEvent::Command(c) if c == START_SERVER => self.start_server(),
            UiEvent::Command(c) if c == STOP_SERVER => self.user_stop(),
            UiEvent::Command(c) if c == RESTART_SERVER => self.restart_server(),
            UiEvent::Command(c) if c == NEXT_CONTEXT => {
                let now = Self::context();
                let at = server::CONTEXTS.iter().position(|n| *n == now).unwrap_or(0);
                let next = server::CONTEXTS[(at + 1) % server::CONTEXTS.len()];
                host::kv_set(CONTEXT_KEY, Some(&next.to_string()));
            }
            UiEvent::Timer(t) if t.starts_with(server::POLL) => self.starting_tick(&t),
            UiEvent::Timer(t) if t == FIND_BEST => self.find_timed_out(),
            UiEvent::Timer(t) if t.starts_with(RETRY) => self.retry_tick(&t),
            UiEvent::Command(c) if c == TOGGLE_MANAGED => self.set_managed(!Self::managed()),
            UiEvent::Command(c) if c == TOGGLE_CONFIRM => {
                host::kv_set(ESCALATE_KEY, (!Self::confirm()).then_some("confirm"));
            }
            UiEvent::InputChanged(state) if state.id == URL_INPUT => self.url_draft = state.text,
            UiEvent::InputSubmit(state) if state.id == URL_INPUT => self.set_url(&state.text),
            // A search still running at its deadline: stopping it ends the job.
            UiEvent::Timer(t) if t.starts_with(jobs::DEADLINE) => {
                let process = t.strip_prefix(jobs::DEADLINE).unwrap_or_default();
                if process::is_running(process) {
                    process::kill(process);
                }
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProcessExited((id, code)) => {
                if id == server::SERVER || id == server::FIND {
                    self.server_process_ended(&id, code);
                } else {
                    self.job_done(&id, code);
                }
            }
            HostEvent::ActiveThreadChanged(Some(thread)) if self.finding.is_some() => {
                self.found_thread(&thread);
            }
            _ => {}
        }
    }

    fn call(&mut self, method: &str, args: Vec<String>, caller: &Caller) -> Result<String, String> {
        if method == "agent.utility" {
            Self::start_utility(&hal_sdk::utility::Request::parse(&args)?)?;
            return Ok(String::new());
        }
        match Request::parse(method, &args) {
            Some(Ok(Request::Start { session, config })) => self.start(&session, &config),
            Some(Ok(Request::Command { session, command })) => self.command(&session, command)?,
            Some(Ok(Request::Stop { session })) => self.stop(&session),
            Some(Err(err)) => return Err(err),
            // `hal call local refresh`: ask the server for its models again.
            None if method == "refresh" || method == agent::DETECT => self.look(),
            None if method == agent::SET_ENABLED => match args.first().map(String::as_str) {
                Some("on") => self.set_enabled(true)?,
                Some("off") => self.set_enabled(false)?,
                _ => return Err("Say `on` or `off`.".into()),
            },
            // `hal call local prompt [<project folder>]`: what the model is
            // given, as JSON (`scripts/local-models/bench_provider.py` runs
            // it). Without a folder, as for a thread above every project (the
            // mini-agent's).
            None if method == "prompt" => {
                let projects = jobs::projects();
                let cwd = args.first().cloned();
                let setting = prompt::Setting {
                    project: cwd.as_deref().and_then(|c| jobs::project_of(c, &projects)),
                    cwd: cwd.unwrap_or_else(|| host::app_info().data_dir),
                    projects,
                    instructions: None,
                };
                let out = json::object([
                    ("system", json::string(&prompt::system(&setting))),
                    ("tools", tools::definitions()),
                    ("question", json::string(&prompt::question("{state}", "{text}"))),
                ]);
                return Ok(out.to_string());
            }
            // `hal call local set-default <model>`: the model threads use
            // when they name none (the "find the best model" thread ends so).
            None if method == "set-default" => {
                let id = args.first().map(|a| a.trim()).ok_or("set-default <model>")?;
                let served = self.served().unwrap_or_default();
                if !served.iter().any(|m| m == id) {
                    return Err(format!(
                        "The server doesn't list {id}; it has: {}.",
                        if served.is_empty() { "nothing yet".into() } else { served.join(", ") }
                    ));
                }
                self.set_default_model(id);
                return Ok(format!("Threads on local models now default to {id}."));
            }
            None if method == "escalate-to-parent" => {
                let thread = args.first().ok_or("escalate-to-parent <thread>")?;
                return escalate_to_parent(thread, caller);
            }
            None if method == "status" => {
                return Ok(match &self.status {
                    Some(Status::Ready(models)) => {
                        format!("Ready at {}: {}", Self::url(), models.join(", "))
                    }
                    Some(Status::Unavailable(why)) => why.clone(),
                    Some(Status::Looking) | None => "Looking…".into(),
                });
            }
            None => return Err(format!("There's no method `{method}`.")),
        }
        Ok(String::new())
    }
}

// ---- Settings › Providers › Local models ----------------------------------------------

impl Local {
    fn settings(&self, hl: Option<&str>) -> El {
        let url = Self::url();
        let confirm = Self::confirm();
        let hand_over = host::kv_get(HANDOVER_MODEL_KEY).unwrap_or_default();
        let providers = models::Providers::load();
        // Every provider's models but ours, by provider, Claude Code's
        // first with its default (there even before its list is in).
        let all = host::models();
        let others: Vec<ModelInfo> = all
            .into_iter()
            .filter(|m| m.value != "default" && providers.provider_id(&m.value) != Some(ID))
            .collect();
        let mut hand_over_rows = vec![
            choice(host::kv_get(HANDOVER_MODEL_KEY).is_none(), action("claude-model", ""))
                .child(text("Automatic").text_sm()),
        ];
        for group in models::by_provider(&others, &providers) {
            hand_over_rows.push(provider_heading(&group.name));
            hand_over_rows.extend(group.models.into_iter().map(|m| {
                choice(hand_over == m.value, action("claude-model", &m.value))
                    .child(text(m.display_name.clone()).text_sm())
            }));
        }
        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(10.)
            .child(settings_heading("Use local models", hl == Some("enabled")))
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(
                        choice(Self::off(), action("enabled", "off"))
                            .flex_1()
                            .child(text("Off").text_sm()),
                    )
                    .child(
                        choice(!Self::off(), action("enabled", "on"))
                            .flex_1()
                            .child(text("On").text_sm()),
                    ),
            )
            .when_some(self.refused.clone(), |d, why| {
                d.child(text(why).text_xs().text_color("warning"))
            })
            .child(settings_heading("Model server", hl == Some("server")))
            .child(note(
                "Run threads on small models served on this machine: Ollama, LM Studio, llama.cpp or \
                 an MLX server, at any OpenAI-compatible URL. They answer quick questions about \
                 your threads, files and issues without leaving the machine, and hand anything \
                 bigger to a bigger model.",
            ))
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(
                        div().flex_1().min_w_0().child(field(
                            text_input(URL_INPUT, format!("{url}  (type another, ↵ to use it)"))
                                .max_lines(1),
                        )),
                    )
                    .child(
                        primary_button("Use")
                            .when(self.url_draft.trim().is_empty(), |d| d.opacity(0.5))
                            .on_click("use-url"),
                    )
                    .when(url != DEFAULT_URL, |d| {
                        d.child(button("Ollama's").on_click("default-url"))
                    }),
            )
            .child(self.status_row(&url))
            .when(self.ollama.is_some() && server::local_address(&url).is_some(), |d| {
                d.child(Self::managed_row(hl == Some("managed")))
            })
            .when(self.ollama.is_some(), |d| d.child(Self::context_row(hl == Some("context"))))
            .when_some(self.served(), |d, served| d.child(self.default_row(&served, hl)))
            .child(Self::find_row(hl == Some("find")))
            .when(matches!(&self.status, Some(Status::Ready(m)) if !m.is_empty()), |d| {
                let props = props(&[("provider", ID), ("setting", hl.unwrap_or_default())]);
                let panel = Ref::panel(format!("{COMPOSER}/models")).as_string();
                d.child(div().h(6.)).child(mount(panel, "models", props).h_auto().flex_none())
            })
            .child(div().h(6.))
            .child(settings_heading("Handing over", hl == Some("escalation")))
            .child(note(
                "When a request needs real work (code changes, running things, a long \
                 investigation), the local model hands it to a bigger one: a new thread in the \
                 same folder, with the conversation and the reason, opens in its place.",
            ))
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(
                        choice(!confirm, action("escalate", "auto"))
                            .flex_1()
                            .child(text("At once").text_sm()),
                    )
                    .child(
                        choice(confirm, action("escalate", "confirm"))
                            .flex_1()
                            .child(text("Ask me first").text_sm()),
                    ),
            )
            .child(div().h(6.))
            .child(settings_heading("Model for hand-overs", hl == Some("claude-model")))
            .child(div().flex_col().gap(4.).children(hand_over_rows))
    }

    /// The models the server lists, once it has answered with some.
    fn served(&self) -> Option<Vec<String>> {
        match &self.status {
            Some(Status::Ready(ids)) if !ids.is_empty() => Some(ids.clone()),
            _ => None,
        }
    }

    /// Which served model threads (and the mini-agent) use when they name none.
    fn default_row(&self, served: &[String], hl: Option<&str>) -> El {
        let default = self.default_model();
        let rows = served.iter().map(|id| {
            choice(*id == default, action("default-model", id))
                .child(text(model(id, false).display_name).text_sm())
                .child(text(id.clone()).text_xs().text_color("text-muted"))
        });
        div()
            .flex_col()
            .gap(6.)
            .child(div().h(6.))
            .child(settings_heading("Default model", hl == Some("default-model")))
            .child(note(
                "What threads run on when they name no model, and what the mini-agent uses \
                 when it's set to automatic.",
            ))
            .child(div().flex_col().gap(4.).children(rows))
    }

    /// Start a thread that works out which model suits this machine best.
    /// What it does is in the tooltip, not on the page (asked by the user).
    fn find_row(highlighted: bool) -> El {
        let label = "Find the best model…";
        let find = if highlighted { primary_button(label) } else { button(label) };
        div().flex_row().child(find.on_click(FIND_BEST).tooltip(
            "Opens a thread that tests small models on this machine and makes the best one the \
             default. It asks before downloading.",
        ))
    }

    /// Who runs Ollama: Halicarnassus (started at launch and whenever it
    /// stops, stopped on quit) or the user.
    fn managed_row(highlighted: bool) -> El {
        let managed = Self::managed();
        div()
            .flex_col()
            .gap(6.)
            .child(text("Who runs Ollama").text_sm().text_color(if highlighted {
                "accent"
            } else {
                "text"
            }))
            .child(
                div()
                    .flex_row()
                    .gap(6.)
                    .child(
                        choice(managed, action("managed", "on"))
                            .flex_1()
                            .child(text("Halicarnassus runs it").text_sm()),
                    )
                    .child(
                        choice(!managed, action("managed", "off"))
                            .flex_1()
                            .child(text("I run it myself").text_sm()),
                    ),
            )
            .child(note(if managed {
                "Started when Halicarnassus starts and whenever nothing answers, stopped when \
                 you quit. Idle, it holds no model: one loads on first use and unloads after \
                 a few minutes."
            } else {
                "Start it yourself (Ollama's app, `ollama serve`), or with Start above until \
                 you stop it or quit Halicarnassus."
            }))
    }

    /// The context length for an Ollama we start: 8k, 16k or 32k, and a
    /// Restart when the one we started runs with another.
    fn context_row(highlighted: bool) -> El {
        let chosen = Self::context();
        let ours = process::is_running(server::SERVER);
        // An Ollama we started before this setting existed runs with
        // Ollama's own default.
        let running = ours.then(|| Self::running_context().unwrap_or(32768));
        let chip = |tokens: u32| {
            let on = tokens == chosen;
            div()
                .px(10.)
                .py(4.)
                .rounded(8.)
                .text_sm()
                .border_1()
                .border_color(if on { "accent" } else { "border" })
                .text_color(if on { "accent" } else { "text-muted" })
                .when(on, |d| d.bg("accent-soft"))
                .hover(|s| s.bg("surface-hover"))
                .on_click(action("context", tokens))
                .child(server::context_label(tokens))
        };
        let differs = running.is_some_and(|r| r != chosen);
        div()
            .flex_col()
            .gap(4.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .child(
                        text("Context when Halicarnassus starts Ollama")
                            .text_sm()
                            .text_color(if highlighted { "accent" } else { "text" })
                            .mr(6.),
                    )
                    .children(server::CONTEXTS.iter().map(|n| chip(*n)))
                    .child(div().flex_1())
                    .when(differs, |d| d.child(button("Restart").on_click(RESTART_SERVER))),
            )
            .child(note(&match running {
                Some(r) if differs => format!(
                    "It's running with {}: Restart to use {}.",
                    server::context_label(r),
                    server::context_label(chosen)
                ),
                _ => "How much conversation a model holds at once. Memory grows with it; our \
                      prompts are 2–4k tokens, so 16k leaves room, and long threads get \
                      compacted sooner. An Ollama you start yourself keeps its own setting."
                    .to_owned(),
            }))
    }

    fn status_row(&self, url: &str) -> El {
        let (glyph, color, said) = match &self.status {
            None if Self::off() => ("info", "text-muted", "Local models are off.".to_owned()),
            Some(Status::Looking) | None => ("refresh", "text-muted", format!("Looking at {url}…")),
            Some(Status::Ready(models)) => {
                let n = models.len();
                let count = if n == 1 { "1 model".to_owned() } else { format!("{n} models") };
                ("check", "success", format!("Ready at {url}: {count}"))
            }
            Some(Status::Unavailable(why)) => ("alert", "danger", why.clone()),
        };
        let ours = process::is_running(server::SERVER);
        let managed = Self::managed();
        // Offer to start Ollama when it's installed, nothing answers, and the
        // URL is on this Mac (managed, it starts by itself).
        let can_start = !managed
            && !ours
            && self.down
            && self.ollama.is_some()
            && server::local_address(url).is_some();
        let (glyph, color, said) = if self.starting.is_some() {
            ("refresh", "text-muted", format!("Starting Ollama at {url}…"))
        } else if self.retry.is_some() {
            ("refresh", "text-muted", "Ollama stopped; starting it again shortly…".to_owned())
        } else {
            (glyph, color, said)
        };
        let row = div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(icon(glyph).size(14.).text_color(color))
            .child(text(said).flex_1().min_w_0().text_sm())
            .when(can_start, |d| d.child(primary_button("Start Ollama").on_click(START_SERVER)))
            .when(ours && !managed, |d| d.child(button("Stop").on_click(STOP_SERVER)))
            .when(!matches!(self.status, Some(Status::Looking)) && self.starting.is_none(), |d| {
                d.child(button("Look again").on_click(LOOK))
            });
        let gave_up = managed && self.down && server::retry_delay(self.failures).is_none();
        let footnote = if gave_up {
            Some(
                "Ollama kept stopping right after it started, so Halicarnassus stopped starting \
                 it. Look again tries again.",
            )
        } else if managed && ours {
            Some(
                "Halicarnassus runs this Ollama: it starts it again if it stops, and stops it when you quit.",
            )
        } else if managed && matches!(self.status, Some(Status::Ready(_))) {
            Some(
                "This server wasn't started by Halicarnassus, so it's left alone. If it stops, \
                 Halicarnassus starts Ollama the next time it's needed.",
            )
        } else if ours {
            Some("Halicarnassus started this Ollama; it stops when you press Stop or quit the app.")
        } else if can_start {
            Some("Ollama is installed: Start runs it until you stop it or quit Halicarnassus.")
        } else {
            None
        };
        div()
            .flex_col()
            .gap(4.)
            .child(row)
            .when_some(footnote, |d, f| d.child(note(f)))
            .when_some(self.server_note.clone(), |d, n| {
                d.child(text(n).text_xs().text_color("danger"))
            })
    }
}

/// One of a row of options, ticked when `on` (as Settings draws its own).
fn choice(on: bool, act: String) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(10.)
        .px(10.)
        .py(8.)
        .rounded(8.)
        .border_1()
        .border_color(if on { "accent" } else { "border" })
        .when(on, |d| d.bg("accent-soft"))
        .hover(|s| s.bg("surface-hover"))
        .on_click(act)
        .child(icon("check").size(14.).text_color("accent").when(!on, |d| d.opacity(0.)))
}

/// A provider's name over its models in a list.
fn provider_heading(name: &str) -> El {
    div().pt(6.).text_xs().medium().text_color("text-muted").child(name.to_owned())
}

fn field(input: El) -> El {
    div()
        .px(10.)
        .py(8.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border-strong")
        .text_sm()
        .child(input)
}

/// Build the [`ProviderInfo`] reported to the host.
/// Echoes: the loop says when it reads each message, so one sent mid-turn
/// joins the transcript where the model took it in.
fn provider_info(
    off: bool,
    loading: bool,
    installed: Option<bool>,
    available: bool,
    fast_model: Option<String>,
    note: String,
    models: Vec<agent::Model>,
) -> ProviderInfo {
    ProviderInfo {
        model_prefixes: Vec::new(),
        loading,
        utility: Some(agent::Utility::Standalone),
        fast_model,
        name: NAME.into(),
        available,
        note,
        models,
        echoes: true,
        prepares: false,
        off,
        installed,
        imports_skills: false,
        cant_move: None,
        blurb: "Small models served on this device (Ollama, LM Studio…).".into(),
        install_url: Some("https://ollama.com".into()),
        icon: Some(ICON.into()),
        recap_bytes: Some(RECAP_BYTES),
        ..ProviderInfo::default()
    }
}

fn note(body: &str) -> El {
    text(body).text_xs().text_color("text-muted")
}

export_plugin!(Local);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utility_completion_reads_openai_compatible_text() {
        assert_eq!(
            utility_text(r#"{"choices":[{"message":{"content":"Sidebar layout"}}]}"#).as_deref(),
            Some("Sidebar layout")
        );
        assert_eq!(
            utility_text(r#"{"choices":[{"message":{"content":null,"tool_calls":[]}}]}"#),
            None
        );
    }

    #[test]
    fn threads_handing_escalations_to_their_parent_are_capped() {
        let mut threads = Vec::new();
        for n in 0..(TO_PARENT_KEPT + 3) {
            threads = remember_thread(threads, &n.to_string());
        }
        assert_eq!(threads.len(), TO_PARENT_KEPT);
        assert_eq!(threads.first().map(String::as_str), Some("3"));
        let again = remember_thread(threads, "10");
        assert_eq!(again.last().map(String::as_str), Some("10"));
        assert_eq!(again.iter().filter(|t| *t == "10").count(), 1);
    }

    #[test]
    fn models_get_readable_names() {
        let name = |id| model(id, false).display_name;
        let m = model("qwen3.5:4b-mtp-q4_K_M", true);
        assert_eq!(m.display_name, "Qwen3.5 4B MTP (Q4_K_M)");
        assert!(m.description.contains("default"));
        assert!(!model("qwen3.5:4b", false).description.contains("default"));
        assert_eq!(name("qwen3.5:4b"), "Qwen3.5 4B");
        assert_eq!(name("qwen3.5:4b-q8_0"), "Qwen3.5 4B (Q8_0)");
        assert_eq!(name("gemma4:e4b-it-qat"), "Gemma4 E4B IT QAT");
        assert_eq!(name("gemma4:e4b-nvfp4"), "Gemma4 E4B (NVFP4)");
        assert_eq!(name("gemma4:latest"), "Gemma4");
        // A multi-byte character right after a "q" mustn't panic.
        assert_eq!(name("x:qé-1b"), "X QÉ 1B");
        assert_eq!(name("llama"), "Llama");
    }

    #[test]
    fn the_default_model_is_the_setting_while_its_served() {
        let served = |ids: &[&str]| ids.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let models = served(&["gemma4:e4b", "qwen3.5:4b"]);
        assert_eq!(pick_default(&models, Some("qwen3.5:4b")).as_deref(), Some("qwen3.5:4b"));
        assert_eq!(pick_default(&models, Some("gone:1b")).as_deref(), Some("gemma4:e4b"));
        assert_eq!(pick_default(&models, None).as_deref(), Some("gemma4:e4b"));
        assert_eq!(pick_default(&[], Some("qwen3.5:4b")), None);
        let order: Vec<&String> = default_first(&models, Some("qwen3.5:4b"));
        assert_eq!(order, [&models[1], &models[0]]);
        assert_eq!(default_first(&models, None), [&models[0], &models[1]]);
    }

    #[test]
    fn the_clock_reads_local_time() {
        // 2026-11-24 16:31 UTC, six hours behind.
        assert_eq!(clock(1_795_537_860, -6 * 3600), "Tue 24 Nov 2026, 10:31");
    }

    #[test]
    fn provider_info_off_reports_unavailable_and_not_loading() {
        let off = provider_info(true, false, None, false, None, "Off.".into(), Vec::new());
        assert!(off.off);
        assert!(!off.loading);
        assert!(!off.available);
        assert!(off.models.is_empty());
        assert_eq!(off.installed, None);

        let ready = provider_info(
            false,
            false,
            Some(true),
            true,
            Some("gemma4:e4b".into()),
            String::new(),
            vec![model("gemma4:e4b", true)],
        );
        assert!(!ready.off);
        assert!(ready.available);
        assert_eq!(ready.installed, Some(true));
        assert_eq!(ready.models.len(), 1);
    }

    #[test]
    fn message_text_joins_blocks() {
        let content = [
            Value::parse(r#"{"type":"text","text":"a"}"#).unwrap(),
            Value::parse(r#"{"type":"image","source":{}}"#).unwrap(),
        ];
        assert_eq!(message_text(&content), "a\n\n(An image was attached, which you can't see.)");
    }
}
