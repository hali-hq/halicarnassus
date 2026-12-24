//! The list's "Now" tab: the scope's threads that need the user, finished
//! a turn the user hasn't seen, or work, then the others active today. Older
//! threads are only counted; "All threads" lists them. A list narrowed to one
//! project ends with one row for the other projects that need the user.

use std::collections::HashMap;

use hal_sdk::*;

use super::Entry;

/// A thread the tab may list.
pub(super) struct Candidate<'a> {
    pub thread: &'a ThreadSummary,
    /// Its project's name.
    pub project: &'a str,
    /// It ended its turn on a question the user hasn't dismissed
    /// ([`super::asks`]).
    pub asked: bool,
    /// Its background work still running.
    pub tasks: Tasks,
}

/// A thread's background work (subagents, workflows, shell commands,
/// monitors) still running while its own turn doesn't: it isn't done.
#[derive(Clone, Default, Debug)]
pub(super) enum Tasks {
    #[default]
    None,
    /// This computer's thread: how many of each, as the tree counts them.
    Counted { agents: usize, commands: usize },
    /// A paired computer's: only the kind its status names (subagents, else
    /// commands), the counts in its label.
    Status(EntryStatus),
}

impl Tasks {
    /// `state`'s, for an idle thread: `count` (subagents, commands) where
    /// it can be counted, asked only then, else what its status says.
    pub fn of(
        state: Option<&host::ThreadState>,
        count: Option<&dyn Fn() -> (usize, usize)>,
    ) -> Self {
        if state.is_none_or(|s| s.running) {
            return Self::None;
        }
        match count.map(|count| count()) {
            Some((0, 0)) => Self::None,
            Some((agents, commands)) => Self::Counted { agents, commands },
            None => match state.and_then(|s| s.status.clone()) {
                Some(s) if matches!(s.kind, StatusKind::Waiting | StatusKind::Background) => {
                    Self::Status(s)
                }
                _ => Self::None,
            },
        }
    }

    fn runs(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// The tree's chips for them, shown on the row without hovering.
    fn chips(&self) -> Vec<El> {
        match self {
            Self::None => Vec::new(),
            Self::Counted { agents, commands } => [
                (*agents > 0).then(|| background_agent_chip(*agents)),
                (*commands > 0).then(|| background_command_chip(*commands)),
            ]
            .into_iter()
            .flatten()
            .collect(),
            Self::Status(status) => vec![status_mark(status)],
        }
    }
}

/// Where a thread goes on the tab, most pressing first.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Bucket {
    NeedsYou,
    Asked,
    Finished,
    Working,
    Today,
    Older,
}

impl Bucket {
    /// The ones listed, in order, with their heading and its color.
    const LISTED: [(Bucket, &'static str, &'static str); 5] = [
        (Bucket::NeedsYou, "Needs you", "warning"),
        (Bucket::Asked, "Asked you", super::asks::COLOR),
        (Bucket::Finished, "Finished, not seen", "success"),
        (Bucket::Working, "Working", "info"),
        (Bucket::Today, "Earlier today", "text-faint"),
    ];
}

/// Where `thread` goes, doing `state` (none: not known, as for a paired
/// computer's thread until that computer is fresh). `asked`: it ended its
/// turn on a question, which wins over its background work. `tasks`: that
/// work still runs, so it isn't done, seen or not. `today`: when the local
/// day began (Unix seconds). A
/// background subthread never lands in "Finished": its result goes to the
/// thread that started it.
pub(super) fn bucket(
    thread: &ThreadSummary,
    state: Option<&host::ThreadState>,
    asked: bool,
    tasks: bool,
    today: u64,
) -> Bucket {
    let subthread = matches!(thread.parent, Some(ThreadParent::Thread(_)));
    if state.is_some_and(|s| s.need().is_some()) {
        Bucket::NeedsYou
    } else if asked && state.is_some_and(|s| !s.running) {
        Bucket::Asked
    } else if tasks || state.is_some_and(|s| s.running) {
        Bucket::Working
    } else if state.is_some_and(|s| s.idle_unseen) && !(subthread && thread.background) {
        Bucket::Finished
    } else if thread.updated_at >= today {
        Bucket::Today
    } else {
        Bucket::Older
    }
}

/// When the local day that `now` is in began, `offset` seconds east of UTC.
pub(super) fn start_of_today(now: u64, offset: i32) -> u64 {
    let local = now.cast_signed() + i64::from(offset);
    (local - local.rem_euclid(86_400) - i64::from(offset)).max(0).cast_unsigned()
}

/// The thread a background subthread's work shows under: its nearest
/// ancestor among `by_id` that isn't a background subthread, or the top one
/// it reaches when a parent is archived or not known. None for a thread that
/// isn't a background subthread, or whose own parent isn't in `by_id`: that
/// one keeps its own row.
fn rolls_up_to<'a>(
    thread: &ThreadSummary,
    by_id: &HashMap<&str, &'a ThreadSummary>,
) -> Option<&'a str> {
    let background_parent = |t: &ThreadSummary| match &t.parent {
        Some(ThreadParent::Thread(p)) if t.background => Some(p.clone()),
        _ => None,
    };
    let mut parent = background_parent(thread)?;
    let mut reached: Option<&'a ThreadSummary> = None;
    // Bounded, in case the parents ever loop.
    for _ in 0..by_id.len() {
        let Some(up) = by_id.get(parent.as_str()).copied() else {
            return reached.map(|t| t.id.as_str());
        };
        reached = Some(up);
        match background_parent(up) {
            Some(next) => parent = next,
            None => return Some(up.id.as_str()),
        }
    }
    None
}

/// The tab's rows: the listed buckets' threads, each most recent first, how
/// many are older, and the live (working or waiting) background workers each
/// row stands for, most recent first.
pub(super) struct Grouped<'a, 'b> {
    pub groups: [Vec<&'b Candidate<'a>>; 5],
    pub older: usize,
    pub workers: HashMap<&'a str, Vec<&'a ThreadSummary>>,
}

/// Sorts `candidates` into the tab's buckets. A background subthread gets
/// no row of its own unless it needs the user: while it runs, it puts its
/// coordinator (see [`rolls_up_to`]) in "Working" with a count.
/// `show_workers`: false hides every background subthread that doesn't wait
/// on the user, one whose coordinator isn't listed too (the views then
/// leave out the rows nested under a coordinator as well).
pub(super) fn group<'a, 'b>(
    candidates: &'b [Candidate<'a>],
    activity: &HashMap<String, host::ThreadState>,
    today: u64,
    show_workers: bool,
) -> Grouped<'a, 'b> {
    let by_id: HashMap<&str, &'a ThreadSummary> =
        candidates.iter().map(|c| (c.thread.id.as_str(), c.thread)).collect();
    let mut workers: HashMap<&'a str, Vec<&'a ThreadSummary>> = HashMap::new();
    let mut rolled = std::collections::HashSet::new();
    for c in candidates {
        let Some(to) = rolls_up_to(c.thread, &by_id) else { continue };
        let state = activity.get(&c.thread.id);
        // One that waits keeps its own row in "Needs you" too.
        let waits = state.is_some_and(|s| s.need().is_some());
        if !waits {
            rolled.insert(c.thread.id.as_str());
        }
        if waits || state.is_some_and(|s| s.running) {
            workers.entry(to).or_default().push(c.thread);
        }
    }
    for w in workers.values_mut() {
        w.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
    }
    let runs = |t: &&ThreadSummary| works(activity.get(&t.id));
    let mut groups: [Vec<&Candidate>; 5] = Default::default();
    let mut older = 0;
    let hidden = |c: &Candidate<'_>| {
        !show_workers
            && c.thread.background
            && matches!(c.thread.parent, Some(ThreadParent::Thread(_)))
            && activity.get(&c.thread.id).is_none_or(|s| s.need().is_none())
    };
    for c in candidates {
        if rolled.contains(c.thread.id.as_str()) || hidden(c) {
            continue;
        }
        let mut place =
            bucket(c.thread, activity.get(&c.thread.id), c.asked, c.tasks.runs(), today);
        if workers.get(c.thread.id.as_str()).is_some_and(|w| w.iter().any(runs))
            && matches!(place, Bucket::Finished | Bucket::Today | Bucket::Older)
        {
            place = Bucket::Working;
        }
        match place {
            Bucket::Older => older += 1,
            Bucket::NeedsYou => groups[0].push(c),
            Bucket::Asked => groups[1].push(c),
            Bucket::Finished => groups[2].push(c),
            Bucket::Working => groups[3].push(c),
            Bucket::Today => groups[4].push(c),
        }
    }
    for g in &mut groups {
        g.sort_by_key(|c| std::cmp::Reverse(c.thread.updated_at));
    }
    Grouped { groups, older, workers }
}

/// The workers nested under a row in `bucket`: its `live` ones while it's
/// in "Working" and the workers show, else none.
pub(super) fn nested<'s, 'a>(
    bucket: Bucket,
    live: &'s [&'a ThreadSummary],
    show_workers: bool,
) -> &'s [&'a ThreadSummary] {
    if bucket == Bucket::Working && show_workers { live } else { &[] }
}

/// A row's second line: its place (its project with all projects, the
/// coordinator it's under) and what it waits for, kept apart so the wait
/// still shows when the place is cut short.
pub(super) fn subtitle(
    project: Option<&str>,
    under: Option<&str>,
    need: Option<InputNeed>,
) -> (Option<String>, Option<&'static str>) {
    let place = match (project, under) {
        (Some(p), Some(u)) => Some(format!("{p} › {u}")),
        (None, Some(u)) => Some(format!("under {u}")),
        (Some(p), None) => Some(p.to_owned()),
        (None, None) => None,
    };
    let need = need.map(|n| match n {
        InputNeed::Permission => "permission",
        InputNeed::Question => "question",
        InputNeed::Decision => "a message to check",
    });
    (place, need)
}

/// Another project with threads that need the user or finished unseen.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Elsewhere {
    pub name: String,
    pub needs: usize,
    pub finished: usize,
    /// Its most pressing thread, which a click opens (in its workspace).
    pub first: String,
}

/// The `projects` (other than the scope's: name and thread ids) whose
/// threads (`by_id`) need the user or finished unseen, in the list's order.
pub(super) fn elsewhere<'a>(
    projects: impl Iterator<Item = (&'a str, &'a [String])>,
    by_id: &HashMap<&str, &ThreadSummary>,
    activity: &HashMap<String, host::ThreadState>,
) -> Vec<Elsewhere> {
    let mut out: Vec<Elsewhere> = projects
        .filter_map(|(name, ids)| {
            let (mut needs, mut finished) = (Vec::new(), Vec::new());
            for t in ids.iter().filter_map(|id| by_id.get(id.as_str())) {
                match bucket(t, activity.get(&t.id), false, false, 0) {
                    Bucket::NeedsYou => needs.push(t.id.as_str()),
                    Bucket::Finished => finished.push(t.id.as_str()),
                    _ => {}
                }
            }
            let first = needs.first().or_else(|| finished.first())?.to_string();
            Some(Elsewhere {
                name: name.to_owned(),
                needs: needs.len(),
                finished: finished.len(),
                first,
            })
        })
        .collect();
    // The ones that need you first, so the first one's thread is the one
    // that needs you most.
    out.sort_by_key(|o| o.needs == 0);
    out
}

/// What the other-projects row says.
pub(super) fn elsewhere_text(others: &[Elsewhere]) -> String {
    others
        .iter()
        .map(|o| {
            let mut parts = Vec::new();
            if o.needs > 0 {
                parts.push(format!(
                    "{} {}",
                    o.needs,
                    if o.needs == 1 { "needs you" } else { "need you" }
                ));
            }
            if o.finished > 0 {
                parts.push(format!("{} finished", o.finished));
            }
            format!("{}: {}", o.name, parts.join(", "))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// What the list adds to a row, as it does to the thread's tree row.
#[derive(Default)]
pub(super) struct Decor {
    pub hovered: bool,
    /// Its title editor takes the title's place.
    pub renaming: bool,
    /// Shown on hover only: its branch, the plugin that started it, its
    /// background chips.
    pub info: Vec<El>,
    /// Shown on hover in place of its age: fork, rename, archive.
    pub buttons: Option<El>,
    /// Its right-click menu, or the move-to-project chooser.
    pub overlay: Option<El>,
}

/// What the tab draws from.
pub(super) struct Now<'a> {
    pub candidates: Vec<Candidate<'a>>,
    /// Titles by id, for "under …" (any thread, listed or not).
    pub titles: HashMap<&'a str, &'a str>,
    pub activity: &'a HashMap<String, host::ThreadState>,
    /// Name each row's project (with all projects).
    pub all_projects: bool,
    pub others: Vec<Elsewhere>,
    pub highlighted: Option<&'a str>,
    pub cursor: Option<&'a Entry>,
    pub now: u64,
    /// List the background workers under their coordinators ([`group`]).
    pub show_workers: bool,
    /// Each row's [`Decor`], by the key its hover and menu go by (its id,
    /// or [`nested_key`] for a waiting worker's copy under its coordinator).
    pub decorate: &'a dyn Fn(&ThreadSummary, &str) -> Decor,
}

/// The tab's rows, in `list`, the keyboard's entries, and the row for the
/// other projects, which stays below the list.
pub(super) fn now_list(mut list: El, now: &Now<'_>) -> (El, Vec<(Entry, usize)>, Option<El>) {
    let today = start_of_today(now.now, host::utc_offset());
    let Grouped { groups, older, workers } =
        group(&now.candidates, now.activity, today, now.show_workers);
    let mut entries = Vec::new();
    let empty = groups.iter().all(Vec::is_empty);
    for ((bucket, heading, color), rows) in Bucket::LISTED.iter().zip(&groups) {
        if rows.is_empty() {
            continue;
        }
        let mut section = div().flex_col().gap(1.).child(group_heading(heading, color, rows.len()));
        for c in rows {
            let entry = Entry::thread_entry(c.thread.id.clone());
            let live = workers.get(c.thread.id.as_str()).map_or(&[][..], Vec::as_slice);
            let running: Vec<&ThreadSummary> =
                live.iter().copied().filter(|t| works(now.activity.get(&t.id))).collect();
            section = section.child(now_row(c, *bucket, &running, now, now.cursor == Some(&entry)));
            entries.push((entry, 0));
            let live = nested(*bucket, live, now.show_workers);
            if live.is_empty() {
                continue;
            }
            // Its workers, one level under it, on a thin line.
            let mut nested = div().ml(15.).pl(8.).border_l(1.).border_color("border").flex_col();
            for w in live {
                let entry = Entry::thread_entry(w.id.clone());
                // A waiting one's own row (in "Needs you") takes the keys and menus.
                let waits = !running.iter().any(|r| r.id == w.id);
                nested =
                    nested.child(worker_row(w, now, !waits && now.cursor == Some(&entry), waits));
                if !waits {
                    entries.push((entry, 0));
                }
            }
            section = section.child(nested);
        }
        list = list.child(section);
    }
    if now.candidates.is_empty() {
        list = list.child(faint_note(if now.all_projects {
            "No threads yet"
        } else {
            "No threads in this project"
        }));
    } else if empty {
        list = list.child(faint_note("Nothing needs you, and nothing is working."));
    }
    if older > 0 || empty {
        let label = match older {
            0 => "Show all threads".to_owned(),
            1 => "1 older thread in All threads".to_owned(),
            n => format!("{n} older threads in All threads"),
        };
        list = list.child(
            div()
                .px(8.)
                .py(4.)
                .rounded(6.)
                .text_xs()
                .text_color("text-faint")
                .hover(|s| s.bg("surface-hover").text_color("text-muted"))
                .on_click("tab-all")
                .child(label),
        );
    }
    let others = now.others.first().map(|first| {
        let summary = elsewhere_text(&now.others);
        div()
            .flex_none()
            .mx(8.)
            .mb(6.)
            .flex_row()
            .items_center()
            .gap(8.)
            .px(8.)
            .py(4.)
            .rounded(6.)
            .border_1()
            .border_color("border")
            .text_xs()
            .text_color("text-muted")
            // Text color left alone: it would override the marks' colors.
            .hover(|s| s.bg("surface-hover"))
            .tooltip(format!(
                "Other projects: {summary}. A click opens the thread that needs you most."
            ))
            .on_click(super::action("select", &first.first))
            .child(if first.needs > 0 {
                thread_need_mark(InputNeed::Permission)
            } else {
                thread_done_mark()
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .child(div().text_color("text-faint").child("Other projects"))
                    .child(div().truncate().child(summary)),
            )
            .child(icon("chevron-right").size(12.).flex_none().text_color("text-faint"))
    });
    (list, entries, others)
}

/// `workers`: the running background workers it stands for.
fn now_row(
    c: &Candidate<'_>,
    bucket: Bucket,
    workers: &[&ThreadSummary],
    now: &Now<'_>,
    cursor: bool,
) -> El {
    let thread = c.thread;
    let state = now.activity.get(&thread.id);
    let need = state.and_then(host::ThreadState::need);
    let under = match &thread.parent {
        Some(ThreadParent::Thread(parent)) => now.titles.get(parent.as_str()).copied(),
        _ => None,
    };
    let (place, need_text) = subtitle(now.all_projects.then_some(c.project), under, need);
    let need_text = if bucket == Bucket::Asked { Some("asked a question") } else { need_text };
    let active = now.highlighted == Some(thread.id.as_str());
    let mark = match (bucket, need) {
        (Bucket::NeedsYou, Some(need)) => Some(thread_need_mark(need)),
        (Bucket::Asked, _) => Some(super::asks::asked_mark()),
        (Bucket::Finished, _) => Some(thread_done_mark()),
        (Bucket::Working, _) => working_mark(state),
        _ => None,
    };
    let title = thread.title.clone().unwrap_or_else(|| "New thread".into());
    let Decor { hovered, renaming, info, buttons, overlay } = (now.decorate)(thread, &thread.id);
    let buttons = buttons.filter(|_| hovered && !renaming);
    div()
        .id(Entry::thread_entry(thread.id.clone()).node_id())
        .relative()
        .flex_row()
        .items_start()
        .gap(8.)
        .pl(8.)
        .pr(6.)
        .py(4.)
        .rounded(6.)
        .text_sm()
        .text_color(if active { "text" } else { "text-muted" })
        .when(need.is_some() && !active && !cursor, |d| d.bg("warning-soft"))
        .when(need.is_some(), |d| d.child(needs_you_bar()))
        .when(active, |d| d.bg("surface-hover"))
        // Text color left alone: it would override the marks' colors.
        .hover(|s| s.bg("surface-hover"))
        .when(cursor, |d| d.bg("selection").text_color("text"))
        .on_click(super::action("select", &thread.id))
        .on_cmd_click(super::action("open-choosing", &thread.id))
        .on_right_click(super::action("row-menu", &thread.id))
        .on_hover(super::action("hover", &thread.id))
        // Renaming: the editor takes the row, and a drag selects text.
        .when(!renaming, |d| {
            d.draggable_reference(Ref::thread(thread.id.clone())).tooltip(title.clone())
        })
        .child(
            // At least one mark wide; a coordinator's two (its workers', its
            // unseen check) take what they need, and both lines move with it.
            div().flex_none().min_w(14.).h(20.).flex_row().items_center().children(mark),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .min_h(20.)
                        .child(if renaming {
                            rename_editor(&thread.id)
                        } else {
                            div().flex_1().min_w_0().truncate().child(title)
                        })
                        .when(hovered && !renaming, |d| d.children(info))
                        .when(!workers.is_empty() && !renaming, |d| d.child(worker_chip(workers)))
                        .when(!renaming, |d| d.children(c.tasks.chips()))
                        .child(match buttons {
                            Some(buttons) => buttons,
                            None => age(now.now, thread.updated_at),
                        }),
                )
                .when_some(second_line(place, need_text, bucket == Bucket::Asked), |d, line| {
                    d.child(line)
                }),
        )
        .children(overlay)
}

/// A row's second line: its place and what it waits for. The wait stays in
/// sight when the place is cut short, except "asked a question", which every
/// row in that group shares: there the place matters more, and both truncate.
pub(crate) fn second_line(place: Option<String>, need: Option<&str>, shared: bool) -> Option<El> {
    let line = div().flex_row().min_w_0().text_xs().text_color("text-faint");
    Some(match (place, need) {
        (None, None) => return None,
        (Some(p), Some(n)) if shared => {
            line.child(div().min_w_0().truncate().child(format!("{p} · {n}")))
        }
        (Some(p), Some(n)) => line
            .child(div().min_w_0().truncate().child(p))
            .child(div().flex_none().child(format!(" · {n}"))),
        (Some(p), None) => line.child(div().min_w_0().truncate().child(p)),
        (None, Some(n)) => line.child(div().min_w_0().truncate().child(n.to_owned())),
    })
}

/// A coordinator's live background worker, nested under its row. `waits`:
/// it has its own row in "Needs you", which keeps its editor and menus.
fn worker_row(thread: &ThreadSummary, now: &Now<'_>, cursor: bool, waits: bool) -> El {
    let need = now.activity.get(&thread.id).and_then(host::ThreadState::need);
    // A waiting one's copy hovers and opens its menu on its own key.
    let key = if waits { nested_key(&thread.id) } else { thread.id.clone() };
    let Decor { hovered, renaming, info, buttons, overlay } = (now.decorate)(thread, &key);
    let title = thread.title.clone().unwrap_or_else(|| "New thread".into());
    div()
        // A waiting one's own row has its usual id.
        .id(if waits { key.clone() } else { Entry::thread_entry(thread.id.clone()).node_id() })
        .relative()
        .flex_row()
        .items_center()
        .gap(8.)
        .pl(6.)
        .pr(6.)
        .py(2.)
        // As tall as with its hover buttons, so hovering moves nothing.
        .min_h(22.)
        .rounded(6.)
        .text_xs()
        .text_color("text-muted")
        .when(now.highlighted == Some(thread.id.as_str()), |d| d.bg("surface-hover"))
        // Text color left alone: it would override the marks' colors.
        .hover(|s| s.bg("surface-hover"))
        .when(cursor, |d| d.bg("selection").text_color("text"))
        .on_click(super::action("select", &thread.id))
        .on_cmd_click(super::action("open-choosing", &thread.id))
        .on_right_click(super::action("row-menu", &key))
        .on_hover(super::action("hover", &key))
        .when(!renaming, |d| {
            d.draggable_reference(Ref::thread(thread.id.clone())).tooltip(title.clone())
        })
        .child(need.map_or_else(thread_working_mark, thread_need_mark))
        .child(if renaming {
            rename_editor(&thread.id)
        } else {
            div().flex_1().min_w_0().truncate().child(title)
        })
        .when(hovered && !renaming, |d| d.children(info))
        .child(match buttons.filter(|_| hovered && !renaming) {
            Some(buttons) => buttons,
            None => age(now.now, thread.updated_at),
        })
        .children(overlay)
}

/// A "Working" row's mark: its own turn runs, or only its workers do (as the
/// tree draws that: their mark, beside the check if its own turn ended unseen).
fn working_mark(state: Option<&host::ThreadState>) -> Option<El> {
    match state {
        Some(s) if !s.running => super::idle_mark(s.idle_unseen, s.rollup()),
        _ => Some(thread_working_mark()),
    }
}

/// The key a waiting worker's copy under its coordinator hovers and opens
/// its menu by, apart from its own row in "Needs you".
pub(super) fn nested_key(id: &str) -> String {
    format!("{NESTED}{id}")
}

/// What starts a [`nested_key`].
pub(super) const NESTED: &str = "now-worker-";

/// A row's title editor, while it's renamed.
fn rename_editor(id: &str) -> El {
    div()
        .flex_1()
        .min_w_0()
        .on_click_outside(super::action("rename-done", id))
        .child(text_input(super::RENAME, "Thread title").max_lines(1).intercept(&["escape"]))
}

fn age(now: u64, at: u64) -> El {
    div()
        .flex_none()
        .text_xs()
        .text_color("text-faint")
        .child(util::short_age(now.saturating_sub(at)))
}

/// Its turn runs and doesn't wait on the user (one that waits runs too).
fn works(state: Option<&host::ThreadState>) -> bool {
    state.is_some_and(|s| s.running && s.need().is_none())
}

/// The tree's background-agent chip, its tooltip naming the workers.
fn worker_chip(workers: &[&ThreadSummary]) -> El {
    let names: Vec<&str> =
        workers.iter().map(|t| t.title.as_deref().unwrap_or("New thread")).collect();
    background_agent_chip(workers.len()).tooltip(format!("Working: {}", names.join(", ")))
}

/// The thin amber bar on the left of a row that needs the user.
pub(super) fn needs_you_bar() -> El {
    div().absolute().left(0.).top(4.).bottom(4.).w(2.).rounded_full().bg("warning")
}

fn group_heading(label: &str, color: &str, count: usize) -> El {
    div()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(8.)
        .pt(2.)
        .pb(2.)
        .text_xs()
        .medium()
        .text_color(color)
        .child(div().min_w_0().truncate().child(label.to_uppercase()))
        .child(
            div()
                .flex_none()
                .px(5.)
                .rounded_full()
                .bg("surface-hover")
                .text_color("text-faint")
                .child(count.to_string()),
        )
}

fn faint_note(text: &str) -> El {
    div().px(8.).py(6.).text_sm().text_color("text-faint").child(text.to_owned())
}

/// The switch above the list: "Now" or "All threads".
pub(super) fn tab_switch(all: bool) -> El {
    let tab = |label: &str, on: bool, act: &str| {
        div()
            .flex_1()
            .min_w_0()
            .flex_row()
            .justify_center()
            .px(4.)
            .py(3.)
            .rounded(6.)
            .text_xs()
            .when(on, |d| d.bg("surface-hover").text_color("text").medium())
            .when(!on, |d| d.text_color("text-muted").hover(|s| s.text_color("text")))
            .on_click(act.to_owned())
            .child(div().min_w_0().truncate().child(label.to_owned()))
    };
    div()
        .flex_none()
        .mx(8.)
        .mb(6.)
        .p(2.)
        .flex_row()
        .gap(2.)
        .rounded(8.)
        .border_1()
        .border_color("border")
        .child(tab("Now", !all, "tab-now"))
        .child(tab("All threads", all, "tab-all"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: &str, at: u64, parent: Option<&str>, background: bool) -> ThreadSummary {
        ThreadSummary {
            id: id.into(),
            title: Some(id.into()),
            cwd: String::new(),
            status: ThreadStatus::Idle,
            updated_at: at,
            needs_input: false,
            pending_question: false,
            plugin_source: None,
            parent: parent.map(|p| ThreadParent::Thread(p.into())),
            background,
        }
    }

    fn state(running: bool, waiting: bool, unseen: bool) -> host::ThreadState {
        host::ThreadState {
            status: None,
            running,
            waiting: waiting.then_some(host::ThreadWait::Permission),
            idle_unseen: unseen,
            subthreads_working: 0,
            subthreads_waiting: None,
        }
    }

    #[test]
    fn threads_group_by_what_they_need_and_older_ones_are_counted() {
        let today = 1_000;
        let threads = [
            thread("waits", 900, Some("coord"), true),
            thread("done", 990, None, false),
            thread("coord", 995, None, false),
            thread("build", 999, Some("coord"), true),
            thread("today", 1_200, None, false),
            thread("today-later", 1_300, None, false),
            thread("old", 10, None, false),
            thread("old-unknown", 20, None, false),
        ];
        let activity: HashMap<String, host::ThreadState> = [
            ("waits", state(false, true, false)),
            ("done", state(false, false, true)),
            ("coord", state(true, false, false)),
            ("build", state(true, false, false)),
            ("today", state(false, false, false)),
            ("old", state(false, false, false)),
        ]
        .into_iter()
        .map(|(id, s)| (id.to_owned(), s))
        .collect();
        let candidates: Vec<Candidate> = threads
            .iter()
            .map(|t| Candidate { thread: t, project: "orbit", asked: false, tasks: Tasks::None })
            .collect();
        let Grouped { groups, older, workers } = group(&candidates, &activity, today, true);
        let ids = |ix: usize| groups[ix].iter().map(|c| c.thread.id.as_str()).collect::<Vec<_>>();
        // A background subthread waiting still needs you.
        assert_eq!(ids(0), ["waits"]);
        assert_eq!(ids(2), ["done"]);
        // The background builder shows under its coordinator, and so does
        // the waiting one (its own row is in "Needs you").
        assert_eq!(ids(3), ["coord"]);
        assert_eq!(workers["coord"].len(), 2);
        assert_eq!(ids(4), ["today-later", "today"]);
        // Not known (a computer not fresh yet) and old: counted, not listed.
        assert_eq!(older, 2);
    }

    /// The ids in each listed bucket, and the worker counts, for `threads`
    /// doing `states` (id, running, waiting, unseen), all of them today.
    fn rolled(
        threads: &[ThreadSummary],
        states: &[(&str, bool, bool, bool)],
    ) -> (Vec<Vec<String>>, HashMap<String, usize>) {
        rolled_showing(threads, states, true)
    }

    /// [`rolled`], with the background workers shown or hidden.
    fn rolled_showing(
        threads: &[ThreadSummary],
        states: &[(&str, bool, bool, bool)],
        show_workers: bool,
    ) -> (Vec<Vec<String>>, HashMap<String, usize>) {
        let activity: HashMap<String, host::ThreadState> =
            states.iter().map(|&(id, r, w, u)| (id.to_owned(), state(r, w, u))).collect();
        let candidates: Vec<Candidate> = threads
            .iter()
            .map(|t| Candidate { thread: t, project: "orbit", asked: false, tasks: Tasks::None })
            .collect();
        let g = group(&candidates, &activity, 0, show_workers);
        let ids = g
            .groups
            .iter()
            .map(|rows| rows.iter().map(|c| c.thread.id.clone()).collect())
            .collect();
        (ids, g.workers.iter().map(|(k, v)| ((*k).to_owned(), v.len())).collect())
    }

    #[test]
    fn background_workers_roll_up_into_their_coordinator() {
        let threads = [
            thread("coord", 10, None, false),
            thread("w1", 11, Some("coord"), true),
            thread("w2", 12, Some("coord"), true),
            thread("nested", 13, Some("w2"), true),
            thread("mine", 14, Some("coord"), false),
            thread("quiet", 15, Some("coord"), true),
        ];
        // Two workers and one of theirs run; the coordinator itself is idle.
        let (ids, workers) = rolled(
            &threads,
            &[
                ("w1", true, false, false),
                ("nested", true, false, false),
                ("mine", true, false, false),
                ("quiet", false, false, false),
            ],
        );
        // The subthread the user started keeps its own row.
        assert_eq!(ids[3], ["mine", "coord"]);
        assert_eq!(workers["coord"], 2);
        // No background subthread in Earlier today.
        assert_eq!(ids[4], Vec::<String>::new());
        // One worker: a count of 1.
        let (ids, workers) = rolled(&threads, &[("w2", true, false, false)]);
        assert_eq!(ids[3], ["coord"]);
        assert_eq!(workers["coord"], 1);
        // Nothing runs: the coordinator is in Earlier today, alone.
        let (ids, workers) = rolled(&threads, &[]);
        assert_eq!(ids[4], ["mine", "coord"]);
        assert!(workers.is_empty());
    }

    #[test]
    fn hidden_workers_leave_only_the_waiting_ones_and_the_coordinators_count() {
        let threads = [
            thread("coord", 10, None, false),
            thread("asks", 11, Some("coord"), true),
            thread("runs", 12, Some("coord"), true),
            thread("done", 13, Some("coord"), true),
            // Its coordinator archived: it would keep a row of its own.
            thread("orphan", 14, Some("gone"), true),
            thread("fork", 15, Some("coord"), false),
        ];
        let states = [
            ("asks", true, true, false),
            ("runs", true, false, false),
            ("done", false, false, true),
            ("orphan", true, false, false),
            ("fork", false, false, true),
        ];
        let (shown, shown_workers) = rolled_showing(&threads, &states, true);
        assert_eq!(shown[3], ["orphan", "coord"]);
        let (ids, workers) = rolled_showing(&threads, &states, false);
        // The waiting worker still needs you.
        assert_eq!(ids[0], ["asks"]);
        // The fork the user made is no worker: still finished, unseen.
        assert_eq!(ids[2], ["fork"]);
        // The coordinator still works, with the same count; the orphan is gone.
        assert_eq!(ids[3], ["coord"]);
        assert_eq!(workers, shown_workers);
        assert!(ids.iter().flatten().all(|id| id != "runs" && id != "done" && id != "orphan"));
    }

    #[test]
    fn nested_worker_rows_show_only_under_working_and_while_shown() {
        let w = thread("w1", 5, Some("c"), true);
        let live = [&w];
        assert_eq!(nested(Bucket::Working, &live, true).len(), 1);
        assert!(nested(Bucket::Working, &live, false).is_empty(), "hidden");
        assert!(nested(Bucket::NeedsYou, &live, true).is_empty());
    }

    #[test]
    fn a_coordinator_finished_unseen_with_workers_running_is_working() {
        let threads = [thread("coord", 10, None, false), thread("w1", 11, Some("coord"), true)];
        let (ids, _) =
            rolled(&threads, &[("coord", false, false, true), ("w1", true, false, false)]);
        assert!(ids[2].is_empty());
        assert_eq!(ids[3], ["coord"]);
        // Its workers done: back to Finished.
        let (ids, _) = rolled(&threads, &[("coord", false, false, true)]);
        assert_eq!(ids[2], ["coord"]);
    }

    #[test]
    fn a_waiting_worker_keeps_its_own_row() {
        let threads = [
            thread("coord", 10, None, false),
            thread("asks", 11, Some("coord"), true),
            thread("runs", 12, Some("coord"), true),
        ];
        // The host says one that waits on a permission runs too.
        let (ids, workers) =
            rolled(&threads, &[("asks", true, true, false), ("runs", true, false, false)]);
        assert_eq!(ids[0], ["asks"]);
        assert_eq!(ids[3], ["coord"]);
        // Both live: the waiting one is nested under it too.
        assert_eq!(workers["coord"], 2);
        // The only worker waits: the coordinator isn't working.
        let (ids, _) = rolled(&threads, &[("asks", true, true, false)]);
        assert!(!works(Some(&state(true, true, false))));
        assert_eq!(ids[0], ["asks"]);
        assert!(ids[3].is_empty());
    }

    #[test]
    fn a_worker_whose_coordinator_is_gone_keeps_its_own_row() {
        // Its parent archived (not listed), and a worker of that worker.
        let threads =
            [thread("orphan", 10, Some("gone"), true), thread("sub", 11, Some("orphan"), true)];
        let (ids, workers) =
            rolled(&threads, &[("orphan", true, false, false), ("sub", true, false, false)]);
        // The orphan is the top it can reach: it lists, with its worker's count.
        assert_eq!(ids[3], ["orphan"]);
        assert_eq!(workers["orphan"], 1);
    }

    fn row_of(decor: impl Fn() -> Decor, workers: &[&ThreadSummary]) -> String {
        let t = thread("t1", 5, None, false);
        let activity = HashMap::new();
        let decorate = |_: &ThreadSummary, _: &str| decor();
        let now = Now {
            candidates: Vec::new(),
            titles: HashMap::new(),
            activity: &activity,
            all_projects: false,
            others: Vec::new(),
            highlighted: None,
            cursor: None,
            now: 65,
            show_workers: true,
            decorate: &decorate,
        };
        let c = Candidate { thread: &t, project: "orbit", asked: false, tasks: Tasks::None };
        format!("{:?}", now_row(&c, Bucket::Today, workers, &now, false))
    }

    #[test]
    fn a_now_row_has_the_tree_rows_menu_rename_and_hover_info() {
        let plain = row_of(Decor::default, &[]);
        // Right-click opens the row menu; hovering tells the list.
        assert!(plain.contains("row-menu:t1") && plain.contains("hover:t1"));
        // Not hovered: its age, and no hover info.
        assert!(plain.contains("1m") && !plain.contains("branch-chip"));
        let hovered = row_of(
            || Decor {
                hovered: true,
                info: vec![div().id("branch-chip")],
                buttons: Some(div().id("hover-buttons")),
                overlay: Some(div().id("thread-menu-t1")),
                ..Decor::default()
            },
            &[],
        );
        assert!(hovered.contains("branch-chip") && hovered.contains("hover-buttons"));
        assert!(hovered.contains("thread-menu-t1") && !hovered.contains("1m"));
        // Renaming: the title editor, no hover info or buttons.
        let renaming = row_of(
            || Decor {
                hovered: true,
                renaming: true,
                info: vec![div().id("branch-chip")],
                buttons: Some(div().id("hover-buttons")),
                ..Decor::default()
            },
            &[],
        );
        assert!(renaming.contains("rename-done:t1") && !renaming.contains("branch-chip"));
        assert!(!renaming.contains("hover-buttons"));
        // A coordinator's running workers are named on its chip.
        let w = thread("builder", 5, Some("t1"), true);
        assert!(row_of(Decor::default, &[&w]).contains("Working: builder"));
    }

    #[test]
    fn a_nested_worker_is_a_row_and_a_waiting_one_leaves_menus_to_its_own() {
        let w = thread("w1", 5, Some("t1"), true);
        let activity = HashMap::new();
        // As the list does: the waiting copy's key matches no rename.
        let decorate = |t: &ThreadSummary, key: &str| Decor {
            hovered: true,
            renaming: key == t.id,
            overlay: Some(div().id(format!("thread-menu-{key}"))),
            ..Decor::default()
        };
        let now = Now {
            candidates: Vec::new(),
            titles: HashMap::new(),
            activity: &activity,
            all_projects: false,
            others: Vec::new(),
            highlighted: None,
            cursor: None,
            now: 65,
            show_workers: true,
            decorate: &decorate,
        };
        let row = format!("{:?}", worker_row(&w, &now, false, false));
        // The keys scroll to it by its entry's id.
        assert!(row.contains("thread-w1") && !row.contains("now-worker-w1"));
        assert!(row.contains("select:w1") && row.contains("row-menu:w1"));
        assert!(row.contains("thread-menu-w1") && row.contains("rename-done:w1"));
        let waiting = format!("{:?}", worker_row(&w, &now, false, true));
        // The waiting copy opens and hovers on its own key, apart from its
        // "Needs you" row, and a click still opens the worker.
        assert!(
            waiting.contains("row-menu:now-worker-w1") && waiting.contains("hover:now-worker-w1")
        );
        assert!(waiting.contains("thread-menu-now-worker-w1") && waiting.contains("select:w1"));
        assert!(!waiting.contains("rename-done"));
    }

    #[test]
    fn an_asked_thread_lists_under_asked_you() {
        let threads = [
            thread("asked", 10, None, false),
            thread("asked-unseen", 11, None, false),
            thread("runs", 12, None, false),
            thread("plain", 13, None, false),
        ];
        let activity: HashMap<String, host::ThreadState> = [
            ("asked", state(false, false, false)),
            ("asked-unseen", state(false, false, true)),
            ("runs", state(true, false, false)),
            ("plain", state(false, false, false)),
        ]
        .into_iter()
        .map(|(id, s)| (id.to_owned(), s))
        .collect();
        // The cache may still say "asked" while a new turn runs.
        let candidates: Vec<Candidate> = threads
            .iter()
            .map(|t| Candidate {
                thread: t,
                project: "orbit",
                asked: t.id != "plain",
                tasks: Tasks::None,
            })
            .collect();
        let Grouped { groups, .. } = group(&candidates, &activity, 0, true);
        let ids = |ix: usize| groups[ix].iter().map(|c| c.thread.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids(1), ["asked-unseen", "asked"]);
        assert!(ids(2).is_empty());
        assert_eq!(ids(3), ["runs"]);
        assert_eq!(ids(4), ["plain"]);
    }

    #[test]
    fn a_working_row_marks_whose_turn_runs() {
        let tips = |el: Option<El>| {
            el.into_iter().flat_map(El::into_nodes).filter_map(|n| n.tooltip).collect::<Vec<_>>()
        };
        // Only its workers run: their mark, not the working one.
        let idle = host::ThreadState { subthreads_working: 1, ..state(false, false, false) };
        assert_eq!(tips(working_mark(Some(&idle))), ["1 subthread working"]);
        let unseen = host::ThreadState { subthreads_working: 2, ..state(false, false, true) };
        assert_eq!(tips(working_mark(Some(&unseen))), ["2 subthreads working", "Finished"]);
        // Its own turn runs.
        let runs = host::ThreadState { subthreads_working: 1, ..state(true, false, false) };
        assert_eq!(tips(working_mark(Some(&runs))), ["Working"]);
    }

    #[test]
    fn an_idle_thread_with_background_work_is_working() {
        let idle = state(false, false, false);
        let waiting_on = |kind, label: &str| host::ThreadState {
            status: Some(EntryStatus { kind, label: label.into() }),
            ..state(false, false, false)
        };
        let t = thread("t", 5, None, false);
        let place = |tasks: Tasks, asked: bool, s: &host::ThreadState| {
            bucket(&t, Some(s), asked, tasks.runs(), 0)
        };
        // This computer's: a background command, a subagent.
        let command = Tasks::of(Some(&idle), Some(&|| (0, 1)));
        let agent = Tasks::of(Some(&idle), Some(&|| (2, 0)));
        assert_eq!(place(command.clone(), false, &idle), Bucket::Working);
        assert_eq!(place(agent, false, &idle), Bucket::Working);
        assert_eq!(command.chips().len(), 1);
        // A paired computer's, by its status.
        let remote = waiting_on(StatusKind::Waiting, "Waiting on 2 subagents");
        assert_eq!(place(Tasks::of(Some(&remote), None), false, &remote), Bucket::Working);
        let remote = waiting_on(StatusKind::Background, "1 background process");
        assert_eq!(place(Tasks::of(Some(&remote), None), false, &remote), Bucket::Working);
        // Nothing runs: Earlier today.
        assert_eq!(place(Tasks::of(Some(&idle), Some(&|| (0, 0))), false, &idle), Bucket::Today);
        assert_eq!(place(Tasks::of(Some(&idle), None), false, &idle), Bucket::Today);
        // A question wins over its tasks.
        assert_eq!(place(Tasks::of(Some(&idle), Some(&|| (1, 0))), true, &idle), Bucket::Asked);
        // Unseen, but its work isn't done: Working; once it stops, Finished.
        let unseen = state(false, false, true);
        assert_eq!(
            place(Tasks::of(Some(&unseen), Some(&|| (0, 2))), false, &unseen),
            Bucket::Working
        );
        assert_eq!(
            place(Tasks::of(Some(&unseen), Some(&|| (0, 0))), false, &unseen),
            Bucket::Finished
        );
        // Its own turn runs: that's the reason, not its tasks.
        assert!(!Tasks::of(Some(&state(true, false, false)), Some(&|| panic!("counted"))).runs());
    }

    #[test]
    fn an_asked_row_shows_its_task_chips() {
        let t = thread("t1", 5, None, false);
        let activity = HashMap::from([("t1".to_owned(), state(false, false, false))]);
        let decorate = |_: &ThreadSummary, _: &str| Decor::default();
        let now = Now {
            candidates: Vec::new(),
            titles: HashMap::new(),
            activity: &activity,
            all_projects: false,
            others: Vec::new(),
            highlighted: None,
            cursor: None,
            now: 65,
            show_workers: true,
            decorate: &decorate,
        };
        let tasks = Tasks::of(activity.get("t1"), Some(&|| (0, 1)));
        let c = Candidate { thread: &t, project: "orbit", asked: true, tasks };
        let row = format!("{:?}", now_row(&c, Bucket::Asked, &[], &now, false));
        assert!(row.contains("Asked you a question"), "the asked mark");
        assert!(row.contains("terminal"), "the command chip");
    }

    #[test]
    fn a_background_subthread_never_lands_in_finished() {
        let unseen = state(false, false, true);
        assert_eq!(
            bucket(&thread("b", 5, Some("c"), true), Some(&unseen), false, false, 0),
            Bucket::Today
        );
        assert_eq!(
            bucket(&thread("f", 5, Some("c"), false), Some(&unseen), false, false, 0),
            Bucket::Finished
        );
        assert_eq!(
            bucket(&thread("t", 5, None, true), Some(&unseen), false, false, 0),
            Bucket::Finished
        );
    }

    #[test]
    fn an_empty_scope_and_a_quiet_one_list_nothing() {
        let Grouped { groups, older, .. } = group(&[], &HashMap::new(), 0, true);
        assert!(groups.iter().all(Vec::is_empty));
        assert_eq!(older, 0);
        let t = thread("old", 1, None, false);
        let candidates = [Candidate { thread: &t, project: "p", asked: false, tasks: Tasks::None }];
        let Grouped { groups, older, .. } = group(&candidates, &HashMap::new(), 100, true);
        assert!(groups.iter().all(Vec::is_empty));
        assert_eq!(older, 1);
    }

    #[test]
    fn today_starts_at_local_midnight() {
        // 1970-01-02 01:00 UTC.
        let now = 86_400 + 3_600;
        assert_eq!(start_of_today(now, 0), 86_400);
        // Two hours east: already 03:00 there, same day.
        assert_eq!(start_of_today(now, 7_200), 86_400 - 7_200);
        // Two hours west: still 23:00 the day before.
        assert_eq!(start_of_today(now, -7_200), 7_200);
    }

    #[test]
    fn second_lines_say_where_and_what_for() {
        let s = |p, u, n| {
            let (place, need) = subtitle(p, u, n);
            (place, need.map(str::to_owned))
        };
        assert_eq!(s(None, None, None), (None, None));
        assert_eq!(
            s(None, Some("offline sync"), Some(InputNeed::Permission)),
            (Some("under offline sync".into()), Some("permission".into()))
        );
        assert_eq!(
            s(Some("orbit"), Some("offline sync"), None).0.as_deref(),
            Some("orbit › offline sync")
        );
        assert_eq!(s(None, None, Some(InputNeed::Question)), (None, Some("question".into())));
        // Its coordinator archived: no title found, so only the project.
        assert_eq!(s(Some("orbit"), None, None).0.as_deref(), Some("orbit"));
    }

    #[test]
    fn other_projects_that_need_you_are_summed_up() {
        let threads = [
            thread("a1", 5, None, false),
            thread("a2", 5, None, false),
            thread("b1", 5, None, false),
            thread("c1", 5, None, false),
        ];
        let activity: HashMap<String, host::ThreadState> = [
            ("a1", state(false, false, true)),
            ("a2", state(false, true, false)),
            ("b1", state(false, false, true)),
            ("c1", state(true, false, false)),
        ]
        .into_iter()
        .map(|(id, s)| (id.to_owned(), s))
        .collect();
        let ids = |ids: &[&str]| ids.iter().map(|i| (*i).to_owned()).collect::<Vec<_>>();
        let projects = [
            ("ledger-api", ids(&["a1", "a2"])),
            ("docs", ids(&["b1"])),
            ("quiet", ids(&["c1", "gone"])),
        ];
        let by_id: HashMap<&str, &ThreadSummary> =
            threads.iter().map(|t| (t.id.as_str(), t)).collect();
        let listed = |from: usize| projects[from..].iter().map(|(n, ids)| (*n, ids.as_slice()));
        let others = elsewhere(listed(0), &by_id, &activity);
        assert_eq!(others.len(), 2);
        // The thread that needs you opens first.
        assert_eq!(others[0].first, "a2");
        assert_eq!(
            elsewhere_text(&others),
            "ledger-api: 1 needs you, 1 finished; docs: 1 finished"
        );
        // A project that needs you comes before one listed earlier that
        // only finished, so a click opens the thread that needs you.
        let first_docs = [("docs", ids(&["b1"])), ("ledger-api", ids(&["a1", "a2"]))];
        let reordered =
            elsewhere(first_docs.iter().map(|(n, i)| (*n, i.as_slice())), &by_id, &activity);
        assert_eq!((reordered[0].name.as_str(), reordered[0].first.as_str()), ("ledger-api", "a2"));
        // Nothing elsewhere: no row.
        assert!(elsewhere(listed(2), &by_id, &activity).is_empty());
    }
}
