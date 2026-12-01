//! Checking a new thread's model before the thread exists.
//!
//! A thread can't change provider once it's made, so a model no provider
//! has must be refused when it's asked for (`hal thread new --model`, a
//! plugin's `start-thread-with`, a phone's new thread), not on the first
//! turn. [`check`] decides from what the providers have said (see
//! [`super::plugins::model_providers`]); it does no I/O.
//!
//! The rules, for a model the caller names:
//!
//! - `<provider>:<model>` must be one that provider lists, or starts with one
//!   of its [`ProviderInfo::model_prefixes`](super::protocol::ProviderInfo).
//! - A bare model goes to the one provider that offers it that way. None:
//!   refused, naming close matches. Several: refused as ambiguous, naming
//!   the prefixed forms.
//! - An effort is refused when the model's listed levels leave it out. An
//!   empty list says nothing: some providers don't know their models' levels.
//! - Old Bedrock ids (`arn:…`, `…anthropic.…:0`) are Claude's, unchecked.
//!
//! While a provider is still finding out what it offers, a model only it
//! might have can't be checked: that's [`Checked::Unsure`], and the caller
//! decides whether to wait.

use super::protocol::ModelInfo;

/// How far a provider is in saying what it offers.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// On and ready: its list is what it offers.
    Ready,
    /// Loading, or still looking for its CLI: its list isn't in yet.
    Loading,
    /// Turned off in Settings.
    Off,
    /// Not usable, and why (not installed, logged out, …).
    Unavailable(String),
}

/// What one provider offers, for [`check`].
#[derive(Clone, Debug)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub state: State,
    pub models: Vec<ModelInfo>,
    /// It also takes unlisted ids that start with one of these.
    pub prefixes: Vec<String>,
}

impl Provider {
    fn listed(&self, model: &str) -> Option<&ModelInfo> {
        self.models.iter().find(|m| m.value == model)
    }

    fn takes(&self, model: &str) -> bool {
        self.listed(model).is_some() || self.prefixes.iter().any(|p| model.starts_with(p.as_str()))
    }
}

/// What [`check`] decided.
#[derive(Clone, Debug, PartialEq)]
pub enum Checked {
    /// Start the thread on this qualified model (`<provider>:<model>`).
    Model(String),
    /// A provider that might offer it hasn't said yet (`loading`, by name).
    /// `fallback` is what starting it anyway would use: the model as named,
    /// qualified as before this check (a bare id is Claude's).
    Unsure { fallback: String, named_provider: bool, loading: Vec<String> },
}

/// Check `model` (and `effort`, if given) for a new thread against
/// `providers`. `Err` says why it's refused, for the caller to show as is.
pub fn check(model: &str, effort: Option<&str>, providers: &[Provider]) -> Result<Checked, String> {
    let model = model.trim();
    if super::plugins::provider_of(model).is_none() && model.contains(':') {
        // An old Bedrock id: Claude's, as it always was.
        return Ok(Checked::Model(super::plugins::qualify_model(model.to_owned())));
    }
    if let Some((id, bare)) = model.split_once(':') {
        if let Some(provider) = providers.iter().find(|p| p.id == id) {
            return check_on(provider, model, bare, effort);
        }
        // No provider by that name (yet): a model with a colon of its own
        // (`qwen3:8b`) is checked as bare below, as is anything while a
        // provider is loading; otherwise there's no such provider.
        let offered = providers.iter().any(|p| p.state == State::Ready && p.takes(model));
        let loading = providers.iter().any(|p| p.state == State::Loading);
        if !offered && !loading {
            let ids: Vec<&str> =
                providers.iter().filter(|p| !p.id.is_empty()).map(|p| p.id.as_str()).collect();
            return Err(format!(
                "There's no provider \"{id}\", and none offers \"{model}\". The providers: {}.",
                if ids.is_empty() { "none".to_owned() } else { ids.join(", ") }
            ));
        }
    }
    check_bare(model, effort, providers)
}

/// `bare` on the provider `qualified` names.
fn check_on(
    provider: &Provider,
    qualified: &str,
    bare: &str,
    effort: Option<&str>,
) -> Result<Checked, String> {
    match &provider.state {
        State::Ready => {}
        State::Loading => {
            return Ok(Checked::Unsure {
                fallback: qualified.to_owned(),
                named_provider: true,
                loading: vec![provider.name.clone()],
            });
        }
        State::Off => {
            return Err(format!(
                "{} is turned off: turn it on in Settings › Providers, or pick another model.",
                provider.name
            ));
        }
        State::Unavailable(why) if why.is_empty() => {
            return Err(format!("{} isn't available.", provider.name));
        }
        State::Unavailable(why) => {
            return Err(format!("{} isn't available: {why}", provider.name));
        }
    }
    if !provider.takes(bare) {
        let close = close_matches(bare, std::slice::from_ref(provider));
        let offers = if close.is_empty() {
            let all: Vec<String> =
                provider.models.iter().map(|m| format!("{}:{}", provider.id, m.value)).collect();
            format!("It offers: {}.", list_or_none(&all))
        } else {
            format!("Did you mean {}?", or_list(&close))
        };
        return Err(format!("{} has no model \"{bare}\". {offers}", provider.name));
    }
    check_effort(provider, bare, effort)?;
    Ok(Checked::Model(qualified.to_owned()))
}

/// A model named without its provider.
fn check_bare(
    model: &str,
    effort: Option<&str>,
    providers: &[Provider],
) -> Result<Checked, String> {
    let offering: Vec<&Provider> =
        providers.iter().filter(|p| p.state == State::Ready && p.takes(model)).collect();
    match offering.as_slice() {
        [provider] => {
            check_effort(provider, model, effort)?;
            Ok(Checked::Model(format!("{}:{model}", provider.id)))
        }
        [] => {
            let loading: Vec<String> = providers
                .iter()
                .filter(|p| p.state == State::Loading)
                .map(|p| p.name.clone())
                .collect();
            if !loading.is_empty() {
                return Ok(Checked::Unsure {
                    fallback: super::plugins::qualify_model(model.to_owned()),
                    named_provider: false,
                    loading,
                });
            }
            let ready: Vec<Provider> =
                providers.iter().filter(|p| p.state == State::Ready).cloned().collect();
            let close = close_matches(model, &ready);
            let hint = if close.is_empty() {
                let all: Vec<String> = ready
                    .iter()
                    .flat_map(|p| p.models.iter().map(move |m| format!("{}:{}", p.id, m.value)))
                    .collect();
                format!("The models on offer: {}.", list_or_none(&all))
            } else {
                format!("Did you mean {}?", or_list(&close))
            };
            Err(format!("No provider that's on offers the model \"{model}\". {hint}"))
        }
        several => {
            let forms: Vec<String> = several.iter().map(|p| format!("{}:{model}", p.id)).collect();
            Err(format!(
                "Several providers offer \"{model}\": name the one you want, {}.",
                or_list(&forms)
            ))
        }
    }
}

/// Refuse `effort` when `model`'s listed levels leave it out.
fn check_effort(provider: &Provider, model: &str, effort: Option<&str>) -> Result<(), String> {
    let (Some(effort), Some(info)) = (effort, provider.listed(model)) else { return Ok(()) };
    let levels = &info.effort_levels;
    if levels.is_empty() || levels.iter().any(|l| l == effort) {
        return Ok(());
    }
    Err(format!(
        "\"{effort}\" isn't an effort {}:{model} takes: {}.",
        provider.id,
        levels.join(", ")
    ))
}

/// The qualified models on `providers` that look like `wanted`: one contains
/// the other, or they differ by a few edits, closest first.
fn close_matches(wanted: &str, providers: &[Provider]) -> Vec<String> {
    let wanted = wanted.to_lowercase();
    let mut close: Vec<(usize, String)> = providers
        .iter()
        .flat_map(|p| p.models.iter().map(move |m| (p, m)))
        .filter_map(|(p, m)| {
            let value = m.value.to_lowercase();
            let distance = edit_distance(&wanted, &value);
            let near = value.contains(&wanted) || wanted.contains(&value) || distance <= 3;
            near.then(|| (distance, format!("{}:{}", p.id, m.value)))
        })
        .collect();
    close.sort();
    close.into_iter().take(5).map(|(_, m)| m).collect()
}

/// Levenshtein distance, by characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let substituted = diagonal + usize::from(ca != cb);
            diagonal = row[j + 1];
            row[j + 1] = substituted.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row[b.len()]
}

fn or_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => format!("`{one}`"),
        [init @ .., last] => {
            let init: Vec<String> = init.iter().map(|i| format!("`{i}`")).collect();
            format!("{} or `{last}`", init.join(", "))
        }
    }
}

fn list_or_none(items: &[String]) -> String {
    if items.is_empty() { "none".to_owned() } else { items.join(", ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(value: &str, levels: &[&str]) -> ModelInfo {
        ModelInfo {
            value: value.into(),
            display_name: value.into(),
            description: String::new(),
            effort_levels: levels.iter().map(|l| (*l).to_owned()).collect(),
        }
    }

    fn provider(id: &str, state: State, models: Vec<ModelInfo>) -> Provider {
        Provider { id: id.into(), name: id.into(), state, models, prefixes: Vec::new() }
    }

    fn providers() -> Vec<Provider> {
        let mut claude = provider(
            "hal.claude",
            State::Ready,
            vec![model("opus", &["low", "high"]), model("sonnet", &["low", "high"])],
        );
        claude.prefixes = vec!["claude-".into()];
        vec![
            claude,
            provider("hal.codex", State::Ready, vec![model("gpt-6.2-astra", &["low", "xhigh"])]),
            provider(
                "hal.antigravity",
                State::Ready,
                vec![model("gemini-4-neon", &[]), model("claude-opus-5-5", &[])],
            ),
            provider("hal.local", State::Ready, vec![model("qwen3:8b", &[])]),
        ]
    }

    fn ok(model: &str) -> String {
        match check(model, None, &providers()) {
            Ok(Checked::Model(m)) => m,
            other => panic!("{model}: {other:?}"),
        }
    }

    #[test]
    fn a_bare_model_one_provider_offers_goes_to_it() {
        assert_eq!(ok("gpt-6.2-astra"), "hal.codex:gpt-6.2-astra");
        assert_eq!(ok("opus"), "hal.claude:opus");
        assert_eq!(ok("gemini-4-neon"), "hal.antigravity:gemini-4-neon");
        // By prefix: Claude takes full ids it doesn't list.
        assert_eq!(ok("claude-fable-5-2"), "hal.claude:claude-fable-5-2");
        // A local model's own colon isn't a provider.
        assert_eq!(ok("qwen3:8b"), "hal.local:qwen3:8b");
    }

    #[test]
    fn a_qualified_model_must_be_its_providers() {
        assert_eq!(ok("hal.codex:gpt-6.2-astra"), "hal.codex:gpt-6.2-astra");
        assert_eq!(ok("hal.claude:claude-opus-5-5"), "hal.claude:claude-opus-5-5");
        assert_eq!(ok("hal.local:qwen3:8b"), "hal.local:qwen3:8b");
        let err = check("hal.claude:gpt-6.2-astra", None, &providers()).unwrap_err();
        assert!(err.contains("hal.claude has no model \"gpt-6.2-astra\""), "{err}");
        assert!(err.contains("It offers: hal.claude:opus, hal.claude:sonnet"), "{err}");
    }

    #[test]
    fn a_model_nobody_offers_is_refused_with_close_ones() {
        let err = check("gpt-6.2", None, &providers()).unwrap_err();
        assert!(err.contains("Did you mean `hal.codex:gpt-6.2-astra`?"), "{err}");
        let err = check("nonsense-model", None, &providers()).unwrap_err();
        assert!(err.contains("The models on offer: hal.claude:opus"), "{err}");
        assert!(err.contains("hal.codex:gpt-6.2-astra"), "{err}");
    }

    #[test]
    fn a_model_several_offer_is_ambiguous() {
        let err = check("claude-opus-5-5", None, &providers()).unwrap_err();
        assert!(
            err.contains("`hal.claude:claude-opus-5-5` or `hal.antigravity:claude-opus-5-5`"),
            "{err}"
        );
    }

    #[test]
    fn efforts_the_list_leaves_out_are_refused() {
        let p = providers();
        assert_eq!(
            check("gpt-6.2-astra", Some("xhigh"), &p),
            Ok(Checked::Model("hal.codex:gpt-6.2-astra".into()))
        );
        let err = check("gpt-6.2-astra", Some("max"), &p).unwrap_err();
        assert!(err.contains("\"max\" isn't an effort hal.codex:gpt-6.2-astra takes: low, xhigh"));
        // No levels listed, or not listed at all: nothing to check against.
        assert!(check("gemini-4-neon", Some("high"), &p).is_ok());
        assert!(check("claude-fable-5-2", Some("max"), &p).is_ok());
    }

    #[test]
    fn off_and_unavailable_providers_are_refused() {
        let mut p = providers();
        p[1].state = State::Off;
        let err = check("hal.codex:gpt-6.2-astra", None, &p).unwrap_err();
        assert!(err.contains("hal.codex is turned off"), "{err}");
        // And don't offer their models bare.
        assert!(check("gpt-6.2-astra", None, &p).is_err());
        p[1].state = State::Unavailable("Log in first.".into());
        let err = check("hal.codex:gpt-6.2-astra", None, &p).unwrap_err();
        assert_eq!(err, "hal.codex isn't available: Log in first.");
    }

    #[test]
    fn a_loading_provider_makes_it_unsure() {
        let mut p = providers();
        p[1].state = State::Loading;
        p[1].models.clear();
        assert_eq!(
            check("gpt-6.2-astra", None, &p),
            Ok(Checked::Unsure {
                fallback: "hal.claude:gpt-6.2-astra".into(),
                named_provider: false,
                loading: vec!["hal.codex".into()],
            })
        );
        assert_eq!(
            check("hal.codex:gpt-6.2-astra", None, &p),
            Ok(Checked::Unsure {
                fallback: "hal.codex:gpt-6.2-astra".into(),
                named_provider: true,
                loading: vec!["hal.codex".into()],
            })
        );
        // What a ready provider offers needn't wait.
        assert_eq!(ok("opus"), "hal.claude:opus");
        assert_eq!(check("opus", None, &p), Ok(Checked::Model("hal.claude:opus".into())));
    }

    #[test]
    fn an_unknown_provider_is_refused_unless_one_may_still_load() {
        let err = check("hal.nope:gpt-6.2-astra", None, &providers()).unwrap_err();
        assert!(err.starts_with("There's no provider \"hal.nope\""), "{err}");
        // Before the plugins have loaded, only a stand-in is there.
        let loading = [provider("", State::Loading, Vec::new())];
        assert!(matches!(
            check("hal.codex:gpt-6.2-astra", None, &loading),
            Ok(Checked::Unsure { named_provider: false, .. })
        ));
    }

    #[test]
    fn old_bedrock_ids_stay_claudes() {
        let arn = "arn:aws:bedrock:us-east-1:123:inference-profile/x";
        assert_eq!(ok(arn), format!("hal.claude:{arn}"));
    }

    #[test]
    fn edit_distance_counts_edits() {
        assert_eq!(edit_distance("opus", "opus"), 0);
        assert_eq!(edit_distance("opsu", "opus"), 2);
        assert_eq!(edit_distance("sonet", "sonnet"), 1);
        assert_eq!(edit_distance("", "abc"), 3);
    }
}
