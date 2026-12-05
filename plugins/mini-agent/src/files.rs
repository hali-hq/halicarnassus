//! Files attached to a question: dropped on the window or pasted into its
//! input. They go as absolute paths at the end of the message, in a block
//! that tells the model how to use them; the window shows chips instead.
//!
//! Paths, not image attachments: every provider gets the same message (the
//! local model can't see images), a new day's first message carries them,
//! and an escalation hands them on with the question.
//!
//! Pasted images are copies the host stored under made-up names, so a file
//! keeps the name it came with: on its line as `<file name="…">path</file>`
//! when that isn't the path's own.

use hal_sdk::{models::CLAUDE, persist};

use crate::flow;

const OPEN: &str = "<attached-files";
const CLOSE: &str = "</attached-files>";
const FILE_OPEN: &str = "<file name=\"";
const FILE_CLOSE: &str = "</file>";

/// For an issue, on Claude Code and Codex.
const ON_AN_ISSUE: &str =
    "To put one on a GitHub issue: `--file <path>` on `hal call github-pr issue-comment`.";

/// An attached file: where it is, and what to call it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct File {
    pub path: String,
    pub name: String,
}
persist!(File { path, name });

impl File {
    /// A file called by its path's name.
    pub fn at(path: &str) -> File {
        File { path: path.to_owned(), name: file_name(path).to_owned() }
    }

    /// `path`, called `name` (its own name if that's empty). None for a
    /// path that can't go on a line of its own.
    pub fn named(path: &str, name: &str) -> Option<File> {
        if path.is_empty() || path.contains(['\n', '\r']) {
            return None;
        }
        // Kept to one line, and out of the way of the quotes around it.
        let name: String = name
            .chars()
            .map(|c| match c {
                '"' => '\'',
                c if c.is_control() => ' ',
                c => c,
            })
            .collect();
        let name = name.trim();
        Some(if name.is_empty() {
            File::at(path)
        } else {
            File { path: path.to_owned(), name: name.to_owned() }
        })
    }

    /// Whether it's called something other than its path's name (a stored
    /// copy).
    pub fn renamed(&self) -> bool {
        self.name != file_name(&self.path)
    }

    /// Whether the window can draw it as a thumbnail.
    pub fn is_image(&self) -> bool {
        file_name(&self.path).rsplit_once('.').is_some_and(|(_, ext)| {
            ["png", "jpg", "jpeg", "gif", "webp"].contains(&ext.to_ascii_lowercase().as_str())
        })
    }

    /// Its line in the block.
    fn line(&self) -> String {
        if self.renamed() {
            format!("{FILE_OPEN}{}\">{}{FILE_CLOSE}", self.name, self.path)
        } else {
            self.path.clone()
        }
    }

    /// A line of the block, back.
    fn parse(line: &str) -> Option<File> {
        let named = line
            .strip_prefix(FILE_OPEN)
            .and_then(|rest| rest.strip_suffix(FILE_CLOSE))
            .and_then(|rest| rest.split_once("\">"));
        match named {
            Some((name, path)) => File::named(path, name),
            None => File::named(line, ""),
        }
    }
}

/// `question` with `files` after it, for a model on `provider`.
pub fn append(question: &str, files: &[File], provider: &str) -> String {
    if files.is_empty() {
        return question.to_owned();
    }
    let hint = match provider {
        flow::LOCAL => "The user attached these files. read_file opens text files. You can't \
                        see images or videos: escalate when the question needs one looked at. \
                        To put one on a GitHub issue, comment on it with hal: `call github-pr \
                        issue-comment <n> <text> --file <path> --op <new id>`."
            .to_owned(),
        CLAUDE => format!(
            "The user attached these files. Open the ones the question needs with Read (it \
             shows images and PDFs too). {ON_AN_ISSUE}"
        ),
        _ => {
            format!(
                "The user attached these files. Open the ones the question needs. {ON_AN_ISSUE}"
            )
        }
    };
    let mut out = question.trim_end().to_owned();
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(OPEN);
    out.push_str(" hint=\"");
    out.push_str(&hint);
    out.push_str("\">\n");
    for file in files {
        out.push_str(&file.line());
        out.push('\n');
    }
    out.push_str(CLOSE);
    out
}

/// A message's question and the files [`append`]ed to it.
pub fn split(text: &str) -> (String, Vec<File>) {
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
    let files =
        block.lines().skip(1).take_while(|line| *line != CLOSE).filter_map(File::parse).collect();
    (question.trim_end().to_owned(), files)
}

/// The last part of `path`.
fn file_name(path: &str) -> &str {
    path.rsplit('/').find(|part| !part.is_empty()).unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_go_after_the_question_and_come_back_out() {
        let files = vec![File::at("/tmp/shot.png"), File::at("/Users/me/a b.pdf")];
        let sent = append("What's this?", &files, CLAUDE);
        assert!(sent.starts_with("What's this?\n\n<attached-files hint=\""));
        assert!(sent.contains("with Read"));
        assert!(sent.ends_with("/tmp/shot.png\n/Users/me/a b.pdf\n</attached-files>"));
        assert_eq!(split(&sent), ("What's this?".to_owned(), files.clone()));
        // Files alone.
        let alone = append("", &files, flow::LOCAL);
        assert!(alone.starts_with("<attached-files") && alone.contains("issue-comment"));
        assert_eq!(split(&alone), (String::new(), files));
    }

    #[test]
    fn stored_copies_keep_their_names() {
        let copy = File::named("/data/attachments/7c06.png", "Screen \"Shot\".png").unwrap();
        assert_eq!(copy.name, "Screen 'Shot'.png");
        let sent = append("file it", std::slice::from_ref(&copy), CLAUDE);
        assert!(
            sent.contains("\n<file name=\"Screen 'Shot'.png\">/data/attachments/7c06.png</file>\n")
        );
        assert_eq!(split(&sent).1, std::slice::from_ref(&copy));
        assert!(copy.renamed() && !File::at("/a/folder/").renamed());
        // No name: the path's own.
        assert_eq!(File::named("/a/b.log", " "), Some(File::at("/a/b.log")));
    }

    #[test]
    fn a_question_without_files_is_left_alone() {
        assert_eq!(append("hi", &[], CLAUDE), "hi");
        assert_eq!(split("hi"), ("hi".to_owned(), Vec::new()));
        // Quoted, not at the end: not a block of ours.
        let quoted = "what does <attached-files> mean?\nthanks";
        assert_eq!(split(quoted), (quoted.to_owned(), Vec::new()));
        // A path with a newline can't go on a line of its own.
        assert_eq!(File::named("/a\nb", "x"), None);
    }

    #[test]
    fn files_are_named_and_drawn() {
        assert_eq!(File::at("/Users/me/Shot 1.PNG").name, "Shot 1.PNG");
        assert_eq!(File::at("/Users/me/folder/").name, "folder");
        assert!(File::at("/a/Shot.PNG").is_image());
        assert!(!File::at("/a/clip.mov").is_image());
        assert!(!File::at("/a/png").is_image());
    }
}
