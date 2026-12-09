//! Claude's accounts, as the Claude plugin publishes them (or, for a
//! thread on another computer, as that computer lists them): the model
//! menu lists Claude's models once per account, and the model chip wears
//! the thread's account's initials, once there's more than one.

use hal_sdk::{channels, host, json::Value};

/// Where `hal.claude` publishes `{"default", "list": [{"id", "name",
/// "initials", "dir", "env", "models"}]}`.
pub(crate) const CHANNEL: &str = "hal.claude.accounts/v1";

#[derive(Clone, Default)]
pub(crate) struct Account {
    pub id: String,
    pub name: String,
    pub initials: String,
    /// The model ids its folder's CLI lists (bare, `opus`), or another
    /// computer's full values (`hal.claude:claude-opus-5-5`); empty until
    /// it's been asked, or for all of Claude's.
    pub models: Vec<String>,
    /// The variables its new threads start with (none for another
    /// computer's: its menu has no Environment…).
    pub env: Vec<(String, String)>,
}

impl Account {
    /// Whether it lists `model` (`hal.claude:<id>`): all do until asked.
    pub(crate) fn offers(&self, model: &str) -> bool {
        let bare = model.strip_prefix("hal.claude:").unwrap_or(model);
        self.models.is_empty() || self.models.iter().any(|m| m == model || m == bare)
    }
}

#[derive(Clone, Default)]
pub(crate) struct Accounts {
    pub default: String,
    pub list: Vec<Account>,
}

impl Accounts {
    /// The published list (empty if Claude isn't running).
    pub(crate) fn load() -> Self {
        let value = channels::published(CHANNEL, None)
            .into_iter()
            .find(|v| v.plugin == "hal.claude")
            .and_then(|v| Value::parse(&v.value));
        let field = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let list = value
            .as_ref()
            .and_then(|v| v.get("list")?.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|a| Account {
                id: field(a, "id"),
                name: field(a, "name"),
                initials: field(a, "initials"),
                models: a
                    .get("models")
                    .and_then(Value::as_array)
                    .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default(),
                env: a
                    .get("env")
                    .and_then(Value::as_object)
                    .map(|env| {
                        let value =
                            |(k, v): (&String, &Value)| Some((k.clone(), v.as_str()?.into()));
                        env.iter().filter_map(value).collect()
                    })
                    .unwrap_or_default(),
            })
            .collect();
        Self { default: value.as_ref().map(|v| field(v, "default")).unwrap_or_default(), list }
    }

    /// Remote thread (or draft) `thread`'s computer's accounts, the default
    /// first (empty under two, or until they've come).
    pub(crate) fn remote(thread: &str) -> Self {
        let list: Vec<Account> = host::remote_accounts(thread)
            .into_iter()
            .map(|a| Account {
                id: a.id,
                name: a.name,
                initials: a.initials,
                models: a.models,
                env: Vec::new(),
            })
            .collect();
        Self { default: list.first().map(|a| a.id.clone()).unwrap_or_default(), list }
    }

    /// Whether there's a choice to make (more than one account).
    pub(crate) fn several(&self) -> bool {
        self.list.len() > 1
    }

    /// The account `id`, else the default, else the first: the one a thread
    /// naming `id` runs on.
    pub(crate) fn resolve(&self, id: Option<&str>) -> Option<&Account> {
        let find = |id: &str| self.list.iter().find(|a| a.id == id);
        id.and_then(find).or_else(|| find(&self.default)).or_else(|| self.list.first())
    }
}

/// A model row's id for `account`: the model, then the account.
pub(crate) fn row_id(model: &str, account: &str) -> String {
    format!("{model}\t{account}")
}

/// A row id's model and account ([`row_id`]).
pub(crate) fn split(id: &str) -> (&str, Option<&str>) {
    match id.split_once('\t') {
        Some((model, account)) => (model, Some(account)),
        None => (id, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_offers_what_its_folder_lists_or_everything_until_asked() {
        let local =
            Account { models: vec!["opus".into(), "qwen3:8b".into()], ..Account::default() };
        assert!(local.offers("hal.claude:qwen3:8b"));
        assert!(local.offers("hal.claude:opus"));
        assert!(!local.offers("hal.claude:sonnet"));
        assert!(Account::default().offers("hal.claude:sonnet"));
        // Another computer lists full values.
        let remote =
            Account { models: vec!["hal.claude:claude-opus-5-5".into()], ..Account::default() };
        assert!(remote.offers("hal.claude:claude-opus-5-5"));
        assert!(!remote.offers("hal.claude:claude-sonnet-5-5"));
    }
}
