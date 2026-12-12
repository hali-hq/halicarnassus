//! Resolve selected references on the conversation's computer, once per op.
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use gpui::{AppContext as _, AsyncApp};
use hal_remote_proto::{self as proto, MentionTarget, Response};

use super::{NOT_GRANTED, granted, loaded, project_paths};
use crate::{app_state, plugins::cli::plugin_read};

async fn folder(cwd: String, cx: &mut AsyncApp) -> Result<PathBuf, String> {
    let projects = project_paths(cx);
    if !Path::new(&cwd).is_absolute() {
        return Err("Choose a project to mention an issue.".into());
    }
    cx.background_spawn(async move {
        let dir = super::project_folder(&cwd, &projects)?;
        Ok(app_state::project_folder_for(dir, &projects))
    })
    .await
}

pub(super) async fn search(
    conn: u64,
    project: String,
    query: String,
    cx: &mut AsyncApp,
) -> Result<Response, String> {
    if !cx.update(|cx| granted(conn, cx).mentions) {
        return Err(NOT_GRANTED.into());
    }
    let dir = folder(project, cx).await?;
    let out = plugin_read("hal.github-pr", "issue-mentions", &[query], &dir, cx).await?;
    let rows = serde_json::from_str(&out)
        .map_err(|e| format!("Could not read issue search results: {e}"))?;
    Ok(Response::Issues { rows })
}

pub(super) async fn resolve_message(
    conn: u64,
    text: &mut String,
    mentions: &[proto::Mention],
    project: String,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    if !cx.update(|cx| granted(conn, cx).mentions) {
        return Err(NOT_GRANTED.into());
    }
    let dir = if mentions.iter().any(|m| matches!(m.target, MentionTarget::Issue { .. })) {
        folder(project, cx).await?
    } else {
        PathBuf::new()
    };
    expand(text, mentions, async |target| match target {
        MentionTarget::Thread(id) => {
            if id.starts_with("remote:") {
                return Err("Choose a thread on this computer.".into());
            }
            loaded(conn, id, cx).await?;
            plugin_read("hal.composer", "thread-context", std::slice::from_ref(id), &dir, cx).await
        }
        MentionTarget::Issue { repo, number } => {
            plugin_read(
                "hal.github-pr",
                "issue-mentions",
                &[number.to_string(), repo.clone()],
                &dir,
                cx,
            )
            .await
        }
    })
    .await
}

async fn expand(
    text: &mut String,
    mentions: &[proto::Mention],
    mut resolve: impl AsyncFnMut(&MentionTarget) -> Result<String, String>,
) -> Result<(), String> {
    let groups = proto::mention_ranges(text, mentions)?;
    let mut message = text.trim_start().to_owned();
    for (target, ranges) in groups {
        let prefix = match target {
            MentionTarget::Thread(_) => "<thread-context ",
            MentionTarget::Issue { .. } => "<mention-context ",
        };
        let block = resolve(target).await?;
        let rest = block.strip_prefix(prefix).ok_or("Could not load the mention. Try again.")?;
        write!(message, "\n\n{prefix}ranges=\"{ranges}\" {rest}").ok();
    }
    *text = message;
    Ok(())
}

#[test]
fn expansion_preserves_reverse_selections_after_trimming_and_reloading() {
    let mut text = "  😀 @A @A #7 @A".to_owned();
    let a = MentionTarget::Thread("a".into());
    let b = MentionTarget::Thread("b".into());
    let issue = MentionTarget::Issue { repo: "example-org/example-app".into(), number: 7 };
    let mentions = [(14, a.clone()), (11, issue), (8, b), (5, a)]
        .map(|(start, target)| proto::Mention { start, end: start + 2, target });
    let mut reads = 0;
    futures::executor::block_on(expand(&mut text,&mentions,async |target| {
        reads += 1;
        Ok(match target {
            MentionTarget::Thread(id) => format!("<thread-context id=\"{id}\" title=\"A\">\nHidden\n</thread-context>"),
            MentionTarget::Issue{repo,number} => format!("<mention-context mention=\"@issue:{number}\">\nhttps://github.com/{repo}/issues/{number}\n</mention-context>"),
        })
    })).unwrap();
    assert_eq!(reads, 3);
    let saved = serde_json::to_string(text.trim()).unwrap();
    let restored: String = serde_json::from_str(&saved).unwrap();
    let (body, threads) = hal_call::sent::split_thread_contexts(&restored);
    assert_eq!(body, "😀 @A @A #7 @A");
    assert_eq!(threads[0].ranges, [5..7, 14..16]);
    assert_eq!(threads[1].ranges.first(), Some(&(8..10)));
    let issues = hal_call::sent::issues(&restored);
    assert_eq!(issues[0].ranges.first(), Some(&(11..13)));
}
