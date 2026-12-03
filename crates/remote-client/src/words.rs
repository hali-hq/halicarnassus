//! The session's texts as a desktop client shows them. The session words
//! them for the phone ("your Mac", "this phone", "scan"); a desktop pairs
//! with any computer, Linux servers included, by pasting a link.
//! [`for_computer`] rewords them, whole sentences first, then the nouns
//! left, so the session keeps one set of texts and the phone's don't change.

/// Whole texts (or the start of one) whose wording differs past the nouns.
const SENTENCES: &[(&str, &str)] = &[
    (
        "The Mac said it doesn't know this phone. If you removed it in the Mac's Settings → \
         Remote, pair it again.",
        "That computer said it doesn't know this one. If it was removed there (Settings → \
         Remote, or `hal remote forget`), pair it again.",
    ),
    (
        "Show a new code on your Mac and scan again.",
        "Make a new pairing link on that computer and add it again.",
    ),
    (
        "What answered isn't your Mac's remote access",
        "What answered isn't that computer's remote access",
    ),
    ("Something other than your Mac answered.", "Something other than that computer answered."),
    ("Your Mac isn't reachable:", "That computer isn't reachable:"),
    ("The Mac and this app speak", "That computer and this one speak"),
    ("this app speaks", "this one speaks"),
];

/// The nouns left, in the order they're tried.
const NOUNS: &[(&str, &str)] = &[
    ("The Mac's", "That computer's"),
    ("the Mac's", "that computer's"),
    ("your Mac", "that computer"),
    ("The Mac", "That computer"),
    ("the Mac", "that computer"),
    ("this app", "this computer"),
    ("this phone", "this computer"),
];

/// `text` (a [`crate::Connection`] error, refusal or reason, or an
/// [`crate::Error`]'s) as a desktop client shows it.
pub fn for_computer(text: &str) -> String {
    let mut out = text.to_owned();
    for (from, to) in SENTENCES.iter().chain(NOUNS) {
        if out.contains(from) {
            out = out.replace(from, to);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{
        PAIRING_CANCELLED, PAIRING_INTERRUPTED, PAIRING_TIMED_OUT, refusal_texts, unreachable_text,
    };

    fn phone_words(text: &str) -> bool {
        ["Mac", "phone", "scan", "this app"].iter().any(|word| text.contains(word))
    }

    #[test]
    fn no_text_speaks_of_a_mac_or_a_phone() {
        let mut texts: Vec<String> = vec![
            PAIRING_CANCELLED.into(),
            PAIRING_TIMED_OUT.into(),
            PAIRING_INTERRUPTED.into(),
            unreachable_text().into(),
        ];
        texts.extend(refusal_texts().iter().map(|t| (*t).to_owned()));
        texts.extend(crate::session::other_texts().iter().map(|t| (*t).to_owned()));
        texts.extend(crate::wire::texts().iter().map(|t| (*t).to_owned()));
        texts.push("The connection to the Mac broke (reset by peer)".into());
        texts.push("The Mac answered with HTTP 404 instead of opening a connection".into());
        texts.push(
            "The Mac speaks version 3 of the protocol and this app speaks 2: update the older one"
                .into(),
        );
        for text in texts {
            let worded = for_computer(&text);
            assert!(!phone_words(&worded), "{text:?} became {worded:?}");
        }
    }

    #[test]
    fn sentences_read_right() {
        assert_eq!(
            for_computer(PAIRING_INTERRUPTED),
            "Pairing was interrupted. Make a new pairing link on that computer and add it again."
        );
        assert_eq!(for_computer("The Mac didn't answer"), "That computer didn't answer");
        assert_eq!(
            for_computer("Couldn't send to the Mac (x)"),
            "Couldn't send to that computer (x)"
        );
    }
}
