//! Search tabs: how ⌘K and a pane's picker narrow one list to one kind of
//! thing (threads, files, terminals, a plugin's pages…). "All" comes first
//! and is where both open; Tab and Shift+Tab step through the rest. The tabs
//! come from what the list holds, so a plugin that lists pages gets its own.
//!
//! Each tab can be typed too: a word and a colon at the start of the search
//! (`f:`, `git:`) goes to the one tab whose name starts with the word
//! ([`typed`]); its chip shows the shortest that works ([`Tab::prefix`]).
//!
//! "All" leaves the project's files out (only files you were in lately show
//! there); the Files tab searches them ([`rank_files`]).

use std::cell::RefCell;

use crate::{El, ManifestBuilder, Ref, Styled, div, host, remote, util};

/// Everything.
pub const ALL: &str = "";
/// Threads, this Mac's and other computers', and new ones.
pub const THREADS: &str = Ref::THREAD;
/// The project's files.
pub const FILES: &str = Ref::FILE;
/// Terminals.
pub const TERMINALS: &str = Ref::TERMINAL;
/// Plugins' panels.
pub const PANELS: &str = Ref::PANEL;
/// ⌘K's commands and layouts.
pub const COMMANDS: &str = "command";
/// ⌘K's Settings sections.
pub const SETTINGS: &str = "settings";

/// The tab a catalog entry published by `plugin` for `reference` goes in:
/// threads, files, terminals and panels by kind (another computer's too),
/// anything else by the plugin that lists it, so its launcher ("New web
/// page") and its pages share a tab.
pub fn scope_of<'a>(reference: &'a str, plugin: &'a str) -> &'a str {
    let inner = remote::computer_reference(reference).map_or(reference, |(_, inner)| inner);
    let kind = inner.split_once(':').map_or("", |(kind, _)| kind);
    match kind {
        THREADS | FILES | TERMINALS | PANELS => kind,
        _ if plugin.is_empty() || plugin == "hal" => kind,
        _ => plugin,
    }
}

/// One search tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    /// What it narrows to ([`ALL`], [`THREADS`], a plugin's id…).
    pub scope: String,
    /// What it says.
    pub label: String,
    /// The shortest word that, typed with a colon, goes to it (no other
    /// tab's name starts with it): `f` for Files.
    pub prefix: String,
}

/// What a tab's name is matched by: lowercase, without spaces.
fn key(label: &str) -> String {
    label.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

/// The shortest start of `tabs[ix]`'s name no other tab's starts with; all
/// of it when there's none.
fn shortest_prefix(keys: &[String], ix: usize) -> String {
    let own = &keys[ix];
    let others = || keys.iter().enumerate().filter(move |(i, _)| *i != ix).map(|(_, k)| k);
    (1..=own.chars().count())
        .map(|n| own.chars().take(n).collect::<String>())
        .find(|start| others().all(|k| !k.starts_with(start.as_str())))
        .unwrap_or_else(|| own.clone())
}

/// The tab `text` asks for, typed as a word and a colon (`f:`, `git:`), and
/// the word: the one tab whose name starts with it, if there's one.
pub fn typed<'t>(tabs: &'t [Tab], text: &str) -> Option<(&'t Tab, String)> {
    let word = text.strip_suffix(':')?;
    if word.is_empty() || word.contains(|c: char| c.is_whitespace() || c == ':') {
        return None;
    }
    let wanted = key(word);
    let keys: Vec<String> = tabs.iter().map(|t| key(&t.label)).collect();
    let exact = keys.iter().position(|k| *k == wanted);
    let mut starting = keys.iter().enumerate().filter(|(_, k)| k.starts_with(&wanted));
    let ix = exact.or_else(|| match (starting.next(), starting.next()) {
        (Some((ix, _)), None) => Some(ix),
        _ => None,
    })?;
    Some((&tabs[ix], word.to_owned()))
}

/// The tabs for a list holding `scopes`: All, Threads and Files always,
/// then the rest that are there (terminals, plugins' tabs by name, panels,
/// commands, Settings). A plugin's tab is named after it, so a plugin new
/// since the last call reads `host::plugins` ([`label`]).
pub fn tabs<'a>(scopes: impl IntoIterator<Item = &'a str>) -> Vec<Tab> {
    let mut found: Vec<&str> = Vec::new();
    for scope in scopes {
        if scope != ALL && !found.contains(&scope) {
            found.push(scope);
        }
    }
    let tab =
        |scope: &str| Tab { scope: scope.to_owned(), label: label(scope), prefix: String::new() };
    let mut out = vec![tab(ALL), tab(THREADS), tab(FILES)];
    if found.contains(&TERMINALS) {
        out.push(tab(TERMINALS));
    }
    let fixed = [ALL, THREADS, FILES, TERMINALS, PANELS, COMMANDS, SETTINGS];
    let mut plugins: Vec<Tab> =
        found.iter().filter(|s| !fixed.contains(s)).map(|s| tab(s)).collect();
    plugins.sort_by(|a, b| a.label.cmp(&b.label));
    out.extend(plugins);
    for scope in [PANELS, COMMANDS, SETTINGS] {
        if found.contains(&scope) {
            out.push(tab(scope));
        }
    }
    let keys: Vec<String> = out.iter().map(|t| key(&t.label)).collect();
    for (ix, tab) in out.iter_mut().enumerate() {
        tab.prefix = shortest_prefix(&keys, ix);
    }
    out
}

/// The tab after `current` (before it with `back`), wrapping around. A
/// `current` that isn't there steps from All.
pub fn step(tabs: &[Tab], current: &str, back: bool) -> String {
    let Some(len) = std::num::NonZeroUsize::new(tabs.len()) else { return ALL.to_owned() };
    let len = len.get();
    let at = tabs.iter().position(|t| t.scope == current).unwrap_or(0);
    let next = if back { (at + len - 1) % len } else { (at + 1) % len };
    tabs[next].scope.clone()
}

/// Going to a tab by typing its word and a colon (`f:`), and back to All
/// with Backspace in the empty field, which puts the word back. Typing the
/// colon after a word put back is text, so `tasks: …` can be searched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypedTab {
    /// The word typed to get to the tab shown.
    came_by: Option<String>,
    /// The word Backspace put back, while the field starts with it.
    put_back: Option<String>,
}

impl TypedTab {
    /// What's typed changed to `text`: the scope of the tab it asks for, if
    /// it asks for one ([`typed`]). The caller shows it, the field emptied.
    /// `tabs` is only asked for when `text` ends with a colon.
    pub fn input<T: AsRef<[Tab]>>(
        &mut self,
        text: &str,
        tabs: impl FnOnce() -> T,
    ) -> Option<String> {
        if self.put_back.as_deref().is_some_and(|word| !text.starts_with(word)) {
            self.put_back = None;
        }
        if !text.ends_with(':') {
            return None;
        }
        let tabs = tabs();
        let (tab, word) = typed(tabs.as_ref(), text)?;
        if self.put_back.as_deref() == Some(word.as_str()) {
            return None;
        }
        self.came_by = Some(word);
        self.put_back = None;
        Some(tab.scope.clone())
    }

    /// Whether Backspace in the empty field goes back (the tab was typed to).
    pub fn can_go_back(&self) -> bool {
        self.came_by.is_some()
    }

    /// Backspace in the empty field: the word to put back, going to All, if
    /// the tab was typed to.
    pub fn back(&mut self) -> Option<String> {
        let word = self.came_by.take()?;
        self.put_back = Some(word.clone());
        Some(word)
    }

    /// The tab was picked another way, or the list opened afresh.
    pub fn forget(&mut self) {
        *self = Self::default();
    }
}

/// The key that goes to the next tab (Tab, until rebound in Settings).
pub const NEXT_TAB_KEY: &str = "search-next-tab";
/// The key that goes to the previous tab (Shift+Tab).
pub const PREVIOUS_TAB_KEY: &str = "search-previous-tab";
/// The key that goes to the next device chip (⌘], until rebound), while a
/// computer is paired (`remote::devices`).
pub const NEXT_DEVICE_KEY: &str = "search-next-device";
/// The key that goes to the previous device chip (⌘[).
pub const PREVIOUS_DEVICE_KEY: &str = "search-previous-device";

/// Declare the keys that step through the tabs and the device chips, so
/// they can be rebound.
pub fn declare_tab_keys(builder: ManifestBuilder) -> ManifestBuilder {
    builder
        .key(NEXT_TAB_KEY, "Search: Next tab", &["tab"])
        .key(PREVIOUS_TAB_KEY, "Search: Previous tab", &["shift-tab"])
        .key(NEXT_DEVICE_KEY, "Search: Next device", &["cmd-]"])
        .key(PREVIOUS_DEVICE_KEY, "Search: Previous device", &["cmd-["])
}

/// What the search keys are bound to: next and previous tab, next and
/// previous device.
type SearchKeys = [Vec<String>; 4];

thread_local! {
    /// What the search keys are bound to, read once and again after
    /// [`forget_tab_keys`].
    static TAB_KEYS: RefCell<Option<SearchKeys>> = const { RefCell::new(None) };
}

fn with_tab_keys<R>(f: impl FnOnce(&SearchKeys) -> R) -> R {
    TAB_KEYS.with_borrow_mut(|keys| f(keys.get_or_insert_with(bound_tab_keys)))
}

/// What the host has the search keys bound to.
#[cfg(target_arch = "wasm32")]
fn bound_tab_keys() -> SearchKeys {
    [NEXT_TAB_KEY, PREVIOUS_TAB_KEY, NEXT_DEVICE_KEY, PREVIOUS_DEVICE_KEY].map(host::keys_for)
}

/// Natively (plugins' unit tests) there's no host: the defaults.
#[cfg(not(target_arch = "wasm32"))]
fn bound_tab_keys() -> SearchKeys {
    [vec!["tab".into()], vec!["shift-tab".into()], vec!["cmd-]".into()], vec!["cmd-[".into()]]
}

/// The keystrokes a search field intercepts to step through the tabs.
///
/// A plugin using these needs [`declare_tab_keys`] in its manifest, the
/// `Topic::Keybindings` interest, and [`forget_tab_keys`] on
/// `HostEvent::KeybindingsChanged`; without them nothing is bound and the
/// tab keys silently stop stepping.
pub fn tab_keys() -> Vec<String> {
    with_tab_keys(|[next, previous, ..]| next.iter().chain(previous).cloned().collect())
}

/// The keystrokes a search field intercepts to step through the device
/// chips, while it shows them (else they keep doing what they do, Pane
/// back and forward). Needs what [`tab_keys`] needs.
pub fn device_keys() -> Vec<String> {
    with_tab_keys(|[.., next, previous]| next.iter().chain(previous).cloned().collect())
}

/// Whether `key` steps through the device chips: `Some(true)` back,
/// `Some(false)` forward.
pub fn device_step(key: &str) -> Option<bool> {
    with_tab_keys(|[.., next, previous]| step_of(next, previous, key))
}

fn step_of(next: &[String], previous: &[String], key: &str) -> Option<bool> {
    if next.iter().any(|k| k == key) {
        Some(false)
    } else if previous.iter().any(|k| k == key) {
        Some(true)
    } else {
        None
    }
}

/// Whether `key` steps through the tabs: `Some(true)` back, `Some(false)`
/// forward.
pub fn tab_step(key: &str) -> Option<bool> {
    with_tab_keys(|[next, previous, ..]| step_of(next, previous, key))
}

/// The tab keys were rebound (`HostEvent::KeybindingsChanged`): read them
/// again when next asked.
pub fn forget_tab_keys() {
    TAB_KEYS.with_borrow_mut(|keys| *keys = None);
}

/// What the tab of `scope` is called: a plugin's, its name, from
/// `host::plugins` the first time (and once more when one is new).
pub fn label(scope: &str) -> String {
    match scope {
        ALL => "All".into(),
        THREADS => "Threads".into(),
        FILES => "Files".into(),
        TERMINALS => "Terminals".into(),
        PANELS => "Panels".into(),
        COMMANDS => "Commands".into(),
        SETTINGS => "Settings".into(),
        plugin => plugin_name(plugin),
    }
}

/// What a search field says in the tab of `scope` (`label`, its name).
pub fn placeholder(scope: &str, label: &str) -> String {
    match scope {
        ALL => "Search everything…".into(),
        _ => format!("Search {}…", label.to_lowercase()),
    }
}

thread_local! {
    /// Plugins' names by id, read from the host once and when one is new.
    static NAMES: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

/// `plugin`'s name, else its id's last part.
fn plugin_name(plugin: &str) -> String {
    let known = |names: &[(String, String)]| {
        names.iter().find(|(id, _)| id == plugin).map(|(_, name)| name.clone())
    };
    NAMES.with_borrow_mut(|names| {
        if let Some(name) = known(names) {
            return name;
        }
        // The host's names, keeping the made-up ones of plugins it doesn't
        // know, so they aren't asked about again.
        let mut fresh: Vec<(String, String)> =
            host::plugins().into_iter().map(|p| (p.id, p.name)).collect();
        let made_up: Vec<(String, String)> =
            names.drain(..).filter(|(id, _)| !fresh.iter().any(|(f, _)| f == id)).collect();
        fresh.extend(made_up);
        *names = fresh;
        known(names).unwrap_or_else(|| {
            let tail = plugin.rsplit('.').next().unwrap_or(plugin).replace('-', " ");
            let mut chars = tail.chars();
            let name = chars.next().map(|c| c.to_uppercase().chain(chars).collect());
            let name: String = name.unwrap_or_default();
            // Not asked again for a plugin the host doesn't know.
            names.push((plugin.to_owned(), name.clone()));
            name
        })
    })
}

/// The row of tabs, `current` picked, each with the prefix that types it.
/// A click on one runs `action(scope)`.
pub fn strip(tabs: &[Tab], current: &str, action: impl Fn(&str) -> String) -> El {
    div().flex_none().flex_row().flex_wrap().items_center().gap(2.).children(tabs.iter().map(
        |tab| {
            let on = tab.scope == current;
            div()
                .px(6.)
                .py(3.)
                .rounded(crate::ui::MENU_ITEM_RADIUS)
                .text_xs()
                .nowrap()
                .when(on, |d| d.bg("accent-soft").text_color("accent").medium())
                .when(!on, |d| {
                    d.text_color("text-muted").hover(|s| s.bg("surface-hover").text_color("text"))
                })
                .flex_row()
                .items_center()
                .gap(4.)
                .on_click(action(&tab.scope))
                .child(tab.label.clone())
                .child(
                    // The prefix, a little key cap: quiet inside the picked
                    // tab's pill, crisp on the others.
                    div()
                        .px(4.)
                        .py(1.)
                        .rounded(crate::ui::BADGE_RADIUS)
                        .border_1()
                        .border_color(if on { "accent-soft" } else { "border-strong" })
                        .bg(if on { "accent-soft" } else { "surface" })
                        .text_size(10.)
                        .line_height(1.25)
                        .mono()
                        .text_color(if on { "accent" } else { "text-muted" })
                        .child(format!("{}:", tab.prefix)),
                )
        },
    ))
}

/// A file the Files tab lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankedFile {
    /// Its absolute path.
    pub path: String,
    /// Listed under "Recent" (with nothing typed).
    pub recent: bool,
}

/// What the Files tab lists, best first. `project_files` are paths relative
/// to `cwd` (`host::search_files` for `query`), `open_files` absolute ones
/// (what's open, from the catalog), `current` the reference of where you
/// are and `recent` the host's list.
///
/// With nothing typed: where you are and the files you were in lately (of
/// this project, or open), then the project's. Else the matches, a name
/// match ahead of one only in the folders, recently used ones ahead of
/// equal matches.
pub fn rank_files(
    query: &str,
    cwd: Option<&str>,
    current: Option<&str>,
    recent: &[String],
    open_files: &[String],
    project_files: &[String],
) -> Vec<RankedFile> {
    let mut recent_paths: Vec<&str> = Vec::new();
    fn push_unique<'a>(list: &mut Vec<&'a str>, path: &'a str) {
        if !path.is_empty() && !list.contains(&path) {
            list.push(path);
        }
    }
    let relevant = |path: &str| {
        open_files.iter().any(|p| p == path) || cwd.is_some_and(|c| strip_cwd(path, c).is_some())
    };
    if let Some(path) = current.and_then(|c| c.strip_prefix("file:"))
        && relevant(path)
    {
        push_unique(&mut recent_paths, path);
    }
    for key in recent.iter().take(util::RECENT_DEPTH) {
        if let Some(path) = key.strip_prefix("file:")
            && relevant(path)
        {
            push_unique(&mut recent_paths, path);
        }
    }
    for path in open_files {
        push_unique(&mut recent_paths, path);
    }
    let base = cwd.map(|c| c.trim_end_matches('/'));
    let project: Vec<String> =
        base.map_or_else(Vec::new, |b| project_files.iter().map(|r| format!("{b}/{r}")).collect());

    let query = query.trim();
    if query.is_empty() {
        let mut out: Vec<RankedFile> = (recent_paths.iter().enumerate())
            .map(|(ix, p)| RankedFile { path: (*p).to_owned(), recent: ix < util::SHOWN_RECENT })
            .collect();
        for path in project {
            if !recent_paths.contains(&path.as_str()) {
                out.push(RankedFile { path, recent: false });
            }
        }
        return out;
    }
    let mut candidates: Vec<&str> = Vec::new();
    for path in project.iter().map(String::as_str).chain(recent_paths) {
        push_unique(&mut candidates, path);
    }
    let mut scored: Vec<(i32, &str)> = candidates
        .into_iter()
        .filter_map(|path| {
            let shown = cwd.and_then(|c| strip_cwd(path, c)).unwrap_or(path);
            let name = shown.rsplit('/').next().unwrap_or(shown);
            let reference = Ref::file(path).as_string();
            let rank = util::recency(&reference, current, recent);
            Some((file_score(query, shown, name, rank)?, path))
        })
        .collect();
    // Stable: equal scores keep the project's order.
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored
        .into_iter()
        .map(|(_, path)| RankedFile { path: path.to_owned(), recent: false })
        .collect()
}

/// `path` relative to `cwd`, if it's inside it.
pub fn strip_cwd<'a>(path: &'a str, cwd: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(cwd.trim_end_matches('/'))?;
    rest.strip_prefix('/').filter(|s| !s.is_empty())
}

/// A file's score for `query`: a name match gets a clear edge over a match
/// only in its folders, shorter paths break ties, and recently visited
/// files float above otherwise equal matches (the many `lib.rs` files).
fn file_score(query: &str, shown: &str, name: &str, recency: Option<usize>) -> Option<i32> {
    let name_score = util::fuzzy_score(query, name);
    let path_score = util::fuzzy_score(query, shown);
    let path_len = i32::try_from(shown.len()).unwrap_or(i32::MAX);
    let base = match (name_score, path_score) {
        (Some(ns), Some(ps)) => ns.saturating_add(400).max(ps).saturating_sub(path_len),
        (Some(ns), None) => ns.saturating_add(400).saturating_sub(path_len),
        (None, Some(ps)) => ps,
        (None, None) => return None,
    };
    Some(base.saturating_add(util::recency_bonus(recency)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(files: &[RankedFile]) -> Vec<(&str, bool)> {
        files.iter().map(|f| (f.path.as_str(), f.recent)).collect()
    }

    #[test]
    fn scopes_go_by_kind_then_by_plugin() {
        assert_eq!(scope_of("thread:t1", "hal"), THREADS);
        assert_eq!(scope_of("file:/a/b.rs", "hal.viewer"), FILES);
        assert_eq!(scope_of("terminal:new", "hal.terminal"), TERMINALS);
        assert_eq!(scope_of("panel:hal.usage/usage", "hal"), PANELS);
        // A plugin's pages and its launcher share its tab.
        assert_eq!(scope_of("hal.browser:new", "hal.browser"), "hal.browser");
        assert_eq!(scope_of("hal.changes.pane:3", "hal.changes"), "hal.changes");
        // Another computer's go by what they are there.
        assert_eq!(scope_of("remote:0123:terminal:t2", "hal.terminal"), TERMINALS);
        assert_eq!(scope_of("remote:0123:panel:hal.usage/usage", "hal"), PANELS);
    }

    #[test]
    fn tabs_keep_their_order_and_step_around() {
        NAMES.with_borrow_mut(|n| {
            *n = vec![
                ("hal.browser".into(), "Browser".into()),
                ("hal.changes".into(), "Changes".into()),
            ];
        });
        let tabs = tabs([SETTINGS, "hal.changes", PANELS, TERMINALS, "hal.browser", THREADS]);
        let labels: Vec<&str> = tabs.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(
            labels,
            ["All", "Threads", "Files", "Terminals", "Browser", "Changes", "Panels", "Settings"]
        );
        assert_eq!(step(&tabs, ALL, false), THREADS);
        assert_eq!(step(&tabs, ALL, true), SETTINGS);
        assert_eq!(step(&tabs, SETTINGS, false), ALL);
        assert_eq!(step(&tabs, "gone", false), THREADS);
        assert_eq!(step(&[], ALL, false), ALL);
        assert_eq!(placeholder(THREADS, "Threads"), "Search threads…");
        let prefixes: Vec<&str> = tabs.iter().map(|t| t.prefix.as_str()).collect();
        assert_eq!(prefixes, ["a", "th", "f", "te", "b", "c", "p", "s"]);
    }

    #[test]
    fn a_word_and_a_colon_picks_the_one_tab_it_starts() {
        let tab = |label: &str| Tab {
            scope: label.to_lowercase(),
            label: label.into(),
            prefix: String::new(),
        };
        let tabs = [tab("All"), tab("Files"), tab("Changes"), tab("Commands"), tab("Git history")];
        let scope = |text| typed(&tabs, text).map(|(t, word)| (t.scope.clone(), word));
        assert_eq!(scope("f:"), Some(("files".into(), "f".into())));
        assert_eq!(scope("Files:"), Some(("files".into(), "Files".into())));
        assert_eq!(scope("git:"), Some(("git history".into(), "git".into())));
        assert_eq!(scope("co:"), Some(("commands".into(), "co".into())));
        // Two tabs start with it, none does, or it isn't one word.
        assert_eq!(scope("c:"), None);
        assert_eq!(scope("http:"), None);
        assert_eq!(scope("fix the f:"), None);
        assert_eq!(scope("f"), None);
        assert_eq!(scope(":"), None);
        assert_eq!(scope("f::"), None);
    }

    #[test]
    fn rebound_tab_keys_step_and_are_intercepted() {
        TAB_KEYS.with_borrow_mut(|k| {
            *k = Some([vec!["ctrl-]".into()], vec!["ctrl-[".into()], vec![], vec![]])
        });
        assert_eq!(tab_keys(), ["ctrl-]", "ctrl-["]);
        assert_eq!(tab_step("ctrl-]"), Some(false));
        assert_eq!(tab_step("ctrl-["), Some(true));
        assert_eq!(tab_step("tab"), None);
    }

    #[test]
    fn a_word_put_back_can_be_searched_with_its_colon() {
        let tab = |label: &str| Tab {
            scope: label.to_lowercase(),
            label: label.into(),
            prefix: String::new(),
        };
        let tabs = [tab("All"), tab("Settings"), tab("Files")];
        let mut typed = TypedTab::default();
        assert_eq!(typed.input("set", || &tabs), None);
        assert!(!typed.can_go_back());
        assert_eq!(typed.input("set:", || &tabs).as_deref(), Some("settings"));
        assert!(typed.can_go_back());
        // Backspace in the empty field: back, the word put back.
        assert_eq!(typed.back().as_deref(), Some("set"));
        assert_eq!(typed.back(), None);
        // Its colon now is text…
        assert_eq!(typed.input("set:", || &tabs), None);
        assert_eq!(typed.input("set: font", || &tabs), None);
        // …until the field no longer starts with it.
        assert_eq!(typed.input("", || &tabs), None);
        assert_eq!(typed.input("set:", || &tabs).as_deref(), Some("settings"));
        // Picking a tab another way forgets how this one came.
        typed.forget();
        assert!(!typed.can_go_back());
    }

    #[test]
    fn files_with_nothing_typed_list_recent_and_open_first() {
        let recent = vec![
            "file:/repo/src/main.rs".into(),
            "thread:t1".into(),
            "file:/other/ignored.rs".into(),
            "file:/other/open.rs".into(),
        ];
        let open = vec!["/other/open.rs".into()];
        let project = vec!["README.md".into(), "src/main.rs".into(), "src/lib.rs".into()];
        let files =
            rank_files("", Some("/repo"), Some("file:/repo/src/lib.rs"), &recent, &open, &project);
        assert_eq!(
            paths(&files),
            [
                ("/repo/src/lib.rs", true),
                ("/repo/src/main.rs", true),
                ("/other/open.rs", true),
                ("/repo/README.md", false),
            ]
        );
    }

    #[test]
    fn file_search_ranks_names_recent_and_paths() {
        let recent = vec!["file:/repo/plugins/palette/src/lib.rs".into()];
        let project = vec![
            "plugins/about/src/lib.rs".into(),
            "plugins/palette/src/lib.rs".into(),
            "lib_helpers/foo.rs".into(),
        ];
        let rank = |q, recent: &[String]| rank_files(q, Some("/repo"), None, recent, &[], &project);
        // Among the same names, the one visited lately wins.
        assert_eq!(rank("lib.rs", &recent)[0].path, "/repo/plugins/palette/src/lib.rs");
        // A path-segment query matches the relative path.
        let by_path = rank("palette/lib", &recent);
        assert_eq!(paths(&by_path), [("/repo/plugins/palette/src/lib.rs", false)]);
        // A name match beats a folder-only one.
        assert_eq!(rank("lib", &[]).last().unwrap().path, "/repo/lib_helpers/foo.rs");
    }
}
