//! The parts of the skill resolver (`skills`) that only read text: a
//! SKILL.md's frontmatter, a skill name, Codex's `agents/openai.yaml`
//! policy. Here, without the app around them, so the `hal` CLI's skill
//! copier (`hal skills stage`) checks a copy with the resolver's own rules.
use std::collections::{HashMap, HashSet};

/// Longest description kept.
pub const MAX_DESCRIPTION: usize = 1024;
/// Longest skill name taken.
const MAX_NAME: usize = 64;

/// Letters, digits, `-`, `_` and `.`, starting with a letter or digit: safe
/// as a file name, a command-line argument and in every CLI's skill syntax.
pub fn valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// What SKILL.md's frontmatter says.
#[derive(Debug, Default, PartialEq)]
pub struct Front {
    pub name: Option<String>,
    pub description: String,
    /// `disable-model-invocation: true`: only the user invokes it.
    pub manual_only: bool,
    /// Its `disable-model-invocation` is a plain, unquoted `true` on one
    /// line: what a reader that honours only the boolean (Antigravity's)
    /// keeps as only the user's. Anything else that's `manual_only` is
    /// unclear.
    pub plain_true: bool,
}

/// The keys read from the frontmatter.
const KEYS: [&str; 3] = ["name", "description", MANUAL];
const MANUAL: &str = "disable-model-invocation";

/// Read SKILL.md's YAML frontmatter, if it has any. Only a subset is
/// understood: plain and quoted scalars, and `>`/`|` blocks. Anything that
/// another YAML reader could read differently for the keys used here (a
/// quoted or complex key, a key given twice, an anchor, tag, alias or flow
/// value) makes the package unusable rather than guessed at, so the name
/// here is the one a CLI sees. An unclosed frontmatter is an error.
#[expect(
    clippy::too_many_lines,
    reason = "one pass over the lines, kept whole as the resolver had it"
)]
pub fn frontmatter(text: &str) -> Result<Front, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // YAML breaks lines at a lone CR; `lines` doesn't, so they'd disagree
    // about the frontmatter (the body isn't YAML).
    if front_end(text).is_some_and(|end| lone_cr(text.get(..end).unwrap_or(text))) {
        return Err("its frontmatter has line breaks this app doesn't read".into());
    }
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Ok(Front::default());
    }
    let mut fields: HashMap<&str, String> = HashMap::new();
    let mut block: Option<(&str, Vec<&str>)> = None;
    let mut seen = HashSet::new();
    let mut closed = false;
    // What an indented line can be: nested under the last key (it had no
    // value: `nested`), or the rest of its plain value (`plain`).
    let mut nested: Option<&str> = None;
    let mut plain: Option<&str> = None;
    // `disable-model-invocation` is a plain value on one line.
    let mut manual_plain = false;
    for line in lines {
        if matches!(line.trim_end(), "---" | "...") {
            closed = true;
            break;
        }
        if let Some((_, parts)) = &mut block {
            if line.starts_with([' ', '\t']) || line.trim().is_empty() {
                parts.push(line.trim());
                continue;
            }
            if let Some((key, parts)) = block.take() {
                fields.insert(key, parts.join(" ").trim().to_owned());
            }
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if line.starts_with('\t') {
            return Err("its frontmatter is indented with tabs".into());
        }
        if line.starts_with(' ') {
            if let Some(key) = nested {
                // `name:` with its value on the next line is YAML too, but
                // not what this reads: refused rather than misread.
                if KEYS.contains(&key) {
                    return Err(format!("its frontmatter's `{key}` goes on over lines"));
                }
                continue;
            }
            // A plain value going on over lines; anything else indented
            // (a whole indented mapping) isn't read here.
            let Some(key) = plain.filter(|_| !line.contains(": ")) else {
                return Err("its frontmatter's layout isn't one this app reads".into());
            };
            manual_plain &= key != MANUAL;
            if let Some(value) = fields.get_mut(key) {
                value.push(' ');
                value.push_str(line.split(" #").next().unwrap_or(line).trim());
            }
            continue;
        }
        if line.starts_with(['"', '\'', '?', '{', '[', '&', '*', '!', '-', '<', '%', '|', '>']) {
            return Err("its frontmatter has keys this app doesn't read the same way".into());
        }
        nested = None;
        plain = None;
        let Some((key, value)) =
            line.split_once(": ").or_else(|| line.strip_suffix(':').map(|k| (k, "")))
        else {
            if KEYS.iter().any(|k| line.starts_with(k)) {
                return Err("its frontmatter has a key without `: `".into());
            }
            continue;
        };
        let (key, value) = (key.trim_end(), value.trim());
        if key == "<<" {
            return Err("its frontmatter merges in keys from elsewhere".into());
        }
        if value.is_empty() || value.starts_with('#') {
            nested = Some(key);
        } else if !value.starts_with(['>', '|', '"', '\'']) {
            plain = Some(key);
        }
        if !KEYS.contains(&key) {
            continue;
        }
        if !seen.insert(key) {
            return Err(format!("its frontmatter gives `{key}` twice"));
        }
        if value.starts_with(['&', '*', '!', '{', '[', '@', '`']) {
            return Err(format!("its frontmatter's `{key}` isn't a plain value"));
        }
        if key == MANUAL {
            manual_plain = !value.starts_with(['>', '|', '"', '\'']);
        }
        if value.starts_with(['>', '|']) {
            block = Some((key, Vec::new()));
        } else {
            fields.insert(key, scalar(value)?);
        }
    }
    if !closed {
        return Err("its frontmatter never ends".into());
    }
    if let Some((key, parts)) = block {
        fields.insert(key, parts.join(" ").trim().to_owned());
    }
    // `true`, or anything unclear: treat it as only the user's to invoke.
    let manual = fields.get(MANUAL).map(String::as_str);
    let manual_only = !matches!(manual, None | Some("false"));
    let plain_true = manual_plain && manual == Some("true");
    let description = fields.remove("description").unwrap_or_default();
    Ok(Front {
        name: fields.remove("name").filter(|v| !v.is_empty()),
        description: shorten(&description, MAX_DESCRIPTION),
        manual_only,
        plain_true,
    })
}

/// A one-line scalar: quoted (its quotes off), or plain (a ` #` comment off).
fn scalar(value: &str) -> Result<String, String> {
    for q in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(q) {
            let Some((inner, after)) = rest.split_once(q) else {
                return Err("its frontmatter has an unclosed quote".into());
            };
            let after = after.trim();
            if !(after.is_empty() || after.starts_with('#')) || inner.contains('\\') {
                return Err("its frontmatter has a quoted value this app doesn't read".into());
            }
            return Ok(inner.to_owned());
        }
    }
    let plain = value.split(" #").next().unwrap_or(value).trim_end();
    Ok(plain.to_owned())
}

/// `text` cut to at most `max` bytes, at a character boundary.
pub fn shorten(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let end = (0..=max).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
    text.get(..end).unwrap_or_default().to_owned()
}

/// The longest `agents/openai.yaml` read; a longer one counts as
/// manual-only (what follows could restrict it).
pub const MAX_POLICY: usize = 16 * 1024;

/// Codex's own switch for a skill only the user may invoke, in the text of
/// `agents/openai.yaml` (all of it, [`MAX_POLICY`] at most): its
/// `allow_implicit_invocation` (under a top-level `policy:`) anything but
/// a plain `true`. Only block-style YAML is read: plain keys, one-line
/// values, nested mappings and `- ` lists. Any other layout (flow
/// mappings, anchors, aliases, tags, block scalars, tabs, another
/// document, a key given twice at the top, the key anywhere else) counts
/// as manual-only: another reader might find a restriction there.
pub fn policy_manual_only(text: &str) -> bool {
    text.len() > MAX_POLICY || lone_cr(text) || !policy_allows_model(text).unwrap_or(false)
}

/// A CR not followed by LF: a line break to YAML, not to [`str::lines`].
/// One at the very end isn't: the text may be a head cut inside a CRLF.
fn lone_cr(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| b == b'\r' && i + 1 < bytes.len() && bytes.get(i + 1) != Some(&b'\n'))
}

/// Where SKILL.md's frontmatter ends (after its closing `---` or `...`)
/// as YAML reads lines (a lone CR breaks one too); the whole text if it
/// never closes; `None` if it has none.
fn front_end(text: &str) -> Option<usize> {
    let mut at = 0;
    let mut first = true;
    loop {
        let rest = text.get(at..)?;
        let len = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let line = rest.get(..len)?.trim_end();
        if first {
            if line != "---" {
                return None;
            }
            first = false;
        } else if matches!(line, "---" | "...") {
            return Some(at + len);
        }
        if len == rest.len() {
            return Some(text.len());
        }
        at += len + 1;
    }
}

/// `line` without its comment: a `#` at its start or after a space, outside
/// quotes. A quote opens a quoted scalar only where one can start (the
/// line's start, or after `: ` or `- `): the apostrophe in `Team's` doesn't.
fn uncommented(line: &str) -> &str {
    let mut quote = None;
    let mut after_space = true;
    for (i, c) in line.char_indices() {
        let before = line.get(..i).unwrap_or_default();
        let boundary = before.trim().is_empty() || before.ends_with(": ") || before.ends_with("- ");
        match (quote, c) {
            (None, '#') if after_space => return before,
            (None, '"' | '\'') if boundary => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            _ => {}
        }
        after_space = c == ' ';
    }
    line
}

/// Whether the policy lets the model invoke the skill; `None` for a layout
/// this doesn't read.
fn policy_allows_model(text: &str) -> Option<bool> {
    const KEY: &str = "allow_implicit_invocation";
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut allow = None;
    let mut top: Option<&str> = None;
    let mut tops = HashSet::new();
    // How far the first line under `policy:` is indented.
    let mut child: Option<usize> = None;
    for (n, line) in text.lines().enumerate() {
        if line.contains('\t') {
            return None;
        }
        let content = uncommented(line).trim_end();
        if content.is_empty() || (n == 0 && content == "---") {
            continue;
        }
        let indent = content.len() - content.trim_start().len();
        let mut body = content.trim_start();
        let mut item = false;
        while let Some(rest) = body.strip_prefix("- ").or_else(|| (body == "-").then_some("")) {
            body = rest.trim_start();
            item = true;
        }
        if body.is_empty() {
            continue;
        }
        // A list's quoted scalar.
        if item && body.starts_with(['"', '\'']) {
            if body.contains(KEY) {
                return None;
            }
            scalar(body).ok()?;
            continue;
        }
        if body.starts_with(['{', '[', '&', '*', '!', '|', '>', '%', '@', '`', '?', '"', '\''])
            || matches!(body, "---" | "...")
        {
            return None;
        }
        let Some((key, value)) =
            body.split_once(": ").or_else(|| body.strip_suffix(':').map(|k| (k, "")))
        else {
            // A plain value going on over lines, or a list's scalar.
            if body.contains(KEY) || body.contains(": ") {
                return None;
            }
            continue;
        };
        let value = value.trim();
        if !key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            || value.starts_with(['{', '[', '&', '*', '!', '|', '>', '%', '@', '`'])
            || value.contains(KEY)
        {
            return None;
        }
        // `a: b: c` is no YAML a reader agrees on.
        if !value.starts_with(['"', '\'']) && value.contains(": ") {
            return None;
        }
        if !value.is_empty() {
            scalar(value).ok()?;
        }
        if indent == 0 && !item {
            if !tops.insert(key) {
                return None;
            }
            top = Some(key);
            child = None;
            if key == KEY {
                return None;
            }
            continue;
        }
        if top == Some("policy") && !item && child.is_none() {
            child = Some(indent);
        }
        if key == KEY {
            if top != Some("policy") || item || child != Some(indent) || allow.is_some() {
                return None;
            }
            allow = Some(value == "true");
        }
    }
    Some(allow.unwrap_or(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_policy_is_read_strictly_and_anything_else_is_manual_only() {
        let manual = policy_manual_only;
        assert!(!manual(""));
        assert!(!manual("interface:\n  display_name: \"Notes\"\n"));
        assert!(!manual("policy:\n  allow_implicit_invocation: true # yes\n"));
        assert!(manual("policy:\n  allow_implicit_invocation: false\n"));
        assert!(manual("policy:\n  allow_implicit_invocation: \"true\"\n"));
        let lists = "dependencies:\n  tools:\n    - type: mcp\n      value: x\npolicy:\n  allow_implicit_invocation: true\n";
        assert!(!manual(lists));
        assert!(!manual("interface:\n  tags:\n    - \"a\"\n    - b\n"));
        for other in [
            "policy: {allow_implicit_invocation: false}\n",
            "interface: {a: 1}\n",
            "policy:\n  nested:\n    allow_implicit_invocation: true\n",
            "policy:\n  x: 1\n    allow_implicit_invocation: true\n",
            "other:\n  allow_implicit_invocation: true\n",
            "allow_implicit_invocation: true\n",
            "policy: &p\n  allow_implicit_invocation: true\n",
            "policy:\n  allow_implicit_invocation: true\npolicy:\n  allow_implicit_invocation: false\n",
            "policy:\n  allow_implicit_invocation: true\n  allow_implicit_invocation: false\n",
            "policy:\n\tallow_implicit_invocation: true\n",
            "description: |\n  allow_implicit_invocation: false\n",
            "\"policy\":\n  allow_implicit_invocation: true\n",
            "a: 1\n---\nb: 2\n",
            "policy: allow_implicit_invocation: false\n",
            "interface: a: b\npolicy:\n  allow_implicit_invocation: true\n",
        ] {
            assert!(manual(other), "{other:?}");
        }
        assert!(manual(&format!("{}\n", "#".repeat(MAX_POLICY + 1))));
        // To YAML a lone CR breaks lines: this is a comment, then a policy.
        assert!(manual("# notes\rpolicy:\r  allow_implicit_invocation: false\r"));
        assert!(manual("# notes\rpolicy:\r  allow_implicit_invocation: true\r"));
        assert!(!manual("policy:\r\n  allow_implicit_invocation: true\r\n"));
        // A hash inside quotes isn't a comment.
        let hashed = "interface:\n  display_name: \"Notes #1\" # ours\n  short: 'a #b'\npolicy:\n  allow_implicit_invocation: true\n";
        assert!(!manual(hashed));
        // An apostrophe inside a plain value opens no quote: the comment
        // after it is one, and the policy below is read.
        let apostrophe = "interface:\n  display_name: Team's Notes # it's ours\npolicy:\n  allow_implicit_invocation: false\n";
        assert!(manual(apostrophe));
        let apostrophe = apostrophe.replace("false", "true");
        assert!(!manual(&apostrophe));
    }

    #[test]
    fn only_a_plain_true_on_one_line_is_plainly_true() {
        let manual = |v: &str| {
            frontmatter(&format!("---\nname: n\ndisable-model-invocation: {v}\n---\n")).unwrap()
        };
        assert!(manual("true").plain_true && manual("true # mine").plain_true);
        for unclear in ["\"true\"", "'true'", "yes", "True", "true\n  more", ">\n  true"] {
            let front = manual(unclear);
            assert!(front.manual_only && !front.plain_true, "{unclear:?}");
        }
        assert!(!manual("false").manual_only && !manual("false").plain_true);
        let crlf = "---\r\nname: n\r\ndisable-model-invocation: true\r\n---\r\n";
        assert!(frontmatter(crlf).unwrap().plain_true);
        // Lone CRs: YAML sees a frontmatter (another name) that `lines` doesn't.
        assert!(frontmatter("---\rname: plan\r---\rBody\r").is_err());
        // The body isn't YAML: a lone CR there is fine.
        let body = frontmatter("---\nname: n\n---\nOne\rTwo\n").unwrap();
        assert_eq!(body.name.as_deref(), Some("n"));
        // A head cut right after a CR of a CRLF isn't refused.
        let head = format!("---\r\nname: n\r\n---\r\n{}\r", "x".repeat(100));
        assert!(frontmatter(&head).is_ok());
        assert!(frontmatter("---\r\nname: n\r").is_err(), "never ends: still refused");
    }
}
