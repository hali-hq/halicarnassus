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
//! "threads" (driving Claude threads: sending, answering prompts, full
//! access) and "web" (opening web pages) are the exceptions: built-ins, and
//! the user's own copies of them, have them without asking (see
//! [`trusted_builtin`]). The composer, the conversation and the browser can't
//! work without them, and they are the app's own UI; asking would only teach
//! the user to click Allow.
//!
//! The question is an in-app card the window root draws (src/plugins/root.rs)
//! the first time the plugin tries to spawn: not a native sheet, which would
//! block quitting while open and can't be dismissed when the answer arrives
//! another way. `hal grant <id>` / `hal revoke <id>` answer it too, and
//! `HAL_GRANT_ALL=1` allows everything (scripted tests).
//!
//! Trusting a project's plugins ([`TRUST`](crate::plugins::manager::TRUST))
//! goes through the same card, but is kept by the project's folder in
//! `UiConfig::capabilities` (see [`project_trust`]).

use std::path::PathBuf;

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

fn grant_all() -> bool {
    std::env::var("HAL_GRANT_ALL").is_ok_and(|v| v == "1")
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
            let entry = registry
                .entries
                .iter()
                .find(|e| e.origin == origin && e.key == key)?;
            Some(Grantee::Project(
                entry.project_root()?.to_owned(),
                key.to_owned(),
            ))
        }
    }
}

/// [`grantee`] for a registry entry. One of the user's that hasn't loaded
/// (so its id is unknown) can't be told to be a built-in's copy: it's
/// taken for a plugin of its own.
pub fn grantee_of(entry: &PluginEntry, registry: &PluginRegistry) -> Option<Grantee> {
    grantee(
        entry.id().unwrap_or_default(),
        entry.origin,
        &entry.key,
        registry,
    )
}

/// [`grantee`] for the calling instance.
fn grantee_of_host(host: &HostState) -> Option<Grantee> {
    let (origin, key) = host.source.as_ref()?;
    grantee(
        &host.plugin_id,
        *origin,
        key,
        host.app().try_global::<PluginRegistry>()?,
    )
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
}

fn standing(host: &HostState, capability: &str) -> Standing {
    // Built-in agent providers run their agent CLI as the app runs Claude
    // Code: asking first would hold up every thread.
    let provider = capability == CAPABILITY && host.capabilities.iter().any(|c| c == crate::agent::plugins::CAPABILITY);
    if (capability == THREADS || capability == WEB || provider)
        && let Some((origin, key)) = &host.source
        && trusted_builtin(&host.plugin_id, *origin, key, host.app())
    {
        return Standing::Allowed;
    }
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
        Standing::Declined(_) => t::CapabilityState::Declined,
        Standing::Undeclared | Standing::NoSource => t::CapabilityState::Unavailable,
    }
}

/// Check `capability` for the calling plugin: its manifest must ask for it
/// and the user must have allowed it. `doing` finishes "allow this plugin
/// to …" in the errors. With `ask`, the first use puts the question to the
/// user. Plugins built before `host.capability` match "Waiting for the
/// user" and "declined" in the errors, so keep those words.
pub fn gate(host: &mut HostState, capability: &str, doing: &str, ask: bool) -> Result<(), String> {
    // Runs on every process and file call: work out the name for `hal
    // grant` only for the errors.
    match standing(host, capability) {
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
                host.effects
                    .push(Effect::RequestCapability(grantee, capability.into()));
            }
            Err(format!(
                "Waiting for the user to allow this plugin to {doing}. Try again after the next \
                 `plugins-changed` event (or `hal grant {name} {capability}`)."
            ))
        }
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
        matches!(
            grantee(id, origin, key, registry),
            Some(Grantee::Builtin(_))
        )
    })
}

/// [`trusted_builtin`] for the plugin serving `id` now (for `hal status`).
pub fn active_is_trusted_builtin(id: &str, cx: &App) -> bool {
    let (Some(registry), Some(config)) = (cx.try_global::<PluginRegistry>(), cx.try_global::<UiConfig>()) else {
        return false;
    };
    registry
        .active(id, config)
        .is_some_and(|entry| trusted_builtin(id, entry.origin, &entry.key, cx))
}

/// A question waiting for the user.
#[derive(Clone, PartialEq)]
pub struct Question {
    /// The plugin's id, or the project's folder for [`TRUST`].
    pub plugin: String,
    /// The plugin's display name.
    pub name: String,
    pub capability: String,
    /// Who the answer is for; None for [`TRUST`] (kept by `plugin`, the folder).
    pub grantee: Option<Grantee>,
    /// Where the plugin comes from ([`Grantee::describe`]); empty for [`TRUST`].
    pub from: String,
}

/// Questions waiting to be answered, oldest first. The root shows the first.
#[derive(Default)]
pub struct PendingApprovals(pub Vec<Question>);

impl Global for PendingApprovals {}

/// The user's answer for `grantee` and `capability`: None if not asked yet.
pub fn is_allowed(grantee: &Grantee, capability: &str, cx: &App) -> Option<bool> {
    if grant_all() {
        return Some(true);
    }
    cx.try_global::<UiConfig>()?
        .grants
        .get(&grantee.config_key())?
        .get(capability)
        .copied()
}

/// Whether the user is being asked about `grantee` right now.
pub fn is_pending(grantee: &Grantee, capability: &str, cx: &App) -> bool {
    cx.try_global::<PendingApprovals>()
        .is_some_and(|p| p.0.iter().any(|q| q.grantee.as_ref() == Some(grantee) && q.capability == capability))
}

/// The loaded plugins a grant to `grantee` covers (a built-in and its copy).
fn entries_of<'a>(
    grantee: &'a Grantee,
    registry: &'a PluginRegistry,
) -> impl Iterator<Item = &'a PluginEntry> {
    registry
        .entries
        .iter()
        .filter(move |e| grantee_of(e, registry).as_ref() == Some(grantee))
}

/// Record the user's answer (from the card or `hal`). Declining stops the
/// plugin's processes. Every plugin hears `plugins-changed`, so one waiting
/// for approval can retry.
pub fn grant(grantee: &Grantee, capability: &str, allow: bool, cx: &mut App) {
    let key = grantee.config_key();
    config::update(cx, |c| {
        c.grants
            .entry(key.clone())
            .or_default()
            .insert(capability.to_owned(), allow);
    });
    eprintln!(
        "[processes] {key}: “{capability}” {}",
        if allow { "allowed" } else { "declined" }
    );
    if !allow {
        // Processes and open files are kept by plugin id.
        let mut ids: Vec<String> = cx
            .try_global::<PluginRegistry>()
            .map(|r| {
                entries_of(grantee, r)
                    .filter_map(|e| e.id().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        ids.sort();
        ids.dedup();
        for id in ids {
            if capability == CAPABILITY {
                super::kill_plugin(&id);
            }
            if capability == crate::textfiles::CAPABILITY {
                crate::textfiles::close_plugin(&id);
                crate::plugins::fs::unwatch_plugin(&id);
            }
        }
    }
    answered(
        |q| q.grantee.as_ref() == Some(grantee) && q.capability == capability,
        cx,
    );
}

/// Take answered questions off the card, and tell every plugin.
fn answered(question: impl Fn(&Question) -> bool, cx: &mut App) {
    if let Some(pending) = cx.try_global::<PendingApprovals>()
        && pending.0.iter().any(&question)
    {
        cx.global_mut::<PendingApprovals>()
            .0
            .retain(|q| !question(q));
    }
    plugins::broadcast(t::HostEvent::PluginsChanged, cx);
}

/// Ask the user (once) whether `grantee`, serving plugin `id`, may have `capability`.
pub fn request_approval(grantee: Grantee, id: &str, capability: &str, cx: &mut App) {
    if is_allowed(&grantee, capability, cx).is_some() || is_pending(&grantee, capability, cx) {
        return;
    }
    let registry = cx.try_global::<PluginRegistry>();
    let name = registry
        .and_then(|r| {
            entries_of(&grantee, r)
                .find_map(|e| e.manifest.as_ref())
                .map(|m| m.name.clone())
        })
        .unwrap_or_else(|| id.to_owned());
    let from = registry.map(|r| grantee.describe(r)).unwrap_or_default();
    eprintln!(
        "[processes] asking the user whether {id} ({}) may use “{capability}”",
        grantee.config_key()
    );
    ask(
        Question {
            plugin: id.to_owned(),
            name,
            capability: capability.to_owned(),
            grantee: Some(grantee),
            from,
        },
        cx,
    );
}

fn ask(question: Question, cx: &mut App) {
    cx.default_global::<PendingApprovals>().0.push(question);
    cx.refresh_windows();
}

// ---- Trusting a project's plugins ------------------------------------------------

/// Whether the user trusts the plugins of the project in `folder`: None if not asked yet.
pub fn project_trust(folder: &str, cx: &App) -> Option<bool> {
    if grant_all() {
        return Some(true);
    }
    cx.try_global::<UiConfig>()?
        .capabilities
        .get(folder)?
        .get(TRUST)
        .copied()
}

/// Ask the user (once) whether to load the plugins of the project in `folder`.
pub fn request_project_trust(folder: &str, cx: &mut App) {
    let pending = cx.try_global::<PendingApprovals>().is_some_and(|p| {
        p.0.iter()
            .any(|q| q.grantee.is_none() && q.plugin == folder)
    });
    if project_trust(folder, cx).is_some() || pending {
        return;
    }
    eprintln!("[processes] asking the user whether to load {folder}'s plugins");
    ask(
        Question {
            plugin: folder.to_owned(),
            name: folder.to_owned(),
            capability: TRUST.to_owned(),
            grantee: None,
            from: String::new(),
        },
        cx,
    );
}

/// Record whether the user trusts the project in `folder`.
pub fn set_project_trust(folder: &str, allow: bool, cx: &mut App) {
    config::update(cx, |c| {
        c.capabilities
            .entry(folder.to_owned())
            .or_default()
            .insert(TRUST.to_owned(), allow);
    });
    eprintln!(
        "[processes] {folder}: plugins {}",
        if allow { "trusted" } else { "not trusted" }
    );
    answered(|q| q.grantee.is_none() && q.plugin == folder, cx);
}

/// Answer a question on the card.
pub fn answer(question: &Question, allow: bool, cx: &mut App) {
    match &question.grantee {
        Some(grantee) => grant(grantee, &question.capability, allow, cx),
        None => set_project_trust(&question.plugin, allow, cx),
    }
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
            let mut builtins = registry
                .entries
                .iter()
                .filter(|e| e.origin == Origin::Builtin);
            builtins
                .all(|b| b.id().is_some_and(|theirs| theirs != id))
                .then_some(user)
        }
        Grantee::Project(..) => None,
    }
}

/// Carry the old answers for `id` over to the plugin loading from `origin`/`key`.
pub fn adopt_legacy(id: &str, origin: Origin, key: &str, cx: &mut App) {
    let Some(registry) = cx.try_global::<PluginRegistry>() else {
        return;
    };
    let Some(old) = cx
        .try_global::<UiConfig>()
        .and_then(|c| c.capabilities.get(id))
    else {
        return;
    };
    let old: Vec<(String, bool)> = old
        .iter()
        .filter(|(c, _)| *c != TRUST)
        .map(|(c, a)| (c.clone(), *a))
        .collect();
    if old.is_empty() {
        return;
    }
    let Some(grantee) = legacy_grantee(id, origin, key, registry) else {
        return;
    };
    let config_key = grantee.config_key();
    let have = cx.global::<UiConfig>().grants.get(&config_key);
    let missing: Vec<(String, bool)> = old
        .into_iter()
        .filter(|(c, _)| have.is_none_or(|have| !have.contains_key(c)))
        .collect();
    if missing.is_empty() {
        return;
    }
    eprintln!("[processes] {config_key} takes over what {id} was allowed before");
    config::update(cx, |c| {
        c.grants.entry(config_key).or_default().extend(missing)
    });
}

/// Forget the old answers: every plugin that could take them over has loaded.
pub fn drop_legacy(cx: &mut App) {
    let Some(config) = cx.try_global::<UiConfig>() else {
        return;
    };
    if !config
        .capabilities
        .values()
        .any(|caps| caps.keys().any(|c| c != TRUST))
    {
        return;
    }
    config::update(cx, |c| {
        for caps in c.capabilities.values_mut() {
            caps.retain(|capability, _| capability == TRUST);
        }
        c.capabilities.retain(|_, caps| !caps.is_empty());
    });
    eprintln!(
        "[processes] dropped grants kept by plugin id (they're kept by where a plugin came from now)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::registry::tests::{entry, registry};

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
        assert_eq!(
            of(2),
            builtin,
            "the user's copy shares the built-in's grants"
        );
        assert_eq!(
            of(3),
            Some(Grantee::User("terminal".into())),
            "a look-alike doesn't"
        );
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
        assert_eq!(
            legacy("hal.files", Origin::User, "files"),
            builtin,
            "the user's copy"
        );
        assert_eq!(
            legacy("user.terminal", Origin::User, "terminal"),
            Some(Grantee::User("terminal".into()))
        );
        assert_eq!(
            legacy("me.todo", Origin::User, "todo"),
            Some(Grantee::User("todo".into()))
        );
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
        assert_eq!(
            legacy("hal.files", Origin::User, "files"),
            None,
            "can't tell it's the copy"
        );
        assert_eq!(
            legacy("me.todo", Origin::User, "todo"),
            None,
            "asked again instead"
        );
        assert_eq!(
            legacy("hal.terminal", Origin::Builtin, "terminal"),
            Some(Grantee::Builtin("terminal".into())),
            "other built-ins are unaffected"
        );
    }
}
