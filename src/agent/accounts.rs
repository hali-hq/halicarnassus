//! Accounts, as providers publish them: one list per provider on
//! [`CHANNEL`] (`hal_sdk::accounts` has the shape), keyed by the publisher.
//! A thread names its account by id, for its provider (ids can repeat
//! across providers), pinned at its first launch ([`Accounts::pin`]); one
//! whose account is gone runs on the default. A thread's first launch also
//! copies its account's variables into it ([`env_for`]). Where an account
//! keeps its data is the provider's business.

use std::collections::BTreeMap;

use gpui::App;
use serde::Deserialize;

/// Where providers publish their accounts (`plugins/sdk/src/accounts.rs`).
pub const CHANNEL: &str = "hal.accounts/v1";
/// The key each provider publishes its list under.
const KEY: &str = "list";

/// Read as `hal_sdk::accounts` reads it: missing fields are empty, `env`
/// keeps its string values only, and an account with no id is dropped
/// ([`parse`]).
#[derive(Debug, Default, Deserialize, PartialEq)]
pub struct Account {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub initials: String,
    /// The variables its new threads start with.
    #[serde(default, deserialize_with = "string_values")]
    pub env: BTreeMap<String, String>,
    /// The model ids it offers (bare: `opus`); empty: all of its provider's.
    #[serde(default)]
    pub models: Vec<String>,
}

#[derive(Debug, Default, Deserialize, PartialEq)]
pub struct Accounts {
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub list: Vec<Account>,
}

impl Accounts {
    /// The account `id`, else the default, else the first.
    pub fn resolve(&self, id: Option<&str>) -> Option<&Account> {
        let find = |id: &str| self.list.iter().find(|a| a.id == id);
        id.and_then(find).or_else(|| find(&self.default)).or_else(|| self.list.first())
    }

    /// The account a thread naming `id` is pinned to: `id` itself when
    /// set, else the default. Changing the default never moves a thread
    /// that has run: its first launch stores what it got.
    pub fn pin(&self, id: Option<&str>) -> Option<String> {
        id.map(str::to_owned).or_else(|| self.resolve(None).map(|a| a.id.clone()))
    }

    /// [`for_remote`] of this list.
    fn for_remote(&self, value: impl Fn(&str) -> String) -> Vec<hal_remote_proto::Account> {
        if self.list.len() < 2 {
            return Vec::new();
        }
        let first = self.resolve(None).map(|a| a.id.as_str());
        let with_models = |a: &Account| hal_remote_proto::Account {
            models: a.models.iter().map(|m| value(m)).collect(),
            ..a.to_proto()
        };
        let mut list: Vec<_> = self.list.iter().map(with_models).collect();
        list.sort_by_key(|a| Some(a.id.as_str()) != first);
        list
    }
}

impl Account {
    /// As a remote client sees it.
    pub fn to_proto(&self) -> hal_remote_proto::Account {
        hal_remote_proto::Account {
            id: self.id.clone(),
            name: self.name.clone(),
            initials: self.initials.clone(),
            models: Vec::new(),
        }
    }
}

/// `env`'s string values; anything else in it is left out.
fn string_values<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    let env = BTreeMap::<String, serde_json::Value>::deserialize(d)?;
    Ok(env.into_iter().filter_map(|(k, v)| Some((k, v.as_str()?.to_owned()))).collect())
}

/// A published list, without accounts that have no id.
fn parse(json: &str) -> Option<Accounts> {
    let mut accounts: Accounts = serde_json::from_str(json).ok()?;
    accounts.list.retain(|a| !a.id.is_empty());
    Some(accounts)
}

/// The list provider `provider` published, if it's running and has one.
pub fn published(provider: &str, cx: &App) -> Option<Accounts> {
    let values = crate::plugins::channels::published(CHANNEL, None, cx);
    let value = values.iter().find(|v| v.plugin == provider && v.key == KEY)?;
    parse(&value.value)
}

/// Every provider's list, by provider id.
pub fn all(cx: &App) -> Vec<(String, Accounts)> {
    let values = crate::plugins::channels::published(CHANNEL, None, cx);
    let values = values.iter().filter(|v| v.key == KEY);
    values.filter_map(|v| Some((v.plugin.clone(), parse(&v.value)?))).collect()
}

/// Whether provider `provider` lists account `id`.
pub fn lists(provider: &str, id: &str, cx: &App) -> bool {
    published(provider, cx).is_some_and(|a| a.list.iter().any(|a| a.id == id))
}

/// Whether a new thread on `model` (qualified; none: the default) can name
/// account `id`: the model's provider lists it, or with no model, some
/// provider does. `Err` says why not.
pub fn check_new(id: &str, model: Option<&str>, cx: &App) -> Result<(), String> {
    match model.and_then(super::plugins::provider_of) {
        Some(provider) if lists(&provider, id, cx) => Ok(()),
        Some(provider) => Err(format!(
            "There's no {} account `{id}` (`hal models` lists them).",
            super::plugins::name(Some(&provider))
        )),
        None if all(cx).iter().any(|(_, a)| a.list.iter().any(|a| a.id == id)) => Ok(()),
        None => Err(format!("There's no account `{id}` (`hal models` lists them).")),
    }
}

/// The account a thread on `provider` naming `account` is pinned to
/// ([`Accounts::pin`]); none while `provider` publishes no list.
pub fn pinned(provider: &str, account: Option<&str>, cx: &App) -> Option<String> {
    published(provider, cx).and_then(|accounts| accounts.pin(account))
}

/// The variables account `account` of `provider` ([`Accounts::resolve`])
/// gives a new thread; none while it publishes no list.
pub fn env_for(provider: &str, account: Option<&str>, cx: &App) -> BTreeMap<String, String> {
    published(provider, cx)
        .and_then(|accounts| Some(accounts.resolve(account)?.env.clone()))
        .unwrap_or_default()
}

/// The name of account `account` of `provider` ([`Accounts::resolve`]).
pub fn name_of(provider: &str, account: Option<&str>, cx: &App) -> Option<String> {
    published(provider, cx).and_then(|a| Some(a.resolve(account)?.name.clone()))
}

/// Claude's accounts to offer a remote client, the default first: none
/// unless there's more than one. Each lists its models as `value` turns a
/// provider and a bare id (`hal.claude`, `opus`) into the phone's
/// [`hal_remote_proto::Model::value`]. Shipped clients take this list as
/// Claude's.
pub fn for_remote(
    cx: &App,
    value: impl Fn(&str, &str) -> String,
) -> Vec<hal_remote_proto::Account> {
    let claude = super::CLAUDE;
    published(claude, cx).map(|a| a.for_remote(|m| value(claude, m))).unwrap_or_default()
}

/// Every provider's accounts to offer a remote client, as [`for_remote`]
/// gives Claude's: each provider with more than one, by provider id.
pub fn catalog_for_remote(
    cx: &App,
    value: impl Fn(&str, &str) -> String,
) -> Vec<hal_remote_proto::ProviderAccounts> {
    let mut all = all(cx);
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all.into_iter()
        .filter_map(|(provider, list)| {
            let accounts = list.for_remote(|m| value(&provider, m));
            (!accounts.is_empty())
                .then_some(hal_remote_proto::ProviderAccounts { provider, accounts })
        })
        .collect()
}

/// The account a thread on `provider` pinned to `id` runs on, as a remote
/// client sees it: none unless its provider has more than one.
pub fn remote_account(
    provider: &str,
    id: Option<&str>,
    cx: &App,
) -> Option<hal_remote_proto::Account> {
    let accounts = published(provider, cx).filter(|a| a.list.len() > 1)?;
    accounts.resolve(id).map(Account::to_proto)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publish(provider: &str, json: &str, cx: &mut App) {
        crate::plugins::channels::publish_for_test(provider, CHANNEL, KEY, json, cx);
    }

    /// The same malformed input the SDK's reader takes (`hal_sdk::accounts`):
    /// an account with no id is dropped, one with no name kept, a non-string
    /// variable left out.
    #[test]
    fn reads_what_the_sdk_reads() {
        let json = r#"{"default":"work","list":[
            {"id":"main","name":"Main","initials":"M","dir":"/a"},
            {"id":"work","name":"Work","initials":"W","models":["opus","qwen3:8b"],
             "env":{"EXAMPLE_FLAG":"1","BAD":2}},
            {"name":"No id"},
            {"id":"bare"}]}"#;
        let accounts = parse(json).unwrap();
        let ids: Vec<_> = accounts.list.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["main", "work", "bare"]);
        let work = accounts.resolve(None).unwrap();
        assert_eq!(work.env, BTreeMap::from([("EXAMPLE_FLAG".to_owned(), "1".to_owned())]));
        assert!(accounts.list[2].name.is_empty());
        assert!(parse("not json").is_none());
        assert!(parse("{}").unwrap().resolve(None).is_none());
    }

    #[test]
    fn a_thread_runs_on_its_account_else_the_default() {
        let accounts: Accounts = serde_json::from_str(
            r#"{"default":"work","list":[
                {"id":"main","name":"Main","initials":"M","dir":"/a"},
                {"id":"work","name":"Work","initials":"W","extra":1,
                 "models":["opus","qwen3:8b"],"env":{"EXAMPLE_FLAG":"1"}}]}"#,
        )
        .unwrap();
        assert!(accounts.resolve(Some("main")).unwrap().env.is_empty(), "stored before env");
        assert_eq!(accounts.resolve(None).unwrap().env["EXAMPLE_FLAG"], "1");
        assert_eq!(accounts.resolve(Some("removed")).unwrap().id, "work");
        assert_eq!(accounts.pin(None).as_deref(), Some("work"));
        assert_eq!(accounts.pin(Some("main")).as_deref(), Some("main"));
        assert_eq!(accounts.pin(Some("removed")).as_deref(), Some("removed"), "kept as named");
        assert_eq!(Accounts::default().pin(None), None);

        // A phone gets them the default first, with their initials and
        // their own models as it names them.
        let remote = accounts.for_remote(|m| format!("hal.claude:{m}"));
        let ids: Vec<_> = remote.iter().map(|a| (a.id.as_str(), a.initials.as_str())).collect();
        assert_eq!(ids, [("work", "W"), ("main", "M")]);
        assert_eq!(remote[0].models, ["hal.claude:opus", "hal.claude:qwen3:8b"]);
        assert!(remote[1].models.is_empty(), "empty: every model");
        assert!(Accounts::default().for_remote(|m| m.to_owned()).is_empty());
    }

    /// Each provider has its own list; the same id names a different
    /// account in each, and the remote list stays Claude's.
    #[test]
    fn each_provider_has_its_own_accounts() {
        let app = gpui::TestAppContext::single();
        app.update(|cx| {
            assert!(all(cx).is_empty());
            assert_eq!(pinned(super::super::CLAUDE, None, cx), None, "nothing published");
            publish(
                super::super::CLAUDE,
                r#"{"default":"main","list":[{"id":"main","name":"Main"},
                    {"id":"work","name":"Claude work","env":{"A":"1"}}]}"#,
                cx,
            );
            publish(
                "hal.codex",
                r#"{"default":"work","list":[{"id":"work","name":"Codex work","env":{"B":"2"}},
                    {"id":"spare","name":"Spare"}]}"#,
                cx,
            );
            assert_eq!(all(cx).len(), 2);
            assert_eq!(pinned("hal.claude", None, cx).as_deref(), Some("main"));
            assert_eq!(pinned("hal.codex", None, cx).as_deref(), Some("work"));
            assert_eq!(pinned("hal.antigravity", None, cx), None, "lists none");
            assert_eq!(name_of("hal.claude", Some("work"), cx).as_deref(), Some("Claude work"));
            assert_eq!(name_of("hal.codex", Some("work"), cx).as_deref(), Some("Codex work"));
            assert_eq!(env_for("hal.codex", Some("work"), cx)["B"], "2");
            assert!(lists("hal.codex", "spare", cx) && !lists("hal.claude", "spare", cx));
            let remote = for_remote(cx, |_, m| m.to_owned());
            let names: Vec<_> = remote.iter().map(|a| a.name.as_str()).collect();
            assert_eq!(names, ["Main", "Claude work"], "Claude's only");
            // The catalog: every provider's, each by its id, the default
            // first and its models as the phone names them.
            publish(
                "hal.codex",
                r#"{"default":"work","list":[{"id":"work","name":"Codex work","env":{"B":"2"}},
                    {"id":"spare","name":"Spare","models":["gpt-6"]}]}"#,
                cx,
            );
            publish("hal.antigravity", r#"{"list":[{"id":"only","name":"Only"}]}"#, cx);
            let catalog = catalog_for_remote(cx, |p, m| format!("{p}:{m}"));
            let by: Vec<_> = catalog
                .iter()
                .map(|p| {
                    (
                        p.provider.as_str(),
                        p.accounts.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
                    )
                })
                .collect();
            assert_eq!(
                by,
                [
                    ("hal.claude", vec!["Main", "Claude work"]),
                    ("hal.codex", vec!["Codex work", "Spare"])
                ],
                "one account: nothing to choose"
            );
            assert_eq!(catalog[1].accounts[1].models, ["hal.codex:gpt-6"]);
            assert_eq!(
                remote_account("hal.codex", Some("gone"), cx).map(|a| a.name).as_deref(),
                Some("Codex work"),
                "a removed account: the default"
            );
            // A new thread's account: its model's provider must list it.
            assert_eq!(check_new("spare", Some("hal.codex:gpt-5.5"), cx), Ok(()));
            let refused = check_new("spare", Some("hal.claude:opus"), cx).unwrap_err();
            assert!(refused.contains("account `spare`"), "{refused}");
            assert_eq!(check_new("spare", None, cx), Ok(()), "some provider lists it");
            assert!(check_new("nobody", None, cx).is_err());
        });
    }
}
