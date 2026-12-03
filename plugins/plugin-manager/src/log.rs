//! The Log pane: the app's log (`hal.plugins:log`) or a plugin's
//! (`hal.plugins:log/<id>`), the same lines `hal log` prints, kept up to
//! date while it's on screen. Also the switch for writing logs to disk.

use std::collections::HashMap;

use hal_sdk::{host::LogLine, panes::Panes, *};

pub const ID: &str = "hal.plugins";
pub const PANEL: &str = "log";
const LIST: &str = "log-lines";
const TICK: &str = "log-tick";
/// How often an open log asks for new lines.
const TICK_MS: u32 = 500;
/// The most lines a pane keeps (the host keeps 2000 of the app's).
const KEEP: u32 = 2000;
/// How long the buttons turn disk logging on for.
pub const DISK_MINUTES: [(u32, &str); 2] = [(30, "30 min"), (120, "2 hours")];

/// Keys a log pane takes when it has the keyboard: (name, title, defaults).
pub const KEYS: [(&str, &str, &[&str]); 3] = [
    ("log-copy", "Log: Copy the lines shown", &["c"]),
    ("log-clear", "Log: Clear the pane (the log keeps its lines)", &["x"]),
    ("log-disk", "Log: Write logs to disk for 30 minutes, or stop", &["d"]),
];

/// The reference of a log: `None`, the app's.
pub fn reference(plugin: Option<&str>) -> String {
    Ref::new(ID, plugin.map_or_else(|| "log".to_owned(), |p| format!("log/{p}"))).as_string()
}

/// The log a view shows: `Some(None)` the app's (also the panel opened
/// on its own, from a pane's picker), `Some(Some(id))` a plugin's, `None`
/// not a log.
fn log_of(view: &ViewInfo) -> Option<Option<String>> {
    if view.surface != PANEL {
        return None;
    }
    let id = Ref::of(view).and_then(|r| r.id_of(ID).map(str::to_owned));
    Some(id.and_then(|id| id.strip_prefix("log/").map(str::to_owned)))
}

/// The key in [`Logs::shown`] of the log a pane's or view's `reference`
/// shows: `panel:hal.plugins/log` is the app's, like `hal.plugins:log`.
fn shown_key(reference: &str) -> Option<String> {
    let r = Ref::parse(reference)?;
    if r.id_of(Ref::PANEL) == Some(format!("{ID}/{PANEL}").as_str()) {
        return Some(self::reference(None));
    }
    let id = r.id_of(ID)?;
    (id == "log" || id.starts_with("log/")).then(|| Ref::new(ID, id).as_string())
}

/// Per-pane log state (keyed by layout slot), so clearing one log pane doesn't
/// clear another pane showing the same log.
#[derive(Default)]
struct LogPane {
    reference: String,
    /// Hide lines up to and including this `seq` (`None` until cleared).
    cleared_at: Option<u64>,
}

#[derive(Default)]
pub struct Logs {
    /// What each open log has, by reference (shared across panes showing it).
    shown: HashMap<String, Shown>,
    /// Per-pane clear mark, keyed by layout slot.
    panes: Panes<LogPane>,
    /// The pending tick's token. Timers outlive a reload: one an earlier
    /// instance armed has another token and is dropped, so the chains
    /// don't double up.
    ticking: Option<String>,
    /// What's in the catalog now (references).
    published: Option<Vec<String>>,
    /// Its keys, as bound now (`None`: ask again).
    keys: Option<Vec<(&'static str, Vec<String>)>>,
}

struct Shown {
    plugin: Option<String>,
    lines: Vec<LogLine>,
    /// The newest line's `seq`.
    last: u64,
}

impl Logs {
    pub fn render(&mut self, view: &ViewInfo) -> Option<El> {
        let plugin = log_of(view)?;
        self.sync_keys();
        self.panes.learn(view.id);
        let pane_key = self.panes.key(view.id);
        let key = reference(plugin.as_deref());
        if !self.shown.contains_key(&key) {
            self.shown
                .insert(key.clone(), Shown { plugin: plugin.clone(), lines: Vec::new(), last: 0 });
            self.fetch();
            self.publish();
        }
        if self.ticking.is_none() {
            // Back on screen (polling stops while no log is): catch up first.
            self.fetch();
            self.arm();
        }
        let cleared_at = {
            let pane = self.panes.get_or_default(view.id);
            if pane.reference != key {
                *pane = LogPane { reference: key.clone(), cleared_at: None };
            }
            pane.cleared_at
        };
        let shown = &self.shown[&key];
        let title = match &plugin {
            None => "App log".to_owned(),
            Some(id) => format!("Log · {}", plugin_name(id)),
        };
        let about = match &plugin {
            None => {
                "What the app said: builds, loads, crashes and errors. Each plugin's own log has what it printed."
            }
            Some(_) => "What it printed (stdout, stderr, host::log), and the app's lines about it.",
        };
        let rows: Vec<String> = shown
            .lines
            .iter()
            .filter(|l| cleared_at.is_none_or(|c| l.seq > c))
            .map(|l| l.seq.to_string())
            .collect();
        let empty = rows.is_empty();
        Some(
            div()
                .size_full()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .px(14.)
                        .py(10.)
                        .border_b(1.)
                        .border_color("border")
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex_col()
                                .child(text(title).text_sm().medium().truncate())
                                .child(text(about).text_xs().text_color("text-faint").truncate()),
                        )
                        .child(
                            ghost_button("Copy")
                                .tooltip(format!("Copy the lines shown ({})", self.keys_hint("log-copy")))
                                .on_click("log-copy"),
                        )
                        .child(
                            ghost_button("Clear")
                                .tooltip(format!(
                                    "Clear this pane; the log keeps its lines ({})",
                                    self.keys_hint("log-clear")
                                ))
                                .on_click("log-clear"),
                        ),
                )
                .child(if empty {
                    div().flex_1().p(14.).child(
                        text(match &plugin {
                            _ if cleared_at.is_some() => {
                                "Cleared. New lines show here as they come."
                            }
                            Some(_) => "Nothing yet: it hasn't printed anything, and the app hasn't said anything about it, since the app started.",
                            None => "Nothing yet.",
                        })
                        .text_xs()
                        .text_color("text-faint"),
                    )
                } else {
                    list(format!("{LIST}:{pane_key}"), rows, true).flex_1().min_h_0()
                })
                .child(
                    div()
                        .flex_none()
                        .px(14.)
                        .py(8.)
                        .border_t(1.)
                        .border_color("border")
                        .child(Self::disk_bar()),
                ),
        )
    }

    pub fn render_item(&self, view: &ViewInfo, key: &str) -> El {
        let Some(plugin) = log_of(view) else { return div() };
        let Some(shown) = self.shown.get(&reference(plugin.as_deref())) else { return div() };
        let found = key
            .parse()
            .ok()
            .and_then(|seq: u64| shown.lines.binary_search_by_key(&seq, |l| l.seq).ok());
        let Some(line) = found.map(|ix| &shown.lines[ix]) else {
            return div();
        };
        let app_line = plugin.is_some() && line.host;
        div()
            .w_full()
            .min_w_0()
            .flex_row()
            .gap(10.)
            .px(14.)
            .py(1.)
            .text_xs()
            .mono()
            .child(text(clock(line.at_ms)).flex_none().text_color("text-faint"))
            .when(app_line, |d| d.child(text("app").flex_none().text_color("accent")))
            .child(sel_text(line.text.clone()).flex_1().min_w_0().text_color(if app_line {
                "text-muted"
            } else {
                "text"
            }))
    }

    /// "Logs are kept in memory · Write to disk for 30 min / 2 hours", or
    /// "Writing to <file> until 17:40 · Stop".
    pub fn disk_bar() -> El {
        let bar = div().flex_row().items_center().gap(8.).text_xs();
        match host::log_to_disk() {
            Some(until) => bar
                .child(icon("file").size(12.).text_color("warning").flex_none())
                .child(
                    text(format!(
                        "Writing every log to {} until {}",
                        host::log_file(),
                        hh_mm(until)
                    ))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color("text-muted"),
                )
                .child(ghost_button("Stop").on_click("log-disk:0")),
            None => DISK_MINUTES.iter().fold(
                bar.child(
                    text("Kept in memory only. Write to disk for")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color("text-faint"),
                ),
                |bar, (minutes, label)| {
                    bar.child(ghost_button(*label).on_click(format!("log-disk:{minutes}")))
                },
            ),
        }
    }

    fn arm(&mut self) {
        let token = timer_token(TICK);
        host::set_timer(TICK_MS, &token);
        self.ticking = Some(token);
    }

    /// Ask every open log for its new lines; keep asking while any is on
    /// screen. Logs in background tabs keep their lines but aren't asked
    /// until they're drawn again. `token`: the timer's (one an earlier
    /// instance armed is dropped).
    pub fn tick(&mut self, token: &str) {
        if self.ticking.as_deref() != Some(token) {
            return;
        }
        self.ticking = None;
        let on_screen: Vec<String> = hal_sdk::panes::all_views()
            .iter()
            .filter(|v| v.plugin == ID)
            .filter_map(|v| shown_key(&v.reference))
            .collect();
        let offscreen: Vec<String> =
            host::offscreen().iter().filter_map(|r| shown_key(r)).collect();
        let before = self.shown.len();
        self.shown.retain(|key, _| on_screen.contains(key) || offscreen.contains(key));
        if self.shown.len() != before {
            self.publish();
        }
        if self.fetch() {
            host::request_render();
        }
        if !on_screen.is_empty() {
            self.arm();
        }
    }

    /// New lines for every open log. Whether any came.
    fn fetch(&mut self) -> bool {
        let mut any = false;
        for shown in self.shown.values_mut() {
            let new = host::log_lines(shown.plugin.as_deref(), shown.last, KEEP);
            if let Some(last) = new.last() {
                shown.last = last.seq;
                shown.lines.extend(new);
                let extra = shown.lines.len().saturating_sub(KEEP as usize);
                shown.lines.drain(..extra);
                any = true;
            }
        }
        any
    }

    pub fn is_timer(token: &str) -> bool {
        token.strip_prefix(TICK).is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
    }

    /// An action from a log pane (or the disk switch in Settings). Whether
    /// it was one.
    pub fn action(&mut self, view: Option<&ViewInfo>, action: &str) -> bool {
        if let Some(view) = view {
            self.panes.learn(view.id);
        }
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        match name {
            "log-copy" => {
                if let Some(view) = view
                    && let Some(shown) = self.shown_for(view)
                {
                    let cleared_at = self.panes.get(view.id).and_then(|p| p.cleared_at);
                    let text: Vec<String> = shown
                        .lines
                        .iter()
                        .filter(|l| cleared_at.is_none_or(|c| l.seq > c))
                        .map(|l| {
                            format!(
                                "{}  {}{}",
                                clock(l.at_ms),
                                if shown.plugin.is_some() && l.host { "app: " } else { "" },
                                l.text
                            )
                        })
                        .collect();
                    host::copy_to_clipboard(&text.join("\n"));
                }
            }
            "log-clear" => {
                if let Some(view) = view
                    && let Some(plugin) = log_of(view)
                    && let Some(shown) = self.shown.get(&reference(plugin.as_deref()))
                {
                    let key = reference(plugin.as_deref());
                    let pane = self.panes.get_or_default(view.id);
                    pane.reference = key;
                    pane.cleared_at = Some(shown.last);
                }
            }
            "log-disk" => {
                let minutes = arg.parse().unwrap_or(0);
                // Only refused to plugins that aren't built-ins.
                if let Err(err) = host::set_log_to_disk(minutes) {
                    host::log(&err);
                }
                host::request_render();
            }
            "open-log" => {
                host::close_modal();
                let plugin = (!arg.is_empty()).then_some(arg);
                host::open(&reference(plugin), Placement::Auto);
            }
            _ => return false,
        }
        true
    }

    /// A key a log pane took (see [`KEYS`]).
    pub fn key(&mut self, view: Option<&ViewInfo>, key: &str) {
        // The keys are the plugin's, so Settings › Plugins gets them too: only
        // a Log pane acts on them.
        if view.and_then(log_of).is_none() {
            return;
        }
        let Some((name, ..)) =
            KEYS.iter().find(|(name, ..)| self.keys_of(name).iter().any(|k| k == key))
        else {
            return;
        };
        match *name {
            "log-disk" => {
                let minutes = if host::log_to_disk().is_some() { 0 } else { DISK_MINUTES[0].0 };
                self.action(view, &format!("log-disk:{minutes}"));
            }
            other => {
                self.action(view, other);
            }
        }
    }

    pub fn keybindings_changed(&mut self) {
        self.keys = None;
    }

    pub fn views_changed(&mut self) {
        self.panes.sync(ID);
    }

    fn shown_for(&self, view: &ViewInfo) -> Option<&Shown> {
        let plugin = log_of(view)?;
        self.shown.get(&reference(plugin.as_deref()))
    }

    fn keys_of(&self, name: &str) -> &[String] {
        self.keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|(n, _)| *n == name))
            .map_or(&[], |(_, k)| k.as_slice())
    }

    fn keys_hint(&self, name: &str) -> String {
        self.keys_of(name).first().map_or_else(String::new, |k| util::pretty_keys(k))
    }

    fn sync_keys(&mut self) {
        if self.keys.is_none() {
            let keys: Vec<_> =
                KEYS.iter().map(|(name, ..)| (*name, host::keys_for(name))).collect();
            host::set_view_keys(
                &keys.iter().flat_map(|(_, k)| k.iter().cloned()).collect::<Vec<_>>(),
            );
            self.keys = Some(keys);
        }
    }

    /// The app log, always; and each plugin log that's open, so its pane
    /// has a title.
    pub fn publish(&mut self) {
        let mut open: Vec<String> = self.shown.values().filter_map(|s| s.plugin.clone()).collect();
        open.sort();
        if self.published.as_ref() == Some(&open) {
            return;
        }
        let app = CatalogEntry {
            reference: reference(None),
            title: "App log".into(),
            icon: Some("list".into()),
            detail: Some("What the app said: builds, loads, crashes, errors".into()),
            ..Default::default()
        };
        let entries: Vec<CatalogEntry> = std::iter::once(app)
            .chain(open.iter().map(|id| CatalogEntry {
                reference: reference(Some(id)),
                title: format!("Log · {}", plugin_name(id)),
                icon: Some("list".into()),
                detail: Some(id.clone()),
                ..Default::default()
            }))
            .collect();
        host::publish_catalog(&entries);
        self.published = Some(open);
    }
}

fn plugin_name(id: &str) -> String {
    host::plugins().into_iter().find(|p| p.id == id).map_or_else(|| id.to_owned(), |p| p.name)
}

/// "17:03:01.123", local time.
fn clock(at_ms: u64) -> String {
    let local = i64::try_from(at_ms / 1000).unwrap_or(0) + i64::from(host::utc_offset());
    let secs = local.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}.{:03}", secs / 3600, secs / 60 % 60, secs % 60, at_ms % 1000)
}

/// "17:40", local time.
fn hh_mm(at_ms: u64) -> String {
    clock(at_ms).chars().take(5).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_ticks_are_told_apart() {
        assert!(Logs::is_timer("log-tick:1f"));
        // An earlier build's token.
        assert!(Logs::is_timer("log-tick"));
        assert!(!Logs::is_timer("log-tickle"));
        assert!(!Logs::is_timer("focus-name"));
        // A tick this instance didn't arm is dropped (and doesn't re-arm).
        let mut logs = Logs::default();
        logs.tick("log-tick:1f");
        assert!(logs.ticking.is_none());
    }

    #[test]
    fn panes_and_views_map_to_the_logs_they_show() {
        assert_eq!(shown_key("panel:hal.plugins/log").as_deref(), Some("hal.plugins:log"));
        assert_eq!(shown_key("hal.plugins:log").as_deref(), Some("hal.plugins:log"));
        assert_eq!(
            shown_key("hal.plugins:log/hal.files").as_deref(),
            Some("hal.plugins:log/hal.files")
        );
        assert_eq!(shown_key("panel:hal.plugins/plugins"), None);
        assert_eq!(shown_key("hal.plugins:plugins"), None);
        assert_eq!(shown_key("thread:abc"), None);
    }
}
