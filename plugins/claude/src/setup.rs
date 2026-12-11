//! Running [`imports::Prep`] for sessions and probes: its helper processes
//! (trust check, links, cleanup), its control requests, what a session
//! holds back meanwhile, and replacing a session's process with one without
//! imports when the links can't be confirmed.

use super::*;
use hal_sdk::agent::TurnResult;
use imports::{Next, Prep};

/// Helper process ids: `imports-<n>`.
pub(super) const HELPER: &str = "imports-";
/// Timer: a session's prep took too long. Followed by the session id.
pub(super) const PREP_TIMEOUT: &str = "imports-timeout:";
/// How long a session's first messages wait for its prep, in milliseconds.
pub(super) const PREP_TIMEOUT_MS: u32 = 15_000;
/// Key value storage: the app's skills folder, as the last session got it
/// (probes pass it too, so its names are reserved).
pub(super) const SKILLS_DIR: &str = "skills-dir";
/// Key value storage: the last generated folder's number.
const LAST_DIR: &str = "imports-last";
/// Key value storage: the generated folders this plugin named and hasn't
/// removed yet (space separated). Only these are ever removed.
const MADE: &str = "imports-made";

/// Whose prep a helper or answer is for.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Owner {
    Session(String),
    Probe(String),
}

/// What a helper process is doing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Op {
    /// [`imports::TRUST_SCRIPT`]: then [`Prep::trust`].
    Trust,
    /// [`imports::LINK_SCRIPT`]: then [`Prep::linked`].
    Link,
    /// Removing old folders: nothing waits for it.
    Sweep,
}

/// The settings a session changes as it runs: its permission mode (as
/// the CLI names it), model and effort.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Live {
    pub mode: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}
persist!(Live { mode, model, effort });

impl Live {
    /// The session's flags with these settings.
    pub(super) fn args(&self, rest: Vec<String>) -> Vec<String> {
        let mut args = head(self);
        args.extend(rest);
        args
    }
}

/// How to start a session's process again without imports: what
/// [`Claude::start`] ran, less the generated plugin, with its settings as
/// they are by then.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Relaunch {
    pub live: Live,
    /// The launch preferences it started with: a changed setting (another
    /// account) applies to new sessions, not to this one's replacement.
    pub prefs: provider::Prefs,
    /// The flags after the settings ([`rest`]).
    pub rest: Vec<String>,
    pub cwd: String,
    pub env: Vec<(String, String)>,
}
persist!(Relaunch { live, prefs, rest, cwd, env });

impl Relaunch {
    /// The command that starts it.
    pub(super) fn command(&self) -> Vec<String> {
        provider::claude_command_with(&self.prefs, self.live.args(self.rest.clone()), None, None)
    }
}

/// A setup request's answer in a line the CLI wrote: its label and the
/// `response` object (`subtype`, `response` or `error`).
pub(super) fn imports_answer(line: &str) -> Option<(&'static str, Value)> {
    if !line.contains("\"imports-") {
        return None;
    }
    let msg = Value::parse(line)?;
    if msg.get("type")?.as_str()? != "control_response" {
        return None;
    }
    let response = msg.get("response")?;
    let label = imports::label(response.get("request_id")?.as_str()?)?;
    Some((label, response.clone()))
}

/// The answer to a session's `initialize`, which waits for its prep.
pub(super) fn is_initialize_answer(line: &str) -> bool {
    line.contains("\"initialize_")
        && Value::parse(line).is_some_and(|msg| {
            msg.get("type").and_then(Value::as_str) == Some("control_response")
                && msg
                    .get("response")
                    .and_then(|r| r.get("request_id"))
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.starts_with("initialize_"))
        })
}

/// A session's events as the app may see them: nothing of ours that isn't
/// verified, and in any `initialize` answer the prep's final commands (they
/// list the imported skills; an answer read late would otherwise put the
/// folder's commands back without them).
pub(super) fn filter_events(events: &mut [Event], prep: &Prep) {
    for event in events {
        match event {
            Event::SessionInfo { skills: names, .. } | Event::Skills { names } => {
                names.retain(|n| prep.offers(n));
            }
            Event::Initialized { commands, .. } => match &prep.commands {
                Some(own) if prep.done => commands.clone_from(own),
                _ => commands.retain(|c| prep.offers(&c.name)),
            },
            _ => {}
        }
    }
}

/// What a session releases once its prep is done: the events of the lines
/// it held back (its `initialize` answer), then its skills.
pub(super) fn released(deferred: &[String], prep: &Prep) -> Vec<Event> {
    let mut events: Vec<Event> = deferred.iter().flat_map(|l| protocol::parse_events(l)).collect();
    filter_events(&mut events, prep);
    if let Some(names) = &prep.skills {
        events.push(Event::Skills { names: names.clone() });
    }
    events
}

/// The generated folders named so far and not known to be gone, with their
/// tokens ([`MADE`]: `<name>:<token>`, space separated).
fn made() -> Vec<(String, String)> {
    parse_made(&host::kv_get(MADE).unwrap_or_default())
}

fn parse_made(saved: &str) -> Vec<(String, String)> {
    saved
        .split(' ')
        .filter_map(|entry| entry.split_once(':'))
        .filter(|(name, token)| imports::is_generation(name) && is_token(token))
        .map(|(name, token)| (name.to_owned(), token.to_owned()))
        .collect()
}

fn save_made(made: &[(String, String)]) {
    let entries: Vec<String> = made.iter().map(|(name, token)| format!("{name}:{token}")).collect();
    host::kv_set(MADE, Some(&entries.join(" ")));
}

/// A token as [`new_token`] makes them.
fn is_token(token: &str) -> bool {
    token.len() == 16 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A new random token for a generated folder (`.hal-owner`).
fn new_token() -> String {
    use std::hash::BuildHasher;
    let random = std::collections::hash_map::RandomState::new().hash_one(0_u8);
    format!("{random:016x}")
}

/// A turn stopped before it started.
pub(super) fn interrupted() -> Event {
    Event::Result(TurnResult {
        is_error: true,
        subtype: "error_during_execution".into(),
        ..TurnResult::default()
    })
}

impl Sess {
    /// Its first messages wait: the prep isn't done, or the process is
    /// being replaced.
    pub(super) fn waiting(&self) -> bool {
        self.restarting || self.prep.as_ref().is_some_and(|p| !p.done)
    }

    /// Keep `message` until the prep is done, if it's waiting.
    pub(super) fn hold(&mut self, message: Value) -> Result<(), Value> {
        if !self.waiting() {
            return Err(message);
        }
        self.held.push(message);
        Ok(())
    }

    /// Its process exited: whether that's the one being replaced (once:
    /// the replacement's own exit is an exit).
    pub(super) fn take_restart(&mut self) -> bool {
        std::mem::take(&mut self.restarting)
    }

    /// A setting changed: the replacement starts with it. `true` while the
    /// process is being replaced, so the old one isn't told.
    pub(super) fn change(&mut self, change: impl FnOnce(&mut Live)) -> bool {
        if let Some(relaunch) = &mut self.relaunch {
            change(&mut relaunch.live);
        }
        self.restarting
    }

    /// Released: what's needed only to replace the process or to finish
    /// the prep goes.
    pub(super) fn released(&mut self, initialized: bool) {
        if self.restarting {
            return;
        }
        self.relaunch = None;
        if let Some(prep) = &mut self.prep {
            prep.trim(initialized);
        }
    }

    /// Stop pressed while messages wait: they're dropped, and the turn
    /// they'd have started ends, interrupted. `false` if none waited.
    pub(super) fn drop_held(&mut self) -> bool {
        self.waiting() && !std::mem::take(&mut self.held).is_empty()
    }
}

impl Claude {
    /// A setting of session `id` changed ([`Sess::change`]).
    pub(super) fn change(&mut self, id: &str, change: impl FnOnce(&mut Live)) -> bool {
        let Some(sess) = self.sessions.get_mut(id).filter(|s| s.relaunch.is_some()) else {
            return false;
        };
        let held = sess.change(change);
        self.save();
        held
    }

    /// A new generated plugin folder, `<kind><second>-<n>` (`s` for
    /// sessions, `p` for probes), and its token, if the app's data folder is
    /// known. The launch script makes it only if nothing is there, and
    /// writes the token in it: only then is it ours to remove.
    pub(super) fn imports_dir(&mut self, kind: char) -> Option<(String, String)> {
        let base = self.imports_base.clone()?;
        let n = host::kv_get(LAST_DIR).and_then(|n| n.parse::<u64>().ok()).unwrap_or(0) + 1;
        host::kv_set(LAST_DIR, Some(&n.to_string()));
        let name = format!("{kind}{}-{n}", host::now());
        let token = new_token();
        let mut made = made();
        made.push((name.clone(), token.clone()));
        save_made(&made);
        Some((format!("{base}/{name}"), token))
    }

    /// Start a session's prep, after its `initialize`: the baseline, and
    /// the trust check.
    pub(super) fn start_prep(
        &mut self,
        id: &str,
        prefs: &provider::Prefs,
        env: &[(String, String)],
        ask: bool,
    ) {
        let reload = object([("subtype", Value::String("reload_plugins".into()))]);
        if let Err(err) = self.control(id, imports::BASE, reload) {
            host::log(&format!("[claude] imported skills for {id}: {err}"));
            return self.prep_failed(&Owner::Session(id.to_owned()));
        }
        if ask {
            self.ask_trust(&Owner::Session(id.to_owned()), prefs, env);
        }
    }

    /// Ask whether Claude trusts the folder the skills were found for
    /// ([`Prep::expect`], [`imports::TRUST_SCRIPT`]).
    pub(super) fn ask_trust(
        &mut self,
        owner: &Owner,
        prefs: &provider::Prefs,
        env: &[(String, String)],
    ) {
        let expect = self.prep_mut(owner).map(|p| p.expect.clone()).unwrap_or_default();
        let mut spawn =
            Spawn::new(provider::trust_command(prefs, &expect)).cwd(&hal_sdk::process::temp_dir());
        for (k, v) in env {
            spawn = spawn.env(k, v);
        }
        if let Err(err) = self.run_helper(Some(owner.clone()), Op::Trust, &spawn) {
            host::log(&format!("[claude] trust check: {err}"));
            self.prep_step(owner, |p| p.trust(None));
        }
    }

    fn run_helper(&mut self, owner: Option<Owner>, op: Op, spawn: &Spawn) -> Result<(), String> {
        self.helper_seq += 1;
        let id = format!("{HELPER}{}", self.helper_seq);
        spawn.start(&id)?;
        self.helpers.insert(id, (owner, op));
        Ok(())
    }

    fn script(script: &str, args: impl IntoIterator<Item = String>) -> Spawn {
        let mut cmd =
            vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned(), "sh".to_owned()];
        cmd.extend(args);
        Spawn::new(cmd).cwd(&hal_sdk::process::temp_dir())
    }

    fn prep_mut(&mut self, owner: &Owner) -> Option<&mut Prep> {
        match owner {
            Owner::Session(id) => self.sessions.get_mut(id)?.prep.as_mut(),
            Owner::Probe(id) => self.discovery.probes.get_mut(id)?.prep.as_mut(),
        }
    }

    /// Advance `owner`'s prep with `step`, and do what it says next.
    fn prep_step(&mut self, owner: &Owner, step: impl FnOnce(&mut Prep) -> Next) {
        let Some(prep) = self.prep_mut(owner) else { return };
        let next = step(prep);
        if let Some(why) = prep.why.take() {
            host::log(&format!("[claude] no imported skills: {why}"));
        }
        self.prep_next(owner, next);
    }

    fn prep_failed(&mut self, owner: &Owner) {
        self.prep_step(owner, Prep::fail);
    }

    fn prep_next(&mut self, owner: &Owner, next: Next) {
        match next {
            Next::Wait => {}
            Next::Link(pairs) => {
                let Some((dir, token)) =
                    self.prep_mut(owner).map(|p| (p.dir.clone(), p.token.clone()))
                else {
                    return;
                };
                let args =
                    [dir, token].into_iter().chain(pairs.into_iter().flat_map(|(n, p)| [n, p]));
                let spawn = Self::script(imports::LINK_SCRIPT, args);
                if let Err(err) = self.run_helper(Some(owner.clone()), Op::Link, &spawn) {
                    host::log(&format!("[claude] linking imported skills: {err}"));
                    self.prep_step(owner, |p| p.linked(false));
                }
            }
            Next::List => self.list(owner),
            Next::Finish => self.prep_finished(owner),
            Next::Restart => self.restart(owner),
        }
        if matches!(owner, Owner::Session(_)) {
            self.save();
        }
    }

    /// Ask the process to list its plugins' commands, then its skills.
    fn list(&mut self, owner: &Owner) {
        let request = |subtype: &str| object([("subtype", Value::String(subtype.into()))]);
        let sent = match owner {
            Owner::Session(id) => self
                .control(id, imports::LIST, request("reload_plugins"))
                .and_then(|()| self.control(id, imports::SKILLS, request("reload_skills"))),
            Owner::Probe(id) => {
                write(id, &protocol::control_request(imports::LIST, request("reload_plugins")))
                    .and_then(|()| {
                        write(
                            id,
                            &protocol::control_request(imports::SKILLS, request("reload_skills")),
                        )
                    })
            }
        };
        if let Err(err) = sent {
            host::log(&format!("[claude] listing imported skills: {err}"));
            self.prep_failed(owner);
        }
    }

    /// The process answered a setup request.
    pub(super) fn prep_answer(&mut self, owner: &Owner, label: &str, response: &Value) {
        let null = Value::Null;
        let payload = response.get("response").unwrap_or(&null);
        if response.get("subtype").and_then(Value::as_str) != Some("success") {
            let error = response.get("error").and_then(Value::as_str).unwrap_or("refused");
            host::log(&format!("[claude] imported skills: {label}: {error}"));
            return self.prep_failed(owner);
        }
        self.prep_step(owner, |prep| match label {
            imports::BASE => prep.baseline(payload),
            imports::LIST => prep.listed(payload),
            imports::SKILLS => prep.skills(payload),
            _ => Next::Wait,
        });
    }

    /// The prep is done (or failed with nothing linked): release what
    /// waited for it.
    fn prep_finished(&mut self, owner: &Owner) {
        match owner {
            Owner::Probe(id) => {
                if let Some(probe) = self.discovery.probes.get_mut(id) {
                    probe.prep_done(id);
                }
                self.probe_output(id);
            }
            Owner::Session(id) => self.release(id),
        }
    }

    /// A session's prep is done: its `initialize` answer (with the final
    /// commands), its skills, then the messages that waited.
    fn release(&mut self, id: &str) {
        let Some(sess) = self.sessions.get_mut(id) else { return };
        let deferred = std::mem::take(&mut sess.deferred);
        let held = std::mem::take(&mut sess.held);
        let events = sess.prep.as_ref().map(|p| released(&deferred, p)).unwrap_or_default();
        sess.released(events.iter().any(|e| matches!(e, Event::Initialized { .. })));
        let account = sess.account.clone();
        for event in &events {
            if let Event::Initialized { models, version, .. } = event {
                self.remember_catalog(&account, models.clone(), version.clone());
            }
        }
        emit(id, &events);
        for message in held {
            if let Err(err) = write(id, &message) {
                host::log(&format!("[claude] a held message for {id}: {err}"));
            }
        }
        self.save();
    }

    /// Links may be loaded that couldn't be confirmed. A probe just ends
    /// (lists nothing); a session's process is stopped and started again
    /// without imports, and what waited goes to the new one. That happens
    /// only on its exit event ([`Claude::relaunch`]), even if it has
    /// exited already: that event is still to come, and must not be taken
    /// for the new process's.
    fn restart(&mut self, owner: &Owner) {
        match owner {
            Owner::Probe(id) => self.finish_probe(id),
            Owner::Session(id) => {
                let Some(sess) = self.sessions.get_mut(id) else { return };
                sess.restarting = true;
                sess.deferred.clear();
                self.save();
                process::kill(id);
            }
        }
    }

    /// The process being replaced has exited (its exit event): start it
    /// again, without imports, with its settings as they are now. `false`
    /// if the session isn't being replaced.
    pub(super) fn relaunch(&mut self, id: &str) -> bool {
        let Some(sess) = self.sessions.get_mut(id) else { return false };
        if !sess.take_restart() {
            return false;
        }
        sess.offset = 0;
        sess.next_request = 0;
        sess.deferred.clear();
        let relaunch = sess.relaunch.clone();
        self.lines.remove(id);
        crate::state::clear_offset(id);
        process::forget(id);
        let started = relaunch.ok_or_else(|| "nothing to start".to_owned()).and_then(|r| {
            let mut spawn = Spawn::new(r.command()).cwd(&r.cwd);
            for (k, v) in &r.env {
                spawn = spawn.env(k, v);
            }
            spawn.start(id)
        });
        if let Err(err) = started {
            host::log(&format!("[claude] {id} couldn't start again without imports: {err}"));
            if let Some(sess) = self.sessions.get_mut(id) {
                sess.held.clear();
            }
            self.save();
            emit(id, &[Event::Exited { code: None }]);
            return true;
        }
        host::log(&format!("[claude] {id} started again without imported skills"));
        let init = object([("subtype", Value::String("initialize".into()))]);
        if let Err(err) = self.control(id, "initialize", init) {
            host::log(&format!("[claude] {id}: {err}"));
        }
        if let Some(pid) = host::process_pid(id).and_then(|p| i32::try_from(p).ok()) {
            emit(id, &[Event::ProcessStarted { pid }]);
        }
        self.release(id);
        true
    }

    /// A session's prep took too long.
    pub(super) fn prep_timed_out(&mut self, id: &str) {
        let owner = Owner::Session(id.to_owned());
        if self.prep_mut(&owner).is_some_and(|p| !p.done) {
            host::log(&format!("[claude] imported skills for {id} took too long"));
            self.prep_failed(&owner);
        }
    }

    /// A helper process ended. `false` if it isn't one.
    pub(super) fn helper_exited(&mut self, id: &str, code: Option<i32>) -> bool {
        if !id.starts_with(HELPER) {
            return false;
        }
        let helper = self.helpers.remove(id);
        let output = match helper {
            Some((Some(_), Op::Trust) | (None, Op::Sweep)) => {
                process::Output::new(id).read_string()
            }
            _ => String::new(),
        };
        if matches!(helper, Some((_, Op::Sweep))) {
            // Forgotten only once it's gone (or was never ours): what
            // couldn't be removed is tried again next time.
            let done = imports::swept(&output);
            let made = made();
            let left: Vec<_> = made.iter().filter(|m| !done.contains(m)).cloned().collect();
            if left.len() != made.len() {
                save_made(&left);
            }
        }
        process::forget(id);
        let Some((Some(owner), op)) = helper else { return true };
        match op {
            Op::Trust => {
                let expect = self.prep_mut(&owner).map(|p| p.expect.clone()).unwrap_or_default();
                let (bound, why) = imports::decide_trust(&output, &expect);
                let verdict = if bound.is_some() { "pass" } else { "don't pass" };
                host::log(&format!("[claude] repository skills {verdict}: {why}"));
                self.prep_step(&owner, |p| p.trust(bound));
            }
            Op::Link => self.prep_step(&owner, |p| p.linked(code == Some(0))),
            Op::Sweep => {}
        }
        true
    }

    /// Remove the generated folders this plugin made that nothing uses any
    /// more; each is forgotten once the sweep says it's gone.
    pub(super) fn sweep_imports(&mut self) {
        let Some(base) = self.imports_base.clone() else { return };
        let used: Vec<&str> = self
            .sessions
            .values()
            .filter_map(|s| s.prep.as_ref())
            .chain(self.discovery.probes.values().filter_map(|p| p.prep.as_ref()))
            .filter_map(|p| p.dir.rsplit_once('/').map(|(_, name)| name))
            .collect();
        let gone = made().into_iter().filter(|(name, _)| !used.contains(&name.as_str()));
        let mut args = vec![base];
        args.extend(gone.flat_map(|(name, token)| [name, token]));
        if args.len() == 1 {
            return;
        }
        let spawn = Self::script(imports::SWEEP_SCRIPT, args);
        if let Err(err) = self.run_helper(None, Op::Sweep, &spawn) {
            host::log(&format!("[claude] removing old imported skills: {err}"));
        }
    }

    /// Before a fresh instance reads anything: an earlier one's helpers are
    /// stopped (nothing knows what they were for), and new ones numbered
    /// after them.
    pub(super) fn forget_helpers(&mut self) {
        for p in process::list() {
            if let Some(n) = p.id.strip_prefix(HELPER).and_then(|n| n.parse::<u64>().ok()) {
                self.helper_seq = self.helper_seq.max(n);
                process::kill(&p.id);
                process::forget(&p.id);
            }
        }
    }

    /// After a reload: the helpers from before are gone, so a prep that was
    /// under way fails (restarting the process if links may be loaded).
    pub(super) fn resume_preps(&mut self) {
        let waiting: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.prep.as_ref().is_some_and(|p| !p.done))
            .map(|(id, _)| id.clone())
            .collect();
        for id in waiting {
            self.prep_failed(&Owner::Session(id));
        }
        self.sweep_imports();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::agent::{CommandInfo, ImportedSkill, ImportedSkills};

    fn command(name: &str) -> CommandInfo {
        CommandInfo { name: name.into(), ..CommandInfo::default() }
    }

    /// A prep that verified `hal-imported:notes`.
    fn done() -> Prep {
        Prep {
            dir: "/tmp/gen/s1-1".into(),
            imports: ImportedSkills {
                skills: vec![ImportedSkill { name: "notes".into(), ..ImportedSkill::default() }],
                ..ImportedSkills::default()
            },
            verified: vec!["hal-imported:notes".into()],
            commands: Some(vec![command("dup"), command("hal-imported:notes")]),
            skills: Some(vec!["dup".into(), "hal-imported:notes".into()]),
            done: true,
            ..Prep::default()
        }
    }

    const INIT: &str = r#"{"type":"control_response","response":{"subtype":"success","request_id":"initialize_0","response":{"models":[{"value":"opus","displayName":"Opus"}],"commands":[{"name":"dup"},{"name":"hal-imported:evil"}]}}}"#;

    fn commands(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .find_map(|e| match e {
                Event::Initialized { commands, .. } => {
                    Some(commands.iter().map(|c| c.name.clone()).collect())
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    #[test]
    fn sends_wait_for_the_prep_and_stop_drops_them() {
        let mut sess = Sess { prep: Some(Prep::default()), ..Sess::default() };
        let message = Value::String("hello".into());
        assert_eq!(sess.hold(message.clone()), Ok(()));
        assert_eq!(sess.held.len(), 1);
        assert!(sess.drop_held(), "Stop drops it and ends the turn");
        assert!(sess.held.is_empty() && !sess.drop_held(), "nothing more to drop");
        // Done: sent at once, and Stop goes to the CLI.
        sess.prep = Some(done());
        assert_eq!(sess.hold(message.clone()), Err(message.clone()));
        // Being replaced: waits again.
        sess.restarting = true;
        assert_eq!(sess.hold(message), Ok(()));
        // No imports: never waits.
        assert!(Sess::default().hold(Value::Null).is_err());
    }

    #[test]
    fn the_released_initialize_answer_lists_the_final_commands_then_the_skills() {
        let events = released(&[INIT.to_owned()], &done());
        assert_eq!(commands(&events), ["dup", "hal-imported:notes"]);
        assert!(matches!(events.last(), Some(Event::Skills { names }) if names.len() == 2));
    }

    #[test]
    fn a_failed_prep_releases_its_answer_without_anything_of_ours() {
        // A conflicting plugin named like ours: rejected, and never offered.
        let mut failed = Prep { done: true, ..Prep::default() };
        let events = released(&[INIT.to_owned()], &failed);
        assert_eq!(commands(&events), ["dup"]);
        assert!(!events.iter().any(|e| matches!(e, Event::Skills { .. })));
        failed.done = false;
        let mut events = vec![
            Event::SessionInfo {
                session_id: "s".into(),
                cwd: None,
                model: None,
                permission_mode: None,
                skills: vec!["dup".into(), "hal-imported:evil".into()],
            },
            Event::Skills { names: vec!["hal-imported:evil".into()] },
        ];
        filter_events(&mut events, &failed);
        assert!(matches!(&events[0], Event::SessionInfo { skills, .. } if skills == &["dup"]));
        assert!(matches!(&events[1], Event::Skills { names } if names.is_empty()));
    }

    #[test]
    fn a_late_initialize_answer_gets_the_final_commands() {
        let mut events = protocol::parse_events(INIT);
        filter_events(&mut events, &done());
        assert_eq!(commands(&events), ["dup", "hal-imported:notes"]);
    }

    #[test]
    fn setup_answers_and_the_initialize_answer_are_told_apart() {
        let base = r#"{"type":"control_response","response":{"subtype":"success","request_id":"imports-base_1","response":{}}}"#;
        assert_eq!(imports_answer(base).map(|a| a.0), Some(imports::BASE));
        assert!(imports_answer(INIT).is_none() && is_initialize_answer(INIT));
        assert!(!is_initialize_answer(base));
    }

    fn relaunch() -> Relaunch {
        Relaunch {
            live: Live {
                mode: "bypassPermissions".into(),
                model: Some("opus".into()),
                effort: None,
            },
            prefs: provider::Prefs { config_dir: "/tmp/example-profile".into(), cache_1h: true },
            rest: vec!["--resume".into(), "abc".into()],
            cwd: "/tmp/example-app".into(),
            env: vec![("A".into(), "b".into())],
        }
    }

    fn value_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        let at = args.iter().position(|a| a == flag)?;
        args.get(at + 1).map(String::as_str)
    }

    #[test]
    fn the_replacement_starts_with_the_settings_as_they_are_by_then() {
        let mut sess =
            Sess { prep: Some(Prep::default()), relaunch: Some(relaunch()), ..Sess::default() };
        // Before the restart: the old process is told too.
        assert!(!sess.change(|l| l.mode = "plan".into()));
        // While it's being replaced: only the replacement gets it.
        sess.restarting = true;
        assert!(sess.change(|l| l.model = Some("sonnet".into())));
        assert!(sess.change(|l| l.effort = Some("high".into())));
        let r = sess.relaunch.as_ref().unwrap();
        let args = r.live.args(r.rest.clone());
        assert_eq!(value_after(&args, "--permission-mode"), Some("plan"));
        assert_eq!(value_after(&args, "--model"), Some("sonnet"));
        assert_eq!(value_after(&args, "--effort"), Some("high"));
        assert_eq!(value_after(&args, "--resume"), Some("abc"));
        assert_eq!(args.iter().filter(|a| *a == "--permission-mode").count(), 1);
        // Effort cleared: no flag.
        assert!(sess.change(|l| l.effort = None));
        let r = sess.relaunch.as_ref().unwrap();
        assert!(!r.live.args(Vec::new()).contains(&"--effort".to_owned()));
        // Without a relaunch (no imports), nothing waits.
        assert!(!Sess::default().change(|l| l.mode = "plan".into()));
    }

    #[test]
    fn the_old_exit_is_taken_once_and_the_replacements_ends_it() {
        // Its last output asks for a restart, and its exit comes with it:
        // the restart waits for that exit, which is taken for the old
        // process only.
        let mut sess =
            Sess { prep: Some(Prep::default()), relaunch: Some(relaunch()), ..Sess::default() };
        sess.restarting = true;
        assert!(sess.waiting(), "messages wait for the replacement");
        assert!(sess.take_restart(), "the old process's exit starts the replacement");
        assert!(!sess.take_restart(), "the replacement's exit is an exit");
    }

    #[test]
    fn a_released_session_keeps_little() {
        let mut big = done();
        big.imports.skills = (0..256)
            .map(|i| ImportedSkill {
                name: format!("skill{i}"),
                description: "d".repeat(1000),
                path: format!("/tmp/example-app/.agents/skills/skill{i}"),
                ..ImportedSkill::default()
            })
            .collect();
        big.reserved = Some((0..500).map(|i| format!("command{i}")).collect());
        let mut sess = Sess { prep: Some(big), relaunch: Some(relaunch()), ..Sess::default() };
        // Still being replaced: everything stays.
        sess.restarting = true;
        sess.released(true);
        assert!(sess.relaunch.is_some());
        sess.restarting = false;
        sess.released(false);
        let size = sess.to_json().to_string().len();
        assert!(size < 1024, "{size} bytes");
        assert!(sess.relaunch.is_none());
        let prep = sess.prep.as_ref().unwrap();
        assert!(prep.done && prep.offers("hal-imported:notes") && prep.commands.is_some());
        // Its initialize answer seen: the final commands go too.
        sess.released(true);
        assert!(sess.prep.as_ref().unwrap().commands.is_none());
    }

    #[test]
    fn the_replacement_keeps_the_account_it_started_with() {
        // The profile setting changes while the first message waits; the
        // replacement still starts in the session's own config folder, so
        // the held message goes to the same account.
        let r = relaunch();
        let cmd = r.command();
        assert_eq!(&cmd[4..6], ["/tmp/example-profile", "on"]);
        assert_eq!(cmd[6..9], ["", "", ""], "no generated plugin");
        assert_eq!(value_after(&cmd, "--model"), Some("opus"));
    }

    #[test]
    fn cleanup_records_go_only_once_the_sweep_says_so() {
        let made = parse_made("s1-1:0123456789abcdef bad p2-2:fedcba9876543210 s3-3:short");
        assert_eq!(made.len(), 2, "malformed entries are dropped");
        let done = imports::swept("DONE s1-1 0123456789abcdef\nrm: failed\n");
        let left: Vec<_> = made.iter().filter(|m| !done.contains(m)).collect();
        assert_eq!(left, [&("p2-2".to_owned(), "fedcba9876543210".to_owned())]);
        assert!(is_token(&new_token()) && new_token() != new_token());
    }

    #[test]
    fn a_relaunch_reads_back_as_saved() {
        let sess = Sess {
            relaunch: Some(relaunch()),
            restarting: true,
            held: vec![Value::String("hello".into())],
            ..Sess::default()
        };
        let back = <Sess as hal_sdk::json::Persist>::from_json(&sess.to_json()).unwrap();
        assert_eq!(back.relaunch, sess.relaunch);
        assert!(back.restarting && back.held.len() == 1);
    }
}
