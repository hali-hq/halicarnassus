//! A paired computer's terminals as a workspace tagged with one of its
//! projects opens them (`docs/design/remote-workspaces.md`, section 4).

use crate::host::CatalogItem;
use crate::json::Value;

/// A computer's terminal launcher, as that computer names it.
pub const NEW_TERMINAL: &str = "terminal:new";
/// The plugin that lists "New terminal on B" among a computer's pane
/// picker entries.
const TERMINAL_PLUGIN: &str = "hal.terminal";
/// Where a remote reference's context starts.
const CONTEXT: &str = "#ctx=";

/// A remote project tag's computer and its project there
/// (`remote:<server>:<path>`). None for a local folder or a thread.
pub fn tag_parts(tag: &str) -> Option<(&str, &str)> {
    let server = super::server_id(tag)?;
    let path = tag.strip_prefix(super::PREFIX)?.strip_prefix(server)?.strip_prefix(':')?;
    path.starts_with('/').then_some((server, path))
}

/// The project in a remote reference's context, as that computer names it.
pub fn context_project(reference: &str) -> Option<String> {
    context_str(reference, "project")
}

/// The text field `key` of a remote reference's context (`project`, or
/// `props`, the pane's own).
pub fn context_str(reference: &str, key: &str) -> Option<String> {
    let (_, json) = reference.rsplit_once(CONTEXT)?;
    Value::parse(json)?.get(key)?.as_str().map(str::to_owned)
}

/// "New terminal on B" for the project `tag` names on its computer: that
/// computer's own entry when `entries` (its `host::computer_entries(tag)`)
/// lists one, else the same launcher made here, so its pane says why it
/// can't open one (offline, or no grant) rather than nothing happening.
/// Opening it asks the user to confirm before anything is sent.
pub fn terminal_launcher(tag: &str, entries: &[CatalogItem]) -> Option<String> {
    let (server, path) = tag_parts(tag)?;
    let listed = entries.iter().find(|item| {
        item.plugin == TERMINAL_PLUGIN
            && super::computer_reference(&item.entry.reference) == Some((server, NEW_TERMINAL))
            && context_project(&item.entry.reference).as_deref() == Some(path)
    });
    if let Some(item) = listed {
        return Some(item.entry.reference.clone());
    }
    let mut context = std::collections::BTreeMap::new();
    context.insert("project".to_owned(), Value::String(path.to_owned()));
    // As the host writes a context: no `#` in it, so its start is the only
    // `#ctx=` in the reference.
    let context = Value::Object(context).to_string().replace('#', "\\u0023");
    Some(format!("{}{server}:{NEW_TERMINAL}{CONTEXT}{context}", super::PREFIX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::CatalogEntry;

    const TAG: &str = "remote:0123456789abcdef:/Users/me/app";

    fn entry(plugin: &str, reference: &str) -> CatalogItem {
        CatalogItem {
            plugin: plugin.into(),
            entry: CatalogEntry {
                reference: reference.into(),
                title: "New terminal on B".into(),
                icon: None,
                detail: None,
                busy: false,
                status: None,
                keywords: Vec::new(),
                resolves_in_place: true,
            },
        }
    }

    #[test]
    fn a_tag_names_its_computer_and_project() {
        assert_eq!(tag_parts(TAG), Some(("0123456789abcdef", "/Users/me/app")));
        assert_eq!(tag_parts("/Users/me/app"), None);
        assert_eq!(tag_parts("remote:0123456789abcdef:t1"), None, "a thread");
        assert_eq!(tag_parts("remote::/x"), None);
    }

    #[test]
    fn the_launcher_is_the_computers_own_for_that_project() {
        let ours = r#"remote:0123456789abcdef:terminal:new#ctx={"project":"/Users/me/app"}"#;
        let other = r#"remote:0123456789abcdef:terminal:new#ctx={"project":"/Users/me/site"}"#;
        let elsewhere = r#"remote:fedcba9876543210:terminal:new#ctx={"project":"/Users/me/app"}"#;
        let open = r#"remote:0123456789abcdef:terminal:t1#ctx={"project":"/Users/me/app"}"#;
        let entries = [
            entry("hal.terminal", other),
            entry("hal.terminal", elsewhere),
            entry("hal.terminal", open),
            entry("hal.other", ours),
            entry("hal.terminal", ours),
        ];
        assert_eq!(terminal_launcher(TAG, &entries).as_deref(), Some(ours));
        // Not listed (offline, no grant): made here, the same.
        assert_eq!(terminal_launcher(TAG, &entries[..4]).as_deref(), Some(ours));
        let odd = "remote:0123456789abcdef:/Users/me/#1 \"app\"";
        let made = terminal_launcher(odd, &[]).unwrap();
        assert_eq!(made.matches('#').count(), 1, "{made}");
        assert_eq!(context_project(&made).as_deref(), Some("/Users/me/#1 \"app\""));
        assert_eq!(terminal_launcher("/Users/me/app", &entries), None);
    }
}
