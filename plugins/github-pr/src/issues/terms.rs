//! The private-terms check every issue write passes before anything is sent.
//!
//! The list is the one the repository's git hooks use
//! (`<git common dir>/hooks/private-terms.txt`): one term a line, matched as
//! fixed text, ignoring case, as `grep -iF -f` does. Blank lines are skipped
//! (`grep -F` would match every line with one). The check fails closed: a
//! missing, unreadable or empty list refuses the write. Its errors name the
//! field that matched, never the term or the text around it, so they're safe
//! to show an agent, a log or the user.

/// Where the list lives, under the repository's git common directory.
pub(crate) const TERMS_FILE: &str = "hooks/private-terms.txt";

/// A loaded, non-empty term list, lowercased.
#[derive(Debug)]
pub(crate) struct Terms(Vec<String>);

impl Terms {
    /// Read the list from what `read` gave for its path. `Err` says why the
    /// write is refused, without naming a term.
    pub(crate) fn from_read(path: &str, read: Result<Vec<u8>, String>) -> Result<Terms, String> {
        let bytes = read.map_err(|err| {
            format!(
                "Refused: the private-terms list ({path}) is missing or can't be read ({err}), so \
                 the write can't be checked. Nothing was sent."
            )
        })?;
        let text = String::from_utf8(bytes).map_err(|_| {
            format!("Refused: the private-terms list ({path}) isn't UTF-8 text. Nothing was sent.")
        })?;
        let terms: Vec<String> = text
            .lines()
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .filter(|l| !l.trim().is_empty())
            .map(str::to_lowercase)
            .collect();
        if terms.is_empty() {
            return Err(format!(
                "Refused: the private-terms list ({path}) is empty, so the write can't be \
                 checked. Nothing was sent."
            ));
        }
        Ok(Terms(terms))
    }

    /// Check every outgoing `(field, text)`. The error names the first field
    /// that holds a term; never the term or the text.
    pub(crate) fn check<'a>(
        &self,
        fields: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<(), String> {
        for (field, text) in fields {
            let lower = text.to_lowercase();
            if self.0.iter().any(|term| lower.contains(term.as_str())) {
                return Err(format!(
                    "Refused: the {field} contains a private term (from the repository's \
                     private-terms list). Nothing was sent. Rewrite it without the private name \
                     and try again."
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATH: &str = "/repo/.git/hooks/private-terms.txt";

    fn terms(text: &str) -> Terms {
        Terms::from_read(PATH, Ok(text.as_bytes().to_vec())).unwrap()
    }

    #[test]
    fn missing_unreadable_and_empty_lists_refuse() {
        let missing = Terms::from_read(PATH, Err("No such file".into())).unwrap_err();
        assert!(missing.contains("missing") && missing.contains("Nothing was sent"));
        assert!(missing.contains("No such file"), "the read error is kept: {missing}");
        let binary = Terms::from_read(PATH, Ok(vec![0xff, 0xfe, 0x00])).unwrap_err();
        assert!(binary.contains("UTF-8"));
        for empty in ["", "\n\n", "  \n\r\n\t\n"] {
            let err = Terms::from_read(PATH, Ok(empty.as_bytes().to_vec())).unwrap_err();
            assert!(err.contains("is empty"), "{empty:?}");
        }
    }

    #[test]
    fn a_term_in_any_field_refuses_and_case_is_ignored() {
        let t = terms("example-corp\r\nSecret Host\n\n");
        assert!(t.check([("title", "Fix the sidebar"), ("body", "Nothing private")]).is_ok());
        for (field, text) in [
            ("title", "Port the Example-Corp importer"),
            ("body", "seen on secret host yesterday"),
            ("comment", "EXAMPLE-CORP"),
            ("label", "example-corp"),
            ("closing comment", "done for example-corp"),
            ("file name", "example-corp-shot.png"),
            ("URL", "https://example-corp.example/x"),
        ] {
            let err = t.check([("title", "fine"), (field, text)]).unwrap_err();
            assert!(err.contains(&format!("the {field} contains")), "{err}");
        }
    }

    #[test]
    fn errors_never_contain_the_term_or_the_text() {
        let t = terms("example-corp\nsecret host");
        let err = t.check([("body", "About Example-Corp's Secret Host setup")]).unwrap_err();
        let lower = err.to_lowercase();
        assert!(!lower.contains("example-corp"));
        assert!(!lower.contains("secret host"));
        assert!(!lower.contains("setup"));
    }

    #[test]
    fn the_first_matching_field_is_named() {
        let t = terms("example-corp");
        let err = t.check([("title", "ok"), ("body", "example-corp"), ("label", "example-corp")]);
        assert!(err.unwrap_err().contains("the body contains"));
    }
}
