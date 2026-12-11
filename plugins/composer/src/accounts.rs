//! Providers' accounts, as each publishes them (`hal_sdk::accounts`), or,
//! for a thread on another computer, as that computer lists them: the
//! model menu lists a provider's models once per account, and the model
//! chip wears the thread's account's initials, once its provider has more
//! than one.

use hal_sdk::{host, models::CLAUDE};

pub(crate) use hal_sdk::accounts::{Account, Accounts, CHANNEL, of};

/// Remote thread (or draft) `thread`'s computer's accounts, by provider,
/// each the default first (none until they've come).
pub(crate) fn remote(thread: &str) -> Vec<Accounts> {
    by_provider(host::remote_accounts(thread))
}

/// `remote-accounts`' list by provider: each account names the models it
/// offers, and its provider is theirs (ids can repeat across providers).
/// The first of each provider's is its default.
fn by_provider(listed: Vec<host::RemoteAccount>) -> Vec<Accounts> {
    let mut out: Vec<Accounts> = Vec::new();
    for a in listed {
        let Some(provider) = a.models.first().map(|m| remote_provider(m).to_owned()) else {
            continue;
        };
        let mut account = Account::new(a.id, a.name);
        account.initials = a.initials;
        account.models = a.models;
        match out.iter_mut().find(|p| p.provider == provider) {
            Some(p) => p.list.push(account),
            None => out.push(Accounts::new(&provider, account.id.clone(), vec![account])),
        }
    }
    out
}

/// A remote model value's provider: up to its first `:`, Claude's
/// without one.
pub(crate) fn remote_provider(value: &str) -> &str {
    value.split_once(':').map_or(CLAUDE, |(provider, _)| provider)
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

    fn listed(id: &str, name: &str, models: &[&str]) -> host::RemoteAccount {
        host::RemoteAccount {
            id: id.into(),
            name: name.into(),
            initials: name.chars().take(1).collect(),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
        }
    }

    /// The same id under two providers stays two accounts, each under the
    /// provider its models name, each provider's first its default.
    #[test]
    fn remote_accounts_group_by_their_models_provider() {
        let grouped = by_provider(vec![
            listed("work", "Work", &["hal.claude:claude-opus-5-5", "hal.claude:qwen3:8b"]),
            listed("home", "Home", &["hal.claude:claude-opus-5-5"]),
            listed("spare", "Spare", &["hal.codex:gpt-6"]),
            listed("work", "Codex work", &["hal.codex:gpt-6"]),
            listed("none", "No models", &[]),
        ]);
        let by: Vec<_> = grouped
            .iter()
            .map(|a| (a.provider.as_str(), a.default.as_str(), a.list.len()))
            .collect();
        assert_eq!(by, [("hal.claude", "work", 2), ("hal.codex", "spare", 2)]);
        let codex = of(&grouped, "hal.codex").unwrap();
        let work = codex.resolve(Some("work")).unwrap();
        assert_eq!(work.name, "Codex work");
        assert!(codex.offers(work, "hal.codex:gpt-6"));
        let claude = of(&grouped, CLAUDE).unwrap();
        assert_eq!(claude.resolve(Some("work")).unwrap().name, "Work");
        assert!(!claude.offers(&claude.list[1], "hal.claude:qwen3:8b"), "Home lists its own");
        assert!(by_provider(Vec::new()).is_empty());
    }
}
