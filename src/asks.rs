//! Whether an agent's final message asks the user something: the sidebar's
//! "Asked you" group lists a thread whose turn ended on a question
//! ([`crate::thread::Thread::asked`]).

/// Whether the last sentence of an agent's final message `text` is a
/// question. Code (fenced or indented), block quotes and headings don't
/// count, nor does a "?" inside quotes; emphasis or a bracket after it does.
pub fn asks(text: &str) -> bool {
    last_line(text)
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '_' | ')' | ']'))
        .ends_with('?')
}

/// The question an asking message ends on (see [`asks`]): its last line of
/// prose up to its last "?", without the emphasis around it, or `None` when
/// it doesn't ask.
pub fn question(text: &str) -> Option<&str> {
    let line = last_line(text);
    let end = line.rfind('?').filter(|_| asks(text))? + 1;
    let line = line.get(..end)?;
    Some(line.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '_')))
}

/// The last line of prose in `text`, trimmed: code, block quotes and
/// headings skipped.
pub fn last_line(text: &str) -> &str {
    let mut fence: Option<&str> = None;
    let mut last = "";
    for line in text.lines() {
        let trimmed = line.trim_start();
        let marker = ["```", "~~~"].into_iter().find(|f| trimmed.starts_with(f));
        match (fence, marker) {
            (Some(open), Some(close)) if open == close => fence = None,
            (None, Some(open)) => fence = Some(open),
            _ => {}
        }
        if fence.is_some() || marker.is_some() || trimmed.is_empty() {
            continue;
        }
        let indented = line.starts_with('\t') || line.len() - trimmed.len() >= 4;
        let heading = trimmed.starts_with('#')
            && trimmed.trim_start_matches('#').chars().next().is_none_or(char::is_whitespace);
        if (indented && !list_item(trimmed)) || heading || trimmed.starts_with('>') {
            continue;
        }
        last = trimmed;
    }
    last.trim_end()
}

/// `line` starts a list item ("- ", "* ", "+ ", "1. ", "1) ").
fn list_item(line: &str) -> bool {
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let numbered = rest.len() < line.len();
    let rest =
        if numbered { rest.strip_prefix(['.', ')']) } else { rest.strip_prefix(['-', '*', '+']) };
    rest.is_some_and(|r| r.starts_with(' '))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_final_question_asks() {
        assert!(asks("Done: the tests pass.\n\nShould I merge it?"));
        assert!(asks("Two ways to go.\n\n**Which one — A or B?**"));
        assert!(asks("- Should I also fix the sibling?"));
        assert!(asks("Shall I go on (it takes an hour)?)"));
    }

    #[test]
    fn code_quotes_and_headings_after_the_question_are_skipped() {
        assert!(asks("Should I run this?\n\n```sh\ncargo test\n```"));
        assert!(asks("Want me to run it?\n\n    cargo test --all"));
        assert!(asks("Keep the old name?\n\n> The user wrote this.\n> Long ago."));
        assert!(!asks("```\nwhy?\n```"));
    }

    #[test]
    fn the_question_is_the_last_line_of_prose() {
        assert_eq!(
            question("Done.\n\nShould I merge it?\n\n```sh\nx\n```"),
            Some("Should I merge it?")
        );
        assert_eq!(question("Two ways.\n\n**Which one — A or B?**"), Some("Which one — A or B?"));
        assert_eq!(question("_Go on (it takes an hour)?)_"), Some("Go on (it takes an hour)?"));
        assert_eq!(question("Done."), None);
    }

    #[test]
    fn statements_and_quoted_questions_dont_ask() {
        assert!(!asks("He asked “why?”."));
        assert!(!asks("The error said \"is the file there?\""));
        assert!(!asks("They asked: “Is it ready?”"));
        assert!(!asks("## Why did it fail?\n\nA race in the test."));
        assert!(!asks("Should I merge it? I merged it anyway."));
        assert!(!asks("Is it fixed?\n\nYes: the build is green."));
        assert!(!asks(""));
        assert!(!asks("  \n\n "));
    }
}
