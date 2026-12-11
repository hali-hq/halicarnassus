//! Accounts, as each provider publishes them: one value per provider on
//! [`CHANNEL`], under [`KEY`], so the publisher's id says whose they are.
//! The value is `{"default": id, "list": [{"id", "name", "initials", "env",
//! "models"}]}`: `env` is the variables a new thread on the account starts
//! with (the host copies them in at its first launch, under the thread's
//! own), and `models` the bare ids (`opus`) the account offers, empty for
//! all of the provider's. Where an account keeps its data is the
//! provider's business: it isn't published.
//!
//! A thread names its account by id (ids can repeat across providers); one
//! naming none, or one that's gone, runs on the default ([`Accounts::resolve`]).

use crate::{channels, json::Value};

/// Where providers publish their accounts.
pub const CHANNEL: &str = "hal.accounts/v1";
/// The key each provider publishes its list under.
pub const KEY: &str = "list";

/// One of a provider's accounts. Made with [`Account::new`] outside this
/// crate, so a field added later breaks no reader.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct Account {
    /// What threads name it by; unique within its provider.
    pub id: String,
    /// What the user called it ("Work").
    pub name: String,
    /// Its badge ("W").
    pub initials: String,
    /// The models it offers: bare ids (`opus`), or another computer's full
    /// values (`hal.claude:claude-opus-5-5`); empty: all of its provider's.
    pub models: Vec<String>,
    /// The variables its new threads start with.
    pub env: Vec<(String, String)>,
}

/// One provider's accounts. Made with [`Accounts::new`] outside this crate.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct Accounts {
    /// The provider's plugin id (`hal.claude`).
    pub provider: String,
    /// The account a thread naming none runs on.
    pub default: String,
    /// In the provider's order.
    pub list: Vec<Account>,
}

impl Account {
    /// Account `id` named `name`, with no initials, models or variables.
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self { id: id.into(), name: name.into(), ..Self::default() }
    }
}

impl Accounts {
    /// Provider `provider`'s accounts `list`, `default` first choice.
    pub fn new(
        provider: impl Into<String>,
        default: impl Into<String>,
        list: Vec<Account>,
    ) -> Self {
        Self { provider: provider.into(), default: default.into(), list }
    }

    /// Every provider's list, by provider id.
    pub fn load_all() -> Vec<Self> {
        channels::published(CHANNEL, None)
            .into_iter()
            .filter(|v| v.key == KEY)
            .filter_map(|v| Self::parse(&v.plugin, &v.value))
            .collect()
    }

    /// Provider `provider`'s list, as published (`value`).
    pub fn parse(provider: &str, value: &str) -> Option<Self> {
        let value = Value::parse(value)?;
        let field = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let strings = |v: Option<&Value>| -> Vec<String> {
            let list = v.and_then(Value::as_array).into_iter().flatten();
            list.filter_map(Value::as_str).map(str::to_owned).collect()
        };
        let env = |v: Option<&Value>| -> Vec<(String, String)> {
            let env = v.and_then(Value::as_object).into_iter().flatten();
            env.filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect()
        };
        let list = value.get("list").and_then(Value::as_array).into_iter().flatten();
        let list = list
            .map(|a| Account {
                id: field(a, "id"),
                name: field(a, "name"),
                initials: field(a, "initials"),
                models: strings(a.get("models")),
                env: env(a.get("env")),
            })
            .filter(|a| !a.id.is_empty())
            .collect();
        Some(Self { provider: provider.to_owned(), default: field(&value, "default"), list })
    }

    /// Whether there's a choice to make (more than one account).
    pub fn several(&self) -> bool {
        self.list.len() > 1
    }

    /// The account `id`, else the default, else the first: the one a thread
    /// naming `id` runs on.
    pub fn resolve(&self, id: Option<&str>) -> Option<&Account> {
        let find = |id: &str| self.list.iter().find(|a| a.id == id);
        id.and_then(find).or_else(|| find(&self.default)).or_else(|| self.list.first())
    }

    /// Whether account `account` offers `model` (`<provider>:<id>`, or
    /// bare): all do when it lists none.
    pub fn offers(&self, account: &Account, model: &str) -> bool {
        let bare = model.strip_prefix(&self.provider).and_then(|m| m.strip_prefix(':'));
        account.models.is_empty()
            || account.models.iter().any(|m| m == model || Some(m.as_str()) == bare)
    }
}

/// The list of `provider` among `all`.
pub fn of<'a>(all: &'a [Accounts], provider: &str) -> Option<&'a Accounts> {
    all.iter().find(|a| a.provider == provider)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_providers_list_and_resolves_the_default() {
        let json = r#"{"default":"work","list":[
            {"id":"main","name":"Main","initials":"M","dir":"/a"},
            {"id":"work","name":"Work","initials":"W","models":["opus","qwen3:8b"],
             "env":{"EXAMPLE_FLAG":"1","BAD":2}},
            {"name":"No id"}]}"#;
        let accounts = Accounts::parse("hal.claude", json).unwrap();
        assert_eq!(accounts.provider, "hal.claude");
        assert_eq!(accounts.list.len(), 2, "one with no id is dropped");
        assert!(accounts.several());
        assert_eq!(accounts.resolve(None).unwrap().id, "work");
        assert_eq!(accounts.resolve(Some("main")).unwrap().id, "main");
        assert_eq!(accounts.resolve(Some("gone")).unwrap().id, "work", "a removed one");
        let work = accounts.resolve(None).unwrap();
        assert_eq!(work.env, [("EXAMPLE_FLAG".to_owned(), "1".to_owned())]);
        assert!(accounts.offers(work, "hal.claude:qwen3:8b"));
        assert!(accounts.offers(work, "opus"));
        assert!(!accounts.offers(work, "hal.claude:sonnet"));
        assert!(!accounts.offers(work, "hal.codex:opus"), "another provider's");
        let main = accounts.resolve(Some("main")).unwrap();
        assert!(accounts.offers(main, "hal.claude:sonnet"), "an empty list offers all");
        // Another computer's full values.
        let remote = Account { models: vec!["hal.claude:claude-opus-5-5".into()], ..main.clone() };
        assert!(accounts.offers(&remote, "hal.claude:claude-opus-5-5"));
        assert!(!accounts.offers(&remote, "hal.claude:claude-sonnet-5-5"));
        assert!(Accounts::parse("p", "not json").is_none());
        assert!(Accounts::parse("p", "{}").unwrap().resolve(None).is_none());
    }

    /// Two providers can use the same account id: each list is its own.
    #[test]
    fn ids_can_repeat_across_providers() {
        let all = [
            Accounts::parse(
                "hal.claude",
                r#"{"default":"work","list":[{"id":"work","name":"Claude work"}]}"#,
            )
            .unwrap(),
            Accounts::parse(
                "hal.codex",
                r#"{"default":"work","list":[{"id":"work","name":"Codex work"}]}"#,
            )
            .unwrap(),
        ];
        let name =
            |p: &str| of(&all, p).and_then(|a| a.resolve(Some("work"))).map(|a| a.name.clone());
        assert_eq!(name("hal.claude").as_deref(), Some("Claude work"));
        assert_eq!(name("hal.codex").as_deref(), Some("Codex work"));
        assert_eq!(name("hal.antigravity"), None);
    }
}
