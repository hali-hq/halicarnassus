//! The terminal test hooks (see `dev.rs` for the list): scripted input into
//! a remote terminal, a clipboard file, screen dumps, a latency probe and a
//! dropped reply. Read once at launch; nothing here runs without them.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use gpui::{AnyWindowHandle, App, AsyncApp, Entity};
use hal_remote_client::terminals::HistoryEntry;
use hal_remote_proto::term as wire;
use serde_json::{Value, json};

use crate::ui::terminal::remote::{self, RemoteTerminalView};

/// `HAL_CLIPBOARD_FILE`, read once.
fn clipboard_file() -> Option<&'static str> {
    static FILE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    FILE.get_or_init(|| std::env::var("HAL_CLIPBOARD_FILE").ok().filter(|f| !f.is_empty()))
        .as_deref()
}

/// Put `text` on the clipboard: the pasteboard, or `HAL_CLIPBOARD_FILE`.
pub fn write_clipboard(text: String, cx: &mut App) {
    match clipboard_file() {
        Some(file) => {
            cx.background_executor()
                .spawn(async move {
                    if let Err(err) = std::fs::write(file, &text) {
                        log!("[dev] HAL_CLIPBOARD_FILE: {err}");
                    }
                })
                .detach();
        }
        None => cx.write_to_clipboard(gpui::ClipboardItem::new_string(text)),
    }
}

/// The clipboard's text: the pasteboard's, or `HAL_CLIPBOARD_FILE`'s.
#[cfg_attr(
    dylint_lib = "hal_lints",
    expect(
        blocking_io_on_foreground,
        reason = "a test hook's small file, read where a paste reads the pasteboard"
    )
)]
pub fn read_clipboard(cx: &mut App) -> Option<String> {
    match clipboard_file() {
        Some(file) => std::fs::read_to_string(file).ok(),
        None => cx.read_from_clipboard().and_then(|item| item.text()),
    }
}

/// `HAL_DROP_REPLY`, read once.
fn drop_spec() -> Option<&'static str> {
    static SPEC: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SPEC.get_or_init(|| std::env::var("HAL_DROP_REPLY").ok()).as_deref()
}

/// Whether `HAL_DROP_REPLY` is set: requests are classified for it only then.
pub fn dropping_replies() -> bool {
    drop_spec().is_some()
}

/// `HAL_DROP_REPLY`: whether to hang up instead of sending this reply to a
/// request of `kind` (`terminal_create`).
pub fn drop_reply(kind: &str) -> bool {
    static SEEN: AtomicU64 = AtomicU64::new(0);
    drop_spec().is_some_and(|spec| drop_reply_for(spec, kind, &SEEN))
}

/// [`drop_reply`] for the spec `<kind>:<n>`, counting in `seen`.
fn drop_reply_for(spec: &str, kind: &str, seen: &AtomicU64) -> bool {
    let Some((want, n)) = spec.split_once(':') else { return false };
    let Ok(n) = n.parse::<u64>() else { return false };
    if want != kind {
        return false;
    }
    let seen = seen.fetch_add(1, Ordering::Relaxed) + 1;
    if seen == n {
        log!("[dev] HAL_DROP_REPLY: hanging up instead of reply {seen} to {kind}");
        return true;
    }
    false
}

/// One scripted step of `HAL_TERMINAL_INPUT`.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Text(String),
    Key(String, wire::Modifiers),
    Paste(String),
    Mouse {
        row: u16,
        col: u16,
        kind: wire::MouseKind,
        button: wire::MouseButton,
    },
    Mark(String),
    Commit(String),
    Focus,
    /// Press "Open terminal" on the first pane asking to open one on
    /// another computer (`hal click` can't: it's `hal` input).
    Create,
}

fn parse_step(value: &Value) -> Option<Step> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    if let Some(t) = text("text") {
        return Some(Step::Text(t));
    }
    if let Some(key) = text("key") {
        let mods = value.get("mods").and_then(|m| serde_json::from_value(m.clone()).ok());
        return Some(Step::Key(key, mods.unwrap_or_default()));
    }
    if let Some(t) = text("paste") {
        return Some(Step::Paste(t));
    }
    if let Some(m) = value.get("mouse") {
        let field = |k: &str| m.get(k).and_then(Value::as_u64).and_then(|v| u16::try_from(v).ok());
        let kind = m.get("kind").and_then(|k| serde_json::from_value(k.clone()).ok());
        let button = m.get("button").and_then(|b| serde_json::from_value(b.clone()).ok());
        return Some(Step::Mouse {
            row: field("row")?,
            col: field("col")?,
            kind: kind.unwrap_or(wire::MouseKind::Down),
            button: button.unwrap_or_default(),
        });
    }
    if let Some(t) = text("mark") {
        return Some(Step::Mark(t));
    }
    if let Some(t) = text("commit") {
        return Some(Step::Commit(t));
    }
    if value.get("create").is_some() {
        return Some(Step::Create);
    }
    value.get("focus").map(|_| Step::Focus)
}

/// `HAL_TERMINAL_INPUT`'s steps: `<secs>:<json>` per line.
fn parse_input(spec: &str) -> Vec<(f32, Step)> {
    spec.lines()
        .filter_map(|line| {
            let (secs, json) = line.trim().split_once(':')?;
            let value: Value = serde_json::from_str(json).ok()?;
            Some((secs.trim().parse().ok()?, parse_step(&value)?))
        })
        .collect()
}

/// The remote terminal input goes to: the focused one, else the newest.
fn target(window: AnyWindowHandle, cx: &mut AsyncApp) -> Option<Entity<RemoteTerminalView>> {
    window
        .update(cx, |_, window, cx| {
            let store = cx.try_global::<remote::Store>()?;
            let views: Vec<_> = store.views.values().cloned().collect();
            views
                .iter()
                .find(|v| v.read(cx).is_focused(window))
                .or_else(|| views.iter().max_by_key(|v| v.entity_id()))
                .cloned()
        })
        .ok()
        .flatten()
}

fn run(step: Step, window: AnyWindowHandle, cx: &mut AsyncApp) {
    if step == Step::Create {
        if !cx.update(crate::computers::terminals::dev_confirm_first) {
            log!("[dev] HAL_TERMINAL_INPUT: no pane asking to open a terminal");
        }
        return;
    }
    let Some(view) = target(window, cx) else {
        log!("[dev] HAL_TERMINAL_INPUT: no remote terminal to type into");
        return;
    };
    // The window closed meanwhile: the step goes nowhere.
    window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| match step {
                Step::Text(text) => view.commit(&text, cx),
                Step::Key(key, mods) => view.dev_key(&key, mods, cx),
                Step::Paste(text) => view.paste_text(text, cx),
                Step::Mouse { row, col, kind, button } => {
                    view.dev_mouse(row, col, kind, button, cx)
                }
                Step::Mark(text) => {
                    use gpui::EntityInputHandler as _;
                    view.replace_and_mark_text_in_range(None, &text, None, window, cx);
                }
                Step::Commit(text) => {
                    use gpui::EntityInputHandler as _;
                    view.replace_text_in_range(None, &text, window, cx);
                }
                Step::Focus => view.dev_focus_moved(),
                Step::Create => {}
            });
        })
        .ok();
}

/// Start the hooks `HAL_*` asks for.
pub fn install(window: Option<AnyWindowHandle>, cx: &mut App) {
    if let (Ok(spec), Some(window)) = (std::env::var("HAL_TERMINAL_INPUT"), window) {
        let steps = parse_input(&spec);
        cx.spawn(async move |cx| {
            let mut elapsed = 0.;
            for (at, step) in steps {
                if at > elapsed {
                    cx.background_executor().timer(Duration::from_secs_f32(at - elapsed)).await;
                    elapsed = at;
                }
                run(step, window, cx);
            }
        })
        .detach();
    }
    if let Ok(spec) = std::env::var("HAL_TERMINAL_DUMP") {
        for part in spec.split(',') {
            let Some((secs, path)) = part.split_once(':') else { continue };
            let Ok(secs) = secs.trim().parse::<f32>() else { continue };
            let path = path.trim().to_owned();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_secs_f32(secs)).await;
                let (models, counters) =
                    cx.update(|cx| (models(cx), crate::remote::terminal_counters(cx)));
                cx.background_executor()
                    .spawn(async move {
                        let dump = json!({"computer": models, "host": cores(), "wire": counters});
                        let text = serde_json::to_string_pretty(&dump).unwrap_or_default();
                        if let Err(err) = std::fs::write(&path, text) {
                            log!("[dev] HAL_TERMINAL_DUMP: {err}");
                        }
                    })
                    .await;
            })
            .detach();
        }
    }
    if let (Ok(spec), Some(window)) = (std::env::var("HAL_TERMINAL_PROBE"), window) {
        // `<n>`, or `<secs>:<n>` to start then.
        let (secs, n) = spec.split_once(':').unwrap_or(("0", spec.as_str()));
        let secs: f32 = secs.trim().parse().unwrap_or(0.);
        let n: usize = n.trim().parse().unwrap_or(0);
        if n > 0 {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_secs_f32(secs)).await;
                probe(n, window, cx).await;
            })
            .detach();
        }
    }
}

/// The panes' models, for a dump.
fn models(cx: &App) -> Vec<Value> {
    let Some(store) = cx.try_global::<remote::Store>() else { return Vec::new() };
    store
        .views
        .values()
        .map(|view| {
            let v = view.read(cx);
            let m = &v.model;
            let history: Vec<Value> = m
                .history
                .iter()
                .map(|e| match e {
                    HistoryEntry::Row(n, line) => json!([n, line.text.trim_end()]),
                    HistoryEntry::Gap(g) => json!({"gap": [g.from, g.to]}),
                })
                .collect();
            json!({
                "server": v.server, "mount": v.mount, "process": v.process,
                "rows": m.rows, "cols": m.cols,
                "lines": m.lines.iter().map(|l| l.text.trim_end().to_owned()).collect::<Vec<_>>(),
                "cursor": [m.cursor.row, m.cursor.col, m.cursor.visible],
                "modes": m.modes, "palette": m.palette, "epoch": m.history_epoch,
                "history": history, "uncertain": m.uncertain,
            })
        })
        .collect()
}

/// The host's PTYs' cores, for a dump (each published once if no one
/// follows it). Off the main thread.
fn cores() -> Vec<Value> {
    let registry = crate::processes::global();
    registry
        .list_all()
        .into_iter()
        .filter(|p| p.info.pty)
        .filter_map(|p| {
            let term = registry.term(&p.plugin, &p.info.id)?;
            let screen = match term.latest() {
                Some(screen) => screen,
                None => {
                    let sub = registry.subscribe(&p.plugin, &p.info.id, std::sync::Arc::new(|| {}))?;
                    let deadline = Instant::now() + Duration::from_secs(2);
                    loop {
                        if let Some(screen) = sub.latest() {
                            break screen;
                        }
                        if Instant::now() > deadline {
                            return None;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            };
            let palette: serde_json::Map<String, Value> = screen
                .palette
                .iter()
                .enumerate()
                .filter_map(|(i, c)| c.map(|c| (i.to_string(), json!(c))))
                .collect();
            Some(json!({
                "plugin": p.plugin, "process": p.info.id,
                "rows": screen.size.rows, "cols": screen.size.cols,
                "lines": screen.lines.iter().map(|l| l.text.trim_end().to_owned()).collect::<Vec<_>>(),
                "cursor": [screen.cursor.row, screen.cursor.col, screen.cursor.visible],
                "modes": screen.modes, "palette": palette, "epoch": screen.history_epoch,
                "history_end": screen.history_end,
                "history": screen.history.iter().map(|(n, l)| json!([n, l.text.trim_end()])).collect::<Vec<_>>(),
                "uncertain": screen.uncertain,
            }))
        })
        .collect()
}

/// `HAL_TERMINAL_PROBE`: `n` tagged lines into the focused remote terminal,
/// each timed from sending to its echo in the pane's model.
async fn probe(n: usize, window: AnyWindowHandle, cx: &mut AsyncApp) {
    // Wait for a terminal that's attached.
    let deadline = Instant::now() + Duration::from_secs(60);
    let view = loop {
        if let Some(view) = target(window, cx)
            && cx.update(|cx| view.read(cx).handle.is_some())
        {
            break view;
        }
        if Instant::now() > deadline {
            log!("[dev] HAL_TERMINAL_PROBE: no attached remote terminal");
            return;
        }
        cx.background_executor().timer(Duration::from_millis(100)).await;
    };
    let seen = |view: &Entity<RemoteTerminalView>, tag: &str, cx: &App| {
        view.read(cx).model.lines.iter().any(|l| l.text.contains(tag))
    };
    let mut times: Vec<Duration> = Vec::new();
    let mut unseen = 0;
    for i in 0..n {
        let tag = format!("P{i:05}Q");
        let sent = Instant::now();
        cx.update(|cx| view.update(cx, |v, cx| v.commit(&format!("{tag}\r"), cx)));
        loop {
            if cx.update(|cx| seen(&view, &tag, cx)) {
                times.push(sent.elapsed());
                break;
            }
            if sent.elapsed() > Duration::from_secs(2) {
                unseen += 1;
                break;
            }
            cx.background_executor().timer(Duration::from_micros(500)).await;
        }
    }
    report("remote", &mut times, unseen);
}

/// `q` (0 to 1) in whole percent.
fn percent(q: f64) -> u8 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=100"
    )]
    let percent = (q * 100.).round().clamp(0., 100.) as u8;
    percent
}

fn report(what: &str, times: &mut [Duration], unseen: usize) {
    times.sort();
    let at = |q: f64| {
        times
            .get(times.len().saturating_sub(1) * usize::from(percent(q)) / 100)
            .map_or(0., |d| d.as_secs_f64() * 1000.)
    };
    let line = format!(
        "[dev] terminal probe ({what}): {} echoed, {unseen} unseen; send to frame received p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms",
        times.len(),
        at(0.5),
        at(0.95),
        at(1.0)
    );
    log!("{line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_steps_read_one_per_line() {
        let spec = "1:{\"text\":\"ls\\r\"}\n2.5:{\"key\":\"up\",\"mods\":{\"control\":true}}\n\
                    3:{\"mouse\":{\"row\":1,\"col\":2}}\n4:{\"mark\":\"にほ\"}\n5:{\"commit\":\"日本\"}\n\
                    6:{\"focus\":true}\nbad line\n7:{\"paste\":\"a,b\"}";
        let steps = parse_input(spec);
        assert_eq!(steps.len(), 7);
        assert_eq!(steps[0], (1., Step::Text("ls\r".into())));
        assert_eq!(
            steps[1].1,
            Step::Key("up".into(), wire::Modifiers { control: true, ..Default::default() })
        );
        assert_eq!(
            steps[2].1,
            Step::Mouse {
                row: 1,
                col: 2,
                kind: wire::MouseKind::Down,
                button: wire::MouseButton::Left
            }
        );
        assert_eq!(steps[6].1, Step::Paste("a,b".into()));
    }

    #[test]
    fn a_reply_is_dropped_only_for_its_kind_and_count() {
        let seen = AtomicU64::new(0);
        let drop = |kind| drop_reply_for("terminal_create:2", kind, &seen);
        assert!(!drop("terminal_attach"));
        assert!(!drop("terminal_create"));
        assert!(drop("terminal_create"));
        assert!(!drop("terminal_create"));
        assert!(!drop_reply_for("nonsense", "terminal_create", &seen));
    }
}
