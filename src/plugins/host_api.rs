//! The `host` interface plugins import: reads answer from live app state,
//! actions are queued as [`Effect`]s and applied after the call returns.

use std::path::{Path, PathBuf};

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

/// The plugin whose model menu asks before a thread is handed over to
/// another provider (see `HostState::picks_for_the_user`).
pub(crate) const COMPOSER: &str = "hal.composer";

/// The composer's method that asks the user whether to hand a thread over
/// to a model (`ask-handover <thread> <model>`). Only the host calls it
/// (`registry::HOST_ONLY_METHODS`), when a thread answers a pick with
/// [`thread::ModelChange::Asks`].
pub(crate) const ASK_HANDOVER: &str = "ask-handover";

/// What the composer's `set-model` carries to answer the question
/// ("Hand over"): this, then the model it asked about. An ordinary pick
/// never has it, so only the question's answer can hand a thread over.
/// (No WIT change: the composer and the host agree on the string.)
pub(crate) const HANDOVER_ANSWER: &str = "\nhandover-answer\n";

/// What the composer's `set-model` carries, alone, when the user dismisses
/// the question: it ends there, and the model stays.
pub(crate) const HANDOVER_WITHDRAW: &str = "\nhandover-withdraw\n";

/// Have the composer ask the user whether to hand `thread` over to
/// `model` (#440). Whether it could: if not, the caller ends the question,
/// so nothing can answer one the user never saw.
pub(crate) fn ask_handover(thread: &str, model: &str, account: Option<&str>, cx: &mut App) -> bool {
    // The account goes third, and only when there is one: a composer that
    // predates accounts reads two arguments.
    let mut args = vec![thread.to_owned(), model.to_owned()];
    args.extend(account.map(str::to_owned));
    match registry::call_as_host(COMPOSER, ASK_HANDOVER, &args, cx) {
        Ok(_) => true,
        Err(err) => {
            log!("[plugins] couldn't ask about handing {thread} over: {err}");
            false
        }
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
                    path: p.path.display().to_string(),
                    name: p.name.to_string(),
                    threads,
                    pinned,
                    icon: p.icon().map(|icon| icon.display().to_string()),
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
        let Some(entity) = app_state::get(cx).read(cx).thread(&thread, cx) else {
            return Vec::new();
        };
        let thread = entity.read(cx);
        match thread.item(item).map(|item| &item.kind) {
            Some(ItemKind::User { meta, .. }) => {
                meta.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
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
        let mut out = Vec::new();
        for turn in &thread.turns {
            for (model, snap) in &turn.model_prices {
                let rate: crate::turn_usage::ModelRate = (*snap).into();
                if rate.is_valid() {
                    out.push(t::ThreadModelPrice {
                        turn_id: Some(turn.id.clone()),
                        model: model.clone(),
                        effective_from: None,
                        rate: to_wit_rate(rate),
                    });
                }
            }
        }
        let models = thread.tokens.requests.iter().map(|r| r.model.as_str()).chain(
            thread.tokens.turns.iter().flat_map(|t| t.models.iter().map(|m| m.model.as_str())),
        );
        let provider = thread.provider.as_deref().unwrap_or("hal.claude");
        for entry in crate::pricing::catalog_entries_for(provider, models) {
            out.push(t::ThreadModelPrice {
                turn_id: entry.turn_id,
                model: entry.model,
                effective_from: entry.effective_from,
                rate: to_wit_rate(entry.rate),
            });
        }
        out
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
        let Some(entity) = app_state::get(cx).read(cx).thread(&thread, cx) else { return false };
        let thread = entity.read(cx);
        thread.item(item).is_some_and(|item| item.fork_from.is_some())
    }

    fn item_time(&mut self, thread: String, item: u64) -> Option<u64> {
        self.reads("item-time", &[Topic::ThreadItems], Read::Thread(&thread));
        let cx = self.app();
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

    fn provider_fast_model(&mut self, provider: String) -> Option<String> {
        self.reads("provider-fast-model", &[Topic::Models], Read::List);
        agent::plugins::fast_model(&provider, self.app())
    }

    fn set_claude_enabled(&mut self, on: bool) -> Result<(), String> {
        // Compatibility with plugins built against the original switch.
        if !on
            && !agent::plugins::providers(self.app())
                .iter()
                .any(|(id, info)| id != agent::CLAUDE && !info.off)
        {
            return Err("Turn on another provider first: one has to stay on.".to_owned());
        }
        self.effects.push(Effect::CallPlugin(
            agent::CLAUDE.to_owned(),
            "provider.set-enabled".to_owned(),
            vec![if on { "on" } else { "off" }.to_owned()],
        ));
        Ok(())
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
        let provided = agent::plugins::provide(&self.plugin_id, Some(self.serial), &info)?;
        if let Some(readiness_changed) = provided.changed {
            self.effects.push(Effect::ProvidersChanged { readiness_changed });
        }
        if let Some(ack) = provided.ack {
            self.effects.push(Effect::AccountsAck(ack));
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
        std::env::var("HOME").unwrap_or_default()
    }

    fn cli_version(&mut self) -> Option<String> {
        self.reads("cli-version", &[Topic::Models], Read::List);
        let cx = self.app();
        agent::plugins::providers(cx)
            .into_iter()
            .find(|(id, _)| id == agent::CLAUDE)
            .map(|(_, info)| info.note)
            .filter(|s| !s.is_empty())
    }

    fn slash_commands(&mut self, cwd: String) -> Vec<t::SlashCommand> {
        if ids::is_remote(&cwd) {
            return Vec::new();
        }
        let (provider, account) = self.active_binding();
        self.project_commands(PathBuf::from(cwd), provider, account, false)
    }

    fn skills(&mut self, cwd: String) -> Vec<t::SlashCommand> {
        if ids::is_remote(&cwd) {
            return Vec::new();
        }
        let (provider, account) = self.active_binding();
        self.project_commands(PathBuf::from(cwd), provider, account, true)
    }

    fn thread_commands(&mut self, thread: String, skills: bool) -> Vec<t::SlashCommand> {
        let cx = self.app();
        let Some(t) = app_state::get(cx).read(cx).thread(&thread, cx) else { return vec![] };
        let t = t.read(cx);
        let own = t.session_skills().map(<[String]>::to_vec);
        let (cwd, provider) = (t.cwd.clone(), t.effective_provider(cx));
        let account = t.account().map(str::to_owned);
        match own {
            // The thread's own process's skills, not whatever another one in
            // the same folder last reported: as its skills, and in place of
            // the folder's among its commands.
            Some(names) => {
                // Still counts as a read, and asks for a probe when one is due.
                self.project_commands(cwd.clone(), provider.clone(), account.clone(), false);
                let Some(id) = provider else { return vec![] };
                let account = project::account_key(&id, account.as_deref());
                let commands = if skills {
                    project::skill_commands(&cwd, &id, account.as_deref(), &names, self.app())
                } else {
                    project::own_commands(&cwd, &id, account.as_deref(), &names, self.app())
                };
                commands.iter().map(slash_command).collect()
            }
            None => self.project_commands(cwd, provider, account, skills),
        }
    }

    fn agent_project_commands(
        &mut self,
        cwd: String,
        commands: Vec<t::SlashCommand>,
        skills: Vec<String>,
    ) -> Result<(), String> {
        // A provider that keeps accounts but names none runs main.
        let account =
            agent::accounts::keeps_accounts(&self.plugin_id).then(|| agent::accounts::MAIN.into());
        self.project_commands_for(cwd, account, commands, skills)
    }

    fn agent_account_commands(
        &mut self,
        cwd: String,
        account: String,
        commands: Vec<t::SlashCommand>,
        skills: Vec<String>,
    ) -> Result<(), String> {
        if !agent::accounts::keeps_accounts(&self.plugin_id) {
            return Err(format!("{} doesn't keep accounts.", self.plugin_id));
        }
        if !agent::accounts::valid_id(&account) {
            return Err(format!("“{account}” isn't an account."));
        }
        self.project_commands_for(cwd, Some(account), commands, skills)
    }

    fn search_files(&mut self, cwd: String, query: String, limit: u32) -> Vec<String> {
        self.reads("search-files", &[Topic::Files], Read::List);
        // Another computer's folder: nothing here to index.
        if ids::is_remote(&cwd) {
            return Vec::new();
        }
        let path = PathBuf::from(&cwd);
        self.effects.push(Effect::EnsureProject(path.clone()));
        let cx = self.app();
        let Some(info) = project::info(&path, cx) else {
            return Vec::new();
        };
        let mut scored: Vec<(i32, &String)> = info
            .files
            .iter()
            .filter_map(|f| project::fuzzy_score(&query, f).map(|s| (s, f)))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        // Never the app's own secrets (a project at the data folder, say).
        let secret = crate::remote::secrets_under(&path);
        scored
            .into_iter()
            .filter(|(_, f)| !secret(f))
            .take(limit as usize)
            .map(|(_, f)| f.clone())
            .collect()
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
        if self.authorize_new_thread_folder(cwd.as_deref()).is_err() {
            return;
        }
        self.effects.push(Effect::NewThread(cwd));
    }
    fn new_pane_thread(&mut self, cwd: Option<String>) {
        if self.authorize_new_thread_folder(cwd.as_deref()).is_err() {
            return;
        }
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
        if self.drive_threads("archive threads").is_err() {
            return;
        }
        self.effects.push(Effect::ArchiveThread(id));
    }
    fn unarchive_thread(&mut self, id: String) {
        self.effects.push(Effect::UnarchiveThread(id));
    }
    fn move_project(&mut self, path: String, to: u32) {
        self.effects.push(Effect::MoveProject(PathBuf::from(path), to as usize));
    }
    fn remove_project(&mut self, path: String) {
        if self.drive_threads("remove projects and archive their threads").is_err() {
            return;
        }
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
        state
            .read(cx)
            .archived
            .iter()
            .map(|a| t::ArchivedThread {
                id: a.id.clone(),
                title: a.title.clone(),
                project: a.project.display().to_string(),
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
            .collect()
    }
    fn open_folder(&mut self) {
        self.effects.push(Effect::OpenFolder);
    }
    fn move_to_new_worktree(&mut self, thread: String, text: String) -> Result<String, String> {
        // Makes a git worktree and branch, and names them with a model.
        self.drive_threads("move threads into new worktrees")?;
        let cx = self.app();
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
        Ok(folder.display().to_string())
    }
    fn new_worktree_thread(
        &mut self,
        cwd: String,
        name: String,
        prompt: String,
    ) -> Result<String, String> {
        self.drive_threads("create threads in new worktrees")?;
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
        let meta = options.meta.into_iter().filter(|(key, _)| !key.starts_with("hal.")).collect();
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
        self.effects.push(Effect::ForkThreadAt { thread, item, fork: fork.clone() });
        Ok(fork)
    }
    fn interrupt(&mut self, thread: String) {
        if self.drive_threads("interrupt threads").is_err() {
            return;
        }
        self.effects.push(Effect::Interrupt(thread));
    }
    fn stop_task(&mut self, thread: String, task: String) {
        if self.drive_threads("stop tasks in threads").is_err() {
            return;
        }
        self.effects.push(Effect::StopTask(thread, task));
    }
    fn set_model(&mut self, thread: String, model: Option<String>) {
        self.set_model_account(thread, model, None);
    }
    /// `set-model` with the account (§3): one authorizer behind both. A
    /// change of account is a handover like a change of provider, so the
    /// user's pick or answer is what confirms it.
    fn set_model_account(
        &mut self,
        thread: String,
        model: Option<String>,
        account: Option<String>,
    ) {
        let account = account.map(|a| a.trim().to_owned()).filter(|a| !a.is_empty());
        let users = self.picks_for_the_user();
        let (model, handover) = match model {
            Some(ref m) if m == HANDOVER_WITHDRAW => (None, thread::Handover::Withdraw),
            // An answer naming no model (or something that isn't one)
            // answers nothing: it only ends the question.
            Some(ref m)
                if m.strip_prefix(HANDOVER_ANSWER)
                    .is_some_and(|model| model.is_empty() || model.contains('\n')) =>
            {
                (None, thread::Handover::Withdraw)
            }
            Some(ref m) if let Some(model) = m.strip_prefix(HANDOVER_ANSWER) => {
                let handover =
                    if users { thread::Handover::Answer } else { thread::Handover::Unconfirmed };
                (Some(model.to_owned()), handover)
            }
            model => {
                let handover =
                    if users { thread::Handover::UserPick } else { thread::Handover::Unconfirmed };
                (model, handover)
            }
        };
        self.effects.push(Effect::SetModel(thread, model, account, handover));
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
        // The layout's close marker never becomes an effect or channel
        // state: kept for the authorized invocation, dropped otherwise.
        if channel == super::layout_close::CHANNEL {
            if self.close_auth.is_some() {
                self.close_marker.add(&key, &value);
            } else {
                plugin_log!(
                    self.plugin_id,
                    "[layout-close] {}: a close marker outside an authorized close, dropped",
                    self.plugin_id
                );
            }
            return Ok(());
        }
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
        self.effects.push(Effect::SetTimer(self.serial, ms, token));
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
                detail: tc.cargo.display().to_string(),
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
            current: show(&config_dir::current()),
            chosen: config_dir::chosen().as_deref().map(show),
            default_dir: show(&config_dir::default_dir()),
            // No folder picker shows the home scan's folders any more (its
            // Accounts list replaced it, §4): none are scanned for, and no
            // plugin learns which folders hold logins.
            found: Vec::new(),
        }
    }
    fn legacy_claude_settings(&mut self) -> (bool, Option<String>) {
        crate::settings::get(|s| {
            (!s.claude_off, s.claude_config_dir.as_ref().map(|p| p.display().to_string()))
        })
    }
    fn set_claude_config_dir(&mut self, _: Option<String>) -> Result<(), String> {
        // Kept for linking (§4): the folder is `main`'s account now, and an
        // account's folder changes only in Settings' accounts, confirmed
        // there, so neither the Settings-only rule nor the fixed-folder one
        // can be bypassed.
        Err("Claude Code keeps accounts now: use Settings → Claude Code → Accounts.".into())
    }

    /// A change to the calling provider's own accounts, for the user's own
    /// click or key in its Settings panel (docs/design/provider-accounts.md
    /// §4, §8): `provider.accounts-change` runs as the host, which vets
    /// nothing after this, so this is where it's checked. Exactly the
    /// parsed change goes on.
    fn change_accounts(&mut self, op: Vec<String>) -> Result<(), String> {
        let provider = self.plugin_id.clone();
        if !agent::accounts::keeps_accounts(&provider) {
            return Err(format!("{provider} doesn't keep accounts."));
        }
        self.is_provider()?;
        // Giving up a recovery only lowers what the provider may do.
        if op == ["unkept"] {
            if agent::accounts::recovery_unkept(&provider) {
                // Its threads' messages waited for that save.
                self.effects.push(Effect::ProvidersChanged { readiness_changed: false });
            }
            return Ok(());
        }
        if !self.local_user_gesture() {
            plugin_log!(provider, "[accounts] {provider}'s account change refused: not the user's");
            return Err(
                "Only you can change accounts, with a click or key in Settings in this window."
                    .into(),
            );
        }
        let change = agent::accounts::settings::Change::parse(&op)?;
        // What the user confirmed, read from what the host holds: the click
        // or key, the view it was in, and that view's own fields.
        let confirmed = self.confirmed_in_settings()?;
        if confirmed != change {
            plugin_log!(
                provider,
                "[accounts] {provider}'s account change refused: not what was shown"
            );
            return Err("That isn't what Settings shows: look again, then try again.".into());
        }
        self.effects.push(Effect::ChangeAccounts(provider, change));
        Ok(())
    }

    /// What the calling provider's Settings shows to recover its held
    /// accounts (#466): only ever its own.
    fn account_recovery(&mut self) -> Option<String> {
        self.reads("account-recovery", &[Topic::Models], Read::List);
        if self.is_provider().is_err() {
            return None;
        }
        agent::accounts::settings::recovery(&self.plugin_id).map(|v| v.to_string())
    }

    fn prompt_cache_1h(&mut self) -> bool {
        self.reads("prompt-cache-1h", &[Topic::Settings], Read::List);
        let pref = if self.plugin_id == agent::CLAUDE {
            self.kv.get("cache-1h").cloned()
        } else if let Some(instance) = registry::instance(agent::CLAUDE, self.app()) {
            instance.try_borrow_mut().ok().and_then(|mut i| i.state().kv.get("cache-1h").cloned())
        } else {
            super::config::load_kv(agent::CLAUDE).remove("cache-1h")
        };
        pref.map_or_else(|| crate::settings::get(|s| s.prompt_cache_1h), |s| s == "on")
    }
    fn set_prompt_cache_1h(&mut self, on: bool) -> Result<(), String> {
        self.save_claude_preference("cache-1h", if on { "on" } else { "off" }.into())?;
        self.effects.push(Effect::Changed(Topics::of(Topic::Settings)));
        Ok(())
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
        let (choice, account) =
            crate::settings::get(|s| (s.mini_agent_model.clone(), s.mini_agent_account.clone()));
        let selected = agent::utility::select(
            choice.as_deref(),
            account.as_deref(),
            provider.as_deref(),
            None,
            self.app(),
        );
        (choice, selected.map(|m| format!("{}:{}", m.provider, m.model)))
    }

    fn set_mini_agent_model(&mut self, choice: Option<String>) -> Result<(), String> {
        self.set_mini_agent_model_account(choice, None)
    }

    fn mini_agent_model_account(&mut self, provider: Option<String>) -> Option<String> {
        self.reads("mini-agent-model-account", &[Topic::Settings], Read::List);
        let (choice, account) =
            crate::settings::get(|s| (s.mini_agent_model.clone(), s.mini_agent_account.clone()));
        mini_agent_account(choice.as_deref(), account, provider.as_deref())
    }

    fn set_mini_agent_model_account(
        &mut self,
        choice: Option<String>,
        account: Option<String>,
    ) -> Result<(), String> {
        if self.plugin_id != "hal.mini-agent" {
            return Err("The mini-agent owns this setting.".into());
        }
        let (old_choice, old_account) =
            crate::settings::get(|s| (s.mini_agent_model.clone(), s.mini_agent_account.clone()));
        let before = utility_pair(old_choice.as_deref(), old_account.as_deref());
        let provider = provider_of_saved(choice.as_deref(), None);
        let account = saved_account(provider.as_deref(), account, before.as_ref())?;
        let after = utility_pair(choice.as_deref(), account.as_deref());
        if !self.moves_mini_agent_model(old_choice.as_deref(), account.as_deref()) {
            self.saved_pair_change(before.as_ref(), after.as_ref(), "the mini-agent")?;
        }
        crate::settings::update(|s| {
            s.mini_agent_model = choice;
            s.mini_agent_account = account;
        })?;
        self.effects.push(Effect::Changed(Topics::of(Topic::Settings)));
        Ok(())
    }

    fn new_thread_defaults(&mut self) -> t::ThreadDefaults {
        self.reads("new-thread-defaults", &[Topic::Settings], Read::List);
        crate::settings::get(|s| t::ThreadDefaults {
            model: s.new_thread_model.clone().map(agent::plugins::qualify_model),
            effort: s.new_thread_effort.clone(),
            mode: s.new_thread_mode.map(to_wit_mode),
            account: s.new_thread_account.clone(),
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
        let model = blank(defaults.model);
        let before = crate::settings::get(|s| {
            saved_pair(s.new_thread_model.as_deref(), None, s.new_thread_account.as_deref())
        });
        let provider = provider_of_saved(model.as_deref(), None);
        let account = saved_account(provider.as_deref(), blank(defaults.account), before.as_ref())?;
        let after = saved_pair(model.as_deref(), None, account.as_deref());
        self.saved_pair_change(before.as_ref(), after.as_ref(), "new threads")?;
        crate::settings::update(|s| {
            s.new_thread_model = model;
            s.new_thread_account = account;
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
            .map(|p| {
                (crate::settings::canonical_project_path(&p.path), p.path.display().to_string())
            })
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
                    .unwrap_or_else(|| path.display().to_string());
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
        let old = crate::settings::project_settings(&path_buf);
        let before =
            saved_pair(old.model.as_deref(), old.provider.as_deref(), old.account.as_deref());
        let provider = provider_of_saved(settings.model.as_deref(), settings.provider.as_deref());
        let account = saved_account(provider.as_deref(), settings.account, before.as_ref())?;
        let after =
            saved_pair(settings.model.as_deref(), settings.provider.as_deref(), account.as_deref());
        self.saved_pair_change(before.as_ref(), after.as_ref(), "this project's new threads")?;
        let next = crate::settings::ProjectSettings {
            name: settings.name,
            initials: settings.initials,
            provider: settings.provider,
            model: settings.model,
            effort: settings.effort,
            auto_archive_hours: settings.auto_archive_hours,
            account,
        };
        crate::settings::set_project_settings(&path_buf, next)?;
        self.effects.push(Effect::Changed(Topics::of(Topic::Settings)));
        self.effects.push(Effect::SyncProjectName(path_buf));
        Ok(())
    }

    // ---- Storage -----------------------------------------------------------------

    fn kv_get(&mut self, key: String) -> Option<String> {
        self.kv.get(&key).cloned()
    }
    fn kv_set(&mut self, key: String, value: Option<String>) {
        match value {
            Some(value) => self.kv.insert(key, value),
            None => self.kv.remove(&key),
        };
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
        use crate::processes::grants::{self, THREADS};

        self.reads("capability", &[Topic::Plugins], Read::List);
        // Schedules checks the caller before saving work it will run later.
        if name == THREADS {
            match self.thread_delegation() {
                Some(Err(_)) => return t::CapabilityState::Declined,
                Some(Ok(())) if self.is_builtin() => return t::CapabilityState::Allowed,
                _ => {}
            }
        }
        grants::state(self, &name)
    }

    fn refuse_hal_input(&mut self, doing: String) -> bool {
        if !crate::processes::grants::builtins_withheld() {
            return false;
        }
        let id = &self.plugin_id;
        let who = super::drive::who_asks();
        super::drive::refused(
            id,
            format!("{who} can't make {id} {doing}: only the user can, in the window."),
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
        crate::log::disk_path().display().to_string()
    }
    fn set_menus(&mut self, menus: Vec<h::Menu>) {
        self.effects.push(Effect::SetMenus(self.serial, menus));
    }
    fn app_name(&mut self) -> String {
        crate::locations::APP_NAME.to_owned()
    }
    fn data_folders(&mut self) -> h::DataFolderInfo {
        use crate::locations::DataChoice;
        h::DataFolderInfo {
            current: crate::data_folder::name(crate::data_folder::current()).to_owned(),
            own_folder: DataChoice::Own.folder().display().to_string(),
            other_folder: DataChoice::Other.folder().display().to_string(),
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
        self.reads("thread-support", &[Topic::Threads], Read::List);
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
        self.effects.push(Effect::ScrollToChild(id, child));
    }

    fn scroll_to_node(&mut self, id: String) {
        self.effects.push(Effect::ScrollToNode(id));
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
        let account = match options.account.filter(|a| !a.trim().is_empty()) {
            Some(account) => {
                let cx = self.app();
                let parent_id = match &parent {
                    thread::ThreadParent::Thread(id) => Some(id.as_str()),
                    thread::ThreadParent::Plugin(_) => None,
                };
                app_state::get(cx).read(cx).check_new_account(
                    cwd.as_deref(),
                    parent_id,
                    model.as_deref(),
                    &account,
                    cx,
                )?;
                Some(account)
            }
            None => legacy_schedule_account(&self.plugin_id),
        };
        let id = uuid::Uuid::new_v4().to_string();
        let sender = self.sender();
        self.effects.push(Effect::StartThread {
            id: id.clone(),
            cwd,
            prompt,
            sender,
            setup: Box::new(app_state::NewThread {
                model,
                effort,
                mode: options.mode.map(from_wit_mode),
                title: options.title,
                instructions: options.instructions,
                rules: from_wit_rules(options.rules),
                parent: Some(parent),
                // A plugin's thread works for no thread (a scheduled run has
                // its own instructions for being unattended).
                reports_to: None,
                background: options.background,
                account,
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

    /// A trusted built-in can send user text. Other sends have a plugin sender.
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

    /// Whether this call comes from the user's own click or key in this
    /// plugin, in this window: a trusted built-in handling an input event
    /// delivered to it, not acting for another plugin or `hal` input, and
    /// not in a view a phone or paired computer mounted. What changing a
    /// saved default's provider or account, or the legacy Claude folder,
    /// takes (docs/design/provider-accounts.md §8).
    fn local_user_gesture(&self) -> bool {
        self.is_trusted_builtin()
            && super::drive::user_event_for().as_deref() == Some(self.plugin_id.as_str())
            && registry::remote_origin().is_none()
    }

    /// The account change the input event being delivered confirms, in
    /// the calling provider's own Settings section, mounted by the app's
    /// own Settings (and only trusted built-ins around that): its click
    /// and its view's fields, as the host holds them
    /// (`agent::accounts::settings::confirmed`).
    fn confirmed_in_settings(&self) -> Result<agent::accounts::settings::Change, String> {
        const SETTINGS: &str = "hal.settings";
        let refused = || -> Result<agent::accounts::settings::Change, String> {
            plugin_log!(
                self.plugin_id,
                "[accounts] {}'s account change refused: not in Settings",
                self.plugin_id
            );
            Err("Change accounts in Settings → Claude Code → Accounts.".into())
        };
        let cx = self.app();
        let Some(delivered) = super::drive::delivered() else { return refused() };
        let Some(view) = delivered.view else { return refused() };
        let ancestry = super::screen::ancestry(view, cx);
        let own = (self.plugin_id.clone(), "settings".to_owned());
        let in_settings = ancestry.first() == Some(&own)
            && ancestry.get(1).is_some_and(|(p, s)| p == SETTINGS && s == "settings")
            && ancestry[1..].iter().all(|(plugin, _)| registry::serves_trusted_builtin(plugin, cx));
        if !in_settings {
            return refused();
        }
        let home = std::env::var("HOME").unwrap_or_default();
        let text = |id: &str| super::inputs::text_in_view(&self.plugin_id, id, view, cx);
        agent::accounts::settings::confirmed(&delivered.event, view, text, &home)
            .map_or_else(refused, Ok)
    }

    /// Whether this save is the mini-agent's own move of the model it kept
    /// before the host did (its `init`, while its old `model` key is still
    /// there) to a setting that has none yet (`old_choice`), naming no
    /// account: the one save of that setting that needs no user gesture.
    fn moves_mini_agent_model(&self, old_choice: Option<&str>, account: Option<&str>) -> bool {
        old_choice.is_none()
            && account.is_none()
            && self.is_trusted_builtin()
            && self.kv.contains_key(MINI_AGENT_LEGACY_MODEL)
    }

    /// A saved default's (provider, account) going from `before` to
    /// `after` (for `whose` new threads): only the user may change it.
    /// Other edits to the same settings (effort, mode, a name) go ahead.
    fn saved_pair_change(
        &self,
        before: Option<&(String, Option<String>)>,
        after: Option<&(String, Option<String>)>,
        whose: &str,
    ) -> Result<(), String> {
        if before == after || self.local_user_gesture() {
            return Ok(());
        }
        let err = format!(
            "Only you can change which provider and account {whose} use, in Settings or the \
             model menu."
        );
        plugin_log!(self.plugin_id, "[plugin {}] {err}", self.plugin_id);
        Err(err)
    }

    /// Whether a model change asked for now is the user's own, which may
    /// hand a bound thread over to another provider once it has asked and
    /// they answered (docs/design/provider-accounts.md §8): only the
    /// composer's, while it handles the user's own click or key in this
    /// window ([`thread::Handover::UserPick`], [`thread::Handover::Answer`]).
    /// Never another plugin's, an agent's, `hal` input's, a built-in's acting
    /// for a plugin, nor one from a view a phone or paired computer mounted
    /// (they confirm with their own `transition`).
    fn picks_for_the_user(&self) -> bool {
        self.plugin_id == COMPOSER
            && self.is_trusted_builtin()
            && super::drive::user_event_for().as_deref() == Some(COMPOSER)
            && registry::remote_origin().is_none()
    }

    /// A built-in (or the user's copy of one), by where this instance came
    /// from, never by its id alone.
    fn is_builtin(&self) -> bool {
        self.source.as_ref().is_some_and(|(origin, key)| {
            crate::processes::grants::trusted_builtin(&self.plugin_id, *origin, key, self.app())
        })
    }

    /// The executing plugin, or the nearest caller when a built-in acts for it.
    fn plugin_sender(&self) -> thread::Sender {
        if let Some(id) = super::drive::nearest_plugin()
            && self.is_builtin()
        {
            let name = self
                .app()
                .try_global::<PluginRegistry>()
                .and_then(|registry| registry.serving(&id))
                .and_then(|entry| entry.manifest.as_ref())
                .map_or_else(|| id.clone(), |manifest| manifest.name.clone());
            return thread::Sender::Plugin { id, name };
        }
        thread::Sender::Plugin { id: self.plugin_id.clone(), name: self.plugin_name.clone() }
    }

    /// Existing plugins may still invoke these settings on behalf of Claude.
    /// Update the authoritative provider storage in memory if it is loaded.
    fn save_claude_preference(&mut self, key: &str, value: String) -> Result<(), String> {
        if self.plugin_id == agent::CLAUDE {
            self.kv_set(key.to_owned(), Some(value));
        } else if let Some(instance) = registry::instance(agent::CLAUDE, self.app()) {
            let mut instance = instance
                .try_borrow_mut()
                .map_err(|err| format!("Claude settings are busy ({err})"))?;
            let state = instance.state();
            state.kv_set(key.to_owned(), Some(value));
            state.save_kv(false);
        } else {
            let mut kv = super::config::load_kv(agent::CLAUDE);
            kv.insert(key.to_owned(), value);
            super::config::save_kv_or_refuse(agent::CLAUDE, &kv)
                .map_err(|err| format!("{err:#}"))?;
        }
        Ok(())
    }

    /// A provider's report of a folder's completions, for `account`.
    fn project_commands_for(
        &mut self,
        cwd: String,
        account: Option<String>,
        commands: Vec<t::SlashCommand>,
        skills: Vec<String>,
    ) -> Result<(), String> {
        self.is_provider()?;
        ids::refuse_path(&cwd)?;
        let generation = registry::generation(&self.plugin_id, self.app());
        self.effects.push(Effect::ProjectCommands(
            PathBuf::from(cwd),
            generation,
            account,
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

    /// The folder's completions for `provider` on `account` (a thread's;
    /// none: the provider's default), asking for a probe when one's due.
    fn project_commands(
        &mut self,
        path: PathBuf,
        provider: Option<String>,
        account: Option<String>,
        skills: bool,
    ) -> Vec<t::SlashCommand> {
        self.reads("project-commands", &[Topic::Models], Read::List);
        let Some(id) = provider else { return vec![] };
        if !agent::plugins::available(&id, self.app()) {
            return vec![];
        }
        let account = project::account_key(&id, account.as_deref());
        let entries = project::commands(&path, &id, account.as_deref(), skills, self.app());
        if project::needs_probe(&path, &id, account.as_deref(), self.app())
            && project::known_probe_folder(&path, self.app())
        {
            self.effects.push(Effect::ProbeCommands(path, id, account));
        }
        entries.iter().map(slash_command).collect()
    }

    /// The active thread's provider and account.
    fn active_binding(&self) -> (Option<String>, Option<String>) {
        let cx = self.app();
        let Some(active) = app_state::get(cx).read(cx).active.clone() else { return (None, None) };
        let thread = active.read(cx);
        (thread.effective_provider(cx), thread.account().map(str::to_owned))
    }

    /// Check the executing plugin's own thread capability.
    fn drive_threads_as_callee(&mut self, doing: &str) -> Result<(), String> {
        crate::processes::grants::gate(self, crate::processes::grants::THREADS, doing, true)
            .inspect_err(|err| {
                plugin_log!(self.plugin_id, "[plugin {}] {err}", self.plugin_id);
            })
    }

    /// Grant check for every plugin that passed on a delegated thread action.
    /// On refusal, return the first plugin without the grant.
    fn thread_delegation(&self) -> Option<Result<(), String>> {
        use crate::processes::grants::{THREADS, allowed_for};

        let chain = super::drive::delegation();
        if chain.is_empty() {
            return None;
        }
        Some(
            chain
                .into_iter()
                .find(|plugin| !allowed_for(plugin, THREADS, self.app()))
                .map_or(Ok(()), Err),
        )
    }

    /// Check thread authority for every delegator and any non-built-in callee.
    fn drive_threads(&mut self, doing: &str) -> Result<(), String> {
        use crate::processes::grants::THREADS;

        match self.thread_delegation() {
            Some(Err(plugin)) => {
                let err = format!(
                    "The plugin {plugin} needs the \"{THREADS}\" grant to {doing} (`hal grant {plugin} {THREADS}`)."
                );
                plugin_log!(plugin, "[plugin {plugin}] {err}");
                Err(err)
            }
            Some(Ok(())) if self.is_builtin() => Ok(()),
            _ => self.drive_threads_as_callee(doing),
        }
    }

    /// A new folder becomes eligible for provider probes once registered.
    /// Require the thread grant before a plugin can add one to that context.
    fn authorize_new_thread_folder(&mut self, cwd: Option<&str>) -> Result<(), String> {
        // Remote folder ids route to the owning computer instead.
        if let Some(cwd) = cwd
            && !ids::is_remote(cwd)
            && !project::known_probe_folder(Path::new(cwd), self.app())
        {
            return self.drive_threads("open threads in new folders");
        }
        Ok(())
    }

    /// For calls that change how the app itself is set up (its plugins, its
    /// keys, its toolchain, its log), which no capability covers: only a
    /// built-in (or the user's copy of one) may make them, for the user
    /// ([`Self::is_trusted_builtin`]). The reason goes to the log too, for
    /// calls that can't return an error.
    fn builtin_only(&self, doing: &str) -> Result<(), String> {
        // For a phone's or another computer's view of this one: these are
        // this computer's user's calls (Settings, grants, who gets in), so
        // only made here, as `grants::gate` declines capabilities then.
        if registry::phone_origin().is_some() {
            let err = format!("Only someone at the computer running this plugin can {doing}.");
            plugin_log!(self.plugin_id, "[plugin {}] {err}", self.plugin_id);
            return Err(err);
        }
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
        account: s.account,
    }
}

/// The account an old copy of the schedules plugin's launch runs on when it
/// names none (docs/design/provider-accounts.md §7 "Launches from an old
/// copy"): a launch from `hal.schedules` without one is a saved launch, so
/// `main`, never the current default. The current plugin always names one.
///
/// It's `main` whatever `accounts_used` says, so a launch at
/// app start, before any provider says what it has, never takes the current
/// default (§2: a saved schedule never runs on it). With `main` the only
/// account, that changes nothing; `Thread::with_account` drops it for a
/// provider without accounts.
fn legacy_schedule_account(plugin: &str) -> Option<String> {
    (plugin == "hal.schedules").then(|| agent::accounts::MAIN.to_owned())
}

/// The provider a saved default runs on: its model's, else the one it
/// names without a model (a project's).
fn provider_of_saved(model: Option<&str>, provider: Option<&str>) -> Option<String> {
    model
        .map(|m| agent::plugins::qualify_model(m.to_owned()))
        .as_deref()
        .and_then(agent::plugins::provider_of)
        .or_else(|| provider.map(str::to_owned))
}

/// What a saved default runs new threads on: (provider, account), the
/// account as the resolution rule reads it (§2: a saved omission is
/// `main`; none for a provider without accounts). `None`: no saved default.
fn saved_pair(
    model: Option<&str>,
    provider: Option<&str>,
    account: Option<&str>,
) -> Option<(String, Option<String>)> {
    let provider = provider_of_saved(model, provider)?;
    let account = agent::accounts::keeps_accounts(&provider)
        .then(|| account.unwrap_or(agent::accounts::MAIN).to_owned());
    Some((provider, account))
}

/// The account the mini-agent's threads on `provider` run on, by the
/// resolution rule (§2: a saved omission is `main`): the one saved with
/// `choice` when that's `provider`'s, else `main` for a provider that
/// keeps accounts (whether it's loaded or not), else none. With no
/// `provider`: the saved one.
fn mini_agent_account(
    choice: Option<&str>,
    saved: Option<String>,
    provider: Option<&str>,
) -> Option<String> {
    let Some(provider) = provider else { return saved };
    let chosen = choice.map(|c| agent::plugins::qualify_model(c.to_owned()));
    let chosen = chosen.as_deref().and_then(agent::plugins::provider_of);
    let keeps = agent::accounts::keeps_accounts(provider);
    saved
        .filter(|_| chosen.as_deref() == Some(provider))
        .or_else(|| keeps.then(|| agent::accounts::MAIN.to_owned()))
        .filter(|_| keeps)
}

/// The mini-agent's own key for the model it kept before the host did:
/// while it's there, its first save is that model moving over.
const MINI_AGENT_LEGACY_MODEL: &str = "model";

/// What the utility-model setting runs helpers on: (provider, account as
/// saved), `None` meaning "no model chosen". Unlike [`saved_pair`], no
/// account isn't `main`: it's the thread's own account when the helper
/// runs on the thread's provider (`agent::utility`), so an explicit `main`
/// and none differ.
fn utility_pair(model: Option<&str>, account: Option<&str>) -> Option<(String, Option<String>)> {
    let provider = provider_of_saved(model, None)?;
    let account = account.filter(|_| agent::accounts::keeps_accounts(&provider));
    Some((provider, account.map(str::to_owned)))
}

/// The account to save next to a default on `provider` (a new-thread
/// default, a project's, the utility model's): one of its provider's (§2
/// "Naming an account"). Dropped for a provider without accounts or none:
/// an account never crosses providers, so a model change that leaves an
/// old account behind doesn't carry it over. One already saved for the
/// same provider (`before`) is kept as it is, so an unrelated edit works
/// while the provider is still starting.
fn saved_account(
    provider: Option<&str>,
    account: Option<String>,
    before: Option<&(String, Option<String>)>,
) -> Result<Option<String>, String> {
    let Some(account) = account.map(|a| a.trim().to_owned()).filter(|a| !a.is_empty()) else {
        return Ok(None);
    };
    let Some(provider) = provider.filter(|p| agent::accounts::keeps_accounts(p)) else {
        return Ok(None);
    };
    let unchanged =
        before.is_some_and(|(p, a)| p == provider && a.as_deref() == Some(account.as_str()));
    if !unchanged {
        agent::accounts::check_named(provider, &account)?;
    }
    Ok(Some(account))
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
        path: a.path.display().to_string(),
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
        cwd: t.cwd.display().to_string(),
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
        dir: thread.work_dir().display().to_string(),
        checkout: checkout.map(|c| c.root.display().to_string()),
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
                output_file: task.output_file.as_ref().map(|f| f.display().to_string()),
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
    use std::{fmt::Write as _, hash::Hasher as _};

    /// Hashes what's written to it, without keeping it.
    struct HashWriter(std::collections::hash_map::DefaultHasher);
    impl std::fmt::Write for HashWriter {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0.write(s.as_bytes());
            Ok(())
        }
    }

    // Catalog and settings changes publish their own topics. This signature
    // tracks the thread's stored selection.
    let mut info = thread_info(thread, thread.model.clone());
    info.turn_elapsed_ms = info.turn_elapsed_ms.map(|_| 0);
    let reports: Vec<_> = thread.tasks.all().iter().map(|task| &task.report).collect();
    let mut hash = HashWriter(Default::default());
    // Writing to a hasher can't fail.
    let _ = write!(
        hash,
        "{:?}{info:?}{:?}{:?}{reports:?}{}",
        thread_summary(thread),
        work_location(thread, cx),
        background_tasks(thread),
        thread.finished_unseen(),
    );
    hash.0.finish()
}

fn thread_info(t: &Thread, model: Option<String>) -> t::ThreadInfo {
    t::ThreadInfo {
        id: t.id.clone(),
        title: t.title.as_ref().map(|s| s.to_string()),
        cwd: t.cwd.display().to_string(),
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
        account: t.account_ref().map(|(provider, id, name, removed)| t::AccountRef {
            provider,
            id,
            name,
            removed,
        }),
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
    let now = crate::store::now_unix() as libc::time_t;
    // SAFETY: `localtime_r` only writes into the `tm` we pass it.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return 0;
        }
        tm.tm_gmtoff as i32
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
        ItemKind::Notice { text, error } => t::Item::Notice((text.clone(), *error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PermissionMode::*;

    #[test]
    fn delegated_builtin_messages_and_first_prompts_name_the_originating_plugin() {
        use super::super::{config::UiConfig, drive, registry::Origin};
        use crate::processes::grants::THREADS;

        gpui::TestAppContext::single().update(|cx| {
            let composer = registry::tests::entry("composer", Origin::Builtin, "hal.composer");
            let mut origin = registry::tests::entry("origin", Origin::User, "user.origin");
            let manifest = origin.manifest.as_mut().unwrap();
            manifest.name = "Example plugin".into();
            manifest.capabilities = vec![THREADS.into()];
            origin.serial = Some(1);
            cx.set_global(registry::tests::registry(vec![composer, origin]));
            let mut config = UiConfig::default();
            config.grants.insert("user:origin".into(), [(THREADS.into(), true)].into());
            cx.set_global(config);

            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.composer".into();
            host.plugin_name = "Composer".into();
            host.source = Some((Origin::Builtin, "composer".into()));

            drive::as_plugin(Some("user.origin".into()), || {
                Host::send(&mut host, "thread".into(), "Message".into(), vec![]);
                Host::send_with(
                    &mut host,
                    "thread".into(),
                    "Explicit plugin message".into(),
                    vec![],
                    t::SendOptions { as_plugin: true, meta: vec![], quiet: false },
                );
                let cwd = std::env::temp_dir().display().to_string();
                assert!(!Host::start_thread(&mut host, cwd, "First prompt".into()).is_empty());
            });
            let expected =
                thread::Sender::Plugin { id: "user.origin".into(), name: "Example plugin".into() };
            assert!(matches!(
                host.effects.as_slice(),
                [Effect::Send { envelope: message, .. }, Effect::Send { envelope: explicit, .. },
                    Effect::StartThread { sender: Some(sender), prompt, .. }]
                if message.sender.as_ref() == Some(&expected)
                    && explicit.sender.as_ref() == Some(&expected)
                    && !explicit.trusted
                    && sender == &expected
                    && prompt == "First prompt"
            ));
        });
    }

    #[test]
    fn delegated_custom_plugin_sends_as_itself() {
        use super::super::{config::UiConfig, drive, registry::Origin};
        use crate::processes::grants::THREADS;

        gpui::TestAppContext::single().update(|cx| {
            let mut config = UiConfig::default();
            let entries = ["caller", "callee"]
                .into_iter()
                .map(|key| {
                    let mut entry =
                        registry::tests::entry(key, Origin::User, &format!("user.{key}"));
                    entry.manifest.as_mut().unwrap().capabilities = vec![THREADS.into()];
                    entry.serial = Some(1);
                    config.grants.insert(format!("user:{key}"), [(THREADS.into(), true)].into());
                    entry
                })
                .collect();
            cx.set_global(registry::tests::registry(entries));
            cx.set_global(config);

            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "user.callee".into();
            host.plugin_name = "Callee".into();
            host.source = Some((Origin::User, "callee".into()));
            host.capabilities = vec![THREADS.into()];
            drive::as_plugin(Some("user.caller".into()), || {
                Host::send(&mut host, "thread".into(), "Message".into(), vec![]);
            });
            let expected =
                thread::Sender::Plugin { id: "user.callee".into(), name: "Callee".into() };
            assert!(matches!(
                host.effects.as_slice(),
                [Effect::Send { envelope, .. }] if envelope.sender.as_ref() == Some(&expected)
            ));
        });
    }

    #[test]
    fn archive_and_remove_project_check_the_origin_before_detaching_live_threads() {
        use super::super::{config::UiConfig, drive, registry::Origin};
        use crate::processes::grants::THREADS;
        use gpui::AppContext as _;

        registry::tests::bare_app().update(|cx| {
            let root = PathBuf::from("/tmp/example-project");
            let state = app_state::get(cx);
            let ids = state.update(cx, |state, cx| {
                (0..3)
                    .map(|_| {
                        let thread = cx.new(|_| {
                            let mut thread = Thread::new(root.clone(), None, None, Ask);
                            thread.status = ThreadStatus::Running;
                            thread
                        });
                        let id = thread.read(cx).id.clone();
                        state.insert_for_test(thread, cx);
                        id
                    })
                    .collect::<Vec<_>>()
            });
            let sidebar = registry::tests::entry("sidebar", Origin::Builtin, "hal.sidebar");
            let mut caller = registry::tests::entry("caller", Origin::User, "user.caller");
            caller.manifest.as_mut().unwrap().capabilities = vec![THREADS.into()];
            caller.serial = Some(1);
            cx.set_global(registry::tests::registry(vec![sidebar, caller]));
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            let archive_and_remove = |host: &mut HostState| {
                Host::archive_thread(host, ids[0].clone());
                Host::remove_project(host, root.display().to_string());
            };

            archive_and_remove(&mut host);
            assert!(host.effects.is_empty());
            host.plugin_id = "hal.sidebar".into();
            host.source = Some((Origin::Builtin, "sidebar".into()));
            drive::as_plugin(Some("user.unknown".into()), || archive_and_remove(&mut host));
            assert!(host.effects.is_empty());
            assert!(state.read(cx).archived.is_empty());
            assert!(
                ids.iter().all(|id| state.read(cx).thread(id, cx).unwrap().read(cx).is_running())
            );
            drop(state);

            cx.global_mut::<UiConfig>()
                .grants
                .insert("user:caller".into(), [(THREADS.into(), true)].into());
            drive::as_plugin(Some("user.caller".into()), || archive_and_remove(&mut host));
            assert!(matches!(host.effects.as_slice(),
                [Effect::ArchiveThread(thread), Effect::RemoveProject(path)]
                if thread == &ids[0] && path == &root
            ));
            host.effects.clear();
            archive_and_remove(&mut host);
            assert!(matches!(
                host.effects.as_slice(),
                [Effect::ArchiveThread(..), Effect::RemoveProject(..)]
            ));
        });
    }

    #[test]
    fn empty_worktree_thread_from_a_known_repo_requires_thread_control() {
        use super::super::registry::Origin;
        use crate::git::tests::{git, tmp};
        use gpui::AppContext as _;

        let tmp = tmp();
        let root = &tmp.0;
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["commit", "-q", "--allow-empty", "-m", "Initial"]);
        git(root, &["switch", "-q", "-c", "other-branch"]);
        git(root, &["commit", "-q", "--allow-empty", "-m", "Other branch"]);
        git(root, &["switch", "-q", "main"]);
        registry::tests::bare_app().update(|cx| {
            let thread = cx.new(|_| Thread::new(root.clone(), None, None, Ask));
            app_state::get(cx).update(cx, |state, cx| state.insert_for_test(thread, cx));
            assert!(project::known_probe_folder(root, cx));

            let github = registry::tests::entry("github-pr", Origin::Builtin, "hal.github-pr");
            cx.set_global(registry::tests::registry(vec![github]));
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            let create = |host: &mut HostState| {
                Host::new_worktree_thread(
                    host,
                    root.display().to_string(),
                    "other-branch".into(),
                    String::new(),
                )
            };
            assert!(create(&mut host).unwrap_err().contains("\"threads\""));
            assert!(host.effects.is_empty());

            host.plugin_id = "hal.github-pr".into();
            host.source = Some((Origin::Builtin, "github-pr".into()));
            assert!(create(&mut host).is_ok());
            assert!(matches!(host.effects.as_slice(),
                [Effect::WorktreeThread { worktree, prompt, .. }]
                if &worktree.main == root && worktree.name == "other-branch" && prompt.is_empty()
            ));
        });
    }

    #[test]
    fn completion_reads_only_probe_live_project_and_thread_folders() {
        use super::super::{drive, registry::Origin};
        use gpui::AppContext as _;

        let provider = "test.completion-folders";
        let root = PathBuf::from("/tmp/example-app");
        let worktree = root.join(".hal/worktrees/example");
        let unknown = root.join("unregistered");
        let app = registry::tests::bare_app();
        app.update(|cx| {
            agent::plugins::provide(provider, None, r#"{"name":"Test","available":true}"#).unwrap();
            agent::plugins::load_for_test(provider);
            let thread = cx.new(|_| {
                Thread::with_provider(root.clone(), None, None, Ask, Some(provider.into()))
            });
            let thread_id = thread.read(cx).id.clone();
            app_state::get(cx).update(cx, |state, cx| {
                state.insert_for_test(thread.clone(), cx);
                thread.update(cx, |thread, _| thread.cwd.clone_from(&worktree));
                state.active = Some(thread.clone());
            });
            drop(thread);
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.composer".into();

            assert!(Host::slash_commands(&mut host, unknown.display().to_string()).is_empty());
            assert!(Host::skills(&mut host, unknown.display().to_string()).is_empty());
            assert!(host.effects.is_empty());
            project::probe_commands(unknown.clone(), provider.into(), None, cx);
            assert!(project::info(&unknown, cx).is_none(), "no provider probe was attempted");
            project::set_skills(&unknown, provider, None, vec!["review".into()], cx);
            let cached = Host::skills(&mut host, unknown.display().to_string());
            assert_eq!(cached[0].name, "review");
            assert!(host.effects.is_empty(), "a cache entry alone cannot authorize a probe");

            let unknown_folder = unknown.display().to_string();
            Host::new_thread(&mut host, Some(unknown_folder.clone()));
            Host::new_pane_thread(&mut host, Some(unknown_folder.clone()));
            let err = Host::new_worktree_thread(
                &mut host,
                unknown_folder.clone(),
                "example".into(),
                String::new(),
            )
            .unwrap_err();
            assert!(err.contains("\"threads\""), "{err}");
            assert!(host.effects.is_empty(), "a completion caller cannot register a new folder");
            Host::new_pane_thread(&mut host, Some(root.display().to_string()));
            assert!(matches!(host.effects.as_slice(), [Effect::NewPaneThread(Some(_))]));
            host.effects.clear();

            Host::slash_commands(&mut host, root.display().to_string());
            assert!(matches!(host.effects.as_slice(),
                [Effect::ProbeCommands(cwd, id, _)] if cwd == &root && id == provider
            ));
            host.effects.clear();
            Host::thread_commands(&mut host, thread_id, true);
            assert!(matches!(host.effects.as_slice(),
                [Effect::ProbeCommands(cwd, id, _)] if cwd == &worktree && id == provider
            ));
            project::probe_commands(root.clone(), provider.into(), None, cx);
            assert!(
                !project::needs_probe(&root, provider, None, cx),
                "the project probe was attempted"
            );

            host.effects.clear();
            let sidebar = registry::tests::entry("sidebar", Origin::Builtin, "hal.sidebar");
            cx.set_global(registry::tests::registry(vec![sidebar]));
            host.plugin_id = "hal.sidebar".into();
            host.source = Some((Origin::Builtin, "sidebar".into()));
            if std::env::var("HAL_GRANT_ALL").as_deref() != Ok("1") {
                drive::as_synthetic(|| Host::new_thread(&mut host, Some(unknown_folder.clone())));
                assert!(host.effects.is_empty());
            }
            Host::new_thread(&mut host, Some(unknown_folder.clone()));
            Host::new_pane_thread(&mut host, Some(unknown_folder.clone()));
            assert!(matches!(
                host.effects.as_slice(),
                [Effect::NewThread(Some(path)), Effect::NewPaneThread(Some(pane))]
                    if path == &unknown_folder && pane == path
            ));
            agent::plugins::unload_for_test(provider);
            agent::plugins::forget(provider);
        });
    }

    #[test]
    fn stopping_thread_work_requires_the_originating_plugins_grant() {
        use super::super::{config::UiConfig, drive, registry::Origin};
        use crate::processes::grants::THREADS;

        gpui::TestAppContext::single().update(|cx| {
            let composer = registry::tests::entry("composer", Origin::Builtin, "hal.composer");
            let mut caller = registry::tests::entry("caller", Origin::User, "user.caller");
            caller.manifest.as_mut().unwrap().capabilities = vec![THREADS.into()];
            caller.serial = Some(1);
            cx.set_global(registry::tests::registry(vec![composer, caller]));
            cx.set_global(UiConfig::default());

            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            let stop = |host: &mut HostState| {
                Host::interrupt(host, "thread".into());
                Host::stop_task(host, "thread".into(), "task".into());
            };
            let assert_stops = |host: &mut HostState| {
                assert!(matches!(
                    host.effects.as_slice(),
                    [Effect::Interrupt(thread), Effect::StopTask(owner, task)]
                        if thread == "thread" && owner == thread && task == "task"
                ));
                host.effects.clear();
            };
            stop(&mut host);
            assert!(host.effects.is_empty(), "an undeclared caller cannot stop work");

            host.plugin_id = "user.caller".into();
            host.source = Some((Origin::User, "caller".into()));
            host.capabilities = vec![THREADS.into()];
            if std::env::var("HAL_GRANT_ALL").as_deref() != Ok("1") {
                stop(&mut host);
                assert!(matches!(
                    host.effects.as_slice(),
                    [Effect::RequestCapability(..), Effect::RequestCapability(..)]
                ));
                host.effects.clear();

                host.plugin_id = "hal.composer".into();
                host.source = Some((Origin::Builtin, "composer".into()));
                drive::as_plugin(Some("user.caller".into()), || stop(&mut host));
                assert!(host.effects.is_empty(), "a delegated call cannot ask for a grant");
                host.plugin_id = "user.caller".into();
                host.source = Some((Origin::User, "caller".into()));
            }
            cx.global_mut::<UiConfig>()
                .grants
                .insert("user:caller".into(), [(THREADS.into(), true)].into());
            stop(&mut host);
            assert_stops(&mut host);

            host.plugin_id = "hal.composer".into();
            host.source = Some((Origin::Builtin, "composer".into()));
            host.capabilities.clear();
            stop(&mut host);
            assert_stops(&mut host);

            drive::as_plugin(Some("user.unknown".into()), || stop(&mut host));
            assert!(host.effects.is_empty(), "a delegated call must not use the built-in's rights");
            drive::as_plugin(Some("user.caller".into()), || stop(&mut host));
            assert_stops(&mut host);
        });
    }

    #[test]
    fn delegation_to_a_custom_plugin_requires_both_thread_grants() {
        use super::super::{config::UiConfig, drive, registry::Origin};
        use crate::processes::grants::THREADS;

        gpui::TestAppContext::single().update(|cx| {
            let mut caller = registry::tests::entry("caller", Origin::User, "user.caller");
            caller.manifest.as_mut().unwrap().capabilities = vec![THREADS.into()];
            caller.serial = Some(1);
            let callee = registry::tests::entry("callee", Origin::User, "user.callee");
            cx.set_global(registry::tests::registry(vec![caller, callee]));
            let mut config = UiConfig::default();
            config.grants.insert("user:caller".into(), [(THREADS.into(), true)].into());
            cx.set_global(config);

            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "user.callee".into();
            host.source = Some((Origin::User, "callee".into()));
            let stop = |host: &mut HostState, origin: &str, expected| {
                drive::as_plugin(Some(origin.into()), || {
                    assert_eq!(
                        Host::capability(host, THREADS.into()) == t::CapabilityState::Allowed,
                        expected
                    );
                    Host::interrupt(host, "thread".into());
                });
            };
            stop(&mut host, "user.caller", false);
            assert!(host.effects.is_empty(), "the receiving plugin must declare the capability");
            host.capabilities = vec![THREADS.into()];
            if std::env::var("HAL_GRANT_ALL").as_deref() != Ok("1") {
                stop(&mut host, "user.caller", false);
                assert!(matches!(host.effects.as_slice(), [Effect::RequestCapability(..)]));
                host.effects.clear();
            }
            cx.global_mut::<UiConfig>()
                .grants
                .insert("user:callee".into(), [(THREADS.into(), true)].into());
            stop(&mut host, "user.unknown", false);
            assert!(host.effects.is_empty(), "the origin must also have the grant");
            stop(&mut host, "user.caller", true);
            assert!(matches!(host.effects.as_slice(), [Effect::Interrupt(..)]));
        });
    }

    #[test]
    fn a_relay_cannot_pass_a_granted_origins_rights_to_a_built_in() {
        use super::super::{config::UiConfig, drive, registry::Origin};
        use crate::processes::grants::THREADS;

        gpui::TestAppContext::single().update(|cx| {
            let granted_entry = |key, id| {
                let mut entry = registry::tests::entry(key, Origin::User, id);
                entry.manifest.as_mut().unwrap().capabilities = vec![THREADS.into()];
                entry.serial = Some(1);
                entry
            };
            let schedules = registry::tests::entry("schedules", Origin::Builtin, "hal.schedules");
            cx.set_global(registry::tests::registry(vec![
                granted_entry("origin", "user.origin"),
                granted_entry("relay", "user.relay"),
                schedules,
            ]));
            let mut config = UiConfig::default();
            config.grants.insert("user:origin".into(), [(THREADS.into(), true)].into());
            cx.set_global(config);
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.schedules".into();
            host.source = Some((Origin::Builtin, "schedules".into()));
            let stop = |host: &mut HostState, expected| {
                drive::as_plugin(Some("user.origin".into()), || {
                    drive::as_plugin(Some("user.relay".into()), || {
                        assert_eq!(
                            Host::capability(host, THREADS.into()) == t::CapabilityState::Allowed,
                            expected
                        );
                        Host::interrupt(host, "thread".into());
                    });
                });
            };
            if std::env::var("HAL_GRANT_ALL").as_deref() != Ok("1") {
                stop(&mut host, false);
                assert!(host.effects.is_empty());
            }
            cx.global_mut::<UiConfig>()
                .grants
                .insert("user:relay".into(), [(THREADS.into(), true)].into());
            stop(&mut host, true);
            assert!(matches!(host.effects.as_slice(), [Effect::Interrupt(..)]));
        });
    }

    #[test]
    fn delete_and_move_require_grants_from_the_origin_and_any_relay() {
        use super::super::{config::UiConfig, drive, registry::Origin};
        use crate::processes::grants::THREADS;
        use gpui::AppContext as _;

        if std::env::var("HAL_GRANT_ALL").as_deref() == Ok("1") {
            return;
        }
        let tmp = crate::git::tests::tmp();
        let destination = tmp.0.join("destination");
        std::fs::create_dir(&destination).unwrap();
        registry::tests::bare_app().update(|cx| {
            let mut config = UiConfig::default();
            let entries = [("origin", true), ("relay", false), ("callee", true)]
                .into_iter()
                .map(|(key, allowed)| {
                    let mut entry =
                        registry::tests::entry(key, Origin::User, &format!("user.{key}"));
                    entry.manifest.as_mut().unwrap().capabilities = vec![THREADS.into()];
                    entry.serial = Some(1);
                    config.grants.insert(format!("user:{key}"), [(THREADS.into(), allowed)].into());
                    entry
                })
                .collect();
            cx.set_global(registry::tests::registry(entries));
            cx.set_global(config);

            let (running, idle) = app_state::get(cx).update(cx, |state, cx| {
                let mut insert = |status| {
                    let thread = cx.new(|_| {
                        let mut thread = Thread::new(tmp.0.clone(), None, None, Ask);
                        thread.status = status;
                        thread
                    });
                    let id = thread.read(cx).id.clone();
                    state.insert_for_test(thread, cx);
                    id
                };
                (insert(ThreadStatus::Running), insert(ThreadStatus::Idle))
            });
            assert!(!project::known_probe_folder(&destination, cx));
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "user.callee".into();
            host.source = Some((Origin::User, "callee".into()));
            host.capabilities = vec![THREADS.into()];

            let delete_and_move = |host: &mut HostState| {
                Host::delete_thread(host, running.clone());
                Host::move_thread_to_folder(host, idle.clone(), destination.display().to_string())
            };
            for chain in
                [vec!["user.relay".into()], vec!["user.origin".into(), "user.relay".into()]]
            {
                drive::with_delegation(chain, || {
                    let err = delete_and_move(&mut host).unwrap_err();
                    assert!(err.contains("user.relay"), "{err}");
                });
                assert!(host.effects.is_empty(), "the denied request must queue no mutation");
            }

            drive::as_plugin(Some("user.origin".into()), || delete_and_move(&mut host)).unwrap();
            assert!(matches!(
                host.effects.as_slice(),
                [Effect::DeleteThread(id), Effect::MoveThreadToFolder(moved, folder)]
                if id == &running && moved == &idle && folder == &destination
            ));
        });
    }

    /// A built-in's user-only calls (`builtin_only`) are refused for a phone's
    /// or another computer's view: they'd change this computer's Settings,
    /// grants or who gets in from there.
    #[test]
    fn a_remote_view_cant_make_a_builtins_user_only_calls() {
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
            let err = as_remote(Some(desktop), || host.builtin_only("pair phones")).unwrap_err();
            assert_eq!(err, "Only someone at the computer running this plugin can pair phones.");
            let phone = RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 3 }, mount: None };
            let revoked = as_remote(Some(phone), || {
                Host::remote(&mut host, h::RemoteAction::Revoke("d".into()))
            });
            assert!(revoked.is_err());
            assert!(host.effects.is_empty(), "nothing on its way");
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

    /// The composer writes the markers the host reads: if they drifted, its
    /// answer would read as an ordinary pick, which only asks again.
    #[test]
    fn the_composer_agrees_on_the_handover_markers() {
        let composer = include_str!("../../plugins/composer/src/model_menu.rs");
        assert!(composer.contains(&format!("const HANDOVER_ANSWER: &str = {HANDOVER_ANSWER:?};")));
        assert!(
            composer.contains(&format!("const HANDOVER_WITHDRAW: &str = {HANDOVER_WITHDRAW:?};"))
        );
    }

    /// #440: a model change may hand a bound thread over (once the thread
    /// asked) only when it's the built-in composer's, made while it handles
    /// the user's own click or key in this window.
    #[test]
    fn only_the_composer_on_the_users_input_picks_for_the_user() {
        use super::super::{
            config::UiConfig,
            drive,
            registry::{Origin, PhoneOrigin, RemoteOrigin, as_remote},
        };
        use thread::Handover::{Answer, Unconfirmed, UserPick, Withdraw};
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            let composer = registry::tests::entry("composer", Origin::Builtin, COMPOSER);
            cx.set_global(registry::tests::registry(vec![composer]));
            let host_for = |id: &str, origin: Origin, cx: &mut App| {
                let mut host = HostState::new(Default::default(), cx as *mut App, None);
                host.plugin_id = id.into();
                host.source = Some((origin, "composer".into()));
                host
            };
            let set = |host: &mut HostState| {
                Host::set_model(host, "t".into(), Some("hal.codex:gpt".into()));
                let Some(Effect::SetModel(_, _, _, handover)) = host.effects.pop() else {
                    panic!("no set-model effect")
                };
                handover
            };
            let mut composer = host_for(COMPOSER, Origin::Builtin, cx);
            // A pick on the user's click or key.
            let picked = drive::delivering(Some(COMPOSER), || set(&mut composer));
            assert_eq!(picked, UserPick);
            // The question's answer and its dismissal, said as such.
            let answer = format!("{HANDOVER_ANSWER}hal.codex:gpt");
            drive::delivering(Some(COMPOSER), || {
                Host::set_model(&mut composer, "t".into(), Some(answer.clone()));
            });
            let Some(Effect::SetModel(_, Some(model), _, Answer)) = composer.effects.pop() else {
                panic!("not an answer")
            };
            assert_eq!(model, "hal.codex:gpt");
            Host::set_model(&mut composer, "t".into(), Some(HANDOVER_WITHDRAW.into()));
            assert!(matches!(composer.effects.pop(), Some(Effect::SetModel(_, None, _, Withdraw))));
            // An answer naming no model, or not one model, only ends it.
            for bad in ["", "hal.codex:gpt\nhal.claude:opus"] {
                drive::delivering(Some(COMPOSER), || {
                    Host::set_model(
                        &mut composer,
                        "t".into(),
                        Some(format!("{HANDOVER_ANSWER}{bad}")),
                    );
                });
                let effect = composer.effects.pop();
                assert!(matches!(effect, Some(Effect::SetModel(_, None, _, Withdraw))), "{bad:?}");
            }
            // An answer outside the user's input answers nothing.
            Host::set_model(&mut composer, "t".into(), Some(answer));
            assert!(matches!(composer.effects.pop(), Some(Effect::SetModel(_, _, _, Unconfirmed))));
            // Outside the user's input (a timer, a call, a host event).
            assert_eq!(set(&mut composer), Unconfirmed);
            // `hal` input driving it, or another plugin's request it carries out.
            let driven =
                drive::as_synthetic(|| drive::delivering(Some(COMPOSER), || set(&mut composer)));
            assert_eq!(driven, Unconfirmed);
            // `set-model-account` goes through the same gate, the account
            // carried as it was named.
            let set_account = |host: &mut HostState| {
                Host::set_model_account(
                    host,
                    "t".into(),
                    Some("hal.claude:opus".into()),
                    Some(" work ".into()),
                );
                let Some(Effect::SetModel(_, _, account, handover)) = host.effects.pop() else {
                    panic!("no set-model effect")
                };
                (account, handover)
            };
            let picked = drive::delivering(Some(COMPOSER), || set_account(&mut composer));
            assert_eq!(picked, (Some("work".into()), UserPick));
            let driven = drive::as_synthetic(|| {
                drive::delivering(Some(COMPOSER), || set_account(&mut composer))
            });
            assert_eq!(driven.1, Unconfirmed);
            assert_eq!(set_account(&mut composer).1, Unconfirmed, "outside the user's input");
            let for_plugin = drive::as_plugin(Some("user.evil".into()), || {
                drive::delivering(Some(COMPOSER), || set(&mut composer))
            });
            assert_eq!(for_plugin, Unconfirmed);
            // A plugin's request forwarded through others (#454): the whole
            // chain is a plugin's, and the click it set off isn't the user's.
            let chain = drive::with_delegation(["user.origin".into(), "user.relay".into()], || {
                drive::delivering(Some(COMPOSER), || set(&mut composer))
            });
            assert_eq!(chain, Unconfirmed);
            // Nor does the user's click carry into what's deferred from it.
            let captured = drive::delivering(Some(COMPOSER), drive::capture_delegation);
            assert_eq!(drive::restore_delegation(captured, || set(&mut composer)), Unconfirmed);
            // Input another plugin is handling, while it calls the composer.
            let other = drive::delivering(Some("hal.sidebar"), || set(&mut composer));
            assert_eq!(other, Unconfirmed);
            // A phone's or paired computer's view of the composer.
            let origin = RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 2 }, mount: None };
            let remote = as_remote(Some(origin), || {
                drive::delivering(Some(COMPOSER), || set(&mut composer))
            });
            assert_eq!(remote, Unconfirmed);
            // A project plugin that calls itself `hal.composer`.
            let mut posing = host_for(COMPOSER, Origin::Project, cx);
            let posed = drive::delivering(Some(COMPOSER), || set(&mut posing));
            assert_eq!(posed, Unconfirmed);
            // Any other plugin, on the user's input or not.
            let mut other = host_for("user.models", Origin::User, cx);
            let theirs = drive::delivering(Some("user.models"), || set(&mut other));
            assert_eq!(theirs, Unconfirmed);
        });
    }

    /// A saved default's provider or account changes only on the user's
    /// own click or key in that plugin, here (§8). Other edits go ahead,
    /// and so does an account named as it was already saved.
    #[test]
    fn only_the_user_moves_a_saved_default_to_another_account() {
        use super::super::{
            config::UiConfig,
            drive,
            registry::{Origin, PhoneOrigin, RemoteOrigin, as_remote},
        };
        let shake =
            agent::accounts::handshake_for_test(1, "main", &[("main", "Main"), ("work", "Work")]);
        agent::accounts::publish_acked_for_test(agent::CLAUDE, shake);
        gpui::TestAppContext::single().update(|cx| {
            cx.set_global(UiConfig::default());
            let settings = registry::tests::entry("settings", Origin::Builtin, "hal.settings");
            cx.set_global(registry::tests::registry(vec![settings]));
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.settings".into();
            host.source = Some((Origin::Builtin, "settings".into()));

            let main = saved_pair(Some("hal.claude:opus"), None, None);
            assert_eq!(main, Some((agent::CLAUDE.into(), Some("main".into()))), "omitted is main");
            let work = saved_pair(Some("hal.claude:opus"), None, Some("work"));
            let local = saved_pair(Some("hal.local:qwen3"), None, Some("work"));
            assert_eq!(local, Some(("hal.local".into(), None)), "no accounts: none");
            let change = |host: &HostState| {
                host.saved_pair_change(main.as_ref(), work.as_ref(), "new threads")
            };
            // The same pair (an effort or mode edit) is anyone's.
            assert_eq!(host.saved_pair_change(main.as_ref(), main.as_ref(), "x"), Ok(()));
            // The user's click in Settings.
            assert_eq!(drive::delivering(Some("hal.settings"), || change(&host)), Ok(()));
            // A clear is a change too.
            assert!(host.saved_pair_change(work.as_ref(), None, "x").is_err());
            // Outside input, `hal` input, for another plugin, another
            // plugin's event, a remote view.
            assert!(change(&host).is_err());
            let driven =
                drive::as_synthetic(|| drive::delivering(Some("hal.settings"), || change(&host)));
            assert!(driven.is_err());
            let for_plugin = drive::as_plugin(Some("user.evil".into()), || {
                drive::delivering(Some("hal.settings"), || change(&host))
            });
            assert!(for_plugin.is_err());
            assert!(drive::delivering(Some("hal.sidebar"), || change(&host)).is_err());
            let origin = RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 2 }, mount: None };
            let remote = as_remote(Some(origin), || {
                drive::delivering(Some("hal.settings"), || change(&host))
            });
            assert!(remote.is_err());
        });

        // The utility setting: no account (the thread's own, on its
        // provider) isn't `main`, so moving between them is a change.
        let inherit = utility_pair(Some("hal.claude:opus"), None);
        let explicit = utility_pair(Some("hal.claude:opus"), Some("main"));
        assert_ne!(inherit, explicit);
        assert_eq!(
            utility_pair(Some("hal.local:qwen3"), Some("main")),
            Some(("hal.local".into(), None))
        );
        gpui::TestAppContext::single().update(|cx| {
            use super::super::{config::UiConfig, drive, registry::Origin};
            cx.set_global(UiConfig::default());
            let mini = registry::tests::entry("mini-agent", Origin::Builtin, "hal.mini-agent");
            cx.set_global(registry::tests::registry(vec![mini]));
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.mini-agent".into();
            host.source = Some((Origin::Builtin, "mini-agent".into()));
            // Its legacy "set-model" action, outside the user's input.
            let cleared = host.saved_pair_change(explicit.as_ref(), inherit.as_ref(), "x");
            assert!(cleared.is_err());
            let driven = drive::as_synthetic(|| {
                drive::delivering(Some("hal.mini-agent"), || {
                    host.saved_pair_change(explicit.as_ref(), inherit.as_ref(), "x")
                })
            });
            assert!(driven.is_err());
            // The migration: only while its old key is there, only into an
            // empty setting, naming no account.
            assert!(!host.moves_mini_agent_model(None, None), "an ordinary first save");
            host.kv.insert(MINI_AGENT_LEGACY_MODEL.into(), "opus".into());
            assert!(host.moves_mini_agent_model(None, None));
            assert!(!host.moves_mini_agent_model(Some("hal.claude:opus"), None));
            assert!(!host.moves_mini_agent_model(None, Some("work")));
        });

        // The mini-agent's questions, with no accounts channel anywhere:
        // an explicit account survives (a provider that can't take it
        // refuses the start, never moves it to main); an omitted one is
        // main for a provider that keeps accounts (Codex, which shows
        // none); none for Local.
        agent::accounts::forget_for_test(agent::CLAUDE);
        let claude = Some("hal.claude:opus");
        let work = || Some("work".to_owned());
        assert_eq!(mini_agent_account(claude, work(), Some(agent::CLAUDE)), work());
        assert!(agent::accounts::check_named(agent::CLAUDE, "work").is_err(), "its start holds");
        assert_eq!(mini_agent_account(claude, None, Some(agent::CLAUDE)).as_deref(), Some("main"));
        assert_eq!(mini_agent_account(None, None, Some("hal.codex")).as_deref(), Some("main"));
        assert_eq!(mini_agent_account(claude, work(), Some("hal.codex")).as_deref(), Some("main"));
        assert_eq!(mini_agent_account(Some("hal.local:qwen3"), work(), Some("hal.local")), None);
        assert_eq!(mini_agent_account(claude, work(), None), work());
        let shake =
            agent::accounts::handshake_for_test(1, "main", &[("main", "Main"), ("work", "Work")]);
        agent::accounts::publish_acked_for_test(agent::CLAUDE, shake);

        // The account saved next to a model: one of its provider's, or none.
        let before = (agent::CLAUDE.to_owned(), Some("work".to_owned()));
        assert_eq!(
            saved_account(Some(agent::CLAUDE), Some(" work ".into()), None),
            Ok(Some("work".into()))
        );
        assert_eq!(saved_account(Some("hal.local"), Some("work".into()), Some(&before)), Ok(None));
        assert_eq!(saved_account(None, Some("work".into()), None), Ok(None));
        assert_eq!(saved_account(Some(agent::CLAUDE), Some("  ".into()), None), Ok(None));
        assert!(saved_account(Some(agent::CLAUDE), Some("personal".into()), None).is_err());
        // Kept as saved, even while it isn't ready.
        let gone = (agent::CLAUDE.to_owned(), Some("personal".to_owned()));
        assert_eq!(
            saved_account(Some(agent::CLAUDE), Some("personal".into()), Some(&gone)),
            Ok(Some("personal".into()))
        );
        agent::accounts::forget_for_test(agent::CLAUDE);

        // An old schedules copy's launch, naming no account, is `main`'s.
        assert_eq!(legacy_schedule_account("hal.schedules").as_deref(), Some("main"));
        assert_eq!(legacy_schedule_account("hal.sidebar"), None);
    }

    /// Settings' account changes (#464, §8): only the provider's own panel,
    /// on the user's own click or key in this window, and only the shapes
    /// it knows. `hal` input, a call made for another plugin, a remote
    /// view, outside any input, another plugin's event and a plugin that
    /// keeps no accounts are each refused, and nothing is queued.
    #[test]
    fn only_the_user_changes_accounts_in_the_providers_own_settings() {
        use super::super::{
            config::UiConfig,
            drive, inputs,
            registry::{Origin, PhoneOrigin, RemoteOrigin, as_remote},
            screen::{self, ViewRecord},
        };
        use agent::accounts::settings::Change;
        gpui::TestAppContext::single().update(|cx| {
            cx.set_global(UiConfig::default());
            let claude = registry::tests::entry("claude", Origin::Builtin, agent::CLAUDE);
            let local = registry::tests::entry("local", Origin::Builtin, "hal.local");
            let mut settings = registry::tests::entry("settings", Origin::Builtin, "hal.settings");
            settings.serial = Some(1);
            cx.set_global(registry::tests::registry(vec![claude, local, settings]));
            // Settings (1) with Claude Code's section twice (2, 5), and a
            // user plugin's panel (4) that mounts that section too (3).
            let record = |id: u64, plugin: &str, surface: &str, parent: Option<u64>| ViewRecord {
                id,
                plugin: plugin.to_owned().into(),
                surface: surface.to_owned().into(),
                reference: Default::default(),
                props: Default::default(),
                parent,
                slot: if parent.is_none() { "modal".into() } else { "section".into() },
            };
            screen::set_views_for_test(
                vec![
                    record(1, "hal.settings", "settings", None),
                    record(2, agent::CLAUDE, "settings", Some(1)),
                    record(4, "user.lookalike", "panel", None),
                    record(3, agent::CLAUDE, "settings", Some(4)),
                    record(5, agent::CLAUDE, "settings", Some(1)),
                ],
                cx,
            );
            inputs::set_text_for_test(None);
            inputs::set_text_for_test(Some((agent::CLAUDE, "accounts-rename:work@2", 2, " Job ")));
            inputs::set_text_for_test(Some((agent::CLAUDE, "accounts-rename:work@3", 3, "Job")));
            inputs::set_text_for_test(Some((agent::CLAUDE, "accounts-rename:work@5", 5, "Other")));
            let mut provider = |id: &str, krate: &str| {
                let mut host = HostState::new(Default::default(), cx as *mut App, None);
                host.plugin_id = id.into();
                host.source = Some((Origin::Builtin, krate.into()));
                host.capabilities = vec![agent::plugins::CAPABILITY.into()];
                host
            };
            let mut host = provider(agent::CLAUDE, "claude");
            let rename = |name: &str| vec!["rename".to_owned(), "work".to_owned(), name.to_owned()];
            let save = t::UiEvent::Action("accounts-rename-save:work".into());
            let ask = |host: &mut HostState| Host::change_accounts(host, rename("Job"));
            let in_view = |view: u64, event: &t::UiEvent, host: &mut HostState, op: Vec<String>| {
                drive::delivering_in(agent::CLAUDE, Some(view), event, || {
                    Host::change_accounts(host, op)
                })
            };

            // The user's Save in Claude Code's own section of Settings:
            // queued, with the name its field shows.
            assert_eq!(in_view(2, &save, &mut host, rename("Job")), Ok(()));
            let Some(Effect::ChangeAccounts(who, change)) = host.effects.pop() else {
                panic!("not queued")
            };
            assert_eq!(who, agent::CLAUDE);
            assert_eq!(change, Change::Rename { id: "work".into(), name: "Job".into() });
            // Enter in that field: the same.
            let enter = t::UiEvent::InputSubmit(t::InputState {
                id: "accounts-rename:work@2".into(),
                text: " Job ".into(),
                cursor: 0,
            });
            assert_eq!(in_view(2, &enter, &mut host, rename("Job")), Ok(()));
            host.effects.clear();
            // The second Settings section has its own field.
            assert_eq!(in_view(5, &save, &mut host, rename("Other")), Ok(()));
            host.effects.clear();

            let refused = |host: &mut HostState, got: Result<(), String>, what: &str| {
                assert!(got.is_err(), "{what} was let through");
                assert!(host.effects.is_empty(), "{what} queued something");
            };
            let got = in_view(5, &save, &mut host, rename("Job"));
            refused(&mut host, got, "the other section's name");
            let got = in_view(3, &save, &mut host, rename("Job"));
            refused(&mut host, got, "a section a user plugin mounted");
            let other = t::UiEvent::Action("accounts-default:work".into());
            let got = in_view(2, &other, &mut host, rename("Job"));
            refused(&mut host, got, "a change the click didn't confirm");
            let got = drive::delivering(Some(agent::CLAUDE), || ask(&mut host));
            refused(&mut host, got, "an event with no view");
            let got = ask(&mut host);
            refused(&mut host, got, "outside any input");
            let got = drive::as_synthetic(|| in_view(2, &save, &mut host, rename("Job")));
            refused(&mut host, got, "`hal` input");
            let got = drive::as_plugin(Some("user.evil".into()), || {
                in_view(2, &save, &mut host, rename("Job"))
            });
            refused(&mut host, got, "a call made for another plugin");
            let got = drive::delivering_in("hal.sidebar", Some(2), &save, || ask(&mut host));
            refused(&mut host, got, "another plugin's event");
            let origin = RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 2 }, mount: None };
            let got = as_remote(Some(origin), || in_view(2, &save, &mut host, rename("Job")));
            refused(&mut host, got, "a remote view");
            // A shape it doesn't know, even from the user.
            let remove = vec!["remove".to_owned(), "work".to_owned()];
            let got = in_view(2, &save, &mut host, remove);
            refused(&mut host, got, "a remove");
            // A provider that keeps no accounts.
            let mut other = provider("hal.local", "local");
            let got = drive::delivering_in("hal.local", Some(2), &save, || ask(&mut other));
            refused(&mut other, got, "a provider without accounts");
            // Recovery is only ever about the caller's own accounts.
            assert_eq!(Host::account_recovery(&mut other), None);
            inputs::set_text_for_test(None);
        });
    }

    /// The legacy Claude folder setter refuses (§4): an account's folder
    /// changes only in Settings' accounts, even the user's own pick, and
    /// before a second account. The home scan's folders are for the old
    /// picker alone, until accounts are used.
    #[test]
    fn the_legacy_claude_folder_setter_refuses() {
        use super::super::{config::UiConfig, drive, registry::Origin};
        gpui::TestAppContext::single().update(|cx| {
            cx.set_global(UiConfig::default());
            let claude = registry::tests::entry("claude", Origin::Builtin, agent::CLAUDE);
            let sidebar = registry::tests::entry("sidebar", Origin::Builtin, "hal.sidebar");
            cx.set_global(registry::tests::registry(vec![claude, sidebar]));
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = agent::CLAUDE.into();
            host.source = Some((Origin::Builtin, "claude".into()));
            let dir = Some("/tmp/hal-accounts-test/elsewhere".to_owned());

            let err = drive::delivering(Some(agent::CLAUDE), || {
                Host::set_claude_config_dir(&mut host, dir.clone())
            })
            .unwrap_err();
            assert!(err.contains("Accounts"), "one account, the user's own gesture: {err}");
            assert!(host.effects.is_empty());
            let shake = agent::accounts::handshake_for_test(
                1,
                "main",
                &[("main", "Main"), ("work", "Work")],
            );
            agent::accounts::publish_acked_for_test(agent::CLAUDE, shake);
            let err = drive::delivering(Some(agent::CLAUDE), || {
                Host::set_claude_config_dir(&mut host, dir.clone())
            })
            .unwrap_err();
            assert!(err.contains("Accounts"), "{err}");
            assert!(host.effects.is_empty());
            assert!(Host::claude_config(&mut host).found.is_empty(), "accounts are used");

            let mut sidebar = HostState::new(Default::default(), cx as *mut App, None);
            sidebar.plugin_id = "hal.sidebar".into();
            sidebar.source = Some((Origin::Builtin, "sidebar".into()));
            agent::accounts::forget_for_test(agent::CLAUDE);
            assert!(Host::claude_config(&mut sidebar).found.is_empty(), "not Claude Code's");
        });
    }

    /// #440, Astra's scenario: a provider-only imported thread (a session,
    /// no model chosen). The composer's pick asks; the user cancels; picking
    /// the same model again asks again and hands nothing over; only the
    /// answer does. And a question the composer can't show (it isn't loaded
    /// here) is ended, so nothing can answer it.
    #[test]
    fn a_cancelled_or_unshown_question_answers_nothing() {
        use thread::{Handover, ModelChange};
        let app = registry::tests::bare_app();
        app.update(|cx| {
            let snapshot: crate::store::ThreadSnapshot =
                serde_json::from_value(serde_json::json!({
                    "id": "imported", "title": null, "cwd": "/tmp/example-app",
                    "provider": "hal.claude", "model": null, "mode": "Auto",
                    "session_id": "s1", "total_cost": 0.0, "created_at": 1, "updated_at": 1,
                    "items": [{"id": 1, "kind": {"User": {"text": "hi"}}}]
                }))
                .unwrap();
            let thread = gpui::AppContext::new(cx, |_| Thread::from_snapshot(snapshot));
            let state = app_state::get(cx);
            state.update(cx, |s, _| s.projectless.threads.push(thread.clone()));
            let codex = || Some("hal.codex:gpt-5.5".to_owned());
            thread.update(cx, |t, cx| {
                assert!(t.is_bound() && t.model.is_none());
                let asks = |change: Result<ModelChange, String>| {
                    matches!(change, Ok(ModelChange::Asks(..)))
                };
                assert!(asks(t.set_model(codex(), Handover::UserPick, cx)));
                // Cancel: no model needed to say so.
                t.set_model(None, Handover::Withdraw, cx).unwrap();
                assert!(asks(t.set_model(codex(), Handover::UserPick, cx)), "asks again");
                assert_eq!(t.provider.as_deref(), Some("hal.claude"), "nothing handed over");
                t.set_model(None, Handover::Withdraw, cx).unwrap();
                assert!(asks(t.set_model(codex(), Handover::Answer, cx)), "a cancelled question");
            });
            // Through the effect: the composer can't show it, so it's over.
            thread.update(cx, |t, _| t.withdraw_handover());
            let pick = Effect::SetModel("imported".into(), codex(), None, Handover::UserPick);
            registry::apply_effects(COMPOSER, vec![pick], cx);
        });
        app.run_until_parked();
        app.update(|cx| {
            let thread = app_state::get(cx).read(cx).thread("imported", cx).unwrap();
            thread.update(cx, |t, cx| {
                let answer = t.set_model(Some("hal.codex:gpt-5.5".into()), Handover::Answer, cx);
                assert!(
                    matches!(answer, Ok(ModelChange::Asks(..))),
                    "the unshown question is over"
                );
                assert_eq!(t.provider.as_deref(), Some("hal.claude"));
            });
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
}
