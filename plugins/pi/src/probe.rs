//! Finding Pi, its back ends and their models, outside any thread:
//!
//! - `pi --version` says whether it's installed ([`version`]).
//! - A short-lived `pi --mode rpc --no-session` lists the models every back
//!   end that's signed in offers (`get_available_models`, [`models`]).
//! - `pi auth check --provider <b> --json` says whether each back end is
//!   ready ([`auth`]), for the known ones and any that has models. Sign-in
//!   never waits for the model list.

use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    agent,
    json::{Persist, Value},
    persist,
    usage::ModelRate,
};

/// Back ends Sign in is offered for even before they have models: Pi's
/// subscriptions and the common API-key ones.
pub const KNOWN_BACKENDS: &[&str] = &[
    "anthropic",
    "openai",
    "openai-codex",
    "github-copilot",
    "google",
    "google-ai-ultra",
    "openrouter",
    "xai",
    "mistral",
    "groq",
    "deepseek",
    "kimi-coding",
    "zai",
    "opencode-go",
    "amazon-bedrock",
];

/// One model Pi offers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PiModel {
    /// Pi's provider: the back end it runs on.
    pub backend: String,
    /// Its id there.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Its context window, in tokens (0: not said).
    pub context: u64,
    /// The thinking levels it takes (none: it doesn't reason).
    pub effort_levels: Vec<String>,
    /// What it costs, if Pi says.
    pub rate: Option<ModelRate>,
}
persist!(PiModel { backend, id, name, context, effort_levels, rate });

/// Pi's thinking levels up to `high`: offered unless the model's map hides
/// them (`null`).
const LEVELS: [&str; 5] = ["off", "minimal", "low", "medium", "high"];
/// Levels offered only when the map gives them a value.
const OPT_IN: [&str; 2] = ["xhigh", "max"];

/// A model's thinking levels, from `reasoning` and `thinkingLevelMap`.
pub fn effort_levels(model: &Value) -> Vec<String> {
    if model.get("reasoning").and_then(Value::as_bool) != Some(true) {
        return Vec::new();
    }
    let map = model.get("thinkingLevelMap");
    let said = |level: &str| map.and_then(|m| m.get(level));
    let base = LEVELS.into_iter().filter(|l| !said(l).is_some_and(Value::is_null));
    let extra = OPT_IN.into_iter().filter(|l| said(l).and_then(Value::as_str).is_some());
    base.chain(extra).map(str::to_owned).collect()
}

/// A model's `cost` (USD per million tokens). Pi's cache writes have one
/// price, so both lifetimes get it.
pub fn rate(model: &Value) -> Option<ModelRate> {
    let cost = model.get("cost")?;
    let per = |key: &str| cost.get(key).and_then(Value::as_f64);
    let write = per("cacheWrite");
    Some(ModelRate::new(per("input")?, per("output")?, per("cacheRead"), write, write))
}

impl PiModel {
    /// Our value for it: `<back end>/<id>`.
    pub fn value(&self) -> String {
        format!("{}/{}", self.backend, self.id)
    }

    /// As the picker lists it, under its back end.
    pub fn to_model(&self) -> agent::Model {
        agent::Model {
            value: self.value(),
            display_name: if self.name.is_empty() { self.id.clone() } else { self.name.clone() },
            description: self.id.clone(),
            effort_levels: self.effort_levels.clone(),
            group: Some(self.backend.clone()),
        }
    }

    /// `claude-sonnet-4-5 · 200k`: the raw id and window, for Settings.
    pub fn hint(&self) -> String {
        match self.context {
            0 => self.id.clone(),
            n if n >= 1_000_000 && n % 1_000_000 == 0 => {
                format!("{} · {}M", self.id, n / 1_000_000)
            }
            n => format!("{} · {}k", self.id, n / 1000),
        }
    }
}

/// `pi --version`'s output: the version, if it printed one.
pub fn version(output: &str) -> Option<String> {
    let line = output.lines().map(str::trim).find(|l| !l.is_empty())?;
    let version = line.rsplit(' ').next()?.trim_start_matches('v');
    version.chars().next().is_some_and(|c| c.is_ascii_digit()).then(|| version.to_owned())
}

/// The model list in the probe's output, if its answer came; else the lines
/// that weren't protocol records (what went wrong).
pub fn models(lines: &[String]) -> Result<Vec<PiModel>, Vec<String>> {
    let mut other = Vec::new();
    for line in lines {
        let Some(record) = Value::parse(line) else {
            if !line.trim().is_empty() {
                other.push(line.clone());
            }
            continue;
        };
        if record.get("command").and_then(Value::as_str) != Some("get_available_models") {
            continue;
        }
        if record.get("success").and_then(Value::as_bool) != Some(true) {
            let error = record.get("error").and_then(Value::as_str).unwrap_or("no reason given");
            other.push(format!("Pi couldn't list its models: {error}"));
            continue;
        }
        let list = record.get("data").and_then(|d| d.get("models")).and_then(Value::as_array);
        let text = |m: &Value, key: &str| {
            m.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
        };
        return Ok(list
            .into_iter()
            .flatten()
            .map(|m| PiModel {
                backend: text(m, "provider"),
                id: text(m, "id"),
                name: text(m, "name"),
                context: m.get("contextWindow").and_then(u64::from_json).unwrap_or_default(),
                effort_levels: effort_levels(m),
                rate: rate(m),
            })
            .filter(|m| !m.backend.is_empty() && !m.id.is_empty())
            .collect());
    }
    Err(other)
}

/// `pi auth check --json` lines: back end → ready.
pub fn auth(output: &str) -> BTreeMap<String, bool> {
    output
        .lines()
        .filter_map(Value::parse)
        .filter_map(|v| {
            let backend = v.get("provider")?.as_str()?.to_owned();
            let ready = v.get("status").and_then(Value::as_str) == Some("ready");
            Some((backend, ready))
        })
        .collect()
}

/// The back ends to check: the known ones, those with models, and those of
/// ticked models.
pub fn backends(models: &[PiModel], ticked: &BTreeSet<String>) -> Vec<String> {
    let mut all: BTreeSet<String> = KNOWN_BACKENDS.iter().map(|b| (*b).to_owned()).collect();
    all.extend(models.iter().map(|m| m.backend.clone()));
    all.extend(ticked.iter().filter_map(|v| v.split_once('/')).map(|(b, _)| b.to_owned()));
    all.into_iter().collect()
}

/// The command that signs in to `backend`, as Terminal runs it.
pub fn sign_in(backend: &str) -> Vec<String> {
    ["pi", "auth", "login", backend].map(str::to_owned).into()
}

/// The shell script that checks every back end at once (`$@`), one JSON
/// line each.
pub const AUTH_SCRIPT: &str =
    r#"for b in "$@"; do pi auth check --provider "$b" --json & done; wait"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_read_from_pi_version() {
        assert_eq!(version("1.10.0\n").as_deref(), Some("1.10.0"));
        assert_eq!(version("pi v0.19.4").as_deref(), Some("0.19.4"));
        assert_eq!(version("").as_deref(), None);
        assert_eq!(version("sh: pi: command not found").as_deref(), None);
    }

    #[test]
    fn models_come_from_the_answer_or_say_what_went_wrong() {
        let ok = [
            r#"{"type":"extension_ui_request","id":"n","method":"notify","message":"hi"}"#.to_owned(),
            r#"{"id":"models","type":"response","command":"get_available_models","success":true,"data":{"models":[{"id":"org/model:free","name":"Model (free)","provider":"openrouter","contextWindow":200000},{"id":"","provider":"x"}]}}"#.to_owned(),
        ];
        let found = models(&ok).unwrap();
        assert_eq!(found.len(), 1, "one without an id is left out");
        assert_eq!(found[0].value(), "openrouter/org/model:free");
        assert_eq!(found[0].hint(), "org/model:free · 200k");
        let m = found[0].to_model();
        assert_eq!(
            (m.group.as_deref(), m.display_name.as_str()),
            (Some("openrouter"), "Model (free)")
        );

        let failed =
            [r#"Error: Failed to load extension "/x/ext.ts": boom"#.to_owned(), String::new()];
        assert_eq!(
            models(&failed),
            Err(vec![r#"Error: Failed to load extension "/x/ext.ts": boom"#.to_owned()])
        );
        let refused = [r#"{"id":"models","type":"response","command":"get_available_models","success":false,"error":"no"}"#.to_owned()];
        assert_eq!(models(&refused), Err(vec!["Pi couldn't list its models: no".to_owned()]));
        assert_eq!(models(&[]), Err(vec![]));
    }

    fn parse(text: &str) -> Value {
        Value::parse(text).unwrap()
    }

    #[test]
    fn effort_levels_follow_the_thinking_level_map() {
        let levels = |json: &str| effort_levels(&parse(json));
        // No map: off to high.
        assert_eq!(levels(r#"{"reasoning":true}"#), ["off", "minimal", "low", "medium", "high"]);
        // A level mapped to another value stays; null hides it; xhigh and max
        // only with a value.
        assert_eq!(
            levels(
                r#"{"reasoning":true,"thinkingLevelMap":{"off":null,"minimal":"low","xhigh":"xhigh","max":null}}"#
            ),
            ["minimal", "low", "medium", "high", "xhigh"]
        );
        assert_eq!(
            levels(r#"{"reasoning":true,"thinkingLevelMap":{"max":"max"}}"#),
            ["off", "minimal", "low", "medium", "high", "max"]
        );
        // A model that doesn't reason has none.
        assert!(levels(r#"{"reasoning":false,"thinkingLevelMap":{"xhigh":"xhigh"}}"#).is_empty());
        assert!(levels("{}").is_empty());
    }

    #[test]
    fn prices_come_from_the_cost_fields() {
        let r = rate(&parse(
            r#"{"cost":{"input":2,"output":10,"cacheRead":0.2,"cacheWrite":2.5,"tiers":[]}}"#,
        ))
        .unwrap();
        assert_eq!(r, ModelRate::new(2.0, 10.0, Some(0.2), Some(2.5), Some(2.5)));
        assert_eq!(rate(&parse(r#"{"id":"m"}"#)), None, "no cost fields: no price");
        assert_eq!(rate(&parse(r#"{"cost":{"output":1}}"#)), None);
        let found = models(&[r#"{"id":"models","type":"response","command":"get_available_models","success":true,"data":{"models":[{"id":"m","provider":"b","reasoning":true,"thinkingLevelMap":{"off":null},"cost":{"input":1,"output":2}}]}}"#.to_owned()]).unwrap();
        assert_eq!(found[0].to_model().effort_levels, ["minimal", "low", "medium", "high"]);
        assert_eq!(found[0].rate, Some(ModelRate::new(1.0, 2.0, None, None, None)));
    }

    #[test]
    fn sign_in_state_comes_per_back_end() {
        let out = "{\"status\":\"ready\",\"provider\":\"openai-codex\",\"authType\":\"oauth\"}\n\
                   {\"status\":\"not_ready\",\"provider\":\"anthropic\",\"reason\":\"credentials_not_configured\"}\n\
                   noise\n";
        let auth = auth(out);
        assert_eq!(auth.get("openai-codex"), Some(&true));
        assert_eq!(auth.get("anthropic"), Some(&false));
        assert_eq!(auth.len(), 2);
    }

    /// Sign-in never waits for models: every known back end is offered, plus
    /// those with models and those of ticked models.
    #[test]
    fn back_ends_are_known_ones_plus_what_models_name() {
        let models = [PiModel { backend: "my-proxy".into(), id: "m".into(), ..PiModel::default() }];
        let ticked: BTreeSet<String> = ["old-backend/m".to_owned()].into();
        let all = backends(&models, &ticked);
        assert!(all.contains(&"anthropic".to_owned()) && all.contains(&"my-proxy".to_owned()));
        assert!(all.contains(&"old-backend".to_owned()));
        assert!(backends(&[], &BTreeSet::new()).len() == KNOWN_BACKENDS.len());
        assert_eq!(sign_in("openrouter"), ["pi", "auth", "login", "openrouter"]);
    }
}
