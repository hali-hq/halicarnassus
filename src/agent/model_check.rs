//! Checking a new thread's model before the thread exists.
//!
//! A thread runs on the provider its model names (moving it to another one
//! later is a handover), so a model no provider has must be refused when
//! it's asked for (`hal thread new --model`, a plugin's `start-thread-with`,
//! a phone's new thread), not on the first turn. [`check`] decides from what
//! the providers have said (see [`super::plugins::model_providers`]); it
//! does no I/O and never waits.
//!
//! The rules, for a model the caller names:
//!
//! - `<provider>:<model>` must be one that provider lists, or starts with one
//!   of its [`ProviderInfo::model_prefixes`](super::protocol::ProviderInfo).
//! - A bare model goes to the one provider that offers it that way. None:
//!   refused, naming close matches. Several: refused as ambiguous, naming
//!   the prefixed forms. No provider is the default for bare ids.
//! - An effort is refused when the model's listed levels leave it out. An
//!   empty list says nothing: some providers don't know their models' levels.
//!
//! Stale while revalidating: a provider that's still finding out what it
//! offers is checked against the last list it gave ([`State::Stale`]). One
//! with no list yet ([`State::Unknown`]) takes a model named with it
//! unchecked, and a bare model it alone might offer is refused at once.

use super::protocol::ModelInfo;

/// How far a provider is in saying what it offers.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// On and ready: its list is what it offers.
    Ready,
    /// Still finding out what it offers; its models are the last list it
    /// gave, checked against as if it were ready.
    Stale,
    /// Still finding out, and it has never said: nothing to check against.
    Unknown,
    /// Turned off in Settings.
    Off,
    /// Not usable, and why (not installed, logged out, …).
    Unavailable(String),
}

impl State {
    /// Its list counts: the live one, or the last one while it refreshes.
    fn listed(&self) -> bool {
        matches!(self, Self::Ready | Self::Stale)
    }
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
    /// Its accounts, for a provider that keeps them (none removed).
    pub accounts: Vec<AccountLine>,
}

/// One of a provider's accounts, as `hal models` lists it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct AccountLine {
    pub id: String,
    pub name: String,
    pub default: bool,
}

impl Provider {
    fn listed(&self, model: &str) -> Option<&ModelInfo> {
        self.models.iter().find(|m| m.value == model)
    }

    fn takes(&self, model: &str) -> bool {
        self.listed(model).is_some() || self.prefixes.iter().any(|p| model.starts_with(p.as_str()))
    }
}

/// Check `model` (and `effort`, if given) for a new thread against
/// `providers`: the model qualified with its provider (`<provider>:<model>`),
/// or why it's refused, for the caller to show as is.
pub fn check(model: &str, effort: Option<&str>, providers: &[Provider]) -> Result<String, String> {
    let model = model.trim();
    if let Some((id, bare)) = model.split_once(':')
        && let Some(provider) = providers.iter().find(|p| p.id == id)
    {
        return check_on(provider, model, bare, effort);
    }
    // Bare, or a colon that names no provider (`qwen3:8b`, a Bedrock ARN).
    check_bare(model, effort, providers)
}

/// `bare` on the provider `qualified` names.
fn check_on(
    provider: &Provider,
    qualified: &str,
    bare: &str,
    effort: Option<&str>,
) -> Result<String, String> {
    match &provider.state {
        State::Ready | State::Stale => {}
        // Named with its provider: the caller chose; nothing to check yet.
        State::Unknown => return Ok(qualified.to_owned()),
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
    Ok(qualified.to_owned())
}

/// A model named without its provider.
fn check_bare(model: &str, effort: Option<&str>, providers: &[Provider]) -> Result<String, String> {
    let offering: Vec<&Provider> =
        providers.iter().filter(|p| p.state.listed() && p.takes(model)).collect();
    match offering.as_slice() {
        [provider] => {
            check_effort(provider, model, effort)?;
            Ok(format!("{}:{model}", provider.id))
        }
        [] => {
            let unknown: Vec<&str> = providers
                .iter()
                .filter(|p| p.state == State::Unknown)
                .map(|p| p.name.as_str())
                .collect();
            if !unknown.is_empty() {
                return Err(format!(
                    "No provider offers \"{model}\" as far as the app knows yet: still waiting \
                     on {} to list models. Name the provider (`<provider>:{model}`), or try \
                     again in a moment.",
                    unknown.join(" and ")
                ));
            }
            let listed: Vec<Provider> =
                providers.iter().filter(|p| p.state.listed()).cloned().collect();
            let close = close_matches(model, &listed);
            let hint = if close.is_empty() {
                let all: Vec<String> = listed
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

/// `hal models`: every provider and the models `hal thread new --model`
/// takes from it (qualified, as [`check`] reads them) with their effort
/// levels; providers that are off or unavailable say why instead. `default`
/// is the model a new thread without a parent gets: its row is marked, or,
/// when no row is it, it gets a line of its own.
pub fn list(providers: &[Provider], default: Option<&str>) -> String {
    let mut out = String::new();
    let mut marked = false;
    for provider in providers {
        // The stand-in for plugins that haven't loaded yet.
        if provider.id.is_empty() {
            out.push_str("Still loading the app's plugins: more providers may follow.\n\n");
            continue;
        }
        let head = format!("{} ({})", provider.name, provider.id);
        match &provider.state {
            State::Ready | State::Stale => {}
            State::Unknown => {
                out.push_str(&format!(
                    "{head}: still finding out what it offers. `{}:<model>` is taken unchecked.\n\n",
                    provider.id
                ));
                continue;
            }
            State::Off => {
                out.push_str(&format!("{head}: off (turn it on in Settings › Providers).\n\n"));
                continue;
            }
            State::Unavailable(why) if why.is_empty() => {
                out.push_str(&format!("{head}: not available.\n\n"));
                continue;
            }
            State::Unavailable(why) => {
                out.push_str(&format!("{head}: not available: {}\n\n", why.trim()));
                continue;
            }
        }
        out.push_str(&head);
        if provider.state == State::Stale {
            out.push_str(", refreshing (its last list)");
        }
        out.push('\n');
        let rows: Vec<[String; 3]> = provider
            .models
            .iter()
            .map(|m| {
                let id = format!("{}:{}", provider.id, m.value);
                let name = if m.display_name.is_empty() || m.display_name == m.value {
                    String::new()
                } else {
                    m.display_name.clone()
                };
                let mut efforts = if m.effort_levels.is_empty() {
                    "effort: not listed".to_owned()
                } else {
                    format!("effort: {}", m.effort_levels.join(", "))
                };
                if default == Some(id.as_str()) {
                    efforts.push_str("  [default]");
                    marked = true;
                }
                [id, name, efforts]
            })
            .collect();
        let width = |col: usize| rows.iter().map(|r| r[col].chars().count()).max().unwrap_or(0);
        let (id_width, name_width) = (width(0), width(1));
        for [id, name, efforts] in &rows {
            // No column for display names when none differs from its id.
            let line = if name_width == 0 {
                format!("  {id:id_width$}  {efforts}")
            } else {
                format!("  {id:id_width$}  {name:name_width$}  {efforts}")
            };
            out.push_str(line.trim_end());
            out.push('\n');
        }
        if rows.is_empty() {
            out.push_str("  (it lists no models)\n");
        }
        if !provider.prefixes.is_empty() {
            out.push_str(&format!(
                "  Also takes `{}:<id>` for unlisted ids starting with {}.\n",
                provider.id,
                provider.prefixes.join(", ")
            ));
        }
        // Set apart with `#`, so nothing reads it as a model line.
        if !provider.accounts.is_empty() {
            let accounts: Vec<String> = provider
                .accounts
                .iter()
                .map(|a| match (a.name == a.id, a.default) {
                    (true, true) => format!("{} (default)", a.id),
                    (true, false) => a.id.clone(),
                    (false, true) => format!("{} ({}, default)", a.id, a.name),
                    (false, false) => format!("{} ({})", a.id, a.name),
                })
                .collect();
            out.push_str("  # accounts: ");
            out.push_str(&accounts.join(" · "));
            out.push('\n');
        }
        out.push('\n');
    }
    if out.is_empty() {
        out.push_str("No providers.\n\n");
    }
    match default {
        _ if marked => out.push_str(
            "[default]: the model a new thread here gets when none is given and it has no \
             parent (`--parent none`, or started outside a thread).",
        ),
        Some(model) => out.push_str(&format!(
            "A new thread here with no model given and no parent (`--parent none`, or started \
             outside a thread) gets `{model}`, which isn't in its provider's list above."
        )),
        None => out.push_str(
            "No provider is ready, so a new thread here with no model given has none yet.",
        ),
    }
    out.trim_end().to_owned()
}

/// `hal models --json`: the same, as data. Each provider's `accounts` is
/// its own field (§2), apart from its models.
pub fn json(providers: &[Provider], default: Option<&str>) -> serde_json::Value {
    let providers: Vec<serde_json::Value> = providers
        .iter()
        .filter(|p| !p.id.is_empty())
        .map(|p| {
            let (state, why) = match &p.state {
                State::Ready => ("ready", None),
                State::Stale => ("refreshing", None),
                State::Unknown => ("unknown", None),
                State::Off => ("off", None),
                State::Unavailable(why) => ("unavailable", Some(why.trim())),
            };
            let models: Vec<serde_json::Value> = p
                .models
                .iter()
                .map(|m| {
                    serde_json::json!({
                        "id": format!("{}:{}", p.id, m.value),
                        "name": m.display_name,
                        "efforts": m.effort_levels,
                    })
                })
                .collect();
            let mut out = serde_json::json!({
                "id": p.id,
                "name": p.name,
                "state": state,
                "models": models,
                "prefixes": p.prefixes,
            });
            if let Some(why) = why.filter(|w| !w.is_empty()) {
                out["why"] = why.into();
            }
            if !p.accounts.is_empty() {
                out["accounts"] = serde_json::json!(p.accounts);
            }
            out
        })
        .collect();
    serde_json::json!({ "providers": providers, "default": default })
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
        Provider {
            id: id.into(),
            name: id.into(),
            state,
            models,
            prefixes: Vec::new(),
            accounts: Vec::new(),
        }
    }

    fn providers() -> Vec<Provider> {
        let mut claude = provider(
            "hal.claude",
            State::Ready,
            vec![model("opus", &["low", "high"]), model("sonnet", &["low", "high"])],
        );
        claude.prefixes = vec!["claude-".into(), "arn:".into()];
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
        check(model, None, &providers()).unwrap_or_else(|err| panic!("{model}: {err}"))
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
        // Nor is an ARN's: Claude takes those by prefix, not by default.
        let arn = "arn:aws:bedrock:us-east-1:123:inference-profile/x";
        assert_eq!(ok(arn), format!("hal.claude:{arn}"));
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
        // Nothing is anyone's by default, not even with a colon.
        let err = check("hal.nope:gpt-6.2-astra", None, &providers()).unwrap_err();
        assert!(err.starts_with("No provider that's on offers"), "{err}");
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
            check("gpt-6.2-astra", Some("xhigh"), &p).as_deref(),
            Ok("hal.codex:gpt-6.2-astra")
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
    fn a_refreshing_provider_is_checked_against_its_last_list() {
        let mut p = providers();
        p[1].state = State::Stale;
        assert_eq!(
            check("gpt-6.2-astra", Some("xhigh"), &p).as_deref(),
            Ok("hal.codex:gpt-6.2-astra")
        );
        assert!(check("gpt-6.2-astra", Some("max"), &p).is_err());
        assert!(check("hal.codex:gpt-9", None, &p).is_err());
    }

    #[test]
    fn a_provider_with_no_list_yet_refuses_bare_ids_at_once() {
        let mut p = providers();
        p[1].state = State::Unknown;
        p[1].models.clear();
        let err = check("gpt-6.2-astra", None, &p).unwrap_err();
        assert!(err.contains("still waiting on hal.codex to list models"), "{err}");
        assert!(err.contains("`<provider>:gpt-6.2-astra`"), "{err}");
        // Named with it: goes ahead unchecked.
        assert_eq!(
            check("hal.codex:gpt-6.2-astra", None, &p).as_deref(),
            Ok("hal.codex:gpt-6.2-astra")
        );
        // What another provider offers is still known.
        assert_eq!(check("opus", None, &p).as_deref(), Ok("hal.claude:opus"));
    }

    #[test]
    fn the_list_names_qualified_ids_efforts_and_the_default() {
        let out = list(&providers(), Some("hal.claude:sonnet"));
        assert!(out.contains("hal.claude (hal.claude)\n"), "{out}");
        assert!(out.contains("  hal.claude:opus    effort: low, high\n"), "{out}");
        assert!(out.contains("  hal.claude:sonnet  effort: low, high  [default]\n"), "{out}");
        assert!(out.contains(
            "Also takes `hal.claude:<id>` for unlisted ids starting with claude-, arn:."
        ));
        assert!(out.contains("  hal.antigravity:gemini-4-neon    effort: not listed\n"), "{out}");
        assert!(out.contains("  hal.local:qwen3:8b  effort: not listed"), "{out}");
        assert_eq!(out.matches("  [default]").count(), 1, "{out}");
        // Every id it lists is one the check takes.
        for line in out.lines().filter(|l| l.starts_with("  hal.")) {
            let id = line.split_whitespace().next().unwrap_or_default();
            assert_eq!(check(id, None, &providers()), Ok(id.to_owned()), "{line}");
        }
    }

    #[test]
    fn the_list_says_why_a_provider_offers_nothing() {
        let mut all = providers();
        all[1].state = State::Off;
        all[2].state = State::Unavailable("Run `agy login` first.".into());
        all[3].state = State::Unknown;
        all.push(provider("", State::Unknown, Vec::new()));
        let out = list(&all, None);
        assert!(out.contains("hal.codex (hal.codex): off (turn it on in Settings › Providers)."));
        assert!(out.contains("hal.antigravity (hal.antigravity): not available: Run `agy login`"));
        assert!(out.contains("hal.local (hal.local): still finding out what it offers."), "{out}");
        assert!(out.contains("Still loading the app's plugins"));
        assert!(!out.contains("gpt-6.2-astra") && !out.contains("[default]"), "{out}");
        assert!(out.ends_with("a new thread here with no model given has none yet."), "{out}");
        assert!(list(&[], None).starts_with("No providers.\n\nNo provider is ready"));
    }

    #[test]
    fn a_default_no_row_shows_gets_its_own_line() {
        let out = list(&providers(), Some("hal.claude:claude-old-1"));
        assert!(!out.contains("[default]"), "{out}");
        assert!(out.ends_with(
            "gets `hal.claude:claude-old-1`, which isn't in its provider's list above."
        ));
        let marked = list(&providers(), Some("hal.codex:gpt-6.2-astra"));
        assert!(marked.ends_with("(`--parent none`, or started outside a thread)."), "{marked}");
    }

    #[test]
    fn accounts_get_one_metadata_line_and_their_own_json_field() {
        let mut all = providers();
        all[0].accounts = vec![
            AccountLine { id: "main".into(), name: "Main".into(), default: true },
            AccountLine { id: "work".into(), name: "Work".into(), default: false },
        ];
        let out = list(&all, None);
        assert!(out.contains("  # accounts: main (Main, default) · work (Work)\n"), "{out}");
        assert_eq!(out.matches("# accounts").count(), 1, "{out}");
        // The model lines are as before, and the check takes none of the line.
        assert!(out.contains("  hal.claude:opus    effort: low, high\n"), "{out}");
        let json = json(&all, Some("hal.claude:opus"));
        let claude = &json["providers"][0];
        assert_eq!(claude["accounts"][1]["id"], "work");
        assert_eq!(claude["accounts"][0]["default"], true);
        assert!(claude["models"].as_array().is_some_and(|m| m.len() == 2));
        assert!(json["providers"][1].get("accounts").is_none());
        assert_eq!(json["default"], "hal.claude:opus");
    }

    #[test]
    fn edit_distance_counts_edits() {
        assert_eq!(edit_distance("opus", "opus"), 0);
        assert_eq!(edit_distance("opsu", "opus"), 2);
        assert_eq!(edit_distance("sonet", "sonnet"), 1);
        assert_eq!(edit_distance("", "abc"), 3);
    }
}
