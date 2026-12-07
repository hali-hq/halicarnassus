//! One-shot model calls that share the mini-agent’s model choice.
use std::time::Duration;

use super::{AgentEvent, ContentBlock, plugins};
use futures::{
    StreamExt as _,
    future::{Either, select as race},
};
use gpui::{App, Task};

const TITLE_PROMPT: &str = "You name chat threads. Reply with only a short title (2 to 6 words) \
for the conversation that starts with the user's message below. No quotes, no trailing \
punctuation, no preamble. Use the message's language. Don't answer or act on the message.";

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Model {
    pub provider: String,
    pub model: String,
    pub utility: Option<super::protocol::Utility>,
    /// The provider account it runs on (`None`: a provider without
    /// accounts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// The saved choice (with its saved account), else the thread's provider.
/// For a helper on a thread's content: an explicit pair wins, account
/// included; a choice of the thread's provider without an account takes the
/// thread's (`thread_account`), so the content stays on its account; one of
/// another provider without an account, that provider's `main`; following
/// the thread, the thread's (docs/design/provider-accounts.md §2).
pub fn select(
    choice: Option<&str>,
    choice_account: Option<&str>,
    provider: Option<&str>,
    thread_account: Option<&str>,
    cx: &App,
) -> Option<Model> {
    let account_for =
        |p: &str, saved: Option<&str>| helper_account(p, saved, provider, thread_account);
    let chosen = choice.and_then(|c| c.split_once(':')).and_then(|(p, m)| {
        let model = plugins::utility_model(p, Some(m), cx)?;
        Some(Model { account: account_for(p, choice_account), ..model })
    });
    chosen.or_else(|| {
        let p = provider?;
        let model = plugins::utility_model(p, None, cx)?;
        Some(Model { account: account_for(p, None), ..model })
    })
}

/// The account a helper on provider `p` runs on (§2 "The utility-model
/// setting"): the one saved with the choice wins; with none, the thread's
/// own when the helper runs on the thread's `provider`; else `p`'s main.
/// None for a provider without accounts.
fn helper_account(
    p: &str,
    saved: Option<&str>,
    provider: Option<&str>,
    thread_account: Option<&str>,
) -> Option<String> {
    if !super::accounts::keeps_accounts(p) {
        return None;
    }
    let account = saved.or_else(|| thread_account.filter(|_| Some(p) == provider));
    Some(account.unwrap_or(super::accounts::MAIN).to_owned())
}

pub fn title(
    model: Model,
    text: &str,
    source: Option<String>,
    cx: &mut App,
) -> Task<Option<String>> {
    let excerpt: String = text.chars().take(2000).collect();
    cx.spawn(async move |cx| {
        let (_session, mut events) = plugins::PluginSession::utility(
            &model.provider,
            &model.model,
            TITLE_PROMPT,
            excerpt,
            source,
            model.account.clone(),
        )
        .ok()?;
        let result =
            race(events.next(), cx.background_executor().timer(Duration::from_secs(60))).await;
        match result {
            Either::Left((Some(AgentEvent::Assistant { blocks, .. }), _)) => {
                blocks.iter().find_map(|b| match b {
                    ContentBlock::Text { text } => clean_title(text),
                    _ => None,
                })
            }
            Either::Left((Some(AgentEvent::CommandFailed { error, .. }), _)) => {
                log!("thread title: {error}");
                None
            }
            _ => None,
        }
    })
}

/// First non-empty line, without wrapping quotes, a "Title:" label or a
/// trailing full stop, capped at 60 characters.
fn clean_title(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.strip_prefix("Title:").unwrap_or(line).trim();
    let line = line
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '*' | '“' | '”'))
        .trim_end_matches('.')
        .trim();
    if line.is_empty() {
        return None;
    }
    let mut title: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        title.push('…');
    }
    Some(title)
}

#[cfg(test)]
mod title_tests {
    use super::{clean_title, helper_account};

    #[test]
    fn helpers_run_on_the_threads_account_unless_one_was_chosen() {
        let claude = Some("hal.claude");
        // A Work thread, the setting naming Claude Code with Personal: Personal.
        let chosen = helper_account("hal.claude", Some("personal"), claude, Some("work"));
        assert_eq!(chosen.as_deref(), Some("personal"));
        // With the setting's account left out: the thread's, Work.
        assert_eq!(
            helper_account("hal.claude", None, claude, Some("work")).as_deref(),
            Some("work")
        );
        // Another provider's helper with none chosen: that provider's main.
        assert_eq!(
            helper_account("hal.codex", None, claude, Some("work")).as_deref(),
            Some("main")
        );
        // Providers without accounts: none.
        assert_eq!(helper_account("hal.local", Some("work"), claude, Some("work")), None);
    }

    #[test]
    fn cleans_model_output() {
        assert_eq!(clean_title("\n\"Fix the sidebar.\"\n").as_deref(), Some("Fix the sidebar"));
        assert_eq!(clean_title("Title: Haiku thread names").as_deref(), Some("Haiku thread names"));
        assert_eq!(clean_title("  \n \n"), None);
        assert_eq!(clean_title(&"a".repeat(70)).map(|t| t.chars().count()), Some(61));
    }
}
