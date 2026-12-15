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
}

/// An available explicit choice wins. Automatic follows the thread’s provider.
pub fn select(choice: Option<&str>, provider: Option<&str>, cx: &App) -> Option<Model> {
    choice
        .and_then(|c| c.split_once(':'))
        .and_then(|(p, m)| plugins::utility_model(p, Some(m), cx))
        .or_else(|| plugins::utility_model(provider?, None, cx))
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
            // A failed turn says why as its result.
            Either::Left((Some(AgentEvent::Result(r)), _)) if r.is_error => {
                log!("thread title: {}", r.result.as_deref().unwrap_or(&r.subtype));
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
    use super::clean_title;

    #[test]
    fn cleans_model_output() {
        assert_eq!(clean_title("\n\"Fix the sidebar.\"\n").as_deref(), Some("Fix the sidebar"));
        assert_eq!(clean_title("Title: Haiku thread names").as_deref(), Some("Haiku thread names"));
        assert_eq!(clean_title("  \n \n"), None);
        assert_eq!(clean_title(&"a".repeat(70)).map(|t| t.chars().count()), Some(61));
    }
}
