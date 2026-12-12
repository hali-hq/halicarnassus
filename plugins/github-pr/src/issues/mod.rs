//! GitHub issues: the `issue-*` call methods agents use, and the Issues
//! views (a pane beside the pull requests list on the Mac, a project panel
//! on the phone).
//!
//! Every method that talks to GitHub starts an operation ([`optable`]) and
//! answers `hal-pending/1 issue-result <id>`; `issue-result <id>` reads what
//! GitHub confirmed. Writes name their own operation id (`--op`) and are
//! checked first, all before anything is sent:
//!
//! - the target ([`target`]): the caller's own checkout, the repository its
//!   clone configures (`git config hal.issues-repo owner/repo`), and an
//!   `origin` that is that repository;
//! - private terms ([`terms`]), fail-closed, over every field sent;
//! - claims ([`claims`]), kept here per thread.
//!
//! Each operation runs as a queue of `gh` steps ([`ops`]). Reads ([`model`])
//! use GraphQL, which lists issues without pull requests and gives blockers
//! with their states; they follow pages up to a cap. Every answer's headers
//! are read ([`api`]): when GitHub asks to wait, no request goes out until
//! then, and calls say so. A write that ends without GitHub's answer is
//! `unknown`, never retried, and settled by reading GitHub ([`settle`]).

use std::collections::{HashMap, HashSet};

use hal_sdk::{
    json::{Persist, Value},
    process::{self, Output, Spawn},
    *,
};

mod api;
mod claims;
mod cli;
mod mentions;
mod model;
mod old_tasks;
mod ops;
mod optable;
pub(crate) mod pane;
mod phone;
mod ready;
mod settle;
mod target;
mod terms;
pub(crate) mod view;

pub(crate) use model::Repo;

use api::Answer;
use claims::{Claims, Finished};
use cli::{Args, Shape};
use model::Issue;
use ops::{Effect, For, Next, Run, What};
use optable::{Begin, Ops, Request, Status};

/// The Mac's pane.
pub(crate) const PANEL: &str = "issues";
/// The phone's project panel.
pub(crate) const PHONE_PANEL: &str = "phone-issues";
/// Process ids of issue runs: this, then a number.
const PROC: &str = "iss-";
/// Timer tokens that give up on a run: this, then its process id.
const TIMEOUT: &str = "iss-timeout:";
/// A step `gh` hasn't answered in this long is given up (ms).
const STEP_TIMEOUT_MS: u32 = 90_000;
/// An issue read longer ago than this is read again when it's drawn.
pub(crate) const STALE_SECS: u64 = 60;
/// A whole list costs up to ten GraphQL pages, so it's read again on its
/// own only this often; `r`, the pane getting the keyboard and our own
/// writes read it sooner.
pub(crate) const LIST_STALE_SECS: u64 = 600;

pub(crate) use cli::{SKILL, SKILL_DESCRIPTION, SKILL_NAME};

/// A repository's issue list as the views show it.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    pub(crate) issues: Vec<Issue>,
    pub(crate) total: u64,
    pub(crate) complete: bool,
    /// When it was last read, or tried (0: never).
    pub(crate) fetched: u64,
    /// When a read last worked: what it shows is from then.
    pub(crate) read_at: u64,
    pub(crate) reading: bool,
    /// The last read failed: why (the issues are older).
    pub(crate) error: Option<String>,
}

/// Maximum issue detail entries kept in memory (`Issues::shown`).
pub(crate) const MAX_SHOWN: usize = 32;

/// An issue as its detail view shows it.
#[derive(Debug, Default)]
pub(crate) struct Shown {
    pub(crate) issue: Option<Issue>,
    pub(crate) fetched: u64,
    /// When a read last worked.
    pub(crate) read_at: u64,
    pub(crate) reading: bool,
    pub(crate) error: Option<String>,
}

/// How a run ended.
enum End {
    Ok,
    Failed(String),
    /// A write that may or may not have landed.
    Unknown(String),
}

/// A run waiting on a `gh` process: the run, what the step's answer means,
/// and whether the step writes.
struct Waiting {
    run: Run,
    what: What,
    writes: bool,
}

#[derive(Default)]
pub(crate) struct Issues {
    ops: Ops,
    /// By process id.
    runs: HashMap<String, Waiting>,
    next_proc: u64,
    /// Loaded in [`Issues::init`]; changed only through [`Issues::claims_mut`].
    pub(crate) claims: Claims,
    /// The claims changed since they were last saved.
    claims_dirty: bool,
    /// GitHub asked us to wait until then (Unix seconds).
    wait_until: u64,
    /// Issues (`owner/repo#n`) a claim, unclaim or close is changing now.
    busy: HashSet<String>,
    /// Issues whose `in progress` label a reconcile run is setting now.
    labelling: HashSet<String>,
    /// Unknown operations being checked now.
    settling: HashSet<String>,
    /// By `(repo, state)`, state `OPEN` or `CLOSED`.
    pub(crate) lists: HashMap<(Repo, String), Listing>,
    /// By `owner/repo#n`.
    pub(crate) shown: HashMap<String, Shown>,
    /// Per view: what it shows.
    pub(crate) views: HashMap<u64, view::Ui>,
    /// An issue `open-issue` asked for before an Issues pane was there to
    /// show it: the next pane that draws opens it.
    /// When it was asked for, so one no pane showed doesn't open later.
    pub(crate) pending_open: Option<(u64, u64, Option<Repo>)>,
    /// By folder: the repository its clone configures for issues
    /// (`hal.issues-repo`), read once.
    configured: HashMap<String, Option<Repo>>,
    /// What's offered to `@`-mention now: the folder, its repository and
    /// when its list was read (None: nothing).
    pub(crate) offered: Option<(String, Repo, u64)>,
}

fn read(path: &str) -> Result<Vec<u8>, String> {
    host::read_file(path)
}

/// Whether `path` is a file `gh` can upload: checked before anything starts,
/// so a typo is a refusal, not a write whose outcome is unknown.
fn attachable(path: &str) -> Result<(), String> {
    let (dir, name) =
        path.rsplit_once('/').ok_or_else(|| format!("--file takes an absolute path: {path}"))?;
    let entries = host::read_folder(if dir.is_empty() { "/" } else { dir })
        .map_err(|e| format!("Can't attach {path}: {e}. Nothing was sent."))?;
    match entries.iter().find(|e| e.name == name) {
        Some(e) if !e.is_dir => Ok(()),
        Some(_) => Err(format!("Can't attach {path}: it's a folder. Nothing was sent.")),
        None => Err(format!("Can't attach {path}: there's no such file. Nothing was sent.")),
    }
}

/// Whether the plugin may read files (the checkout's git config and
/// private-terms list), and what to do if it may not.
fn files_readable() -> Result<(), String> {
    match host::capability("read-files") {
        CapabilityState::Allowed => Ok(()),
        CapabilityState::Waiting | CapabilityState::Unasked => {
            Err("Pull requests may not read files yet, so they can't tell which repository this \
             checkout writes to: allow it when the app asks (Settings › Plugins). Nothing was sent."
                .into())
        }
        _ => Err(format!(
            "Pull requests may not read files, so they can't tell which repository this checkout \
             writes to. Allow it in Settings › Plugins (or `hal grant {} read-files`). Nothing \
             was sent.",
            crate::ID
        )),
    }
}

impl Issues {
    pub(crate) fn init(&mut self) {
        self.init_with(host::kv_get, host::kv_set, host::now);
    }

    fn init_with(
        &mut self,
        mut kv_get: impl FnMut(&str) -> Option<String>,
        mut kv_set: impl FnMut(&str, Option<&str>),
        now: impl FnOnce() -> u64,
    ) {
        // Before anything can save them: a save of claims never loaded would
        // wipe the stored ones.
        self.claims = kv_get(claims::KV_KEY)
            .and_then(|s| Value::parse(&s))
            .and_then(|v| Claims::from_json(&v))
            .unwrap_or_default();
        if let Some(saved) = kv_get(optable::KV_KEY).and_then(|s| Value::parse(&s)) {
            let (ops, changed) = Ops::from_json(&saved, now());
            self.ops = ops;
            if changed {
                kv_set(optable::KV_KEY, Some(&self.ops.to_json().to_string()));
            }
        }
    }

    fn save_ops(&self) {
        host::kv_set(optable::KV_KEY, Some(&self.ops.to_json().to_string()));
    }

    /// The claims, to change: they're saved by the next [`Issues::save_claims`].
    fn claims_mut(&mut self) -> &mut Claims {
        self.claims_dirty = true;
        &mut self.claims
    }

    /// Save the claims if they changed.
    fn save_claims(&mut self) {
        if std::mem::take(&mut self.claims_dirty) {
            host::kv_set(claims::KV_KEY, Some(&self.claims.to_json().to_string()));
        }
    }

    /// Seconds GitHub still wants us to wait, if any.
    pub(crate) fn waiting(&self, now: u64) -> Option<u64> {
        (self.wait_until > now).then(|| self.wait_until - now)
    }

    fn rate_error(&self, now: u64, write: bool) -> Option<String> {
        self.waiting(now).map(|secs| {
            format!(
                "GitHub asked to slow down (rate limit): wait {secs} s before the next request.{}",
                if write { " Nothing was sent." } else { "" }
            )
        })
    }

    // ---- Running ---------------------------------------------------------------------

    /// Start a run's next step, or finish it if none is left.
    fn step(&mut self, mut run: Run) {
        let Some(step) = run.steps.pop_front() else {
            return self.done(run, End::Ok);
        };
        if let Some(err) = self.rate_error(host::now(), true) {
            return self.done(run, End::Failed(err));
        }
        self.next_proc += 1;
        let id = format!("{PROC}{}", self.next_proc);
        let (args, stdin) = step.cmd.args();
        if let Err(err) = Spawn::new(crate::gh::quiet(args)).start(&id) {
            let err = if matches!(
                host::capability("process"),
                CapabilityState::Waiting | CapabilityState::Unasked | CapabilityState::Declined
            ) {
                "Pull requests may not run gh yet: allow it in Settings › Plugins.".to_owned()
            } else {
                crate::gh::failure(&err)
            };
            return self.done(run, End::Failed(err));
        }
        if let Some(text) = stdin
            && let Err(err) = process::write(&id, &text)
        {
            process::kill(&id);
            process::forget(&id);
            return self.done(run, End::Failed(format!("Couldn't hand gh its input: {err}")));
        }
        process::close_stdin(&id);
        host::set_timer(STEP_TIMEOUT_MS, &format!("{TIMEOUT}{id}"));
        let writes = step.cmd.writes();
        self.runs.insert(id, Waiting { run, what: step.what, writes });
    }

    /// Whether a process id is one of ours.
    pub(crate) fn owns(id: &str) -> bool {
        id.starts_with(PROC)
    }

    /// A `gh` process of ours exited.
    pub(crate) fn exited(&mut self, id: &str, code: Option<i32>) {
        let Some(Waiting { mut run, what, writes }) = self.runs.remove(id) else { return };
        let mut output = Output::new(id);
        let out = output.read_string();
        process::forget(id);
        let answer = Answer::parse(&out);
        let now = host::now();
        if let Some(until) = answer.wait_until(now) {
            self.wait_until = self.wait_until.max(until);
        }
        if code != Some(0) && crate::gh::setup_failure(&out) {
            host::recheck_requirements();
        }
        if output.missed > 0 {
            let err = "gh said more than the app can read.".to_owned();
            let end = if writes { End::Unknown(err) } else { End::Failed(err) };
            return self.done(run, end);
        }
        match ops::advance(&mut run, what, &answer, code == Some(0), writes) {
            Next::Go => self.step(run),
            Next::Fail(err) => self.done(run, End::Failed(err)),
            Next::Unknown(err) => self.done(run, End::Unknown(err)),
        }
    }

    /// A step's timer: give up on it if it's still running.
    pub(crate) fn timer(&mut self, token: &str) -> bool {
        let Some(id) = token.strip_prefix(TIMEOUT) else { return false };
        if let Some(Waiting { run, writes, .. }) = self.runs.remove(id) {
            process::kill(id);
            process::forget(id);
            let end = if writes {
                End::Unknown("gh didn't answer within 90 s, so it was stopped mid-request.".into())
            } else {
                End::Failed("gh didn't answer within 90 s.".into())
            };
            self.done(run, end);
        }
        true
    }

    /// A run finished.
    fn done(&mut self, mut run: Run, end: End) {
        let now = host::now();
        let key = run.repo.issue_key(run.number);
        for effect in &run.effects {
            match effect {
                Effect::Label(k, on) => self.claims_mut().label_done(k, *on),
                Effect::Unclaim(k) | Effect::Forget(k) => {
                    let c = self.claims_mut();
                    if matches!(effect, Effect::Unclaim(_)) {
                        c.claims.remove(k);
                    }
                    c.labels.remove(k);
                }
            }
        }
        match run.for_.clone() {
            For::Op(id) => {
                if self.finish_op(&id, &mut run, end, &key, now) {
                    self.save_ops();
                }
            }
            For::Settle(id) => {
                self.settling.remove(&id);
                if let Some(op) = self.ops.get(&id).cloned() {
                    let v = match end {
                        End::Ok => settle::judge(&op, run.out.first().map_or("", String::as_str)),
                        End::Failed(e) | End::Unknown(e) => settle::Verdict {
                            found: None,
                            wrote: Vec::new(),
                            words: format!("Couldn't check GitHub: {e}"),
                        },
                    };
                    self.ops.settle(&id, v.found, v.wrote, v.words, now);
                    self.save_ops();
                }
            }
            For::ViewList(state) => {
                let listing = self.lists.entry((run.repo.clone(), state)).or_default();
                listing.reading = false;
                listing.fetched = now;
                match end {
                    End::Ok => {
                        listing.error = None;
                        listing.read_at = now;
                        listing.issues = run.issues;
                        listing.total = run.total;
                        listing.complete = run.complete;
                    }
                    End::Failed(e) | End::Unknown(e) => listing.error = Some(e),
                }
            }
            For::ViewShow(_) => {
                let shown = self.shown.entry(key.clone()).or_default();
                shown.reading = false;
                shown.fetched = now;
                match end {
                    End::Ok => {
                        shown.error = None;
                        shown.read_at = now;
                        shown.issue = run.issues.into_iter().next();
                    }
                    End::Failed(e) | End::Unknown(e) => shown.error = Some(e),
                }
                self.trim_shown(Some(&key));
            }
            For::Label => {
                self.labelling.remove(&key);
                if let End::Failed(e) | End::Unknown(e) = end {
                    host::log(&format!("[issues] the in-progress label of {key}: {e}"));
                }
            }
        }
        self.save_claims();
        host::request_render();
    }

    /// Finish an `issue-*` operation. Returns true iff the operation is a write
    /// that must be persisted via [`Issues::save_ops`].
    fn finish_op(&mut self, id: &str, run: &mut Run, end: End, key: &str, now: u64) -> bool {
        let (method, is_write) =
            self.ops.get(id).map(|o| (o.method.clone(), o.write)).unwrap_or_default();
        self.busy.remove(key);
        if run.number > 0 {
            self.ops.set_number(id, run.number);
        }
        let changed = !run.wrote.is_empty() || matches!(end, End::Unknown(_));
        let (status, text) = self.op_outcome(&method, run, end, key);
        if is_write && changed {
            self.invalidate(&run.repo, key);
        }
        let wrote = std::mem::take(&mut run.wrote);
        self.ops.finish(id, status, text, wrote, now);
        is_write
    }

    /// What views show of `repo` (and issue `key`) is read again.
    fn invalidate(&mut self, repo: &Repo, key: &str) {
        for (_, l) in self.lists.iter_mut().filter(|((r, _), _)| r == repo) {
            l.fetched = 0;
        }
        if let Some(s) = self.shown.get_mut(key) {
            s.fetched = 0;
        }
    }

    /// An operation's status and text.
    fn op_outcome(&mut self, method: &str, run: &Run, end: End, key: &str) -> (Status, String) {
        let n = run.number;
        let label_note = |e: &str, verb: &str| {
            format!(
                "The `in progress` label couldn't be {verb} on GitHub ({e}); it's tried again with \
                 the next issue call."
            )
        };
        match (method, end) {
            ("issue-claim", End::Ok) => (
                Status::Done,
                format!("Claimed #{n} for this thread; it's labelled `in progress`."),
            ),
            // GitHub confirmed the issue is open: the claim stands.
            ("issue-claim", End::Failed(e) | End::Unknown(e)) if run.claim_checked => {
                (Status::Done, format!("Claimed #{n} for this thread. {}", label_note(&e, "set")))
            }
            ("issue-claim", End::Failed(e) | End::Unknown(e)) => {
                // Never confirmed (the check failed or never ran): a claim this
                // call made goes; one the thread already had stays.
                if run.new_claim {
                    let c = self.claims_mut();
                    c.claims.remove(key);
                    c.labels.remove(key);
                }
                (Status::Failed, e)
            }
            ("issue-unclaim", End::Ok) => {
                (Status::Done, format!("Unclaimed #{n}; the `in progress` label is off."))
            }
            ("issue-unclaim", End::Failed(e) | End::Unknown(e)) => {
                (Status::Done, format!("Unclaimed #{n}. {}", label_note(&e, "removed")))
            }
            ("issue-close", End::Ok) => {
                let c = self.claims_mut();
                c.claims.remove(key);
                c.labels.remove(key);
                (Status::Done, run.out.join("\n"))
            }
            // Closed, but taking the label off failed: closed is what was asked.
            ("issue-close", End::Failed(e) | End::Unknown(e))
                if run.wrote.iter().any(|w| w.starts_with("closed")) =>
            {
                self.claims_mut().release(key);
                let mut text = run.out.clone();
                text.push(label_note(&e, "removed"));
                (Status::Done, text.join("\n"))
            }
            (_, End::Ok) => {
                let text = match &run.shape {
                    Some(shape) => cli::put(run, shape, &self.claims),
                    None => run.out.join("\n"),
                };
                (Status::Done, text)
            }
            (_, End::Failed(e)) => (Status::Failed, e),
            (_, End::Unknown(why)) => {
                let hint = if method == "issue-create" && n == 0 {
                    " The issue's body carries this operation's marker, so asking for the result \
                     looks for it on GitHub."
                } else {
                    " Asking for the result reads the issue to tell."
                };
                (Status::Unknown, format!("{why}{hint}"))
            }
        }
    }

    /// Put the `in progress` labels claims want right, in `repo` only (the
    /// one this caller may write to), except `skip` (the issue the calling
    /// write changes itself) and issues a run is changing now. Label runs
    /// don't hold an issue busy, so they never block a call.
    fn reconcile(&mut self, repo: &Repo, skip: Option<&str>) {
        if self.waiting(host::now()).is_some() {
            return;
        }
        for (key, on) in self.claims.label_work() {
            if Some(key.as_str()) == skip
                || self.busy.contains(&key)
                || self.labelling.contains(&key)
            {
                continue;
            }
            let parsed = key
                .split_once('#')
                .and_then(|(r, n)| Some((Repo::parse(r)?, n.parse::<u64>().ok()?)));
            let Some((r, n)) = parsed else {
                self.claims_mut().labels.remove(&key);
                continue;
            };
            if r != *repo {
                continue;
            }
            self.labelling.insert(key);
            self.step(Run::label(r, n, on));
        }
        self.save_claims();
    }

    // ---- Views' reads ----------------------------------------------------------------

    /// The repository `folder`'s clone configures for issues
    /// (`hal.issues-repo`): only those offer their issues to `@`-mention,
    /// so a clone that didn't opt in costs no GitHub reads. Read once per
    /// folder (a few small files) and kept while the plugin runs, so a clone
    /// configured later offers them after the plugin reloads; not read at
    /// all without read-files.
    pub(crate) fn configured_repo(&mut self, folder: &str) -> Option<Repo> {
        if let Some(known) = self.configured.get(folder) {
            return known.clone();
        }
        files_readable().ok()?;
        let repo = target::locate(folder, &read).and_then(|checkout| {
            let text = read(&format!("{}/config", checkout.common)).ok()?;
            let config = target::parse_config(&String::from_utf8_lossy(&text));
            config.issues_repo.as_deref().and_then(Repo::parse)
        });
        self.configured.insert(folder.to_owned(), repo.clone());
        repo
    }

    /// Read a repository's list for a view if it's due.
    pub(crate) fn want_list(&mut self, repo: &Repo, state: &str, force: bool) {
        let now = host::now();
        let err = self.rate_error(now, false);
        let listing = self.lists.entry((repo.clone(), state.to_owned())).or_default();
        if listing.reading || (!force && listing.fetched + LIST_STALE_SECS > now) {
            return;
        }
        if let Some(err) = err {
            listing.error = Some(err);
            listing.fetched = now;
            return;
        }
        listing.reading = true;
        self.step(Run::list(For::ViewList(state.to_owned()), repo.clone(), state));
    }

    pub(crate) fn want_issue(&mut self, repo: &Repo, n: u64, force: bool) {
        let now = host::now();
        let err = self.rate_error(now, false);
        let key = repo.issue_key(n);
        let shown = self.shown.entry(key.clone()).or_default();
        if shown.reading || (!force && shown.fetched + STALE_SECS > now) {
            return;
        }
        if let Some(err) = err {
            shown.error = Some(err);
            shown.fetched = now;
            self.trim_shown(Some(&key));
            return;
        }
        shown.reading = true;
        self.trim_shown(Some(&key));
        self.step(Run::show(For::ViewShow(n), repo.clone(), n));
    }

    /// Keep `shown` bounded to [`MAX_SHOWN`] entries, evicting the oldest
    /// unshown, non-reading entries first.
    pub(crate) fn trim_shown(&mut self, keep_key: Option<&str>) {
        if self.shown.len() <= MAX_SHOWN {
            return;
        }
        let open_numbers: HashSet<u64> = self.views.values().filter_map(|v| v.open).collect();
        let mut candidates: Vec<(u64, String)> = self
            .shown
            .iter()
            .filter(|(key, s)| {
                if keep_key == Some(key.as_str()) || s.reading {
                    return false;
                }
                let open_now = key
                    .rsplit_once('#')
                    .and_then(|(_, n)| n.parse::<u64>().ok())
                    .is_some_and(|n| open_numbers.contains(&n));
                !open_now
            })
            .map(|(key, s)| (s.fetched.max(s.read_at), key.clone()))
            .collect();
        candidates.sort();
        let extra = self.shown.len() - MAX_SHOWN;
        for (_, key) in candidates.into_iter().take(extra) {
            self.shown.remove(&key);
        }
    }

    // ---- Calls -----------------------------------------------------------------------

    pub(crate) fn call(
        &mut self,
        method: &str,
        args: Vec<String>,
        caller: &Caller,
    ) -> Result<String, String> {
        if method == "issue-result" {
            let id = args.first().map(|a| a.trim()).filter(|a| !a.is_empty());
            let id = id.ok_or("Which operation? hal call github-pr issue-result <op id>")?;
            return self.result(id);
        }
        if method == "issue-mentions" {
            let args = Args { positional: args, ..Default::default() };
            return self.read_call(method, &args, None, caller);
        }
        let args = Args::parse(method, args)?;
        let named = args
            .get("repo")
            .map(|r| Repo::parse(r).ok_or_else(|| format!("“{r}” isn't an owner/repo.")))
            .transpose()?;
        match method {
            "issue-list" | "issue-ready" | "issue-show" => {
                self.read_call(method, &args, named, caller)
            }
            "issue-check" => Self::check_call(&args, caller),
            "issue-create" | "issue-edit" | "issue-comment" | "issue-claim" | "issue-unclaim"
            | "issue-close" | "issue-reopen" | "issue-label-create" => {
                self.write_call(method, &args, named, caller)
            }
            _ => Err(format!("Pull requests have no method “{method}”.")),
        }
    }

    /// `issue-result`: the operation's state. An unknown write not checked
    /// lately starts a check, and answers as running until it's done.
    fn result(&mut self, id: &str) -> Result<String, String> {
        if let Some(op) = self.ops.get(id).filter(|op| op.method == "issue-mentions") {
            match op.status {
                Status::Done => return Ok(op.text.clone()),
                Status::Failed | Status::Unknown => return Err(op.text.clone()),
                Status::Running => {}
            }
        }
        let now = host::now();
        let check = self.ops.get(id).filter(|op| {
            op.status == Status::Unknown
                && !self.settling.contains(id)
                && op.checked_at + settle::RECHECK_SECS <= now
        });
        if let Some(run) = check.and_then(settle::run)
            && self.waiting(now).is_none()
        {
            self.settling.insert(id.to_owned());
            self.step(run);
        }
        if self.settling.contains(id) {
            return Ok(format!(
                "{}\nop {id} unknown: checking GitHub for its outcome now. Ask again: hal call \
                 github-pr issue-result {id}",
                optable::pending(id)
            ));
        }
        self.ops.describe(id, now)
    }

    /// `issue-check`: run the private-terms check a write would, over the
    /// fields given, and send nothing. It needs only the caller's checkout
    /// and its list, not `hal.issues-repo`, so a dry run can use it anywhere.
    fn check_call(args: &Args, caller: &Caller) -> Result<String, String> {
        let fields = cli::check_fields(args)?;
        files_readable()?;
        let checkout = target::locate(&caller.cwd, &read).ok_or_else(|| {
            format!("{} isn't in a git checkout, so it has no private-terms list.", caller.cwd)
        })?;
        let path = checkout.terms_path();
        let terms = terms::Terms::from_read(&path, read(&path))?;
        terms.check(fields.iter().map(|(f, t)| (*f, t.as_str())))?;
        Ok(format!("Passed: no private terms in {} fields. Nothing was sent.", fields.len()))
    }

    fn number(args: &Args) -> Result<(Option<Repo>, u64), String> {
        let first =
            args.positional.first().ok_or("Which issue? Give its number, #12 or its URL.")?;
        cli::parse_issue(first)
            .ok_or_else(|| format!("“{first}” isn't an issue: give a number, #12 or its URL."))
    }

    fn started(id: &str, what: &str) -> String {
        format!(
            "{}\nStarted operation {id}: {what}. Read its result before moving on: hal call \
             github-pr issue-result {id}",
            optable::pending(id)
        )
    }

    /// The request's identity: method, repository, thread and every argument
    /// but `--op`.
    fn fingerprint(method: &str, repo: &Repo, thread: &str, args: &Args) -> String {
        let repo = repo.to_string();
        let words = args.canonical();
        optable::fingerprint(
            [method, repo.as_str(), thread].into_iter().chain(words.iter().map(String::as_str)),
        )
    }

    fn read_call(
        &mut self,
        method: &str,
        args: &Args,
        named: Option<Repo>,
        caller: &Caller,
    ) -> Result<String, String> {
        let cwd = &caller.cwd;
        let (from_url, n) = if method == "issue-show" { Self::number(args)? } else { (None, 0) };
        // An old tracker id names its repository's issue: only read from there.
        let old_id = args
            .positional
            .first()
            .filter(|a| method != "issue-mentions" && old_tasks::is_task_id(a.trim()));
        let from_url = from_url.filter(|_| old_id.is_none());
        let repo = match named.or(from_url) {
            Some(repo) => repo,
            None => {
                // Without --repo, the checkout's config says which: that needs read-files.
                files_readable()?;
                target::read_target(cwd, &read).ok_or_else(|| {
                    if method == "issue-mentions" {
                        return "This project has no GitHub repository.".to_owned();
                    }
                    format!(
                        "{cwd} isn't a GitHub checkout: name the repository with --repo \
                         owner/repo."
                    )
                })?
            }
        };
        if let Some(id) = old_id
            && repo.to_string() != old_tasks::REPO
        {
            return Err(format!(
                "{id} is an id of {}'s old tracker, and this reads {repo}. Give the issue's \
                 number.",
                old_tasks::REPO
            ));
        }
        let thread = caller.thread.clone().unwrap_or_default();
        let fp = Self::fingerprint(method, &repo, &thread, args);
        if let Some(op) = args.get("op").and_then(|id| self.ops.get(id))
            && op.fingerprint == fp
        {
            let id = op.id.clone();
            return self.result(&id);
        }
        if let Some(err) = self.rate_error(host::now(), false) {
            return Err(err);
        }
        let json = args.has("json");
        let (mut run, about, shape) = if method == "issue-mentions" {
            let (run, expand) = mentions::query(&repo, &args.positional)?;
            (run, repo.to_string(), Shape::Mentions { expand })
        } else if method == "issue-show" {
            let run = Run::show(For::Op(String::new()), repo.clone(), n);
            (run, format!("#{n} in {repo}"), Shape::Show { json })
        } else {
            let ready = method == "issue-ready" || args.has("ready");
            let states = match args.get("state").unwrap_or("open") {
                "open" => "OPEN",
                "closed" => "CLOSED",
                "all" => "OPEN,CLOSED",
                other => return Err(format!("Unknown state {other}: use open, closed or all.")),
            };
            if ready && states != "OPEN" {
                return Err("Only open issues can be ready: leave out --state.".into());
            }
            let labels = args.all("label").into_iter().map(str::to_owned).collect();
            let run = Run::list(For::Op(String::new()), repo.clone(), states);
            (run, repo.to_string(), Shape::List { ready, labels, json })
        };
        let begin = self.ops.begin(
            Request {
                id: args.get("op"),
                method,
                about: about.clone(),
                write: false,
                repo: repo.to_string(),
                number: n,
                thread: &thread,
                fingerprint: fp,
            },
            host::now(),
        )?;
        let id = match begin {
            Begin::New(id) => id,
            Begin::Again(id) => return self.result(&id),
        };
        run.for_ = For::Op(id.clone());
        run.shape = Some(shape);
        self.step(run);
        Ok(Self::started(&id, &format!("{method} {about}")))
    }

    fn write_call(
        &mut self,
        method: &str,
        args: &Args,
        named: Option<Repo>,
        caller: &Caller,
    ) -> Result<String, String> {
        files_readable()?;
        let (checkout, repo) = target::write_target(&caller.cwd, &read)?;
        if let Some(named) = named.filter(|r| *r != repo) {
            return Err(format!(
                "Refused: writes from this checkout go only to {repo} (hal.issues-repo), not \
                 {named}. Nothing was sent."
            ));
        }
        let op = args.get("op").ok_or_else(|| {
            format!(
                "{method} needs --op <id>: an id you choose for this request (such as \
                 fix-sidebar-k3f9), so asking again never writes twice. Nothing was sent."
            )
        })?;
        optable::check_id(op)?;
        let thread = caller.thread.clone().unwrap_or_default();
        let fp = Self::fingerprint(method, &repo, &thread, args);
        let request = |about: String, number: u64| Request {
            id: Some(op),
            method,
            about,
            write: true,
            repo: repo.to_string(),
            number,
            thread: &thread,
            fingerprint: fp.clone(),
        };
        if let Some(existing) = self.ops.get(op) {
            if existing.fingerprint == fp {
                return self.result(op);
            }
            // `begin` words the refusal.
            self.ops.begin(request(String::new(), 0), host::now())?;
        }
        let path = checkout.terms_path();
        let terms = terms::Terms::from_read(&path, read(&path))?;
        let n = if matches!(method, "issue-create" | "issue-label-create") {
            0
        } else {
            let (from, n) = Self::number(args)?;
            if let Some(from) = from.filter(|r| *r != repo) {
                return Err(format!(
                    "Refused: #{n} is in {from}, but writes go only to {repo}. Nothing was sent."
                ));
            }
            n
        };
        let key = repo.issue_key(n);
        let now = host::now();
        if let Some(err) = self.rate_error(now, true) {
            return Err(err);
        }
        if self.busy.contains(&key)
            && matches!(method, "issue-claim" | "issue-unclaim" | "issue-close")
        {
            return Err(format!(
                "#{n} is being changed by another call right now; try again in a moment. Nothing \
                 was sent."
            ));
        }
        let about = if n == 0 { format!("in {repo}") } else { format!("#{n} in {repo}") };
        let op_field = ("operation id", op.to_owned());
        let (run, fields) = match method {
            "issue-create" => cli::create(&repo, op, args)?,
            "issue-label-create" => cli::label_create(&repo, op, args)?,
            "issue-edit" => cli::edit(&repo, n, op, args)?,
            "issue-comment" => {
                let files = args.all("file");
                for f in &files {
                    attachable(f)?;
                }
                cli::comment(&repo, n, op, &args.text_after(1), &files)?
            }
            "issue-reopen" => {
                let text = args.text_after(1);
                let run = cli::set_state(&repo, n, op, None, &text);
                let url = run.issue_path("");
                (run, vec![("comment", text), ("URL", url), op_field])
            }
            "issue-close" => {
                let reason = cli::close_reason(args)?;
                let text = args.text_after(1);
                // `--no-comment`: close without posting anything (an import
                // whose body already says how it ended). Only from main.
                let quiet = args.has("no-comment");
                if quiet && !text.is_empty() {
                    return Err("Give a closing comment or --no-comment, not both.".into());
                }
                if quiet && checkout.is_worktree() {
                    return Err(format!(
                        "--no-comment closes at once, so it works only from the main checkout; \
                         from a worktree, give a closing comment. Nothing was sent. (#{n})"
                    ));
                }
                if checkout.is_worktree() {
                    if text.is_empty() {
                        return Err(format!(
                            "Say what was done: hal call github-pr issue-close {n} \"<closing \
                             comment>\" --op <id>"
                        ));
                    }
                    terms.check([("closing comment", text.as_str())])?;
                    let branch = checkout.branch(&read).unwrap_or_else(|| "(detached)".into());
                    let Begin::New(id) = self.ops.begin(request(about, n), now)? else {
                        return self.result(op);
                    };
                    let done = Finished {
                        branch: branch.clone(),
                        at: now,
                        comment: text,
                        reason: reason.into(),
                    };
                    // Another thread's claim doesn't stop this: a coordinator
                    // records its worker's issue, and the claim stays the worker's.
                    self.claims_mut().finish(&key, &thread, done, now);
                    self.save_claims();
                    let words = format!(
                        "Recorded #{n} as finished on branch {branch}. Nothing was sent: it stays \
                         open (and in progress) until the branch is merged. Then close it from \
                         the main checkout with `hal call github-pr issue-close {n} --op <new \
                         id>`; your closing comment is kept and posted then."
                    );
                    self.ops.finish(&id, Status::Done, words, Vec::new(), now);
                    self.save_ops();
                    host::request_render();
                    return self.result(&id);
                }
                let recorded = self.claims.get(&key).and_then(|c| c.finished.clone());
                let text = if text.is_empty() && !quiet {
                    recorded.as_ref().map(|f| f.comment.clone()).unwrap_or_default()
                } else {
                    text
                };
                if text.is_empty() && !quiet {
                    return Err(format!(
                        "Say what was done: hal call github-pr issue-close {n} \"<closing \
                         comment>\" --op <id>"
                    ));
                }
                let reason = match (args.get("reason"), &recorded) {
                    (None, Some(f)) if f.reason == "not_planned" => "not_planned",
                    _ => reason,
                };
                let run = cli::set_state(&repo, n, op, Some(reason), &text);
                let url = run.issue_path("");
                (run, vec![("closing comment", text), ("URL", url), op_field])
            }
            "issue-claim" | "issue-unclaim" => {
                let fields = vec![
                    ("label", model::IN_PROGRESS.to_owned()),
                    ("URL", format!("repos/{repo}/issues/{n}")),
                    op_field,
                ];
                let run = if method == "issue-claim" {
                    cli::claim(&repo, n, op)
                } else {
                    Run::label(repo.clone(), n, false)
                };
                (run, fields)
            }
            _ => return Err(format!("Pull requests have no method “{method}”.")),
        };
        terms.check(fields.iter().map(|(f, t)| (*f, t.as_str())))?;
        // Claims change here, before anything is sent: a second claim is
        // refused at once, without a request.
        let mut new_claim = false;
        match method {
            "issue-claim" => {
                if thread.is_empty() {
                    return Err("Only a thread in the app can claim an issue.".into());
                }
                new_claim = self.claims.get(&key).is_none();
                if let Err(claims::Held(c)) = self.claims_mut().claim(&key, &thread, now) {
                    return Err(format!(
                        "#{n} is claimed by thread:{} (since {}). Ask the user before taking it \
                         over; `hal call github-pr issue-unclaim {n} --op <id>` frees it.",
                        c.thread,
                        cli::when(c.at)
                    ));
                }
                self.save_claims();
            }
            "issue-unclaim" => {
                self.claims_mut().release(&key);
                self.save_claims();
            }
            _ => {}
        }
        let Begin::New(id) = self.ops.begin(request(about.clone(), n), now)? else {
            return self.result(op);
        };
        self.save_ops();
        let mut run = run;
        run.for_ = For::Op(id.clone());
        run.new_claim = new_claim;
        if matches!(method, "issue-claim" | "issue-unclaim" | "issue-close") {
            self.busy.insert(key.clone());
        }
        self.step(run);
        // Labels other claims still want, now that this write is on its way
        // (it sets its own issue's).
        self.reconcile(&repo, Some(&key));
        Ok(Self::started(&id, &format!("{method} {about}")))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        collections::BTreeMap,
    };

    use super::*;

    fn req<'a>(id: Option<&'a str>, method: &'a str, write: bool) -> optable::Request<'a> {
        optable::Request {
            id,
            method,
            about: "in example-org/example-app".into(),
            write,
            repo: "example-org/example-app".into(),
            number: 1,
            thread: "t1",
            fingerprint: optable::fingerprint([method, id.unwrap_or("read")]),
        }
    }

    #[test]
    fn init_skips_save_ops_when_no_running_ops_changed() {
        let mut ops = Ops::default();
        let Begin::New(id) = ops.begin(req(Some("op-done-1"), "issue-create", true), 1).unwrap()
        else {
            panic!("expected new op");
        };
        ops.finish(&id, Status::Done, "ok".into(), vec!["created #1".into()], 2);

        let kv =
            RefCell::new(BTreeMap::from([(optable::KV_KEY.to_owned(), ops.to_json().to_string())]));
        let writes = Cell::new(0usize);
        let mut issues = Issues::default();
        issues.init_with(
            |k| kv.borrow().get(k).cloned(),
            |k, v| {
                writes.set(writes.get() + 1);
                let mut map = kv.borrow_mut();
                match v {
                    Some(val) => {
                        map.insert(k.to_owned(), val.to_owned());
                    }
                    None => {
                        map.remove(k);
                    }
                }
            },
            || 10,
        );
        assert_eq!(writes.get(), 0, "startup with no Running ops must not rewrite KV");
        assert_eq!(issues.ops.get("op-done-1").map(|o| o.status), Some(Status::Done));
    }

    #[test]
    fn init_saves_ops_when_running_op_becomes_unknown() {
        let mut ops = Ops::default();
        ops.begin(req(Some("op-run-1"), "issue-close", true), 1).unwrap();

        let kv =
            RefCell::new(BTreeMap::from([(optable::KV_KEY.to_owned(), ops.to_json().to_string())]));
        let writes = Cell::new(0usize);
        let mut issues = Issues::default();
        issues.init_with(
            |k| kv.borrow().get(k).cloned(),
            |k, v| {
                writes.set(writes.get() + 1);
                if let Some(val) = v {
                    kv.borrow_mut().insert(k.to_owned(), val.to_owned());
                }
            },
            || 10,
        );
        assert_eq!(writes.get(), 1, "transitioning a Running op to Unknown must save");
        assert_eq!(issues.ops.get("op-run-1").map(|o| o.status), Some(Status::Unknown));

        // Second startup sees Unknown (not Running) and performs 0 KV writes.
        let second_writes = Cell::new(0usize);
        let mut issues2 = Issues::default();
        issues2.init_with(
            |k| kv.borrow().get(k).cloned(),
            |_, _| second_writes.set(second_writes.get() + 1),
            || 20,
        );
        assert_eq!(second_writes.get(), 0);
        assert_eq!(issues2.ops.get("op-run-1").map(|o| o.status), Some(Status::Unknown));
    }

    #[test]
    fn finish_op_persists_writes_but_skips_reads() {
        let repo = Repo::parse("example-org/example-app").unwrap();
        let mut issues = Issues::default();

        for method in ["issue-list", "issue-ready", "issue-show"] {
            let Begin::New(id) = issues.ops.begin(req(None, method, false), 1).unwrap() else {
                panic!("expected new read op");
            };
            let mut run = Run::list(For::Op(id.clone()), repo.clone(), "OPEN");
            assert!(
                !issues.finish_op(&id, &mut run, End::Ok, "example-org/example-app#1", 2),
                "{method} must not trigger save_ops"
            );
            assert_eq!(issues.ops.get(&id).map(|o| o.status), Some(Status::Done));
        }

        let Begin::New(write_id) =
            issues.ops.begin(req(Some("op-write-1"), "issue-close", true), 3).unwrap()
        else {
            panic!("expected new write op");
        };
        let mut run = Run::label(repo, 1, false);
        run.for_ = For::Op(write_id.clone());
        assert!(
            issues.finish_op(&write_id, &mut run, End::Ok, "example-org/example-app#1", 4),
            "write op must trigger save_ops"
        );
        assert_eq!(issues.ops.get(&write_id).map(|o| o.status), Some(Status::Done));
    }

    #[test]
    fn trim_shown_bounds_cache_and_keeps_open_and_reading_entries() {
        let mut issues = Issues::default();
        let repo = Repo::parse("example-org/example-app").unwrap();
        // View 1 has issue #1 open (oldest fetched), and issue #2 is currently reading.
        issues.views.insert(1, view::Ui { open: Some(1), ..view::Ui::default() });
        for n in 1..=(MAX_SHOWN as u64 + 15) {
            let key = repo.issue_key(n);
            issues.shown.insert(
                key.clone(),
                Shown { fetched: n, read_at: n, reading: n == 2, ..Shown::default() },
            );
            issues.trim_shown(Some(&key));
        }
        assert!(issues.shown.len() <= MAX_SHOWN, "shown grew to {}", issues.shown.len());
        assert!(issues.shown.contains_key(&repo.issue_key(1)), "open view issue kept");
        assert!(issues.shown.contains_key(&repo.issue_key(2)), "reading issue kept");
        assert!(
            issues.shown.contains_key(&repo.issue_key(MAX_SHOWN as u64 + 15)),
            "newest issue kept"
        );
        assert!(!issues.shown.contains_key(&repo.issue_key(3)), "oldest unshown issue evicted");
    }
}
