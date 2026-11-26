//! Model names and ids, as the composer and the conversation show them: a
//! thread's model by its exact id and versioned name ("claude-opus-5-5",
//! "Opus 5.5"), whether it came from Claude Code's catalog or a provider
//! plugin's.
//!
//! ```ignore
//! let providers = models::Providers::load();
//! let (id, name) = models::model_name(&info, &host::models(), &providers);
//! ```

use crate::{ModelInfo, ThreadInfo, host};

/// Claude Code's provider id.
pub const CLAUDE: &str = "hal.claude";

/// The theme-tinted icon for a provider in Settings and the composer.
pub fn provider_icon(id: &str) -> &'static str {
    match id {
        CLAUDE => "claude",
        "hal.codex" => "codex",
        "hal.antigravity" => "antigravity",
        "hal.local" => "cpu",
        _ => "bot",
    }
}

/// The registered providers, in catalog order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Providers(Vec<(String, String)>);

impl Providers {
    /// The provider plugins loaded now (`host::providers`).
    pub fn load() -> Self {
        Self::new(host::providers().into_iter().map(|p| (p.id, p.name)))
    }

    /// From (plugin id, name) pairs.
    pub fn new(plugins: impl IntoIterator<Item = (String, String)>) -> Self {
        Providers(plugins.into_iter().collect())
    }

    /// The provider plugin a model value is qualified with, if any: (its
    /// id, its name).
    pub fn plugin_of(&self, value: &str) -> Option<(&str, &str)> {
        let (id, _) = value.split_once(':')?;
        self.0.iter().find(|(p, _)| p == id).map(|(id, name)| (id.as_str(), name.as_str()))
    }

    /// The provider plugin a model value is for, loaded or not: the id it's
    /// qualified with, when that's a loaded provider's or a built-in's
    /// (`hal.…`). A model of a provider that isn't running now still isn't
    /// Claude Code's. `None` for Claude Code's values, which aren't
    /// qualified (Bedrock's `anthropic.…-v1:0` has a colon, but no plugin id).
    pub fn provider_id<'v>(&self, value: &'v str) -> Option<&'v str> {
        let (id, _) = value.split_once(':')?;
        (self.0.iter().any(|(p, _)| p == id) || id.starts_with("hal.")).then_some(id)
    }

    /// A provider plugin's name, by id.
    pub fn name(&self, id: &str) -> Option<&str> {
        self.0.iter().find(|(p, _)| p == id).map(|(_, name)| name.as_str())
    }
}

/// Qualify an id from an older saved picker preference. Claude used bare
/// ids, including Bedrock and inference-profile ids with a colon.
pub fn saved_model_id(value: &str) -> String {
    let prefix = value.split_once(':').map(|(prefix, _)| prefix);
    if prefix.is_none_or(|p| p == "arn" || p.starts_with("anthropic.") || p.contains(".anthropic."))
    {
        format!("{CLAUDE}:{value}")
    } else {
        value.to_owned()
    }
}

fn claude_id(value: &str) -> &str {
    value.strip_prefix("hal.claude:").unwrap_or(value)
}

/// The model a thread runs, always by its exact id and versioned name. A
/// thread with no model selected runs the CLI default, shown as the model it
/// resolved to. Returns the exact id (if known) and the display name.
pub fn model_name(
    info: &ThreadInfo,
    models: &[ModelInfo],
    providers: &Providers,
) -> (Option<String>, String) {
    let selected = info
        .model
        .as_deref()
        .filter(|m| *m != "default" && !m.ends_with(":default"))
        .or(info.resolved_model.as_deref())
        .or(info.model.as_deref());
    selected_model_name(selected, models, providers)
}

/// [`model_name`] for a model value (`None` or empty: the default).
pub fn selected_model_name(
    selected: Option<&str>,
    models: &[ModelInfo],
    providers: &Providers,
) -> (Option<String>, String) {
    let Some(selected) = selected.filter(|m| !m.is_empty()) else {
        return (None, "Default".into());
    };
    if selected == "default" || selected.ends_with(":default") {
        let model = models.iter().find(|m| m.value == selected);
        let name = model
            .and_then(|m| {
                let d = m.description.trim();
                if claude_id(selected) == "default" {
                    match d.split_once("currently ") {
                        Some((_, rest)) => rest.split([')', '·']).next(),
                        None => d.split(" · ").next(),
                    }
                } else {
                    Some(m.display_name.as_str())
                }
            })
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("Default");
        return (Some(selected.into()), name.into());
    }
    let bare = selected.split('[').next().unwrap_or(selected);
    match models.iter().find(|m| {
        claude_id(&m.value) != "default"
            && (m.value == selected
                || model_id(m, providers) == bare
                || (m.value.starts_with("hal.claude:")
                    && claude_id(&model_id(m, providers)) == bare))
    }) {
        Some(m) => (Some(model_id(m, providers)), m.display_name.clone()),
        // A provider plugin's model it no longer lists: its own name for it,
        // not a Claude-style one made up from the value.
        None if providers.plugin_of(bare).is_some() => {
            let name = bare.split_once(':').map_or(bare, |(_, model)| model);
            (Some(bare.to_owned()), name.to_owned())
        }
        None => (Some(bare.to_owned()), pretty_model_id(bare)),
    }
}

/// One provider's models, as a picker lists them under its name.
#[derive(Clone, Debug)]
pub struct Group<'m> {
    /// The provider's id ([`CLAUDE`] for Claude Code's).
    pub provider: String,
    /// Its name ("Claude Code", "Codex", "Local models").
    pub name: String,
    /// Its models, in the order given.
    pub models: Vec<&'m ModelInfo>,
}

/// `models` by provider in `providers`' order (one not loaded, by its id, last), each keeping
/// the order given. Providers with none of `models` are left out.
pub fn by_provider<'m>(models: &'m [ModelInfo], providers: &Providers) -> Vec<Group<'m>> {
    let mut groups: Vec<Group<'m>> = providers
        .0
        .iter()
        .map(|(id, name)| (id.as_str(), name.as_str()))
        .map(|(id, name)| Group { provider: id.into(), name: name.into(), models: Vec::new() })
        .collect();
    for m in models {
        let id = providers.provider_id(&m.value).unwrap_or(CLAUDE);
        match groups.iter_mut().find(|g| g.provider == id) {
            Some(group) => group.models.push(m),
            None => groups.push(Group { provider: id.into(), name: id.into(), models: vec![m] }),
        }
    }
    groups.retain(|g| !g.models.is_empty());
    groups
}

/// The newest model of each family, in catalog order, plus `current` (an
/// exact id, [`model_id`]) if it's an older one. Claude Code's `default`
/// entry is left out. This is the list the composer's picker, and Settings'
/// "Models in the picker", start from.
pub fn latest<'m>(
    models: &'m [ModelInfo],
    current: Option<&str>,
    providers: &Providers,
) -> Vec<&'m ModelInfo> {
    let named: Vec<&ModelInfo> =
        models.iter().filter(|m| claude_id(&m.value) != "default").collect();
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<&ModelInfo> = Vec::new();
    for m in &named {
        let id = model_id(m, providers);
        if seen.contains(&id) {
            continue;
        }
        let newest = match family_version(m, providers) {
            Some((family, version)) => !named
                .iter()
                .filter_map(|o| family_version(o, providers))
                .any(|(f, v)| f == family && v > version),
            None => true,
        };
        if newest || current == Some(id.as_str()) {
            seen.push(id);
            out.push(m);
        }
    }
    out
}

/// `provider`'s models the user can show or hide in the picker ([`latest`],
/// with no thread's own): what Settings and onboarding list, by exact id.
pub fn picker_models<'m>(
    models: &'m [ModelInfo],
    provider: &str,
    providers: &Providers,
) -> Vec<&'m ModelInfo> {
    latest(models, None, providers)
        .into_iter()
        .filter(|m| providers.provider_id(&m.value).unwrap_or(CLAUDE) == provider)
        .collect()
}

/// A catalog entry's exact model id: its value when that's already an id
/// (or a provider plugin's), else derived from its versioned name ("Opus
/// 5.5" → "claude-opus-5-5").
pub fn model_id(m: &ModelInfo, providers: &Providers) -> String {
    if claude_id(&m.value).starts_with("claude-")
        || providers.provider_id(&m.value).is_some_and(|id| id != CLAUDE)
    {
        return m.value.clone();
    }
    match family_version(m, providers) {
        Some((family, version)) => {
            let version: Vec<String> = version.iter().map(u32::to_string).collect();
            let prefix = if m.value.starts_with("hal.claude:") { "hal.claude:" } else { "" };
            format!("{prefix}claude-{}-{}", family.to_lowercase(), version.join("-"))
        }
        None => m.value.clone(),
    }
}

/// "Opus 5.5" → ("Opus", [5, 5]). The CLI's catalog may name a model by its
/// family alone ("Opus"), with the version only at the start of the
/// description ("Opus 5.5 · Best for…"): then that's used. None for a
/// provider plugin's model: families and versions are how Claude's are named.
pub fn family_version<'m>(m: &'m ModelInfo, providers: &Providers) -> Option<(&'m str, Vec<u32>)> {
    if providers.provider_id(&m.value).is_some_and(|id| id != CLAUDE) {
        return None;
    }
    fn parse(name: &str) -> Option<(&str, Vec<u32>)> {
        let (family, version) = name.trim().split_once(' ')?;
        let version: Option<Vec<u32>> = version.trim().split('.').map(|n| n.parse().ok()).collect();
        Some((family, version?))
    }
    parse(&m.display_name).or_else(|| {
        let (family, version) = parse(m.description.split(" · ").next()?)?;
        // Only the same family: a description could start with anything.
        family.eq_ignore_ascii_case(m.display_name.trim()).then_some((family, version))
    })
}

/// "claude-opus-5-5" → "Opus 5.5" (date suffixes and `[1m]` dropped).
pub fn pretty_model_id(id: &str) -> String {
    let id = id.split('[').next().unwrap_or(id);
    let parts: Vec<&str> =
        id.trim_start_matches("claude-").split('-').filter(|p| p.len() < 8).collect();
    let (words, nums): (Vec<&str>, Vec<&str>) =
        parts.iter().partition(|p| !p.chars().all(|c| c.is_ascii_digit()));
    let mut name: Vec<String> = words
        .iter()
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        })
        .collect();
    if !nums.is_empty() {
        name.push(nums.join("."));
    }
    if name.is_empty() { id.to_owned() } else { name.join(" ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(value: &str, name: &str, desc: &str) -> ModelInfo {
        ModelInfo {
            value: value.into(),
            display_name: name.into(),
            description: desc.into(),
            effort_levels: Vec::new(),
        }
    }

    #[test]
    fn versions_come_from_the_description_when_the_name_has_none() {
        let none = Providers::default();
        let id = |name: &str, desc: &str| model_id(&m(&name.to_lowercase(), name, desc), &none);
        assert_eq!(id("Opus", "Opus 5.5 · Best for everyday work"), "claude-opus-5-5");
        assert_eq!(id("Opus 5.5", "anything"), "claude-opus-5-5");
        // A description about something else doesn't count.
        assert_eq!(id("Opus", "Sonnet 5.5 · …"), "opus");
    }

    #[test]
    fn models_group_in_provider_order() {
        let providers = Providers::new([
            ("hal.local".to_owned(), "Local models".to_owned()),
            ("hal.codex".to_owned(), "Codex".to_owned()),
            (CLAUDE.into(), "Claude Code".into()),
        ]);
        let models = [
            m("hal.codex:luna", "Luna", ""),
            m("opus", "Opus", ""),
            m("hal.gone:x", "X", ""),
            m("hal.codex:sol", "Sol", ""),
            m("haiku", "Haiku", ""),
        ];
        let groups: Vec<(String, Vec<&str>)> = by_provider(&models, &providers)
            .into_iter()
            .map(|g| (g.name, g.models.iter().map(|m| m.display_name.as_str()).collect()))
            .collect();
        assert_eq!(
            groups,
            [
                ("Codex".to_owned(), vec!["Luna", "Sol"]),
                ("Claude Code".to_owned(), vec!["Opus", "Haiku"]),
                ("hal.gone".to_owned(), vec!["X"]),
            ]
        );
    }

    #[test]
    fn provider_ids_hold_for_plugins_not_loaded() {
        let providers = Providers::new([("user.llm".to_owned(), "LLM".to_owned())]);
        assert_eq!(providers.provider_id("user.llm:x"), Some("user.llm"));
        assert_eq!(providers.provider_id("hal.codex:gpt-5.5"), Some("hal.codex"));
        assert_eq!(providers.provider_id("anthropic.claude-v1:0"), None);
        assert_eq!(providers.provider_id("claude-haiku-5-5"), None);
    }

    #[test]
    fn plugin_models_keep_their_values() {
        let providers = Providers::new([
            ("hal.claude".into(), "Claude Code".into()),
            ("hal.codex".into(), "Codex".into()),
        ]);
        assert_eq!(providers.plugin_of("hal.codex:gpt-9"), Some(("hal.codex", "Codex")));
        assert_eq!(providers.plugin_of("hal.claude:opus"), Some((CLAUDE, "Claude Code")));
        let opus = m("hal.claude:opus", "Opus 5.5", "");
        assert_eq!(model_id(&opus, &providers), "hal.claude:claude-opus-5-5");
        assert_eq!(selected_model_name(Some("claude-opus-5-5"), &[opus], &providers).1, "Opus 5.5");
        let gpt = m("hal.codex:gpt-9", "GPT 9.1", "");
        assert_eq!(model_id(&gpt, &providers), "hal.codex:gpt-9");
        assert_eq!(family_version(&gpt, &providers), None);
        // One it no longer lists isn't given a made-up Claude name.
        let gone = selected_model_name(Some("hal.codex:gpt-8"), &[], &providers);
        assert_eq!(gone, (Some("hal.codex:gpt-8".into()), "gpt-8".into()));
    }

    #[test]
    fn names_the_selected_or_default_model() {
        let none = Providers::default();
        let models = [
            m("default", "Default", "Use the default model (currently Opus 5.5) · Best"),
            m("opus", "Opus 5.5", ""),
        ];
        assert_eq!(selected_model_name(None, &models, &none), (None, "Default".into()));
        assert_eq!(selected_model_name(Some("default"), &models, &none).1, "Opus 5.5");
        assert_eq!(
            selected_model_name(Some("claude-opus-5-5[1m]"), &models, &none),
            (Some("claude-opus-5-5".into()), "Opus 5.5".into())
        );
        assert_eq!(
            selected_model_name(Some("claude-haiku-5-5-20261001"), &models, &none),
            (Some("claude-haiku-5-5-20261001".into()), "Haiku 5.5".into())
        );
    }
}
