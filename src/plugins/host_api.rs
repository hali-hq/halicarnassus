//! The `host` interface plugins import: reads answer from live app state,
//! actions are queued as [`Effect`]s and applied after the call returns.

use crate::computers::actions::DraftChange;
use std::path::{Path, PathBuf};

use super::paths::PluginPath as _;
use gpui::App;

use super::{
    interests::{Declared, Read, Topics},
    registry::{self, PluginRegistry},
    runtime::{
        Effect, HostState, t,
        wit::hal::plugin::host::{
            self as h, ChannelValue, Host, HttpChunk, HttpInfo, HttpSpec, LogLine, Topic,
            WebviewDialogInfo, WebviewDownload, WebviewInfo,
        },
    },
};
use crate::{
    agent::{self, ContextKind, PermissionMode},
    app_state,
    attachments::{self, Attachment},
    computers::{ids, routing},
    git, project,
    thread::{self, ItemKind, PermissionState, SubStatus, SubStep, Thread, ThreadStatus},
    ui::tool_summary,
};

impl t::Host for HostState {}

/// Raw final-question id, including a dismissed question the user can restore.
fn final_question(id: &str, state: &app_state::AppState, cx: &App) -> Option<u64> {
    match ids::remote(id) {
        Some(remote) => routing::asked(remote, cx),
        None if ids::is_remote(id) => None,
        None => state.thread(id, cx).and_then(|t| t.read(cx).asked()),
    }
}

impl HostState {
    /// The calling plugin declared the `agent-provider` capability. It needs
    /// no approval: what a provider can do to the system, it does through
    /// processes, which do.
    fn is_provider(&self) -> Result<(), String> {
        if self.capabilities.iter().any(|c| c == agent::plugins::CAPABILITY) {
            Ok(())
        } else {
            Err(format!(
                "This needs the \"{0}\" capability: add `.capability(\"{0}\")` to your manifest.",
                agent::plugins::CAPABILITY
            ))
        }
    }
}

impl HostState {
    /// Whether local thread `id`'s history is still on disk for this caller.
    /// Then it starts loading in the background, `thread-items-changed`
    /// follows once it's in, and the caller is told "not yet" rather than the
    /// whole transcript being read on the main thread (an 8,000-item one took
    /// up to a second). Agent providers never wait: they build what they send
    /// the agent from it.
    fn still_loading(&mut self, thread: &gpui::Entity<Thread>, id: &str) -> bool {
        if thread.read(self.app()).history_ready() || self.is_provider().is_ok() {
            return false;
        }
        if !self.effects.iter().any(|e| matches!(e, Effect::LoadHistory(t) if t == id)) {
            self.effects.push(Effect::LoadHistory(id.to_owned()));
        }
        true
    }

    /// The calling plugin declared the `importer` capability. It needs no
    /// approval either: reading another app's files takes "read-files".
    fn is_importer(&self) -> Result<(), String> {
        if self.capabilities.iter().any(|c| c == crate::import::CAPABILITY) {
            Ok(())
        } else {
            Err(format!(
                "This needs the \"{0}\" capability: add `.capability(\"{0}\")` to your manifest.",
                crate::import::CAPABILITY
            ))
        }
    }
}

impl HostState {
    /// `import-attachments(-for)`: this computer's image files `paths`,
    /// imported for input `input`; `memory` when they're for another
    /// computer's thread (held in memory only).
    fn import_attachments_to(&mut self, input: String, paths: Vec<String>, memory: bool) {
        let paths = paths
            .into_iter()
            .filter(|p| !ids::is_remote(p) && !crate::remote::is_secret(Path::new(p)))
            .collect();
        let name = self.plugin_name.clone();
        self.effects.push(Effect::ImportAttachments(input, paths, name, memory));
    }
}

impl HostState {
    /// Whether `model` is another provider's than local thread `thread`
    /// runs on (a remote thread's account check is its computer's).
    fn switches_provider(&self, thread: &str, model: &str) -> bool {
        let cx = self.app();
        if ids::is_remote(thread) {
            return false;
        }
        let Some(t) = app_state::get(cx).read(cx).thread(thread, cx) else { return false };
        let to = agent::plugins::provider_of(&agent::plugins::qualify_model(model.to_owned()));
        // One with no provider yet has none to switch from.
        t.read(cx).effective_provider(cx).is_some_and(|from| Some(from) != to)
    }

    /// Whether `thread` runs on account `account` already: a remote
    /// one as its list (or its draft) says, on `model`'s provider, a local
    /// one as [`crate::thread::Thread::set_account`] counts it (so moving
    /// there would do nothing).
    fn on_account(&self, thread: &str, model: &str, account: Option<&str>) -> bool {
        let cx = self.app();
        if ids::is_remote(thread) {
            return crate::computers::actions::runs_on(thread, model, cx).as_deref() == account;
        }
        let Some(t) = app_state::get(cx).read(cx).thread(thread, cx) else { return false };
        let t = t.read(cx);
        t.account.as_deref() == account
            || (t.account.is_none() && t.account_id(cx).as_deref() == account)
    }
}

impl Host for HostState {
    fn log(&mut self, message: String) {
        // In order with what it printed, and kept until it has an id.
        self.output.print(&message);
    }

    // ---- Reading app state ---------------------------------------------------

    fn projects(&mut self) -> Vec<t::Project> {
        self.reads("projects", &[Topic::Threads], Read::List);
        let cx = self.app();
        let state = app_state::get(cx);
        state
            .read(cx)
            .projects
            .iter()
            .map(|p| {
                let threads: Vec<String> =
                    p.threads.iter().map(|t| t.read(cx).id.clone()).collect();
                // A pin left from a thread that moved away isn't one here.
                let pinned = p.pinned.iter().filter(|id| threads.contains(id)).cloned().collect();
                t::Project {
                    path: p.path.plugin_path(),
                    name: p.name.to_string(),
                    threads,
                    pinned,
                    icon: p.icon().map(|icon| icon.plugin_path()),
                    icon_picked: p.picked_icon.is_some(),
                }
            })
            .collect()
    }

    fn projectless(&mut self) -> t::ProjectlessGroup {
        self.reads("projectless", &[Topic::Threads], Read::List);
        let cx = self.app();
        let state = app_state::get(cx);
        let group = &state.read(cx).projectless;
        let threads: Vec<String> = group.threads.iter().map(|t| t.read(cx).id.clone()).collect();
        let pinned = group.pinned.iter().filter(|id| threads.contains(id)).cloned().collect();
        t::ProjectlessGroup { threads, pinned }
    }

    fn threads(&mut self) -> Vec<t::ThreadSummary> {
        self.reads("threads", &[Topic::Threads], Read::EveryThread);
        let cx = self.app();
        let state = app_state::get(cx);
        state.read(cx).all_threads().map(|t| thread_summary(t.read(cx))).collect()
    }

    fn active_thread(&mut self) -> Option<String> {
        // A paired computer's desktop view: the thread it's shown for there,
        // whatever this Mac's window shows (or with no window at all).
        if let Some(mount) = super::registry::mount_context() {
            return mount.thread;
        }
        self.reads("active-thread", &[Topic::Threads], Read::List);
        let cx = self.app();
        app_state::get(cx).read(cx).active_id(cx)
    }

    fn thread(&mut self, id: String) -> Option<t::ThreadInfo> {
        self.reads("thread", &[Topic::Threads], Read::Thread(&id));
        let cx = self.app();
        if ids::is_remote(&id) {
            return routing::info(ids::remote(&id)?, cx);
        }
        let thread = app_state::get(cx).read(cx).thread(&id, cx)?;
        let thread = thread.read(cx);
        Some(thread_info(thread, thread.effective_model(cx)))
    }

    fn thread_location(&mut self, id: String) -> Option<t::WorkLocation> {
        self.reads("thread-location", &[Topic::Threads], Read::Thread(&id));
        let cx = self.app();
        if ids::is_remote(&id) {
            return crate::computers::actions::draft_location(&id, cx);
        }
        let thread = app_state::get(cx).read(cx).thread(&id, cx)?;
        Some(work_location(thread.read(cx), cx))
    }

    fn thread_tasks(&mut self, thread: String) -> Vec<t::BackgroundTask> {
        self.reads("thread-tasks", &[Topic::Threads], Read::Thread(&thread));
        let cx = self.app();
        let Some(entity) = app_state::get(cx).read(cx).thread(&thread, cx) else {
            return Vec::new();
        };
        background_tasks(entity.read(cx))
    }

    fn thread_finished_unseen(&mut self, thread: String) -> bool {
        self.reads("thread-finished-unseen", &[Topic::Threads], Read::Thread(&thread));
        let cx = self.app();
        if ids::is_remote(&thread) {
            return ids::remote(&thread).is_some_and(|remote| routing::unseen(remote, cx));
        }
        app_state::get(cx)
            .read(cx)
            .thread(&thread, cx)
            .is_some_and(|t| t.read(cx).finished_unseen())
    }

    fn thread_asked(&mut self, threads: Vec<String>) -> Vec<Option<u64>> {
        self.reads("thread-asked", &[Topic::Threads], Read::EveryThread);
        let cx = self.app();
        let state = app_state::get(cx).read(cx);
        threads.iter().map(|id| final_question(id, state, cx)).collect()
    }

    fn set_dismissed_questions(&mut self, questions: Vec<(String, u64)>) {
        self.effects.push(Effect::SetDismissedQuestions(questions));
    }

    fn thread_question_visible(&mut self, thread: String) -> bool {
        self.reads("thread-question-visible", &[Topic::Threads], Read::Thread(&thread));
        let cx = self.app();
        let question = final_question(&thread, app_state::get(cx).read(cx), cx);
        super::screen::question_visible(&thread, question, cx)
    }

    fn thread_lines(&mut self, threads: Vec<String>) -> Vec<Option<String>> {
        // Items too: a running thread's line follows its tool calls, which
        // don't change `Threads`.
        self.reads("thread-lines", &[Topic::Threads, Topic::ThreadItems], Read::EveryThread);
        let cx = self.app();
        let state = app_state::get(cx).read(cx);
        threads
            .iter()
            .map(|id| match ids::remote(id) {
                Some(remote) => routing::status_line(remote, cx),
                None if ids::is_remote(id) => None,
                None => state.thread(id, cx).and_then(|t| crate::status_line::line(t.read(cx), cx)),
            })
            .collect()
    }

    fn mark_seen(&mut self, thread: String) {
        self.effects.push(Effect::MarkSeen(thread));
    }

    fn mark_read(&mut self, thread: String, item: u64) {
        if !ids::is_remote(&thread) {
            self.effects.push(Effect::MarkRead(thread, item));
        }
    }

    fn thread_activity(&mut self, threads: Vec<String>) -> Vec<Option<h::ThreadState>> {
        self.reads("thread-activity", &[Topic::Threads], Read::EveryThread);
        super::screen::thread_activity(&threads, self.app())
    }

    fn task_report(&mut self, thread: String, task: String) -> Option<String> {
        self.reads("task-report", &[Topic::Threads], Read::Thread(&thread));
        let cx = self.app();
        let entity = app_state::get(cx).read(cx).thread(&thread, cx)?;
        entity.read(cx).tasks.get(&task)?.report.clone()
    }

    fn thread_items(&mut self, thread: String) -> Vec<t::ItemKey> {
        self.reads("thread-items", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
        if ids::is_remote(&thread) {
            return ids::remote(&thread).map(|r| routing::item_keys(r, cx)).unwrap_or_default();
        }
        let state = app_state::get(cx);
        let state = state.read(cx);
        let Some(entity) = state.thread(&thread, cx) else {
            return Vec::new();
        };
        let revs = state.item_revs(&thread);
        let ids = match entity.read(cx).item_ids() {
            Ok(ids) => ids,
            Err(err) => {
                log!("[store] couldn't read item keys for {thread}: {err:#}");
                return Vec::new();
            }
        };
        ids.enumerate()
            .map(|(ix, id)| t::ItemKey { id, rev: revs.get(ix).copied().unwrap_or(0) })
            .collect()
    }

    fn thread_item(&mut self, thread: String, item: u64) -> Option<t::Item> {
        self.reads("thread-item", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
        if ids::is_remote(&thread) {
            return routing::item(ids::remote(&thread)?, item, cx);
        }
        let entity = app_state::get(cx).read(cx).thread(&thread, cx)?;
        let thread = entity.read(cx);
        Some(convert_item(&thread.item(item)?.kind, &thread.cwd))
    }

    fn thread_items_of(
        &mut self,
        thread: String,
        kinds: Vec<t::ItemKind>,
        tools: Vec<String>,
    ) -> Option<Vec<t::ItemKey>> {
        self.reads("thread-items-of", &[Topic::ThreadItems], Read::Thread(&thread));
        let keep = |kind: t::ItemKind, tool: Option<&str>| {
            kinds.contains(&kind) || tool.is_some_and(|name| tools.iter().any(|t| t == name))
        };
        if ids::is_remote(&thread) {
            let cx = self.app();
            return Some(
                ids::remote(&thread)
                    .map(|r| routing::item_keys_where(r, keep, cx))
                    .unwrap_or_default(),
            );
        }
        let Some(entity) = ({
            let cx = self.app();
            app_state::get(cx).read(cx).thread(&thread, cx)
        }) else {
            return Some(Vec::new());
        };
        if self.still_loading(&entity, &thread) {
            return None;
        }
        let cx = self.app();
        let revs = app_state::get(cx).read(cx).item_revs(&thread);
        Some(keys_where(&thread, entity.read(cx), revs, keep))
    }

    fn thread_items_tail(&mut self, thread: String, count: u32) -> Vec<t::ItemKey> {
        self.reads("thread-items-tail", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        if ids::is_remote(&thread) {
            let mut keys =
                ids::remote(&thread).map(|r| routing::item_keys(r, cx)).unwrap_or_default();
            keys.drain(..keys.len().saturating_sub(count));
            return keys;
        }
        let Some(entity) = app_state::get(cx).read(cx).thread(&thread, cx) else {
            return Vec::new();
        };
        let revs = app_state::get(cx).read(cx).item_revs(&thread);
        tail_keys(entity.read(cx), revs, count)
    }

    /// Its item count, from the thread's header (a remote thread's: the items
    /// held of it): no transcript is read.
    fn thread_item_count(&mut self, thread: String) -> u64 {
        self.reads("thread-item-count", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
        let count = if ids::is_remote(&thread) {
            ids::remote(&thread).map_or(0, |r| routing::item_count(r, cx))
        } else {
            app_state::get(cx).read(cx).thread(&thread, cx).map_or(0, |t| t.read(cx).item_count())
        };
        u64::try_from(count).unwrap_or(u64::MAX)
    }

    fn item_sender(&mut self, thread: String, item: u64) -> Option<t::MessageSender> {
        self.reads("item-sender", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
        if ids::is_remote(&thread) {
            return routing::sender(ids::remote(&thread)?, item, cx);
        }
        let entity = app_state::get(cx).read(cx).thread(&thread, cx)?;
        let thread = entity.read(cx);
        match &thread.item(item)?.kind {
            ItemKind::User { sender: Some(sender), .. } => Some(to_wit_sender(sender, cx)),
            _ => None,
        }
    }

    fn item_meta(&mut self, thread: String, item: u64) -> Vec<(String, String)> {
        self.reads("item-meta", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
        if ids::is_remote(&thread) {
            return ids::remote(&thread).map(|t| routing::meta(t, item, cx)).unwrap_or_default();
        }
        let Some(entity) = app_state::get(cx).read(cx).thread(&thread, cx) else {
            return Vec::new();
        };
        let thread = entity.read(cx);
        match thread.item(item).map(|item| &item.kind) {
            Some(ItemKind::User { meta, .. }) => {
                meta.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
            }
            // Drawn as a divider (a move to another account or provider).
            Some(ItemKind::Notice { divider: true, .. }) => {
                vec![(crate::thread::DIVIDER_META.to_owned(), String::new())]
            }
            // The folder is gone: what can be done, for its buttons.
            Some(ItemKind::Notice { .. }) => {
                let Some(offer) = thread.folder_gone_offer(item) else { return Vec::new() };
                let recreate = offer
                    .recreate
                    .as_ref()
                    .map(|(_, name)| (crate::folder_gone::RECREATE_META.to_owned(), name.clone()));
                let elsewhere = offer
                    .elsewhere
                    .as_ref()
                    .map(|to| (crate::folder_gone::CONTINUE_META.to_owned(), to.plugin_path()));
                recreate.into_iter().chain(elsewhere).collect()
            }
            _ => Vec::new(),
        }
    }

    fn token_usage_revision(&mut self, thread: String) -> u64 {
        self.reads("token-usage-revision", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
        let entity = app_state::get(cx).read(cx).thread(&thread, cx);
        entity.map_or(0, |entity| entity.read(cx).tokens_revision)
    }

    fn token_usage(&mut self, thread: String) -> t::ThreadTokenUsage {
        self.reads("token-usage", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
        let Some(entity) = app_state::get(cx).read(cx).thread(&thread, cx) else {
            return t::ThreadTokenUsage { requests: Vec::new(), turns: Vec::new() };
        };
        let log = &entity.read(cx).tokens;
        let requests = log
            .requests
            .iter()
            .map(|r| t::RequestTokens {
                item: r.item,
                at_ms: r.at_ms,
                model: r.model.clone(),
                subagent: r.subagent.clone(),
                input: r.tokens.input,
                output: r.tokens.output,
                cache_read: r.tokens.cache_read,
                cache_written_5m: r.tokens.written_5m,
                cache_written_1h: r.tokens.written_1h,
            })
            .collect();
        let turns = log
            .turns
            .iter()
            .map(|turn| t::TurnTokens {
                item: turn.item,
                at_ms: turn.at_ms,
                models: turn
                    .models
                    .iter()
                    .map(|m| t::ModelTokens {
                        model: m.model.clone(),
                        input: m.tokens.input,
                        output: m.tokens.output,
                        cache_read: m.tokens.cache_read,
                        cache_written_5m: m.tokens.written_5m,
                        cache_written_1h: m.tokens.written_1h,
                        cost: m.cost,
                    })
                    .collect(),
            })
            .collect();
        t::ThreadTokenUsage { requests, turns }
    }

    fn thread_turns(&mut self, thread: String) -> t::ThreadTurnLog {
        self.reads("thread-turns", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
        let Some(entity) = app_state::get(cx).read(cx).thread(&thread, cx) else {
            return t::ThreadTurnLog {
                turns: Vec::new(),
                request_turns: Vec::new(),
                turn_summary_turns: Vec::new(),
                forked_from_item: None,
            };
        };
        let thread = entity.read(cx);
        let turns = thread
            .turns
            .iter()
            .map(|turn| t::TurnMeta {
                id: turn.id.clone(),
                user_item: turn.user_item,
                end_item: turn.end_item,
                provider: turn.provider.clone(),
                requested_model: turn.requested_model.clone(),
                resolved_model: turn.resolved_model.clone(),
                effort: turn.effort.clone(),
                submitted_at_ms: turn.submitted_at_ms,
                dispatched_at_ms: turn.dispatched_at_ms,
                first_response_at_ms: turn.first_response_at_ms,
                ended_at_ms: turn.ended_at_ms,
                status: turn.status.as_str().to_owned(),
                turn_usage_reported: turn.turn_usage_reported,
            })
            .collect();
        let request_turns = thread.tokens.requests.iter().map(|r| r.turn_id.clone()).collect();
        let turn_summary_turns = thread.tokens.turns.iter().map(|t| t.turn_id.clone()).collect();
        t::ThreadTurnLog {
            turns,
            request_turns,
            turn_summary_turns,
            forked_from_item: thread.forked_from_item,
        }
    }

    fn pricing_revision(&mut self) -> u64 {
        self.reads("pricing-revision", &[Topic::Models], Read::List);
        crate::pricing::revision()
    }

    fn thread_model_prices(&mut self, thread: String) -> Vec<t::ThreadModelPrice> {
        self.reads(
            "thread-model-prices",
            &[Topic::Models, Topic::ThreadItems],
            Read::Thread(&thread),
        );
        let cx = self.app();
        let Some(entity) = app_state::get(cx).read(cx).thread(&thread, cx) else {
            return Vec::new();
        };
        let thread = entity.read(cx);
        let to_wit_rate = |r: crate::turn_usage::ModelRate| t::ModelRate {
            input_per_m: r.input_per_m,
            output_per_m: r.output_per_m,
            cache_read_per_m: r.cache_read_per_m,
            cache_write_5m_per_m: r.cache_write_5m_per_m,
            cache_write_1h_per_m: r.cache_write_1h_per_m,
        };
        thread
            .model_prices()
            .into_iter()
            .map(|entry| t::ThreadModelPrice {
                turn_id: entry.turn_id,
                model: entry.model,
                effective_from: entry.effective_from,
                rate: to_wit_rate(entry.rate),
            })
            .collect()
    }

    fn usage_overview(&mut self, query: t::UsageQuery) -> t::UsageOverviewState {
        let query = super::usage_cache::from_wit_query(query);
        let view = self.render_view;
        let (state, needs_effect) = super::usage_cache::peek(&query, view, self.app());
        if needs_effect {
            self.effects.push(Effect::RefreshUsageOverview(view, query));
        }
        state
    }

    fn item_forkable(&mut self, thread: String, item: u64) -> bool {
        self.reads("item-forkable", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
        if let Some(remote) = ids::remote(&thread) {
            return routing::support(&thread, "fork", cx) == h::OperationSupport::Supported
                && routing::forkable(remote, item, cx);
        }
        let Some(entity) = app_state::get(cx).read(cx).thread(&thread, cx) else { return false };
        let thread = entity.read(cx);
        thread.item(item).is_some_and(|item| item.fork_from.is_some())
    }

    fn item_time(&mut self, thread: String, item: u64) -> Option<u64> {
        self.reads("item-time", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
        if ids::is_remote(&thread) {
            return routing::time(ids::remote(&thread)?, item, cx);
        }
        let entity = app_state::get(cx).read(cx).thread(&thread, cx)?;
        let thread = entity.read(cx);
        thread.item(item)?.at
    }

    fn models(&mut self) -> Vec<t::ModelInfo> {
        self.reads("models", &[Topic::Models], Read::List);
        let cx = self.app();
        let model = |m: &agent::ModelInfo, value: String| t::ModelInfo {
            value,
            display_name: m.display_name.clone(),
            description: m.description.clone(),
            effort_levels: m.effort_levels.clone(),
        };
        agent::plugins::providers(cx)
            .into_iter()
            .filter(|(_, info)| !info.off && info.available)
            .flat_map(|(id, info)| {
                info.models.into_iter().map(move |m| model(&m, format!("{id}:{}", m.value)))
            })
            .collect()
    }

    fn providers(&mut self) -> Vec<t::ProviderInfo> {
        self.reads("providers", &[Topic::Models], Read::List);
        agent::plugins::providers(self.app())
            .into_iter()
            .map(|(id, info)| t::ProviderInfo {
                id,
                name: info.name,
                available: info.available,
                note: info.note,
                enabled: !info.off,
                installed: info.installed,
            })
            .collect()
    }

    fn provider_facts(&mut self, thread: Option<String>) -> String {
        self.reads("provider-facts", &[Topic::Models], Read::List);
        let cx = self.app();
        match thread {
            Some(thread) => crate::computers::actions::model_facts(&thread, cx),
            None => agent::plugins::facts(cx),
        }
        .to_string()
    }

    fn provider_fast_model(&mut self, provider: String) -> Option<String> {
        self.reads("provider-fast-model", &[Topic::Models], Read::List);
        agent::plugins::fast_model(&provider, self.app())
    }

    fn first_run(&mut self) -> bool {
        crate::store::first_run()
    }

    fn thread_provider(&mut self, thread: String) -> Option<String> {
        self.reads("thread-provider", &[Topic::Threads], Read::Thread(&thread));
        let cx = self.app();
        let thread = app_state::get(cx).read(cx).thread(&thread, cx)?;
        thread.read(cx).effective_provider(cx)
    }

    fn agent_provide(&mut self, info: String) -> Result<(), String> {
        self.is_provider()?;
        let builtin = self.is_builtin();
        if let Some(readiness_changed) =
            agent::plugins::provide_from(&self.plugin_id, &info, builtin)?
        {
            self.effects.push(Effect::ProvidersChanged { readiness_changed });
        }
        Ok(())
    }

    fn agent_emit(&mut self, session: String, events: String) -> Result<(), String> {
        self.is_provider()?;
        agent::plugins::emit(&self.plugin_id, &session, &events)
    }

    fn import_offer(&mut self, offers: String, complete: bool) -> Result<(), String> {
        self.is_importer()?;
        crate::import::offer(&self.plugin_id, &offers, complete)?;
        self.effects.push(Effect::ImportsChanged);
        Ok(())
    }

    fn import_deliver(
        &mut self,
        id: String,
        conversation: Result<String, String>,
    ) -> Result<(), String> {
        self.is_importer()?;
        let delivered = crate::import::deliver(&self.plugin_id, &id, conversation);
        // A failure is recorded: show it.
        self.effects.push(Effect::ImportsChanged);
        if let Some(conversation) = delivered? {
            self.effects.push(Effect::ImportCreate(id, Box::new(conversation)));
        }
        Ok(())
    }

    fn importable(&mut self) -> String {
        self.reads("importable", &[Topic::Plugins], Read::List);
        crate::import::importable(self.app())
    }

    fn import_refresh(&mut self) {
        self.effects.push(Effect::ImportRefresh);
    }

    fn import_conversation(&mut self, plugin: String, id: String) -> Result<(), String> {
        self.drive_threads("import conversations as threads")?;
        self.effects.push(Effect::ImportLoad(plugin, id));
        Ok(())
    }

    fn read_file_range(
        &mut self,
        path: String,
        offset: u64,
        max_bytes: u32,
    ) -> Result<Vec<u8>, String> {
        super::fs::read_file_range(self, &path, offset, max_bytes)
    }

    fn home_dir(&mut self) -> String {
        let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        std::env::var_os(var).map(PathBuf::from).unwrap_or_default().plugin_path()
    }

    fn host_os(&mut self) -> String {
        super::keys::HOST_OS.to_owned()
    }

    fn window_fullscreen(&mut self) -> bool {
        self.reads("window-fullscreen", &[Topic::Views], Read::List);
        super::root::fullscreen()
    }

    fn skills(&mut self, cwd: String) -> Vec<t::SlashCommand> {
        if ids::is_remote(&cwd) {
            return Vec::new();
        }
        self.project_commands(PathBuf::from(cwd), self.active_provider(), true)
    }

    fn thread_commands(&mut self, thread: String, skills: bool) -> Vec<t::SlashCommand> {
        if ids::is_remote(&thread) {
            self.reads("project-commands", &[Topic::Models], Read::List);
            let (commands, want) =
                crate::computers::complete::commands(&thread, skills, self.app());
            self.effects.extend(want.map(Effect::RemoteComplete));
            return commands
                .into_iter()
                .map(|c| t::SlashCommand {
                    name: c.name,
                    description: c.description,
                    argument_hint: c.argument_hint,
                })
                .collect();
        }
        let cx = self.app();
        let Some(t) = app_state::get(cx).read(cx).thread(&thread, cx) else { return vec![] };
        let t = t.read(cx);
        let own = t.session_skills().map(<[String]>::to_vec);
        let (cwd, provider) = (t.cwd.clone(), t.effective_provider(cx));
        match own {
            // The thread's own process's skills, not whatever another one in
            // the same folder last reported: as its skills, and in place of
            // the folder's among its commands.
            Some(names) => {
                // Still counts as a read, and asks for a probe when one is due.
                self.project_commands(cwd.clone(), provider.clone(), false);
                let Some(id) = provider else { return vec![] };
                project::menu_commands(&cwd, &id, Some(&names), skills, self.app())
                    .iter()
                    .map(slash_command)
                    .collect()
            }
            None => self.project_commands(cwd, provider, skills),
        }
    }

    fn agent_project_commands(
        &mut self,
        cwd: String,
        commands: Vec<t::SlashCommand>,
        skills: Vec<String>,
    ) -> Result<(), String> {
        self.is_provider()?;
        ids::refuse_path(&cwd)?;
        let generation = registry::generation(&self.plugin_id, self.app());
        self.effects.push(Effect::ProjectCommands(
            PathBuf::from(cwd),
            generation,
            commands
                .into_iter()
                .map(|c| agent::CommandInfo {
                    name: c.name,
                    description: c.description,
                    argument_hint: c.argument_hint,
                })
                .collect(),
            skills,
        ));
        Ok(())
    }

    fn search_files(&mut self, cwd: String, query: String, limit: u32) -> Vec<String> {
        self.reads("search-files", &[Topic::Files], Read::List);
        // Another computer's folder: it searches its own index.
        if ids::is_remote(&cwd) {
            let (paths, want) =
                crate::computers::complete::files(&cwd, &query, limit as usize, self.app());
            self.effects.extend(want.map(Effect::RemoteComplete));
            return paths;
        }
        let path = PathBuf::from(&cwd);
        self.effects.push(Effect::EnsureProject(path.clone()));
        project::search_files(&path, &query, limit as usize, self.app())
    }

    fn now(&mut self) -> u64 {
        crate::store::now_unix()
    }

    fn utc_offset(&mut self) -> i32 {
        local_utc_offset()
    }

    // ---- Acting on threads -----------------------------------------------------

    fn select_thread(&mut self, id: String) {
        self.effects.push(Effect::SelectThread(id));
    }
    fn new_thread(&mut self, cwd: Option<String>) {
        self.effects.push(Effect::NewThread(cwd));
    }
    fn new_pane_thread(&mut self, cwd: Option<String>) {
        self.effects.push(Effect::NewPaneThread(cwd));
    }
    fn new_projectless_thread(&mut self, own_pane: bool) {
        self.effects.push(Effect::NewProjectlessThread(own_pane));
    }
    fn delete_thread(&mut self, id: String) {
        if self.drive_threads("delete threads").is_err() {
            return;
        }
        self.effects.push(Effect::DeleteThread(id));
    }
    fn archive_thread(&mut self, id: String) {
        self.effects.push(Effect::ArchiveThread(id));
    }
    fn unarchive_thread(&mut self, id: String) {
        self.effects.push(Effect::UnarchiveThread(id));
    }
    fn move_project(&mut self, path: String, to: u32) {
        self.effects.push(Effect::MoveProject(PathBuf::from(path), to as usize));
    }
    fn add_project(&mut self, path: String) {
        self.effects.push(Effect::AddProject(PathBuf::from(path)));
    }
    fn remove_project(&mut self, path: String) {
        self.effects.push(Effect::RemoveProject(PathBuf::from(path)));
    }
    fn set_project_icon(&mut self, path: String, image: Option<String>) {
        self.effects.push(Effect::SetProjectIcon(PathBuf::from(path), image.map(PathBuf::from)));
    }
    fn move_thread(&mut self, id: String, to: u32) {
        self.effects.push(Effect::MoveThread(id, to as usize));
    }

    fn pin_thread(&mut self, id: String, to: Option<u32>) {
        self.effects.push(Effect::PinThread(id, to.map(|to| to as usize)));
    }

    fn unpin_thread(&mut self, id: String) {
        self.effects.push(Effect::UnpinThread(id));
    }
    fn move_thread_to_folder(&mut self, id: String, folder: String) -> Result<(), String> {
        self.drive_threads("move threads to another folder")?;
        // A new thread on another computer: another of that computer's
        // projects, before its first message.
        if crate::computers::actions::is_draft(&id, self.app()) {
            let path = crate::computers::actions::draft_folder(&id, &folder, self.app())?;
            self.effects.push(Effect::RemoteDraft(id, DraftChange::Folder(path)));
            return Ok(());
        }
        // A paired computer's thread: that computer checks the folder.
        if ids::is_remote(&id) {
            self.effects.push(Effect::MoveThreadToFolder(id, PathBuf::from(folder)));
            return Ok(());
        }
        // The plugin waits for the answer, so the path is resolved here, on
        // the main thread: a `..`, and whether it leads into the scratch
        // root. One realpath per move; plugins (the composer's project
        // menu, the sidebar's "Move to project…") call this for a move a
        // person asked for.
        let folder = app_state::move_folder(Path::new(&folder))?;
        let cx = self.app();
        let (_, folder) = app_state::get(cx).read(cx).check_move(&id, &folder, cx)?;
        self.effects.push(Effect::MoveThreadToFolder(id, folder));
        Ok(())
    }
    fn archived_threads(&mut self) -> Vec<t::ArchivedThread> {
        self.reads("archived-threads", &[Topic::Threads], Read::List);
        let cx = self.app();
        let state = app_state::get(cx);
        let mut list = state
            .read(cx)
            .archived
            .iter()
            .map(|a| t::ArchivedThread {
                id: a.id.clone(),
                title: a.title.clone(),
                project: a.project.plugin_path(),
                project_name: if a.projectless {
                    app_state::PROJECTLESS_NAME.to_owned()
                } else {
                    app_state::display_project_name(&a.project).to_string()
                },
                preview: a.preview.clone(),
                parent: a.parent.as_ref().map(to_wit_parent),
                updated_at: a.updated_at,
                archived_at: a.archived_at,
            })
            .chain(crate::computers::thread_ops::archived(cx))
            .collect::<Vec<_>>();
        // Every computer's together, the latest archived first.
        list.sort_by_key(|a| std::cmp::Reverse(a.archived_at));
        list
    }
    fn open_folder(&mut self) {
        self.effects.push(Effect::OpenFolder);
    }
    fn move_to_new_worktree(&mut self, thread: String, text: String) -> Result<String, String> {
        // Makes a git worktree and branch, and names them with a model.
        self.drive_threads("move threads into new worktrees")?;
        let cx = self.app();
        // A new thread on another computer: that computer makes the worktree
        // when its first message starts it.
        if crate::computers::actions::is_draft(&thread, cx) {
            let place = crate::computers::actions::draft_location(&thread, cx)
                .ok_or("Only a new thread in a git project there can start in a worktree.")?;
            self.effects.push(Effect::RemoteDraft(thread, DraftChange::NewWorktree));
            return Ok(place.dir);
        }
        let entity = app_state::get(cx)
            .read(cx)
            .thread(&thread, cx)
            .ok_or_else(|| format!("There's no thread {thread}."))?;
        let t = entity.read(cx);
        if t.item_count() != 0 || t.session_id.is_some() {
            return Err("Only a thread that hasn't started can move to a new worktree.".to_owned());
        }
        let main = git::checkout(&t.cwd).and_then(|c| c.main).ok_or_else(|| {
            format!("{} isn't in a git repository with a main checkout.", t.cwd.display())
        })?;
        // Its name comes with the title, later: the folder it goes in.
        let folder = git::worktrees_folder(&main);
        self.effects.push(Effect::MoveToWorktree { thread, text });
        Ok(folder.plugin_path())
    }
    fn new_worktree_thread(
        &mut self,
        cwd: String,
        name: String,
        prompt: String,
    ) -> Result<String, String> {
        if !prompt.trim().is_empty() {
            self.drive_threads("send messages to threads")?;
        }
        ids::refuse_path(&cwd)?;
        let worktree = git::new_worktree(Path::new(&cwd), &name)?;
        let id = uuid::Uuid::new_v4().to_string();
        let sender = self.sender();
        self.effects.push(Effect::WorktreeThread { id: id.clone(), worktree, prompt, sender });
        Ok(id)
    }
    fn send(&mut self, thread: String, text: String, attachments: Vec<t::Attachment>) {
        if self.drive_threads("send messages to threads").is_err() {
            return;
        }
        let envelope = self.sender().into();
        self.effects.push(Effect::Send { thread, text, attachments, envelope });
    }
    fn send_with(
        &mut self,
        thread: String,
        text: String,
        attachments: Vec<t::Attachment>,
        options: t::SendOptions,
    ) {
        if self.drive_threads("send messages to threads").is_err() {
            return;
        }
        let (sender, trusted) = if options.as_plugin {
            (Some(self.plugin_sender()), self.is_trusted_builtin())
        } else {
            (self.sender(), false)
        };
        // The app's own keys are dropped, but for the composer's worktree
        // request in a project with extra folders and its Orchestrate role.
        let meta = options
            .meta
            .into_iter()
            .filter(|(key, _)| {
                !key.starts_with("hal.")
                    || [thread::WORKTREE_NOTE_META, thread::ROLE_META, thread::ROLE_WORKTREE_META]
                        .contains(&key.as_str())
            })
            .collect();
        let envelope = thread::Envelope { sender, meta, trusted, quiet: options.quiet };
        self.effects.push(Effect::Send { thread, text, attachments, envelope });
    }
    fn queue_message(&mut self, thread: String, text: String, attachments: Vec<t::Attachment>) {
        if self.drive_threads("send messages to threads").is_err() {
            return;
        }
        let envelope = self.sender().into();
        self.effects.push(Effect::QueueMessage { thread, text, attachments, envelope });
    }
    fn unqueue_message(&mut self, thread: String, id: u64) -> Option<(String, Vec<t::Attachment>)> {
        // It takes a message out of a thread's outbox, as sending puts one in.
        self.drive_threads("send messages to threads").ok()?;
        let cx = self.app();
        if let Some(remote) = ids::remote(&thread) {
            // The text, to edit; its pictures stay on that computer.
            let text = crate::computers::mirror(cx)?
                .summary(remote)?
                .outbox
                .iter()
                .find(|o| o.id == id && o.state == hal_remote_proto::OutgoingState::Queued)?
                .text
                .clone();
            self.effects.push(Effect::Unqueue(thread, id));
            return Some((text, Vec::new()));
        }
        let entity = app_state::get(cx).read(cx).thread(&thread, cx)?;
        let outgoing = entity
            .read(cx)
            .outbox
            .iter()
            .find(|o| o.id == id && o.state == crate::thread::OutgoingState::Queued)?
            .clone();
        self.effects.push(Effect::Unqueue(thread, id));
        Some((outgoing.text, outgoing.attachments.iter().map(to_wit_attachment).collect()))
    }
    fn send_queued(&mut self, thread: String, id: u64) {
        if self.drive_threads("send messages to threads").is_err() {
            return;
        }
        self.effects.push(Effect::SendQueued(thread, id));
    }
    fn outgoing_sender(&mut self, thread: String, id: u64) -> Option<t::MessageSender> {
        self.reads("outgoing-sender", &[Topic::Threads], Read::Thread(&thread));
        let cx = self.app();
        let entity = app_state::get(cx).read(cx).thread(&thread, cx)?;
        let outgoing = entity.read(cx).outbox.iter().find(|o| o.id == id)?;
        outgoing.envelope.sender.as_ref().map(|sender| to_wit_sender(sender, cx))
    }
    fn outgoing_unconfirmed(&mut self, thread: String, id: u64) -> bool {
        self.reads("outgoing-unconfirmed", &[Topic::Threads], Read::Thread(&thread));
        let cx = self.app();
        if let Some(remote) = ids::remote(&thread) {
            // That computer's summary carries it.
            return crate::computers::mirror(cx)
                .and_then(|mirror| mirror.summary(remote))
                .is_some_and(|s| s.outbox.iter().any(|o| o.id == id && o.unconfirmed));
        }
        let Some(entity) = app_state::get(cx).read(cx).thread(&thread, cx) else { return false };
        entity.read(cx).outbox.iter().any(|o| o.id == id && o.unconfirmed)
    }
    fn fork_thread(&mut self, thread: String) {
        self.effects.push(Effect::ForkThread(thread));
    }
    fn fork_thread_at(&mut self, thread: String, item: u64) -> Result<String, String> {
        if !self.item_forkable(thread.clone(), item) {
            return Err("There's no forking from there.".into());
        }
        let fork = uuid::Uuid::new_v4().to_string();
        // Made on that computer under this id: qualified, so a draft for
        // it goes there.
        let named = match ids::remote(&thread) {
            Some(remote) => ids::qualify(remote.server, &fork),
            None => fork.clone(),
        };
        self.effects.push(Effect::ForkThreadAt { thread, item, fork });
        Ok(named)
    }
    fn interrupt(&mut self, thread: String) {
        self.effects.push(Effect::Interrupt(thread));
    }
    fn stop_task(&mut self, thread: String, task: String) {
        self.effects.push(Effect::StopTask(thread, task));
    }
    fn set_model(&mut self, thread: String, model: Option<String>) {
        self.effects.push(Effect::SetModel(thread, model));
    }
    fn set_account(&mut self, thread: String, account: Option<String>) {
        if self.drive_threads("move threads to another account").is_err() {
            return;
        }
        self.effects.push(Effect::SetAccount(thread, account));
    }
    fn set_model_and_account(&mut self, thread: String, model: String, account: Option<String>) {
        // Only a real move needs the grant: a model change on the account
        // the thread is on already goes through as `set-model` does.
        // A switch to another provider is a move too: the same id there is
        // another account.
        let moves = account.is_some()
            && (self.switches_provider(&thread, &model)
                || !self.on_account(&thread, &model, account.as_deref()));
        if moves && self.drive_threads("move threads to another account").is_err() {
            return;
        }
        // A remote thread's goes to its computer; a local one's switches
        // the model, then sets the account only if the switch happened
        // ([`crate::thread::Thread::set_model_and_account`]).
        self.effects.push(Effect::SetModelAndAccount { thread, model, account });
    }
    fn thread_account(&mut self, thread: String) -> Option<String> {
        self.reads("thread-account", &[Topic::Threads], Read::Thread(&thread));
        let cx = self.app();
        if ids::is_remote(&thread) {
            return crate::computers::actions::account(&thread, cx);
        }
        let thread = app_state::get(cx).read(cx).thread(&thread, cx)?;
        thread.read(cx).account_id(cx)
    }
    fn set_thread_env(&mut self, thread: String, env: Vec<(String, String)>) {
        if self.drive_threads("change threads' environment").is_err() {
            return;
        }
        self.effects.push(Effect::SetThreadEnv(thread, env.into_iter().collect()));
    }
    fn thread_env(&mut self, thread: String) -> Vec<(String, String)> {
        self.reads("thread-env", &[Topic::Threads], Read::Thread(&thread));
        let cx = self.app();
        if ids::is_remote(&thread) {
            return ids::remote(&thread).map(|id| routing::env(id, cx)).unwrap_or_default();
        }
        let Some(thread) = app_state::get(cx).read(cx).thread(&thread, cx) else {
            return Vec::new();
        };
        thread.read(cx).env.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
    fn rename_thread(&mut self, thread: String, title: String) {
        self.effects.push(Effect::RenameThread(thread, title));
    }
    fn set_thread_background(&mut self, thread: String, background: bool) {
        if self.drive_threads("change whether threads run in the background").is_err() {
            return;
        }
        self.effects.push(Effect::SetThreadBackground(thread, background));
    }
    fn set_effort(&mut self, thread: String, effort: Option<String>) {
        self.effects.push(Effect::SetEffort(thread, effort));
    }
    fn set_mode(&mut self, thread: String, mode: t::PermissionMode) {
        // Asking more often never needs permission.
        let tightens = matches!(mode, t::PermissionMode::Ask | t::PermissionMode::Plan);
        if !tightens && self.drive_threads("change what threads may do unasked").is_err() {
            return;
        }
        self.effects.push(Effect::SetMode(thread, mode));
    }
    fn answer_permission(&mut self, thread: String, tool_id: String, allow: bool, always: bool) {
        if self.drive_threads("answer thread permission prompts").is_err() {
            return;
        }
        self.effects.push(Effect::AnswerPermission { thread, tool: tool_id, allow, always });
    }
    fn answer_question(&mut self, thread: String, tool_id: String, answers: Vec<(String, String)>) {
        if self.drive_threads("answer questions in threads").is_err() {
            return;
        }
        self.effects.push(Effect::AnswerQuestion { thread, tool: tool_id, answers });
    }
    fn toggle_expanded(&mut self, thread: String, item: u64) {
        self.effects.push(Effect::ToggleExpanded(thread, item));
    }
    fn pick_files(&mut self, token: String, images_only: bool) {
        self.effects.push(Effect::PickFiles(token, images_only));
    }
    fn pick_folder(&mut self, token: String, prompt: String) {
        self.effects.push(Effect::PickFolder(token, prompt));
    }
    fn import_attachment(&mut self, path: String) -> Result<t::Attachment, String> {
        ids::refuse_path(&path)?;
        if crate::remote::is_secret(Path::new(&path)) {
            return Err(format!("{path}: the app's own, not for plugins."));
        }
        attachments::import_file(Path::new(&path))
            .map(|a| to_wit_attachment(&a))
            .map_err(|e| format!("{e:#}"))
    }
    fn import_attachments(&mut self, input: String, paths: Vec<String>) {
        self.import_attachments_to(input, paths, false);
    }
    fn import_attachments_for(&mut self, thread: String, input: String, paths: Vec<String>) {
        self.import_attachments_to(input, paths, ids::is_remote(&thread));
    }

    // ---- UI ----------------------------------------------------------------------

    fn focus_input(&mut self, id: String) {
        self.effects.push(Effect::FocusInput(id));
    }
    fn set_input_text(&mut self, id: String, text: String) {
        self.effects.push(Effect::SetInputText(id, text));
    }
    fn replace_input_range(&mut self, id: String, start: u32, end: u32, text: String) {
        self.effects.push(Effect::ReplaceInputRange(id, start, end, text));
    }
    fn set_input_spans(&mut self, id: String, spans: Vec<t::InputSpan>) {
        let chips = spans
            .into_iter()
            .map(|s| t::InputChip {
                start: s.start,
                end: s.end,
                action: s.action,
                label: String::new(),
            })
            .collect();
        self.effects.push(Effect::SetInputChips(id, chips));
    }
    fn set_input_chips(&mut self, id: String, chips: Vec<t::InputChip>) {
        self.effects.push(Effect::SetInputChips(id, chips));
    }
    fn set_mentionables(&mut self, source: t::MentionSource) {
        self.effects.push(Effect::SetMentionables(source));
    }
    fn extend(&mut self, extensions: Vec<t::Extension>) {
        self.effects.push(Effect::Extend(extensions));
    }
    fn extensions(&mut self, point: String) -> Vec<t::ExtensionRef> {
        self.reads("extensions", &[Topic::Plugins], Read::List);
        let cx = self.app();
        cx.global::<PluginRegistry>().extensions(&point, cx.global::<super::config::UiConfig>())
    }
    fn computer_panels(
        &mut self,
        place: String,
        point: String,
    ) -> Result<Vec<t::ExtensionRef>, String> {
        self.reads("computer-panels", &[Topic::Catalog], Read::List);
        crate::computers::panels::computer_panels(&place, &point, self.app())
    }
    fn computer_entries(&mut self, place: String) -> Result<Vec<t::CatalogItem>, String> {
        self.reads("computer-entries", &[Topic::Catalog], Read::List);
        crate::computers::panels::computer_entries(&place, self.app())
    }
    fn computer_titles(&mut self, references: Vec<String>) -> Vec<Option<String>> {
        self.reads("computer-titles", &[Topic::Catalog], Read::List);
        let cx = self.app();
        references.iter().map(|r| crate::computers::panels::computer_title(r, cx)).collect()
    }
    fn mentionables(&mut self, cwd: String) -> Vec<t::MentionSource> {
        self.reads("mentionables", &[Topic::Mentionables], Read::List);
        // Nothing of this computer's plugins is about another's folder.
        if ids::is_remote(&cwd) {
            return Vec::new();
        }
        let cx = self.app();
        cx.global::<PluginRegistry>()
            .mentionables(Path::new(&cwd), cx.global::<super::config::UiConfig>())
    }
    fn publish(&mut self, channel: String, key: String, value: String) -> Result<(), String> {
        // Each render would publish again, and its readers render again:
        // a loop the round guard can't see (every render is round 1).
        if self.render_view.is_some() {
            let err = "Publishing on a channel from `render` isn't allowed: publish in `init`, \
                       and again when what you publish changes."
                .to_owned();
            if self.warned_reads.insert("publish-in-render") {
                plugin_log!(self.plugin_id, "[channels] {}: {err}", self.plugin_id);
            }
            return Err(err);
        }
        let store = super::channels::store(self.app());
        let slot = (channel.as_str(), key.as_str(), value.as_str());
        if let Err(err) =
            super::channels::check_publish(store, &self.plugin_id, &self.effects, slot)
        {
            plugin_log!(
                self.plugin_id,
                "[plugin {}] publish to {channel:?}: {err}",
                self.plugin_id
            );
            return Err(err);
        }
        let round = super::channels::round_now();
        self.effects.push(Effect::Publish { serial: self.serial, round, channel, key, value });
        Ok(())
    }
    fn published(&mut self, channel: String, project: Option<String>) -> Vec<ChannelValue> {
        self.reads("published", &[Topic::Channels], Read::Channel(&channel));
        super::channels::published(&channel, project.as_deref(), self.app())
    }
    fn mention_context(&mut self, plugin: String, kind: String, token: String) -> Option<String> {
        let cx = self.app();
        cx.global::<PluginRegistry>().mention_context(
            &plugin,
            &kind,
            &token,
            cx.global::<super::config::UiConfig>(),
        )
    }
    fn copy_to_clipboard(&mut self, text: String) {
        self.effects.push(Effect::Copy(text));
    }
    fn copy_image_to_clipboard(&mut self, png: Vec<u8>) {
        const MAX_CLIPBOARD_PNG: usize = 64 * 1024 * 1024;
        if png.starts_with(b"\x89PNG\r\n\x1a\n") && png.len() <= MAX_CLIPBOARD_PNG {
            self.effects.push(Effect::CopyImage(png));
        }
    }
    fn open_url(&mut self, url: String) {
        self.effects.push(Effect::OpenUrl(url));
    }
    fn request_render(&mut self) {
        self.effects.push(Effect::RequestRender);
    }
    // Kept here rather than applied as an effect: a scene set while rendering
    // is drawn in that frame. The effect only redraws views showing it.
    fn set_vector_scene(&mut self, name: String, scene: t::VectorScene) {
        if self.vector_scenes.set(&name, scene) {
            self.effects.push(Effect::VectorScene(name));
        }
    }
    fn clear_vector_scene(&mut self, name: String) {
        if self.vector_scenes.clear(&name) {
            self.effects.push(Effect::VectorScene(name));
        }
    }
    fn vector_zoom(&mut self, name: String, op: t::VectorZoomOp) {
        self.effects.push(Effect::VectorZoom(name, op));
    }
    fn measure_text(&mut self, texts: Vec<t::TextMeasure>) -> Vec<(f32, f32)> {
        super::vector::measure(&texts, self.app())
    }
    fn rasterize_vector_scene(
        &mut self,
        scene: t::VectorScene,
        scale: f32,
        background: Option<t::Color>,
    ) -> Result<Vec<u8>, String> {
        super::vector_export::rasterize(&scene, scale, background.as_ref())
    }
    fn subscribe(&mut self, interests: Vec<h::Interest>) {
        // Check renders against this from now on, this one's rest included:
        // the registry has it once the call returns.
        if cfg!(debug_assertions) {
            let declared = std::sync::Arc::new(Declared::new(&interests));
            // Unless the view rendering goes by its own declaration.
            if self.render_check.is_some() && !self.render_own {
                self.render_check = Some(declared.clone());
            }
            self.last_declared = Some(declared);
        }
        self.effects.push(Effect::Subscribe(interests));
    }
    fn subscribe_view(&mut self, view: u64, interests: Vec<h::Interest>) {
        // As `subscribe`, for that view's renders (and its rows'), when
        // views' declarations count at all.
        if cfg!(debug_assertions) && super::interests::views_declare() {
            let declared = std::sync::Arc::new(Declared::new(&interests));
            if self.render_check.is_some() && self.render_view == Some(view) {
                self.render_check = Some(declared.clone());
                self.render_own = true;
            }
            // Closed views' entries go now and then; open ones say theirs again.
            if self.last_declared_views.len() >= 256 {
                self.last_declared_views.clear();
            }
            self.last_declared_views.insert(view, declared);
        }
        self.effects.push(Effect::SubscribeView(view, interests));
    }
    fn set_timer(&mut self, ms: u32, token: String) {
        self.effects.push(Effect::SetTimer(ms, token));
    }
    fn open_modal(&mut self, panel: String, props: String) {
        self.effects.push(Effect::OpenModal(panel, props));
    }
    fn open_fullscreen(&mut self, panel: String, props: String) {
        self.effects.push(Effect::OpenFullscreen(panel, props));
    }
    fn open_blocking(&mut self, panel: String, props: String) {
        self.effects.push(Effect::OpenBlocking(panel, props));
    }
    fn close_modal(&mut self) {
        self.effects.push(Effect::CloseModal);
    }
    fn set_modifier_hint(&mut self, panel: Option<String>, delay_ms: u32) {
        self.effects.push(Effect::SetModifierHint(panel, delay_ms));
    }
    fn watch_modifiers(&mut self, token: Option<String>, delay_ms: u32) {
        self.effects.push(Effect::WatchModifiers(token, delay_ms));
    }
    fn held_modifiers(&mut self) -> Vec<String> {
        super::hint::held_for(&self.plugin_id, self.app())
    }

    // ---- Notifications ------------------------------------------------------------

    fn notify(&mut self, spec: t::NotificationSpec) -> Result<u64, String> {
        self.notify_limit.admit(std::time::Instant::now())?;
        let id = super::notifications::next_id();
        self.effects.push(Effect::Notify(id, self.plugin_name.clone(), spec));
        Ok(id)
    }
    fn withdraw_notification(&mut self, key: String) {
        self.effects.push(Effect::WithdrawNotification(key));
    }
    fn notifications(&mut self) -> Vec<t::Notification> {
        self.reads("notifications", &[Topic::Notifications], Read::List);
        self.app()
            .try_global::<super::notifications::Notifications>()
            .map(|n| n.items().to_vec())
            .unwrap_or_default()
    }
    fn dismiss_notification(&mut self, id: u64) {
        self.effects.push(Effect::DismissNotification(id));
    }
    fn activate_notification(&mut self, id: u64, action: Option<String>) {
        self.effects.push(Effect::ActivateNotification(id, action));
    }
    fn set_toast_panel(&mut self, panel: Option<String>) {
        self.effects.push(Effect::SetToastPanel(panel));
    }

    // ---- What's shown ------------------------------------------------------------

    fn open(&mut self, reference: String, placement: t::Placement) {
        self.effects.push(Effect::Open(reference, placement));
    }

    fn open_choosing(&mut self, reference: String) {
        self.effects.push(Effect::OpenChoosing(reference));
    }

    fn open_in_tab(&mut self, reference: String) {
        self.effects.push(Effect::OpenInTab(reference));
    }

    fn open_navigate(&mut self, reference: String) {
        self.effects.push(Effect::OpenNavigate(reference));
    }

    fn close(&mut self, reference: String) {
        self.effects.push(Effect::Close(reference));
    }

    fn views(&mut self) -> Vec<t::ViewEntry> {
        self.reads("views", &[Topic::Views], Read::List);
        let cx = self.app();
        cx.try_global::<super::screen::Screen>()
            .map(|s| s.views.iter().map(super::screen::ViewRecord::to_wit).collect())
            .unwrap_or_default()
    }

    fn phone_views(&mut self) -> Vec<t::ViewEntry> {
        self.reads("phone-views", &[Topic::Views], Read::List);
        let plugin = self.plugin_id.clone();
        crate::remote::views::phone_views(&plugin, self.app())
    }

    fn focused_view(&mut self) -> Option<u64> {
        // A paired computer's desktop view reports whether it has focus there.
        if let Some(mount) = super::registry::mount_context() {
            return mount.focused.then_some(mount.view_id);
        }
        self.reads("focused-view", &[Topic::Views], Read::List);
        self.app().try_global::<super::screen::Screen>().and_then(|s| s.focused)
    }

    fn set_offscreen(&mut self, references: Vec<String>) {
        self.effects.push(Effect::SetOffscreen(references));
    }

    fn offscreen(&mut self) -> Vec<String> {
        self.reads("offscreen", &[Topic::Views], Read::List);
        super::screen::offscreen(self.app())
    }

    fn set_workspace_context(&mut self, context: Option<t::WorkspaceContext>) {
        let context = context
            .map(|c| super::screen::WorkspaceContext { project: c.project, thread: c.thread });
        self.effects.push(Effect::SetWorkspaceContext(context));
    }

    fn current_workspace(&mut self) -> Option<t::WorkspaceContext> {
        // A paired computer's desktop view: what it's shown for there.
        if let Some(mount) = super::registry::mount_context() {
            return Some(t::WorkspaceContext { project: mount.project, thread: mount.thread });
        }
        self.reads("current-workspace", &[Topic::Views], Read::List);
        let super::screen::WorkspaceContext { project, thread } =
            super::screen::current_workspace(self.app())?;
        Some(t::WorkspaceContext { project, thread })
    }

    fn click_modifiers(&mut self) -> Vec<String> {
        self.app()
            .try_global::<super::view::ClickModifiers>()
            .map(|m| m.0.clone())
            .unwrap_or_default()
    }

    fn user_input_age(&mut self) -> Option<u64> {
        let age = super::screen::user_input_age(self.app())?;
        Some(u64::try_from(age.as_millis()).unwrap_or(u64::MAX))
    }

    fn focus_view(&mut self, view: u64) {
        self.effects.push(Effect::FocusView(view));
    }

    fn focus_view_itself(&mut self, view: u64) {
        self.effects.push(Effect::FocusViewItself(view));
    }

    fn set_view_keys(&mut self, keys: Vec<String>) {
        self.effects.push(Effect::SetViewKeys(keys));
    }

    fn scope_commands(&mut self, names: Vec<String>) {
        self.effects.push(Effect::ScopeCommands(names));
    }

    fn set_command_state(&mut self, name: String, state: t::CommandState) {
        self.effects.push(Effect::SetCommandState(name, state));
    }

    fn list_drops(&mut self, targets: Vec<(String, t::Axis)>) {
        self.effects.push(Effect::ListDrops(targets));
    }

    fn watch_drags(&mut self, prefixes: Vec<String>, drawn: Vec<String>, action: String) {
        self.effects.push(Effect::WatchDrags(super::registry::DragWatch {
            prefixes,
            drawn,
            action,
        }));
    }

    fn current_drag(&mut self) -> Option<t::DragState> {
        self.reads("current-drag", &[Topic::Views], Read::List);
        super::view::followed_drag(&self.plugin_id, self.app())
    }

    fn watch_reference_drops(&mut self, targets: Vec<String>, action: String) {
        self.effects
            .push(Effect::WatchReferences(super::registry::ReferenceWatch { targets, action }));
    }

    fn hovered_reference(&mut self) -> Option<t::ReferenceHover> {
        self.reads("hovered-reference", &[Topic::Views], Read::List);
        super::view::hovered_reference(&self.plugin_id, self.app())
    }

    fn drag_cards(&mut self, cards: Vec<t::DragCard>) {
        self.effects.push(Effect::DragCards(cards));
    }

    fn glide_nodes(&mut self, prefixes: Vec<String>) {
        self.effects.push(Effect::GlideNodes(prefixes));
    }

    fn divider_clicks(&mut self, action: String) {
        self.effects.push(Effect::DividerClicks(action));
    }

    fn sliders(&mut self, sliders: Vec<(String, u32)>) {
        self.effects.push(Effect::Sliders(sliders));
    }

    fn scoped_commands(&mut self) -> Vec<String> {
        self.reads("scoped-commands", &[Topic::Plugins], Read::List);
        self.app().global::<super::registry::PluginRegistry>().scoped_commands()
    }

    fn publish_catalog(&mut self, entries: Vec<t::CatalogEntry>) {
        self.effects.push(Effect::PublishCatalog(entries));
    }

    fn catalog(&mut self) -> Vec<t::CatalogItem> {
        self.reads("catalog", &[Topic::Catalog], Read::List);
        super::screen::catalog(self.app())
    }

    fn visit(&mut self, key: String) {
        self.effects.push(Effect::Visit(key));
    }

    fn recent(&mut self) -> Vec<String> {
        self.reads("recent", &[Topic::Catalog], Read::List);
        super::recent::keys(self.app())
    }

    // ---- Layout & plugins --------------------------------------------------------

    fn current_layout(&mut self) -> String {
        self.reads("current-layout", &[Topic::Plugins], Read::List);
        let cx = self.app();
        registry::current_layout(cx).unwrap_or_default()
    }
    fn set_layout(&mut self, layout: String) {
        self.effects.push(Effect::SetLayout(layout));
    }
    fn surfaces(&mut self) -> Vec<t::SurfaceRef> {
        self.reads("surfaces", &[Topic::Plugins], Read::List);
        let cx = self.app();
        cx.global::<PluginRegistry>().surfaces()
    }
    fn keybindings(&mut self) -> Vec<t::Keybinding> {
        self.reads("keybindings", &[Topic::Keybindings], Read::List);
        super::keys::all(self.app())
    }
    fn set_keybinding(&mut self, id: String, keys: Option<Vec<String>>) -> Result<(), String> {
        self.builtin_only("change keyboard shortcuts")?;
        let binding = super::keys::all(self.app())
            .into_iter()
            .find(|b| b.id == id)
            .ok_or_else(|| format!("Nothing is called “{id}”."))?;
        for k in keys.iter().flatten() {
            let normal = super::keys::normalize(k)
                .ok_or_else(|| format!("“{k}” isn't a key the app can read."))?;
            if binding.single && normal.contains(' ') {
                return Err(format!("{} takes single keystrokes, not chords.", binding.title));
            }
        }
        self.effects.push(Effect::SetKeybinding(id, keys));
        Ok(())
    }
    fn set_capability(
        &mut self,
        plugin: String,
        capability: String,
        allow: bool,
    ) -> Result<(), String> {
        self.builtin_only("change what plugins may do")?;
        if !crate::processes::grants::ASKED.contains(&capability.as_str()) {
            return Err(format!("“{capability}” isn't something the user is asked about."));
        }
        let grantee = self.app().global::<PluginRegistry>().listed_grantee(&plugin)?;
        self.effects.push(Effect::SetCapability(grantee, capability, allow));
        Ok(())
    }
    // The two reads below check `is_builtin`, not `is_trusted_builtin`:
    // reading isn't privileged (`hal status` shows the same), and the
    // Plugins panel would draw without them while `hal` drives the UI.
    fn permissions(&mut self) -> Vec<t::PluginPermissions> {
        if !self.is_builtin() {
            return Vec::new();
        }
        self.reads("permissions", &[Topic::Plugins], Read::List);
        let cx = self.app();
        cx.global::<PluginRegistry>().permissions(cx)
    }
    fn project_trusts(&mut self) -> Vec<t::ProjectTrust> {
        if !self.is_builtin() {
            return Vec::new();
        }
        self.reads("project-trusts", &[Topic::Plugins], Read::List);
        crate::processes::grants::project_trusts(self.app())
    }
    fn set_project_trust(&mut self, folder: String, trusted: bool) -> Result<(), String> {
        self.builtin_only("change which projects' plugins load")?;
        if !std::path::Path::new(&folder).is_absolute() {
            return Err(format!("“{folder}” isn't a project folder: give its absolute path."));
        }
        self.effects.push(Effect::SetProjectTrust(folder, trusted));
        Ok(())
    }
    fn keys_for(&mut self, name: String) -> Vec<String> {
        self.reads("keys-for", &[Topic::Keybindings], Read::List);
        let plugin = self.plugin_id.clone();
        super::keys::keys_for(&plugin, &name, self.app())
    }
    fn hint_keys_for(&mut self, name: String) -> Vec<String> {
        if let Some(mount) = super::registry::mount_context() {
            if let Some(keys) = mount.keybindings.get(&name) {
                return keys.clone();
            }
            let plugin = self.plugin_id.clone();
            return super::keys::defaults_for(&plugin, &name, self.app());
        }
        self.reads("hint-keys-for", &[Topic::Keybindings], Read::List);
        let plugin = self.plugin_id.clone();
        super::keys::keys_for(&plugin, &name, self.app())
    }
    fn capture_keys(&mut self, on: bool) {
        self.effects.push(Effect::CaptureKeys(on));
    }
    fn settings_sections(&mut self) -> Vec<t::SettingsSection> {
        self.reads("settings-sections", &[Topic::Plugins], Read::List);
        let cx = self.app();
        cx.global::<PluginRegistry>().settings_sections_with(cx.global::<super::config::UiConfig>())
    }
    fn commands(&mut self) -> Vec<t::CommandRef> {
        self.reads("commands", &[Topic::Keybindings, Topic::Plugins], Read::List);
        let cx = self.app();
        cx.global::<PluginRegistry>().commands()
    }
    fn run_command(&mut self, id: String) {
        self.effects.push(Effect::RunCommand(id));
    }
    fn call_plugin(&mut self, plugin: String, method: String, args: Vec<String>) {
        self.effects.push(Effect::CallPlugin(plugin, method, args));
    }
    fn plugins(&mut self) -> Vec<t::PluginStatus> {
        self.reads("plugins", &[Topic::Plugins], Read::List);
        let cx = self.app();
        cx.global::<PluginRegistry>().statuses(cx)
    }
    fn reload_plugin(&mut self, id: String) {
        self.effects.push(Effect::ReloadPlugin(id));
    }
    fn recheck_requirements(&mut self) {
        self.effects.push(Effect::RecheckRequirements);
    }
    fn set_plugin_enabled(&mut self, id: String, enabled: bool) {
        if self.builtin_only("turn plugins on or off").is_err() {
            return;
        }
        self.effects.push(Effect::SetPluginEnabled(id, enabled));
    }
    fn plugin_sources(&mut self) -> Vec<t::PluginSource> {
        self.reads("plugin-sources", &[Topic::Plugins], Read::List);
        let cx = self.app();
        cx.global::<PluginRegistry>().sources(cx.global::<super::config::UiConfig>())
    }
    fn set_plugin_live_reload(&mut self, id: String, on: bool) {
        self.effects.push(Effect::SetPluginLiveReload(id, on));
    }

    // ---- Theme -------------------------------------------------------------------

    fn set_theme(&mut self, overrides: Vec<(String, u32)>) {
        self.effects.push(Effect::SetTheme(overrides));
    }
    fn customize_plugin(&mut self, id: String) {
        // Copies a built-in into the user's folder and starts a thread.
        if self.builtin_only("customize plugins").is_err() {
            return;
        }
        self.effects.push(Effect::CustomizePlugin(id));
    }
    fn create_plugin(&mut self, name: String, idea: String) {
        // Starts a thread on `idea`, as `start_thread` would.
        if self.drive_threads("start threads").is_err() {
            return;
        }
        self.effects.push(Effect::CreatePlugin(name, idea));
    }
    fn merge_plugin_update(&mut self, id: String) {
        // Rewrites the user's copy, then starts a thread on it.
        if self.builtin_only("merge plugin updates").is_err() {
            return;
        }
        self.effects.push(Effect::MergePluginUpdate(id));
    }
    fn reset_plugin(&mut self, id: String) {
        if self.builtin_only("reset plugins").is_err() {
            return;
        }
        self.effects.push(Effect::ResetPlugin(id));
    }

    fn toolchain(&mut self) -> t::ToolchainInfo {
        self.reads("toolchain", &[Topic::Settings], Read::List);
        use super::toolchain::{State, ToolchainStatus};
        let cx = self.app();
        let state = cx.try_global::<ToolchainStatus>().map(|s| s.state.clone());
        match state {
            Some(State::Ready(tc)) => t::ToolchainInfo {
                state: t::ToolchainState::Ready,
                managed: tc.managed,
                version: tc.version,
                detail: tc.cargo.plugin_path(),
            },
            Some(State::Installing(line)) => t::ToolchainInfo {
                state: t::ToolchainState::Installing,
                managed: true,
                version: String::new(),
                detail: line,
            },
            Some(State::Failed(err)) => t::ToolchainInfo {
                state: t::ToolchainState::Failed,
                managed: true,
                version: String::new(),
                detail: err,
            },
            Some(State::Missing(reason)) => t::ToolchainInfo {
                state: t::ToolchainState::Missing,
                managed: false,
                version: String::new(),
                detail: reason,
            },
            Some(State::Detecting) => t::ToolchainInfo {
                state: t::ToolchainState::Installing,
                managed: false,
                version: String::new(),
                detail: "Looking for Rust…".into(),
            },
            None => t::ToolchainInfo {
                state: t::ToolchainState::Missing,
                managed: false,
                version: String::new(),
                detail: String::new(),
            },
        }
    }
    fn install_toolchain(&mut self) {
        if self.builtin_only("install the plugin toolchain").is_err() {
            return;
        }
        self.effects.push(Effect::InstallToolchain);
    }
    fn remove_toolchain(&mut self) {
        if self.builtin_only("remove the plugin toolchain").is_err() {
            return;
        }
        self.effects.push(Effect::RemoveToolchain);
    }

    // ---- Settings ----------------------------------------------------------------

    fn claude_config(&mut self) -> t::ClaudeConfigInfo {
        self.reads("claude-config", &[Topic::Settings], Read::List);
        use crate::claude::config_dir;
        let show = |p: &Path| config_dir::tidy(p);
        t::ClaudeConfigInfo {
            current: show(&config_dir::default_dir()),
            chosen: None,
            default_dir: show(&config_dir::default_dir()),
            found: config_dir::cached_found(self.app()).to_vec(),
        }
    }
    fn legacy_claude_settings(&mut self) -> (bool, Option<String>) {
        crate::settings::get(|s| {
            (!s.claude_off, s.claude_config_dir.as_ref().map(|p| p.plugin_path()))
        })
    }
    fn prompt_cache_1h(&mut self) -> bool {
        self.reads("prompt-cache-1h", &[Topic::Settings], Read::List);
        let pref = if self.plugin_id == agent::CLAUDE {
            self.kv.get("cache-1h").cloned()
        } else if let Some(instance) = registry::instance(agent::CLAUDE, self.app()) {
            instance.try_borrow_mut().ok().and_then(|mut i| i.state().kv.get("cache-1h").cloned())
        } else {
            super::config::load_kv(agent::CLAUDE).get("cache-1h").cloned()
        };
        pref.map_or_else(|| crate::settings::get(|s| s.prompt_cache_1h), |s| s == "on")
    }
    fn idle_session_minutes(&mut self) -> u32 {
        self.reads("idle-session-minutes", &[Topic::Settings], Read::List);
        crate::settings::get(|s| s.idle_session_minutes)
    }
    fn set_idle_session_minutes(&mut self, minutes: u32) -> Result<(), String> {
        self.effects.push(Effect::Changed(Topics::of(Topic::Settings)));
        crate::settings::update(|s| s.idle_session_minutes = minutes)
    }
    fn get_auto_archive(&mut self) -> t::AutoArchive {
        self.reads("get-auto-archive", &[Topic::Settings], Read::List);
        crate::settings::get(|s| t::AutoArchive {
            enabled: s.auto_archive,
            // A hand-edited file may hold one `set-auto-archive` refuses.
            hours: s.auto_archive_hours.clamp(1, crate::settings::MAX_AUTO_ARCHIVE_HOURS),
        })
    }
    fn set_auto_archive(&mut self, settings: t::AutoArchive) -> Result<(), String> {
        let max = crate::settings::MAX_AUTO_ARCHIVE_HOURS;
        if !(1..=max).contains(&settings.hours) {
            return Err(format!("Pick 1 to {max} hours."));
        }
        self.effects.push(Effect::Changed(Topics::of(Topic::Settings)));
        crate::settings::update(|s| {
            s.auto_archive = settings.enabled;
            s.auto_archive_hours = settings.hours;
        })
    }
    fn mini_agent_model(&mut self, provider: Option<String>) -> (Option<String>, Option<String>) {
        self.reads("mini-agent-model", &[Topic::Models, Topic::Settings], Read::List);
        let choice = crate::settings::get(|s| s.mini_agent_model.clone());
        let selected = agent::utility::select(choice.as_deref(), provider.as_deref(), self.app());
        (choice, selected.map(|m| format!("{}:{}", m.provider, m.model)))
    }

    fn set_mini_agent_model(&mut self, choice: Option<String>) -> Result<(), String> {
        if self.plugin_id != "hal.mini-agent" {
            return Err("The mini-agent owns this setting.".into());
        }
        crate::settings::update(|s| s.mini_agent_model = choice)?;
        self.effects.push(Effect::Changed(Topics::of(Topic::Settings)));
        Ok(())
    }

    fn new_thread_defaults(&mut self) -> t::ThreadDefaults {
        self.reads("new-thread-defaults", &[Topic::Settings], Read::List);
        crate::settings::get(|s| t::ThreadDefaults {
            model: s.new_thread_model.clone().map(agent::plugins::qualify_model),
            effort: s.new_thread_effort.clone(),
            mode: s.new_thread_mode.map(to_wit_mode),
        })
    }
    fn set_new_thread_defaults(&mut self, defaults: t::ThreadDefaults) -> Result<(), String> {
        self.effects.push(Effect::Changed(Topics::of(Topic::Settings)));
        // As with `set_mode`: asking more often never needs permission.
        let old = crate::settings::get(|s| s.new_thread_mode);
        if loosens(old, defaults.mode.map(from_wit_mode)) {
            self.drive_threads("change what new threads may do unasked")?;
        }
        let blank = |v: Option<String>| v.filter(|v| !v.trim().is_empty());
        crate::settings::update(|s| {
            s.new_thread_model = blank(defaults.model);
            s.new_thread_effort = blank(defaults.effort);
            s.new_thread_mode = defaults.mode.map(from_wit_mode);
        })
    }

    fn get_project_settings(&mut self, path: String) -> t::ProjectSettings {
        self.reads("get-project-settings", &[Topic::Settings], Read::List);
        to_wit_project_settings(crate::settings::project_settings(Path::new(&path)))
    }

    fn all_project_settings(&mut self) -> Vec<(String, t::ProjectSettings)> {
        self.reads("all-project-settings", &[Topic::Settings], Read::List);
        let saved = crate::settings::all_project_settings();
        if saved.is_empty() {
            return Vec::new();
        }
        let cx = self.app();
        let state = app_state::get(cx);
        let known_by_canonical: std::collections::HashMap<PathBuf, String> = state
            .read(cx)
            .projects
            .iter()
            .map(|p| (crate::settings::canonical_project_path(&p.path), p.path.plugin_path()))
            .collect();
        saved
            .into_iter()
            .map(|(path, s)| {
                // Use the exact path string `host::projects()` reports so symlink
                // aliases (e.g. `/tmp` vs `/private/tmp`) match in plugins.
                let canonical = crate::settings::canonical_project_path(&path);
                let display_path = known_by_canonical
                    .get(&canonical)
                    .cloned()
                    .unwrap_or_else(|| path.plugin_path());
                (display_path, to_wit_project_settings(s))
            })
            .collect()
    }

    fn set_project_settings(
        &mut self,
        path: String,
        settings: t::ProjectSettings,
    ) -> Result<(), String> {
        let path_buf = PathBuf::from(&path);
        let next = crate::settings::ProjectSettings {
            name: settings.name,
            initials: settings.initials,
            provider: settings.provider,
            model: settings.model,
            effort: settings.effort,
            auto_archive_hours: settings.auto_archive_hours,
            // Not in the WIT record: `set_project_settings` keeps them as saved.
            extra_folders: Vec::new(),
        };
        crate::settings::set_project_settings(&path_buf, next)?;
        self.effects.push(Effect::Changed(Topics::of(Topic::Settings)));
        self.effects.push(Effect::SyncProjectName(path_buf));
        Ok(())
    }

    fn project_folders(&mut self, path: String) -> Vec<String> {
        self.reads("project-folders", &[Topic::Settings], Read::List);
        crate::settings::project_folders(Path::new(&path)).iter().map(|f| f.plugin_path()).collect()
    }

    fn set_project_folders(&mut self, path: String, folders: Vec<String>) -> Result<(), String> {
        let folders = folders.into_iter().map(PathBuf::from).collect();
        crate::settings::set_project_folders(Path::new(&path), folders)?;
        self.effects.push(Effect::Changed(Topics::of(Topic::Settings)));
        Ok(())
    }

    // ---- Storage -----------------------------------------------------------------

    fn kv_get(&mut self, key: String) -> Option<String> {
        self.kv.get(&key).cloned()
    }
    fn kv_set(&mut self, key: String, value: Option<String>) {
        let cache = super::config::is_cache_key(&key);
        match value {
            Some(value) => {
                if self.kv.get(&key).map(String::as_str) == Some(value.as_str()) {
                    return;
                }
                self.kv.insert(key, value);
            }
            None => {
                if !self.kv.contains_key(&key) {
                    return;
                }
                self.kv.remove(&key);
            }
        }
        let mut parts = self.effective_kv_dirty();
        if cache {
            parts.cache = true;
        } else {
            parts.main = true;
        }
        self.kv_dirty_parts = parts;
        self.kv_dirty = true;
    }
    fn kv_commit(&mut self, on_saved: String) {
        // Unanswered until this commit is: an earlier answer is forgotten.
        super::kv_writer::forget(&self.plugin_id, &on_saved);
        self.kv_commits.retain(|a| *a != on_saved);
        self.kv_commits.push(on_saved);
    }
    fn kv_commit_result(&mut self, on_saved: String) -> Option<Result<(), String>> {
        super::kv_writer::answer(&self.plugin_id, &on_saved)
    }

    // ---- Session state (src/plugins/session_store.rs) ----------------------------

    fn state_get(&mut self, key: String) -> Option<String> {
        super::session_store::get(&self.plugin_id, &key)
    }
    fn state_set(&mut self, key: String, value: Option<String>) {
        super::session_store::set(&self.plugin_id, key, value);
    }
    fn state_keys(&mut self) -> Vec<String> {
        super::session_store::keys(&self.plugin_id)
    }

    // ---- Capabilities (src/processes/grants.rs) ------------------------------------

    fn capability(&mut self, name: String) -> t::CapabilityState {
        self.reads("capability", &[Topic::Plugins], Read::List);
        crate::processes::grants::state(self, &name)
    }

    fn refuse_hal_input(&mut self, doing: String) -> bool {
        if !crate::processes::grants::builtins_withheld() {
            return false;
        }
        let id = &self.plugin_id;
        let who = super::drive::who_asks();
        super::drive::refused(
            id,
            format!("{who} can't make {id} {doing}: {}", super::drive::only_the_user()),
        );
        true
    }

    // ---- Processes (src/processes) -------------------------------------------------

    fn process_spawn(&mut self, id: String, opts: t::SpawnOptions) -> Result<(), String> {
        ids::refuse_path(&opts.cwd)?;
        crate::processes::spawn(self, id, opts)
    }
    fn processes(&mut self) -> Vec<t::ProcessInfo> {
        crate::processes::list(self)
    }
    fn process(&mut self, id: String) -> Option<t::ProcessInfo> {
        crate::processes::info(self, &id)
    }
    fn process_pid(&mut self, id: String) -> Option<u32> {
        crate::processes::pid(self, &id)
    }
    fn process_read(
        &mut self,
        id: String,
        offset: u64,
        max_bytes: u32,
    ) -> Option<t::ProcessReadResult> {
        crate::processes::read(self, &id, offset, max_bytes)
    }
    fn process_write(&mut self, id: String, data: Vec<u8>) -> Result<(), String> {
        crate::processes::write(self, &id, data)
    }
    fn process_close_stdin(&mut self, id: String) {
        crate::processes::close_stdin(self, &id)
    }
    fn process_resize(&mut self, id: String, rows: u16, cols: u16) {
        crate::processes::resize(self, &id, rows, cols)
    }
    fn process_kill(&mut self, id: String, signal: Option<i32>) {
        crate::processes::kill(self, &id, signal)
    }
    fn process_forget(&mut self, id: String) {
        crate::processes::forget(self, &id)
    }

    // ---- Workers (src/plugins/worker.rs) ------------------------------------------

    fn worker_post(&mut self, worker: String, message: String) -> Result<(), String> {
        let allowed = crate::processes::grants::worker_capabilities(self);
        super::worker::post(self, worker, message, allowed)
    }
    fn worker_stop(&mut self, worker: String) {
        super::worker::stop(self, &worker);
    }
    fn worker_emit(&mut self, message: String) {
        super::worker::emit(self, message);
    }

    // ---- Resource usage (src/usage.rs) ------------------------------------------

    fn resource_usage(&mut self) -> t::UsageSample {
        resource_usage(self)
    }
    fn end_process(&mut self, pid: u32, force: bool) -> Result<(), String> {
        crate::processes::end(self, pid, force)
    }

    fn read_folder(&mut self, path: String) -> Result<Vec<t::FolderEntry>, String> {
        ids::refuse_path(&path)?;
        if crate::remote::is_secret(Path::new(&path)) {
            return Err(format!("{path}: the app's own, not for plugins."));
        }
        crate::textfiles::read_folder(self, &path)
    }
    fn file_open(&mut self, path: String) -> Result<u32, String> {
        ids::refuse_path(&path)?;
        crate::textfiles::open(self, &path)
    }
    fn file(&mut self, handle: u32) -> Option<t::FileInfo> {
        crate::textfiles::info(self, handle)
    }
    fn file_lines(
        &mut self,
        handle: u32,
        start: u64,
        count: u32,
        max_line_bytes: u32,
    ) -> Vec<String> {
        crate::textfiles::lines(self, handle, start, count, max_line_bytes)
    }
    fn file_view_scroll(&mut self, handle: u32, line: u64) {
        crate::textfiles::scroll(self, handle, line)
    }
    fn file_view_state(&mut self, handle: u32) -> Option<t::FileViewInfo> {
        crate::ui::file_view::state(&self.plugin_id, handle, self.app())
    }
    fn file_view_language(&mut self, handle: u32) -> Option<String> {
        crate::ui::file_view::language(&self.plugin_id, handle, self.app())
    }
    fn set_file_view_language(&mut self, handle: u32, language: Option<String>) {
        self.effects.push(Effect::FileViewLanguage(handle, language));
    }
    fn set_file_view_wrap(&mut self, handle: u32, wrap: bool) {
        self.effects.push(Effect::FileViewWrap(handle, wrap));
    }
    fn languages(&mut self) -> Vec<String> {
        crate::highlight::Language::all().into_iter().map(str::to_owned).collect()
    }
    fn file_view_keys(&mut self, keys: Vec<(String, String)>) {
        self.effects.push(Effect::FileViewKeys(keys));
    }
    fn file_find(&mut self, handle: u32, query: String, case_sensitive: bool) {
        crate::textfiles::find(self, handle, &query, case_sensitive)
    }
    fn file_find_state(&mut self, handle: u32) -> Option<t::FileFindInfo> {
        crate::textfiles::find_state(self, handle)
    }
    fn file_find_next(&mut self, handle: u32, forward: bool) -> Option<u64> {
        crate::textfiles::find_next(self, handle, forward)
    }
    fn file_edit(&mut self, handle: u32) -> Result<(), String> {
        crate::textfiles::edit(self, handle)
    }
    fn file_edit_state(&mut self, handle: u32) -> Option<t::FileEditInfo> {
        crate::textfiles::edit_state(self, handle)
    }
    fn file_save(&mut self, handle: u32) -> Result<(), String> {
        crate::textfiles::save(self, handle)
    }
    fn file_edit_resolve(&mut self, handle: u32, keep: bool) {
        crate::textfiles::edit_resolve(self, handle, keep)
    }
    fn set_blur(&mut self, radius: f32) {
        self.effects.push(Effect::SetBlur(radius));
    }
    fn set_motion(&mut self, windows: bool, panes: bool) {
        self.effects.push(Effect::SetMotion { windows, panes });
    }
    fn set_fonts(&mut self, ui: String, mono: String) {
        self.effects.push(Effect::SetFonts { ui, mono });
    }
    fn set_text_size(&mut self, ui: f32, mono: f32) {
        self.effects.push(Effect::SetTextSize { ui, mono });
    }
    fn backdrop_blur(&mut self, id: String, spec: Option<t::BackdropSpec>) {
        self.effects.push(Effect::BackdropBlur(id, spec));
    }
    fn webview_open(&mut self, url: String, on_change: String) -> Result<u32, String> {
        crate::processes::grants::gate(
            self,
            crate::processes::grants::WEB,
            "open web pages",
            true,
        )?;
        // Another computer's PDF: a blank page, which loads it once it's here.
        #[cfg(target_os = "macos")]
        if crate::computers::documents::is_handle(&url) {
            let page = crate::ui::webview::open(&self.plugin_id, "", &on_change)?;
            self.effects.push(Effect::OpenDocument(page, url));
            return Ok(page);
        }
        #[cfg(target_os = "macos")]
        return crate::ui::webview::open(&self.plugin_id, &url, &on_change);
        #[cfg(not(target_os = "macos"))]
        return Err(format!(
            "Web pages aren't available on this device (asked for {url}, {on_change})."
        ));
    }
    fn webview_show(&mut self, id: String, handle: Option<u32>) {
        self.effects.push(Effect::WebviewShow(id, handle));
    }
    fn webview_navigate(&mut self, handle: u32, url: String) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::navigate(&self.plugin_id, handle, &url);
        #[cfg(not(target_os = "macos"))]
        let _ = (handle, url);
    }
    fn webview_back(&mut self, handle: u32) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::back(&self.plugin_id, handle);
        #[cfg(not(target_os = "macos"))]
        let _ = handle;
    }
    fn webview_forward(&mut self, handle: u32) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::forward(&self.plugin_id, handle);
        #[cfg(not(target_os = "macos"))]
        let _ = handle;
    }
    fn webview_reload(&mut self, handle: u32) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::reload(&self.plugin_id, handle);
        #[cfg(not(target_os = "macos"))]
        let _ = handle;
    }
    fn webview_stop(&mut self, handle: u32) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::stop(&self.plugin_id, handle);
        #[cfg(not(target_os = "macos"))]
        let _ = handle;
    }
    fn webview_state(&mut self, handle: u32) -> Option<WebviewInfo> {
        #[cfg(target_os = "macos")]
        return crate::ui::webview::state(&self.plugin_id, handle);
        #[cfg(not(target_os = "macos"))]
        return {
            let _ = handle;
            None
        };
    }
    fn webview_focus(&mut self, handle: u32) {
        self.effects.push(Effect::WebviewFocus(handle));
    }
    fn webview_set_zoom(&mut self, handle: u32, zoom: f32) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::set_zoom(&self.plugin_id, handle, zoom);
        #[cfg(not(target_os = "macos"))]
        let _ = (handle, zoom);
    }
    fn select_input(&mut self, id: String) {
        self.effects.push(Effect::SelectInput(id));
    }
    fn webview_find(&mut self, handle: u32, query: String, forward: bool) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::find(&self.plugin_id, handle, &query, forward);
        #[cfg(not(target_os = "macos"))]
        let _ = (handle, query, forward);
    }
    fn webview_close(&mut self, handle: u32) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::close(&self.plugin_id, handle);
        #[cfg(not(target_os = "macos"))]
        let _ = handle;
    }
    fn webview_dialog(&mut self, handle: u32) -> Option<WebviewDialogInfo> {
        #[cfg(target_os = "macos")]
        return crate::ui::webview::dialog(&self.plugin_id, handle);
        #[cfg(not(target_os = "macos"))]
        return {
            let _ = handle;
            None
        };
    }
    fn webview_answer_dialog(&mut self, handle: u32, ok: bool, text: String) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::answer_dialog(&self.plugin_id, handle, ok, &text);
        #[cfg(not(target_os = "macos"))]
        let _ = (handle, ok, text);
    }
    fn http_request(&mut self, request: HttpSpec, on_change: String) -> Result<u32, String> {
        crate::http::request(self, request, on_change)
    }
    fn http_state(&mut self, handle: u32) -> Option<HttpInfo> {
        crate::http::global().info(&self.plugin_id, handle)
    }
    fn http_read(&mut self, handle: u32, offset: u64, max_bytes: u32) -> Option<HttpChunk> {
        crate::http::global().read(&self.plugin_id, handle, offset, max_bytes as usize)
    }
    fn http_cancel(&mut self, handle: u32) {
        crate::http::global().cancel(&self.plugin_id, handle);
    }
    fn http_forget(&mut self, handle: u32) {
        crate::http::global().forget(&self.plugin_id, handle);
    }
    fn webview_downloads(&mut self) -> Vec<WebviewDownload> {
        #[cfg(target_os = "macos")]
        return crate::ui::webview::downloads::list(&self.plugin_id);
        #[cfg(not(target_os = "macos"))]
        return Vec::new();
    }
    fn webview_download_cancel(&mut self, id: u32) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::downloads::cancel(&self.plugin_id, id);
        #[cfg(not(target_os = "macos"))]
        let _ = id;
    }
    fn webview_download_reveal(&mut self, id: u32) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::downloads::reveal(&self.plugin_id, id);
        #[cfg(not(target_os = "macos"))]
        let _ = id;
    }
    fn webview_download_forget(&mut self, id: u32) {
        #[cfg(target_os = "macos")]
        crate::ui::webview::downloads::forget(&self.plugin_id, id);
        #[cfg(not(target_os = "macos"))]
        let _ = id;
    }
    fn log_lines(&mut self, plugin: Option<String>, after: u64, limit: u32) -> Vec<LogLine> {
        crate::log::lines(plugin.as_deref(), after, limit as usize)
            .into_iter()
            .map(|l| LogLine { seq: l.seq, at_ms: l.at_ms, host: l.host, text: l.text })
            .collect()
    }
    fn log_to_disk(&mut self) -> Option<u64> {
        self.reads("log-to-disk", &[Topic::Settings], Read::List);
        crate::log::disk_until()
    }
    fn log_file(&mut self) -> String {
        crate::log::disk_path().plugin_path()
    }
    fn set_menus(&mut self, menus: Vec<h::Menu>) {
        self.effects.push(Effect::SetMenus(menus));
    }
    fn app_name(&mut self) -> String {
        crate::locations::APP_NAME.to_owned()
    }
    fn data_folders(&mut self) -> h::DataFolderInfo {
        use crate::locations::DataChoice;
        h::DataFolderInfo {
            current: crate::data_folder::name(crate::data_folder::current()).to_owned(),
            own_folder: DataChoice::Own.folder().plugin_path(),
            other_folder: DataChoice::Other.folder().plugin_path(),
            other_name: crate::locations::OTHER_APP_NAME.to_owned(),
        }
    }
    fn set_data_folder(&mut self, choice: String) -> Result<(), String> {
        // A relaunch stops every turn in progress: the user's call.
        self.builtin_only("switch the data folder")?;
        let choice = crate::data_folder::parse(&choice)?;
        if crate::data_folder::choose(choice)? {
            self.effects.push(Effect::Relaunch);
        }
        Ok(())
    }
    fn request_profile_reset(&mut self) -> Result<(), String> {
        self.builtin_only("reset all app data")?;
        self.effects.push(Effect::ConfirmProfileReset);
        Ok(())
    }
    fn app_icon(&mut self) -> String {
        crate::settings::AppIcon::current().name().to_owned()
    }
    fn set_app_icon(&mut self, name: String) -> Result<(), String> {
        self.builtin_only("change the app icon")?;
        let icon = crate::settings::AppIcon::parse(&name)
            .ok_or_else(|| format!("No app icon {name:?}: original, pale-blue or blueprint."))?;
        self.effects.push(Effect::SetAppIcon(icon));
        Ok(())
    }
    fn register_icon(&mut self, name: String, svg: String) -> Result<String, String> {
        let full = format!("{}/{name}", self.plugin_id);
        let checked = if self.in_init {
            crate::ui::icons::check_plugin_icon(&name, &svg)
        } else {
            Err("register-icon works only in init.".to_owned())
        };
        match checked {
            Ok(()) => {
                self.icons.insert(name, svg.into_bytes().into());
                Ok(full)
            }
            Err(why) => {
                plugin_log!(self.plugin_id, "[icons] {full} refused: {why}");
                Err(why)
            }
        }
    }
    fn app_info(&mut self) -> h::AppDetails {
        self.reads("app-info", &[Topic::Settings], Read::List);
        let cx = self.app();
        if crate::instance::host_changes_stale(cx) {
            self.effects.push(Effect::RefreshHostChanges);
        }
        crate::instance::details(self.app())
    }
    fn update_status(&mut self) -> h::AppUpdates {
        self.reads("update-status", &[Topic::Settings], Read::List);
        let status = crate::updater::status(self.app());
        h::AppUpdates {
            supported: status.supported,
            channel: crate::updater::channel_name(status.channel).to_owned(),
            phase: crate::updater::phase_name(status.phase).to_owned(),
            newer: status.newer.map(|r| h::AppRelease {
                version: r.version,
                notes: r.notes,
                notes_url: r.notes_url,
                published: r.published,
            }),
            checked: status.checked,
            error: status.error,
        }
    }
    fn check_for_updates(&mut self) -> Result<(), String> {
        self.builtin_only("check for updates")?;
        self.effects.push(Effect::Update(crate::updater::Request::Check));
        Ok(())
    }
    fn install_update(&mut self) -> Result<(), String> {
        self.builtin_only("install an update")?;
        self.effects.push(Effect::Update(crate::updater::Request::Install));
        Ok(())
    }
    fn set_update_channel(&mut self, channel: String) -> Result<(), String> {
        self.builtin_only("change the update channel")?;
        let channel = crate::updater::parse_channel(&channel)?;
        self.effects.push(Effect::Update(crate::updater::Request::Channel(channel)));
        Ok(())
    }
    fn update_install_mode(&mut self) -> String {
        self.reads("update-install-mode", &[Topic::Settings], Read::List);
        crate::updater::install_mode_name(crate::updater::install_mode()).to_owned()
    }
    fn set_update_install_mode(&mut self, mode: String) -> Result<(), String> {
        self.builtin_only("change how updates install")?;
        let mode = crate::updater::parse_install_mode(&mode)?;
        self.effects.push(Effect::Update(crate::updater::Request::InstallMode(mode)));
        Ok(())
    }
    fn remote_status(&mut self) -> h::RemoteInfo {
        use crate::remote::PairingInfo;
        self.reads("remote-status", &[Topic::Settings], Read::List);
        let info = crate::remote::info(self.app());
        if info.stale {
            self.effects.push(Effect::Remote(crate::remote::Action::Refresh));
        }
        // The code and the digits would let a plugin pair a phone of its own:
        // the app's own only. (`is_builtin`, not `builtin_only`: Settings
        // still draws them while `hal` drives the window.)
        let pairing =
            if self.is_builtin() { info.pairing } else { crate::remote::redact(info.pairing) };
        h::RemoteInfo {
            enabled: info.enabled,
            error: info.error,
            tailscale: h::RemoteTailscale {
                ready: info.tailscale.ready,
                address: info.tailscale.address,
                busy: info.tailscale.busy,
                note: info.tailscale.note,
            },
            lan: h::RemoteLan {
                on: info.lan.on,
                ready: info.lan.ready,
                address: info.lan.address,
                error: info.lan.error,
            },
            pairing: match pairing {
                PairingInfo::None => h::RemotePairingState::None,
                PairingInfo::Offered(offer) => h::RemotePairingState::Offered(h::RemotePairing {
                    link: offer.link,
                    qr: offer.qr,
                    expires_at: offer.expires_at,
                }),
                PairingInfo::Asking { id, name, code, .. } => {
                    h::RemotePairingState::Asking(Some(h::RemotePairRequest { id, name, code }))
                }
                PairingInfo::AskingHidden => h::RemotePairingState::Asking(None),
                PairingInfo::Used => h::RemotePairingState::Used,
            },
            devices: info
                .devices
                .into_iter()
                .map(|d| h::RemoteDevice {
                    id: d.id,
                    name: d.name,
                    paired_at: d.paired_at,
                    last_seen: d.last_seen,
                    connected: d.connected,
                })
                .collect(),
        }
    }
    fn remote(&mut self, action: h::RemoteAction) -> Result<(), String> {
        use crate::remote::{self as remote, Action};
        use h::RemoteAction as A;
        // Each of these lets phones in, or changes which can: the user's
        // call, in Settings, never `hal` input's.
        self.builtin_only(match &action {
            A::Enable(_) => "turn remote access on or off",
            A::EnableLan(_) => "let phones on the local network connect",
            A::Pair => "pair phones",
            A::CancelPairing => "take back pairing codes",
            A::AnswerPairing(_) => "allow phones to pair",
            A::CopyPairingLink => "copy pairing links",
            A::Revoke(_) => "forget paired phones",
            A::SetupServe => "set up tailscale serve",
        })?;
        let effect = match action {
            A::Enable(on) => Action::Enable(on),
            A::EnableLan(on) => Action::EnableLan(on),
            A::Pair => {
                remote::pair(self.app())?;
                Action::CodeChanged { offered: true }
            }
            A::CancelPairing => {
                remote::cancel_pairing();
                Action::CodeChanged { offered: false }
            }
            A::AnswerPairing(h::RemotePairingAnswer { request, allow }) => {
                remote::can_answer_pairing(self.app(), &request)?;
                Action::AnswerPairing { request, allow }
            }
            A::CopyPairingLink => Action::CopyLink,
            // Refused at once; its connections go with the effect.
            A::Revoke(device) => {
                remote::revoke_device(&device)?;
                Action::Revoke(device)
            }
            A::SetupServe => Action::SetupServe,
        };
        self.effects.push(Effect::Remote(effect));
        Ok(())
    }
    fn remote_access(&mut self) -> h::RemoteAccessInfo {
        self.reads("remote-access", &[Topic::Settings], Read::List);
        let access = crate::remote::access(self.app());
        h::RemoteAccessInfo {
            devices: access
                .devices
                .into_iter()
                .map(|d| h::RemoteDeviceAccess { device: d.id, computer: d.computer })
                .collect(),
            asking_computer: access.asking_computer,
        }
    }
    fn remote_servers(&mut self) -> Vec<h::RemoteServer> {
        self.reads("remote-servers", &[Topic::Threads], Read::List);
        routing::servers(self.app())
    }

    fn remote_threads(&mut self, server: String) -> Option<h::RemoteShare> {
        self.reads("remote-threads", &[Topic::Threads], Read::EveryThread);
        routing::share(&server, self.app())
    }

    fn remote_thread_info(&mut self, id: String) -> Option<h::RemoteThread> {
        self.reads("remote-thread-info", &[Topic::Threads], Read::Thread(&id));
        routing::thread(&id, self.app())
    }

    fn thread_presence(&mut self, id: String) -> h::Existence {
        // A remote thread's presence changes with its server's list.
        self.reads("thread-presence", &[Topic::Threads], Read::List);
        routing::existence(&id, self.app())
    }

    fn thread_support(&mut self, thread: String, operation: String) -> h::OperationSupport {
        // "orchestrate" also goes by that computer's catalog (its plugin on).
        let topics: &[Topic] = if operation == "orchestrate" {
            &[Topic::Threads, Topic::Catalog]
        } else {
            &[Topic::Threads]
        };
        self.reads("thread-support", topics, Read::List);
        routing::support(&thread, &operation, self.app())
    }

    fn remote_transcript(&mut self, thread: String) -> Option<h::RemoteTranscriptState> {
        self.reads("remote-transcript", &[Topic::ThreadItems], Read::Thread(&thread));
        routing::transcript_state(ids::remote(&thread)?, self.app())
    }

    fn load_earlier(&mut self, thread: String) {
        if ids::is_remote(&thread) {
            self.effects.push(Effect::LoadEarlier(thread));
        }
    }

    fn remote_sends(&mut self, thread: String) -> Vec<h::RemoteSend> {
        self.reads("remote-sends", &[Topic::Threads], Read::Thread(&thread));
        crate::computers::actions::sends_of(&thread, self.app())
    }

    fn remote_send_act(&mut self, id: String, action: h::RemoteSendAction) -> Result<(), String> {
        self.drive_threads("send messages to threads")?;
        crate::computers::actions::check_send(&id, action, self.app())?;
        self.effects.push(Effect::RemoteSend(id, action));
        Ok(())
    }

    fn remote_draft(&mut self, id: String) -> Option<h::RemoteNewThread> {
        self.reads("remote-draft", &[Topic::Threads], Read::Thread(&id));
        crate::computers::actions::draft(&id, self.app())
    }

    fn remote_models(&mut self, thread: String) -> Option<Vec<h::RemoteModel>> {
        self.reads("remote-models", &[Topic::Models], Read::List);
        crate::computers::actions::models(&thread, self.app())
    }

    fn remote_accounts(&mut self, thread: String) -> Vec<h::RemoteAccount> {
        self.reads("remote-accounts", &[Topic::Models], Read::List);
        crate::computers::actions::accounts(&thread, self.app())
    }

    fn remote_item_detail(&mut self, thread: String, item: u64) -> Option<h::RemoteDetail> {
        self.reads("remote-item-detail", &[Topic::ThreadItems], Read::Thread(&thread));
        routing::item_detail(ids::remote(&thread)?, item, self.app())
    }

    fn remote_pinned(&mut self, project: String) -> Vec<String> {
        self.reads("remote-pinned", &[Topic::Threads], Read::List);
        crate::computers::actions::pinned(&project, self.app())
    }

    fn remote_computers(&mut self) -> Vec<h::RemoteComputer> {
        use crate::computers::State;
        use h::RemoteComputerState as S;
        self.reads("remote-computers", &[Topic::Settings], Read::List);
        // The digits would let a plugin pair this app with a computer of
        // its choosing: the app's own only, as for `remote-status`.
        let builtin = self.is_builtin();
        crate::computers::list(self.app())
            .into_iter()
            .map(|c| {
                let (state, digits, confirmed, note, retrying, unknown) = match c.state {
                    State::Loading | State::Connecting => {
                        (S::Connecting, None, false, None, false, false)
                    }
                    State::Comparing { digits, confirmed } => {
                        let shown = (builtin && !confirmed && !digits.is_empty()).then_some(digits);
                        (S::Pairing, shown, confirmed, None, false, false)
                    }
                    State::Connected => (S::Connected, None, false, None, false, false),
                    State::Offline { note, retrying, unknown } => (
                        S::Offline,
                        None,
                        false,
                        Some(note).filter(|n| !n.is_empty()),
                        retrying,
                        unknown,
                    ),
                    State::Unpaired { note } => (
                        S::Unpaired,
                        None,
                        false,
                        Some(note).filter(|n| !n.is_empty()),
                        false,
                        false,
                    ),
                };
                h::RemoteComputer {
                    id: c.id,
                    name: c.name,
                    initials: c.initials,
                    state,
                    pairing: c.pairing,
                    digits,
                    confirmed,
                    // Its state's note first; else what else is wrong.
                    note: note.or(c.problem),
                    retrying,
                    unknown,
                    projects: c.projects,
                    threads: c.threads,
                    paired_at: c.paired_at,
                    last_connected: c.last_connected,
                }
            })
            .collect()
    }
    fn remote_computers_act(&mut self, action: h::RemoteComputerAction) -> Result<String, String> {
        use crate::computers::Action;
        use h::RemoteComputerAction as A;
        // Pairing trusts another computer, and the rest change which: the
        // user's call, in Settings, never `hal` input's. (The link itself
        // is never logged: these words are all a refusal says.)
        self.builtin_only(match &action {
            A::Add(_) | A::Confirm(_) => "pair with other computers",
            A::Cancel(_) => "stop pairing with other computers",
            A::Rename(_) => "rename paired computers",
            A::Forget(_) => "forget paired computers",
            A::Retry(_) => "reconnect to paired computers",
        })?;
        let action = match action {
            A::Add(link) => Action::Add(link),
            A::Confirm(h::RemoteComputerDigits { computer, digits, matches }) => {
                Action::Confirm { server: computer, digits, matches }
            }
            A::Cancel(computer) => Action::Cancel(computer),
            A::Rename(h::RemoteComputerName { computer, name, initials }) => {
                Action::Rename { server: computer, name, initials }
            }
            A::Forget(computer) => Action::Forget(computer),
            A::Retry(computer) => Action::Retry(computer),
        };
        let id = crate::computers::check(&action, self.app())?;
        self.effects.push(Effect::Computers(action));
        Ok(id)
    }
    fn set_log_to_disk(&mut self, minutes: u32) -> Result<(), String> {
        // Writing to disk is the user's call: a built-in's switch they
        // flipped, or the card `hal log --disk` puts up.
        // Decided by where this instance came from, not by its id; and not
        // for `hal` input, which would get around that card.
        self.builtin_only("turn writing the log to disk on or off")?;
        crate::log::set_disk(minutes.min(crate::log::MAX_DISK_MINUTES));
        self.effects.push(Effect::LogToDiskChanged);
        Ok(())
    }
    fn scroll_to_child(&mut self, id: String, child: u32) {
        self.effects.push(Effect::ScrollToChild(id, child, self.render_view, false));
    }

    fn scroll_child_to_bottom(&mut self, id: String, child: u32) {
        self.effects.push(Effect::ScrollToChild(id, child, self.render_view, true));
    }

    fn scroll_to_node(&mut self, id: String) {
        self.effects.push(Effect::ScrollToNode(id));
    }
    // Kept with the render rather than applied as an effect: the view puts
    // them on its list with the rows they were made for, and asks for no
    // render of its own.
    fn set_list_marks(&mut self, id: String, marks: Vec<t::ListMark>) {
        if self.render_view.is_some() {
            self.list_marks.push((id, marks));
        }
    }
    // Kept with the render, as the marks are.
    fn set_list_fill(&mut self, id: String, first: u32) {
        if self.render_view.is_some() {
            self.list_fills.insert(id, first as usize);
        }
    }
    fn file_close(&mut self, handle: u32) {
        crate::textfiles::close(self, handle)
    }

    fn read_file(&mut self, path: String) -> Result<Vec<u8>, String> {
        super::fs::read_file(self, &path)
    }
    fn watch(&mut self, path: String, on: bool) -> Result<(), String> {
        super::fs::watch(self, &path, on)
    }
    fn write_file(&mut self, path: String, data: Vec<u8>) -> Result<(), String> {
        super::fs::write_file(self, &path, &data)
    }
    fn copy_file(&mut self, src: String, dst: String) -> Result<(), String> {
        super::fs::copy_file(self, &src, &dst)
    }
    fn remove_file(&mut self, path: String) -> Result<(), String> {
        super::fs::remove_file(self, &path)
    }
    fn screenshot(&mut self, path: String, max_width: u32) -> Result<(), String> {
        super::fs::screenshot(self, &path, max_width)
    }
    fn start_thread(&mut self, cwd: String, prompt: String) -> String {
        let options = t::ThreadOptions {
            model: None,
            mode: None,
            effort: None,
            title: None,
            instructions: None,
            rules: t::PermissionRules { allow: Vec::new(), deny: Vec::new(), ask: Vec::new() },
            parent: None,
            background: false,
            account: None,
        };
        self.start_thread_with(cwd, prompt, options).unwrap_or_default()
    }
    fn start_thread_with(
        &mut self,
        cwd: String,
        prompt: String,
        options: t::ThreadOptions,
    ) -> Result<String, String> {
        self.drive_threads("start threads")?;
        ids::refuse_path(&cwd)?;
        let cwd = PathBuf::from(cwd);
        if !cwd.is_dir() {
            return Err(format!("{} isn't a folder.", cwd.display()));
        }
        // Resolved through symlinks off the main thread, when the effect
        // is applied (`Effect::StartThread`).
        self.start_thread_in(Some(cwd), prompt, options)
    }
    fn start_projectless_thread(
        &mut self,
        prompt: String,
        options: t::ThreadOptions,
    ) -> Result<String, String> {
        self.drive_threads("start threads")?;
        self.start_thread_in(None, prompt, options)
    }
}

impl HostState {
    /// `start-thread-with` in `cwd`, or (`None`) a new conversation with no
    /// project.
    fn start_thread_in(
        &mut self,
        cwd: Option<PathBuf>,
        prompt: String,
        options: t::ThreadOptions,
    ) -> Result<String, String> {
        let parent = match options.parent {
            Some(id) => {
                let cx = self.app();
                if app_state::get(cx).read(cx).thread(&id, cx).is_none() {
                    return Err(format!("There's no thread {id} to be the parent."));
                }
                thread::ThreadParent::Thread(id)
            }
            None => thread::ThreadParent::Plugin(self.plugin_id.clone()),
        };
        let effort = options.effort.map(|e| e.trim().to_owned()).filter(|e| !e.is_empty());
        let model = match options.model.filter(|m| !m.trim().is_empty()) {
            Some(model) => {
                Some(agent::plugins::check_new_model(&model, effort.as_deref(), self.app())?)
            }
            None => None,
        };
        let account = options.account.filter(|account| {
            let cx = self.app();
            // With no model, the one a new thread there gets: in memory,
            // as the remote's model list finds it.
            let model = model.clone().or_else(|| {
                let project = cwd.as_deref().map(|d| app_state::project_root_in_memory(d, cx));
                app_state::get(cx).read(cx).new_thread_defaults(project.as_deref(), cx).0
            });
            match crate::agent::accounts::check_new(account, model.as_deref(), cx) {
                Ok(()) => true,
                Err(why) => {
                    plugin_log!(self.plugin_id, "[plugins] {why} It runs on the default.");
                    false
                }
            }
        });
        let id = uuid::Uuid::new_v4().to_string();
        let sender = self.sender();
        self.effects.push(Effect::StartThread {
            id: id.clone(),
            cwd,
            prompt,
            sender,
            account,
            setup: Box::new(app_state::NewThread {
                model,
                effort,
                mode: options.mode.map(from_wit_mode),
                title: options.title,
                instructions: options.instructions,
                env: Default::default(),
                rules: from_wit_rules(options.rules),
                parent: Some(parent),
                // A plugin's thread works for no thread (a scheduled run has
                // its own instructions for being unattended).
                reports_to: None,
                background: options.background,
            }),
        });
        Ok(id)
    }

    /// A read of app state in `topics` (of what `read` says):
    /// in a debug build, while the plugin renders, say once if it didn't
    /// declare them (`subscribe`), since its views would go stale.
    fn reads(&mut self, what: &'static str, topics: &[Topic], read: Read) {
        if !cfg!(debug_assertions) {
            return;
        }
        let Some(declared) = &self.render_check else {
            return;
        };
        let Some(missing) = topics.iter().find(|&&topic| !declared.covers(topic, read)) else {
            return;
        };
        if !self.warned_reads.insert(what) {
            return;
        }
        let whose = match read {
            Read::Thread(id) => format!(" for thread {id}"),
            Read::EveryThread => " for every thread".to_owned(),
            Read::Channel(name) => format!(" for {name:?}"),
            Read::List => String::new(),
        };
        plugin_log!(
            self.plugin_id,
            "[interests] {} rendered with `{what}` ({missing:?}{whose}), which `subscribe` \
             didn't list: its views won't render again when that changes",
            self.plugin_id
        );
    }

    /// Who the messages this plugin sends are from: itself, unless it's a
    /// built-in (or the user's copy of one), like the composer, which sends
    /// what the user wrote.
    fn sender(&self) -> Option<thread::Sender> {
        (!self.is_trusted_builtin()).then(|| self.plugin_sender())
    }

    /// A built-in (or the user's copy of one), acting for the user: it sends
    /// as them and may make the calls only built-ins may. Not while `hal`
    /// input is handled, nor while it carries out what another plugin asked
    /// (a command that plugin ran, a call it made), which aren't the user's
    /// doing (see `drive`).
    fn is_trusted_builtin(&self) -> bool {
        !crate::processes::grants::builtins_withheld() && self.is_builtin()
    }

    /// A built-in (or the user's copy of one), by where this instance came
    /// from, never by its id alone.
    fn is_builtin(&self) -> bool {
        self.source.as_ref().is_some_and(|(origin, key)| {
            crate::processes::grants::trusted_builtin(&self.plugin_id, *origin, key, self.app())
        })
    }

    /// This plugin, as the sender of a message on its own behalf.
    fn plugin_sender(&self) -> thread::Sender {
        thread::Sender::Plugin { id: self.plugin_id.clone(), name: self.plugin_name.clone() }
    }

    fn active_provider(&self) -> Option<String> {
        let cx = self.app();
        app_state::get(cx).read(cx).active.as_ref()?.read(cx).effective_provider(cx)
    }

    fn project_commands(
        &mut self,
        path: PathBuf,
        provider: Option<String>,
        skills: bool,
    ) -> Vec<t::SlashCommand> {
        self.reads("project-commands", &[Topic::Models], Read::List);
        let Some(id) = provider else { return vec![] };
        if !agent::plugins::available(&id, self.app()) {
            return vec![];
        }
        let entries = project::commands(&path, &id, skills, self.app());
        if project::needs_probe(&path, &id, self.app()) {
            self.effects.push(Effect::ProbeCommands(path, id));
        }
        entries.iter().map(slash_command).collect()
    }

    /// Check the threads capability and log declined actions.
    fn drive_threads(&mut self, doing: &str) -> Result<(), String> {
        crate::processes::grants::gate(self, crate::processes::grants::THREADS, doing, true)
            .inspect_err(|err| {
                plugin_log!(self.plugin_id, "[plugin {}] {err}", self.plugin_id);
            })
    }

    /// For calls that change how the app itself is set up (its plugins, its
    /// keys, its toolchain, its log), which no capability covers: only a
    /// built-in (or the user's copy of one) may make them, for the user
    /// ([`Self::is_trusted_builtin`]). A paired device's input counts as
    /// the user's (their Settings shown on another computer, #573). The
    /// reason goes to the log too, for calls that can't return an error.
    fn builtin_only(&self, doing: &str) -> Result<(), String> {
        if self.is_trusted_builtin() {
            return Ok(());
        }
        let err = if self.is_builtin() {
            super::drive::refusal(doing)
        } else {
            format!("Only the app's built-in plugins may {doing}.")
        };
        plugin_log!(self.plugin_id, "[plugin {}] {err}", self.plugin_id);
        Err(err)
    }
}

/// Whether changing the new-thread mode from `old` to `new` lets threads do
/// more unasked: any change but one to `Ask` or `Plan`. (None, no default,
/// leaves new threads on the mode last picked, which may be full access.)
fn loosens(old: Option<PermissionMode>, new: Option<PermissionMode>) -> bool {
    old != new && !matches!(new, Some(PermissionMode::Ask | PermissionMode::Plan))
}

// ---- Conversions ---------------------------------------------------------------------

fn slash_command(c: &crate::agent::CommandInfo) -> t::SlashCommand {
    t::SlashCommand {
        name: c.name.clone(),
        description: c.description.clone(),
        argument_hint: c.argument_hint.clone(),
    }
}

pub fn status(status: &ThreadStatus) -> t::ThreadStatus {
    match status {
        ThreadStatus::Idle => t::ThreadStatus::Idle,
        ThreadStatus::Running => t::ThreadStatus::Running,
    }
}

fn to_wit_parent(parent: &thread::ThreadParent) -> t::ThreadParent {
    match parent {
        thread::ThreadParent::Thread(id) => t::ThreadParent::Thread(id.clone()),
        thread::ThreadParent::Plugin(id) => t::ThreadParent::Plugin(id.clone()),
    }
}

/// A message's sender for plugins: a thread by its title as it is now, if
/// it's still around, else as it was when it sent the message.
fn to_wit_sender(sender: &thread::Sender, cx: &App) -> t::MessageSender {
    let name = match sender {
        thread::Sender::Thread { id, title } => {
            let now =
                app_state::get(cx).read(cx).thread(id, cx).and_then(|t| t.read(cx).title.clone());
            now.map_or_else(|| title.clone().unwrap_or_default(), |t| t.to_string())
        }
        thread::Sender::Plugin { name, .. }
        | thread::Sender::Session { name }
        | thread::Sender::Mobile { name, .. } => name.clone(),
    };
    t::MessageSender { reference: sender.reference(), name }
}

fn to_wit_rules(rules: &thread::PermissionRules) -> t::PermissionRules {
    t::PermissionRules {
        allow: rules.allow.clone(),
        deny: rules.deny.clone(),
        ask: rules.ask.clone(),
    }
}

/// Blank rules are dropped: an empty string would match nothing anyway, but
/// the CLI may refuse the settings over it.
fn from_wit_rules(rules: t::PermissionRules) -> thread::PermissionRules {
    let clean = |list: Vec<String>| -> Vec<String> {
        list.into_iter().map(|r| r.trim().to_owned()).filter(|r| !r.is_empty()).collect()
    };
    thread::PermissionRules {
        allow: clean(rules.allow),
        deny: clean(rules.deny),
        ask: clean(rules.ask),
    }
}

fn to_wit_project_settings(s: crate::settings::ProjectSettings) -> t::ProjectSettings {
    t::ProjectSettings {
        name: s.name,
        initials: s.initials,
        provider: s.provider,
        model: s.model,
        effort: s.effort,
        auto_archive_hours: s.auto_archive_hours,
    }
}

pub fn to_wit_mode(mode: PermissionMode) -> t::PermissionMode {
    match mode {
        PermissionMode::Auto => t::PermissionMode::Auto,
        PermissionMode::Ask => t::PermissionMode::Ask,
        PermissionMode::AcceptEdits => t::PermissionMode::AcceptEdits,
        PermissionMode::Plan => t::PermissionMode::Plan,
        PermissionMode::FullAccess => t::PermissionMode::FullAccess,
    }
}

pub fn from_wit_mode(mode: t::PermissionMode) -> PermissionMode {
    match mode {
        t::PermissionMode::Auto => PermissionMode::Auto,
        t::PermissionMode::Ask => PermissionMode::Ask,
        t::PermissionMode::AcceptEdits => PermissionMode::AcceptEdits,
        t::PermissionMode::Plan => PermissionMode::Plan,
        t::PermissionMode::FullAccess => PermissionMode::FullAccess,
    }
}

pub fn to_wit_attachment(a: &Attachment) -> t::Attachment {
    t::Attachment {
        path: a.path.plugin_path(),
        media_type: a.media_type.clone(),
        name: a.name.clone(),
    }
}

pub fn from_wit_attachment(a: &t::Attachment) -> Attachment {
    Attachment {
        path: PathBuf::from(&a.path),
        media_type: a.media_type.clone(),
        name: a.name.clone(),
    }
}

fn thread_summary(t: &Thread) -> t::ThreadSummary {
    t::ThreadSummary {
        id: t.id.clone(),
        title: t.title.as_ref().map(|s| s.to_string()),
        cwd: t.cwd.plugin_path(),
        status: status(&t.status),
        updated_at: t.updated_at,
        needs_input: t.needs_user(),
        pending_question: t.pending_question(),
        plugin_source: t.plugin_source.clone(),
        parent: t.parent.as_ref().map(to_wit_parent),
        background: t.background(),
    }
}

fn work_location(thread: &Thread, cx: &App) -> t::WorkLocation {
    let checkout = thread.checkout.as_ref();
    t::WorkLocation {
        worktree_status: crate::worktree_status::of(thread, cx)
            .map(crate::worktree_status::WorktreeStatus::to_wit),
        dir: thread.work_dir().plugin_path(),
        checkout: checkout.map(|c| c.root.plugin_path()),
        branch: checkout.and_then(|c| c.branch.clone()),
        commit: checkout.and_then(|c| c.commit.clone()),
        worktree: checkout.is_some_and(git::Checkout::is_linked),
    }
}

fn background_tasks(thread: &Thread) -> Vec<t::BackgroundTask> {
    thread
        .tasks
        .all()
        .iter()
        .map(|task| {
            let progress = task.progress.as_ref();
            t::BackgroundTask {
                id: task.id.clone(),
                kind: task.kind.clone(),
                tool: task.call.as_ref().map(|(_, name)| name.clone()),
                item: task.call.as_ref().map(|(item, _)| *item),
                description: task.description.clone(),
                background: task.background,
                status: task.status.as_str().to_owned(),
                started_at: task.started_at,
                ended_at: task.ended_at,
                output_file: task.output_file.as_ref().map(|f| f.plugin_path()),
                summary: task.summary.clone(),
                tokens: progress.and_then(|p| p.tokens),
                tool_uses: progress.and_then(|p| p.tool_uses),
                last_tool: progress.and_then(|p| p.last_tool.clone()),
            }
        })
        .collect()
}

/// A hash of what the `threads` topic's reads say about `thread`: when it
/// changes, so may what plugins draw of it. The running turn's elapsed time
/// changes by itself, so only whether there is one counts.
pub fn thread_signature(thread: &Thread, cx: &App) -> u64 {
    use std::hash::{Hash as _, Hasher as _};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();

    // Thread summary & info fields (hashed directly from borrowed `&Thread`
    // without allocating WIT structs or `Debug`-formatting).
    thread.id.hash(&mut hasher);
    thread.title.as_deref().hash(&mut hasher);
    thread.cwd.hash(&mut hasher);
    match thread.status {
        ThreadStatus::Idle => 0u8,
        ThreadStatus::Running => 1u8,
    }
    .hash(&mut hasher);
    thread.updated_at.hash(&mut hasher);
    // Catalog and settings changes publish their own topics. This signature
    // tracks the thread's stored selection.
    thread.model.as_deref().hash(&mut hasher);
    thread.resolved_model.as_deref().hash(&mut hasher);
    thread.effort.as_deref().hash(&mut hasher);
    thread.account.as_deref().hash(&mut hasher);
    thread.env.hash(&mut hasher);
    match thread.mode {
        PermissionMode::Auto => 0u8,
        PermissionMode::Ask => 1u8,
        PermissionMode::AcceptEdits => 2u8,
        PermissionMode::Plan => 3u8,
        PermissionMode::FullAccess => 4u8,
    }
    .hash(&mut hasher);
    thread.total_cost.to_bits().hash(&mut hasher);
    (thread.turn_started.is_some() && thread.is_running()).hash(&mut hasher);

    match &thread.context {
        None => 0u8.hash(&mut hasher),
        Some(c) => {
            1u8.hash(&mut hasher);
            c.categories.len().hash(&mut hasher);
            for s in &c.categories {
                s.id.hash(&mut hasher);
                s.name.hash(&mut hasher);
                s.tokens.hash(&mut hasher);
                match s.kind {
                    ContextKind::Used => 0u8,
                    ContextKind::Buffer => 1u8,
                    ContextKind::Free => 2u8,
                }
                .hash(&mut hasher);
            }
            c.total_tokens.hash(&mut hasher);
            c.max_tokens.hash(&mut hasher);
            c.auto_compact_at.hash(&mut hasher);
            c.message_parts.hash(&mut hasher);
        }
    }

    thread.needs_user().hash(&mut hasher);
    thread.pending_question().hash(&mut hasher);
    thread.asked().hash(&mut hasher);
    thread.plugin_source.as_deref().hash(&mut hasher);
    thread.session_id.as_deref().hash(&mut hasher);

    thread.outbox.len().hash(&mut hasher);
    for o in &thread.outbox {
        o.id.hash(&mut hasher);
        o.text.hash(&mut hasher);
        o.attachments.len().hash(&mut hasher);
        match o.state {
            crate::thread::OutgoingState::Steering => 0u8,
            crate::thread::OutgoingState::Queued => 1u8,
        }
        .hash(&mut hasher);
    }

    match thread.cache {
        None => 0u8.hash(&mut hasher),
        Some(c) => {
            1u8.hash(&mut hasher);
            c.expires_at().hash(&mut hasher);
            c.ttl_secs.hash(&mut hasher);
        }
    }

    match &thread.parent {
        None => 0u8.hash(&mut hasher),
        Some(thread::ThreadParent::Thread(id)) => {
            1u8.hash(&mut hasher);
            id.hash(&mut hasher);
        }
        Some(thread::ThreadParent::Plugin(id)) => {
            2u8.hash(&mut hasher);
            id.hash(&mut hasher);
        }
    }

    thread.instructions.as_deref().hash(&mut hasher);
    thread.rules.allow.hash(&mut hasher);
    thread.rules.deny.hash(&mut hasher);
    thread.rules.ask.hash(&mut hasher);
    thread.background().hash(&mut hasher);
    thread.unread_from().hash(&mut hasher);

    // Work location fields.
    crate::worktree_status::of(thread, cx).hash(&mut hasher);
    thread.work_dir().hash(&mut hasher);
    match &thread.checkout {
        None => 0u8.hash(&mut hasher),
        Some(c) => {
            1u8.hash(&mut hasher);
            c.root.hash(&mut hasher);
            c.branch.as_deref().hash(&mut hasher);
            c.commit.as_deref().hash(&mut hasher);
            c.is_linked().hash(&mut hasher);
        }
    }

    // Background tasks and reports.
    let tasks = thread.tasks.all();
    tasks.len().hash(&mut hasher);
    for task in tasks {
        task.id.hash(&mut hasher);
        task.kind.hash(&mut hasher);
        match &task.call {
            None => 0u8.hash(&mut hasher),
            Some((item, name)) => {
                1u8.hash(&mut hasher);
                item.hash(&mut hasher);
                name.hash(&mut hasher);
            }
        }
        task.description.hash(&mut hasher);
        task.background.hash(&mut hasher);
        task.status.as_str().hash(&mut hasher);
        task.started_at.hash(&mut hasher);
        task.ended_at.hash(&mut hasher);
        task.output_file.hash(&mut hasher);
        task.summary.as_deref().hash(&mut hasher);
        match &task.progress {
            None => 0u8.hash(&mut hasher),
            Some(p) => {
                1u8.hash(&mut hasher);
                p.tokens.hash(&mut hasher);
                p.tool_uses.hash(&mut hasher);
                p.last_tool.as_deref().hash(&mut hasher);
            }
        }
        task.report.as_deref().hash(&mut hasher);
    }

    thread.finished_unseen().hash(&mut hasher);
    hasher.finish()
}

fn thread_info(t: &Thread, model: Option<String>) -> t::ThreadInfo {
    t::ThreadInfo {
        id: t.id.clone(),
        title: t.title.as_ref().map(|s| s.to_string()),
        cwd: t.cwd.plugin_path(),
        status: status(&t.status),
        model_label: thread::model_label(model.as_deref()).to_string(),
        resolved_model: t.resolved_model.clone(),
        effort: t.effort.clone(),
        effort_levels: thread::effort_levels(model.as_deref()).unwrap_or_default(),
        model,
        mode: to_wit_mode(t.mode),
        total_cost: t.total_cost,
        turn_elapsed_ms: t
            .turn_started
            .filter(|_| t.is_running())
            .map(|s| s.elapsed().as_millis() as u64),
        context: t.context.as_ref().map(|c| t::ContextUsage {
            slices: c
                .categories
                .iter()
                .map(|s| t::ContextSlice {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    tokens: s.tokens,
                    kind: match s.kind {
                        ContextKind::Used => "used",
                        ContextKind::Buffer => "buffer",
                        ContextKind::Free => "free",
                    }
                    .into(),
                })
                .collect(),
            total_tokens: c.total_tokens,
            max_tokens: c.max_tokens,
            auto_compact_at: c.auto_compact_at,
            message_parts: c.message_parts.clone(),
        }),
        needs_input: t.needs_user(),
        pending_question: t.pending_question(),
        plugin_source: t.plugin_source.clone(),
        session_id: t.session_id.clone(),
        outbox: t
            .outbox
            .iter()
            .map(|o| t::Outgoing {
                id: o.id,
                text: o.text.clone(),
                attachments: o.attachments.len() as u32,
                state: match o.state {
                    crate::thread::OutgoingState::Steering => t::OutgoingState::Steering,
                    crate::thread::OutgoingState::Queued => t::OutgoingState::Queued,
                },
            })
            .collect(),
        cache_expires_at: t.cache.map(|c| c.expires_at()),
        cache_ttl: t.cache.map(|c| c.ttl_secs),
        parent: t.parent.as_ref().map(to_wit_parent),
        instructions: t.instructions.clone(),
        rules: to_wit_rules(&t.rules),
        background: t.background(),
        unread_from: t.unread_from(),
    }
}

/// Seconds east of UTC for the local timezone, right now.
/// `resource-usage`: the latest OS sample, each running plugin's own
/// figures, and who owns each process.
fn resource_usage(host: &HostState) -> t::UsageSample {
    let cx = host.app();
    let plugins = plugin_usage(host);
    let sample = crate::usage::latest();

    let sessions: std::collections::HashMap<u32, (String, String)> = app_state::get(cx)
        .read(cx)
        .all_threads()
        .filter_map(|t| {
            let t = t.read(cx);
            let pid = u32::try_from(t.session_pid()?).ok()?;
            let name = agent::plugins::name(t.session_provider());
            Some((pid, (t.id.clone(), name)))
        })
        .collect();
    let owners = crate::processes::owners();
    let app = &sample.app;
    t::UsageSample {
        sampled_at: sample.at_ms,
        app: t::AppUsage {
            pid: std::process::id(),
            footprint: app.footprint,
            footprint_peak: app.footprint_peak,
            cpu_ns: app.cpu_ns,
            graphics: app.graphics,
            heap: app.heap,
            heap_in_use: app.heap_in_use,
        },
        plugins,
        processes: process_usages(&sample.processes, &sessions, owners),
    }
}

/// Tag each sampled process with its thread session (labeled by its provider's
/// name rather than a versioned or wrapper executable) or owning plugin.
fn process_usages(
    processes: &[crate::usage::ProcSample],
    sessions: &std::collections::HashMap<u32, (String, String)>,
    mut owners: std::collections::HashMap<u32, (String, String)>,
) -> Vec<t::ProcessUsage> {
    processes
        .iter()
        .map(|p| {
            let session = sessions.get(&p.pid);
            t::ProcessUsage {
                pid: p.pid,
                parent: p.ppid,
                // Session executables can be version numbers ("2.1.3") or wrapper
                // runtimes, so label each live session by its provider's name.
                name: session.map_or_else(|| p.name.clone(), |(_, name)| name.clone()),
                footprint: p.footprint,
                cpu_ns: p.cpu_ns,
                thread: session.map(|(id, _)| id.clone()),
                plugin_process: owners.remove(&p.pid),
            }
        })
        .collect()
}

/// Every running plugin's memory and time. The caller's own instance is
/// borrowed for this call, so its figures come from `host`.
fn plugin_usage(host: &HostState) -> Vec<t::PluginUsage> {
    let cx = host.app();
    let Some(registry) = cx.try_global::<PluginRegistry>() else { return Vec::new() };
    let config = cx.global::<super::config::UiConfig>();
    let mut ids: Vec<&str> = registry.entries.iter().filter_map(|e| e.id()).collect();
    ids.sort_unstable();
    ids.dedup();
    ids.into_iter()
        .filter_map(|id| {
            let entry = registry.active(id, config)?;
            let instance = entry.instance.as_ref()?;
            let usage = match instance.try_borrow() {
                Ok(instance) => instance.usage(),
                Err(_) if id == host.plugin_id => host.total_usage(),
                // In a call further up the stack: no figures to read.
                Err(_) => return None,
            };
            Some(t::PluginUsage {
                id: id.to_owned(),
                name: entry.manifest.as_ref().map_or_else(|| id.to_owned(), |m| m.name.clone()),
                memory: usage.memory,
                busy_ns: u64::try_from(usage.cpu.as_nanos()).unwrap_or(u64::MAX),
                calls: usage.calls,
            })
        })
        .collect()
}

fn local_utc_offset() -> i32 {
    crate::log::local_time(crate::store::now_unix()).map_or(0, |t| t.utc_offset)
}

/// The keys of the last `count` items of `thread` held in memory.
fn tail_keys(thread: &Thread, revs: &[u64], count: usize) -> Vec<t::ItemKey> {
    let (held, first) = thread.held_tail();
    let skip = held.len().saturating_sub(count);
    held[skip..]
        .iter()
        .enumerate()
        .map(|(ix, item)| t::ItemKey {
            id: item.id,
            rev: revs.get(first + skip + ix).copied().unwrap_or(0),
        })
        .collect()
}

/// The keys of a loaded thread's items that `keep` takes, by kind and tool name.
fn keys_where(
    id: &str,
    thread: &Thread,
    revs: &[u64],
    keep: impl Fn(t::ItemKind, Option<&str>) -> bool,
) -> Vec<t::ItemKey> {
    let items = match thread.history() {
        Ok(items) => items,
        Err(err) => {
            log!("[store] couldn't read items of {id}: {err}");
            return Vec::new();
        }
    };
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            let (kind, tool) = kind_of(&item.kind);
            keep(kind, tool)
        })
        .map(|(ix, item)| t::ItemKey { id: item.id, rev: revs.get(ix).copied().unwrap_or(0) })
        .collect()
}

/// Which case of `item` it is, and a tool call's tool name.
fn kind_of(kind: &ItemKind) -> (t::ItemKind, Option<&str>) {
    match kind {
        ItemKind::User { .. } => (t::ItemKind::User, None),
        ItemKind::Assistant { .. } => (t::ItemKind::Assistant, None),
        ItemKind::Thinking { .. } => (t::ItemKind::Thinking, None),
        ItemKind::Tool(tool) => (t::ItemKind::Tool, Some(&tool.name)),
        ItemKind::TurnEnd { .. } => (t::ItemKind::TurnEnd, None),
        ItemKind::Notice { .. } => (t::ItemKind::Notice, None),
    }
}

fn convert_item(kind: &ItemKind, cwd: &Path) -> t::Item {
    match kind {
        ItemKind::User { text, attachments, .. } => {
            t::Item::User((text.clone(), attachments.iter().map(to_wit_attachment).collect()))
        }
        ItemKind::Assistant { text, streaming } => t::Item::Assistant((text.clone(), *streaming)),
        ItemKind::Thinking { text, streaming, expanded } => {
            t::Item::Thinking((text.clone(), *streaming, *expanded))
        }
        ItemKind::Tool(tool) => {
            // While streaming, the input is still partial JSON.
            let input = if tool.input.is_null() && !tool.partial_input.is_empty() {
                serde_json::from_str(&tool.partial_input).unwrap_or(serde_json::Value::Null)
            } else {
                tool.input.clone()
            };
            t::Item::Tool(t::ToolItem {
                id: tool.id.clone(),
                name: tool.name.clone(),
                summary: tool_summary(&tool.name, &input, cwd),
                input: input.to_string(),
                output: tool
                    .output
                    .as_ref()
                    .map(|o| t::ToolOutput { content: o.content.clone(), is_error: o.is_error }),
                permission_detail: match &tool.permission {
                    Some(PermissionState::Pending(request)) => request.description.clone(),
                    _ => None,
                },
                can_always_allow: matches!(&tool.permission,
                    Some(PermissionState::Pending(request)) if !request.suggestions.is_empty()),
                permission: match &tool.permission {
                    None => t::PermissionState::None,
                    Some(PermissionState::Pending(_)) => t::PermissionState::Pending,
                    Some(PermissionState::Allowed) => t::PermissionState::Allowed,
                    Some(PermissionState::Denied) => t::PermissionState::Denied,
                },
                subagent: tool
                    .subagent
                    .iter()
                    .map(|step| match step {
                        SubStep::Text(text) => t::SubStep::Text(text.clone()),
                        SubStep::Tool { id, name, summary, status } => {
                            t::SubStep::Tool(t::SubTool {
                                id: id.clone(),
                                name: name.clone(),
                                summary: summary.clone(),
                                status: match status {
                                    SubStatus::Running => t::SubStatus::Running,
                                    SubStatus::Done => t::SubStatus::Done,
                                    SubStatus::Failed => t::SubStatus::Failed,
                                },
                            })
                        }
                    })
                    .collect(),
                answers: tool.answers.clone(),
                expanded: tool.expanded,
            })
        }
        ItemKind::TurnEnd { result, turn_cost } => t::Item::TurnEnd(t::TurnEnd {
            is_error: result.is_error,
            subtype: result.subtype.clone(),
            message: result.result.clone(),
            duration_ms: result.duration_ms,
            cost: *turn_cost,
            output_tokens: result.output_tokens,
        }),
        ItemKind::Notice { text, error, .. } => t::Item::Notice((text.clone(), *error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PermissionMode::*;

    /// A built-in's user-only calls (`builtin_only`) go through for a paired
    /// computer's view too: its input is the user's (#573).
    #[test]
    fn a_remote_view_makes_a_builtins_user_only_calls_as_the_user() {
        use super::super::config::UiConfig;
        use super::super::registry::{MountContext, Origin, PhoneOrigin, RemoteOrigin, as_remote};
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            let remote = registry::tests::entry("remote", Origin::Builtin, "hal.remote");
            cx.set_global(registry::tests::registry(vec![remote]));
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.remote".into();
            host.source = Some((Origin::Builtin, "remote".into()));
            assert!(host.builtin_only("pair phones").is_ok(), "here, it may");
            let mount = MountContext { view_id: 1, ..MountContext::default() };
            let desktop =
                RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 2 }, mount: Some(mount) };
            assert!(as_remote(Some(desktop), || host.builtin_only("pair phones")).is_ok());
            let phone = RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 3 }, mount: None };
            assert!(as_remote(Some(phone), || host.builtin_only("pair phones")).is_ok());
        });
    }

    /// A paired computer's desktop view answers "where am I" from its
    /// mount, with no window, layout or workspace on this Mac at all (a
    /// headless one): none of these globals exist here.
    #[test]
    fn where_am_i_is_the_desktop_views_mount_with_no_window() {
        use super::super::registry::{MountContext, PhoneOrigin, RemoteOrigin, as_remote};
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.files".into();
            let mount = MountContext {
                view_id: 42,
                project: Some("/srv/x".into()),
                thread: Some("t-9".into()),
                focused: true,
                ..MountContext::default()
            };
            let origin =
                RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 3 }, mount: Some(mount) };
            as_remote(Some(origin), || {
                assert_eq!(Host::active_thread(&mut host).as_deref(), Some("t-9"));
                let here = Host::current_workspace(&mut host).expect("its mount");
                assert_eq!(
                    (here.project.as_deref(), here.thread.as_deref()),
                    (Some("/srv/x"), Some("t-9"))
                );
                assert_eq!(Host::focused_view(&mut host), Some(42));
            });
            // An unfocused project view: the project, no thread, not focused.
            let mount = MountContext {
                view_id: 43,
                project: Some("/srv/x".into()),
                ..MountContext::default()
            };
            let origin =
                RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 4 }, mount: Some(mount) };
            as_remote(Some(origin), || {
                assert_eq!(Host::active_thread(&mut host), None);
                let here = Host::current_workspace(&mut host).expect("its mount");
                assert_eq!((here.project.as_deref(), here.thread), (Some("/srv/x"), None));
                assert_eq!(Host::focused_view(&mut host), None);
            });
            // Not serving one: the window's answer (none here, no window).
            assert_eq!(Host::focused_view(&mut host), None);
            assert!(Host::current_workspace(&mut host).is_none());
        });
    }

    #[test]
    fn remote_desktop_hint_keys_for_uses_client_overrides_while_keys_for_stays_local() {
        use std::collections::BTreeMap;
        use std::sync::Arc;

        use super::super::config::UiConfig;
        use super::super::registry::{MountContext, Origin, PhoneOrigin, RemoteOrigin, as_remote};

        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut config = UiConfig::default();
            config.keybindings.insert("hal.git-history/mention".into(), vec!["x".into()]);
            cx.set_global(config);
            let entry = registry::tests::entry("git-history", Origin::Builtin, "hal.git-history");
            cx.set_global(registry::tests::registry(vec![entry]));

            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.git-history".into();
            let local_mention = Host::keys_for(&mut host, "mention".into());

            let mut client = BTreeMap::new();
            client.insert("mention".into(), vec!["g".into()]);
            client.insert("copy".into(), Vec::new());
            let mount = MountContext {
                view_id: 7,
                keybindings: Arc::new(client),
                ..MountContext::default()
            };
            let origin =
                RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 2 }, mount: Some(mount) };
            as_remote(Some(origin), || {
                // Hints reflect the viewing computer's overrides (and unbinding).
                assert_eq!(Host::hint_keys_for(&mut host, "mention".into()), vec!["g"]);
                assert!(Host::hint_keys_for(&mut host, "copy".into()).is_empty());
                // `keys_for` always reflects this host's own bindings, never A's.
                assert_eq!(Host::keys_for(&mut host, "mention".into()), local_mention);
            });
        });
    }

    /// A cold thread (its history on disk) saved with notices 1 and 2, in the
    /// app's thread list.
    fn cold_thread(dir: &std::path::Path) -> (gpui::TestAppContext, gpui::Entity<Thread>) {
        use gpui::AppContext as _;
        let doc = serde_json::json!({"id":"cold","cwd":"/test","mode":"Ask","total_cost":0.0,
            "created_at":1,"updated_at":2,"items":[
                {"id":1,"kind":{"Notice":{"text":"one","error":false}}},
                {"id":2,"kind":{"Notice":{"text":"two","error":false}}}]});
        let reader = crate::store::database::reader_for_test(dir, &doc);
        let app = registry::tests::bare_app();
        let thread = app.update(|cx| {
            let thread = cx.new(|_| Thread::restore(reader, false).unwrap().unwrap());
            app_state::get(cx).update(cx, |s, cx| s.insert_for_test(thread.clone(), cx));
            thread
        });
        (app, thread)
    }

    /// `thread-lines` on a cold thread answers from its header, reading
    /// nothing; unknown and offline remote threads have none.
    #[test]
    fn a_cold_threads_line_reads_no_transcript() {
        use gpui::AppContext as _;
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let doc = serde_json::json!({"id":"cold","cwd":"/test","mode":"Ask","total_cost":0.0,
            "created_at":1,"updated_at":2,"turn_line":"Should I merge it?","items":[
                {"id":1,"kind":{"Assistant":{"text":"Should I merge it?","streaming":false}}}]});
        let reader = crate::store::database::reader_for_test(&dir, &doc);
        let app = registry::tests::bare_app();
        app.update(|cx| {
            let thread = cx.new(|_| Thread::restore(reader, false).unwrap().unwrap());
            app_state::get(cx).update(cx, |s, cx| s.insert_for_test(thread.clone(), cx));
            let mut host = plugin_host(cx, false);
            let ids = ["cold", "gone", "remote:0011:t"].map(String::from).to_vec();
            assert_eq!(
                Host::thread_lines(&mut host, ids),
                [Some("Should I merge it?".to_owned()), None, None]
            );
            assert!(!thread.read(cx).history_ready(), "nothing was read on this thread");
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `mark-seen` clears a thread's unseen mark and changes nothing else;
    /// for an offline (unknown) computer's thread it does nothing, quietly.
    #[test]
    fn mark_seen_clears_unseen_here_and_skips_an_offline_computer() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (app, thread) = cold_thread(&dir);
        app.update(|cx| {
            thread.update(cx, |t, cx| t.set_finished_unseen(true, cx));
            let active = app_state::get(cx).read(cx).active_id(cx);
            let mut host = plugin_host(cx, false);
            Host::mark_seen(&mut host, "cold".into());
            Host::mark_seen(&mut host, "remote:0011:t".into());
            for effect in std::mem::take(&mut host.effects) {
                if let Effect::MarkSeen(id) = effect {
                    app_state::get(cx).update(cx, |s, cx| s.mark_seen(&id, cx));
                }
            }
            assert!(!thread.read(cx).finished_unseen());
            assert_eq!(
                app_state::get(cx).read(cx).active_id(cx),
                active,
                "the active thread stays"
            );
        });
        app.run_until_parked();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A provider that isn't a trusted built-in (a user's or a project's
    /// plugin, or one loaded from no known source) can't declare Terminal
    /// commands: its `sign_in` is dropped, and `provider-facts` has none.
    #[test]
    fn a_plugin_that_isnt_built_in_declares_no_sign_in() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut host = plugin_host(cx, true);
            let id = "test.untrusted-provider";
            host.plugin_id = id.into();
            assert!(!host.is_builtin(), "no source: not a built-in");
            let info = r#"{"name": "U", "icon": "bot", "sign_in": [["sh", "-c", "anything"]]}"#;
            Host::agent_provide(&mut host, info.into()).unwrap();
            agent::plugins::load_for_test(id);
            let facts: serde_json::Value =
                serde_json::from_str(&Host::provider_facts(&mut host, None)).unwrap();
            agent::plugins::unload_for_test(id);
            let announced = agent::plugins::announced(id).unwrap();
            agent::plugins::forget(id);
            assert!(announced.sign_in.is_empty());
            assert_eq!(facts["providers"][id], serde_json::json!({"icon": "bot"}));
        });
    }

    /// `register-icon` is taken in `init` only, checks what it's given and
    /// files the icon under the caller's own id.
    #[test]
    fn a_plugin_registers_its_icons_in_init() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="9" stroke="black"/></svg>"#;
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut host = plugin_host(cx, false);
            let outside = Host::register_icon(&mut host, "ring".into(), svg.into());
            assert_eq!(outside, Err("register-icon works only in init.".to_owned()));
            host.in_init = true;
            let full = Host::register_icon(&mut host, "ring".into(), svg.into());
            assert_eq!(full, Ok("hal.agents/ring".to_owned()));
            assert!(Host::register_icon(&mut host, "bad".into(), "<svg".into()).is_err());
            assert!(Host::register_icon(&mut host, "Bad".into(), svg.into()).is_err());
            assert_eq!(host.icons.keys().collect::<Vec<_>>(), ["ring"], "refused ones aren't kept");
            assert_eq!(&*host.icons["ring"], svg.as_bytes());
        });
    }

    fn plugin_host(cx: &mut App, provider: bool) -> HostState {
        let mut host = HostState::new(Default::default(), cx as *mut App, None);
        host.plugin_id = if provider { "hal.local" } else { "hal.agents" }.into();
        if provider {
            host.capabilities = vec![agent::plugins::CAPABILITY.into()];
        }
        host
    }

    fn loads(host: &HostState) -> usize {
        host.effects.iter().filter(|e| matches!(e, Effect::LoadHistory(id) if id == "cold")).count()
    }

    #[test]
    fn thread_signature_tracks_key_fields_and_ignores_turn_elapsed_time() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (app, thread) = cold_thread(&dir);
        app.update(|cx| {
            let sig = |cx: &App| thread_signature(thread.read(cx), cx);
            let base = sig(cx);
            assert_eq!(base, sig(cx), "deterministic for unchanged thread");

            thread.update(cx, |t, _| t.title = Some("Renamed".into()));
            let after_title = sig(cx);
            assert_ne!(base, after_title);

            thread.update(cx, |t, _| t.model = Some("claude-sonnet-4-5".into()));
            let after_model = sig(cx);
            assert_ne!(after_title, after_model);

            thread.update(cx, |t, _| t.effort = Some("high".into()));
            let after_effort = sig(cx);
            assert_ne!(after_model, after_effort);

            thread.update(cx, |t, _| t.account = Some("work".into()));
            let after_account = sig(cx);
            assert_ne!(after_effort, after_account);

            thread.update(cx, |t, _| {
                t.env.insert("FOO".into(), "bar".into());
            });
            let after_env = sig(cx);
            assert_ne!(after_account, after_env);

            thread.update(cx, |t, _| t.mode = PermissionMode::FullAccess);
            let after_mode = sig(cx);
            assert_ne!(after_env, after_mode);

            thread.update(cx, |t, _| t.total_cost = 0.25);
            let after_cost = sig(cx);
            assert_ne!(after_mode, after_cost);

            thread.update(cx, |t, _| t.rules.allow.push("Read".into()));
            let after_rules = sig(cx);
            assert_ne!(after_cost, after_rules);

            // Elapsed time within a running turn does not change the signature.
            thread.update(cx, |t, _| {
                t.status = ThreadStatus::Running;
                t.turn_started = Some(std::time::Instant::now());
            });
            let running_a = sig(cx);
            assert_ne!(after_rules, running_a);
            thread.update(cx, |t, _| {
                t.turn_started =
                    std::time::Instant::now().checked_sub(std::time::Duration::from_secs(5));
            });
            assert_eq!(running_a, sig(cx), "elapsed turn time must not churn signature");
        });
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `thread-items-of` on a cold thread: "not yet" and one background load
    /// per call, nothing read on the main thread; the count comes from its
    /// header; an agent provider gets the items at once; once loaded, all
    /// plugins do. `thread-items` keeps its meaning: the items, always.
    #[test]
    fn a_cold_threads_filtered_items_load_in_the_background() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (app, thread) = cold_thread(&dir);
        let notices = || vec![t::ItemKind::Notice];
        app.update(|cx| {
            let mut host = plugin_host(cx, false);
            assert_eq!(Host::thread_items_of(&mut host, "cold".into(), notices(), vec![]), None);
            assert_eq!(
                Host::thread_items_of(&mut host, "cold".into(), vec![], vec!["Edit".into()]),
                None
            );
            assert_eq!(loads(&host), 1);
            assert_eq!(Host::thread_item_count(&mut host, "cold".into()), 2);
            assert!(!thread.read(cx).history_ready(), "nothing was read on this thread");

            let mut provider = plugin_host(cx, true);
            let ids = Host::thread_items_of(&mut provider, "cold".into(), notices(), vec![]);
            assert_eq!(ids.unwrap().iter().map(|k| k.id).collect::<Vec<_>>(), [1, 2]);
            assert_eq!(loads(&provider), 0);
        });
        app.update(|cx| registry::load_history("cold".into(), cx));
        app.run_until_parked();
        app.update(|cx| {
            assert!(thread.read(cx).history_ready());
            let mut host = plugin_host(cx, false);
            let ids = Host::thread_items_of(&mut host, "cold".into(), notices(), vec![]);
            assert_eq!(ids.unwrap().iter().map(|k| k.id).collect::<Vec<_>>(), [1, 2]);
            let none = Host::thread_items_of(
                &mut host,
                "cold".into(),
                vec![t::ItemKind::User],
                vec!["Edit".into()],
            );
            assert_eq!(none, Some(Vec::new()));
            assert_eq!(loads(&host), 0);
        });
        let other = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (app, _) = cold_thread(&other);
        app.update(|cx| {
            let mut host = plugin_host(cx, false);
            assert_eq!(Host::thread_items(&mut host, "cold".into()).len(), 2);
            assert_eq!(loads(&host), 0);
        });
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(other).unwrap();
    }

    /// Reading one item of a cold thread loads and keeps its whole history, so
    /// `thread-items-of` answers at once after it (github-pr's Resolve relies on
    /// this).
    #[test]
    fn reading_one_item_makes_the_history_ready() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (app, thread) = cold_thread(&dir);
        app.update(|cx| {
            let mut host = plugin_host(cx, false);
            assert!(Host::thread_item(&mut host, "cold".into(), 1).is_some());
            assert!(thread.read(cx).history_ready());
            let keys =
                Host::thread_items_of(&mut host, "cold".into(), vec![t::ItemKind::Notice], vec![]);
            assert_eq!(keys.map(|k| k.len()), Some(2));
            assert_eq!(loads(&host), 0);
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A cold thread's tail: nothing is held until `load_tail` reads it; then
    /// `thread-items-tail` and reads of its items answer from memory, and
    /// the rest of the history stays on disk.
    #[test]
    fn a_cold_threads_tail_is_read_alone() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (app, thread) = cold_thread(&dir);
        let ids = |keys: Vec<t::ItemKey>| keys.iter().map(|k| k.id).collect::<Vec<_>>();
        app.update(|cx| {
            let mut host = plugin_host(cx, false);
            assert!(Host::thread_items_tail(&mut host, "cold".into(), 80).is_empty());
            assert!(thread.update(cx, |t, cx| t.load_tail(cx)).is_some());
        });
        app.run_until_parked();
        app.update(|cx| {
            assert!(thread.update(cx, |t, cx| t.load_tail(cx)).is_none(), "the tail is held");
            let mut host = plugin_host(cx, false);
            assert_eq!(ids(Host::thread_items_tail(&mut host, "cold".into(), 80)), [1, 2]);
            assert_eq!(ids(Host::thread_items_tail(&mut host, "cold".into(), 1)), [2]);
            assert!(Host::thread_item(&mut host, "cold".into(), 2).is_some());
            assert!(!thread.read(cx).history_ready(), "the rest wasn't read");
            assert_eq!(loads(&host), 0);
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The full history lands after the tail: the tail goes with the deferred
    /// state, every item is held, and there's no tail left to load.
    #[test]
    fn the_full_history_replaces_the_tail() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (app, thread) = cold_thread(&dir);
        app.update(|cx| assert!(thread.update(cx, |t, cx| t.load_tail(cx)).is_some()));
        app.run_until_parked();
        app.update(|cx| assert!(thread.update(cx, |t, cx| t.load_history(cx)).is_some()));
        app.run_until_parked();
        app.update(|cx| {
            assert!(thread.read(cx).history_ready());
            assert_eq!(thread.read(cx).held_tail().0.len(), 2);
            assert!(thread.update(cx, |t, cx| t.load_tail(cx)).is_none());
            let mut host = plugin_host(cx, false);
            assert_eq!(Host::thread_items_tail(&mut host, "cold".into(), 80).len(), 2);
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A tail that can't be read holds nothing and can be asked for again.
    #[test]
    fn a_failed_tail_read_is_tried_again() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (app, thread) = cold_thread(&dir);
        crate::store::database::corrupt_item_for_test(&dir, "cold", 2);
        app.update(|cx| assert!(thread.update(cx, |t, cx| t.load_tail(cx)).is_some()));
        app.run_until_parked();
        app.update(|cx| {
            let mut host = plugin_host(cx, false);
            assert!(Host::thread_items_tail(&mut host, "cold".into(), 80).is_empty());
            assert!(thread.update(cx, |t, cx| t.load_tail(cx)).is_some(), "asked for again");
            assert!(!thread.read(cx).history_ready());
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A load that fails (an item went missing from the database) leaves the
    /// thread on disk, and the next read asks for it again.
    #[test]
    fn a_failed_background_load_is_asked_for_again() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let (app, thread) = cold_thread(&dir);
        crate::store::database::delete_item_for_test(&dir, "cold", 2);
        app.update(|cx| registry::load_history("cold".into(), cx));
        app.run_until_parked();
        app.update(|cx| {
            assert!(!thread.read(cx).history_ready());
            let mut host = plugin_host(cx, false);
            assert_eq!(
                Host::thread_items_of(&mut host, "cold".into(), vec![t::ItemKind::Notice], vec![]),
                None
            );
            assert_eq!(loads(&host), 1);
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn moving_a_thread_to_another_account_needs_the_threads_grant() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(super::super::config::UiConfig::default());
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "user.mover".into();
            host.source = Some((super::super::registry::Origin::User, "mover".into()));
            Host::set_account(&mut host, "t1".into(), Some("work".into()));
            assert!(
                !host.effects.iter().any(|e| matches!(e, Effect::SetAccount(..))),
                "{:?}",
                host.effects
            );
        });
    }

    /// A new thread carries its account to where it's made, which sets it
    /// before the first message; one that isn't listed runs on the default.
    #[test]
    fn a_new_thread_starts_on_a_listed_account_only() {
        use super::super::config::UiConfig;
        use super::super::registry::Origin;
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            let entry = registry::tests::entry("schedules", Origin::Builtin, "hal.schedules");
            cx.set_global(registry::tests::registry(vec![entry]));
            // No default model there: an account any provider lists goes.
            let state = gpui::AppContext::new(cx, |cx| {
                app_state::AppState::new(None, crate::store::Index::default(), cx)
            });
            cx.set_global(app_state::AppStateHandle(state));
            crate::plugins::channels::publish_for_test(
                crate::agent::CLAUDE,
                crate::agent::accounts::CHANNEL,
                "list",
                r#"{"default":"main","list":[{"id":"main","name":"Main","dir":"/a"},
                    {"id":"work","name":"Work","dir":"/b"}]}"#,
                cx,
            );
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.schedules".into();
            host.source = Some((Origin::Builtin, "schedules".into()));
            for (asked, set) in [(Some("work"), Some("work")), (Some("gone"), None), (None, None)] {
                let options =
                    t::ThreadOptions { account: asked.map(Into::into), ..thread_options() };
                Host::start_projectless_thread(&mut host, "hi".into(), options).unwrap();
                let Some(Effect::StartThread { account, .. }) = host.effects.pop() else {
                    panic!("no thread started: {:?}", host.effects);
                };
                assert_eq!(account.as_deref(), set, "asked for {asked:?}");
            }
        });
    }

    fn thread_options() -> t::ThreadOptions {
        t::ThreadOptions {
            model: None,
            mode: None,
            effort: None,
            title: None,
            instructions: None,
            rules: t::PermissionRules { allow: Vec::new(), deny: Vec::new(), ask: Vec::new() },
            parent: None,
            background: false,
            account: None,
        }
    }

    #[test]
    fn publishing_from_render_is_refused() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "user.feed".into();
            host.render_view = Some(1);
            let err = Host::publish(&mut host, "a/v1".into(), "k".into(), "1".into()).unwrap_err();
            assert!(err.contains("render"), "{err}");
            assert!(host.effects.is_empty(), "nothing on its way");
            // Withdrawing from `render` is refused too.
            assert!(Host::publish(&mut host, "a/v1".into(), "k".into(), String::new()).is_err());
            // Outside a render, it goes.
            host.render_view = None;
            assert!(Host::publish(&mut host, "a/v1".into(), "k".into(), "1".into()).is_ok());
            assert!(matches!(host.effects.as_slice(), [Effect::Publish { round: 1, .. }]));
        });
    }

    #[test]
    fn list_marks_are_kept_only_from_render() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            let mark = || t::ListMark {
                row: 3,
                emphasis: t::ListMarkEmphasis::Accent,
                title: "You".into(),
                detail: String::new(),
                at: None,
            };
            // Outside a render there are no rows to match: ignored.
            Host::set_list_marks(&mut host, "rows".into(), vec![mark()]);
            assert!(host.list_marks.is_empty());
            host.render_view = Some(1);
            Host::set_list_marks(&mut host, "rows".into(), vec![mark()]);
            assert_eq!(host.list_marks.len(), 1);
            assert!(host.effects.is_empty(), "no render of its own");
        });
    }

    #[test]
    fn a_list_fill_is_kept_only_from_render() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            Host::set_list_fill(&mut host, "rows".into(), 3);
            assert!(host.list_fills.is_empty());
            host.render_view = Some(1);
            Host::set_list_fill(&mut host, "rows".into(), 3);
            assert_eq!(host.list_fills.get("rows"), Some(&3));
            assert!(host.effects.is_empty(), "no render of its own");
        });
    }

    /// Another plugin's `run-command hal.remote/toggle` reaches Settings →
    /// Mobile's handler, which asks the host to turn remote access on: a
    /// built-in's call, but not the user's doing.
    #[test]
    fn a_builtin_doing_another_plugins_bidding_cant_change_remote_access() {
        use super::super::{config::UiConfig, drive, registry::Origin};
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            let remote = registry::tests::entry("remote", Origin::Builtin, "hal.remote");
            cx.set_global(registry::tests::registry(vec![remote]));
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.remote".into();
            host.source = Some((Origin::Builtin, "remote".into()));
            let actions = || {
                [
                    h::RemoteAction::Enable(true),
                    h::RemoteAction::EnableLan(true),
                    h::RemoteAction::Pair,
                    h::RemoteAction::Revoke("d1".into()),
                    h::RemoteAction::AnswerPairing(h::RemotePairingAnswer {
                        request: "r1".into(),
                        allow: true,
                    }),
                ]
            };
            // On the user's own input: allowed (the effect waits).
            assert!(Host::remote(&mut host, h::RemoteAction::Enable(true)).is_ok());
            assert_eq!(host.effects.len(), 1);
            host.effects.clear();
            // For another plugin: refused, saying whose request it was, and
            // nothing left to apply.
            for action in actions() {
                let refused =
                    drive::as_plugin(Some("user.evil".into()), || Host::remote(&mut host, action));
                assert!(refused.unwrap_err().contains("user.evil"));
            }
            assert!(host.effects.is_empty());
            // Nor does it send as the user then.
            drive::as_plugin(Some("user.evil".into()), || assert!(host.sender().is_some()));
            // Only while that request is carried out.
            assert!(host.is_trusted_builtin());
            assert!(host.sender().is_none());
        });
    }

    #[test]
    fn asking_more_never_loosens() {
        for old in [None, Some(Auto), Some(AcceptEdits), Some(FullAccess)] {
            assert!(!loosens(old, Some(Ask)));
            assert!(!loosens(old, Some(Plan)));
        }
    }

    #[test]
    fn keeping_the_mode_never_loosens() {
        for mode in [None, Some(Auto), Some(Ask), Some(AcceptEdits), Some(Plan), Some(FullAccess)] {
            assert!(!loosens(mode, mode));
        }
    }

    #[test]
    fn any_other_change_loosens() {
        assert!(loosens(None, Some(FullAccess)));
        assert!(loosens(Some(Ask), Some(AcceptEdits)));
        assert!(loosens(Some(Ask), Some(Auto)));
        // No default: new threads take the mode last picked, maybe full access.
        assert!(loosens(Some(Plan), None));
    }

    #[test]
    fn session_processes_use_their_provider_name() {
        let sampled = vec![
            crate::usage::ProcSample {
                pid: 10,
                ppid: 1,
                name: "2.1.3".into(),
                footprint: 100,
                cpu_ns: 1,
            },
            crate::usage::ProcSample {
                pid: 20,
                ppid: 1,
                name: "node".into(),
                footprint: 200,
                cpu_ns: 2,
            },
            crate::usage::ProcSample {
                pid: 30,
                ppid: 1,
                name: "agy".into(),
                footprint: 300,
                cpu_ns: 3,
            },
            crate::usage::ProcSample {
                pid: 31,
                ppid: 30,
                name: "hal".into(),
                footprint: 10,
                cpu_ns: 0,
            },
        ];
        let sessions = std::collections::HashMap::from([
            (10, ("t-claude".into(), "Claude Code".into())),
            (20, ("t-codex".into(), "Codex".into())),
            (30, ("t-agy".into(), "Antigravity".into())),
        ]);
        let owners =
            std::collections::HashMap::from([(31, ("hal.antigravity".into(), "mcp-1".into()))]);
        let got = process_usages(&sampled, &sessions, owners);
        assert_eq!(got[0].name, "Claude Code");
        assert_eq!(got[0].thread.as_deref(), Some("t-claude"));
        assert_eq!(got[1].name, "Codex");
        assert_eq!(got[1].thread.as_deref(), Some("t-codex"));
        assert_eq!(got[2].name, "Antigravity");
        assert_eq!(got[2].thread.as_deref(), Some("t-agy"));
        assert_eq!(got[3].name, "hal");
        assert_eq!(got[3].thread, None);
        assert_eq!(got[3].plugin_process, Some(("hal.antigravity".into(), "mcp-1".into())));
    }

    #[test]
    fn kv_set_only_marks_dirty_on_actual_change() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "test.host-api.kv-dirty".into();
            host.kv_adopted = true;

            // Deleting an absent key is a no-op.
            host.kv_set("missing".into(), None);
            assert!(!host.kv_dirty);
            host.save_kv(false);
            assert!(super::super::kv_writer::queued(&host.plugin_id).is_none());

            // Inserting a new key marks dirty and persists.
            host.kv_set("k".into(), Some("v1".into()));
            assert!(host.kv_dirty);
            assert_eq!(host.kv_get("k".into()).as_deref(), Some("v1"));
            let before_save = host.kv.clone();
            host.save_kv(false);
            assert!(!host.kv_dirty);
            assert!(host.kv.ptr_eq(&before_save));

            // Re-setting the same value is a no-op: no dirty flag, no clone.
            for _ in 0..1000 {
                host.kv_set("k".into(), Some("v1".into()));
            }
            assert!(!host.kv_dirty);
            assert!(host.kv.ptr_eq(&before_save));

            // Updating to a new value marks dirty.
            host.kv_set("k".into(), Some("v2".into()));
            assert!(host.kv_dirty);
            assert_eq!(host.kv_get("k".into()).as_deref(), Some("v2"));
            host.kv_dirty = false;

            // Removing an existing key marks dirty; removing again is a no-op.
            host.kv_set("k".into(), None);
            assert!(host.kv_dirty);
            assert!(host.kv_dirty_parts.main);
            assert!(!host.kv_dirty_parts.cache);
            assert_eq!(host.kv_get("k".into()), None);
            host.kv_dirty = false;
            host.kv_dirty_parts = super::super::config::KvDirty::NONE;
            host.kv_set("k".into(), None);
            assert!(!host.kv_dirty);

            // Cache keys only mark `cache` dirty and never clone the main Arc;
            // main keys only mark `main` dirty and never clone the cache Arc.
            host.kv_set("cache:missing".into(), None);
            assert!(!host.kv_dirty);
            assert!(!host.kv_dirty_parts.cache);

            let snap_before_cache = host.kv.clone();
            host.kv_set("cache:pr:example-org/example-app#1".into(), Some("v1".into()));
            assert!(host.kv_dirty);
            assert!(!host.kv_dirty_parts.main);
            assert!(host.kv_dirty_parts.cache);
            assert!(host.kv.main_ptr_eq(&snap_before_cache), "cache write must not clone main");
            assert!(!host.kv.cache_ptr_eq(&snap_before_cache));
            assert_eq!(
                host.kv_get("cache:pr:example-org/example-app#1".into()).as_deref(),
                Some("v1")
            );
            host.save_kv(false);
            assert!(!host.kv_dirty);
            assert!(!host.kv_dirty_parts.cache);

            // Re-setting the same cache value is a no-op.
            let snap_after_cache = host.kv.clone();
            host.kv_set("cache:pr:example-org/example-app#1".into(), Some("v1".into()));
            assert!(!host.kv_dirty);
            assert!(!host.kv_dirty_parts.cache);
            assert!(host.kv.ptr_eq(&snap_after_cache));

            // Main write does not clone cache Arc.
            host.kv_set("issue-ops".into(), Some("op1".into()));
            assert!(host.kv_dirty);
            assert!(host.kv_dirty_parts.main);
            assert!(!host.kv_dirty_parts.cache);
            assert!(host.kv.cache_ptr_eq(&snap_after_cache), "main write must not clone cache");
            assert!(!host.kv.main_ptr_eq(&snap_after_cache));

            // Removing a cache key marks only `cache` dirty; removing again is a no-op.
            host.save_kv(false);
            host.kv_set("cache:pr:example-org/example-app#1".into(), None);
            assert!(host.kv_dirty);
            assert!(!host.kv_dirty_parts.main);
            assert!(host.kv_dirty_parts.cache);
            host.save_kv(false);
            host.kv_set("cache:pr:example-org/example-app#1".into(), None);
            assert!(!host.kv_dirty);
            assert!(!host.kv_dirty_parts.cache);
        });
    }
}
