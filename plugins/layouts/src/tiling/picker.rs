//! A pane's picker: the searchable list of everything it can show.

use super::*;

impl Tiling {
    /// Open pane `pane`'s picker with an empty query and its field focused
    /// (once it's drawn).
    pub(super) fn start_picking(&mut self, pane: u32) {
        self.query = Some((pane, String::new()));
        self.picked = 0;
        host::set_input_text(&filter_id(pane), "");
        focus_soon(pane);
    }

    pub(super) fn query_for(&self, pane: u32) -> &str {
        match &self.query {
            Some((id, q)) if *id == pane => q,
            _ => "",
        }
    }

    /// Show `reference` in `pane` (picked from its menu or picker).
    pub(super) fn show_in(&mut self, pane: u32, reference: &str) -> bool {
        self.menu = None;
        self.query = None;
        self.focus(pane);
        let Some(p) = self.root.pane_mut(pane) else { return false };
        p.navigate(reference);
        if let Some(thread) = reference.strip_prefix("thread:").filter(|t| !t.is_empty())
            && host::active_thread().as_deref() != Some(thread)
        {
            host::select_thread(thread);
        }
        true
    }

    /// A new thread in `pane` (its picker's "New thread"), in the
    /// workspace's project, else the active thread's. It arrives as the
    /// active thread (`thread_activated`).
    pub(super) fn new_thread_in(&mut self, pane: u32) -> bool {
        self.menu = None;
        self.query = None;
        self.focus(pane);
        let cwd = self.project.clone().or_else(|| host::active_thread().as_deref().and_then(host::thread).map(|t| t.cwd));
        self.awaiting_thread = Some(pane);
        host::new_pane_thread(cwd.as_deref());
        false
    }

    /// ↑/↓ move the highlight, Enter shows it, Escape gives up.
    pub(super) fn picker_key(&mut self, pane: u32, key: &str) -> bool {
        let catalog = host::catalog();
        let recent = host::recent();
        let active = active_ref();
        let catalog = with_files(catalog, self.query_for(pane));
        let rows = picker_items(&catalog, self.query_for(pane), &recent, active.as_deref());
        match key {
            "up" | "down" => {
                self.picked = match key {
                    "up" => self.picked.saturating_sub(1),
                    _ => (self.picked + 1).min(rows.len().saturating_sub(1)),
                };
                let searching = !self.query_for(pane).trim().is_empty();
                host::scroll_to_child(&picker_list_id(pane), picker_row(&rows, self.picked, searching));
            }
            "enter" => match rows.get(self.picked).map(|r| r.pick) {
                Some(Pick::NewThread) => return self.new_thread_in(pane),
                Some(Pick::Item(item)) => {
                    let reference = item.entry.reference.clone();
                    return self.show_in(pane, &reference);
                }
                None => {}
            },
            "escape" => {
                let closed_menu = self.menu.take() == Some(pane);
                self.query = None;
                // The title menu's field had the keyboard: give it back to
                // what the pane shows.
                if closed_menu {
                    self.give_keyboard(pane);
                }
            }
            _ => {}
        }
        false
    }

    /// The searchable list of everything a pane can show: a filter field,
    /// "New thread", then what you were in lately (the active thread first),
    /// panels, what plugins list and the other conversations, or the best
    /// matches for what's typed. `fill`: it's the empty pane's, as tall as
    /// the pane (else it's in a menu).
    pub(super) fn picker(&self, pane: &Pane, cx: &Ctx, fill: bool) -> El {
        let id = pane.id;
        let query = self.query_for(id);
        let catalog = with_files(cx.catalog.clone(), query);
        let rows = picker_items(&catalog, query, cx.recent(), cx.active());
        let searching = !query.trim().is_empty();
        let mut list = div()
            .id(picker_list_id(id))
            .flex_col()
            .scroll_y()
            .when(fill, |d| d.flex_1().min_h_0())
            .when(!fill, |d| d.max_h(360.));
        let mut section = None;
        for (ix, row) in rows.iter().enumerate() {
            if !searching && section != Some(row.section) {
                section = Some(row.section);
                if let Some(heading) = row.section.heading() {
                    list = list.child(
                        div().px(10.).pt(8.).pb(2.).text_xs().medium().text_color("text-faint").child(heading),
                    );
                }
            }
            let picked = self.query.as_ref().is_some_and(|(q, _)| *q == id) && ix == self.picked;
            let (icon_name, title, detail, status, current, click) = match row.pick {
                Pick::NewThread => {
                    ("plus", "New thread".to_owned(), String::new(), None, false, action("tile-new-thread", id))
                }
                Pick::Item(item) => (
                    item.entry.icon.as_deref().unwrap_or("layout"),
                    item.entry.title.clone(),
                    item.entry.detail.clone().unwrap_or_default(),
                    item.entry.status.as_ref(),
                    pane.show == item.entry.reference,
                    format!("tile-show:{id}:{}", item.entry.reference),
                ),
            };
            list = list.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .px(10.)
                    .py(5.)
                    .rounded(6.)
                    .text_sm()
                    .when(picked, |d| d.bg("surface-hover"))
                    .hover(|s| s.bg("surface-hover"))
                    .on_click(click)
                    .child(icon(icon_name).size(13.).flex_none().text_color(if current { "accent" } else { "text-faint" }))
                    .child(div().min_w_0().truncate().text_color("text").child(title))
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color("text-faint").child(detail))
                    .when_some(status, |d, status| {
                        d.child(
                            div()
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .gap(5.)
                                .text_xs()
                                .text_color(status_color(status.kind))
                                .child(status_mark(status))
                                .when(fill, |d| d.child(status.label.clone())),
                        )
                    }),
            );
        }
        if rows.is_empty() {
            list = list.child(div().px(10.).py(6.).text_sm().text_color("text-faint").child("Nothing matches"));
        }
        div()
            .flex_col()
            .gap(4.)
            .when(fill, |d| d.flex_1().min_h_0())
            .child(
                div()
                    .px(8.)
                    .py(5.)
                    .rounded(6.)
                    .bg("surface")
                    .border_1()
                    .border_color("border")
                    .text_sm()
                    .child(
                        text_input(filter_id(id), "Search conversations, panels, terminals, files…")
                            .max_lines(1)
                            .intercept(&["up", "down", "enter", "escape"]),
                    ),
            )
            .child(list)
    }
}

pub(super) fn filter_id(pane: u32) -> String {
    format!("tile-filter-{pane}")
}

/// The id of pane `pane`'s picker list (the box that scrolls).
pub(super) fn picker_list_id(pane: u32) -> String {
    format!("tile-picker-{pane}")
}

/// Where row `ix` of `rows` sits among the picker list's children: when
/// not searching, each section with a heading starts with it. The first row
/// of a section gives its heading's place, so the heading scrolls into view
/// too.
pub(super) fn picker_row(rows: &[PickRow], ix: usize, searching: bool) -> u32 {
    if searching || rows.is_empty() {
        return ix as u32;
    }
    let ix = ix.min(rows.len() - 1);
    let mut headings = 0;
    let mut section = None;
    let mut heads_section = false;
    for row in &rows[..=ix] {
        heads_section = section != Some(row.section) && row.section.heading().is_some();
        if section != Some(row.section) {
            section = Some(row.section);
            headings += usize::from(heads_section);
        }
    }
    u32::try_from(ix + headings - usize::from(heads_section)).unwrap_or(u32::MAX)
}

/// The pane a picker field belongs to.
pub(super) fn picker_input(input: &str) -> Option<u32> {
    input.strip_prefix("tile-filter-")?.parse().ok()
}

/// What a picker row does.
#[derive(Clone, Copy)]
pub(super) enum Pick<'a> {
    /// Start a new thread in the pane.
    NewThread,
    /// Show this in the pane.
    Item(&'a CatalogItem),
}

/// Where a row is listed when nothing's typed, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    /// "New thread" and the plugins' launchers ("New web page"), above
    /// everything (no heading).
    Actions,
    Recent,
    Panels,
    /// What plugins list: terminals, open files…
    Open,
    Conversations,
}

impl Section {
    pub(super) fn heading(self) -> Option<&'static str> {
        match self {
            Section::Actions => None,
            Section::Recent => Some("Recent"),
            Section::Panels => Some("Panels"),
            Section::Open => Some("Open"),
            Section::Conversations => Some("Conversations"),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PickRow<'a> {
    pub(super) pick: Pick<'a>,
    pub(super) section: Section,
}

/// Conversations listed below the recent ones; typing finds the rest.
pub(super) const SHOWN_CONVERSATIONS: usize = 30;

/// The active thread's reference, which pickers list first.
/// A launcher: a catalog entry `<kind>:new` ("New web page", "New
/// terminal"). The plugin that shows its kind swaps a pane asked to show it
/// for the new thing (`show-instead`), so it's never a place of its own.
pub fn is_launcher(reference: &str) -> bool {
    Ref::parse(reference).is_some_and(|r| r.id == "new")
}

/// How many of the project's files a search lists.
pub(super) const SHOWN_FILES: u32 = 12;

thread_local! {
    /// The last file search: (folder, query) and what it found. The layout
    /// renders often (on every change anywhere), the query rarely changes.
    static FILE_SEARCH: std::cell::RefCell<Option<((String, String), Vec<String>)>> =
        const { std::cell::RefCell::new(None) };
}

/// `catalog`, and while something is typed, the files of the active
/// thread's project that match it (not already in the catalog), so a pane
/// can open any file, not just the open ones.
pub(super) fn with_files(mut catalog: Vec<CatalogItem>, query: &str) -> Vec<CatalogItem> {
    let query = query.trim();
    let Some(cwd) = (!query.is_empty()).then(host::active_thread).flatten().and_then(|t| host::thread(&t)).map(|t| t.cwd)
    else {
        return catalog;
    };
    let key = (cwd.clone(), query.to_owned());
    let found = FILE_SEARCH.with_borrow_mut(|last| match last {
        Some((k, found)) if *k == key => found.clone(),
        _ => {
            let found = host::search_files(&cwd, query, SHOWN_FILES);
            *last = Some((key, found.clone()));
            found
        }
    });
    for path in found {
        let abs = format!("{}/{path}", cwd.trim_end_matches('/'));
        let reference = Ref::file(abs).as_string();
        if catalog.iter().any(|i| i.entry.reference == reference) {
            continue;
        }
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", &path));
        catalog.push(CatalogItem {
            plugin: "hal".into(),
            entry: CatalogEntry {
                reference,
                title: name.to_owned(),
                icon: Some("file".into()),
                detail: Some(dir.to_owned()),
                busy: false,
                status: None,
            },
        });
    }
    catalog
}

pub(super) fn active_ref() -> Option<String> {
    host::active_thread().map(|t| Ref::thread(t).as_string())
}

/// What a picker lists, the way ⌘K does. With nothing typed: "New thread",
/// then the places you were in lately (the active thread first), then
/// panels, what plugins list and the other conversations (most recently
/// updated first). Else the best matches, recently used ones ahead of close
/// calls. Parts of a conversation pane aren't listed.
pub(super) fn picker_items<'a>(catalog: &'a [CatalogItem], query: &str, recent: &[String], active: Option<&str>) -> Vec<PickRow<'a>> {
    let usable = catalog.iter().filter(|i| {
        !CONVERSATION_PARTS.iter().any(|p| i.entry.reference.strip_prefix("panel:") == Some(*p))
    });
    // The same ranking as ⌘K's, the active thread first.
    let rank = |i: &CatalogItem| util::recency(&i.entry.reference, active, recent);
    let query = query.trim();
    if query.is_empty() {
        let mut out = vec![PickRow { pick: Pick::NewThread, section: Section::Actions }];
        out.extend(
            usable
                .clone()
                .filter(|i| is_launcher(&i.entry.reference))
                .map(|i| PickRow { pick: Pick::Item(i), section: Section::Actions }),
        );
        let usable = usable.filter(|i| !is_launcher(&i.entry.reference));
        let mut ranked: Vec<(usize, &CatalogItem)> = usable.clone().filter_map(|i| Some((rank(i)?, i))).collect();
        ranked.sort_by_key(|(r, _)| *r);
        let shown = util::SHOWN_RECENT + usize::from(ranked.first().is_some_and(|(r, _)| *r == 0));
        ranked.truncate(shown);
        let is_recent = |i: &CatalogItem| ranked.iter().any(|(_, r)| r.entry.reference == i.entry.reference);
        out.extend(ranked.iter().map(|(_, i)| PickRow { pick: Pick::Item(i), section: Section::Recent }));
        let rest: Vec<&CatalogItem> = usable.filter(|i| !is_recent(i)).collect();
        for (section, limit) in
            [(Section::Panels, usize::MAX), (Section::Open, usize::MAX), (Section::Conversations, SHOWN_CONVERSATIONS)]
        {
            out.extend(
                rest.iter()
                    .filter(|i| section_of(i) == section)
                    .take(limit)
                    .map(|i| PickRow { pick: Pick::Item(i), section }),
            );
        }
        return out;
    }
    let mut haystack = String::new();
    let mut scored: Vec<(i32, PickRow)> = usable
        .filter_map(|i| {
            haystack.clear();
            haystack.push_str(&i.entry.title);
            haystack.push(' ');
            haystack.push_str(i.entry.detail.as_deref().unwrap_or(""));
            let score = util::fuzzy_score(query, &haystack)?;
            Some((score + util::recency_bonus(rank(i)), PickRow { pick: Pick::Item(i), section: section_of(i) }))
        })
        .collect();
    if let Some(score) = util::fuzzy_score(query, "New thread") {
        scored.push((score, PickRow { pick: Pick::NewThread, section: Section::Actions }));
    }
    // Stable: equal scores keep the catalog's order.
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().take(30).map(|(_, row)| row).collect()
}

/// Which section an item goes in when it isn't recent.
pub(super) fn section_of(item: &CatalogItem) -> Section {
    if is_launcher(&item.entry.reference) {
        return Section::Actions;
    }
    match Ref::parse(&item.entry.reference).map(|r| r.kind).as_deref() {
        Some(Ref::THREAD) => Section::Conversations,
        Some(Ref::PANEL) => Section::Panels,
        _ => Section::Open,
    }
}
