//! Providers' accounts, as each publishes them (`hal_sdk::accounts`), or,
//! for a thread on another computer, as that computer lists them: the
//! model menu lists a provider's models once per account, and the model
//! chip wears the thread's account's initials, once its provider has more
//! than one.

use hal_sdk::{host, models::CLAUDE};

pub(crate) use hal_sdk::accounts::{Account, Accounts, CHANNEL, of};

/// Remote thread (or draft) `thread`'s computer's accounts, the default
/// first (empty under two, or until they've come). `remote-accounts` lists
/// Claude's only.
pub(crate) fn remote(thread: &str) -> Accounts {
    let list: Vec<Account> = host::remote_accounts(thread)
        .into_iter()
        .map(|a| {
            let mut account = Account::new(a.id, a.name);
            account.initials = a.initials;
            account.models = a.models;
            account
        })
        .collect();
    let default = list.first().map(|a| a.id.clone()).unwrap_or_default();
    Accounts::new(CLAUDE, default, list)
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
