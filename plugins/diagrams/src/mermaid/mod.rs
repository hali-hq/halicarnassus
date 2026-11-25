//! ```` ```mermaid ```` blocks: which kind of diagram, then that kind's
//! module draws it.

pub mod flowchart;
pub mod sequence;

use crate::diagram::{Drawn, Measure};

/// Draw a Mermaid block, by the keyword its first line starts with.
pub fn draw(source: &str, m: &mut dyn Measure) -> Drawn {
    let body = strip_front_matter(source);
    let Some(first) = statements(body).next() else {
        return Err("The block is empty.".into());
    };
    let keyword = first.split_whitespace().next().unwrap_or_default();
    match keyword {
        "flowchart" | "graph" => flowchart::draw(body, m),
        "sequenceDiagram" => sequence::draw(body, m),
        other => Err(format!("“{other}” diagrams aren't drawn yet.")),
    }
}

/// The source without a `---` … `---` front-matter block (title, config).
fn strip_front_matter(source: &str) -> &str {
    let trimmed = source.trim_start();
    let Some(rest) = trimmed.strip_prefix("---") else { return source };
    match rest.find("\n---") {
        Some(end) => {
            let after = &rest[end + 4..];
            after.split_once('\n').map_or("", |(_, body)| body)
        }
        None => source,
    }
}

/// Its lines, trimmed, without blank lines and `%%` comments. A line
/// splits at `;` too, outside quotes.
pub fn statements(source: &str) -> impl Iterator<Item = &str> {
    source
        .lines()
        .flat_map(split_semicolons)
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("%%"))
}

fn split_semicolons(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut quoted = false;
    let mut start = 0;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => {
                out.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&line[start..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagram::Estimate;

    #[test]
    fn unknown_kinds_say_so() {
        let err = draw("gantt\n  title A", &mut Estimate).err().unwrap();
        assert!(err.contains("gantt"), "{err}");
        assert!(draw("  \n%% nothing\n", &mut Estimate).is_err());
    }

    #[test]
    fn front_matter_and_comments_are_skipped() {
        let src = "---\ntitle: X\n---\n%% hi\ngraph TD; A-->B";
        assert_eq!(statements(strip_front_matter(src)).collect::<Vec<_>>(), ["graph TD", "A-->B"]);
        assert!(draw(src, &mut Estimate).is_ok());
    }

    #[test]
    fn semicolons_inside_quotes_stay() {
        assert_eq!(split_semicolons(r#"A["a;b"] --> B; C"#), [r#"A["a;b"] --> B"#, " C"]);
    }
}
