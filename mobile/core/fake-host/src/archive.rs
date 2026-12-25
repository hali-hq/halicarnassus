//! The fake Mac's archive ([`proto::Feature::ThreadArchive`]): archived
//! threads kept with their items, each archiving a generation of its own,
//! as the real host does.

use std::collections::HashSet;

use hal_remote_proto::{
    self as proto, Event, Item, ItemKind, Mode, Permission, Response, ServerMessage, ThreadStatus,
    ThreadSummary, Transcript,
};

use crate::{World, frame_text, now};

/// An archived thread: its summary as listed (with its `archived_at` and
/// `archive_gen`) and its items.
pub(crate) struct Archived {
    pub summary: ThreadSummary,
    pub items: Vec<Item>,
}

const MOVED: &str =
    "That archived thread was restored or deleted since. Refresh the list and try again.";

impl World {
    /// Archive thread `id`, as the Mac's sidebar does. `Ok(None)`: it was
    /// an untouched empty thread, dropped instead.
    pub(crate) fn archive(&mut self, id: &str, force: bool) -> Result<Option<u64>, String> {
        let t = self.threads.get(id).ok_or("No such thread")?;
        if !force && (t.status == ThreadStatus::Running || t.needs_input) {
            return Err(proto::ARCHIVE_BUSY.into());
        }
        if let Some(control) = self.streams.remove(id) {
            control.stop();
        }
        let mut summary = self.threads.remove(id).ok_or("No such thread")?;
        let items = self.items.remove(id).unwrap_or_default();
        for project in &mut self.projects {
            project.threads.retain(|t| t != id);
        }
        let removed = Event::ThreadRemoved { thread: id.to_owned() };
        self.send_to(|c| c.mode == Mode::Full, &frame_text(&ServerMessage::Event(removed)));
        self.tell_projects();
        if items.is_empty() && summary.parent.is_none() {
            return Ok(None);
        }
        let generation = self.next_archive_gen;
        self.next_archive_gen += 1;
        summary.status = ThreadStatus::Idle;
        summary.needs_input = false;
        summary.pending_question = false;
        summary.archived_at = Some(now());
        summary.archive_gen = Some(generation);
        self.archived.insert(0, Archived { summary, items });
        self.tell_archive_changed();
        Ok(Some(generation))
    }

    fn archived_ix(&self, id: &str, generation: u64) -> Result<usize, String> {
        (self.archived.iter())
            .position(|a| a.summary.id == id && a.summary.archive_gen == Some(generation))
            .ok_or_else(|| MOVED.to_owned())
    }

    /// Restore archived thread `id` at `generation`.
    pub(crate) fn unarchive(&mut self, id: &str, generation: u64) -> Result<(), String> {
        let ix = self.archived_ix(id, generation)?;
        let Archived { mut summary, mut items } = self.archived.remove(ix);
        settle(&mut items);
        summary.archived_at = None;
        summary.archive_gen = None;
        if let Some(p) = self.projects.iter_mut().find(|p| p.path == summary.project) {
            p.threads.insert(0, id.to_owned());
        }
        self.threads.insert(id.to_owned(), summary);
        self.items.insert(id.to_owned(), items);
        self.tell_projects();
        self.tell_thread(id);
        self.tell_archive_changed();
        Ok(())
    }

    /// Delete archived thread `id` at `generation`: never a live thread.
    pub(crate) fn delete_archived(&mut self, id: &str, generation: u64) -> Result<(), String> {
        let ix = self.archived_ix(id, generation)?;
        self.archived.remove(ix);
        self.tell_archive_changed();
        Ok(())
    }

    /// [`proto::Request::Archived`].
    pub(crate) fn archived_page(
        &self,
        query: Option<&str>,
        project: Option<&str>,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Response {
        let matches = |a: &&Archived| {
            let s = &a.summary;
            let text =
                format!("{} {}", s.title.as_deref().unwrap_or_default(), s.project).to_lowercase();
            query.is_none_or(|q| q.split_whitespace().all(|w| text.contains(&w.to_lowercase())))
                && project.is_none_or(|p| s.project == p)
        };
        let mut all = self.archived.iter().filter(matches).skip(offset.unwrap_or(0) as usize);
        let limit = limit.map_or(usize::MAX, |l| l.min(proto::MAX_ARCHIVED_PAGE) as usize);
        let threads = all.by_ref().take(limit).map(|a| a.summary.clone()).collect();
        let has_more = all.next().is_some();
        Response::Archived { threads, has_more, total: None, under: Vec::new() }
    }

    /// [`proto::Request::Archived`] by `families`.
    pub(crate) fn archived_families(
        &self,
        project: &str,
        query: Option<&str>,
        under: Option<&str>,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Response {
        let query = query.filter(|q| !q.trim().is_empty());
        let summaries: Vec<&ThreadSummary> =
            self.archived.iter().map(|a| &a.summary).filter(|s| s.project == project).collect();
        let nodes: Vec<proto::ArchivedNode<'_>> = summaries
            .iter()
            .map(|s| {
                let title = s.title.as_deref().unwrap_or_default().to_lowercase();
                proto::ArchivedNode {
                    id: &s.id,
                    parent: s.parent.as_deref(),
                    matches: query.is_none_or(|q| {
                        q.split_whitespace().all(|w| title.contains(&w.to_lowercase()))
                    }),
                }
            })
            .collect();
        let live: HashSet<&str> =
            self.threads.values().filter(|t| t.project == project).map(|t| t.id.as_str()).collect();
        let asked = proto::FamiliesAsked { searching: query.is_some(), under, limit, offset };
        let found = proto::archived_families(&nodes, &live, asked);
        Response::Archived {
            threads: found.threads.iter().map(|ix| summaries[*ix].clone()).collect(),
            has_more: found.has_more,
            total: Some(found.total),
            under: found.under,
        }
    }

    /// [`proto::Request::OpenArchived`] (`before` none) and
    /// [`proto::Request::EarlierArchived`]: read only.
    pub(crate) fn archived_items(
        &self,
        id: &str,
        generation: u64,
        before: Option<u64>,
        count: u32,
    ) -> Result<Transcript, String> {
        let items = &self.archived[self.archived_ix(id, generation)?].items;
        let end = match before {
            None => items.len(),
            Some(before) => items.iter().position(|i| i.id == before).ok_or("No such item")?,
        };
        let start = end.saturating_sub(count as usize);
        let mut items = items[start..end].to_vec();
        settle(&mut items);
        Ok(Transcript { thread: id.to_owned(), items, earlier: start as u64 })
    }

    fn tell_archive_changed(&self) {
        let text = frame_text(&ServerMessage::Event(Event::ArchivedChanged));
        self.send_to(|c| c.mode == Mode::Full && c.archive, &text);
    }

    /// Archived threads to browse: conversations with threads nested under
    /// them, some under a live thread, then (the latest) one plain and one
    /// with a prompt that was waiting (it reads as denied).
    pub(crate) fn seed_archive(&mut self) {
        let site = "/Users/demo/website";
        let hal = "/Users/demo/halicarnassus";
        const DAY: u64 = 24 * 60 * 60;
        // Each with its parent and how many days ago it was archived.
        for (id, title, parent, days) in [
            ("t-old-shard", "Shard the session store", None, 4),
            ("t-old-shard-b", "Session retry queue: builder", Some("t-old-shard"), 4),
            (
                "t-old-long",
                "Compare the tracing backends for the exporter, with their storage costs, \
                 sampling rules and how each one shows a retried request",
                None,
                3,
            ),
            ("t-old-otel", "Add OpenTelemetry retry spans", None, 2),
            ("t-old-otel-b", "Retry spans: builder", Some("t-old-otel"), 1),
            ("t-old-otel-r", "Retry spans: code reviewer", Some("t-old-otel"), 1),
            ("t-old-w-page", "Landing page: builder", Some("t-site"), 2),
            ("t-old-w-review", "Landing page: retry review", Some("t-old-w-page"), 2),
            ("t-old-w-icons", "Landing page icons: builder", Some("t-site"), 1),
        ] {
            self.add_thread(id, site, title, None, parent);
            self.seed_long(id, 1);
            let _ = self.archive(id, true);
            if let Some(archived) = self.archived.first_mut() {
                let at = now().saturating_sub(days * DAY);
                archived.summary.archived_at = Some(at);
                archived.summary.updated_at = at.saturating_sub(4 * DAY);
            }
        }
        self.add_thread("t-old-nav", site, "Try a sticky navigation bar", None, None);
        self.seed_long("t-old-nav", 3);
        self.add_thread("t-old-icons", hal, "Redraw the toolbar icons", None, None);
        self.seed_permission("t-old-icons");
        for id in ["t-old-nav", "t-old-icons"] {
            let _ = self.archive(id, true);
        }
    }
}

/// As a restored thread reads: a prompt it was waiting on is denied.
fn settle(items: &mut [Item]) {
    for item in items {
        if let ItemKind::Tool(tool) = &mut item.kind
            && matches!(tool.permission, Some(Permission::Pending { .. }))
        {
            tool.permission = Some(Permission::Denied);
        }
    }
}

/// Response for an archive request from a connection that didn't ask.
pub(crate) const NOT_ASKED: &str = "This connection didn't ask for the archive.";
