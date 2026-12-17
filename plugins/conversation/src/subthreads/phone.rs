//! Touch layout for the **Subthreads** section on phones and tablets
//! (`FormFactor::Phone | FormFactor::Tablet`).
//!
//! The mobile app lists it as a tab in a conversation's Panels pane
//! (`PanelScope::Thread`, 308–420 dp wide beside a phone's conversation):
//! - Same family, order and filters as the Mac's drawer section: nested
//!   descendants attention-first (needs input → working → unseen → idle →
//!   archived), `All` / `Active` / `Needs input`, an opt-in `Archived` toggle,
//!   and Parent + Siblings for a child thread with no subthreads of its own.
//! - Per-view state ([`PhoneSection`]), so a phone's filter never moves the
//!   Mac drawer's, and views the phone dropped are forgotten
//!   ([`State::forget_phone_views`]).
//! - Every tap target is at least 44 px tall; no hover, tooltips or keys.
//!   Tapping a row opens that thread on the phone (`host::open` reaches it
//!   as `Event::OpenThread`); archived rows and the archived parent restore
//!   first, and a working row has a Stop button (`host::interrupt`, as the
//!   Mac's has, with no confirm step).

use std::collections::HashSet;

use hal_sdk::{
    interests::{self, Interest, Topic},
    *,
};

use super::{
    Entry, Family, Filter, ParentInfo, State, Status, entry_details, family_scope_ids, load_family,
    open_entry, visible_entries,
};

/// Rows drawn at most, so the tree stays far below the wire's size cap.
const MAX_ROWS: usize = 200;
/// Visual indentation per nesting level, up to [`super::MAX_INDENT_DEPTH`].
const INDENT_PX: f32 = 14.;
/// Smallest tap target, per the phone layout contract.
const TOUCH_PX: f32 = 44.;

/// Whether `view` is drawn on a phone or tablet.
pub(crate) fn is_touch(form_factor: FormFactor) -> bool {
    matches!(form_factor, FormFactor::Phone | FormFactor::Tablet)
}

/// The thread a phone view shows: `view.thread`, else its `thread` prop.
/// Never the Mac's active thread, which says nothing about the phone.
pub(crate) fn phone_thread(view: &ViewInfo) -> Option<String> {
    view.thread
        .as_deref()
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .or_else(|| prop(view, "thread").filter(|t| !t.is_empty()))
}

/// One phone view's filter and archived toggle, reset when it shows
/// another thread.
#[derive(Default)]
pub(super) struct PhoneSection {
    thread: String,
    filter: Filter,
    show_archived: bool,
}

/// What a row shows besides its [`Entry`]: model name and worktree branch.
#[derive(Default)]
struct RowMeta {
    model: Option<String>,
    branch: Option<super::Branch>,
}

impl State {
    fn phone_section(&mut self, view_id: u64, thread: &str) -> &mut PhoneSection {
        let sec = self.phone.entry(view_id).or_default();
        if sec.thread != thread {
            *sec = PhoneSection { thread: thread.to_owned(), ..PhoneSection::default() };
        }
        sec
    }

    /// Render the Subthreads section for a phone or tablet view of `thread`.
    pub fn render_phone(&mut self, view: &ViewInfo, thread: &str) -> El {
        if !self.phone.contains_key(&view.id) {
            // Reading the phone's views is what makes the host send us
            // `PhoneViewsChanged` (`on_phone_views_changed`), so a tab the
            // phone closes is forgotten. Once per new view, before its first
            // tap can reach `phone_section`.
            host::phone_views();
        }
        let sec = self.phone_section(view.id, thread);
        let (stored, show_archived) = (sec.filter, sec.show_archived);
        let family = load_family(thread, show_archived, true);
        let ids = family_scope_ids(thread, &family);
        interests::subscribe_view(
            view.id,
            &[Interest::threads(Topic::Threads, ids.iter()), Interest::all(Topic::Models)],
        );
        self.family_threads.insert(view.id, ids);

        let showing_siblings = family.descendants.is_empty() && !family.siblings.is_empty();
        let filter = super::effective_filter(stored, &family.counts, showing_siblings);
        if filter != stored {
            self.phone_section(view.id, thread).filter = filter;
        }
        let (_, rows) = visible_entries(&family, filter);
        self.arm_age_timer(!rows.is_empty());

        let known_models = host::models();
        let providers = models::Providers::load();
        let metas: Vec<RowMeta> = rows
            .iter()
            .take(MAX_ROWS)
            .map(|e| {
                let (model, branch) = entry_details(e, &known_models, &providers);
                RowMeta { model, branch }
            })
            .collect();
        render(view.id, &family, &rows, &metas, filter, show_archived, host::now())
    }

    /// A tap in a phone view of `thread`. The host only passes on actions
    /// the view's tree offered, so ids come from what was drawn.
    pub fn handle_phone_action(&mut self, view_id: u64, thread: &str, action: &str) {
        let (name, arg) = action.split_once(':').unwrap_or((action, ""));
        match name {
            "sub-open" => open_entry(arg, false, Placement::Auto),
            "sub-unarchive" => {
                self.archived_parents.remove(arg);
                open_entry(arg, true, Placement::Auto);
            }
            "sub-stop" => host::interrupt(arg),
            "sub-filter" => {
                if let Ok(ix) = arg.parse::<usize>() {
                    self.phone_section(view_id, thread).filter = Filter::from_index(ix);
                }
            }
            "sub-archived" => {
                let sec = self.phone_section(view_id, thread);
                sec.show_archived = !sec.show_archived;
            }
            _ => {}
        }
    }

    /// The phones closed or replaced some views: drop the state of those our
    /// Subthreads tabs no longer show, and their families from what the
    /// plugin watches. Whether anything went, so the caller says so again.
    pub fn on_phone_views_changed(&mut self) -> bool {
        if self.phone.is_empty() {
            return false;
        }
        let live: HashSet<u64> = host::phone_views().iter().map(|v| v.id).collect();
        let gone: Vec<u64> = self.phone.keys().copied().filter(|id| !live.contains(id)).collect();
        for id in &gone {
            self.phone.remove(id);
            self.family_threads.remove(id);
        }
        !gone.is_empty()
    }
}

/// The whole section: parent card, filter bar, then the rows or why there
/// are none.
fn render(
    view_id: u64,
    family: &Family,
    rows: &[&Entry],
    metas: &[RowMeta],
    filter: Filter,
    show_archived: bool,
    now: u64,
) -> El {
    let c = &family.counts;
    let showing_siblings = family.descendants.is_empty() && !family.siblings.is_empty();
    let body = if rows.is_empty() {
        empty(c.archived, show_archived, family.parent.is_some())
    } else {
        let mut list = div()
            .id(format!("phone-subthreads-rows:{view_id}"))
            .flex_1()
            .min_h_0()
            .flex_col()
            .scroll_y()
            .pb(20.);
        if showing_siblings {
            list = list.child(
                text("Siblings")
                    .text_size(12.)
                    .medium()
                    .text_color("text-faint")
                    .px(14.)
                    .pt(14.)
                    .pb(6.),
            );
        }
        for (entry, meta) in rows.iter().zip(metas) {
            list = list.child(row(entry, meta, now));
        }
        if rows.len() > metas.len() {
            list = list.child(
                text(format!("Showing {} of {} subthreads", metas.len(), rows.len()))
                    .text_size(12.)
                    .text_color("text-faint")
                    .px(14.)
                    .py(12.),
            );
        }
        list
    };
    div()
        .size_full()
        .flex_col()
        .when_some(family.parent.as_ref(), |d, p| d.child(parent_card(p)))
        .when(!showing_siblings && (c.live > 0 || c.archived > 0), |d| {
            d.child(filter_bar(family, filter, show_archived))
        })
        .child(body)
}

fn parent_card(parent: &ParentInfo) -> El {
    let (tap, label, verb) = if parent.archived {
        (action("sub-unarchive", &parent.id), "Parent thread · archived", "Restore")
    } else {
        (action("sub-open", &parent.id), "Parent thread", "Open")
    };
    div().flex_none().px(12.).pt(12.).pb(4.).child(
        div()
            .min_h(56.)
            .flex_row()
            .items_center()
            .gap(10.)
            .px(12.)
            .py(8.)
            .rounded(ui::CONTROL_RADIUS)
            .bg("surface")
            .border(1.)
            .border_color("border")
            .on_click(tap)
            .child(icon("arrow-up").size(16.).text_color("text-muted").flex_none())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(2.)
                    .child(text(label).text_size(12.).text_color("text-faint"))
                    .child(
                        text(parent.title.clone())
                            .text_size(15.)
                            .medium()
                            .text_color("text")
                            .truncate(),
                    ),
            )
            .child(text(verb).text_size(13.).medium().text_color("accent").flex_none()),
    )
}

fn filter_bar(family: &Family, filter: Filter, show_archived: bool) -> El {
    let c = &family.counts;
    let total = if show_archived { c.live + c.archived } else { c.live };
    let active = c.active();
    div()
        .flex_none()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(6.)
        .px(12.)
        .border_b(1.)
        .border_color("border")
        .child(chip(format!("All {total}"), filter == Filter::All, "sub-filter:0".into()))
        .when(active > 0, |d| {
            d.child(chip(
                format!("Active {active}"),
                filter == Filter::Active,
                "sub-filter:1".into(),
            ))
        })
        .when(c.needs_input > 0, |d| {
            d.child(chip(
                format!("Needs input {}", c.needs_input),
                filter == Filter::NeedsInput,
                "sub-filter:2".into(),
            ))
        })
        .child(div().flex_1())
        .when(c.archived > 0 || show_archived, |d| {
            let label = if c.archived > 0 {
                format!("Archived {}", c.archived)
            } else {
                "Archived".to_owned()
            };
            d.child(chip(label, show_archived, "sub-archived".into()))
        })
}

/// A filter or toggle chip: a pill inside a 44 px tall tap target.
fn chip(label: String, on: bool, tap: String) -> El {
    div().min_h(TOUCH_PX).flex_row().items_center().on_click(tap).child(
        div()
            .px(12.)
            .py(6.)
            .rounded(ui::CONTROL_RADIUS)
            .bg(if on { "accent-soft" } else { "surface" })
            .border(1.)
            .border_color(if on { "accent" } else { "border" })
            .child(text(label).text_size(12.5).medium().text_color(if on {
                "accent"
            } else {
                "text-muted"
            })),
    )
}

fn row(entry: &Entry, meta: &RowMeta, now: u64) -> El {
    let archived = entry.status == Status::Archived;
    let indent = entry.depth.min(super::MAX_INDENT_DEPTH) as f32 * INDENT_PX;
    let bg = if entry.current {
        faded("accent", 0.10)
    } else if entry.status.is_needs_input() {
        faded("warning", 0.06)
    } else {
        rgba(0)
    };
    let trailing = if entry.current {
        text("Current").text_size(12.5).medium().text_color("accent").flex_none()
    } else if entry.status == Status::Working {
        div()
            .flex_none()
            .size(TOUCH_PX)
            .min_h(TOUCH_PX)
            .flex_row()
            .items_center()
            .justify_center()
            .on_click(action("sub-stop", &entry.id))
            // A round button, as the Agents tab's Stop is styled, so it doesn't
            // read as a status dot.
            .child(
                div()
                    .size(32.)
                    .rounded_full()
                    .border(1.)
                    .border_color("danger")
                    .bg("danger-soft")
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .child(icon("stop").size(12.).text_color("danger")),
            )
    } else if archived {
        text("Restore").text_size(13.).medium().text_color("accent").flex_none()
    } else {
        icon("chevron-right").size(15.).text_color("text-faint").flex_none()
    };
    let tap =
        if archived { action("sub-unarchive", &entry.id) } else { action("sub-open", &entry.id) };
    div()
        .min_h(56.)
        .flex_row()
        .items_center()
        .gap(10.)
        .pl(14. + indent)
        .pr(if entry.status == Status::Working && !entry.current { 4. } else { 14. })
        .py(8.)
        .border_b(1.)
        .border_color("border")
        .bg(bg)
        .when(archived, |d| d.opacity(0.75))
        .when(!entry.current, |d| d.on_click(tap))
        .child(div().flex_none().w(16.).flex_row().justify_center().child(mark(entry.status)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(3.)
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .child(
                            text(entry.title.clone())
                                .text_size(15.)
                                .when(entry.status.is_active() || entry.current, |t| t.medium())
                                .text_color(if archived { "text-muted" } else { "text" })
                                .truncate(),
                        )
                        .when(entry.background, |d| {
                            d.child(icon("bell-off").size(12.).text_color("text-faint").flex_none())
                        }),
                )
                .child(meta_line(entry, meta, now)),
        )
        .child(trailing)
}

/// A row's status at a glance, as the Mac's marks draw it but without their
/// tooltip: the phone shows tooltips on a long press, and the row already
/// says the status in words.
fn mark(status: Status) -> El {
    match status {
        Status::NeedsInput { need: InputNeed::Question } => {
            icon("help").size(14.).text_color("warning")
        }
        Status::NeedsInput { need: InputNeed::Permission } => {
            icon("shield").size(14.).text_color("warning")
        }
        Status::NeedsInput { need: InputNeed::Decision } => {
            icon("alert").size(14.).text_color("warning")
        }
        Status::Asked => icon("message").size(14.).text_color("series-6"),
        Status::Working => icon("circle-dashed").size(14.).text_color("info"),
        Status::UnseenDone => icon("circle-check").size(14.).text_color("success"),
        Status::Idle => div().size(6.).rounded_full().bg("text-faint").opacity(0.6),
        Status::Archived => icon("archive").size(13.).text_color("text-faint"),
    }
}

/// "Needs answer · 3m · Opus 5.5 · ⎇ branch", the status coloured.
fn meta_line(entry: &Entry, meta: &RowMeta, now: u64) -> El {
    let status = match entry.status {
        Status::NeedsInput { .. } => Some("warning"),
        Status::Asked => Some("series-6"),
        Status::Working => Some("accent"),
        Status::UnseenDone => Some("success"),
        Status::Idle | Status::Archived => None,
    }
    .map(|color| text(entry.status.label()).text_color(color).medium().flex_none());
    let age = if entry.status == Status::Archived {
        "Archived".to_owned()
    } else {
        util::short_age(now.saturating_sub(entry.updated_at))
    };
    let rest: Vec<String> = std::iter::once(age).chain(meta.model.clone()).collect();
    div()
        .flex_row()
        .items_center()
        .gap(6.)
        .text_size(12.5)
        .text_color("text-faint")
        .overflow_hidden()
        .when_some(status, |d, s| d.child(s).child(text("·").flex_none()))
        .child(text(rest.join(" · ")).truncate())
        .when_some(meta.branch.clone(), |d, (branch, status)| {
            let mark = hal_sdk::worktree::branch_mark(status);
            d.child(
                div()
                    .min_w_0()
                    .flex_row()
                    .items_center()
                    .gap(3.)
                    .child(icon(mark.icon).size(11.).flex_none().text_color(mark.color))
                    .child(text(branch).mono().truncate()),
            )
        })
}

fn empty(archived: usize, show_archived: bool, has_parent: bool) -> El {
    let (title, body) = if archived > 0 && !show_archived {
        (
            "No active subthreads".to_owned(),
            format!(
                "{archived} archived subthread{} hidden.",
                if archived == 1 { "" } else { "s" }
            ),
        )
    } else if has_parent {
        ("No subthreads".to_owned(), "This thread hasn't started any of its own.".to_owned())
    } else {
        (
            "No subthreads yet".to_owned(),
            "Subthreads started from this conversation appear here.".to_owned(),
        )
    };
    div()
        .flex_1()
        .flex_col()
        .gap(6.)
        .p(20.)
        .child(text(title).text_size(14.).medium().text_color("text-muted"))
        .child(text(body).text_size(13.).text_color("text-faint"))
        .when(archived > 0 && !show_archived, |d| {
            d.child(div().pt(6.).flex_row().child(chip(
                format!("Show archived ({archived})"),
                false,
                "sub-archived".into(),
            )))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subthreads::Counts;

    fn entry(id: &str, status: Status, depth: usize) -> Entry {
        Entry {
            id: id.into(),
            title: format!("Thread {id}"),
            status,
            background: false,
            updated_at: 100,
            depth,
            current: false,
            remote_branch: None,
            remote_worktree_status: None,
        }
    }

    fn family(descendants: Vec<Entry>, siblings: Vec<Entry>, parent: Option<ParentInfo>) -> Family {
        let mut counts = Counts::default();
        for e in &descendants {
            match e.status {
                Status::Archived => counts.archived += 1,
                Status::NeedsInput { .. } => {
                    counts.live += 1;
                    counts.needs_input += 1;
                }
                Status::Working => {
                    counts.live += 1;
                    counts.working += 1;
                }
                Status::Asked => {
                    counts.live += 1;
                    counts.asked += 1;
                }
                Status::UnseenDone => {
                    counts.live += 1;
                    counts.unseen += 1;
                }
                Status::Idle => counts.live += 1,
            }
        }
        Family { parent, descendants, siblings, counts }
    }

    fn draw(family: &Family, filter: Filter, show_archived: bool) -> El {
        let (_, rows) = visible_entries(family, filter);
        let metas: Vec<RowMeta> = rows.iter().map(|_| RowMeta::default()).collect();
        render(7, family, &rows, &metas, filter, show_archived, 160)
    }

    fn actions(el: &El) -> Vec<String> {
        el.clone().into_nodes().into_iter().flat_map(|n| n.on).map(|h| h.action).collect()
    }

    fn texts(el: &El) -> String {
        el.clone()
            .into_nodes()
            .into_iter()
            .filter_map(|n| match n.kind {
                NodeKind::Text(t) => Some(t.content),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// No hover, tooltips or inputs, and every tap target 44 px tall.
    fn assert_touch_tree(el: &El) {
        for node in el.clone().into_nodes() {
            assert!(node.tooltip.is_none(), "phone tree has a tooltip");
            assert!(node.hover.is_empty(), "phone tree has a hover style");
            assert!(!matches!(node.kind, NodeKind::Overlay(_) | NodeKind::TextInput(_)));
            for handler in &node.on {
                let min_h = node.style.iter().find_map(|s| match s {
                    Style::MinH(Length::Px(px)) | Style::H(Length::Px(px)) => Some(*px),
                    _ => None,
                });
                assert!(
                    min_h.is_some_and(|h| h >= TOUCH_PX),
                    "`{}` is only {min_h:?} tall",
                    handler.action
                );
            }
        }
    }

    #[test]
    fn parent_with_children_offers_open_stop_filters_and_archived_toggle() {
        let f = family(
            vec![
                entry("a", Status::NeedsInput { need: InputNeed::Question }, 0),
                entry("b", Status::Working, 1),
                entry("c", Status::Idle, 0),
                entry("d", Status::Archived, 0),
            ],
            vec![],
            None,
        );
        let el = draw(&f, Filter::All, true);
        assert_touch_tree(&el);
        let acts = actions(&el);
        for want in [
            "sub-open:a",
            "sub-open:b",
            "sub-stop:b",
            "sub-open:c",
            "sub-unarchive:d",
            "sub-filter:0",
            "sub-filter:1",
            "sub-filter:2",
            "sub-archived",
        ] {
            assert!(acts.iter().any(|a| a == want), "missing {want} in {acts:?}");
        }
        // Only the working row can be stopped.
        assert_eq!(acts.iter().filter(|a| a.starts_with("sub-stop:")).count(), 1);
        let t = texts(&el);
        assert!(t.contains("All 4") && t.contains("Active 2") && t.contains("Needs input 1"));
        assert!(t.contains("Needs answer"));
    }

    #[test]
    fn needs_input_filter_shows_only_waiting_rows() {
        let f = family(
            vec![
                entry("a", Status::NeedsInput { need: InputNeed::Permission }, 0),
                entry("b", Status::Idle, 0),
            ],
            vec![],
            None,
        );
        let acts = actions(&draw(&f, Filter::NeedsInput, false));
        assert!(acts.iter().any(|a| a == "sub-open:a"));
        assert!(!acts.iter().any(|a| a == "sub-open:b"));
    }

    #[test]
    fn leaf_child_shows_parent_and_siblings_without_filters() {
        let parent = ParentInfo { id: "p".into(), title: "The parent".into(), archived: false };
        let mut me = entry("me", Status::Idle, 0);
        me.current = true;
        let f = family(vec![], vec![me, entry("sib", Status::Working, 0)], Some(parent));
        let el = draw(&f, Filter::All, false);
        assert_touch_tree(&el);
        let acts = actions(&el);
        assert!(acts.iter().any(|a| a == "sub-open:p"));
        assert!(acts.iter().any(|a| a == "sub-open:sib"));
        // The current thread's own row isn't a link to itself.
        assert!(!acts.iter().any(|a| a == "sub-open:me"));
        assert!(!acts.iter().any(|a| a.starts_with("sub-filter:")));
        let t = texts(&el);
        assert!(t.contains("Siblings") && t.contains("The parent") && t.contains("Current"));
    }

    #[test]
    fn archived_parent_restores() {
        let parent = ParentInfo { id: "p".into(), title: "Old parent".into(), archived: true };
        let el = draw(&family(vec![], vec![], Some(parent)), Filter::All, false);
        assert_touch_tree(&el);
        assert!(actions(&el).iter().any(|a| a == "sub-unarchive:p"));
        assert!(texts(&el).contains("Restore"));
    }

    #[test]
    fn hidden_archived_only_family_offers_to_show_them() {
        // Hidden archived subthreads are counted, not listed (`load_family`).
        let mut f = family(vec![], vec![], None);
        f.counts.archived = 1;
        let el = draw(&f, Filter::All, false);
        assert_touch_tree(&el);
        assert!(texts(&el).contains("1 archived subthread hidden."));
        assert!(actions(&el).iter().filter(|a| *a == "sub-archived").count() >= 1);
    }

    #[test]
    fn rows_past_the_cap_are_counted_not_drawn() {
        let f =
            family((0..3).map(|i| entry(&i.to_string(), Status::Idle, 0)).collect(), vec![], None);
        let (_, rows) = visible_entries(&f, Filter::All);
        let el = render(1, &f, &rows, &[], Filter::All, false, 0);
        assert!(texts(&el).contains("Showing 0 of 3 subthreads"));
        let metas = [RowMeta::default(), RowMeta::default()];
        let el = render(1, &f, &rows, &metas, Filter::All, false, 0);
        assert!(texts(&el).contains("Showing 2 of 3 subthreads"));
    }

    #[test]
    fn phone_state_is_per_view_resets_per_thread_and_leaves_the_drawer_alone() {
        let mut state = State::default();
        state.handle_phone_action(1, "t", "sub-filter:2");
        state.handle_phone_action(1, "t", "sub-archived");
        state.handle_phone_action(2, "t", "sub-filter:1");
        let sec = &state.phone[&1];
        assert_eq!((sec.filter, sec.show_archived), (Filter::NeedsInput, true));
        assert_eq!(state.phone[&2].filter, Filter::Active);
        assert!(!state.phone[&2].show_archived);
        // The Mac drawer's state for the same thread is untouched.
        assert!(state.sections.is_empty());
        // Showing another thread starts that view over.
        state.handle_phone_action(1, "u", "sub-archived");
        let sec = &state.phone[&1];
        assert_eq!((sec.thread.as_str(), sec.filter, sec.show_archived), ("u", Filter::All, true));
    }

    #[test]
    fn manifest_offers_only_the_section_beside_a_conversation() {
        use hal_sdk::Plugin as _;
        let manifest = crate::Conversation::default().manifest();
        let panel = |name: &str| manifest.panels.iter().find(|p| p.name == name).expect(name);
        let section = panel(crate::subthreads::SECTION);
        assert!(section.form_factors.contains(&FormFactor::Phone));
        assert_eq!(section.phone_scope, PanelScope::Thread);
        assert_eq!(section.icon.as_deref(), Some("fork"));
        assert!(section.desktop);
        assert!(panel(crate::subthreads::SUMMARY).form_factors.is_empty());
        assert!(panel("header").form_factors.is_empty());
    }

    #[test]
    fn phone_thread_ignores_the_macs_active_thread() {
        let mut view = ViewInfo {
            id: 1,
            surface: crate::subthreads::SECTION.into(),
            props: String::new(),
            reference: String::new(),
            width: 360.,
            height: 640.,
            form_factor: FormFactor::Phone,
            project: Some("/repo".into()),
            thread: Some("t-1".into()),
        };
        assert_eq!(phone_thread(&view).as_deref(), Some("t-1"));
        view.thread = None;
        view.props = r#"{"thread":"t-2"}"#.into();
        assert_eq!(phone_thread(&view).as_deref(), Some("t-2"));
        view.props = String::new();
        assert_eq!(phone_thread(&view), None);
    }
}
