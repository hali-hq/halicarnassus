//! Archived threads in the list: each project, and each live thread that
//! started some, ends with a folded "N archived" row they unfold under.
//! [`Archive`] is what the host lists, kept until it changes; [`List`] is
//! where each conversation in it goes in one render.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
};

use super::*;

/// Where the archived threads of projects the list doesn't show go: a key
/// like [`NO_PROJECT`].
pub(crate) const OTHERS: &str = "other-projects";

/// How high an archived row's title line is, and the room above and below it.
const TITLE_LINE: f32 = 21.;
const ROW_PAD: f32 = 5.;

/// An archived thread.
pub(crate) struct Archived {
    /// As a row of the list, for [`nest`] and what follows it.
    pub(crate) summary: ThreadSummary,
    /// The group it goes back to: a project's path (or qualified id), or a
    /// "No project" group.
    project: String,
    project_name: String,
    /// That name in lowercase, to search in with [`Self::text`].
    place: String,
    /// Its title and first message, lowercase, to search in.
    text: String,
    /// The archived thread that started it, if one did.
    parent: Option<usize>,
}

/// The conversations started by the same thread, or by none and in the same
/// group, so they go in the same place. Each is its archived thread, then
/// those nested under it, as places in [`Archive::threads`].
#[derive(Clone, Default)]
struct Bunch {
    families: Vec<Vec<usize>>,
}

impl Bunch {
    /// Its first conversation's own thread.
    fn top(&self) -> Option<usize> {
        self.families.first()?.first().copied()
    }

    fn threads(&self) -> impl Iterator<Item = usize> {
        self.families.iter().flatten().copied()
    }
}

/// Every archived thread.
#[derive(Default)]
pub(crate) struct Archive {
    pub(crate) threads: Vec<Archived>,
    by_id: HashMap<String, usize>,
    bunches: Vec<Bunch>,
}

impl Archive {
    pub(crate) fn new(list: Vec<ArchivedThread>) -> Self {
        let by_id: HashMap<String, usize> =
            list.iter().enumerate().map(|(ix, a)| (a.id.clone(), ix)).collect();
        let threads: Vec<Archived> = list
            .into_iter()
            .map(|a| Archived {
                text: format!("{} {}", a.title.as_deref().unwrap_or("New thread"), a.preview)
                    .to_lowercase(),
                parent: parent_thread(a.parent.as_ref()).and_then(|p| by_id.get(p).copied()),
                project: group_key(&a.id, &a.project),
                place: a.project_name.to_lowercase(),
                project_name: a.project_name,
                summary: ThreadSummary {
                    id: a.id,
                    title: a.title,
                    cwd: a.project,
                    status: ThreadStatus::Idle,
                    updated_at: a.updated_at,
                    needs_input: false,
                    pending_question: false,
                    plugin_source: None,
                    parent: a.parent,
                    background: false,
                },
            })
            .collect();
        let mut families: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for ix in 0..threads.len() {
            families.entry(top_of(&threads, ix, |_| true)).or_default().push(ix);
        }
        // Few places next to threads: a render looks up each place once.
        let mut bunches: BTreeMap<(Option<&str>, &str), Bunch> = BTreeMap::new();
        for (top, mut family) in families {
            family.sort_by_key(|ix| *ix != top);
            let place = &threads[top];
            let key = (parent_thread(place.summary.parent.as_ref()), place.project.as_str());
            bunches.entry(key).or_default().families.push(family);
        }
        let bunches = bunches.into_values().collect();
        Self { threads, by_id, bunches }
    }

    pub(crate) fn get(&self, id: &str) -> Option<&Archived> {
        self.by_id.get(id).map(|ix| &self.threads[*ix])
    }

    /// What has a thread with every one of `words`, each conversation only
    /// with those and the threads they're under. A word may also be in the
    /// project's name or its computer's (`computers`: names by id, in
    /// lowercase), but not all of them: a project's name alone would list its
    /// whole archive.
    fn search(&self, words: &[String], computers: &HashMap<&str, String>) -> Vec<Bunch> {
        let mut found: HashSet<usize> = HashSet::new();
        for (ix, a) in self.threads.iter().enumerate() {
            if !words.iter().any(|w| a.text.contains(w.as_str())) {
                continue;
            }
            let computer =
                hal_sdk::remote::server_id(&a.summary.id).and_then(|server| computers.get(server));
            if words.iter().all(|w| {
                a.text.contains(w.as_str())
                    || a.place.contains(w.as_str())
                    || computer.is_some_and(|c| c.contains(w.as_str()))
            }) {
                let mut at = Some(ix);
                while let Some(ix) = at.filter(|ix| found.insert(*ix)) {
                    at = self.threads[ix].parent;
                }
            }
        }
        let matching = |family: &Vec<usize>| {
            let family: Vec<usize> =
                family.iter().copied().filter(|ix| found.contains(ix)).collect();
            (!family.is_empty()).then_some(family)
        };
        self.bunches
            .iter()
            .map(|b| Bunch { families: b.families.iter().filter_map(matching).collect() })
            .collect()
    }

    /// The threads in `bunch` of these `groups`, for each group.
    fn within(&self, bunch: &Bunch, groups: &HashSet<&str>) -> HashMap<&str, Bunch> {
        let mut families: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for ix in bunch.threads() {
            let project = &self.threads[ix].project;
            if groups.contains(project.as_str()) {
                let top = top_of(&self.threads, ix, |a| a.project == *project);
                families.entry(top).or_default().push(ix);
            }
        }
        let mut out: HashMap<&str, Bunch> = HashMap::new();
        for (top, family) in families {
            out.entry(&self.threads[top].project).or_default().families.push(family);
        }
        out
    }
}

fn parent_thread(parent: Option<&ThreadParent>) -> Option<&str> {
    match parent {
        Some(ThreadParent::Thread(id)) => Some(id),
        _ => None,
    }
}

/// The archived thread `ix` is nested under in the end, or itself, going up
/// only through those `within` takes. One in a cycle (none can come from the
/// host) stands on its own.
fn top_of(threads: &[Archived], ix: usize, within: impl Fn(&Archived) -> bool) -> usize {
    let mut at = ix;
    for _ in 0..threads.len() {
        match threads[at].parent.filter(|p| within(&threads[*p])) {
            Some(parent) => at = parent,
            None => return at,
        }
    }
    ix
}

/// The group of thread `id`, archived from `project` (empty: none, which a
/// paired computer lists as a group with a path of its own).
fn group_key(id: &str, project: &str) -> String {
    match hal_sdk::remote::server_id(id) {
        _ if !project.is_empty() => project.to_owned(),
        Some(server) => {
            format!("{}{server}:{}", hal_sdk::remote::PREFIX, hal_sdk::remote::NO_PROJECT_PATH)
        }
        None => NO_PROJECT.to_owned(),
    }
}

/// What a render's list has room for: its live threads, and its groups' keys.
#[derive(Default)]
pub(crate) struct Listed<'a> {
    /// By id, each with its group's key.
    pub(crate) threads: HashMap<&'a str, (&'a str, &'a ThreadSummary)>,
    pub(crate) groups: HashSet<&'a str>,
    /// It's narrowed to one project: what's archived elsewhere is left out.
    pub(crate) scoped: bool,
}

/// The archive in one render of the list.
#[derive(Default)]
pub(crate) struct List<'a> {
    archive: Option<&'a Archive>,
    /// The conversations by where they go: under a live thread (its id), in a
    /// group (its key), or in [`OTHERS`].
    homes: HashMap<&'a str, Vec<Cow<'a, Bunch>>>,
    /// While searching: the live threads above something found.
    pub(crate) above: HashSet<&'a str>,
    searching: bool,
}

impl<'a> List<'a> {
    /// `words`: what the list is searched for (none: it isn't).
    pub(crate) fn new(
        archive: &'a Archive,
        listed: &Listed<'a>,
        words: &[String],
        computers: &HashMap<&str, String>,
    ) -> Self {
        let searching = !words.is_empty();
        let bunches: Vec<Cow<'a, Bunch>> = if searching {
            archive.search(words, computers).into_iter().map(Cow::Owned).collect()
        } else {
            archive.bunches.iter().map(Cow::Borrowed).collect()
        };
        let mut homes: HashMap<&'a str, Vec<Cow<'a, Bunch>>> = HashMap::new();
        let mut above = HashSet::new();
        for bunch in bunches {
            // None: nothing in it matches.
            let Some(top) = bunch.top().map(|ix| &archive.threads[ix]) else { continue };
            let parent = parent_thread(top.summary.parent.as_ref())
                .and_then(|p| listed.threads.get(p).copied());
            let home = if let Some((group, parent)) = parent {
                // Up to its group's edge, as the list nests them.
                let mut at = Some(parent);
                while let Some(live) = at.filter(|t| searching && above.insert(t.id.as_str())) {
                    at = parent_thread(live.parent.as_ref())
                        .and_then(|p| listed.threads.get(p))
                        .and_then(|(of, t)| (*of == group).then_some(*t));
                }
                parent.id.as_str()
            } else if listed.groups.contains(top.project.as_str()) {
                top.project.as_str()
            } else if listed.scoped {
                // It may have threads of the project further down.
                for (project, bunch) in archive.within(&bunch, &listed.groups) {
                    homes.entry(project).or_default().push(Cow::Owned(bunch));
                }
                continue;
            } else {
                OTHERS
            };
            homes.entry(home).or_default().push(bunch);
        }
        Self { archive: Some(archive), homes, above, searching }
    }

    /// Whether anything archived goes in `home`.
    pub(crate) fn has(&self, home: &str) -> bool {
        self.homes.contains_key(home)
    }

    /// How many archived threads are in `home`, nested ones included.
    pub(crate) fn threads_in(&self, home: &str) -> usize {
        self.homes.get(home).map_or(0, |bunches| bunches.iter().map(|b| b.threads().count()).sum())
    }
}

/// A row to draw under a group's header.
pub(crate) enum Line<'a> {
    Thread(Row<'a>),
    /// Where what's archived under live thread `under` goes.
    Archived {
        under: &'a str,
        depth: usize,
    },
}

/// `rows` with the place of each one's archived threads: after everything
/// live that's nested under it.
pub(crate) fn lines(rows: Vec<Row<'_>>) -> Vec<Line<'_>> {
    fn archived(row: Row<'_>) -> Line<'_> {
        Line::Archived { under: &row.thread.id, depth: row.depth + 1 }
    }
    let mut out = Vec::with_capacity(rows.len());
    let mut open: Vec<Row<'_>> = Vec::new();
    for row in rows {
        while let Some(above) = open.pop_if(|above| above.depth >= row.depth) {
            out.push(archived(above));
        }
        if row.archived {
            open.push(row);
        }
        out.push(Line::Thread(row));
    }
    out.extend(open.into_iter().rev().map(archived));
    out
}

/// The rows of one [`Line::Archived`] or of a group's end: the elements, and
/// what the keyboard walks.
#[derive(Default)]
pub(crate) struct Block {
    rows: Vec<El>,
    entries: Vec<Entry>,
    folds: Vec<(String, bool)>,
}

impl Block {
    /// Add it to `group`, the list's child `group_ix`.
    pub(crate) fn add_to(
        self,
        group: El,
        entries: &mut Vec<(Entry, usize)>,
        folds: &mut Vec<(String, bool)>,
        group_ix: usize,
    ) -> El {
        entries.extend(self.entries.into_iter().map(|e| (e, group_ix)));
        folds.extend(self.folds);
        group.children(self.rows)
    }
}

impl Sidebar {
    /// The host's archive, read again once it changed ([`ARCHIVE_CHANNEL`]).
    pub(crate) fn archive(&mut self) -> Rc<Archive> {
        self.archive.get_or_insert_with(|| Rc::new(Archive::new(host::archived_threads()))).clone()
    }

    /// The question whether to delete `id` for good got its yes: whether to,
    /// after reading the archive again (`read`). Restored meanwhile, it's a
    /// live thread, which the host would delete too.
    pub(crate) fn confirmed_delete(
        &mut self,
        id: &str,
        read: impl FnOnce() -> Vec<ArchivedThread>,
    ) -> bool {
        self.confirm_delete = None;
        self.archive.insert(Rc::new(Archive::new(read()))).get(id).is_some()
    }

    /// What's archived in `home` (see [`List`]): an "N archived" row `depth`
    /// deep, and what it unfolds, or while searching a label over what was
    /// found. `key`: what its fold and "Show more" go by.
    pub(crate) fn archived_block(
        &self,
        list: &List<'_>,
        home: &str,
        key: &str,
        depth: usize,
        cursor: Option<&Entry>,
        now: u64,
    ) -> Block {
        let mut block = Block::default();
        let (Some(archive), Some(bunches)) = (list.archive, list.homes.get(home)) else {
            return block;
        };
        let others = if home == OTHERS { " in other projects" } else { "" };
        let mut depth = depth;
        if list.searching {
            block.rows.push(
                archived_heading(depth)
                    .pt(4.)
                    .child(div().min_w_0().truncate().child(format!("Archived{others}"))),
            );
        } else {
            let count: usize = bunches.iter().map(|b| b.families.len()).sum();
            let open = self.archived_open.iter().any(|k| k == key);
            let entry = Entry::Archived(key.to_owned());
            block.rows.push(
                archived_heading(depth)
                    .id(entry.node_id())
                    .relative()
                    .rounded(6.)
                    .hover(|s| s.bg("surface-hover").text_color("text-muted"))
                    .when(cursor == Some(&entry), |d| d.bg("selection").text_color("text"))
                    .on_click(action("toggle-archived", key))
                    .child(fold_mark(!open, indent(depth)).bottom(0.))
                    .child(div().min_w_0().truncate().child(format!("{count} archived{others}"))),
            );
            block.entries.push(entry);
            if !open {
                return block;
            }
            depth += 1;
        }
        let threads: Vec<&ThreadSummary> = bunches
            .iter()
            .flat_map(|b| b.threads())
            .map(|ix| &archive.threads[ix].summary)
            .collect();
        let more = format!("archived:{key}");
        let folded = |id: &str| is_folded(&self.unfolded, list.searching, id);
        let (rows, _) = fold(nest(&threads, &[]).0, 0, folded, |_| false, |_| 0);
        // The limit holds in a search too: one letter matches most of a
        // big archive.
        let Limited { rows, hidden, fewer } = self.limited(rows, 0, &more, false, |_| false);
        for mut row in rows {
            row.depth += depth;
            let thread = row.thread;
            if row.subthreads > 0 {
                block.folds.push((thread.id.clone(), row.hidden > 0));
            }
            let entry = Entry::ArchivedThread(thread.id.clone());
            let project = (home == OTHERS)
                .then(|| archive.get(&thread.id).map(|a| a.project_name.as_str()))
                .flatten();
            block.rows.push(self.archived_row(row, project, cursor == Some(&entry), now));
            block.entries.push(entry);
        }
        if hidden > 0 || fewer {
            let entry = Entry::More(more.clone());
            block.rows.push(more_row(
                entry.node_id(),
                &more,
                hidden,
                depth,
                cursor == Some(&entry),
            ));
            block.entries.push(entry);
        }
        block
    }

    /// An archived thread: a click restores and opens it. `project`: its
    /// project's name, where the row isn't under it.
    fn archived_row(&self, row: Row<'_>, project: Option<&str>, cursor: bool, now: u64) -> El {
        let thread = row.thread;
        let id = &thread.id;
        let hovered = self.hovered.as_deref() == Some(id);
        let confirming = self.confirm_delete.as_deref() == Some(id);
        let title = thread.title.as_deref().unwrap_or("New thread");
        let indent = indent(row.depth);
        let line = div()
            .flex_row()
            .items_center()
            .h(TITLE_LINE)
            .gap(8.)
            .child(div().flex_1().min_w_0().truncate().child(title.to_owned()))
            .when(row.hidden > 0, |d| d.child(hidden_count(row.hidden)))
            .child(if hovered && !confirming {
                div()
                    .flex_row()
                    .gap(2.)
                    .child(
                        icon_button("unarchive")
                            .size(18.)
                            .tooltip("Restore")
                            .on_click(action("restore", id)),
                    )
                    .child(
                        icon_button("trash")
                            .size(18.)
                            .tooltip("Delete for good")
                            .on_click(action("delete", id)),
                    )
            } else {
                text(util::short_age(now.saturating_sub(row.latest)))
                    .text_xs()
                    .text_color("text-faint")
            });
        div()
            .id(Entry::ArchivedThread(id.clone()).node_id())
            .relative()
            .flex_col()
            .pl(28. + indent)
            .pr(6.)
            .py(ROW_PAD)
            .rounded(6.)
            .text_sm()
            .text_color("text-faint")
            .hover(|s| s.bg("surface-hover"))
            .when(cursor, |d| d.bg("selection").text_color("text"))
            .on_hover(action("hover", id))
            // Not over the question's buttons.
            .when(!confirming, |d| {
                let place = archived_place(&thread.cwd);
                d.on_click(action("restore-open", id))
                    .tooltip(format!("{title}\n{place}\nClick to restore and open"))
            })
            .when(row.subthreads > 0, |d| {
                let folded = row.hidden > 0;
                d.child(
                    // Beside the title, also when there's more under it.
                    fold_mark(folded, indent)
                        .h(TITLE_LINE + 2. * ROW_PAD)
                        .tooltip(fold_tip(folded))
                        .on_click(action(if folded { "unfold-thread" } else { "fold-thread" }, id)),
                )
            })
            .child(line)
            .children(now::second_line(project.map(str::to_owned), None, false))
            .when(confirming, |d| {
                d.child(
                    // The buttons on a line of their own, wrapping: a narrow
                    // list has no room for them beside the question.
                    div()
                        .flex_col()
                        .gap(4.)
                        .pt(4.)
                        .child(div().text_xs().text_color("text").child("Delete it for good?"))
                        .child(
                            div()
                                .flex_row()
                                .flex_wrap()
                                .gap(6.)
                                .child(small_button(
                                    "Cancel",
                                    "text-muted",
                                    action("delete-cancel", id),
                                ))
                                .child(small_button(
                                    "Delete",
                                    "danger",
                                    action("delete-confirmed", id),
                                )),
                        ),
                )
            })
    }

    /// "Archived threads" (the command): All threads, with the archived row
    /// of the project the user is in unfolded and the keyboard on it.
    pub(crate) fn show_archived(&mut self) {
        if !self.filter.is_empty() {
            self.clear_filter();
        }
        self.hovered = None;
        self.menu = None;
        self.scope.set_all_threads(true);
        self.focus();
        let Some(project) = self.scope.project().or_else(current_group) else { return };
        let key = if let Some(server) = hal_sdk::remote::server_id(&project) {
            let key = remote::project_collapse_key(server, &project);
            let section = remote::server_collapse_key(server);
            self.remote_collapsed.retain(|k| *k != key && *k != section);
            self.save_remote_collapsed();
            key
        } else {
            self.collapsed.retain(|p| *p != project);
            project
        };
        if !self.archived_open.contains(&key) {
            self.archived_open.push(key.clone());
        }
        self.cursor = Some(Entry::Archived(key));
        // Once the row has rendered.
        host::set_timer(30, "scroll-to-cursor");
    }
}

/// The group (its key) of the thread the user is in, else the project of
/// the workspace on screen.
fn current_group() -> Option<String> {
    let Some(thread) = workspace_thread() else { return workspace_local_project() };
    if hal_sdk::is_remote(&thread) {
        return host::remote_thread_info(&thread).map(|t| t.project);
    }
    let project = host::projects().into_iter().find(|p| p.threads.contains(&thread));
    project
        .map(|p| p.path)
        .or_else(|| host::projectless().threads.contains(&thread).then(|| NO_PROJECT.to_owned()))
}

/// A line `depth` deep in the style of "Show more".
fn archived_heading(depth: usize) -> El {
    div()
        .flex_row()
        .items_center()
        .pl(28. + indent(depth))
        .pr(6.)
        .py(4.)
        .text_xs()
        .text_color("text-faint")
}

/// A row's fold chevron, in the gutter of a row indented by `indent`, from
/// its top: the caller says how far down.
fn fold_mark(folded: bool, indent: f32) -> El {
    div()
        .absolute()
        .left(indent)
        .top(0.)
        .flex_row()
        .items_center()
        .child(icon_button(if folded { "chevron-right" } else { "chevron-down" }).size(14.))
}

/// Where an archived thread goes back to, for its row's tooltip: its
/// project's folder, or "No project" for a chat with none (its `project` is
/// empty). Another computer's: the folder there.
fn archived_place(project: &str) -> String {
    if project.is_empty() {
        return NO_PROJECT_NAME.to_owned();
    }
    if hal_sdk::remote::server_id(project).is_none() {
        return project.to_owned();
    }
    let rest = project.strip_prefix(hal_sdk::remote::PREFIX).unwrap_or(project);
    rest.split_once(':').map_or(rest, |(_, folder)| folder).to_owned()
}

#[cfg(test)]
#[path = "archive_tests.rs"]
mod tests;
