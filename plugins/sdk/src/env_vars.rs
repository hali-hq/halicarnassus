//! Environment variables typed on one line, as `KEY=VALUE` words: a new
//! thread's (the composer's Environment…) and a Claude account's defaults
//! for its new threads (Settings).

/// Space-separated `KEY=VALUE` words as variables; the first word that
/// isn't one is the error.
pub fn parse(text: &str) -> Result<Vec<(String, String)>, String> {
    text.split_whitespace()
        .map(|word| match word.split_once('=') {
            Some((key, value)) if !key.is_empty() => Ok((key.to_owned(), value.to_owned())),
            _ => Err(word.to_owned()),
        })
        .collect()
}

/// Variables as the field shows them.
pub fn text(env: &[(String, String)]) -> String {
    env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
}

/// A short label: its one variable's name, or how many.
pub fn summary(env: &[(String, String)]) -> String {
    match env {
        [(key, _)] => key.clone(),
        _ => format!("{} variables", env.len()),
    }
}

/// Whether the one-line field can show `env` and give it back unchanged:
/// no name or value has whitespace (one set from the CLI may).
pub fn editable(env: &[(String, String)]) -> bool {
    env.iter().all(|(k, v)| !k.contains(char::is_whitespace) && !v.contains(char::is_whitespace))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_is_typed_as_key_value_words() {
        let env = parse("  A=1 B=x=y  C= ").unwrap();
        let want = [("A", "1"), ("B", "x=y"), ("C", "")]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .to_vec();
        assert_eq!(env, want);
        assert_eq!(text(&env), "A=1 B=x=y C=");
        assert!(parse("").unwrap().is_empty());
        assert_eq!(parse("A=1 oops"), Err("oops".to_owned()));
        assert_eq!(parse("=1"), Err("=1".to_owned()));
        assert_eq!(summary(&env[..1]), "A");
        assert_eq!(summary(&env), "3 variables");
        assert!(editable(&env));
        assert!(!editable(&[("A".into(), "x y".into())]));
        assert!(!editable(&[("A B".into(), "1".into())]));
    }
}
