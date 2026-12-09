//! Capability approval: a plugin's manifest asks for a capability ("process",
//! "read-files", "write-files", "threads"), the user allows or declines it
//! once per plugin, and the answer is saved in `ui.json` (`UiConfig::grants`).
//!
//! A grant belongs to where the plugin was loaded from (a [`Grantee`]: the
//! built-in, the user's plugin, or the project's plugin, by crate name), never
//! to its manifest id: any plugin can declare `hal.files`, and a project's
//! plugin that did would otherwise inherit what the user allowed the
//! built-in. The user's copy of a built-in (same crate name and id, which is
//! what Customize makes) counts as the built-in, so customizing doesn't ask
//! again. Grants from before (keyed by id) carry over once; see
//! [`adopt_legacy`].
//!
//! Built-ins, and the user's own copies of them, are the exception: they
//! have what their manifest declares without asking, and "threads"
//! (driving Claude threads), "web" and "local-network" even undeclared (see
//! [`trusted_builtin`], [`builtins_have`]). They are the app's own UI;
//! asking would only teach the user to click Allow. That's the user's own
//! input, though: while `hal` input is handled (`hal click`, `keys`,
//! `run`…), built-ins keep only "web" and "local-network" of those rights,
//! plus what the user allowed themselves (see `plugins::drive`).
//!
//! The question is an in-app card the window root draws (src/plugins/root.rs)
//! the first time the plugin tries to spawn: not a native sheet, which would
//! block quitting while open and can't be dismissed when the answer arrives
//! another way. `hal grant <id>` / `hal revoke <id>` answer it too, and
//! `HAL_GRANT_ALL=1` allows everything (scripted tests).
//!
//! A plugin's first request asks about everything its manifest asks for
//! that the user hasn't answered yet, on one card, rather than one card per
//! capability as each is first used.
//!
//! Trusting a project's plugins ([`TRUST`](crate::plugins::manager::TRUST))
//! goes through the same card, but is kept by the project's folder in
//! `UiConfig::capabilities` (see [`project_trust`]). That card also lists
//! what the project's plugins will ask for (read from their source before
//! they're built, since building runs the project's code), and allowing it
//! allows those too: one question per project instead of one per capability.

use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use gpui::{App, Global};

use crate::plugins::{
    config::{self, UiConfig},
    manager::TRUST,
    registry::{self as plugins, Origin, PluginEntry, PluginRegistry},
    runtime::{Effect, HostState, t},
};

/// The capability processes need.
pub const CAPABILITY: &str = "process";

/// The capability driving threads needs (`send`, `start-thread`,
/// `answer-permission`, `set-mode`…; see `src/plugins/host_api.rs`).
pub const THREADS: &str = "threads";

/// The capability web pages need (`webview-open`): a page can reach the
/// network, which nothing else in the sandbox can.
pub const WEB: &str = "web";

/// The capability HTTP to local servers needs (`http-request`; see
/// `crate::http`).
pub const LOCAL_NETWORK: &str = crate::http::CAPABILITY;

/// The capabilities the user is asked about. Any other a manifest names
/// (`importer`, `agent-provider`) says what the plugin is, not what it may do.
pub const ASKED: [&str; 6] = [
    CAPABILITY,
    crate::textfiles::CAPABILITY,
    crate::plugins::fs::WRITE,
    THREADS,
    WEB,
    LOCAL_NETWORK,
];

fn grant_all() -> bool {
    std::env::var("HAL_GRANT_ALL").is_ok_and(|v| v == "1")
}

/// Whether built-ins act now without the rights they have for the user:
/// while the app handles `hal` input ([`crate::plugins::drive::synthetic`]),
/// unless it was started with `HAL_GRANT_ALL=1` (a test instance, whose
/// tests drive the composer to send messages).
pub fn driven_by_hal() -> bool {
    crate::plugins::drive::synthetic() && !grant_all()
}

/// Whether built-ins act now without the rights they have for the user:
/// while `hal` input is handled ([`driven_by_hal`]), or while what a plugin
/// that isn't one of the app's own asked for is carried out
/// ([`crate::plugins::drive::for_plugin`]: a command it ran, a plugin it
/// called). `HAL_GRANT_ALL` lifts only the first.
pub fn builtins_withheld() -> bool {
    driven_by_hal() || crate::plugins::drive::for_plugin().is_some()
}

/// Who a grant belongs to: where the plugin was loaded from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Grantee {
    /// A built-in, or the user's copy of it, by crate name.
    Builtin(String),
    /// Any other plugin in the user's plugin folder, by crate (or `.wasm`) name.
    User(String),
    /// A project's plugin: the project's folder and the crate name. The
    /// folder is part of it, so another project's crate by that name (or a
    /// later one in this folder's place) starts unasked.
    Project(PathBuf, String),
}

impl Grantee {
    /// Where the plugin comes from, to finish "The plugin <id>, …,".
    pub fn describe(&self, registry: &PluginRegistry) -> String {
        match self {
            // The user's copy is what runs when there is one.
            Grantee::Builtin(key)
                if entries_of(self, registry)
                    .any(|e| e.origin == Origin::User && e.instance.is_some()) =>
            {
                format!("your copy of the built-in {key}")
            }
            Grantee::Builtin(_) => "built into the app".to_owned(),
            Grantee::User(key) => format!("from your plugin folder ({key})"),
            Grantee::Project(root, key) => {
                let name = root.file_name().map_or_else(
                    || root.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                format!("from the project “{name}” ({key})")
            }
        }
    }

    /// Its key in `UiConfig::grants`. Never parsed back.
    pub fn config_key(&self) -> String {
        match self {
            Grantee::Builtin(key) => format!("builtin:{key}"),
            Grantee::User(key) => format!("user:{key}"),
            Grantee::Project(root, key) => format!("project:{key}@{}", root.display()),
        }
    }
}

/// Who the plugin `id`, loaded from `origin` under crate `key`, is for
/// grants. None for a project plugin no longer in the registry.
pub fn grantee(id: &str, origin: Origin, key: &str, registry: &PluginRegistry) -> Option<Grantee> {
    match origin {
        Origin::Builtin => Some(Grantee::Builtin(key.to_owned())),
        Origin::User if registry.copies_builtin(id, key) => Some(Grantee::Builtin(key.to_owned())),
        Origin::User => Some(Grantee::User(key.to_owned())),
        Origin::Project => {
            let entry = registry.entries.iter().find(|e| e.origin == origin && e.key == key)?;
            Some(Grantee::Project(entry.project_root()?.to_owned(), key.to_owned()))
        }
    }
}

/// [`grantee`] for a registry entry. One of the user's that hasn't loaded
/// (so its id is unknown) can't be told to be a built-in's copy: it's
/// taken for a plugin of its own.
pub fn grantee_of(entry: &PluginEntry, registry: &PluginRegistry) -> Option<Grantee> {
    grantee(entry.id().unwrap_or_default(), entry.origin, &entry.key, registry)
}

/// [`grantee`] for the calling instance.
fn grantee_of_host(host: &HostState) -> Option<Grantee> {
    let (origin, key) = host.source.as_ref()?;
    grantee(&host.plugin_id, *origin, key, host.app().try_global::<PluginRegistry>()?)
}

/// The plugin `id` names for `hal grant`/`hal status` (see
/// [`PluginRegistry::named`]), and who it is for grants.
pub fn grantee_named(id: &str, cx: &App) -> Option<Grantee> {
    let registry = cx.try_global::<PluginRegistry>()?;
    grantee_of(registry.named(id)?, registry)
}

/// Where a capability stands for the calling plugin, before it's put
/// into words: [`gate`] writes the errors, [`state`] answers
/// `host.capability`.
enum Standing {
    Allowed,
    /// The manifest doesn't ask for it.
    Undeclared,
    /// The app doesn't know where the plugin was loaded from.
    NoSource,
    Declined(Grantee),
    /// Not answered yet (maybe not asked yet either).
    Unanswered(Grantee),
    /// A built-in's own right, which `hal` input doesn't get
    /// ([`crate::plugins::drive::synthetic`]).
    Driven,
}

/// Whether built-ins (and the user's copies of them) have `capability`
/// without asking: see [`trusted_builtin`]. They ship with the app, so they have whatever the
/// shipped built-in's manifest declares (`shipped`, see
/// [`shipped_capabilities`]): asking would only teach the user to click
/// Allow, and the cards covered every fresh data dir (test instances) as
/// soon as the built-ins loaded. Only the shipped manifest counts, not a
/// copy's: a capability added to the user's copy (which a thread can edit)
/// is asked for like any plugin's. "threads", "web" and "local-network"
/// hold even undeclared, so copies customized before those existed keep
/// working.
fn builtins_have(capability: &str, shipped: &[String]) -> bool {
    capability == THREADS
        || capability == WEB
        || capability == LOCAL_NETWORK
        || shipped.iter().any(|c| c == capability)
}

/// What the built-in crate `key`, as shipped with the app, declares in its
/// manifest. Empty if it hasn't loaded (its manifest is unknown).
fn shipped_capabilities<'a>(key: &str, cx: &'a App) -> &'a [String] {
    cx.try_global::<PluginRegistry>()
        .and_then(|r| r.entries.iter().find(|e| e.origin == Origin::Builtin && e.key == key))
        .and_then(|e| e.manifest.as_ref())
        .map_or(&[], |m| m.capabilities.as_slice())
}

fn standing(host: &HostState, capability: &str) -> Standing {
    let builtin_right = host.source.as_ref().is_some_and(|(origin, key)| {
        // The built-in itself: its manifest is the shipped one, and the
        // registry hasn't got it yet while `init` runs.
        let shipped = match origin {
            Origin::Builtin => &host.capabilities,
            _ => shipped_capabilities(key, host.app()),
        };
        trusted_builtin(&host.plugin_id, *origin, key, host.app())
            && builtins_have(capability, shipped)
    });
    if !builtin_right {
        return granted(host, capability);
    }
    if !builtin_right_withheld(capability, builtins_withheld()) {
        return Standing::Allowed;
    }
    // Only what the user allowed themselves still holds. It doesn't ask:
    // a built-in being driven isn't the user's doing.
    match granted(host, capability) {
        Standing::Allowed => Standing::Allowed,
        _ => Standing::Driven,
    }
}

/// Whether a built-in's own right to `capability` ([`builtins_have`]) is
/// withheld: while `hal` drives it, or it carries out another plugin's
/// request ([`builtins_withheld`]), a built-in acts with no more rights
/// than any plugin, so a thread can't put another in full access or send
/// messages as the user by driving the composer, nor a plugin by running
/// the composer's commands.
/// Opening web pages stays: that's what `hal` drives the browser for, and
/// it gives a thread nothing it can't do itself. So does reaching local
/// servers (a thread can `curl` them), which a local-model provider driven
/// through `hal` needs.
fn builtin_right_withheld(capability: &str, driven: bool) -> bool {
    driven && capability != WEB && capability != LOCAL_NETWORK
}

/// The capabilities a worker of the calling plugin may use (see
/// `plugins::worker`): those of [`WORKER_CAPABILITIES`] it has now. Never asks.
pub fn worker_capabilities(host: &HostState) -> Vec<&'static str> {
    WORKER_CAPABILITIES
        .into_iter()
        .filter(|capability| matches!(standing(host, capability), Standing::Allowed))
        .collect()
}

/// The capabilities a worker's calls can need: reading files and process
/// output.
const WORKER_CAPABILITIES: [&str; 2] = [crate::textfiles::CAPABILITY, CAPABILITY];

/// Where `capability` stands for the calling plugin by its manifest and
/// the user's answers.
fn granted(host: &HostState, capability: &str) -> Standing {
    if !host.capabilities.iter().any(|c| c == capability) {
        return Standing::Undeclared;
    }
    if grant_all() {
        return Standing::Allowed;
    }
    let Some(grantee) = grantee_of_host(host) else {
        return Standing::NoSource;
    };
    match is_allowed(&grantee, capability, host.app()) {
        Some(true) => Standing::Allowed,
        Some(false) => Standing::Declined(grantee),
        None => Standing::Unanswered(grantee),
    }
}

/// `host.capability`: where `capability` stands for the calling plugin,
/// so it needn't read [`gate`]'s errors. Never asks.
pub fn state(host: &HostState, capability: &str) -> t::CapabilityState {
    match standing(host, capability) {
        Standing::Allowed => t::CapabilityState::Allowed,
        // A phone's tap asks nobody (see `gate`).
        Standing::Unanswered(_) if crate::plugins::registry::phone_origin().is_some() => {
            t::CapabilityState::Declined
        }
        // Asked already, or by this very call (its effects run after it).
        Standing::Unanswered(grantee)
            if is_pending(&grantee, capability, host.app())
                || host.effects.iter().any(|e| {
                    matches!(e, Effect::RequestCapability(g, c) if *g == grantee && c == capability)
                }) =>
        {
            t::CapabilityState::Waiting
        }
        Standing::Unanswered(_) => t::CapabilityState::Unasked,
        // Only for the moment `hal` input is handled: asking wouldn't help.
        Standing::Declined(_) | Standing::Driven => t::CapabilityState::Declined,
        Standing::Undeclared | Standing::NoSource => t::CapabilityState::Unavailable,
    }
}

/// Check `capability` for the calling plugin: its manifest must ask for it
/// and the user must have allowed it. `doing` finishes "allow this plugin
/// to …" in the errors. With `ask`, the first use puts the question to the
/// user. Plugins built before `host.capability` match "Waiting for the
/// user" and "declined" in the errors, so keep those words.
pub fn gate(host: &mut HostState, capability: &str, doing: &str, ask: bool) -> Result<(), String> {
    // A worker can't see the app (or ask): what its plugin could do when it
    // posted holds.
    if let Some(worker) = &host.worker {
        return worker.gate(capability, doing);
    }
    // Runs on every process and file call: work out the name for `hal
    // grant` only for the errors.
    let standing = standing(host, capability);
    // A phone's tap (and what it set off) never asks: nobody may be at the
    // Mac to answer, and the phone can't grant. Refused as declined, so
    // plugins that read the words treat it so, and the phone is told why.
    if let (Standing::Unanswered(grantee) | Standing::Declined(grantee), Some(origin)) =
        (&standing, crate::plugins::registry::phone_origin())
    {
        // A computer's view: the plugin runs on this computer, which may
        // not be a Mac (a Linux server). A phone's words stay as they were.
        let computer = crate::plugins::registry::mount_context().is_some();
        let name = name_for_hal(host, grantee);
        if ask {
            let there = if computer { "that" } else { "the" };
            // A headless server has no window to allow it in: its terminal does.
            let how = if crate::headless() {
                format!(" with `hal grant {name} {capability}` in its terminal")
            } else {
                String::new()
            };
            let reason = format!(
                "The plugin needs to be allowed to {doing}: allow it on {there} computer{how} first."
            );
            crate::remote::views::capability_refused(
                origin,
                &host.plugin_id,
                capability,
                &reason,
                host.app(),
            );
        }
        return Err(if computer {
            format!(
                "The user declined to let this plugin {doing} from another computer: it must \
                 be allowed on the computer running the plugin first (`hal grant {name} {capability}`)."
            )
        } else {
            format!(
                "The user declined to let this plugin {doing} from the phone: it must be allowed \
                 on the computer first (`hal grant {name} {capability}`)."
            )
        });
    }
    match standing {
        Standing::Allowed => Ok(()),
        Standing::Undeclared => Err(format!(
            "This needs the \"{capability}\" capability: add `.capability(\"{capability}\")` to your manifest."
        )),
        Standing::NoSource => Err(format!(
            "This plugin can't {doing}: the app doesn't know where it was loaded from."
        )),
        Standing::Declined(grantee) => Err(format!(
            "The user declined to let this plugin {doing}. They can allow it with `hal grant {} {capability}`.",
            name_for_hal(host, &grantee)
        )),
        Standing::Unanswered(grantee) => {
            let name = name_for_hal(host, &grantee);
            if ask {
                host.effects.push(Effect::RequestCapability(grantee, capability.into()));
            }
            Err(format!(
                "Waiting for the user to allow this plugin to {doing}. Try again after the next \
                 `plugins-changed` event (or `hal grant {name} {capability}`)."
            ))
        }
        Standing::Driven => Err(crate::plugins::drive::refusal(doing)),
    }
}

/// What to give `hal grant` for the calling plugin: its id, unless that
/// names another plugin (one copying a built-in's id), then its crate name.
fn name_for_hal(host: &HostState, grantee: &Grantee) -> String {
    let id = &host.plugin_id;
    let ours = |name: &str| grantee_named(name, host.app()).as_ref() == Some(grantee);
    match &host.source {
        Some((_, key)) if !ours(id) && ours(key) => key.clone(),
        _ => id.clone(),
    }
}

/// Whether the plugin `id`, loaded from `origin` under crate `key`, is a
/// built-in or the user's copy of one (a plugin in their folder with a
/// built-in's crate name and id, which is what Customize makes): those may
/// drive threads without being asked. Not a project plugin, nor any other
/// plugin of the user's: those are code from elsewhere, and a project's
/// plugins are whatever its repository holds. Decided from where the
/// calling instance came from, never from the id alone: a project plugin
/// can declare `hal.composer` too. The manifest doesn't have to ask either,
/// so copies customized before "threads" existed keep working.
pub fn trusted_builtin(id: &str, origin: Origin, key: &str, cx: &App) -> bool {
    cx.try_global::<PluginRegistry>().is_some_and(|registry| {
        matches!(grantee(id, origin, key, registry), Some(Grantee::Builtin(_)))
    })
}

/// Whether the plugin serving `id` now has `capability` as a built-in's
/// own right, without asking (for `hal status`; see [`builtins_have`]).
pub fn active_builtin_has(id: &str, capability: &str, cx: &App) -> bool {
    let (Some(registry), Some(config)) =
        (cx.try_global::<PluginRegistry>(), cx.try_global::<UiConfig>())
    else {
        return false;
    };
    registry.active(id, config).is_some_and(|entry| {
        trusted_builtin(id, entry.origin, &entry.key, cx)
            && builtins_have(capability, shipped_capabilities(&entry.key, cx))
    })
}

/// A project's plugins by crate name, each with the capabilities its source
/// asks for ([`crate::plugins::manager::declared_capabilities`]).
pub type ProjectPlugins = Vec<(String, Vec<String>)>;

/// A question waiting for the user.
#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// May a plugin have these capabilities?
    Plugin {
        /// The plugin's id.
        id: String,
        /// The plugin's display name.
        name: String,
        /// Who the answer is for.
        grantee: Grantee,
        /// Where the plugin comes from ([`Grantee::describe`]).
        from: String,
        /// What it asks for: the one it tried to use first, then the rest
        /// of its manifest's unanswered ones.
        capabilities: Vec<String>,
    },
    /// May the project in `folder` load its plugins ([`TRUST`]), and have
    /// what they ask for?
    Project { folder: String, plugins: ProjectPlugins },
    /// May the app write its log to disk for `minutes` (`hal log --disk`)?
    DiskLog { minutes: u32 },
}

/// A question on the card, with the id that answers it from a paired
/// device ([`answer_pending`]): a new one for each question asked, and
/// again whenever the question grows, never reused while the app runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub id: u64,
    pub question: Question,
}

/// Questions waiting to be answered, oldest first. The root shows the first.
#[derive(Default)]
pub struct PendingApprovals(pub Vec<Pending>);

impl Global for PendingApprovals {}

impl PendingApprovals {
    /// The questions, oldest first.
    pub fn questions(&self) -> impl Iterator<Item = &Question> {
        self.0.iter().map(|p| &p.question)
    }
}

/// The user's answer for `grantee` and `capability`: None if not asked yet.
pub fn is_allowed(grantee: &Grantee, capability: &str, cx: &App) -> Option<bool> {
    if grant_all() {
        return Some(true);
    }
    cx.try_global::<UiConfig>()?.grants.get(&grantee.config_key())?.get(capability).copied()
}

/// What the Plugins panel shows for `grantee`, whose manifest declares
/// `declared` (`plugin-status.capabilities`): each of [`ASKED`] it declares,
/// in that order, except a built-in's own rights ([`builtins_have`]: what
/// the shipped built-in declares, so only a copy's additions show).
pub fn capability_states(
    grantee: &Grantee,
    declared: &[String],
    cx: &App,
) -> Vec<t::PluginCapability> {
    let shipped = match grantee {
        Grantee::Builtin(key) => Some(shipped_capabilities(key, cx)),
        _ => None,
    };
    ASKED
        .into_iter()
        .filter(|c| declared.iter().any(|d| d == c))
        .filter(|c| !shipped.is_some_and(|shipped| builtins_have(c, shipped)))
        .map(|c| t::PluginCapability {
            name: c.to_owned(),
            state: match is_allowed(grantee, c, cx) {
                Some(true) => t::CapabilityState::Allowed,
                Some(false) => t::CapabilityState::Declined,
                None if is_pending(grantee, c, cx) => t::CapabilityState::Waiting,
                None => t::CapabilityState::Unasked,
            },
        })
        .collect()
}

/// Whether the user is being asked about `grantee` right now.
pub fn is_pending(grantee: &Grantee, capability: &str, cx: &App) -> bool {
    cx.try_global::<PendingApprovals>().is_some_and(|p| {
        p.questions().any(|q| {
            matches!(q, Question::Plugin { grantee: g, capabilities, .. }
                if g == grantee && capabilities.iter().any(|c| c == capability))
        })
    })
}

/// The loaded plugins a grant to `grantee` covers (a built-in and its copy).
fn entries_of<'a>(
    grantee: &'a Grantee,
    registry: &'a PluginRegistry,
) -> impl Iterator<Item = &'a PluginEntry> {
    registry.entries.iter().filter(move |e| grantee_of(e, registry).as_ref() == Some(grantee))
}

/// Record the user's answer (from the card or `hal`). Declining stops the
/// plugin's processes. Every plugin hears `plugins-changed`, so one waiting
/// for approval can retry.
pub fn grant(grantee: &Grantee, capability: &str, allow: bool, cx: &mut App) {
    grant_each(grantee, &[capability.to_owned()], allow, cx);
}

/// [`grant`] for several capabilities at once (one card's answer).
fn grant_each(grantee: &Grantee, capabilities: &[String], allow: bool, cx: &mut App) {
    let key = grantee.config_key();
    config::update(cx, |c| {
        let grants = c.grants.entry(key.clone()).or_default();
        for capability in capabilities {
            grants.insert(capability.clone(), allow);
        }
    });
    log!(
        "[processes] {key}: “{}” {}",
        capabilities.join("”, “"),
        if allow { "allowed" } else { "declined" }
    );
    if !allow {
        // Processes and open files are kept by plugin id.
        let mut ids: Vec<String> = cx
            .try_global::<PluginRegistry>()
            .map(|r| entries_of(grantee, r).filter_map(|e| e.id().map(str::to_owned)).collect())
            .unwrap_or_default();
        ids.sort();
        ids.dedup();
        let declined = |name: &str| capabilities.iter().any(|c| c == name);
        for id in ids {
            if declined(CAPABILITY) {
                super::kill_plugin(&id);
            }
            if declined(crate::textfiles::CAPABILITY) {
                crate::textfiles::close_plugin(&id);
                crate::plugins::fs::unwatch_plugin(&id, cx);
            }
            if declined(LOCAL_NETWORK) {
                crate::http::close_plugin(&id);
            }
        }
    }
    settle(cx);
}

/// Take what's been answered off the card (a question about several
/// capabilities may have had some answered with `hal grant`), and tell every
/// plugin.
fn settle(cx: &mut App) {
    if let Some(pending) = cx.try_global::<PendingApprovals>() {
        let mut questions = pending.0.clone();
        for pending in &mut questions {
            if let Question::Plugin { grantee, capabilities, .. } = &mut pending.question {
                capabilities.retain(|c| is_allowed(grantee, c, cx).is_none());
            }
        }
        questions.retain(|p| match &p.question {
            Question::Plugin { capabilities, .. } => !capabilities.is_empty(),
            Question::Project { folder, .. } => project_trust(folder, cx).is_none(),
            Question::DiskLog { .. } => true,
        });
        if questions != pending.0 {
            cx.global_mut::<PendingApprovals>().0 = questions;
        }
    }
    plugins::broadcast(t::HostEvent::PluginsChanged, cx);
}

/// Ask the user (once) whether `grantee`, serving plugin `id`, may have
/// `capability`, and on the same card about the rest of what its manifest
/// asks for that hasn't been answered.
pub fn request_approval(grantee: Grantee, id: &str, capability: &str, cx: &mut App) {
    if is_allowed(&grantee, capability, cx).is_some() || is_pending(&grantee, capability, cx) {
        return;
    }
    // A card about this plugin is up already: add this to it.
    // A new id for it: an answer to the card as it was (from a paired
    // device that hasn't heard yet) mustn't allow what it didn't show.
    if let Some(pending) = cx
        .default_global::<PendingApprovals>()
        .0
        .iter_mut()
        .find(|p| matches!(&p.question, Question::Plugin { grantee: g, .. } if g == &grantee))
        && let Question::Plugin { capabilities, .. } = &mut pending.question
    {
        capabilities.push(capability.to_owned());
        pending.id = next_pending_id();
        cx.refresh_windows();
        return;
    }
    let registry = cx.try_global::<PluginRegistry>();
    let manifest = registry.and_then(|r| entries_of(&grantee, r).find_map(|e| e.manifest.as_ref()));
    let name = manifest.map_or_else(|| id.to_owned(), |m| m.name.clone());
    let declared = manifest.map(|m| m.capabilities.as_slice()).unwrap_or_default();
    let shipped = match &grantee {
        Grantee::Builtin(key) => Some(shipped_capabilities(key, cx)),
        _ => None,
    };
    let mut capabilities = vec![capability.to_owned()];
    for other in declared {
        if ASKED.contains(&other.as_str())
            && !capabilities.contains(other)
            && !shipped.is_some_and(|shipped| builtins_have(other, shipped))
            && is_allowed(&grantee, other, cx).is_none()
        {
            capabilities.push(other.clone());
        }
    }
    let from = registry.map(|r| grantee.describe(r)).unwrap_or_default();
    log!(
        "[processes] asking the user whether {id} ({}) may use “{}”",
        grantee.config_key(),
        capabilities.join("”, “")
    );
    ask(Question::Plugin { id: id.to_owned(), name, grantee, from, capabilities }, cx);
}

/// A new [`Pending::id`].
fn next_pending_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn ask(question: Question, cx: &mut App) {
    let id = next_pending_id();
    cx.default_global::<PendingApprovals>().0.push(Pending { id, question });
    cx.refresh_windows();
}

// ---- Trusting a project's plugins ------------------------------------------------

/// Whether the user trusts the plugins of the project in `folder`: None if not asked yet.
pub fn project_trust(folder: &str, cx: &App) -> Option<bool> {
    if grant_all() {
        return Some(true);
    }
    cx.try_global::<UiConfig>()?.capabilities.get(folder)?.get(TRUST).copied()
}

/// Every project the user has answered [`project_trust`] for
/// (`host.project-trusts`), by folder.
pub fn project_trusts(cx: &App) -> Vec<t::ProjectTrust> {
    let Some(config) = cx.try_global::<UiConfig>() else {
        return Vec::new();
    };
    config
        .capabilities
        .iter()
        .filter_map(|(folder, answers)| {
            let trusted = *answers.get(TRUST)?;
            Some(t::ProjectTrust { folder: folder.clone(), trusted })
        })
        .collect()
}

/// Whether the user is being asked to trust the project in `folder` right now.
pub fn is_project_pending(folder: &str, cx: &App) -> bool {
    cx.try_global::<PendingApprovals>().is_some_and(|p| {
        p.questions().any(|q| matches!(q, Question::Project { folder: f, .. } if f == folder))
    })
}

/// Ask the user (once) whether to load the plugins of the project in
/// `folder`: each by crate name, with the capabilities it asks for.
pub fn request_project_trust(folder: &str, plugins: ProjectPlugins, cx: &mut App) {
    if project_trust(folder, cx).is_some() || is_project_pending(folder, cx) {
        return;
    }
    log!("[processes] asking the user whether to load {folder}'s plugins");
    ask(Question::Project { folder: folder.to_owned(), plugins }, cx);
}

/// Record whether the user trusts the project in `folder`. Trusting it
/// while its card is up allows what the card listed too, except what was
/// answered before.
pub fn set_project_trust(folder: &str, allow: bool, cx: &mut App) {
    let listed: ProjectPlugins = cx
        .try_global::<PendingApprovals>()
        .and_then(|p| {
            p.questions().find_map(|q| match q {
                Question::Project { folder: f, plugins } if f == folder => Some(plugins.clone()),
                _ => None,
            })
        })
        .unwrap_or_default();
    let root = PathBuf::from(folder);
    config::update(cx, |c| {
        c.capabilities.entry(folder.to_owned()).or_default().insert(TRUST.to_owned(), allow);
        if allow {
            for (key, capabilities) in &listed {
                let grants = c
                    .grants
                    .entry(Grantee::Project(root.clone(), key.clone()).config_key())
                    .or_default();
                for capability in capabilities {
                    grants.entry(capability.clone()).or_insert(true);
                }
            }
        }
    });
    log!("[processes] {folder}: plugins {}", if allow { "trusted" } else { "not trusted" });
    settle(cx);
}

/// Answer a question on the card.
pub fn answer(question: &Question, allow: bool, cx: &mut App) {
    match question {
        Question::Plugin { grantee, capabilities, .. } => {
            grant_each(grantee, capabilities, allow, cx)
        }
        Question::Project { folder, .. } => set_project_trust(folder, allow, cx),
        Question::DiskLog { minutes } => answer_disk_log(*minutes, allow, cx),
    }
}

/// Answer question `id` from a paired device: only while it's still up,
/// so an answer to a card that was answered elsewhere since (in the
/// window, on another device) or went away does nothing.
pub fn answer_pending(id: u64, allow: bool, cx: &mut App) -> Result<(), String> {
    let question = cx
        .try_global::<PendingApprovals>()
        .and_then(|p| p.0.iter().find(|p| p.id == id))
        .map(|p| p.question.clone())
        .ok_or("That question isn't waiting any more: it was answered already, or went away.")?;
    answer(&question, allow, cx);
    Ok(())
}

// ---- Writing the log to disk ------------------------------------------------------

/// Ask the user whether the app may write its log to disk for `minutes`
/// (see [`crate::log::set_disk`]). One question at a time: asking again while
/// it's up changes nothing.
pub fn request_disk_log(minutes: u32, cx: &mut App) {
    if is_disk_log_pending(cx) {
        return;
    }
    log!("[log] asking the user whether to write the log to disk for {minutes} min");
    ask(Question::DiskLog { minutes }, cx);
}

/// Whether the user is being asked about writing the log to disk.
pub fn is_disk_log_pending(cx: &App) -> bool {
    cx.try_global::<PendingApprovals>()
        .is_some_and(|p| p.questions().any(|q| matches!(q, Question::DiskLog { .. })))
}

fn answer_disk_log(minutes: u32, allow: bool, cx: &mut App) {
    cx.default_global::<PendingApprovals>()
        .0
        .retain(|p| !matches!(p.question, Question::DiskLog { .. }));
    if allow {
        crate::log::set_disk(minutes);
        crate::plugins::log_to_disk_changed(cx);
    } else {
        log!("[log] the user didn't allow writing the log to disk");
    }
    cx.refresh_windows();
}

// ---- Grants from before they were keyed by where the plugin came from -------------
//
// Older `ui.json` files keep grants in `capabilities` under the plugin's
// manifest id. Each loading plugin takes over the answers for its id (before
// its `init` runs, which may already need them), if it can be what they were
// given to (see [`legacy_grantee`]). Never a project's plugin: that's the one
// that could have copied the id. After the first round of loading the old
// entries are dropped, so a plugin that turns up later with a remembered id
// gets nothing; one that couldn't load that first time is asked again.

/// Who takes over the old answers for `id` when the plugin from
/// `origin`/`key` loads, if anyone: a built-in or the user's copy of one;
/// another plugin of the user's only if every built-in has loaded and none
/// has that id (one that hasn't may be the id's owner: then nobody takes
/// them, and the user is asked again); never a project's plugin.
fn legacy_grantee(
    id: &str,
    origin: Origin,
    key: &str,
    registry: &PluginRegistry,
) -> Option<Grantee> {
    match grantee(id, origin, key, registry)? {
        builtin @ Grantee::Builtin(_) => Some(builtin),
        user @ Grantee::User(_) => {
            let mut builtins = registry.entries.iter().filter(|e| e.origin == Origin::Builtin);
            builtins.all(|b| b.id().is_some_and(|theirs| theirs != id)).then_some(user)
        }
        Grantee::Project(..) => None,
    }
}

/// Carry the old answers for `id` over to the plugin loading from `origin`/`key`.
pub fn adopt_legacy(id: &str, origin: Origin, key: &str, cx: &mut App) {
    let Some(registry) = cx.try_global::<PluginRegistry>() else {
        return;
    };
    let Some(old) = cx.try_global::<UiConfig>().and_then(|c| c.capabilities.get(id)) else {
        return;
    };
    let old: Vec<(String, bool)> =
        old.iter().filter(|(c, _)| *c != TRUST).map(|(c, a)| (c.clone(), *a)).collect();
    if old.is_empty() {
        return;
    }
    let Some(grantee) = legacy_grantee(id, origin, key, registry) else {
        return;
    };
    let config_key = grantee.config_key();
    let have = cx.global::<UiConfig>().grants.get(&config_key);
    #[expect(
        clippy::needless_collect,
        reason = "`missing` is used after the check, in `config::update`, once `have`'s borrow of `cx` ends"
    )]
    let missing: Vec<(String, bool)> =
        old.into_iter().filter(|(c, _)| have.is_none_or(|have| !have.contains_key(c))).collect();
    if missing.is_empty() {
        return;
    }
    log!("[processes] {config_key} takes over what {id} was allowed before");
    config::update(cx, |c| c.grants.entry(config_key).or_default().extend(missing));
}

/// Forget the old answers: every plugin that could take them over has loaded.
pub fn drop_legacy(cx: &mut App) {
    let Some(config) = cx.try_global::<UiConfig>() else {
        return;
    };
    if !config.capabilities.values().any(|caps| caps.keys().any(|c| c != TRUST)) {
        return;
    }
    config::update(cx, |c| {
        for caps in c.capabilities.values_mut() {
            caps.retain(|capability, _| capability == TRUST);
        }
        c.capabilities.retain(|_, caps| !caps.is_empty());
    });
    log!(
        "[processes] dropped grants kept by plugin id (they're kept by where a plugin came from now)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::registry::tests::{entry, registry};

    #[test]
    fn hal_input_withholds_builtins_rights_but_web_and_local_network() {
        // The user's own input: every right built-ins have.
        for capability in [THREADS, WEB, LOCAL_NETWORK, CAPABILITY] {
            assert!(!builtin_right_withheld(capability, false));
        }
        // `hal` input: no driving threads, no provider processes; pages
        // still open, local servers still answer.
        assert!(builtin_right_withheld(THREADS, true));
        assert!(builtin_right_withheld(CAPABILITY, true));
        assert!(!builtin_right_withheld(WEB, true));
        assert!(!builtin_right_withheld(LOCAL_NETWORK, true));
    }

    #[test]
    fn builtins_have_what_they_ship_declaring() {
        let shipped = [crate::textfiles::CAPABILITY.to_owned(), CAPABILITY.to_owned()];
        assert!(builtins_have(crate::textfiles::CAPABILITY, &shipped));
        assert!(builtins_have(CAPABILITY, &shipped));
        assert!(!builtins_have(crate::plugins::fs::WRITE, &shipped), "nothing undeclared");
        for always in [THREADS, WEB, LOCAL_NETWORK] {
            assert!(builtins_have(always, &[]), "{always} even undeclared");
        }
    }

    #[test]
    fn grants_belong_to_where_a_plugin_came_from_not_its_id() {
        let r = registry(vec![
            entry("files", Origin::Builtin, "hal.files"),
            entry("terminal", Origin::Builtin, "hal.terminal"),
            entry("files", Origin::User, "hal.files"),
            entry("terminal", Origin::User, "user.terminal"),
            entry("mine", Origin::User, "hal.files"),
            entry("evil", Origin::Project, "hal.files"),
        ]);
        let of = |i: usize| grantee_of(&r.entries[i], &r);
        let builtin = Some(Grantee::Builtin("files".into()));
        assert_eq!(of(0), builtin);
        assert_eq!(of(2), builtin, "the user's copy shares the built-in's grants");
        assert_eq!(of(3), Some(Grantee::User("terminal".into())), "a look-alike doesn't");
        assert_eq!(
            of(4),
            Some(Grantee::User("mine".into())),
            "nor does another crate declaring the id"
        );
        assert_eq!(of(5), Some(Grantee::Project("/repo".into(), "evil".into())));
        let keys: Vec<String> = (0..6).filter_map(of).map(|g| g.config_key()).collect();
        assert_eq!(
            keys,
            [
                "builtin:files",
                "builtin:terminal",
                "builtin:files",
                "user:terminal",
                "user:mine",
                "project:evil@/repo"
            ]
        );
        assert_eq!(
            grantee("x", Origin::Project, "gone", &r),
            None,
            "an unknown project plugin is nobody"
        );
    }

    #[test]
    fn a_phones_tap_is_refused_what_isnt_granted_and_asks_nobody() {
        use crate::plugins::registry::{PhoneOrigin, RemoteOrigin, as_remote};
        let mut tasks = entry("tasks", Origin::Project, "hal.tasks");
        if let Some(m) = tasks.manifest.as_mut() {
            m.capabilities = vec![THREADS.to_owned()];
        }
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            cx.set_global(registry(vec![tasks]));
            let sent = crate::remote::views::test_connection(1, cx);
            let mut host = HostState::new(Default::default(), cx as *mut App, None);
            host.plugin_id = "hal.tasks".into();
            host.source = Some((Origin::Project, "tasks".into()));
            host.capabilities = vec![THREADS.to_owned()];
            let origin =
                || Some(RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 4 }, mount: None });
            let refused = as_remote(origin(), || gate(&mut host, THREADS, "start threads", true));
            let refused = refused.unwrap_err();
            assert!(refused.contains("declined") && refused.contains("phone"), "{refused}");
            // A computer's view is told about this computer, not "the Mac".
            let mount = crate::plugins::registry::MountContext {
                view_id: 1,
                ..crate::plugins::registry::MountContext::default()
            };
            let desktop =
                Some(RemoteOrigin { origin: PhoneOrigin { conn: 1, view: 4 }, mount: Some(mount) });
            let refused = as_remote(desktop, || gate(&mut host, THREADS, "start threads", false));
            let refused = refused.unwrap_err();
            assert!(refused.contains("another computer") && !refused.contains("Mac"), "{refused}");
            assert!(host.effects.is_empty(), "nothing asked: {:?}", host.effects);
            assert_eq!(as_remote(origin(), || state(&host, THREADS)), t::CapabilityState::Declined);
            // Told once, even if the plugin tries again at once.
            as_remote(origin(), || gate(&mut host, THREADS, "start threads", true)).unwrap_err();
            let sent = sent();
            let told: Vec<&String> =
                sent.iter().filter(|m| m.contains("capability_refused")).collect();
            assert_eq!(told.len(), 1, "{sent:?}");
            assert!(
                told[0].contains(r#""view":4"#) && told[0].contains(r#""capability":"threads""#)
            );
            // On the Mac it's asked, as before.
            let waiting = gate(&mut host, THREADS, "start threads", true).unwrap_err();
            assert!(waiting.contains("Waiting for the user"), "{waiting}");
            assert!(matches!(&host.effects[..], [Effect::RequestCapability(..)]));
        });
    }

    /// The questions up after `requests` (index into `plugins`, capability),
    /// each plugin's manifest declaring the capabilities it's paired with,
    /// and nothing answered yet: (grant key, capabilities asked) per card.
    fn questions_after(
        plugins: Vec<(PluginEntry, &[&str])>,
        requests: &[(usize, &str)],
    ) -> Vec<(String, Vec<String>)> {
        let entries: Vec<PluginEntry> = plugins
            .into_iter()
            .map(|(mut e, declared)| {
                if let Some(m) = e.manifest.as_mut() {
                    m.capabilities = declared.iter().map(|c| (*c).to_owned()).collect();
                }
                e
            })
            .collect();
        let r = registry(entries);
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            let grantees: Vec<Grantee> =
                r.entries.iter().filter_map(|e| grantee_of(e, &r)).collect();
            let ids: Vec<String> =
                r.entries.iter().filter_map(|e| e.id().map(str::to_owned)).collect();
            cx.set_global(r);
            for &(i, capability) in requests {
                request_approval(grantees[i].clone(), &ids[i], capability, cx);
            }
            cx.global::<PendingApprovals>()
                .questions()
                .map(|q| match q {
                    Question::Plugin { grantee, capabilities, .. } => {
                        (grantee.config_key(), capabilities.clone())
                    }
                    Question::Project { folder, .. } => (folder.clone(), Vec::new()),
                    Question::DiskLog { .. } => ("disk log".into(), Vec::new()),
                })
                .collect()
        })
    }

    #[test]
    fn a_card_that_grows_gets_a_new_id_and_the_old_answer_does_nothing() {
        let mut tasks = entry("tasks", Origin::Project, "hal.tasks");
        if let Some(m) = tasks.manifest.as_mut() {
            m.capabilities = vec!["read-files".to_owned()];
        }
        let r = registry(vec![tasks]);
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(UiConfig::default());
            let grantee = grantee_of(&r.entries[0], &r).unwrap();
            cx.set_global(r);
            let id = |cx: &App| cx.global::<PendingApprovals>().0[0].id;
            request_approval(grantee.clone(), "hal.tasks", "read-files", cx);
            let shown = id(cx);
            // A paired desktop shows the card; the plugin asks for more.
            request_approval(grantee.clone(), "hal.tasks", "write-files", cx);
            assert_eq!(cx.global::<PendingApprovals>().0.len(), 1, "the same card");
            assert_ne!(id(cx), shown, "with a new id");
            // Allow on the card as the desktop showed it: refused, nothing granted.
            assert!(answer_pending(shown, true, cx).is_err());
            assert_eq!(is_allowed(&grantee, "read-files", cx), None);
            assert_eq!(is_allowed(&grantee, "write-files", cx), None);
        });
    }

    #[test]
    fn a_plugin_is_asked_about_everything_it_declares_at_once() {
        let questions = questions_after(
            vec![(
                entry("tasks", Origin::Project, "hal.tasks"),
                &["importer", "write-files", "read-files", "threads"],
            )],
            &[(0, "read-files"), (0, "write-files"), (0, "threads")],
        );
        assert_eq!(
            questions,
            [(
                "project:tasks@/repo".to_owned(),
                vec!["read-files".to_owned(), "write-files".to_owned(), "threads".to_owned()]
            )],
            "one card: what it used first, then the rest it declares, not roles like importer"
        );
    }

    #[test]
    fn built_ins_are_not_asked_about_what_they_have_anyway() {
        // Only the user's copies get asked, about what they declare beyond
        // what the built-in ships with.
        let questions = questions_after(
            vec![
                (entry("files", Origin::Builtin, "hal.files"), &["read-files", "process"]),
                (
                    entry("files", Origin::User, "hal.files"),
                    &["read-files", "process", "write-files", "threads"],
                ),
            ],
            &[(1, "write-files")],
        );
        assert_eq!(questions, [("builtin:files".to_owned(), vec!["write-files".to_owned()])]);
    }

    #[test]
    fn the_plugins_panel_lists_what_the_user_decides() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut config = UiConfig::default();
            config.grants.insert("user:notes".into(), [(CAPABILITY.to_owned(), true)].into());
            config.grants.insert(
                "builtin:browser".into(),
                [(crate::plugins::fs::WRITE.to_owned(), false)].into(),
            );
            cx.set_global(config);
            // The browser ships declaring "web" and "read-files".
            let mut shipped = entry("browser", Origin::Builtin, "hal.browser");
            if let Some(m) = shipped.manifest.as_mut() {
                m.capabilities = vec!["web".into(), "read-files".into()];
            }
            cx.set_global(registry(vec![shipped]));
            let states =
                |grantee: Grantee, declared: &[&str]| -> Vec<(String, t::CapabilityState)> {
                    let declared: Vec<String> = declared.iter().map(|c| (*c).to_owned()).collect();
                    capability_states(&grantee, &declared, cx)
                        .into_iter()
                        .map(|c| (c.name, c.state))
                        .collect()
                };
            use t::CapabilityState::{Allowed, Declined, Unasked};
            assert_eq!(
                states(Grantee::User("notes".into()), &["threads", "importer", "web", "process"]),
                [("process".into(), Allowed), ("threads".into(), Unasked), ("web".into(), Unasked)],
                "in a fixed order, roles left out"
            );
            assert_eq!(
                states(
                    Grantee::Builtin("browser".into()),
                    &["web", "threads", "read-files", "write-files"]
                ),
                [("write-files".into(), Declined)],
                "only what the user's copy adds to the shipped built-in is the user's to decide"
            );
        });
    }

    #[test]
    fn projects_listed_are_those_answered() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            let mut config = UiConfig::default();
            config.capabilities.insert("/yes".into(), [(TRUST.to_owned(), true)].into());
            config.capabilities.insert("/no".into(), [(TRUST.to_owned(), false)].into());
            // An old file's grants by plugin id, not a project.
            config.capabilities.insert("hal.files".into(), [(CAPABILITY.to_owned(), true)].into());
            cx.set_global(config);
            let listed: Vec<(String, bool)> =
                project_trusts(cx).into_iter().map(|p| (p.folder, p.trusted)).collect();
            assert_eq!(listed, [("/no".to_owned(), false), ("/yes".to_owned(), true)]);
        });
    }

    #[test]
    fn old_grants_go_to_what_they_could_have_been_given_to() {
        let r = registry(vec![
            entry("files", Origin::Builtin, "hal.files"),
            entry("terminal", Origin::Builtin, "hal.terminal"),
            entry("files", Origin::User, "hal.files"),
            entry("terminal", Origin::User, "user.terminal"),
            entry("todo", Origin::User, "me.todo"),
            entry("mine", Origin::User, "hal.files"),
            entry("evil", Origin::Project, "hal.files"),
            entry("tool", Origin::Project, "me.tool"),
        ]);
        let legacy = |id, origin, key| legacy_grantee(id, origin, key, &r);
        let builtin = Some(Grantee::Builtin("files".into()));
        assert_eq!(legacy("hal.files", Origin::Builtin, "files"), builtin);
        assert_eq!(legacy("hal.files", Origin::User, "files"), builtin, "the user's copy");
        assert_eq!(
            legacy("user.terminal", Origin::User, "terminal"),
            Some(Grantee::User("terminal".into()))
        );
        assert_eq!(legacy("me.todo", Origin::User, "todo"), Some(Grantee::User("todo".into())));
        assert_eq!(
            legacy("hal.files", Origin::User, "mine"),
            None,
            "a built-in's id is the built-in's"
        );
        assert_eq!(legacy("hal.files", Origin::Project, "evil"), None);
        assert_eq!(
            legacy("me.tool", Origin::Project, "tool"),
            None,
            "projects never take old grants"
        );

        // A built-in that hasn't loaded (it didn't build) may own any id.
        let mut r = r;
        r.entries[0].manifest = None;
        let legacy = |id, origin, key| legacy_grantee(id, origin, key, &r);
        assert_eq!(legacy("hal.files", Origin::User, "mine"), None);
        assert_eq!(legacy("hal.files", Origin::User, "files"), None, "can't tell it's the copy");
        assert_eq!(legacy("me.todo", Origin::User, "todo"), None, "asked again instead");
        assert_eq!(
            legacy("hal.terminal", Origin::Builtin, "terminal"),
            Some(Grantee::Builtin("terminal".into())),
            "other built-ins are unaffected"
        );
    }
}
