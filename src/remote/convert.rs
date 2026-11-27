//! The app's own state in the remote API's shapes (`hal_remote_proto`), all
//! in one place, so how threads are stored can change without breaking a
//! phone app built earlier.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use gpui::App;
use hal_remote_proto as proto;
use serde_json::Value;

use crate::{
    app_state,
    attachments::{self, Attachment},
    store::ArchivedEntry,
    thread::{Item, ItemKind, PermissionState, Sender, Thread, ThreadParent, ThreadStatus},
};

/// The images handed out to phones, by ref: only these are served
/// ([`proto::Request::Image`]). Refs are stable (an attachment's file name, a
/// hash of an icon's path), so a phone's cache stays good across reconnects.
#[derive(Default)]
pub struct Images(HashMap<String, PathBuf>);

impl Images {
    pub fn attachment(&mut self, attachment: &Attachment) -> proto::ImageRef {
        let name = attachment.path.file_name().map(|n| n.to_string_lossy().into_owned());
        let key = format!("a:{}", name.unwrap_or_default());
        self.0.insert(key.clone(), attachment.path.clone());
        proto::ImageRef(key)
    }

    /// A project's icon, if it's a picture a phone can show.
    pub fn icon(&mut self, path: &Path) -> Option<proto::ImageRef> {
        attachments::media_type_for(path)?;
        let key = format!("i:{:016x}", fnv(path.as_os_str().as_encoded_bytes()));
        self.0.insert(key.clone(), path.to_path_buf());
        Some(proto::ImageRef(key))
    }

    /// Where a ref handed out points.
    pub fn get(&self, image: &proto::ImageRef) -> Option<&Path> {
        self.0.get(&image.0).map(PathBuf::as_path)
    }
}

/// FNV-1a: stable across builds and runs.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Every project, in the user's order.
pub fn projects(cx: &App, images: &mut Images) -> Vec<proto::Project> {
    let state = app_state::get(cx);
    state
        .read(cx)
        .projects
        .iter()
        .map(|p| proto::Project {
            path: p.path.display().to_string(),
            name: p.name.to_string(),
            icon: p.icon().and_then(|icon| images.icon(icon)),
            threads: p.threads.iter().map(|t| t.read(cx).id.clone()).collect(),
        })
        .collect()
}

/// Every live thread's summary, by id.
pub fn summaries(cx: &App) -> HashMap<String, proto::ThreadSummary> {
    let state = app_state::get(cx);
    let state = state.read(cx);
    let mut all = HashMap::new();
    for project in &state.projects {
        for thread in &project.threads {
            let summary = summary(thread.read(cx), &project.path, cx);
            all.insert(summary.id.clone(), summary);
        }
    }
    all
}

/// One thread's summary, if it's live (not archived or deleted).
pub fn thread_summary(id: &str, cx: &App) -> Option<proto::ThreadSummary> {
    let state = app_state::get(cx);
    let state = state.read(cx);
    state.projects.iter().find_map(|project| {
        let thread = project.threads.iter().find(|t| t.read(cx).id == id)?;
        Some(summary(thread.read(cx), &project.path, cx))
    })
}

fn summary(t: &Thread, project: &Path, cx: &App) -> proto::ThreadSummary {
    let branch = t.checkout.as_ref().filter(|c| c.is_linked()).and_then(|c| c.branch.clone());
    proto::ThreadSummary {
        id: t.id.clone(),
        title: t.title.as_ref().map(ToString::to_string),
        project: project.display().to_string(),
        cwd: t.cwd.display().to_string(),
        branch,
        status: match t.status {
            ThreadStatus::Idle => proto::ThreadStatus::Idle,
            ThreadStatus::Running => proto::ThreadStatus::Running,
        },
        needs_input: t.has_pending_permission(),
        unseen: t.finished_unseen(),
        updated_at: t.updated_at,
        parent: match &t.parent {
            Some(ThreadParent::Thread(id)) => Some(id.clone()),
            Some(ThreadParent::Plugin(_)) | None => None,
        },
        model: t.effective_model(cx),
    }
}

pub fn archived(entry: &ArchivedEntry) -> proto::ThreadSummary {
    let project = entry.project.display().to_string();
    proto::ThreadSummary {
        id: entry.id.clone(),
        title: entry.title.clone(),
        cwd: project.clone(),
        project,
        branch: None,
        status: proto::ThreadStatus::Idle,
        needs_input: false,
        unseen: false,
        updated_at: entry.updated_at,
        parent: None,
        model: None,
    }
}

/// Whether an archived thread matches every word of `query` (its title,
/// first message or project).
pub fn archived_matches(entry: &ArchivedEntry, query: &str) -> bool {
    let haystack = format!(
        "{} {} {}",
        entry.title.as_deref().unwrap_or_default(),
        entry.preview,
        entry.project.display()
    )
    .to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(&word.to_lowercase()))
}

/// A transcript item, at `ix`.
pub fn item(item: &Item, ix: usize, cwd: &Path, images: &mut Images) -> proto::Item {
    let kind = match &item.kind {
        ItemKind::User { text, attachments, sender, .. } => proto::ItemKind::User {
            // A phone's message is stored as typed: anything that looks like a
            // header in it was typed too.
            text: match sender {
                Some(Sender::Mobile { .. }) | None => text.clone(),
                Some(_) => Sender::strip_header(text).to_owned(),
            },
            images: attachments.iter().map(|a| images.attachment(a)).collect(),
            sender: sender.as_ref().map(phone_label),
        },
        ItemKind::Assistant { text, streaming } => {
            proto::ItemKind::Assistant { text: text.clone(), streaming: *streaming }
        }
        ItemKind::Thinking { text, streaming, .. } => {
            proto::ItemKind::Thinking { text: text.clone(), streaming: *streaming }
        }
        ItemKind::Tool(tool) => {
            // While it streams in, the input is still partial JSON.
            let input = if tool.input.is_null() && !tool.partial_input.is_empty() {
                serde_json::from_str(&tool.partial_input).unwrap_or(Value::Null)
            } else {
                tool.input.clone()
            };
            let mut input_text = if input.is_null() { String::new() } else { input.to_string() };
            proto::truncate(&mut input_text);
            let output = tool.output.as_ref().map(|output| {
                let mut text = output.content.clone();
                let truncated = proto::truncate(&mut text);
                proto::ToolOutput { text, error: output.is_error, truncated }
            });
            let permission = tool.permission.as_ref().map(|p| match p {
                PermissionState::Pending(request) => proto::Permission::Pending {
                    description: request.description.clone(),
                    can_remember: !request.suggestions.is_empty(),
                },
                PermissionState::Allowed => proto::Permission::Allowed,
                PermissionState::Denied => proto::Permission::Denied,
            });
            let questions = if tool.name == QUESTION_TOOL { questions(&input) } else { Vec::new() };
            proto::ItemKind::Tool(proto::Tool {
                summary: crate::ui::tool_summary(&tool.name, &input, cwd),
                name: tool.name.clone(),
                input: input_text,
                output,
                permission,
                questions,
                answers: tool
                    .answers
                    .iter()
                    .flatten()
                    .map(|(question, answer)| proto::Answer {
                        question: question.clone(),
                        answer: answer.clone(),
                    })
                    .collect(),
                images: Vec::new(),
            })
        }
        ItemKind::TurnEnd { result, turn_cost } => {
            let (error, subtype) = turn_outcome(result.is_error, &result.subtype);
            proto::ItemKind::TurnEnd {
                error,
                subtype,
                duration_ms: result.duration_ms,
                cost_usd: *turn_cost,
            }
        }
        ItemKind::Notice { text, error } => {
            proto::ItemKind::Notice { text: text.clone(), error: *error }
        }
    };
    proto::Item { id: item.id, ix: ix as u64, at: item.at, kind }
}

/// How a turn ended, as the phone shows it: stopped (by the user, here or
/// on the phone) is `interrupted` and not an error, as the desktop shows it
/// ("Interrupted", not in red; [`crate::tokens::TurnStatus::from_turn_end`]).
fn turn_outcome(is_error: bool, subtype: &str) -> (bool, String) {
    use crate::tokens::TurnStatus;
    match TurnStatus::from_turn_end(is_error, subtype) {
        TurnStatus::Interrupted => (false, "interrupted".to_owned()),
        _ => (is_error, subtype.to_owned()),
    }
}

/// A model's exact id, as the desktop's picker has it (`hal_sdk::models::
/// model_id`): a Claude alias (`hal.claude:opus`) becomes its versioned id
/// (`hal.claude:claude-opus-5-5`) when its name or description says the
/// version; anything else stays as it is.
pub fn model_id(value: &str, display_name: &str, description: &str) -> String {
    let Some(bare) = value.strip_prefix("hal.claude:") else { return value.to_owned() };
    if bare.starts_with("claude-") {
        return value.to_owned();
    }
    match family_version(value, display_name, description) {
        Some((family, version)) => {
            let version: Vec<String> = version.iter().map(u32::to_string).collect();
            format!("hal.claude:claude-{}-{}", family.to_lowercase(), version.join("-"))
        }
        None => value.to_owned(),
    }
}

/// A Claude model's family and version from its name ("Opus 5.5"), else
/// its description's start when that names the same family
/// (`hal_sdk::models::family_version`). `None` for other providers' models.
fn family_version<'m>(
    value: &str,
    display_name: &'m str,
    description: &'m str,
) -> Option<(&'m str, Vec<u32>)> {
    if !value.starts_with("hal.claude:") {
        return None;
    }
    fn parse(name: &str) -> Option<(&str, Vec<u32>)> {
        let (family, version) = name.trim().split_once(' ')?;
        let version: Option<Vec<u32>> = version.trim().split('.').map(|n| n.parse().ok()).collect();
        Some((family, version?))
    }
    parse(display_name).or_else(|| {
        let (family, version) = parse(description.split(" · ").next()?)?;
        // Only the same family: a description could start with anything.
        family.eq_ignore_ascii_case(display_name.trim()).then_some((family, version))
    })
}

/// A model as a provider lists it: its qualified value (`<provider>:<value>`)
/// and what the phone gets for it.
pub struct Listed {
    pub raw: String,
    pub model: proto::Model,
}

/// The models the desktop's picker shows (`hal_sdk::models::latest`), in
/// order: one per exact id, the newest of each Claude family, without the
/// CLI's "default" entry; but always the one `default` names, which is
/// marked (once).
pub fn picker_models(listed: Vec<Listed>, default: Option<&str>) -> Vec<proto::Model> {
    let is_default = |l: &Listed| default.is_some_and(|d| d == l.model.value || d == l.raw);
    let versions: Vec<(String, Vec<u32>)> = listed
        .iter()
        .filter_map(|l| family_version(&l.raw, &l.model.display_name, &l.model.description))
        .map(|(family, version)| (family.to_ascii_lowercase(), version))
        .collect();
    let mut seen: Vec<String> = Vec::new();
    let mut marked = false;
    let mut out = Vec::new();
    // The default's entry first wins its value, so a duplicate can't hide it.
    let order: Vec<usize> = (0..listed.len())
        .filter(|&i| is_default(&listed[i]))
        .chain((0..listed.len()).filter(|&i| !is_default(&listed[i])))
        .collect();
    let mut keep = vec![false; listed.len()];
    for i in order {
        let l = &listed[i];
        if seen.contains(&l.model.value) {
            continue;
        }
        let chosen = is_default(l);
        let named = !l.raw.ends_with(":default") || !l.raw.starts_with("hal.claude:");
        let newest = match family_version(&l.raw, &l.model.display_name, &l.model.description) {
            Some((family, version)) => {
                !versions.iter().any(|(f, v)| f.eq_ignore_ascii_case(family) && *v > version)
            }
            None => true,
        };
        if chosen || (named && newest) {
            seen.push(l.model.value.clone());
            keep[i] = true;
        }
    }
    for (i, mut l) in listed.into_iter().enumerate() {
        if !keep[i] {
            continue;
        }
        l.model.default = !marked && is_default(&l);
        marked |= l.model.default;
        out.push(l.model);
    }
    out
}

/// What the phone shows a message's sender as: the desktop's label for a
/// message from the phone ("the mobile app · Pixel 9"), else whom it names.
fn phone_label(sender: &Sender) -> String {
    match sender {
        Sender::Mobile { name, .. } => format!("the mobile app · {name}"),
        other => other.name(),
    }
}

/// The tool that asks the user questions (answered with
/// [`proto::Request::AnswerQuestion`], not a permission answer).
pub const QUESTION_TOOL: &str = "AskUserQuestion";

/// What an AskUserQuestion call asks.
pub fn questions(input: &Value) -> Vec<proto::Question> {
    let Some(questions) = input["questions"].as_array() else { return Vec::new() };
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    questions
        .iter()
        .map(|q| proto::Question {
            question: text(&q["question"]),
            header: text(&q["header"]),
            options: q["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| proto::QuestionOption {
                    label: text(&o["label"]),
                    description: text(&o["description"]),
                })
                .collect(),
            multi_select: q["multiSelect"].as_bool().unwrap_or(false),
        })
        .filter(|q| !q.question.is_empty())
        .collect()
}

/// What to tell a phone about a thread's turn that just ended, or `None`
/// for one not worth a notification (housekeeping, or stopped).
pub fn turn_finished(thread: &Thread, project: &str) -> Option<proto::Notification> {
    // Housekeeping, or stopped by the user (here or on the phone).
    let stopped = thread
        .turns
        .last()
        .is_some_and(|turn| turn.status == crate::tokens::TurnStatus::Interrupted);
    if thread.last_turn_quiet() || stopped {
        return None;
    }
    let items = thread.history().ok()?;
    let turn = items
        .iter()
        .rposition(|i| matches!(i.kind, ItemKind::User { .. }))
        .map_or(items, |start| &items[start..]);
    let failed = turn.iter().rev().find_map(|i| match &i.kind {
        ItemKind::TurnEnd { result, .. } if turn_outcome(result.is_error, &result.subtype).0 => {
            Some(result.result.clone().unwrap_or_else(|| result.subtype.clone()))
        }
        ItemKind::Notice { text, error: true } => Some(text.clone()),
        _ => None,
    });
    let reply = turn.iter().rev().find_map(|i| match &i.kind {
        ItemKind::Assistant { text, .. } if !text.trim().is_empty() => Some(text.as_str()),
        _ => None,
    });
    let (kind, body) = match failed {
        Some(err) => (proto::NotificationKind::Failed, err),
        None => (proto::NotificationKind::Finished, reply.unwrap_or("Done.").to_owned()),
    };
    Some(proto::Notification {
        thread: thread.id.clone(),
        kind,
        title: title(thread, project),
        body: one_line(&body),
    })
}

/// What to tell a phone about a prompt or question waiting on `item`.
pub fn needs_input(thread: &Thread, item: u64, project: &str) -> Option<proto::Notification> {
    let ItemKind::Tool(tool) = &thread.item(item)?.kind else { return None };
    let body = if tool.name == QUESTION_TOOL {
        questions(&tool.input)
            .first()
            .map_or_else(|| "A question for you.".into(), |q| q.question.clone())
    } else {
        let summary = crate::ui::tool_summary(&tool.name, &tool.input, &thread.cwd);
        if summary.is_empty() {
            format!("Wants to use {}.", tool.name)
        } else {
            format!("{}: {summary}", tool.name)
        }
    };
    Some(proto::Notification {
        thread: thread.id.clone(),
        kind: proto::NotificationKind::NeedsInput,
        title: title(thread, project),
        body: one_line(&body),
    })
}

fn title(thread: &Thread, project: &str) -> String {
    thread.title.as_ref().map_or_else(|| project.to_owned(), ToString::to_string)
}

/// A notification's line: whitespace folded, cut short.
fn one_line(text: &str) -> String {
    const MAX: usize = 240;
    let folded: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.chars().count() <= MAX {
        return folded;
    }
    let mut cut: String = folded.chars().take(MAX - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ask_user_questions() {
        let input = serde_json::json!({"questions": [
            {"question": "Which auth?", "header": "Auth", "multiSelect": true,
             "options": [{"label": "OAuth", "description": "Sign in"}, {"label": "Token"}]},
            {"header": "No question"}
        ]});
        let questions = questions(&input);
        assert_eq!(questions.len(), 1);
        let q = &questions[0];
        assert_eq!(
            (q.question.as_str(), q.header.as_str(), q.multi_select),
            ("Which auth?", "Auth", true)
        );
        assert_eq!(q.options[1].label, "Token");
        assert_eq!(q.options[1].description, "");
        assert!(super::questions(&Value::Null).is_empty());
    }

    #[test]
    fn model_ids_match_the_desktop_pickers() {
        assert_eq!(model_id("hal.claude:opus", "Opus 5.5", ""), "hal.claude:claude-opus-5-5");
        assert_eq!(
            model_id("hal.claude:haiku", "Haiku", "Haiku 5.5 · fastest"),
            "hal.claude:claude-haiku-5-5"
        );
        // The CLI's default, exact ids and other providers stay as they are.
        assert_eq!(
            model_id("hal.claude:default", "Default (recommended)", "Opus 5.5 · …"),
            "hal.claude:default"
        );
        assert_eq!(model_id("hal.claude:claude-opus-5-5", "x", ""), "hal.claude:claude-opus-5-5");
        assert_eq!(
            model_id("hal.antigravity:gemini-4-neon", "Gemini 4 Neon", ""),
            "hal.antigravity:gemini-4-neon"
        );
    }

    fn listed(raw: &str, name: &str) -> Listed {
        Listed {
            raw: raw.into(),
            model: proto::Model {
                value: model_id(raw, name, ""),
                display_name: name.into(),
                description: String::new(),
                provider: "p".into(),
                effort_levels: Vec::new(),
                default: false,
            },
        }
    }

    #[test]
    fn the_phone_gets_the_pickers_models_once_each() {
        let all = || {
            vec![
                listed("hal.claude:default", "Default (recommended)"),
                listed("hal.claude:opus", "Opus 5.5"),
                listed("hal.claude:claude-opus-5-5", "Opus 5.5"),
                listed("hal.claude:claude-opus-5-1", "Opus 5.1"),
                listed("hal.claude:haiku", "Haiku 5.5"),
                listed("hal.antigravity:gemini-4-neon", "Gemini 4 Neon"),
            ]
        };
        let values = |models: &[proto::Model]| {
            models.iter().map(|m| (m.value.clone(), m.default)).collect::<Vec<_>>()
        };
        let models = picker_models(all(), Some("hal.claude:claude-haiku-5-5"));
        assert_eq!(
            values(&models),
            [
                ("hal.claude:claude-opus-5-5".to_owned(), false),
                ("hal.claude:claude-haiku-5-5".to_owned(), true),
                ("hal.antigravity:gemini-4-neon".to_owned(), false),
            ]
        );
        // An older version kept because it's the default, by its alias too.
        let models = picker_models(all(), Some("hal.claude:claude-opus-5-1"));
        assert!(values(&models).contains(&("hal.claude:claude-opus-5-1".to_owned(), true)));
        let models = picker_models(all(), Some("hal.claude:default"));
        assert_eq!(values(&models)[0], ("hal.claude:default".to_owned(), true));
        assert_eq!(models.iter().filter(|m| m.default).count(), 1);
    }

    #[test]
    fn the_phone_sees_who_sent_a_message() {
        let convert = |sender: Option<Sender>, text: &str, images: &mut Images| {
            let stored = Item {
                id: 1,
                kind: ItemKind::User {
                    text: text.into(),
                    attachments: Vec::new(),
                    sender,
                    meta: Default::default(),
                },
                at: None,
                fork_from: None,
                message: None,
                git: None,
                turn_id: None,
            };
            item(&stored, 0, Path::new("/repo"), images)
        };
        let user = |item: proto::Item| match item.kind {
            proto::ItemKind::User { text, sender, .. } => (text, sender),
            other => panic!("a user item, not {other:?}"),
        };
        let mut images = Images::default();
        let phone = Sender::Mobile { device: "d1".into(), name: "Pixel 9".into() };
        let (text, sender) = user(convert(Some(phone), "Run the tests", &mut images));
        assert_eq!(text, "Run the tests");
        assert_eq!(sender.as_deref(), Some("the mobile app · Pixel 9"));
        // Typed at the Mac: unchanged.
        let (text, sender) = user(convert(None, "hello", &mut images));
        assert_eq!((text.as_str(), sender), ("hello", None));
    }

    #[test]
    fn a_stopped_turn_is_interrupted_not_an_error() {
        assert_eq!(turn_outcome(true, "error_during_execution"), (false, "interrupted".into()));
        assert_eq!(turn_outcome(false, "interrupted"), (false, "interrupted".into()));
        assert_eq!(turn_outcome(true, "error_max_turns"), (true, "error_max_turns".into()));
        assert_eq!(turn_outcome(false, "success"), (false, "success".into()));
    }

    #[test]
    fn notification_lines_fold_and_cut() {
        assert_eq!(one_line("  Done.\n\nAll   tests pass. "), "Done. All tests pass.");
        let long = "word ".repeat(100);
        let line = one_line(&long);
        assert_eq!(line.chars().count(), 240);
        assert!(line.ends_with('…'));
    }

    #[test]
    fn image_refs_are_stable_and_only_for_pictures() {
        let mut images = Images::default();
        let attachment = Attachment {
            path: PathBuf::from("/data/attachments/1234.png"),
            media_type: "image/png".into(),
            name: "shot.png".into(),
        };
        let image = images.attachment(&attachment);
        assert_eq!(image.0, "a:1234.png");
        assert_eq!(images.get(&image), Some(Path::new("/data/attachments/1234.png")));
        let icon = images.icon(Path::new("/p/logo.png")).unwrap();
        assert_eq!(Some(icon), images.icon(Path::new("/p/logo.png")));
        assert_eq!(images.icon(Path::new("/p/logo.svg")), None);
        assert_eq!(images.get(&proto::ImageRef("a:other.png".into())), None);
    }

    #[test]
    fn archived_search_matches_every_word() {
        let entry = ArchivedEntry {
            id: "t1".into(),
            title: Some("Fix the build".into()),
            project: PathBuf::from("/code/halicarnassus"),
            preview: "cargo fails on".into(),
            updated_at: 1,
            archived_at: 2,
        };
        assert!(archived_matches(&entry, "build HALI"));
        assert!(archived_matches(&entry, ""));
        assert!(!archived_matches(&entry, "build android"));
        assert_eq!(archived(&entry).project, "/code/halicarnassus");
    }
}
