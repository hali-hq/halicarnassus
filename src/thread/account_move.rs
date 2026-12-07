//! Moving a started thread to another account of its provider
//! (docs/design/provider-accounts.md §3 "The move"), the user having
//! confirmed it ([`Thread::set_model_account`]).
//!
//! The thread's whole session goes with it. The move is a persisted state
//! machine, [`AccountMove`], on the thread:
//!
//! 1. **Retiring.** A running turn on the old account finishes. Then every
//!    process of the thread is stopped, and the move waits until each has
//!    exited (one an obsolete earlier move started included), so nothing
//!    still writes to a folder about to be read. Whether there's a session
//!    to copy ([`MoveKind`]) is decided once they have.
//! 2. **Copying.** The host copies the session from the folder it was
//!    recorded in, and only that one, into the destination account's
//!    folder, off the main thread ([`config_dir::copy_for_move`]). With no
//!    session (Fresh), the thread just binds to the destination.
//! 3. **Resuming.** The next message starts a process on the destination
//!    account, resuming the session. The move commits (the account and the
//!    session's folder change) only when that process reports the very
//!    session it resumed. Claude Code says which session it runs only once
//!    it has read a message, so an idle move waits here for one.
//!
//! **One authority.** Only the user starts, retries or cancels a move: each
//! is a confirmed pick in the thread's model menu (the destination again
//! retries a failed move; the thread's own account cancels). Model changes
//! that name no account never touch the binding while a move is unfinished.
//!
//! **Fences.** `op` is a per-thread counter that's persisted and never
//! goes back; every pick starts a new one, and a late step whose `op` isn't
//! current does nothing. Each copy also gets a token of its own in the
//! thread's fence, shared by every entity of the thread (archived and
//! restored, or restarted), which any later pick, cancel or copy replaces:
//! a copy asks its fence, and that the destination is still admitted and
//! on the folder picked, before each step of its publication. Only the
//! process the current `op` started on the destination can commit it.
//!
//! **The outbox stays held** while a move is unfinished: messages wait,
//! queued, and only the message that resumes the session on the destination
//! goes. A move that fails holds with a notice that says how to go on.
//!
//! A fork made during a move, or after one, is a thread of its own on the
//! account its original is bound to then: during a move, the source.
//!
//! Only Claude Code moves in this build; Codex is stage 4 of #438.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use gpui::{App, AppContext as _, Context, Global, WeakEntity};
use serde::{Deserialize, Serialize};

use super::{Outgoing, Thread, ThreadEvent};
use crate::{
    agent::{self, accounts::Admission},
    claude::config_dir::{self, MoveCheck, MoveCopyError},
};

/// How a move carries the session (§3 "kind"), decided once the old
/// account's processes have exited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MoveKind {
    /// The thread has a session: it's copied, and resumed on the
    /// destination. A missing source or a copy error holds the move; it
    /// never becomes Fresh.
    Resume,
    /// The thread never had a session: nothing to copy. It binds to the
    /// destination, and its held messages (a pending recap included) start
    /// one new session there.
    Fresh,
    /// Written by a newer build (stage 4's Recap): this one holds the move.
    #[serde(other)]
    Unknown,
}

/// Where a move is (§3 "Stages").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MoveStage {
    /// Waiting for the old account's turn to finish and every process of
    /// the thread to exit.
    Retiring,
    /// The session is being copied into the destination's folder.
    Copying,
    /// Copied: the next message resumes it on the destination.
    Resuming,
    /// Written by a newer build: this one holds the move.
    #[serde(other)]
    Unknown,
}

/// An unfinished move of a thread to another account
/// (`ThreadSnapshot::account_move`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountMove {
    /// The move's fence (see the module docs): the thread's `move_op` when
    /// it was picked.
    pub op: u64,
    /// The account it's bound to, which it stays on until the move commits.
    pub from: String,
    /// The folder the session's newest copy was in when the move began:
    /// the only folder it's copied from.
    pub from_dir: Option<PathBuf>,
    /// The account it moves to. The thread's own account: the move was
    /// cancelled, and ends once its processes have exited.
    pub to: String,
    /// The destination's folder when it was picked: the copy, the start
    /// and the commit all go there, or hold if it has changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_dir: Option<PathBuf>,
    /// The account list's revision when `to` was picked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    pub kind: MoveKind,
    pub stage: MoveStage,
    /// Processes of the thread (provider session ids) that were stopped
    /// and haven't exited yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retiring: Vec<String>,
    /// The process started on the destination for this move, once it is:
    /// the only one that can commit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The session the destination's process reported running (a fork's
    /// new one, for a fork that hasn't run yet): the move commits, and the
    /// thread takes that session, once the destination is known to still be
    /// the one picked (its provider may have been reloading then).
    /// Development builds saved a flag here: that's no session known.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "session_or_flag"
    )]
    pub reported: Option<String>,
    /// It couldn't carry on, and why: it waits for the user (the
    /// destination picked again, or back to `from`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

/// [`AccountMove::reported`]: a session id, or the flag a development
/// build saved in its place, which names none.
fn session_or_flag<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Session(Option<String>),
        Flag(#[expect(dead_code, reason = "a flag names no session")] bool),
    }
    Ok(match serde::Deserialize::deserialize(de)? {
        Saved::Session(session) => session,
        Saved::Flag(_) => None,
    })
}

/// How often, and how many times, a move whose provider isn't ready yet
/// (just after a restart) looks again before it holds.
const NOT_READY_RETRY: Duration = Duration::from_secs(2);
const NOT_READY_TRIES: u32 = 30;

/// How long a stopped process may take to exit before the host ends it
/// itself (the provider didn't, or isn't running), and looks again.
const RETIRE_GRACE: Duration = Duration::from_secs(10);

impl Thread {
    /// Its unfinished move to another account, if any.
    pub fn account_move(&self) -> Option<&AccountMove> {
        self.account_move.as_ref()
    }

    /// Its move, for showing: "moving to Personal (copying its session)",
    /// or why it holds.
    pub fn move_status(&self) -> Option<String> {
        let m = self.account_move()?;
        let provider = self.provider.as_deref().unwrap_or(agent::CLAUDE);
        let to = agent::accounts::name(provider, &m.to);
        if self.account.as_deref() == Some(m.to.as_str()) {
            return Some(format!("staying on {to}, once its other processes have exited"));
        }
        Some(match (&m.failed, m.stage) {
            (Some(why), _) => format!("couldn't move to {to}: {why}"),
            (None, MoveStage::Retiring) => format!("moving to {to} once its processes have exited"),
            (None, MoveStage::Copying) => format!("moving to {to}: copying its session"),
            (None, MoveStage::Resuming) => {
                format!("moving to {to}: its next message resumes the session there")
            }
            (None, MoveStage::Unknown) => format!("moving to {to}"),
        })
    }

    /// The account a process started now runs on: the destination once a
    /// move's session is copied there, else the binding.
    pub(super) fn launch_account(&self) -> Option<&str> {
        match &self.account_move {
            Some(m) if m.stage == MoveStage::Resuming => Some(&m.to),
            _ => self.account.as_deref(),
        }
    }

    /// Whether messages are kept from going: the thread was archived or
    /// deleted, or an unfinished move holds all but the one that resumes
    /// the session on the destination.
    pub(super) fn move_holds_outbox(&self) -> bool {
        // A thread archived or deleted sends nothing: the archive keeps its
        // queue, to send once restored.
        self.moves_detached
            || self.account_move.as_ref().is_some_and(|m| {
                m.stage != MoveStage::Resuming || m.failed.is_some() || self.session.is_some()
            })
    }

    /// Whether a model change to `account` (`None`: none named) during an
    /// unfinished move is a pick the user must make: retrying a failed move,
    /// another destination, or back to its own account. `None` when there's
    /// no move.
    pub(super) fn move_pick(&self, account: Option<&str>) -> Option<bool> {
        let m = self.account_move.as_ref()?;
        Some(account.is_some_and(|a| m.failed.is_some() || a != m.to))
    }

    /// Move to `to`, another account of its provider, the user having
    /// confirmed it (or back to its own, cancelling a move; or the same
    /// destination again, retrying a failed one), running `model` from now
    /// on. The thread stays bound where it is until the move commits.
    pub(super) fn begin_account_move(
        &mut self,
        model: Option<String>,
        to: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let provider = self.provider.clone().unwrap_or_default();
        if !moves_by_copy(&provider) {
            return Err(format!(
                "Moving a {} thread between accounts isn't available yet: it stays on {}. \
                 Start a new thread on {} instead.",
                agent::plugins::name(Some(&provider)),
                self.binding_label(),
                agent::accounts::name(&provider, to)
            ));
        }
        let back = self.account.as_deref() == Some(to);
        if back && self.account_move.is_none() {
            return Ok(());
        }
        if self.account_move.as_ref().is_some_and(|m| m.to == to && m.failed.is_none()) {
            // The same pick again: it's under way.
            self.set_move_model(model);
            return Ok(());
        }
        let (revision, to_dir) = if back {
            (None, None)
        } else {
            let name = agent::accounts::name(&provider, to);
            let revision = match agent::accounts::admission(&provider, to, cx) {
                Admission::Ready(revision) => revision,
                Admission::Pending => {
                    return Err(format!(
                        "{name} isn't ready yet: pick it again in a moment. This thread stays \
                         on {}.",
                        self.binding_label()
                    ));
                }
                Admission::Hold(why) => {
                    return Err(format!("This thread can't move to {name}: {why}"));
                }
            };
            let Some(dir) = agent::accounts::folder_of(&provider, to) else {
                return Err(format!("This thread can't move to {name}: its folder isn't known."));
            };
            (revision, Some(dir))
        };
        self.move_op += 1;
        let op = self.move_op;
        let from = self.account.clone().unwrap_or_else(|| agent::accounts::MAIN.to_owned());
        let next = match self.account_move.take() {
            Some(m) => AccountMove {
                op,
                to: to.to_owned(),
                to_dir,
                revision,
                stage: MoveStage::Retiring,
                reported: None,
                failed: None,
                ..m
            },
            None => AccountMove {
                op,
                // Where the session's newest copy is; for a row saved
                // before that was recorded, its account's folder.
                from_dir: self
                    .session_dir
                    .clone()
                    .or_else(|| agent::accounts::folder_of(&provider, &from))
                    .or_else(|| (provider == agent::CLAUDE).then(config_dir::current)),
                from,
                to: to.to_owned(),
                to_dir,
                revision,
                kind: if self.session_id.is_some() { MoveKind::Resume } else { MoveKind::Fresh },
                stage: MoveStage::Retiring,
                retiring: Vec::new(),
                target: None,
                reported: None,
                failed: None,
            },
        };
        log!(
            "[thread {}] account move {op}: {} → {} ({:?})",
            self.id,
            next.from,
            next.to,
            next.kind
        );
        self.account_move = Some(next);
        // No copy of an earlier pick publishes now.
        self.revoke_move_copy();
        // A question asked before this doesn't answer for after it.
        self.binding_gen += 1;
        self.set_move_model(model);
        self.persist_dirty = true;
        self.advance_move(cx);
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
        Ok(())
    }

    /// The model the user picked: it's the thread's from now on, with its
    /// binding left as it is. The old account's process, if one is still
    /// running, keeps its own until it retires.
    pub(super) fn set_move_model(&mut self, model: Option<String>) {
        if self.model != model {
            self.model = model;
            self.resolved_model = None;
            self.persist_dirty = true;
            self.refresh_context();
        }
    }

    /// Take the move as far as it can go now.
    pub(super) fn advance_move(&mut self, cx: &mut Context<Self>) {
        // Archived or deleted: the thread restored takes it on, not this.
        if self.moves_detached || self.newer_builds_move(cx) {
            return;
        }
        let Some(m) = self.account_move.as_ref() else { return };
        if m.failed.is_some() {
            return;
        }
        match m.stage {
            MoveStage::Retiring => self.advance_retiring(cx),
            MoveStage::Copying => self.start_move_copy(0, cx),
            // Waits for a message, which [`Thread::release_outbox`] sends if
            // one is queued.
            MoveStage::Resuming => self.release_outbox(cx),
            MoveStage::Unknown => {}
        }
    }

    /// Whether the move is one a newer build made that this one can't carry
    /// on (an unknown stage, or an unknown kind past Retiring, which decides
    /// the kind afresh): it fails, for the user.
    fn newer_builds_move(&mut self, cx: &mut Context<Self>) -> bool {
        let newer = self.account_move.as_ref().is_some_and(|m| {
            m.failed.is_none()
                && (m.stage == MoveStage::Unknown
                    || (m.kind == MoveKind::Unknown && m.stage != MoveStage::Retiring))
        });
        if newer {
            self.fail_move(
                "a newer version of the app started this move, and this one can't carry it on"
                    .to_owned(),
                cx,
            );
        }
        newer
    }

    fn advance_retiring(&mut self, cx: &mut Context<Self>) {
        // A process on its session that this run couldn't take over may be
        // writing it, unseen, till the app quits: nothing is copied. Back
        // to its own account (a cancel) copies nothing: the move ends at
        // once, as that process may never be seen to exit.
        let cancel = self
            .account_move
            .as_ref()
            .is_some_and(|m| self.account.as_deref() == Some(m.to.as_str()));
        if self.unadopted_writer() {
            if cancel {
                log!("[thread {}] account move cancelled: it stays where it is", self.id);
                self.end_move();
                self.release_outbox(cx);
                cx.emit(ThreadEvent::MetadataChanged);
                cx.notify();
                return;
            }
            let agent = agent::plugins::name(self.provider.as_deref());
            let why =
                format!("an earlier {agent} process for this conversation may still be running");
            return self.fail_move_with(why, "Quit and reopen the app to move it.", cx);
        }
        let Some(m) = self.account_move.as_ref() else { return };
        if let Some(session) = &self.session {
            // An earlier move's process on its destination goes at once: its
            // message, if it had one, may have been delivered and waits for
            // the user. The old account's own turn finishes first.
            let obsolete =
                m.target.is_some() && m.target.as_deref() == session.plugin_id_for_request();
            if !obsolete && (self.is_running() || self.has_pending_permission()) {
                return;
            }
            self.retire_current(cx);
        }
        // Its processes let go before (a turn's end, or idle) count too:
        // they may still be writing the session.
        let provider = self.provider.clone().unwrap_or_default();
        let own = own_writers(&provider, &self.id);
        if let Some(m) = self.account_move.as_mut() {
            for process in own {
                if !m.retiring.contains(&process) {
                    m.retiring.push(process);
                    self.persist_dirty = true;
                }
            }
        }
        if !self.retiring_exited(cx) {
            return;
        }
        let session_dir = self.session_dir.clone();
        let has_session = self.session_id.is_some();
        let Some(m) = self.account_move.as_mut() else { return };
        m.target = None;
        self.persist_dirty = true;
        if self.account.as_deref() == Some(m.to.as_str()) {
            log!("[thread {}] account move {} cancelled: it stays on {}", self.id, m.op, m.to);
            self.end_move();
            self.release_outbox(cx);
            return;
        }
        // Nothing writes the session now: whether there's one to copy is
        // known (its first turn may have said so since the pick).
        m.kind = if has_session { MoveKind::Resume } else { MoveKind::Fresh };
        if m.from_dir.is_none() {
            m.from_dir = session_dir;
        }
        m.stage = MoveStage::Copying;
        self.start_move_copy(0, cx);
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
    }

    /// Stop the thread's process for the move: it joins the processes the
    /// move waits for. What it hadn't acknowledged may have been delivered,
    /// and waits for the user.
    fn retire_current(&mut self, cx: &mut Context<Self>) {
        let id = self.session.as_ref().and_then(|s| s.plugin_id_for_request()).map(str::to_owned);
        let provider = self.session.as_ref().map(|s| s.provider().to_owned());
        let was_running = self.is_running();
        self.end_process(cx);
        if was_running {
            self.finish_active_turn(
                None,
                crate::store::now_unix_ms(),
                crate::tokens::TurnStatus::Interrupted,
            );
            self.set_running(false, cx);
        }
        if let (Some(id), Some(provider), Some(m)) = (id, provider, self.account_move.as_mut())
            && !m.retiring.contains(&id)
        {
            log!("[thread {}] account move {}: waiting for {id} to exit", self.id, m.op);
            m.retiring.push(id.clone());
            self.persist_dirty = true;
            watch_retiring(&provider, &id, cx.entity().downgrade(), cx);
        }
    }

    /// Whether every process the move waits for has exited. Those still
    /// running are watched, and ended after a grace if they don't exit:
    /// either takes the move on.
    fn retiring_exited(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(m) = self.account_move.as_mut() else { return true };
        let provider = self.provider.clone().unwrap_or_default();
        let before = m.retiring.len();
        m.retiring.retain(|id| process_alive(&provider, id));
        if m.retiring.len() != before {
            self.persist_dirty = true;
        }
        let waiting = m.retiring.clone();
        let this = cx.entity().downgrade();
        for id in &waiting {
            watch_retiring(&provider, id, this.clone(), cx);
        }
        waiting.is_empty()
    }

    /// The thread's turn ended or its process exited: a move waiting for
    /// that to retire goes on. Only then: anything else (a destination
    /// process refused or gone) waits for the user, never sends again.
    pub(super) fn move_retiring_went_on(&mut self, cx: &mut Context<Self>) {
        if self.account_move.as_ref().is_some_and(|m| m.stage == MoveStage::Retiring) {
            self.advance_move(cx);
        }
    }

    /// A process the move may be waiting for has exited (or its grace ran
    /// out): look again.
    pub(super) fn move_process_exited(&mut self, id: &str, cx: &mut Context<Self>) {
        let waits = self.account_move.as_ref().is_some_and(|m| {
            m.stage == MoveStage::Retiring
                && m.failed.is_none()
                && m.retiring.iter().any(|r| r == id)
        });
        if waits {
            self.advance_move(cx);
        }
    }

    /// Whether the destination of move `m` can take the thread now: it's
    /// admitted, and on the folder it was picked on.
    pub(super) fn move_destination(&self, m: &AccountMove, cx: &App) -> MoveCheck {
        let provider = self.provider.as_deref().unwrap_or_default();
        let admission = agent::accounts::admission(provider, &m.to, cx);
        destination_check(provider, &m.to, m.to_dir.as_deref(), admission)
    }

    /// Copy the session into the destination's folder in the background
    /// (a Fresh move just binds there). `tries`: how many times the
    /// provider wasn't ready yet.
    fn start_move_copy(&mut self, tries: u32, cx: &mut Context<Self>) {
        let Some(m) = self.account_move.clone() else { return };
        match self.move_destination(&m, cx) {
            MoveCheck::Current => {}
            MoveCheck::NotReady if tries < NOT_READY_TRIES => {
                return self.copy_again_later(m.op, tries, cx);
            }
            MoveCheck::NotReady => {
                let provider = self.provider.as_deref().unwrap_or_default();
                let name = agent::accounts::name(provider, &m.to);
                return self.fail_move(format!("{name} didn't get ready"), cx);
            }
            MoveCheck::Held(why) => return self.fail_move(why, cx),
            MoveCheck::Stale => return,
        }
        match m.kind {
            MoveKind::Resume => {}
            MoveKind::Fresh => return self.commit_move(cx),
            MoveKind::Unknown => {
                self.newer_builds_move(cx);
                return;
            }
        }
        // Who else writes this session is only known from the app's
        // threads, read once nothing holds them. Then the copy's claim is
        // taken in the same turn of the main thread, so no other start of
        // the session slips in between.
        let op = m.op;
        cx.spawn(async move |this, cx| {
            let Ok(Some((me, provider, session))) = this.update(cx, |t, _| {
                t.copying(op).then(|| {
                    (t.id.clone(), t.provider.clone().unwrap_or_default(), t.session_id.clone())
                })
            }) else {
                return;
            };
            let busy = cx.update(|cx| other_writer(&me, &provider, session.as_deref(), cx));
            let _ = this.update(cx, |t, cx| {
                if !t.copying(op) {
                    return;
                }
                if let Some(why) = busy {
                    t.fail_move(why, cx);
                } else if let Some(session) = session.as_deref()
                    && Copying::any(t.provider.as_deref().unwrap_or_default(), session)
                {
                    // An earlier copy of the session is still being kept
                    // or undone.
                    t.copy_again_later(op, tries, cx);
                } else {
                    t.launch_move_copy(tries, cx);
                }
            });
        })
        .detach();
    }

    /// Start move `op`'s copy again in a moment, if it's still copying.
    fn copy_again_later(&mut self, op: u64, tries: u32, cx: &mut Context<Self>) {
        if tries >= NOT_READY_TRIES {
            return self.fail_move("an earlier copy of its session didn't finish".to_owned(), cx);
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOT_READY_RETRY).await;
            let _ = this.update(cx, |t, cx| {
                if t.copying(op) {
                    t.start_move_copy(tries + 1, cx);
                }
            });
        })
        .detach();
    }

    /// Whether move `op` is current and copying, in this thread of the app.
    fn copying(&self, op: u64) -> bool {
        !self.moves_detached
            && self
                .account_move
                .as_ref()
                .is_some_and(|m| m.op == op && m.stage == MoveStage::Copying && m.failed.is_none())
    }

    /// Run the copy for the current move, with a token of its own.
    fn launch_move_copy(&mut self, tries: u32, cx: &mut Context<Self>) {
        let Some(m) = self.account_move.clone() else { return };
        let provider = self.provider.clone().unwrap_or_default();
        let (Some(session_id), Some(from_dir), Some(target)) =
            (self.session_id.clone(), m.from_dir.clone(), m.to_dir.clone())
        else {
            return self.fail_move("there's no session to copy".to_owned(), cx);
        };
        // Never from another account's folder: the destination's own is
        // where it's already there, which the copy finds first.
        let others = agent::accounts::other_folders(&provider, &m.from);
        let fence = fence_of(&self.id);
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        fence.store(token, Ordering::Release);
        let serving = crate::plugins::registry::serving_serial(&provider, cx);
        // Nobody else starts this session meanwhile, until the copy is kept
        // or undone.
        let claim = Copying::begin(&provider, &session_id, &self.id);
        let op = m.op;
        let task = cx.background_spawn({
            let target = target.clone();
            async move {
                let to = m.to;
                let check = || {
                    if fence.load(Ordering::Acquire) != token {
                        return MoveCheck::Stale;
                    }
                    let admission = agent::accounts::admission_for(&provider, &to, serving);
                    destination_check(&provider, &to, Some(&target), admission)
                };
                let tag = format!("{}-{token}", std::process::id());
                let result = config_dir::copy_for_move(
                    &session_id,
                    &from_dir,
                    &target,
                    &others,
                    &tag,
                    &check,
                );
                (result, claim)
            }
        });
        cx.spawn(async move |this, cx| {
            let (result, claim) = task.await;
            let (published, outcome) = match result {
                Ok(config_dir::MoveCopy::Published(published)) => (Some(published), Ok(true)),
                Ok(config_dir::MoveCopy::AlreadyThere) => (None, Ok(false)),
                Err(err) => (None, Err(err)),
            };
            // The one decision: the thread, if it's still there and still
            // making this move, takes the copy; otherwise it's undone.
            let keep = this
                .update(cx, |t, cx| t.move_copied(op, token, tries, &target, outcome, cx))
                .unwrap_or(false);
            cx.background_spawn(async move {
                if let Some(published) = published {
                    if keep {
                        published.keep();
                    } else if let Err(err) = published.undo() {
                        log!("[thread] account move {op}: couldn't undo its copy: {err:#}");
                    }
                }
                drop(claim);
            })
            .await;
        })
        .detach();
    }

    /// The copy for move `op`, with fence token `token`, is done: whether
    /// the thread takes what it published (only if it's still this move's
    /// current copy, in this thread of the app).
    fn move_copied(
        &mut self,
        op: u64,
        token: u64,
        tries: u32,
        target: &Path,
        result: Result<bool, MoveCopyError>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.copying(op) || !fence_holds(&self.id, token) {
            log!("[thread {}] account move {op}: an obsolete copy finished, undone", self.id);
            return false;
        }
        let provider = self.provider.as_deref().unwrap_or(agent::CLAUDE);
        let to = self.account_move.as_ref().map(|m| agent::accounts::name(provider, &m.to));
        let to = to.unwrap_or_default();
        match result {
            Ok(copied) => {
                log!(
                    "[thread {}] account move {op}: session in {} ({})",
                    self.id,
                    config_dir::tidy(target),
                    if copied { "copied" } else { "already there" }
                );
                if let Some(m) = self.account_move.as_mut() {
                    m.stage = MoveStage::Resuming;
                }
                self.persist_dirty = true;
                self.release_outbox(cx);
                cx.emit(ThreadEvent::MetadataChanged);
                cx.notify();
                return true;
            }
            // A newer copy of the same move runs (a restore started one).
            Err(MoveCopyError::Checked(MoveCheck::Stale)) => {
                log!("[thread {}] account move {op}: superseded before publishing", self.id);
            }
            Err(MoveCopyError::Checked(MoveCheck::NotReady)) => {
                self.start_move_copy(tries + 1, cx);
            }
            Err(MoveCopyError::Checked(MoveCheck::Held(why))) => self.fail_move(why, cx),
            Err(MoveCopyError::Checked(MoveCheck::Current)) => {
                self.fail_move("its copy stopped".to_owned(), cx);
            }
            Err(MoveCopyError::SourceMissing(dir)) => self.fail_move(
                format!("its session isn't in {}, where it last ran", config_dir::tidy(&dir)),
                cx,
            ),
            Err(MoveCopyError::OtherAccount(dir)) => self.fail_move(
                format!(
                    "its session is in {}, another account's folder, which isn't read",
                    config_dir::tidy(&dir)
                ),
                cx,
            ),
            Err(MoveCopyError::Diverged(file)) => {
                let from = self.account_move.as_ref().map(|m| m.from.clone()).unwrap_or_default();
                let from = agent::accounts::name(provider, &from);
                self.fail_move_with(
                    format!(
                        "{to} has its own copy of this session with what this thread doesn't \
                         ({}), which isn't written over",
                        config_dir::tidy(&file)
                    ),
                    &format!(
                        "Pick {from} in its model menu to stay there; picking {to} again won't \
                         help while that copy is there. A new thread can start on {to}."
                    ),
                    cx,
                );
            }
            Err(MoveCopyError::Failed(err)) => {
                self.fail_move(format!("couldn't copy its session: {err:#}"), cx);
            }
        }
        false
    }

    /// The process started on the destination reported session
    /// `session_id`, and how the event is taken in: it commits the move if
    /// it's this thread's session (a fork's new one, for a fork that hasn't
    /// run yet) and the destination is still the one picked; otherwise the
    /// move fails, and the process goes.
    pub(super) fn move_session_reported(
        &mut self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Reported {
        let Some(m) = self.account_move.as_ref() else { return Reported::Take };
        let current = self.session.as_ref().and_then(|s| s.plugin_id_for_request());
        if m.stage != MoveStage::Resuming || current.is_none() || m.target.as_deref() != current {
            return Reported::Take;
        }
        if self.moves_detached {
            return Reported::Refused;
        }
        if self.fork_pending || self.session_id.as_deref() == Some(session_id) {
            if let Some(m) = self.account_move.as_mut() {
                m.reported = Some(session_id.to_owned());
            }
            self.persist_dirty = true;
            return match self.commit_reported_move(0, cx) {
                Commit::Done => Reported::Take,
                // A fork's new session is the destination's only: it's the
                // thread's when the move commits, with the account.
                Commit::Waiting if self.session_id.as_deref() == Some(session_id) => Reported::Take,
                Commit::Waiting => Reported::Deferred,
                Commit::Failed => Reported::Refused,
            };
        }
        log!(
            "[thread {}] account move {}: the destination reported session {session_id}, not {:?}",
            self.id,
            m.op,
            self.session_id
        );
        self.retire_current(cx);
        self.fail_move(
            "Claude Code started another session there instead of resuming this one".to_owned(),
            cx,
        );
        Reported::Refused
    }

    /// Commit a move whose destination process reported the session, once
    /// the destination is known to still be the account and folder picked:
    /// while its provider isn't ready, it looks again in a moment (the
    /// process goes on meanwhile, its messages held).
    fn commit_reported_move(&mut self, tries: u32, cx: &mut Context<Self>) -> Commit {
        if self.moves_detached {
            return Commit::Waiting;
        }
        let Some(m) = self.account_move.as_ref().filter(|m| {
            m.stage == MoveStage::Resuming && m.reported.is_some() && m.failed.is_none()
        }) else {
            return Commit::Waiting;
        };
        let why = match self.move_destination(m, cx) {
            MoveCheck::Current => {
                self.commit_move(cx);
                return Commit::Done;
            }
            MoveCheck::Stale => return Commit::Waiting,
            MoveCheck::NotReady if tries < NOT_READY_TRIES => {
                let op = m.op;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(NOT_READY_RETRY).await;
                    let _ = this.update(cx, |t, cx| {
                        if t.account_move.as_ref().is_some_and(|m| m.op == op) {
                            t.commit_reported_move(tries + 1, cx);
                        }
                    });
                })
                .detach();
                return Commit::Waiting;
            }
            MoveCheck::NotReady => {
                let provider = self.provider.as_deref().unwrap_or_default();
                format!("{} didn't get ready", agent::accounts::name(provider, &m.to))
            }
            MoveCheck::Held(why) => why,
        };
        if self.session.is_some() {
            self.retire_current(cx);
        }
        self.fail_move(why, cx);
        Commit::Failed
    }

    /// The move is done: the thread is bound to the destination, its
    /// session (if it has one) in the destination's folder.
    fn commit_move(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.account_move.take() else { return };
        log!("[thread {}] account move {}: now on {}", self.id, m.op, m.to);
        let provider = self.provider.as_deref().unwrap_or_default();
        self.account_revision = match agent::accounts::admission(provider, &m.to, cx) {
            Admission::Ready(revision) => revision,
            _ => m.revision,
        };
        self.account = Some(m.to);
        if let Some(session) = m.reported {
            self.take_session_id(session);
        }
        if m.kind == MoveKind::Resume
            && let Some(dir) = m.to_dir
        {
            self.session_dir = Some(dir);
        }
        self.revoke_move_copy();
        self.persist_dirty = true;
        if m.kind == MoveKind::Fresh {
            self.release_outbox(cx);
        }
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
    }

    /// Forget the move: it's over (cancelled).
    fn end_move(&mut self) {
        self.account_move = None;
        self.revoke_move_copy();
        self.persist_dirty = true;
    }

    /// No copy that's running for this thread publishes from now on, and
    /// one that has is undone: its move is over or changing, or this entity
    /// is going (archived or deleted).
    pub fn revoke_move_copy(&self) {
        // The fence is the thread's, by id: a restored thread's own.
        if !self.moves_detached {
            revoke_fence(&self.id);
        }
    }

    /// This entity leaves the app (archived or deleted), though something
    /// may still hold it: its move's copy isn't taken and none starts, its
    /// move goes no further, it sends nothing (its queue is the archive's
    /// to send) and it leaves the thread's fence to a thread restored. A
    /// process it still has counts as writing its session until that
    /// process has exited.
    pub fn detach_moves(&mut self) {
        self.revoke_move_copy();
        self.moves_detached = true;
        self.note_writer();
    }

    /// Count its process, if it has one on its session, as writing that
    /// session until it has exited, whatever happens to the thread: it's
    /// let go ([`Thread::end_process`]) or the thread leaves the app.
    pub(super) fn note_writer(&self) {
        let (Some(session), Some(id)) =
            (self.session.as_ref(), self.session_id.as_deref().filter(|_| !self.fork_pending))
        else {
            return;
        };
        if let Some(process) = session.plugin_id_for_request() {
            note_writer(session.provider(), id, process, &self.id);
        }
    }

    /// The move can't carry on: it holds, with `why`, for the user.
    fn fail_move(&mut self, why: String, cx: &mut Context<Self>) {
        let Some(m) = self.account_move.as_ref() else { return };
        let provider = self.provider.as_deref().unwrap_or(agent::CLAUDE);
        let to = agent::accounts::name(provider, &m.to);
        let from = agent::accounts::name(provider, &m.from);
        let hint = format!("Pick {to} in its model menu to try again, or {from} to stay there.");
        self.fail_move_with(why, &hint, cx);
    }

    /// [`Thread::fail_move`], the notice ending with `hint`: what the user
    /// can do.
    fn fail_move_with(&mut self, why: String, hint: &str, cx: &mut Context<Self>) {
        self.revoke_move_copy();
        let Some(m) = self.account_move.as_mut() else { return };
        let provider = self.provider.as_deref().unwrap_or(agent::CLAUDE);
        let to = agent::accounts::name(provider, &m.to);
        let from = agent::accounts::name(provider, &m.from);
        log!("[thread {}] account move {} failed: {why}", self.id, m.op);
        let queued = if self.outbox.is_empty() { "" } else { " Your messages are still queued." };
        let notice = format!(
            "Couldn't move this thread to {to}: {why}. It's still on {from}.{queued} {hint}"
        );
        m.failed = Some(why);
        self.persist_dirty = true;
        self.notice(notice, true);
        cx.emit(ThreadEvent::MetadataChanged);
        cx.notify();
    }

    /// Carry on with a move after the thread is restored (a restart, in
    /// place or not, or out of the archive): from its stage, the copy again
    /// if it was copying, and the processes it waits for watched again.
    pub fn resume_account_move(&mut self, cx: &mut Context<Self>) {
        if self.newer_builds_move(cx) {
            return;
        }
        let Some(m) = self.account_move.as_ref() else { return };
        if m.stage == MoveStage::Resuming {
            // A process started on the destination comes back adopted (a
            // restart in place) and commits when it reports the session; one
            // that reported it already commits once its destination is known.
            // Otherwise the next message resumes it.
            if m.reported.is_some() {
                self.commit_reported_move(0, cx);
            }
            return;
        }
        self.advance_move(cx);
    }

    /// Send what waits in the queue, now that nothing holds it: a move
    /// ended, or its session is ready on the destination (if that's still
    /// the destination picked).
    pub(super) fn release_outbox(&mut self, cx: &mut Context<Self>) {
        if self.is_running() || self.has_unconfirmed() || self.move_holds_outbox() {
            return;
        }
        if let Some(m) = self.account_move.as_ref() {
            match self.move_destination(m, cx) {
                MoveCheck::Current => {}
                MoveCheck::Held(why) => return self.fail_move(why, cx),
                MoveCheck::NotReady | MoveCheck::Stale => return,
            }
        }
        if let Some(first) = self.outbox.iter().find(|o| Outgoing::sendable(o)).map(|o| o.id) {
            self.send_held(first, cx);
        }
    }

    /// Why this thread can't start a process on its session now: another
    /// thread's move is copying that session (in any folder).
    pub(super) fn session_being_copied(&self) -> Option<String> {
        let session = self.session_id.as_deref().filter(|_| !self.fork_pending)?;
        let provider = self.provider.as_deref()?;
        Copying::by_another(provider, session, &self.id).then(|| {
            "Another thread is moving this conversation's session to another account. Your \
             message is still queued: send it again once that move is done."
                .to_owned()
        })
    }

    /// Whether a process the last build handed over couldn't be taken over
    /// and may be writing this thread's session (see
    /// `Registry::unadopted`): its own, or one let go ([`note_writer`]),
    /// whoever's it was. Another thread's live one is any live writer's
    /// case (see [`other_writer`]); once let go, it's noted.
    fn unadopted_writer(&self) -> bool {
        let registry = crate::processes::global();
        // Its own process, by the handle it holds: whether or not the
        // process has said which session it runs yet.
        if let Some(handle) = &self.session
            && let Some(process) = handle.plugin_id_for_request()
            && registry.unadopted(handle.provider(), process)
        {
            return true;
        }
        let (Some(provider), Some(session)) =
            (self.provider.as_deref(), self.session_id.as_deref())
        else {
            return false;
        };
        lock_writers().iter().any(|w| {
            w.provider == provider
                && w.session == session
                && registry.unadopted(provider, &w.process)
        })
    }

    /// Why this thread can't start a process on its session now (or send
    /// to the one it has): a process the last build handed over on it
    /// couldn't be taken over, and may still be writing it, unseen, until
    /// the app quits. A fork that hasn't run yet holds too: its first
    /// start reads the original's transcript, which that process may be in
    /// the middle of writing, so the fork could begin from a torn last line.
    pub(super) fn session_left_running(&self) -> Option<String> {
        self.unadopted_writer().then(|| {
            let provider = self.session.as_ref().map(|s| s.provider()).or(self.provider.as_deref());
            let agent = agent::plugins::name(provider);
            format!(
                "An earlier {agent} process for this conversation may still be running; quit and \
                 reopen the app to continue it. Your message is still queued."
            )
        })
    }
}

/// How a session a move's destination process reported is taken in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reported {
    /// All of it.
    Take,
    /// All but the session id: a fork's new session, which is the thread's
    /// when the move commits.
    Deferred,
    /// None of it: the process goes.
    Refused,
}

/// How committing a reported move went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Commit {
    Done,
    /// The destination isn't known yet (or there's nothing to commit).
    Waiting,
    /// It failed, for the user; the destination's process went.
    Failed,
}

/// A process that may still write a session though no thread in the app
/// has it any more: let go, or its thread archived or deleted.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Writer {
    provider: String,
    session: String,
    process: String,
    /// The thread that had it.
    thread: String,
}

/// The [`Writer`]s, each until its process has exited (only seeing it exit
/// lets it go: see `Registry::running`). Handed to the next build across a
/// restart in place, which takes the processes over too.
static WRITERS: Mutex<Vec<Writer>> = Mutex::new(Vec::new());

fn lock_writers() -> std::sync::MutexGuard<'static, Vec<Writer>> {
    WRITERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Count `process` of `provider`, thread `thread`'s, as writing `session`
/// until it has exited.
fn note_writer(provider: &str, session: &str, process: &str, thread: &str) {
    let mut writers = lock_writers();
    writers.retain(|w| process_alive(&w.provider, &w.process));
    let writer = Writer {
        provider: provider.to_owned(),
        session: session.to_owned(),
        process: process.to_owned(),
        thread: thread.to_owned(),
    };
    if !writers.contains(&writer) {
        writers.push(writer);
    }
}

/// Whether a process [`note_writer`] noted still writes `provider`'s
/// `session` (those that have exited are forgotten).
fn noted_writer(provider: &str, session: &str) -> bool {
    let mut writers = lock_writers();
    writers.retain(|w| process_alive(&w.provider, &w.process));
    writers.iter().any(|w| w.provider == provider && w.session == session)
}

/// Thread `thread`'s own processes of `provider` that it let go and that
/// haven't exited.
fn own_writers(provider: &str, thread: &str) -> Vec<String> {
    let mut writers = lock_writers();
    writers.retain(|w| process_alive(&w.provider, &w.process));
    writers
        .iter()
        .filter(|w| w.provider == provider && w.thread == thread)
        .map(|w| w.process.clone())
        .collect()
}

/// The writers that haven't exited, for the next build.
pub fn writers() -> Vec<Writer> {
    let mut writers = lock_writers();
    writers.retain(|w| process_alive(&w.provider, &w.process));
    writers.clone()
}

/// Take over the writers the last build handed over, with their processes.
pub fn adopt_writers(handed: Vec<Writer>) {
    lock_writers().extend(handed);
}

/// [`MoveCheck`] for `provider`'s account `to`, admitted as `admission`
/// says, and picked on folder `to_dir`.
fn destination_check(
    provider: &str,
    to: &str,
    to_dir: Option<&Path>,
    admission: Admission,
) -> MoveCheck {
    match admission {
        Admission::Ready(_) => {}
        Admission::Pending => return MoveCheck::NotReady,
        Admission::Hold(why) => return MoveCheck::Held(why),
    }
    if to_dir.is_none() || agent::accounts::folder_of(provider, to).as_deref() != to_dir {
        let name = agent::accounts::name(provider, to);
        return MoveCheck::Held(format!("{name}'s folder changed since you picked it"));
    }
    MoveCheck::Current
}

/// Why thread `me` can't copy `provider`'s `session` now: something else
/// writes it, in any folder. That's another of the app's threads with a
/// process on it, or with processes of its own move still exiting, or a
/// process no thread has any more that hasn't exited ([`note_writer`]). A
/// fork that hasn't run yet only reads it.
fn other_writer(me: &str, provider: &str, session: Option<&str>, cx: &App) -> Option<String> {
    let session = session?;
    let in_threads = cx.try_global::<crate::app_state::AppStateHandle>().is_some_and(|state| {
        state.0.read(cx).all_threads().any(|t| {
            let t = t.read(cx);
            t.id != me
                && !t.fork_pending
                && t.session_id.as_deref() == Some(session)
                && (t.session.is_some()
                    || t.account_move.as_ref().is_some_and(|m| !m.retiring.is_empty()))
        })
    });
    (in_threads || noted_writer(provider, session)).then(|| {
        "another thread is still running this session; once it has stopped, pick the account \
         again"
            .to_owned()
    })
}

/// Whether `provider`'s threads move between accounts by the host copying
/// their session: Claude Code's (Codex's come with stage 4).
fn moves_by_copy(provider: &str) -> bool {
    provider == agent::CLAUDE || (cfg!(test) && provider.starts_with("test.accounts.move"))
}

/// Whether a provider's process `id` (its session) is still running: until
/// it's seen to exit, even once its provider has let it go.
fn process_alive(provider: &str, id: &str) -> bool {
    #[cfg(test)]
    if let Some(alive) = lock_alive_for_test().get(id) {
        return *alive;
    }
    crate::processes::global().running(provider, id)
}

/// Processes tests count as running, or not, in place of the registry's, by
/// id (each test's ids are its own).
#[cfg(test)]
static ALIVE_FOR_TEST: Mutex<std::collections::BTreeMap<String, bool>> =
    Mutex::new(std::collections::BTreeMap::new());

#[cfg(test)]
fn lock_alive_for_test() -> std::sync::MutexGuard<'static, std::collections::BTreeMap<String, bool>>
{
    ALIVE_FOR_TEST.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
thread_local! {
    /// The ids this test thread has said anything about.
    static KNOWN_FOR_TEST: std::cell::RefCell<std::collections::HashSet<String>> =
        std::cell::RefCell::default();
}

/// Count `ids` as running, and every other process this test thread named
/// before as exited (`None`: ask the registry again about them all).
#[cfg(test)]
pub(super) fn alive_for_test(ids: Option<&[&str]>) {
    KNOWN_FOR_TEST.with_borrow_mut(|known| {
        let mut alive = lock_alive_for_test();
        match ids {
            None => {
                for id in known.drain() {
                    alive.remove(&id);
                }
            }
            Some(ids) => {
                known.extend(ids.iter().map(|id| (*id).to_owned()));
                for id in known.iter() {
                    alive.insert(id.clone(), ids.contains(&id.as_str()));
                }
            }
        }
    });
}

/// The threads waiting for a process to exit, by process (provider,
/// session id), and the processes whose grace timer is running.
#[derive(Default)]
struct ExitWatch {
    waiting: HashMap<(String, String), WeakEntity<Thread>>,
    /// The thread to tell when a grace timer runs out, by process: the
    /// newest to wait for it.
    graced: HashMap<(String, String), WeakEntity<Thread>>,
    listening: bool,
}

impl Global for ExitWatch {}

/// Take `thread`'s move on once process `id` of `provider` exits, and end
/// the process if it hasn't after [`RETIRE_GRACE`].
fn watch_retiring(provider: &str, id: &str, thread: WeakEntity<Thread>, cx: &mut App) {
    let key = (provider.to_owned(), id.to_owned());
    let watch = cx.default_global::<ExitWatch>();
    watch.waiting.insert(key.clone(), thread.clone());
    let arm = watch.graced.insert(key, thread).is_none();
    if !std::mem::replace(&mut watch.listening, true) {
        // Fired once a process's group is gone, listed or forgotten: a map
        // lookup unless it's one being waited for. One missed is caught by
        // its grace.
        crate::processes::on_gone(cx, process_gone);
        // Waited for before the last build's processes were adopted: one
        // that wasn't handed over is gone, and nothing else says so.
        crate::processes::after_adoption(cx, |cx| {
            let keys: Vec<(String, String)> = cx
                .try_global::<ExitWatch>()
                .map(|w| w.waiting.keys().cloned().collect())
                .unwrap_or_default();
            for (plugin, id) in keys {
                process_gone(&plugin, &id, cx);
            }
        });
    }
    if arm {
        arm_retire_grace(provider.to_owned(), id.to_owned(), cx);
    }
}

/// Process `id` of `plugin` may be gone: the move waiting for it, if one
/// is and it is, goes on.
fn process_gone(plugin: &str, id: &str, cx: &mut App) {
    let key = (plugin.to_owned(), id.to_owned());
    let waits = cx.try_global::<ExitWatch>().is_some_and(|w| w.waiting.contains_key(&key));
    if !waits || process_alive(plugin, id) {
        return;
    }
    let Some(thread) = cx.global_mut::<ExitWatch>().waiting.remove(&key) else { return };
    let id = id.to_owned();
    cx.defer(move |cx| {
        let _ = thread.update(cx, |t, cx| t.move_process_exited(&id, cx));
    });
}

/// After [`RETIRE_GRACE`], a stopped process that hasn't exited is ended by
/// the host (its provider didn't: it's reloading, or failed), and the move
/// looks again, watching it anew if it's still there.
fn arm_retire_grace(provider: String, id: String, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(RETIRE_GRACE).await;
        if process_alive(&provider, &id) {
            log!("[agent] {id} hasn't exited since it was stopped: ending it");
            crate::processes::global().kill(&provider, &id, None);
        }
        cx.update(|cx| {
            let key = (provider, id);
            let thread = cx
                .has_global::<ExitWatch>()
                .then(|| cx.global_mut::<ExitWatch>().graced.remove(&key))
                .flatten();
            if let Some(thread) = thread {
                let _ = thread.update(cx, |t, cx| t.move_process_exited(&key.1, cx));
            }
        });
    })
    .detach();
}

/// A thread's copy fence (see the module docs), shared by every entity of
/// the thread.
type MoveFence = Arc<AtomicU64>;

/// The next copy's token: never 0, which no copy has.
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Every thread's fence while a copy of its may run, by thread id.
static FENCES: Mutex<Option<HashMap<String, MoveFence>>> = Mutex::new(None);

/// Thread `id`'s fence, made if it has none.
fn fence_of(id: &str) -> MoveFence {
    let mut fences = FENCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let fence = fences.get_or_insert_with(Default::default).entry(id.to_owned()).or_default();
    Arc::clone(fence)
}

/// Whether thread `id`'s fence still holds `token`.
fn fence_holds(id: &str, token: u64) -> bool {
    let fences = FENCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    fences.as_ref().and_then(|f| f.get(id)).is_some_and(|f| f.load(Ordering::Acquire) == token)
}

/// Close thread `id`'s fence to every copy that has one, and forget it: a
/// later copy gets a new fence.
fn revoke_fence(id: &str) {
    let mut fences = FENCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(fence) = fences.as_mut().and_then(|f| f.remove(id)) {
        fence.store(0, Ordering::Release);
    }
}

/// A copy of a session that runs, or whose publication waits to be kept
/// or undone: (provider, session, thread). While there's one, no other
/// copy of the session runs and no other thread starts it.
struct Copying(String, String, String);

/// The copies running ([`Copying`]).
static COPYING: Mutex<Vec<(String, String, String)>> = Mutex::new(Vec::new());

fn copying() -> std::sync::MutexGuard<'static, Vec<(String, String, String)>> {
    COPYING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Copying {
    fn begin(provider: &str, session: &str, thread: &str) -> Self {
        let entry = (provider.to_owned(), session.to_owned(), thread.to_owned());
        copying().push(entry.clone());
        Self(entry.0, entry.1, entry.2)
    }

    /// Whether any copy of `provider`'s `session` runs.
    fn any(provider: &str, session: &str) -> bool {
        copying().iter().any(|(p, s, _)| p == provider && s == session)
    }

    /// Whether a thread other than `thread` copies `provider`'s `session`.
    fn by_another(provider: &str, session: &str, thread: &str) -> bool {
        copying().iter().any(|(p, s, t)| p == provider && s == session && t != thread)
    }
}

impl Drop for Copying {
    fn drop(&mut self) {
        let mut copying = copying();
        if let Some(ix) =
            copying.iter().position(|(p, s, t)| *p == self.0 && *s == self.1 && *t == self.2)
        {
            copying.swap_remove(ix);
        }
    }
}

/// What a test's fake start was asked for: (thread, account, resume,
/// fork).
#[cfg(test)]
pub(super) type FakeStart = (String, Option<String>, Option<String>, bool);

#[cfg(test)]
thread_local! {
    /// Starts tests make without a provider: each one recorded.
    static FAKE_STARTS: std::cell::RefCell<Option<Vec<FakeStart>>> =
        const { std::cell::RefCell::new(None) };
}

/// Have starts on this test thread make a process-less session and record
/// what they were asked for (`false`: start for real again).
#[cfg(test)]
pub(super) fn fake_starts(on: bool) {
    FAKE_STARTS.set(on.then(Vec::new));
}

/// The starts recorded since [`fake_starts`].
#[cfg(test)]
pub(super) fn started() -> Vec<FakeStart> {
    FAKE_STARTS.with_borrow(|s| s.clone().unwrap_or_default())
}

/// A started session with no process behind it, if starts are faked: its
/// provider session id is `<thread>-fake-<n>` (session routes are
/// process-wide, so each test's are its own).
#[cfg(test)]
pub(super) fn fake_start(
    thread: &str,
    config: &agent::StartConfig,
) -> Option<(agent::AgentSession, futures::channel::mpsc::UnboundedReceiver<agent::AgentEvent>)> {
    let n = FAKE_STARTS.with_borrow_mut(|starts| {
        let starts = starts.as_mut()?;
        starts.push((
            thread.to_owned(),
            config.account.clone(),
            config.resume.clone(),
            config.fork_session,
        ));
        Some(starts.len())
    })?;
    Some(agent::AgentSession::adopt(agent::Handoff::Plugin(agent::plugins::PluginHandoff {
        plugin: config.provider.clone(),
        id: format!("{thread}-fake-{n}"),
        thread: thread.to_owned(),
        cwd: config.cwd.display().to_string(),
        held: Vec::new(),
        pid: 0,
        echoes: false,
    })))
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, TestAppContext};

    use super::*;
    use crate::{
        agent::{AgentEvent, PermissionMode, TurnResult},
        thread::{Handover, ItemKind, OutgoingState},
    };

    /// A provider of the test's own that moves sessions by copy, with
    /// Main, Work and Personal, each on its own folder under `root`.
    struct Accounts {
        p: String,
        root: PathBuf,
    }

    impl Accounts {
        fn new(name: &str, cx: &mut App) -> Self {
            let p = format!("test.accounts.move-{name}");
            agent::accounts::forget_for_test(&p);
            cx.default_global::<crate::plugins::config::UiConfig>();
            cx.set_global(crate::plugins::registry::PluginRegistry {
                ready: true,
                ..Default::default()
            });
            agent::plugins::load_for_test(&p);
            agent::plugins::provide(
                &p,
                None,
                r#"{"name":"T","available":true,"models":[{"value":"m"}]}"#,
            )
            .unwrap();
            let root = std::env::temp_dir().join(format!("hal-move-{}", uuid::Uuid::new_v4()));
            let accounts = Self { p, root };
            accounts.publish(&["main", "work", "personal"], &[]);
            fake_starts(true);
            agent::plugins::swallow_deliveries_for_test(true);
            alive_for_test(Some(&[]));
            accounts
        }

        /// Publish (acked) these accounts, and these as removed.
        fn publish(&self, ids: &[&str], removed: &[&str]) {
            self.publish_with(ids, removed, |id| self.dir(id));
        }

        /// [`Accounts::publish`], each account on the folder `dir` says.
        fn publish_with(&self, ids: &[&str], removed: &[&str], dir: impl Fn(&str) -> PathBuf) {
            self.publish_by(None, ids, removed, dir);
        }

        /// [`Accounts::publish_with`], as instance `serial` published it:
        /// another than the one serving the provider is not ready.
        fn publish_by(
            &self,
            serial: Option<u64>,
            ids: &[&str],
            removed: &[&str],
            dir: impl Fn(&str) -> PathBuf,
        ) {
            let names: Vec<(&str, &str)> = ids.iter().map(|id| (*id, *id)).collect();
            let mut shake = agent::accounts::handshake_for_test(2, "main", &names);
            shake.used = true;
            for account in &mut shake.list {
                let dir = dir(&account.id);
                std::fs::create_dir_all(&dir).unwrap();
                account.dir = dir.display().to_string();
            }
            shake.removed = removed
                .iter()
                .map(|id| agent::accounts::Removed { id: (*id).into(), name: (*id).into() })
                .collect();
            agent::accounts::publish_acked_by_for_test(&self.p, serial, shake);
        }

        fn dir(&self, account: &str) -> PathBuf {
            self.root.join(account)
        }

        fn transcript(&self, account: &str) -> PathBuf {
            self.dir(account).join("projects/-repo/s1.jsonl")
        }

        fn write(&self, account: &str, text: &str) {
            let path = self.transcript(account);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn read(&self, account: &str) -> Option<String> {
            std::fs::read_to_string(self.transcript(account)).ok()
        }

        /// A thread on `account` with session `s1`, recorded in its
        /// folder.
        fn thread(&self, account: &str, cx: &mut App) -> Entity<Thread> {
            let (p, dir) = (self.p.clone(), self.dir(account));
            let account = account.to_owned();
            cx.new(move |_| {
                let mut t = Thread::with_provider(
                    "/repo".into(),
                    Some(format!("{p}:m")),
                    None,
                    PermissionMode::Auto,
                    Some(p),
                );
                t.session_id = Some("s1".into());
                t.session_dir = Some(dir);
                t.account = Some(account);
                t.push(ItemKind::User {
                    text: "hi".into(),
                    attachments: Vec::new(),
                    sender: None,
                    meta: Default::default(),
                });
                t
            })
        }

        /// The user picks `account` in the thread's model menu and confirms.
        fn pick(&self, t: &mut Thread, account: &str, cx: &mut Context<Thread>) {
            let model = Some(format!("{}:m", self.p));
            t.set_model_account(model, Some(account.into()), Handover::Confirmed, cx).unwrap();
        }
    }

    impl Drop for Accounts {
        fn drop(&mut self) {
            fake_starts(false);
            agent::plugins::swallow_deliveries_for_test(false);
            alive_for_test(None);
            agent::plugins::unload_for_test(&self.p);
            agent::plugins::forget(&self.p);
            agent::accounts::forget_for_test(&self.p);
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn event(t: &mut Thread, event: AgentEvent, cx: &mut Context<Thread>) {
        let generation = t.generation;
        t.handle_event(generation, event, cx);
    }

    fn reports(session: &str) -> AgentEvent {
        AgentEvent::SessionInfo {
            session_id: session.into(),
            cwd: None,
            model: None,
            permission_mode: None,
            skills: Vec::new(),
        }
    }

    fn done() -> AgentEvent {
        AgentEvent::Result(TurnResult { subtype: "success".into(), ..Default::default() })
    }

    fn stage(t: &Thread) -> Option<MoveStage> {
        t.account_move.as_ref().map(|m| m.stage)
    }

    fn failed(t: &Thread) -> Option<String> {
        t.account_move.as_ref().and_then(|m| m.failed.clone())
    }

    /// The last start: (account, resume).
    fn last_start() -> (Option<String>, Option<String>) {
        let (_, account, resume, _) = started().pop().unwrap();
        (account, resume)
    }

    fn user_texts(t: &Thread) -> Vec<String> {
        t.items
            .iter()
            .filter_map(|i| match &i.kind {
                ItemKind::User { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// A → B → A: each move copies from the folder the session last ran
    /// in, resumes on the destination, and commits only when that process
    /// reports the very session; back on A the session continues B's
    /// newest transcript, not A's older copy.
    #[gpui::test]
    fn a_to_b_to_a(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("aba", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| a.pick(t, "work", cx));
        cx.run_until_parked();
        thread.update(cx, |t, cx| {
            assert_eq!(stage(t), Some(MoveStage::Resuming), "{:?}", t.account_move);
            assert_eq!(t.account(), Some("main"), "not moved until the session's resumed");
            assert!(started().is_empty(), "an idle move waits for a message");
            assert_eq!(a.read("work").as_deref(), Some("turn 1\n"));
            t.send("carry on".into(), Vec::new(), cx);
            assert_eq!(last_start(), (Some("work".into()), Some("s1".into())));
            // Not the destination's process: nothing commits.
            event(t, reports("s1"), cx);
            assert_eq!(t.account(), Some("work"));
            assert_eq!(t.session_dir.as_deref(), Some(a.dir("work").as_path()));
            assert!(t.account_move.is_none());
            event(t, done(), cx);
        });
        a.write("work", "turn 1\nturn 2 on work\n");
        thread.update(cx, |t, cx| a.pick(t, "main", cx));
        cx.run_until_parked();
        thread.update(cx, |t, cx| {
            assert_eq!(stage(t), Some(MoveStage::Resuming));
            assert!(t.session.is_none(), "the work process retired");
            assert_eq!(a.read("main").as_deref(), Some("turn 1\nturn 2 on work\n"));
            t.send("and again".into(), Vec::new(), cx);
            assert_eq!(last_start(), (Some("main".into()), Some("s1".into())));
            event(t, reports("s1"), cx);
            assert_eq!(t.account(), Some("main"));
            assert_eq!(t.session_dir.as_deref(), Some(a.dir("main").as_path()));
            assert_eq!(user_texts(t), ["hi", "carry on", "and again"]);
        });
    }

    /// Work is removed while a move's destination process runs its resume
    /// turn there: that process is stale and holds the provider's new
    /// starts. The session report retires it (the move can't commit), and
    /// a conversation on Main waiting meanwhile starts.
    #[gpui::test]
    fn a_retired_destination_lets_waiting_starts_go(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("destination-removed", cx));
        a.write("main", "turn 1\n");
        let mover = cx.update(|cx| a.thread("main", cx));
        let waiting = cx.update(|cx| a.thread("main", cx));
        waiting.update(cx, |t, _| {
            t.session_id = None;
            t.session_dir = None;
        });
        let _state = app_with(&[&mover, &waiting], cx);
        mover.update(cx, |t, cx| a.pick(t, "work", cx));
        cx.run_until_parked();
        mover.update(cx, |t, cx| {
            t.send("carry on".into(), Vec::new(), cx);
            assert_eq!(last_start(), (Some("work".into()), Some("s1".into())));
            assert!(t.is_running());
        });
        // Work removed, and acked: the resume turn runs on a login its
        // account no longer has.
        a.publish(&["main", "personal"], &["work"]);
        cx.update(agent::accounts::retire_stale);
        let waiting_id = waiting.read_with(cx, |t, _| t.id.clone());
        assert!(agent::accounts::stale_elsewhere(&a.p, &waiting_id).is_some());
        let starts = started().len();
        waiting.update(cx, |t, cx| {
            t.send("next".into(), Vec::new(), cx);
            assert_eq!(started().len(), starts, "waits for the stale turn");
            assert!(t.has_provider_pending());
        });
        // The destination reports its session: retired, not committed.
        mover.update(cx, |t, cx| {
            event(t, reports("s1"), cx);
            assert!(t.session.is_none(), "{:?}", failed(t));
        });
        cx.run_until_parked();
        assert!(agent::accounts::stale_elsewhere(&a.p, &waiting_id).is_none());
        assert_eq!(started().len(), starts + 1, "the waiting conversation started");
        assert_eq!(last_start().0.as_deref(), Some("main"));
    }

    /// The session isn't where it last ran, or the copy fails: the move
    /// holds with a notice, never starting a fresh session, and the queue
    /// stays held. Sending from the queue doesn't try again, nor does a
    /// plugin's pick: only the user's pick of the destination does.
    #[gpui::test]
    fn a_missing_source_or_a_disk_error_holds_the_move(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("missing", cx));
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| {
            a.pick(t, "work", cx);
            t.send("waiting".into(), Vec::new(), cx);
        });
        cx.run_until_parked();
        thread.update(cx, |t, cx| {
            let why = failed(t).expect("held");
            assert!(why.contains("isn't in"), "{why}");
            assert_eq!(t.account(), Some("main"));
            assert!(started().is_empty());
            assert_eq!(t.outbox.len(), 1);
            assert_eq!(t.outbox[0].state, OutgoingState::Queued);
            a.write("main", "turn 1\n");
            // Sending the queued message (any plugin may) holds it again.
            let id = t.outbox[0].id;
            t.send_queued(id, cx);
            t.send_queued(9999, cx);
            assert!(failed(t).is_some(), "not tried again");
            assert!(started().is_empty());
            assert_eq!(t.outbox.len(), 1);
            let model = Some(format!("{}:m", a.p));
            let refused =
                t.set_model_account(model, Some("work".into()), Handover::Unconfirmed, cx);
            assert!(refused.unwrap_err().contains("Only you"));
            assert!(failed(t).is_some());
            // A disk error next: Work's `projects` is a file.
            std::fs::write(a.dir("work").join("projects"), "not a folder").unwrap();
            a.pick(t, "work", cx);
            assert!(failed(t).is_none(), "tried again");
        });
        cx.run_until_parked();
        thread.update(cx, |t, cx| {
            let why = failed(t).expect("held again");
            assert!(why.contains("couldn't copy"), "{why}");
            assert!(started().is_empty());
            assert_eq!(t.outbox.len(), 1);
            std::fs::remove_file(a.dir("work").join("projects")).unwrap();
            a.pick(t, "work", cx);
        });
        cx.run_until_parked();
        thread.update(cx, |t, _| {
            assert!(t.account_move.as_ref().is_some_and(|m| m.target.is_some()));
            assert_eq!(last_start(), (Some("work".into()), Some("s1".into())));
            assert!(t.outbox.is_empty(), "the message resumed it");
        });
    }

    /// A destination that holds its starts (its folder is another
    /// account's) isn't moved to. One that starts holding, is removed, or
    /// moves to another folder while the copy runs holds the move, and
    /// nothing is published.
    #[gpui::test]
    fn a_held_destination_holds(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("held", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| {
            agent::accounts::hold_for_test(&a.p, "work", "personal");
            let model = Some(format!("{}:m", a.p));
            t.set_model_account(model, Some("work".into()), Handover::Confirmed, cx).unwrap();
            assert!(t.account_move.is_none(), "not started");
            assert!(t.items.iter().any(|i| matches!(&i.kind,
                ItemKind::Notice { text, .. } if text.contains("can't move to"))));
        });
        let elsewhere = a.root.join("work-elsewhere");
        type Change<'a> = (&'static str, Box<dyn Fn() + 'a>);
        let changes: [Change<'_>; 3] = [
            ("same folder", Box::new(|| agent::accounts::hold_for_test(&a.p, "work", "personal"))),
            ("removed", Box::new(|| a.publish(&["main", "personal"], &["work"]))),
            // Only Settings moves an account's folder: a list that moves
            // one on its own breaks the record, and holds every message.
            (
                "aren't known now",
                Box::new(|| {
                    a.publish_with(&["main", "work", "personal"], &[], |id| match id {
                        "work" => elsewhere.clone(),
                        id => a.dir(id),
                    });
                }),
            ),
        ];
        for (expected, change) in changes {
            thread.update(cx, |t, cx| {
                agent::accounts::forget_for_test(&a.p);
                a.publish(&["main", "work", "personal"], &[]);
                a.pick(t, "work", cx);
                assert_eq!(stage(t), Some(MoveStage::Copying));
                // While the copy waits for the background.
                change();
            });
            cx.run_until_parked();
            thread.update(cx, |t, _| {
                let why = failed(t).unwrap_or_default();
                assert!(why.contains(expected), "{expected}: {why}");
                assert_eq!(a.read("work"), None, "{expected}: nothing published");
                assert!(!elsewhere.join("projects/-repo/s1.jsonl").exists());
                assert_eq!(t.account(), Some("main"));
            });
        }
    }

    /// Change folder… on the destination while the copy waits (Main, the
    /// only account, picked for a thread not bound yet): the folder picked
    /// isn't Main's any more, so nothing is published there.
    #[gpui::test]
    fn a_destination_moved_in_settings_holds_the_move(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("dest-changed", cx));
        agent::accounts::forget_for_test(&a.p);
        a.publish(&["main"], &[]);
        a.write("old", "turn 1\n");
        let thread = cx.update(|cx| a.thread("old", cx));
        thread.update(cx, |t, _| t.account = None);
        let elsewhere = a.root.join("main-elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        thread.update(cx, |t, cx| {
            a.pick(t, "main", cx);
            assert_eq!(stage(t), Some(MoveStage::Copying), "{:?}", failed(t));
            let list = agent::accounts::settings::change_main_folder_for_test(
                &a.p,
                &elsewhere.display().to_string(),
                cx,
            );
            let mut confirmed = list;
            confirmed.revision += 1;
            confirmed.challenge = "0123456789abcdef0123".into();
            agent::accounts::publish_acked_for_test(&a.p, confirmed);
        });
        cx.run_until_parked();
        thread.update(cx, |t, _| {
            let why = failed(t).unwrap_or_default();
            assert!(why.contains("folder changed"), "{why}");
            assert!(!elsewhere.join("projects/-repo/s1.jsonl").exists(), "nothing published");
        });
        agent::accounts::saving_for_test(&a.p, false);
    }

    /// The account the thread is bound to was removed: its session moves
    /// from the folder it last ran in, which is still there.
    #[gpui::test]
    fn a_removed_source_account_still_moves(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("removed", cx));
        a.write("old", "from the removed account\n");
        let thread = cx.update(|cx| a.thread("old", cx));
        a.publish(&["main", "work"], &["old", "personal"]);
        thread.update(cx, |t, cx| a.pick(t, "work", cx));
        cx.run_until_parked();
        thread.update(cx, |t, cx| {
            assert_eq!(stage(t), Some(MoveStage::Resuming), "{:?}", failed(t));
            assert_eq!(a.read("work").as_deref(), Some("from the removed account\n"));
            t.send("hello".into(), Vec::new(), cx);
            event(t, reports("s1"), cx);
            assert_eq!(t.account(), Some("work"));
        });
    }

    /// A second pick while the copy runs: the first copy is fenced off and
    /// publishes nothing, and the move goes to the newest pick.
    #[gpui::test]
    fn a_second_pick_during_the_copy_wins(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("second", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| {
            a.pick(t, "work", cx);
            let first = t.account_move.as_ref().unwrap().op;
            a.pick(t, "personal", cx);
            assert!(t.account_move.as_ref().unwrap().op > first);
        });
        cx.run_until_parked();
        thread.update(cx, |t, _| {
            assert_eq!(stage(t), Some(MoveStage::Resuming));
            assert_eq!(t.account_move.as_ref().unwrap().to, "personal");
            assert_eq!(a.read("personal").as_deref(), Some("turn 1\n"));
            assert_eq!(a.read("work"), None, "the obsolete copy published nothing");
        });
    }

    /// Confirming mid-turn: the old account's turn finishes, and its
    /// `Result` and its process's exit take the move on, but nothing it
    /// says commits the move, and messages sent meanwhile wait.
    #[gpui::test]
    fn confirming_mid_turn_lets_the_turn_finish(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("midturn", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| {
            t.send("first".into(), Vec::new(), cx);
            let source = started().pop().unwrap();
            assert_eq!(source.1.as_deref(), Some("main"));
            assert!(t.is_running());
            a.pick(t, "work", cx);
            assert_eq!(stage(t), Some(MoveStage::Retiring));
            assert!(t.session.is_some(), "its turn goes on");
            t.send("meanwhile".into(), Vec::new(), cx);
            assert_eq!(t.outbox.len(), 1);
            assert_eq!(t.outbox[0].state, OutgoingState::Queued, "held, not steered");
            // The source says which session it runs: that's no commit.
            event(t, reports("s1"), cx);
            assert_eq!(t.account(), Some("main"));
            let source = format!("{}-fake-1", t.id);
            alive_for_test(Some(&[&source]));
            event(t, done(), cx);
            assert!(t.session.is_none(), "stopped once its turn ended");
            assert_eq!(stage(t), Some(MoveStage::Retiring), "waits for it to exit");
            assert_eq!(t.account_move.as_ref().unwrap().retiring, [source.clone()]);
            alive_for_test(Some(&[]));
            t.move_process_exited(&source, cx);
            assert_eq!(stage(t), Some(MoveStage::Copying));
        });
        cx.run_until_parked();
        thread.update(cx, |t, cx| {
            // The held message resumed it on Work.
            assert_eq!(last_start(), (Some("work".into()), Some("s1".into())));
            event(t, reports("s1"), cx);
            assert_eq!(t.account(), Some("work"));
            assert_eq!(user_texts(t), ["hi", "first", "meanwhile"]);
        });
    }

    /// Going back to A while A → B is resuming: B's process goes at once,
    /// its message may have been delivered (held for the user, never sent
    /// again on its own), its late report is ignored, and the thread stays
    /// on A once that process has exited.
    #[gpui::test]
    fn cancelling_while_the_destination_is_resuming(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("cancel", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| a.pick(t, "work", cx));
        cx.run_until_parked();
        thread.update(cx, |t, cx| {
            t.send("on work".into(), Vec::new(), cx);
            let generation = t.generation;
            let target = format!("{}-fake-1", t.id);
            alive_for_test(Some(&[&target]));
            a.pick(t, "main", cx);
            assert!(t.session.is_none(), "the destination's process went");
            assert_eq!(stage(t), Some(MoveStage::Retiring));
            assert!(t.outbox.iter().any(|o| o.unconfirmed), "may have been delivered");
            // Its late report changes nothing.
            t.handle_event(generation, reports("s1"), cx);
            assert_eq!(t.account(), Some("main"));
            // Another message waits behind the uncertain one.
            t.send("next".into(), Vec::new(), cx);
            alive_for_test(Some(&[]));
            t.move_process_exited(&target, cx);
            assert!(t.account_move.is_none(), "back on main");
            assert_eq!(t.account(), Some("main"));
            assert_eq!(started().len(), 1, "nothing sent again on its own");
            assert_eq!(t.outbox.len(), 2);
        });
    }

    /// The destination reports another session than the thread's: the
    /// move holds, the process goes, and its message may have been
    /// delivered.
    #[gpui::test]
    fn another_session_from_the_destination_holds(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("other-session", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| a.pick(t, "work", cx));
        cx.run_until_parked();
        thread.update(cx, |t, cx| {
            t.send("on work".into(), Vec::new(), cx);
            event(t, reports("s2"), cx);
            assert!(failed(t).is_some_and(|w| w.contains("another session")));
            assert_eq!(t.session_id.as_deref(), Some("s1"));
            assert_eq!(t.account(), Some("main"));
            assert!(t.session.is_none());
            assert!(t.outbox.iter().any(|o| o.unconfirmed));
        });
    }

    /// Fresh: a process that hasn't said its session yet has none to copy.
    /// It retires, and the thread binds to the destination, where its held
    /// messages start a new session.
    #[gpui::test]
    fn a_fresh_move_starts_over_on_the_destination(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("fresh", cx));
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| {
            t.session_id = None;
            t.send("first".into(), Vec::new(), cx);
            assert!(t.has_started());
            t.queue_from("second".into(), Vec::new(), None, cx);
            a.pick(t, "work", cx);
            assert_eq!(t.account_move.as_ref().map(|m| m.kind), Some(MoveKind::Fresh));
            event(t, done(), cx);
            assert!(t.account_move.is_none(), "nothing to copy");
            assert_eq!(t.account(), Some("work"));
            assert_eq!(last_start(), (Some("work".into()), None));
            assert_eq!(user_texts(t), ["hi", "first", "second"]);
        });
    }

    /// A thread that holds its first message but never started just binds
    /// to the account picked, keeping the message (nothing to copy).
    #[gpui::test]
    fn a_held_first_message_goes_to_the_new_account(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("first", cx));
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| {
            t.session_id = None;
            t.items.clear();
            agent::accounts::hold_for_test(&a.p, "main", "personal");
            t.send("first".into(), Vec::new(), cx);
            assert_eq!(t.outbox.len(), 1, "held: main can't start");
            a.pick(t, "work", cx);
            assert!(t.account_move.is_none());
            assert_eq!(t.account(), Some("work"));
            let id = t.outbox[0].id;
            t.send_queued(id, cx);
            assert_eq!(last_start(), (Some("work".into()), None));
        });
    }

    /// Only the user moves a thread, and only the user cancels a move: a
    /// plugin's model change keeps the destination, and its pick of the
    /// thread's own account mid-move is refused.
    #[gpui::test]
    fn only_the_user_cancels_a_move(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("authority", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| {
            a.pick(t, "work", cx);
            let model = Some(format!("{}:m", a.p));
            t.set_model_account(model.clone(), None, Handover::Unconfirmed, cx).unwrap();
            assert_eq!(t.account_move.as_ref().unwrap().to, "work");
            let err = t.set_model_account(model, Some("main".into()), Handover::Unconfirmed, cx);
            assert!(err.unwrap_err().contains("Only you"));
            assert_eq!(t.account_move.as_ref().unwrap().to, "work");
        });
    }

    /// A restart in place after the copy and before the destination
    /// reported the session: the move and the process carry on, and its
    /// report commits. A restart that loses the process holds the message
    /// it had as maybe delivered, and the move waits in Resuming.
    #[gpui::test]
    fn a_restart_after_the_copy(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("restart", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| a.pick(t, "work", cx));
        cx.run_until_parked();
        let (bytes, handoff) = thread.update(cx, |t, cx| {
            t.send("on work".into(), Vec::new(), cx);
            let bytes = crate::store::encode_thread(&t.snapshot().unwrap()).unwrap();
            (bytes, t.handoff().unwrap())
        });
        let snapshot = || serde_json::from_slice::<crate::store::ThreadSnapshot>(&bytes).unwrap();
        // In place: adopted.
        let kept = cx.new(|cx| {
            let mut t = Thread::from_snapshot_as_is(snapshot());
            t.adopt(handoff, cx);
            t.resume_account_move(cx);
            t
        });
        kept.update(cx, |t, cx| {
            assert_eq!(stage(t), Some(MoveStage::Resuming));
            assert_eq!(t.move_op, 1);
            event(t, reports("s1"), cx);
            assert_eq!(t.account(), Some("work"));
            assert!(t.account_move.is_none());
        });
        // A cold start: the process is gone.
        let quit = cx.new(|cx| {
            let mut t = Thread::from_snapshot(snapshot());
            t.resume_account_move(cx);
            t
        });
        quit.update(cx, |t, _| {
            assert_eq!(stage(t), Some(MoveStage::Resuming));
            assert_eq!(t.account(), Some("main"));
            assert!(t.outbox.iter().any(|o| o.unconfirmed));
            assert_eq!(started().len(), 1, "nothing sent again");
        });
    }

    /// A restart in place while the old account's turn still runs: the
    /// adopted process keeps its account and finishes its turn, and only
    /// then does the move go on, waiting for it to exit.
    #[gpui::test]
    fn an_adopted_process_keeps_its_account_until_it_retires(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("adopted", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        let (bytes, handoff, source) = thread.update(cx, |t, cx| {
            t.send("first".into(), Vec::new(), cx);
            a.pick(t, "work", cx);
            assert_eq!(stage(t), Some(MoveStage::Retiring));
            let bytes = crate::store::encode_thread(&t.snapshot().unwrap()).unwrap();
            (bytes, t.handoff().unwrap(), format!("{}-fake-1", t.id))
        });
        let snapshot = serde_json::from_slice::<crate::store::ThreadSnapshot>(&bytes).unwrap();
        let adopted = cx.new(|cx| {
            let mut t = Thread::from_snapshot_as_is(snapshot);
            t.adopt(handoff, cx);
            t.resume_account_move(cx);
            t
        });
        adopted.update(cx, |t, cx| {
            assert_eq!(stage(t), Some(MoveStage::Retiring));
            assert!(t.is_running(), "its turn goes on");
            assert_eq!(t.account(), Some("main"));
            assert_eq!(started().len(), 1, "nothing started on Work");
            alive_for_test(Some(&[&source]));
            event(t, done(), cx);
            assert_eq!(t.account_move.as_ref().unwrap().retiring, [source.clone()]);
            alive_for_test(Some(&[]));
            t.move_process_exited(&source, cx);
            assert_eq!(stage(t), Some(MoveStage::Copying));
        });
        cx.run_until_parked();
        adopted.update(cx, |t, _| assert_eq!(stage(t), Some(MoveStage::Resuming)));
    }

    /// A model change that names no account, from anyone, during a move
    /// (under way or failed) changes the model only: the thread stays
    /// bound to its source, and the move (and its hold) survive a reload.
    /// Another provider waits for the move.
    #[gpui::test]
    fn a_model_change_during_a_move_keeps_the_binding(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("model-change", cx));
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| a.pick(t, "work", cx));
        cx.run_until_parked();
        let bytes = thread.update(cx, |t, cx| {
            assert!(failed(t).is_some(), "the source is missing");
            let other = Some(format!("{}:m2", a.p));
            t.set_model_account(other.clone(), None, Handover::Unconfirmed, cx).unwrap();
            assert_eq!(t.model, other);
            assert_eq!(t.account(), Some("main"));
            let m = t.account_move.as_ref().unwrap();
            assert_eq!((m.from.as_str(), m.to.as_str()), ("main", "work"));
            assert!(m.failed.is_some(), "still held");
            let handover =
                t.set_model_account(Some("test.other:x".into()), None, Handover::Confirmed, cx);
            let err = handover.unwrap_err();
            assert!(err.contains("moving"), "{err}");
            crate::store::encode_thread(&t.snapshot().unwrap()).unwrap()
        });
        let row = serde_json::from_slice::<crate::store::ThreadSnapshot>(&bytes).unwrap();
        let loaded = Thread::from_snapshot(row);
        assert_eq!(loaded.account(), Some("main"));
        let m = loaded.account_move().expect("kept");
        assert!(m.failed.is_some() && m.to == "work");
    }

    /// Fresh or Resume is decided once the source's processes have exited:
    /// a first turn that says its session after the pick is copied and
    /// resumed, not started over.
    #[gpui::test]
    fn a_session_reported_while_retiring_is_copied(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("late-session", cx));
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| {
            t.session_id = None;
            t.send("first".into(), Vec::new(), cx);
            a.pick(t, "work", cx);
            assert_eq!(t.account_move.as_ref().map(|m| m.kind), Some(MoveKind::Fresh));
            event(t, reports("s1"), cx);
            a.write("main", "turn 1\n");
            event(t, done(), cx);
            assert_eq!(t.account_move.as_ref().map(|m| m.kind), Some(MoveKind::Resume));
        });
        cx.run_until_parked();
        thread.update(cx, |t, cx| {
            assert_eq!(stage(t), Some(MoveStage::Resuming), "{:?}", failed(t));
            assert_eq!(a.read("work").as_deref(), Some("turn 1\n"));
            t.send("next".into(), Vec::new(), cx);
            assert_eq!(last_start(), (Some("work".into()), Some("s1".into())));
        });
    }

    /// Back to A while an earlier destination's process still retires
    /// (A → B resuming, then C, then A): the late report of B's process
    /// commits nothing, and the move ends once that process has exited.
    #[gpui::test]
    fn cancelling_while_an_earlier_target_retires(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("cancel-retiring", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| a.pick(t, "work", cx));
        cx.run_until_parked();
        thread.update(cx, |t, cx| {
            t.send("on work".into(), Vec::new(), cx);
            let generation = t.generation;
            let target = format!("{}-fake-1", t.id);
            alive_for_test(Some(&[&target]));
            a.pick(t, "personal", cx);
            assert_eq!(t.account_move.as_ref().unwrap().retiring, [target.clone()]);
            a.pick(t, "main", cx);
            assert_eq!(stage(t), Some(MoveStage::Retiring));
            t.handle_event(generation, reports("s1"), cx);
            assert_eq!(t.account(), Some("main"));
            t.move_process_exited("someone-else", cx);
            assert!(t.account_move.is_some(), "still waiting for {target}");
            alive_for_test(Some(&[]));
            t.move_process_exited(&target, cx);
            assert!(t.account_move.is_none());
            assert_eq!(t.account(), Some("main"));
        });
        assert_eq!(a.read("personal"), None);
    }

    /// The exit barrier doesn't hang on one missed exit: after its grace
    /// the process is ended and the move looks again (and again), and a
    /// restart in place watches what it waited for anew.
    #[gpui::test]
    fn the_exit_barrier_looks_again_after_its_grace(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("grace", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        let source = thread.update(cx, |t, cx| {
            t.send("first".into(), Vec::new(), cx);
            let source = format!("{}-fake-1", t.id);
            alive_for_test(Some(&[&source]));
            a.pick(t, "work", cx);
            event(t, done(), cx);
            assert_eq!(t.account_move.as_ref().unwrap().retiring, [source.clone()]);
            source
        });
        cx.run_until_parked();
        cx.executor().advance_clock(RETIRE_GRACE);
        cx.run_until_parked();
        thread.update(cx, |t, _| assert_eq!(stage(t), Some(MoveStage::Retiring)));
        // A restart in place: the old entity is gone, the new one waits.
        let bytes =
            thread.update(cx, |t, _| crate::store::encode_thread(&t.snapshot().unwrap()).unwrap());
        drop(thread);
        let restarted = cx.new(|cx| {
            let row = serde_json::from_slice::<crate::store::ThreadSnapshot>(&bytes).unwrap();
            let mut t = Thread::from_snapshot_as_is(row);
            t.resume_account_move(cx);
            t
        });
        // It exits, and nobody says so: the grace finds out.
        alive_for_test(Some(&[]));
        cx.run_until_parked();
        cx.executor().advance_clock(RETIRE_GRACE);
        cx.run_until_parked();
        restarted.update(cx, |t, _| {
            assert_eq!(stage(t), Some(MoveStage::Resuming), "{source}: {:?}", failed(t));
        });
    }

    /// A process on the session that this run couldn't take over (the
    /// last build handed it over, and adopting it failed) may be writing it
    /// unseen: a move of the session holds, a send on the thread whose
    /// handle is still attached stays queued, and so does another thread's
    /// start of it, each saying quitting and reopening the app clears it. Going back
    /// to its own account still ends the move.
    #[gpui::test]
    fn a_session_left_running_holds_moves_and_starts(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("left-running", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        let other = cx.update(|cx| a.thread("main", cx));
        let _state = app_with(&[&thread, &other], cx);
        thread.update(cx, |t, cx| {
            t.send("first".into(), Vec::new(), cx);
            event(t, reports("s1"), cx);
            event(t, done(), cx);
            let process = t.session.as_ref().unwrap().plugin_id_for_request().unwrap().to_owned();
            crate::processes::global().note_unadopted((a.p.clone(), process));
            // Its handle still attached, an ordinary send goes nowhere.
            let starts = started().len();
            t.send("again".into(), Vec::new(), cx);
            assert_eq!(started().len(), starts, "not started");
            assert_eq!(t.outbox.len(), 1, "still queued");
            assert!(t.session.is_some() && !t.is_running(), "and not sent to it");
            assert!(t.items.iter().any(|i| matches!(&i.kind,
                ItemKind::Notice { text, .. } if text.contains("quit and reopen the app to continue it"))));
            a.pick(t, "work", cx);
            let why = failed(t).unwrap_or_default();
            assert!(why.contains("may still be running"), "{why}");
            assert!(t.items.iter().any(|i| matches!(&i.kind,
                ItemKind::Notice { text, .. } if text.contains("Quit and reopen the app to move it"))));
            assert_eq!(t.account(), Some("main"));
            // Back to its own account: the move ends, nothing copied.
            a.pick(t, "main", cx);
            assert!(t.account_move.is_none(), "{:?}", failed(t));
            assert_eq!(t.outbox.len(), 1, "still queued");
            // Let go: noted as its session's writer.
            t.end_process(cx);
        });
        cx.run_until_parked();
        assert_eq!(a.read("work"), None, "nothing copied");
        let starts = started().len();
        other.update(cx, |t, cx| {
            t.send("elsewhere".into(), Vec::new(), cx);
            assert_eq!(started().len(), starts, "not started");
            assert_eq!(t.outbox.len(), 1, "still queued");
            assert!(t.items.iter().any(|i| matches!(&i.kind,
                ItemKind::Notice { text, .. } if text.contains("quit and reopen the app to continue it"))));
        });
    }

    /// Mid-turn, before its process has said which session it runs, a
    /// thread whose handle's process this run couldn't take over steers
    /// nothing to it: the message stays queued with the notice, and the
    /// handle stays as it is.
    #[gpui::test]
    fn a_send_before_the_first_report_holds_for_a_process_left_running(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("left-running-early", cx));
        let thread = cx.new(|_| Thread::new("/repo".into(), None, None, PermissionMode::Auto));
        thread.update(cx, |t, cx| {
            let model = Some(format!("{}:m", a.p));
            t.set_model_account(model, Some("main".into()), Handover::Confirmed, cx).unwrap();
            t.send("first".into(), Vec::new(), cx);
            assert!(t.is_running());
            assert!(t.session_id.is_none(), "no report yet");
            let process = t.session.as_ref().unwrap().plugin_id_for_request().unwrap().to_owned();
            crate::processes::global().note_unadopted((a.p.clone(), process.clone()));
            let starts = started().len();
            t.send("mid-turn".into(), Vec::new(), cx);
            assert_eq!(started().len(), starts);
            assert_eq!(t.outbox.len(), 1, "queued");
            assert_eq!(t.outbox[0].state, OutgoingState::Queued, "not steered");
            let handle = t.session.as_ref().and_then(|s| s.plugin_id_for_request());
            assert_eq!(handle, Some(process.as_str()), "the handle is untouched");
            assert!(t.items.iter().any(|i| matches!(&i.kind,
                ItemKind::Notice { text, .. } if text.contains("quit and reopen the app to continue it"))));
        });
    }

    /// A move waiting, since before the last build's processes were
    /// adopted, for one that wasn't handed over goes on once they are,
    /// not after its grace: nothing else would say that one is gone.
    #[gpui::test]
    fn adoption_takes_a_waiting_move_on(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("adoption-recheck", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| {
            t.send("first".into(), Vec::new(), cx);
            let source = t.session.as_ref().unwrap().plugin_id_for_request().unwrap().to_owned();
            alive_for_test(Some(&[&source]));
            a.pick(t, "work", cx);
            event(t, done(), cx);
            assert_eq!(t.account_move.as_ref().unwrap().retiring, [source]);
        });
        cx.run_until_parked();
        // It wasn't handed over: gone, though nothing says so.
        alive_for_test(Some(&[]));
        cx.update(crate::processes::adopted);
        cx.run_until_parked();
        thread.update(cx, |t, _| {
            assert_eq!(stage(t), Some(MoveStage::Resuming), "{:?}", failed(t));
        });
    }

    /// An archived thread's copy doesn't publish: the restored thread's
    /// copy replaces it, and cancelling the restored move stops both.
    #[gpui::test]
    fn an_archived_copy_never_publishes(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("archived", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        let bytes = thread.update(cx, |t, cx| {
            a.pick(t, "work", cx);
            assert_eq!(stage(t), Some(MoveStage::Copying));
            // Its copy is under way in the background.
            t.launch_move_copy(0, cx);
            let bytes = crate::store::encode_thread(&t.snapshot().unwrap()).unwrap();
            t.revoke_move_copy();
            bytes
        });
        drop(thread);
        let restored = cx.new(|cx| {
            let row = serde_json::from_slice::<crate::store::ThreadSnapshot>(&bytes).unwrap();
            let mut t = Thread::from_snapshot(row);
            t.resume_account_move(cx);
            t
        });
        restored.update(cx, |t, cx| {
            t.launch_move_copy(0, cx);
            a.pick(t, "main", cx);
            assert!(t.account_move.is_none(), "cancelled");
        });
        cx.run_until_parked();
        assert_eq!(a.read("work"), None, "neither copy published");
        restored.update(cx, |t, _| assert_eq!(t.account(), Some("main")));
    }

    /// A fork that hasn't run yet shares its original's session id: moving
    /// it never writes over the original's newer copy on the destination,
    /// and refuses one that went another way.
    #[gpui::test]
    fn a_pending_fork_never_writes_over_its_original(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("fork-copy", cx));
        a.write("main", "turn 1\n");
        a.write("work", "turn 1\nturn 2 of the original\n");
        let fork = cx.update(|cx| a.thread("main", cx));
        fork.update(cx, |t, cx| {
            t.fork_pending = true;
            a.pick(t, "work", cx);
        });
        cx.run_until_parked();
        fork.update(cx, |t, _| {
            assert_eq!(stage(t), Some(MoveStage::Resuming));
            assert_eq!(a.read("work").as_deref(), Some("turn 1\nturn 2 of the original\n"));
        });
        a.write("personal", "turn 1\nanother way\n");
        a.write("main", "turn 1\nturn 2\n");
        let other = cx.update(|cx| a.thread("main", cx));
        other.update(cx, |t, cx| a.pick(t, "personal", cx));
        cx.run_until_parked();
        other.update(cx, |t, _| {
            assert!(failed(t).is_some_and(|w| w.contains("isn't written over")));
            // The way out: staying on the source.
            assert!(t.items.iter().any(|i| matches!(&i.kind,
                ItemKind::Notice { text, .. } if text.contains("Pick main") && text.contains("stay there"))));
            assert_eq!(a.read("personal").as_deref(), Some("turn 1\nanother way\n"));
        });
    }

    /// While a move copies a session into a folder, another thread on the
    /// same session doesn't start there.
    #[gpui::test]
    fn a_session_being_copied_isnt_started_elsewhere(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("copying", cx));
        let on_work = cx.update(|cx| a.thread("work", cx));
        let copying = Copying::begin(&a.p, "s1", "another-thread");
        on_work.update(cx, |t, cx| {
            assert!(matches!(t.account_admission(cx), Admission::Hold(w) if w.contains("moving")));
            t.send("hello".into(), Vec::new(), cx);
            assert!(started().is_empty());
            assert_eq!(t.outbox.len(), 1, "held");
        });
        drop(copying);
        on_work.update(cx, |t, cx| {
            assert!(matches!(t.account_admission(cx), Admission::Ready(_)));
        });
    }

    /// A thread whose account was removed before its first message went
    /// out, or a fork carrying a recap with no session: a pick binds it to
    /// the new account at once, and its first message goes there.
    #[gpui::test]
    fn a_thread_without_a_session_just_binds(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("unstarted", cx));
        let thread = cx.update(|cx| a.thread("personal", cx));
        thread.update(cx, |t, cx| {
            t.session_id = None;
            t.items.clear();
            a.publish(&["main", "work"], &["personal"]);
            t.send("first".into(), Vec::new(), cx);
            assert_eq!(t.outbox.len(), 1, "held: personal was removed");
            a.pick(t, "work", cx);
            assert!(t.account_move.is_none());
            assert_eq!(t.account(), Some("work"));
            let id = t.outbox[0].id;
            t.send_queued(id, cx);
            assert_eq!(last_start(), (Some("work".into()), None));
        });
        let fork = cx.update(|cx| a.thread("main", cx));
        fork.update(cx, |t, cx| {
            t.session_id = None;
            t.handover_pending = true;
            a.pick(t, "work", cx);
            assert!(t.account_move.is_none());
            assert_eq!(t.account(), Some("work"));
            t.send("go on".into(), Vec::new(), cx);
            assert_eq!(last_start(), (Some("work".into()), None));
        });
    }

    /// A move a newer build wrote (stage 4's Recap) loads, and holds for
    /// the user rather than dropping the thread.
    #[gpui::test]
    fn a_newer_builds_move_holds(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("newer", cx));
        let shapes = [("recap", "recapping"), ("recap", "copying"), ("recap", "resuming")];
        for (kind, stage) in shapes {
            let m: AccountMove = serde_json::from_value(serde_json::json!({
                "op": 2, "from": "main", "from_dir": null, "to": "work",
                "to_dir": a.dir("work"), "kind": kind, "stage": stage, "later": true,
            }))
            .unwrap();
            assert_eq!(m.kind, MoveKind::Unknown);
            let thread = cx.update(|cx| a.thread("main", cx));
            let bytes = thread.update(cx, |t, _| {
                t.account_move = Some(m);
                t.move_op = 2;
                crate::store::encode_thread(&t.snapshot().unwrap()).unwrap()
            });
            let restored = cx.new(|cx| {
                let row = serde_json::from_slice::<crate::store::ThreadSnapshot>(&bytes).unwrap();
                let mut t = Thread::from_snapshot(row);
                t.resume_account_move(cx);
                t
            });
            cx.run_until_parked();
            restored.update(cx, |t, cx| {
                assert!(failed(t).is_some_and(|w| w.contains("newer version")), "{stage}");
                assert_eq!(t.account(), Some("main"));
                t.send("held".into(), Vec::new(), cx);
                assert!(started().is_empty());
                assert_eq!(t.outbox.len(), 1);
            });
        }
    }

    /// Another thread's process still writing the session (running, or
    /// retiring after its own move) stops a move of the same session, here
    /// a fork's that hasn't run yet.
    #[gpui::test]
    fn another_threads_writer_stops_the_copy(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("writer", cx));
        a.write("main", "turn 1\n");
        let original = cx.update(|cx| a.thread("main", cx));
        let fork = cx.update(|cx| a.thread("main", cx));
        cx.update(|cx| {
            let state = cx.new(|cx| {
                crate::app_state::AppState::new(None, crate::store::Index::default(), cx)
            });
            cx.set_global(crate::app_state::AppStateHandle(state.clone()));
            state.update(cx, |s, cx| {
                s.insert_for_test(original.clone(), cx);
                s.insert_for_test(fork.clone(), cx);
            });
        });
        // The original moves too, and its process hasn't exited yet.
        original.update(cx, |t, cx| {
            t.send("first".into(), Vec::new(), cx);
            let process = format!("{}-fake-1", t.id);
            alive_for_test(Some(&[&process]));
            a.pick(t, "work", cx);
            event(t, done(), cx);
            assert!(t.session.is_none());
            assert_eq!(t.account_move.as_ref().unwrap().retiring, [process]);
        });
        fork.update(cx, |t, cx| {
            t.fork_pending = true;
            a.pick(t, "personal", cx);
        });
        cx.run_until_parked();
        fork.update(cx, |t, _| {
            assert!(failed(t).is_some_and(|w| w.contains("another thread")), "{:?}", failed(t));
            assert_eq!(a.read("personal"), None);
        });
    }

    /// A copy whose thread is gone by the time it's published (archived,
    /// deleted) is undone; so is one for a move that's no longer current.
    #[gpui::test]
    fn a_copy_nobody_takes_is_undone(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("undone", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        thread.update(cx, |t, cx| {
            a.pick(t, "work", cx);
            t.launch_move_copy(0, cx);
        });
        drop(thread);
        cx.run_until_parked();
        assert_eq!(a.read("work"), None, "undone");
        let left = std::fs::read_dir(a.dir("work").join("projects/-repo"))
            .map(|r| r.flatten().count())
            .unwrap_or(0);
        assert_eq!(left, 0, "no staging left");
        assert!(!Copying::any(&a.p, "s1"));
        let other = cx.update(|cx| a.thread("main", cx));
        other.update(cx, |t, cx| {
            a.pick(t, "work", cx);
            let op = t.account_move.as_ref().unwrap().op;
            let target = a.dir("work");
            let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
            fence_of(&t.id).store(token, Ordering::Release);
            assert!(!t.move_copied(op + 1, token, 0, &target, Ok(true), cx), "not this move's");
            assert!(!t.move_copied(op, token + 1, 0, &target, Ok(true), cx), "not this copy's");
            assert!(t.move_copied(op, token, 0, &target, Ok(true), cx), "this one's");
        });
    }

    /// A destination process that reports the session while its provider
    /// isn't ready commits once it is, with the process going on meanwhile;
    /// one whose folder changed meanwhile fails, and the process goes.
    #[gpui::test]
    fn a_report_while_the_destination_isnt_ready_commits_later(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("report-later", cx));
        a.write("main", "turn 1\n");
        let all = ["main", "work", "personal"];
        for changed in [false, true] {
            let thread = cx.update(|cx| a.thread("main", cx));
            thread.update(cx, |t, cx| a.pick(t, "work", cx));
            cx.run_until_parked();
            thread.update(cx, |t, cx| {
                assert_eq!(stage(t), Some(MoveStage::Resuming));
                t.send("on work".into(), Vec::new(), cx);
                // Another instance of the provider loaded, not acked yet.
                a.publish_by(Some(99), &all, &[], |id| a.dir(id));
                event(t, reports("s1"), cx);
                assert_eq!(t.account(), Some("main"), "not yet");
                assert!(t.session.is_some(), "the process goes on");
                assert_eq!(t.account_move.as_ref().unwrap().reported.as_deref(), Some("s1"));
                let elsewhere = a.root.join("elsewhere");
                a.publish_with(&all, &[], |id| match id {
                    "work" if changed => elsewhere.clone(),
                    id => a.dir(id),
                });
            });
            cx.run_until_parked();
            cx.executor().advance_clock(NOT_READY_RETRY);
            cx.run_until_parked();
            thread.update(cx, |t, _| {
                if changed {
                    // A list that moves a folder on its own breaks the
                    // record (only Settings moves one).
                    assert!(
                        failed(t).is_some_and(|w| w.contains("aren't known now")),
                        "{:?}",
                        failed(t)
                    );
                    assert_eq!(t.account(), Some("main"));
                    assert!(t.session.is_none());
                } else {
                    assert!(t.account_move.is_none(), "{:?}", failed(t));
                    assert_eq!(t.account(), Some("work"));
                }
            });
        }
    }

    /// An app state holding `threads`, as the app's.
    fn app_with(
        threads: &[&Entity<Thread>],
        cx: &mut TestAppContext,
    ) -> Entity<crate::app_state::AppState> {
        cx.update(|cx| {
            let state = cx.new(|cx| {
                crate::app_state::AppState::new(None, crate::store::Index::default(), cx)
            });
            cx.set_global(crate::app_state::AppStateHandle(state.clone()));
            state.update(cx, |s, cx| {
                for t in threads {
                    s.insert_for_test((*t).clone(), cx);
                }
            });
            state
        })
    }

    /// A thread archived while its copy runs, its entity still held (a CLI
    /// waiter does): the copy isn't taken (it's undone), no copy starts, and
    /// none of its messages goes.
    #[gpui::test]
    fn a_detached_thread_takes_no_copy(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("detached", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        let state = app_with(&[&thread], cx);
        let id = thread.update(cx, |t, cx| {
            a.pick(t, "work", cx);
            t.send("waiting".into(), Vec::new(), cx);
            // One copy already running, and the pick's own about to start.
            t.launch_move_copy(0, cx);
            t.id.clone()
        });
        state.update(cx, |s, cx| s.archive_thread(&id, cx)).unwrap();
        cx.run_until_parked();
        assert_eq!(a.read("work"), None, "undone, and none started");
        assert!(!Copying::any(&a.p, "s1"));
        thread.update(cx, |t, _| {
            assert_eq!(stage(t), Some(MoveStage::Copying));
            assert!(started().is_empty());
            assert_eq!(t.outbox.len(), 1);
        });
    }

    /// A thread archived while its process still runs on the session (or
    /// while its move's processes exit) still counts as writing it until
    /// the process exits: another thread's move of the session waits.
    #[gpui::test]
    fn a_detached_writer_counts_until_it_exits(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("detached-writer", cx));
        a.write("main", "turn 1\n");
        let original = cx.update(|cx| a.thread("main", cx));
        let fork = cx.update(|cx| a.thread("main", cx));
        let state = app_with(&[&original, &fork], cx);
        let id = original.update(cx, |t, cx| {
            t.send("first".into(), Vec::new(), cx);
            let process = format!("{}-fake-1", t.id);
            alive_for_test(Some(&[&process]));
            t.id.clone()
        });
        state.update(cx, |s, cx| s.archive_thread(&id, cx)).unwrap();
        drop(original);
        fork.update(cx, |t, cx| {
            t.fork_pending = true;
            a.pick(t, "personal", cx);
        });
        cx.run_until_parked();
        fork.update(cx, |t, cx| {
            assert!(failed(t).is_some_and(|w| w.contains("another thread")), "{:?}", failed(t));
            assert_eq!(a.read("personal"), None);
            // Once it has exited, the move goes.
            alive_for_test(Some(&[]));
            a.pick(t, "personal", cx);
        });
        cx.run_until_parked();
        fork.update(cx, |t, _| assert_eq!(stage(t), Some(MoveStage::Resuming)));
    }

    /// A fork that hasn't run yet, moving: the new session its destination
    /// process reports while the destination isn't confirmed stays pending,
    /// and becomes the thread's only with the account. Cancelled meanwhile,
    /// it stays a fork of the original's session on the source.
    #[gpui::test]
    fn a_forks_new_session_comes_with_the_account(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("fork-report", cx));
        a.write("main", "turn 1\n");
        let all = ["main", "work", "personal"];
        for cancel in [false, true] {
            let fork = cx.update(|cx| a.thread("main", cx));
            fork.update(cx, |t, cx| {
                t.fork_pending = true;
                a.pick(t, "work", cx);
            });
            cx.run_until_parked();
            fork.update(cx, |t, cx| {
                t.send("on work".into(), Vec::new(), cx);
                a.publish_by(Some(99), &all, &[], |id| a.dir(id));
                event(t, reports("s-fork"), cx);
                assert_eq!(t.session_id.as_deref(), Some("s1"), "not yet");
                assert!(t.fork_pending);
                assert_eq!(t.account(), Some("main"));
                a.publish(&all, &[]);
                if cancel {
                    a.pick(t, "main", cx);
                }
            });
            cx.run_until_parked();
            cx.executor().advance_clock(NOT_READY_RETRY);
            cx.run_until_parked();
            fork.update(cx, |t, _| {
                if cancel {
                    assert_eq!(t.session_id.as_deref(), Some("s1"));
                    assert!(t.fork_pending);
                    assert_eq!(t.account(), Some("main"));
                } else {
                    assert!(t.account_move.is_none(), "{:?}", failed(t));
                    assert_eq!(t.account(), Some("work"));
                    assert_eq!(t.session_id.as_deref(), Some("s-fork"));
                    assert!(!t.fork_pending);
                }
            });
        }
    }

    /// A process let go outside a move (idle here; a restart after its
    /// turn goes the same way) still writes its session until it's seen to
    /// exit: a pending fork's move refuses meanwhile, and the thread's own
    /// move waits for it, copying only once it has exited.
    #[gpui::test]
    fn a_process_let_go_counts_until_it_exits(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("let-go", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        let fork = cx.update(|cx| a.thread("main", cx));
        let _state = app_with(&[&thread, &fork], cx);
        let source = thread.update(cx, |t, cx| {
            t.send("first".into(), Vec::new(), cx);
            event(t, reports("s1"), cx);
            let source = format!("{}-fake-1", t.id);
            alive_for_test(Some(&[&source]));
            event(t, done(), cx);
            assert!(t.end_if_idle(0, u64::MAX, cx));
            assert!(t.session.is_none());
            source
        });
        fork.update(cx, |t, cx| {
            t.fork_pending = true;
            a.pick(t, "personal", cx);
        });
        cx.run_until_parked();
        fork.update(cx, |t, _| {
            assert!(failed(t).is_some_and(|w| w.contains("another thread")), "{:?}", failed(t));
        });
        assert_eq!(a.read("personal"), None);
        thread.update(cx, |t, cx| {
            a.pick(t, "work", cx);
            assert_eq!(stage(t), Some(MoveStage::Retiring), "waits for {source}");
            assert_eq!(t.account_move.as_ref().unwrap().retiring, [source.clone()]);
            alive_for_test(Some(&[]));
            t.move_process_exited(&source, cx);
            assert_eq!(stage(t), Some(MoveStage::Copying));
        });
        cx.run_until_parked();
        thread.update(cx, |t, _| assert_eq!(stage(t), Some(MoveStage::Resuming)));
        assert_eq!(a.read("work").as_deref(), Some("turn 1\n"));
    }

    /// A session handle dropped on a failure (a turn's start not
    /// delivered, its provider unavailable) leaves a process that may still
    /// be writing: it counts until it's gone, and a pending fork's move of
    /// the session refuses meanwhile.
    #[gpui::test]
    fn a_failure_keeps_its_writer(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("failure-writer", cx));
        a.write("main", "turn 1\n");
        for unavailable in [false, true] {
            let thread = cx.update(|cx| a.thread("main", cx));
            let process = thread.update(cx, |t, cx| {
                t.send("first".into(), Vec::new(), cx);
                event(t, reports("s1"), cx);
                let session = t.session.as_ref().expect("started");
                let process = session.plugin_id_for_request().unwrap().to_owned();
                alive_for_test(Some(&[&process]));
                if unavailable {
                    t.retire_unavailable_session(cx);
                } else {
                    let turn_id = t.active_turn.clone().expect("a turn");
                    let failure = AgentEvent::DeliveryFailed {
                        command: "send".into(),
                        error: "the provider went away".into(),
                        origin: crate::agent::protocol::DeliveryOrigin::TurnStart {
                            turn_id,
                            written_count: 1,
                        },
                    };
                    event(t, failure, cx);
                }
                assert!(t.session.is_none(), "unavailable: {unavailable}");
                process
            });
            assert!(noted_writer(&a.p, "s1"), "unavailable: {unavailable}");
            let fork = cx.update(|cx| a.thread("main", cx));
            let _state = app_with(&[&thread, &fork], cx);
            fork.update(cx, |t, cx| {
                t.fork_pending = true;
                a.pick(t, "personal", cx);
            });
            cx.run_until_parked();
            fork.update(cx, |t, _| {
                assert!(failed(t).is_some_and(|w| w.contains("another thread")), "{:?}", failed(t));
            });
            assert_eq!(a.read("personal"), None);
            alive_for_test(Some(&[]));
            assert!(!noted_writer(&a.p, "s1"), "{process} is gone");
        }
    }

    /// A thread archived while its move waits for a process to exit, its
    /// entity still held: the exit takes the move no further, nothing it
    /// queued is sent (the archive keeps it), and a thread restored since
    /// keeps its fence.
    #[gpui::test]
    fn a_detached_thread_sends_nothing(cx: &mut TestAppContext) {
        let a = cx.update(|cx| Accounts::new("detached-send", cx));
        a.write("main", "turn 1\n");
        let thread = cx.update(|cx| a.thread("main", cx));
        let state = app_with(&[&thread], cx);
        thread.update(cx, |t, cx| a.pick(t, "work", cx));
        cx.run_until_parked();
        let (id, target) = thread.update(cx, |t, cx| {
            t.send("on work".into(), Vec::new(), cx);
            let target = format!("{}-fake-1", t.id);
            alive_for_test(Some(&[&target]));
            a.pick(t, "main", cx);
            assert_eq!(stage(t), Some(MoveStage::Retiring));
            t.send("queued".into(), Vec::new(), cx);
            (t.id.clone(), target)
        });
        let queued = thread.update(cx, |t, _| t.outbox.iter().map(|o| o.id).collect::<Vec<_>>());
        assert!(!queued.is_empty());
        let starts = started().len();
        state.update(cx, |s, cx| s.archive_thread(&id, cx)).unwrap();
        // A thread restored since has a copy fence of its own.
        let fence = fence_of(&id);
        fence.store(42, Ordering::Release);
        thread.update(cx, |t, cx| {
            alive_for_test(Some(&[]));
            t.move_process_exited(&target, cx);
            t.move_retiring_went_on(cx);
            t.revoke_move_copy();
            assert!(t.account_move.is_some(), "the move goes no further here");
            assert_eq!(t.outbox.iter().map(|o| o.id).collect::<Vec<_>>(), queued);
        });
        cx.run_until_parked();
        assert_eq!(started().len(), starts, "nothing sent");
        assert!(fence_holds(&id, 42), "the restored thread's fence holds");
        revoke_fence(&id);
    }

    /// The writers go to the next build across a restart in place, and
    /// still count there until their processes exit.
    #[test]
    fn writers_go_to_the_next_build() {
        let (provider, process) = ("test.accounts.move-handoff", "handoff-writer-1");
        alive_for_test(Some(&[process]));
        note_writer(provider, "s-h", process, "t-h");
        let handed = serde_json::to_string(&writers()).unwrap();
        // The next build starts with none.
        lock_writers().retain(|w| w.provider != provider);
        assert!(!noted_writer(provider, "s-h"));
        adopt_writers(serde_json::from_str(&handed).unwrap());
        assert!(noted_writer(provider, "s-h"));
        alive_for_test(Some(&[]));
        assert!(!noted_writer(provider, "s-h"), "gone once it has exited");
        alive_for_test(None);
    }

    /// A move's state survives being saved, and an old row has none.
    #[test]
    fn moves_round_trip_and_old_rows_have_none() {
        let m = AccountMove {
            op: 7,
            from: "main".into(),
            from_dir: Some("/Users/me/.claude".into()),
            to: "work".into(),
            to_dir: Some("/Users/me/.claude-work".into()),
            revision: Some(3),
            kind: MoveKind::Resume,
            stage: MoveStage::Copying,
            retiring: vec!["s-1".into()],
            target: None,
            reported: Some("s-1".into()),
            failed: None,
        };
        let json = serde_json::to_value(&m).unwrap();
        assert_eq!(json["stage"], "copying");
        assert_eq!(json["kind"], "resume");
        assert_eq!(serde_json::from_value::<AccountMove>(json).unwrap(), m);
        let row: crate::store::ThreadSnapshot = serde_json::from_value(serde_json::json!({
            "id": "t", "title": null, "cwd": "/", "model": null, "mode": "Auto",
            "session_id": null, "total_cost": 0.0, "created_at": 1, "updated_at": 1,
            "items": []
        }))
        .unwrap();
        assert!(row.account_move.is_none());
        assert_eq!(row.move_op, 0);
        // A development build saved a flag in `reported`: no session.
        for flag in [true, false] {
            let mut json = serde_json::to_value(&m).unwrap();
            json["reported"] = flag.into();
            let old = serde_json::from_value::<AccountMove>(json).unwrap();
            assert_eq!(old.reported, None);
        }
    }
}
