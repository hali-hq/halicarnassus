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
}

/// Where a thread goes on the tab, most pressing first.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Bucket {
    NeedsYou,
    Finished,
    Working,
    Today,
    Older,
}

impl Bucket {
    /// The ones listed, in order, with their heading and its color.
    const LISTED: [(Bucket, &'static str, &'static str); 4] = [
        (Bucket::NeedsYou, "Needs you", "warning"),
        (Bucket::Finished, "Finished, not seen", "success"),
        (Bucket::Working, "Working", "info"),
        (Bucket::Today, "Earlier today", "text-faint"),
    ];
}

/// Where `thread` goes, doing `state` (none: not known, as for a paired
/// computer's thread until that computer is fresh). `today`: when the local
/// day began (Unix seconds). A background subthread never lands in
/// "Finished": its result goes to the thread that started it.
pub(super) fn bucket(
    thread: &ThreadSummary,
    state: Option<&host::ThreadState>,
    today: u64,
) -> Bucket {
    let subthread = matches!(thread.parent, Some(ThreadParent::Thread(_)));
    if state.is_some_and(|s| s.need().is_some()) {
        Bucket::NeedsYou
    } else if state.is_some_and(|s| s.idle_unseen) && !(subthread && thread.background) {
        Bucket::Finished
    } else if state.is_some_and(|s| s.running) {
        Bucket::Working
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

/// The listed buckets' threads, each most recent first, and how many are older.
pub(super) fn group<'a, 'b>(
    candidates: &'b [Candidate<'a>],
    activity: &HashMap<String, host::ThreadState>,
    today: u64,
) -> ([Vec<&'b Candidate<'a>>; 4], usize) {
    let mut groups: [Vec<&Candidate>; 4] = Default::default();
    let mut older = 0;
    for c in candidates {
        match bucket(c.thread, activity.get(&c.thread.id), today) {
            Bucket::Older => older += 1,
            Bucket::NeedsYou => groups[0].push(c),
            Bucket::Finished => groups[1].push(c),
            Bucket::Working => groups[2].push(c),
            Bucket::Today => groups[3].push(c),
        }
    }
    for g in &mut groups {
        g.sort_by_key(|c| std::cmp::Reverse(c.thread.updated_at));
    }
    (groups, older)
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
                match bucket(t, activity.get(&t.id), 0) {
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
}

/// The tab's rows, in `list`, the keyboard's entries, and the row for the
/// other projects, which stays below the list.
pub(super) fn now_list(mut list: El, now: &Now<'_>) -> (El, Vec<(Entry, usize)>, Option<El>) {
    let today = start_of_today(now.now, host::utc_offset());
    let (groups, older) = group(&now.candidates, now.activity, today);
    let mut entries = Vec::new();
    let empty = groups.iter().all(Vec::is_empty);
    for ((bucket, heading, color), rows) in Bucket::LISTED.iter().zip(&groups) {
        if rows.is_empty() {
            continue;
        }
        let mut section = div().flex_col().gap(1.).child(group_heading(heading, color, rows.len()));
        for c in rows {
            let entry = Entry::thread_entry(c.thread.id.clone());
            section = section.child(now_row(c, *bucket, now, now.cursor == Some(&entry)));
            entries.push((entry, 0));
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
            .hover(|s| s.bg("surface-hover").text_color("text"))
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

fn now_row(c: &Candidate<'_>, bucket: Bucket, now: &Now<'_>, cursor: bool) -> El {
    let thread = c.thread;
    let state = now.activity.get(&thread.id);
    let need = state.and_then(host::ThreadState::need);
    let under = match &thread.parent {
        Some(ThreadParent::Thread(parent)) => now.titles.get(parent.as_str()).copied(),
        _ => None,
    };
    let (place, need_text) = subtitle(now.all_projects.then_some(c.project), under, need);
    let active = now.highlighted == Some(thread.id.as_str());
    let mark = match (bucket, need) {
        (Bucket::NeedsYou, Some(need)) => Some(thread_need_mark(need)),
        (Bucket::Finished, _) => Some(thread_done_mark()),
        (Bucket::Working, _) => Some(thread_working_mark()),
        _ => None,
    };
    let title = thread.title.clone().unwrap_or_else(|| "New thread".into());
    div()
        .id(Entry::thread_entry(thread.id.clone()).node_id())
        .relative()
        .flex_col()
        .pl(8.)
        .pr(6.)
        .py(4.)
        .rounded(6.)
        .text_sm()
        .text_color(if active { "text" } else { "text-muted" })
        .when(need.is_some() && !active && !cursor, |d| d.bg("warning-soft"))
        .when(need.is_some(), |d| d.child(needs_you_bar()))
        .when(active, |d| d.bg("surface-hover"))
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .when(cursor, |d| d.bg("selection").text_color("text"))
        .on_click(super::action("select", &thread.id))
        .on_cmd_click(super::action("open-choosing", &thread.id))
        .draggable_reference(Ref::thread(thread.id.clone()))
        .tooltip(title.clone())
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(div().flex_none().w(14.).flex_row().items_center().children(mark))
                .child(div().flex_1().min_w_0().truncate().child(title))
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color("text-faint")
                        .child(util::short_age(now.now.saturating_sub(thread.updated_at))),
                ),
        )
        .when(place.is_some() || need_text.is_some(), |d| {
            d.child(
                div()
                    .pl(22.)
                    .flex_row()
                    .min_w_0()
                    .text_xs()
                    .text_color("text-faint")
                    .when_some(place.clone(), |d, p| d.child(div().min_w_0().truncate().child(p)))
                    .when_some(need_text, |d, n| {
                        let sep = if place.is_some() { " · " } else { "" };
                        d.child(div().flex_none().child(format!("{sep}{n}")))
                    }),
            )
        })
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
        let candidates: Vec<Candidate> =
            threads.iter().map(|t| Candidate { thread: t, project: "orbit" }).collect();
        let (groups, older) = group(&candidates, &activity, today);
        let ids = |ix: usize| groups[ix].iter().map(|c| c.thread.id.as_str()).collect::<Vec<_>>();
        // A background subthread waiting still needs you.
        assert_eq!(ids(0), ["waits"]);
        assert_eq!(ids(1), ["done"]);
        assert_eq!(ids(2), ["build", "coord"]);
        assert_eq!(ids(3), ["today-later", "today"]);
        // Not known (a computer not fresh yet) and old: counted, not listed.
        assert_eq!(older, 2);
    }

    #[test]
    fn a_background_subthread_never_lands_in_finished() {
        let unseen = state(false, false, true);
        assert_eq!(bucket(&thread("b", 5, Some("c"), true), Some(&unseen), 0), Bucket::Today);
        assert_eq!(bucket(&thread("f", 5, Some("c"), false), Some(&unseen), 0), Bucket::Finished);
        assert_eq!(bucket(&thread("t", 5, None, true), Some(&unseen), 0), Bucket::Finished);
    }

    #[test]
    fn an_empty_scope_and_a_quiet_one_list_nothing() {
        let (groups, older) = group(&[], &HashMap::new(), 0);
        assert!(groups.iter().all(Vec::is_empty));
        assert_eq!(older, 0);
        let t = thread("old", 1, None, false);
        let candidates = [Candidate { thread: &t, project: "p" }];
        let (groups, older) = group(&candidates, &HashMap::new(), 100);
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
