//! Selected references travel with an operation. Only the host adds context.
use super::{ClientError, HalClient, NewThreadOptions, Request, Response, Upload, proto};
use hal_call::sent::{issues, slug, split_thread_contexts};

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MentionIssue {
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub closed: bool,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MessageMention {
    /// UTF-16 code units, end exclusive, in the submitted text.
    pub start: i32,
    pub end: i32,
    pub thread: Option<String>,
    pub issue: Option<MentionIssue>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SentMessage {
    pub text: String,
    pub mentions: Vec<MessageMention>,
}

fn selections(items: Vec<MessageMention>) -> Result<Vec<proto::Mention>, ClientError> {
    items
        .into_iter()
        .map(|m| {
            let target = match (m.thread, m.issue) {
                (Some(id), None) => proto::MentionTarget::Thread(id),
                (None, Some(issue)) => {
                    proto::MentionTarget::Issue { repo: issue.repo, number: issue.number }
                }
                _ => {
                    return Err(ClientError::Host {
                        reason: "Choose one target for each mention.".into(),
                    });
                }
            };
            Ok(proto::Mention { start: m.start, end: m.end, target })
        })
        .collect()
}

#[uniffi::export]
impl HalClient {
    pub fn supports_mentions(&self) -> bool {
        self.lock().client.session().granted(proto::Feature::Mentions)
    }

    pub async fn search_issues(
        &self,
        project: String,
        query: String,
    ) -> Result<Vec<MentionIssue>, ClientError> {
        if !self.supports_mentions() {
            return Err(ClientError::Host {
                reason: "Issue search is unavailable on this connection.".into(),
            });
        }
        let Response::Issues { rows } = self.call(Request::IssueSearch { project, query }).await?
        else {
            return Err(ClientError::Unexpected);
        };
        Ok(rows
            .into_iter()
            .map(|i| MentionIssue {
                repo: i.repo,
                number: i.number,
                title: i.title,
                closed: i.closed,
                url: i.url,
            })
            .collect())
    }

    pub async fn send_with_mentions(
        &self,
        thread: String,
        text: String,
        images: Vec<String>,
        queue: bool,
        op: String,
        mentions: Vec<MessageMention>,
    ) -> Result<(), ClientError> {
        let images = images.into_iter().map(Upload).collect();
        self.done(Request::Send {
            thread,
            text,
            images,
            queue,
            op: Some(op),
            mentions: selections(mentions)?,
        })
        .await
    }

    pub async fn new_thread_with_mentions(
        &self,
        options: NewThreadOptions,
        mentions: Vec<MessageMention>,
    ) -> Result<String, ClientError> {
        let mut new = proto::NewThread::from(options);
        new.mentions = selections(mentions)?;
        match self.call(Request::NewThread(new)).await? {
            Response::ThreadStarted { thread } => Ok(thread),
            _ => Err(ClientError::Unexpected),
        }
    }
}

#[uniffi::export]
pub fn parse_sent_message(text: String) -> SentMessage {
    let (body, threads) = split_thread_contexts(&text);
    let mut mentions = Vec::new();
    let mut add = |mut spans: Vec<std::ops::Range<usize>>,
                   token: &str,
                   thread: Option<String>,
                   issue: Option<MentionIssue>| {
        // Older desktop messages only have a token and a context block.
        if spans.is_empty() {
            spans.extend(
                body.match_indices(token)
                    .filter(|(at, _)| {
                        body[..*at].chars().next_back().is_none_or(char::is_whitespace)
                            && body[*at + token.len()..]
                                .chars()
                                .next()
                                .is_none_or(|c| !c.is_alphanumeric() && c != '-')
                    })
                    .map(|(at, _)| at..at + token.len()),
            );
        }
        for span in spans {
            if span.is_empty() || body.get(span.clone()).is_none() {
                continue;
            }
            let offset = |at| i32::try_from(body[..at].encode_utf16().count()).unwrap_or(i32::MAX);
            mentions.push(MessageMention {
                start: offset(span.start),
                end: offset(span.end),
                thread: thread.clone(),
                issue: issue.clone(),
            });
        }
    };
    for t in threads {
        if t.id.is_some() {
            add(t.ranges, &format!("@thread:{}", slug(&t.title)), t.id, None);
        }
    }
    for issue in issues(&text) {
        add(
            issue.ranges,
            issue.token,
            None,
            Some(MentionIssue {
                repo: issue.repo.into(),
                number: issue.number,
                title: issue.title,
                closed: issue.closed,
                url: issue.url.into(),
            }),
        );
    }
    mentions.sort_by_key(|m| m.start);
    mentions.dedup_by_key(|m| m.start);
    SentMessage { text: body, mentions }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_labels_keep_their_targets_and_hide_context() {
        let message = parse_sent_message(concat!(
            "😀 @A @A #7 @A",
            "\n\n<thread-context ranges=\"5-7,14-16\" id=\"a\" title=\"A\">\nFirst\n</thread-context>",
            "\n\n<thread-context ranges=\"8-10\" id=\"b\" title=\"A\">\nSecond\n</thread-context>",
            "\n\n<mention-context ranges=\"11-13\" closed=\"true\" mention=\"@issue:7\" plugin=\"hal.github-pr\" title=\"Old\">\nhttps://github.com/example-org/example-app/issues/7\n</mention-context>"
        ).into());
        assert_eq!(message.text, "😀 @A @A #7 @A");
        let targets: Vec<_> =
            message.mentions.iter().map(|m| (m.start, m.end, m.thread.as_deref())).collect();
        assert_eq!(
            targets,
            [(3, 5, Some("a")), (6, 8, Some("b")), (9, 11, None), (12, 14, Some("a"))]
        );
        let issue = message.mentions[2].issue.as_ref().unwrap();
        assert!(issue.closed);
        assert_eq!(issue.repo, "example-org/example-app");
    }
}
