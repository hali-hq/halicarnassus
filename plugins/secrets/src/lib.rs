//! Secrets: the names of the secrets an agent was given for the project of
//! the workspace you're in (`hal secret ask`), each with Delete. Never a
//! value: there's no reveal and no replace.
//!
//! The host keeps the store. This panel asks it for a project's names and
//! to delete one (`call-plugin("hal.host", "secrets-list" | "secrets-delete")`)
//! and reads the answer on [`NAMES`]. In a workspace tagged with a paired
//! computer's project, the pane hands over to that computer's Secrets panel,
//! which lists and deletes there.
//!
//! Settings → Projects mounts the same panel with a `scope` prop (the
//! project's folder): then it shows that project's names alone, without its
//! header and scrolling, as a part of the page.

use std::collections::{HashMap, HashSet};

use hal_sdk::{
    interests::{self, Interest, Topic},
    json::Value,
    workspace::{self, Here},
    *,
};

const ID: &str = "hal.secrets";
const PANEL: &str = "main";
/// Where the host publishes a project's names, keyed by its folder (`""`:
/// threads with no project): `{"names": [..], "error": "..", "revision": n}`.
const NAMES: &str = "hal.secrets.names/v1";
/// Who keeps the store.
const HOST: &str = "hal.host";
/// Below this pane width, a row's Delete is its icon alone.
const NARROW: f32 = 280.;
/// The prop Settings → Projects mounts the panel with: the project's folder.
const SCOPE: &str = "scope";

#[derive(Default)]
struct Secrets {
    /// (view, scope) pairs whose names were asked for: each view asks once
    /// per project it shows, so opening the panel reads them fresh.
    asked: HashSet<(u64, String)>,
    /// The (scope, name) whose Delete was pressed: it asks to confirm.
    confirm: Option<(String, String)>,
    /// Deletes sent, by (scope, name), with the scope's revision then:
    /// "Deleting…" until a newer one comes.
    deleting: HashMap<(String, String), Option<u64>>,
}

/// Which secrets the panel shows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// A scope: a project's folder, or `""` for a thread with no project.
    Scope(String),
    /// A paired computer's project: why it isn't shown here.
    Elsewhere(String),
    /// Nothing to go by.
    Nothing,
}

/// The scope for what the workspace is about: its project, or `""` for a
/// thread with none. `project_of` finds a thread's project.
fn place_of(here: &Here, project_of: impl Fn(&str) -> Option<String>) -> Place {
    match here {
        Here::Project(project) => Place::Scope(project.clone()),
        Here::Thread(thread) => Place::Scope(project_of(thread).unwrap_or_default()),
        Here::Nothing | Here::Unknown => Place::Nothing,
    }
}

/// What `view` shows: its workspace's project here, or the hand-over to
/// a paired computer's panel (with why it's waiting, offline say).
fn place(view: &ViewInfo) -> Place {
    if let Some(scope) = prop(view, SCOPE) {
        return Place::Scope(scope);
    }
    let here = workspace::here().or_active_thread();
    if here.remote() {
        let why = hal_sdk::remote::hand_over(view, &view.reference).unwrap_or_else(|| {
            "This project is on another computer: open Secrets there.".to_owned()
        });
        return Place::Elsewhere(why);
    }
    place_of(&here, |thread| {
        host::projects().into_iter().find(|p| p.threads.iter().any(|t| t == thread)).map(|p| p.path)
    })
}

/// A scope's names as the host published them: none while it hasn't yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Listed {
    names: Vec<String>,
    /// Why the last delete or read failed.
    error: Option<String>,
    revision: Option<u64>,
}

fn parse(value: &str) -> Option<Listed> {
    let value = Value::parse(value)?;
    let names = value.get("names")?.as_array()?.iter().filter_map(Value::as_str);
    Some(Listed {
        names: names.map(str::to_owned).collect(),
        error: value.get("error").and_then(Value::as_str).map(str::to_owned),
        revision: value.get("revision").and_then(Value::as_f64).map(|r| r as u64),
    })
}

fn listed(scope: &str) -> Option<Listed> {
    channels::published(NAMES, None)
        .into_iter()
        .find(|v| v.plugin == HOST && v.key == scope)
        .and_then(|v| parse(&v.value))
}

/// What a click asks the host for.
#[derive(Debug, PartialEq, Eq)]
enum Call {
    Delete(String, String),
}

impl Secrets {
    /// Handle action `act` in `scope`: the host call it makes, if any.
    /// Only the pair the user confirmed is deleted. `revision`: the scope's
    /// names' revision now.
    fn act(
        &mut self,
        scope: &str,
        act: &str,
        revision: impl FnOnce() -> Option<u64>,
    ) -> Option<Call> {
        match act.split_once(':') {
            Some(("delete", name)) => self.confirm = Some((scope.to_owned(), name.to_owned())),
            Some(("confirm", name)) => {
                let pair = (scope.to_owned(), name.to_owned());
                if self.confirm.take().as_ref() != Some(&pair) {
                    return None;
                }
                self.deleting.insert(pair, revision());
                return Some(Call::Delete(scope.to_owned(), name.to_owned()));
            }
            _ if act == "cancel" => self.confirm = None,
            _ => {}
        }
        None
    }

    /// The scope view `view` must ask this host for, once: only one shown
    /// here, never a paired computer's (that computer's own panel asks
    /// there, and says why while it's offline).
    fn list_once(&mut self, view: u64, place: &Place) -> Option<String> {
        let Place::Scope(scope) = place else { return None };
        self.asked.insert((view, scope.clone())).then(|| scope.clone())
    }

    /// The names came back: deletes in a scope with a newer revision are done.
    fn heard(&mut self, revision_of: impl Fn(&str) -> Option<u64>) {
        self.deleting.retain(|(scope, _), sent| revision_of(scope) == *sent);
    }
}

/// A small rounded tile holding `icon`, as the app's cards have.
fn tile(name: &str, size: f32, color: &str) -> El {
    div()
        .flex_none()
        .size(size)
        .rounded((size * 0.25).round())
        .flex_row()
        .items_center()
        .justify_center()
        .bg("surface-raised")
        .border_1()
        .border_color("border")
        .child(icon(name).size((size * 0.5).round()).text_color(color))
}

/// Outlined destructive button, as Settings → Remote's.
fn danger_button(label: &str) -> El {
    div()
        .px(10.)
        .py(4.)
        .rounded(ui::CONTROL_RADIUS)
        .text_sm()
        .medium()
        .text_color("danger")
        .border_1()
        .border_color("danger")
        .cursor_pointer()
        .hover(|s| s.bg("danger-soft"))
        .child(text(label))
}

fn header(scope: &str, count: Option<usize>) -> El {
    let identity = match scope {
        "" => div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(tile("key", 20., "text-muted"))
            .child(text("Threads without a project").text_sm().medium().text_color("text")),
        path => {
            let project = host::projects().into_iter().find(|p| p.path == path);
            let name = project
                .as_ref()
                .map_or_else(|| hal_sdk::remote::project_name(path).to_owned(), |p| p.name.clone());
            let image = project.as_ref().and_then(|p| p.icon.clone());
            div()
                .flex_1()
                .min_w_0()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(project_icon(&name, image.as_deref(), 20.))
                .child(text(name).text_sm().medium().text_color("text").min_w_0().truncate())
        }
    };
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(12.)
        .py(8.)
        .border_b(1.)
        .border_color("border")
        .child(div().flex_1().min_w_0().flex_row().child(identity))
        .when_some(count.filter(|n| *n > 0), |d, n| {
            d.child(
                text(format!("{n} secret{}", if n == 1 { "" } else { "s" }))
                    .text_xs()
                    .text_color("text-faint")
                    .flex_none(),
            )
        })
}

fn error_banner(error: String) -> El {
    div()
        .flex_row()
        .items_start()
        .gap(8.)
        .px(10.)
        .py(8.)
        .rounded(8.)
        .bg("danger-soft")
        .border_1()
        .border_color(faded("danger", 0.35))
        .child(icon("alert").size(14.).mt(1.).flex_none().text_color("danger"))
        .child(text(error).text_xs().text_color("danger").flex_1().min_w_0())
}

fn empty_card() -> El {
    div()
        .p(16.)
        .rounded(10.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .flex_col()
        .gap(8.)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(10.)
                .child(tile("key", 28., "text-muted"))
                .child(text("No secrets for this project").text_sm().semibold().text_color("text")),
        )
        .child(
            text(
                "When an agent needs a token or password, it asks with a card in the thread. \
                 Values stay in this computer's store, never in the conversation.",
            )
            .text_xs()
            .text_color("text-muted"),
        )
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(6.)
                .child(text("Agents run").text_xs().text_color("text-faint"))
                .child(
                    div()
                        .px(6.)
                        .py(2.)
                        .rounded(4.)
                        .bg("code-bg")
                        .border_1()
                        .border_color("border")
                        .mono()
                        .text_xs()
                        .text_color("text")
                        .child("hal secret ask NAME --why …"),
                ),
        )
}

fn footer() -> El {
    div()
        .flex_row()
        .items_start()
        .gap(6.)
        .px(2.)
        .pt(2.)
        .child(icon("shield").size(12.).mt(2.).flex_none().text_color("text-faint"))
        .child(
            text("Names only. Values stay in the store, and agents read them in their shell.")
                .text_xs()
                .text_color("text-faint"),
        )
}

impl Secrets {
    fn row(&self, scope: &str, name: &str, narrow: bool) -> El {
        let key = (scope.to_owned(), name.to_owned());
        let deleting = self.deleting.contains_key(&key);
        let confirming = !deleting && self.confirm.as_ref() == Some(&key);
        let mark = if confirming {
            div()
                .flex_none()
                .size(26.)
                .rounded(6.)
                .flex_row()
                .items_center()
                .justify_center()
                .bg("danger-soft")
                .border_1()
                .border_color(faded("danger", 0.3))
                .child(icon("key").size(13.).text_color("danger"))
        } else {
            tile("key", 26., "text-muted")
        };
        let trailing = if deleting {
            Some(
                div()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .child(spinner())
                    .child(text("Deleting…").text_xs().text_color("text-faint")),
            )
        } else if confirming {
            None
        } else {
            let button = div()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(5.)
                .px(8.)
                .py(4.)
                .rounded(6.)
                .text_xs()
                .text_color("text-muted")
                .cursor_pointer()
                .hover(|s| s.bg("danger-soft").text_color("danger"))
                .on_click(action("delete", name))
                .child(icon("trash").size(12.));
            Some(if narrow { button.tooltip("Delete") } else { button.child(text("Delete")) })
        };
        let line = div()
            .flex_row()
            .items_center()
            .gap(10.)
            .px(12.)
            .py(8.)
            .when(!confirming, |d| d.hover(|s| s.bg("surface-hover")))
            .child(mark)
            .child(
                sel_text(name.to_owned())
                    .text_sm()
                    .mono()
                    .medium()
                    .text_color("text")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .tooltip(name.to_owned()),
            )
            .children(trailing);
        let confirm = confirming.then(|| {
            div()
                .flex_col()
                .gap(8.)
                .px(12.)
                .py(10.)
                .border_t(1.)
                .border_color("border")
                .bg("surface-raised")
                .child(
                    text(format!("Delete {name} from this project? Agents will ask again."))
                        .text_xs()
                        .text_color("text-muted"),
                )
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(8.)
                        .child(ghost_button("Cancel").cursor_pointer().on_click("cancel"))
                        .child(danger_button("Delete").on_click(action("confirm", name))),
                )
        });
        div()
            .flex_col()
            .rounded(8.)
            .bg("surface")
            .border_1()
            .border_color(if confirming { faded("danger", 0.45) } else { Color::from("border") })
            .overflow_hidden()
            .child(line)
            .children(confirm)
    }
}

impl Plugin for Secrets {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Secrets")
            .description("The names of the secrets kept for a project, to delete")
            .panel(PANEL, "Secrets")
            .panel_icon(PANEL, "key")
            .command("open", "Secrets", None)
            .command_keywords("open", &["tokens", "passwords", "keys", "credentials", "api keys"])
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // The names (`NAMES`), and what the workspace is about: its threads
        // and projects, and the panes.
        interests::subscribe(&[
            Interest::channels([NAMES]),
            Interest::all(Topic::Threads),
            Interest::all(Topic::Views),
        ]);
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        let place = place(view);
        if let Some(scope) = self.list_once(view.id, &place) {
            host::call_plugin(HOST, "secrets-list", &[scope]);
        }
        let scope = match place {
            Place::Scope(scope) => scope,
            Place::Elsewhere(why) => {
                return ui::empty_state(why).icon("key").into_el();
            }
            Place::Nothing => {
                return ui::empty_state("Open a project's thread")
                    .icon("folder")
                    .description("Secrets are kept per project and appear here.")
                    .into_el();
            }
        };
        // Embedded in Settings → Projects: the list alone, as part of its page.
        let embedded = prop(view, SCOPE).is_some();
        let Some(listed) = listed(&scope) else {
            if embedded {
                return text("Loading secrets…").text_xs().text_color("text-faint");
            }
            return div()
                .size_full()
                .flex_col()
                .child(header(&scope, None))
                .child(ui::empty_state("Loading secrets…").icon("key").into_el());
        };
        let narrow = view.width > 0. && view.width < NARROW;
        let count = listed.names.len();
        let body = div()
            .w_full()
            .max_w(680.)
            .flex_col()
            .gap(8.)
            .when_some(listed.error, |d, e| d.child(error_banner(e)))
            .when(listed.names.is_empty(), |d| d.child(empty_card()))
            .children(listed.names.iter().map(|name| self.row(&scope, name, narrow)))
            .when(!listed.names.is_empty(), |d| d.child(footer()));
        if embedded {
            return body;
        }
        div().size_full().flex_col().child(header(&scope, Some(count))).child(
            div().id("secrets-list").flex_1().min_h_0().scroll_y().p(12.).flex_col().child(body),
        )
    }

    fn handle(&mut self, view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(command) if command == "open" => {
                host::open(&Ref::panel(format!("{ID}/{PANEL}")).to_string(), Placement::Auto);
            }
            UiEvent::Action(act) => {
                let Some(view) = view else { return };
                let Place::Scope(scope) = place(view) else { return };
                let revision = || listed(&scope).and_then(|l| l.revision);
                if let Some(Call::Delete(scope, name)) = self.act(&scope, &act, revision) {
                    host::call_plugin(HOST, "secrets-delete", &[scope, name]);
                }
                host::request_render();
            }
            _ => {}
        }
    }

    fn on_host_event(&mut self, event: HostEvent) {
        match event {
            // The names came back: a delete sent is done, or said why not.
            HostEvent::ChannelChanged(channel) if channel == NAMES => {
                self.heard(|scope| listed(scope).and_then(|l| l.revision));
                host::request_render();
            }
            // A pane closed: its view asks afresh when it opens again.
            HostEvent::ViewsChanged => {
                let open: HashSet<u64> = host::views().iter().map(|v| v.id).collect();
                self.asked.retain(|(view, _)| open.contains(view));
            }
            _ => {}
        }
    }
}

export_plugin!(Secrets);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scope_is_the_workspaces_project_or_none() {
        let project_of = |t: &str| (t == "t1").then(|| "/p".to_owned());
        assert_eq!(place_of(&Here::Project("/q".into()), project_of), Place::Scope("/q".into()));
        assert_eq!(place_of(&Here::Thread("t1".into()), project_of), Place::Scope("/p".into()));
        // A thread with no project: the host's scope for those.
        assert_eq!(place_of(&Here::Thread("t2".into()), project_of), Place::Scope(String::new()));
        assert_eq!(place_of(&Here::Nothing, project_of), Place::Nothing);
    }

    #[test]
    fn settings_shows_the_project_its_scope_prop_names() {
        let view = ViewInfo {
            id: 1,
            surface: String::new(),
            props: props(&[(SCOPE, "/repo")]),
            reference: String::new(),
            width: 600.,
            height: 400.,
            form_factor: FormFactor::Desktop,
            project: None,
            thread: None,
        };
        assert_eq!(place(&view), Place::Scope("/repo".into()));
    }

    #[test]
    fn the_hosts_names_are_read_with_their_error() {
        assert_eq!(
            parse(r#"{"names": ["A", "B"], "error": null, "revision": 3}"#),
            Some(Listed { names: vec!["A".into(), "B".into()], error: None, revision: Some(3) })
        );
        assert_eq!(
            parse(r#"{"names": ["A"], "error": "Couldn't delete A: locked"}"#),
            Some(Listed {
                names: vec!["A".into()],
                error: Some("Couldn't delete A: locked".into()),
                revision: None
            })
        );
        assert_eq!(parse(r#"{"names": []}"#), Some(Listed::default()));
        assert_eq!(parse("{}"), None);
    }

    #[test]
    fn only_the_confirmed_name_is_deleted_and_cancel_deletes_nothing() {
        let mut s = Secrets::default();
        // Confirm without asking first: nothing.
        assert_eq!(s.act("/p", "confirm:A", || None), None);
        assert_eq!(s.act("/p", "delete:A", || None), None);
        assert_eq!(s.confirm, Some(("/p".into(), "A".into())));
        // Cancelled: the confirm goes, and a later confirm does nothing.
        assert_eq!(s.act("/p", "cancel", || None), None);
        assert_eq!(s.confirm, None);
        assert_eq!(s.act("/p", "confirm:A", || None), None);
        // Asked in one project, confirmed in another: nothing.
        s.act("/p", "delete:A", || None);
        assert_eq!(s.act("/q", "confirm:A", || None), None);
        s.act("/p", "delete:A", || None);
        assert_eq!(s.act("/p", "confirm:A", || None), Some(Call::Delete("/p".into(), "A".into())));
        assert!(s.deleting.contains_key(&("/p".into(), "A".into())));
    }

    #[test]
    fn a_paired_computers_project_asks_this_host_for_nothing() {
        let mut s = Secrets::default();
        let offline = Place::Elsewhere("Ada's MacBook Pro is offline".into());
        assert_eq!(s.list_once(1, &offline), None);
        assert_eq!(s.list_once(1, &Place::Nothing), None);
        assert!(s.asked.is_empty());
        let here = Place::Scope("/p".into());
        assert_eq!(s.list_once(1, &here).as_deref(), Some("/p"));
        assert_eq!(s.list_once(1, &here), None, "once per view");
    }

    #[test]
    fn a_delete_waits_for_its_own_scopes_next_revision() {
        let mut s = Secrets::default();
        s.deleting.insert(("/p".into(), "A".into()), Some(4));
        s.deleting.insert(("/q".into(), "B".into()), Some(9));
        // Another project's names changed: /p's delete still waits.
        s.heard(|scope| Some(if scope == "/p" { 4 } else { 10 }));
        assert!(s.deleting.contains_key(&("/p".into(), "A".into())));
        assert!(!s.deleting.contains_key(&("/q".into(), "B".into())));
        s.heard(|_| Some(5));
        assert!(s.deleting.is_empty());
    }
}
