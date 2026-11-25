//! Files attached to a question: dropped on the window or pasted into its
//! input. They go as absolute paths at the end of the message, in a block
//! that tells the model how to use them; the window shows chips instead.
//!
//! Paths, not image attachments: every provider gets the same message (the
//! local model can't see images), a new day's first message carries them,
//! and an escalation hands them on with the question.

use std::fmt::Write as _;

use hal_sdk::models::CLAUDE;

use crate::flow;

const OPEN: &str = "<attached-files";
const CLOSE: &str = "</attached-files>";

/// For a task, on Claude Code and Codex.
const ON_A_TASK: &str =
    "To put one on a task: `--file <path>` on `hal call tasks create` or `comment`.";

/// `question` with `paths` after it, for a model on `provider`.
pub fn append(question: &str, paths: &[String], provider: &str) -> String {
    let paths: Vec<&String> = paths.iter().filter(|p| !p.is_empty() && !p.contains('\n')).collect();
    if paths.is_empty() {
        return question.to_owned();
    }
    let hint = match provider {
        flow::LOCAL => "The user attached these files. read_file opens text files. You can't \
                        see images or videos: escalate when the question needs one looked at. \
                        create_task's `files` puts them on a new task."
            .to_owned(),
        CLAUDE => format!(
            "The user attached these files. Open the ones the question needs with Read (it \
             shows images and PDFs too). {ON_A_TASK}"
        ),
        _ => {
            format!("The user attached these files. Open the ones the question needs. {ON_A_TASK}")
        }
    };
    let mut out = question.trim_end().to_owned();
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    let _ = writeln!(out, "{OPEN} hint=\"{hint}\">");
    for path in paths {
        out.push_str(path);
        out.push('\n');
    }
    out.push_str(CLOSE);
    out
}

/// A message's question and the files [`append`]ed to it.
pub fn split(text: &str) -> (String, Vec<String>) {
    let at = if text.starts_with(OPEN) {
        Some(0)
    } else {
        text.rfind(&format!("\n{OPEN}")).map(|at| at + 1)
    };
    let Some((question, block)) = at
        .and_then(|at| text.split_at_checked(at))
        .filter(|(_, block)| block.trim_end().ends_with(CLOSE))
    else {
        return (text.to_owned(), Vec::new());
    };
    let paths = block
        .lines()
        .skip(1)
        .take_while(|line| *line != CLOSE)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    (question.trim_end().to_owned(), paths)
}

/// What a chip calls a file: its name.
pub fn name(path: &str) -> &str {
    path.rsplit('/').find(|part| !part.is_empty()).unwrap_or(path)
}

/// Whether the window can draw `path` as a thumbnail.
pub fn is_image(path: &str) -> bool {
    name(path).rsplit_once('.').is_some_and(|(_, ext)| {
        ["png", "jpg", "jpeg", "gif", "webp"].contains(&ext.to_ascii_lowercase().as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_go_after_the_question_and_come_back_out() {
        let paths = vec!["/tmp/shot.png".to_owned(), "/Users/me/a b.pdf".to_owned()];
        let sent = append("What's this?", &paths, CLAUDE);
        assert!(sent.starts_with("What's this?\n\n<attached-files hint=\""));
        assert!(sent.contains("with Read"));
        assert!(sent.ends_with("/tmp/shot.png\n/Users/me/a b.pdf\n</attached-files>"));
        assert_eq!(split(&sent), ("What's this?".to_owned(), paths.clone()));
        // Files alone.
        let alone = append("", &paths, flow::LOCAL);
        assert!(alone.starts_with("<attached-files") && alone.contains("create_task"));
        assert_eq!(split(&alone), (String::new(), paths));
    }

    #[test]
    fn a_question_without_files_is_left_alone() {
        assert_eq!(append("hi", &[], CLAUDE), "hi");
        assert_eq!(split("hi"), ("hi".to_owned(), Vec::new()));
        // Quoted, not at the end: not a block of ours.
        let quoted = "what does <attached-files> mean?\nthanks";
        assert_eq!(split(quoted), (quoted.to_owned(), Vec::new()));
        // A path with a newline can't be sent on a line of its own.
        assert_eq!(append("hi", &["/a\nb".to_owned()], CLAUDE), "hi");
    }

    #[test]
    fn chips_name_files() {
        assert_eq!(name("/Users/me/Shot 1.PNG"), "Shot 1.PNG");
        assert_eq!(name("/Users/me/folder/"), "folder");
        assert!(is_image("/a/Shot.PNG"));
        assert!(!is_image("/a/clip.mov"));
        assert!(!is_image("/a/png"));
    }
}
