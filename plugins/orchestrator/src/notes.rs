//! Project notes (stage 4): a thread proposes a note for its project
//! (`hal call orchestrator note-propose`), the user approves, edits,
//! rejects or deletes it in the Notes panel ([`crate::notes_pane`]), and the
//! approved notes of each project are published on [`CHANNEL`] for the host
//! to add to every new session there.
//!
//! Kept under kv key [`KEY`] as one JSON object, `{"notes": [Note…],
//! "next": <id>}`, never in the repository. The channel has one value per
//! project with approved notes: key the project's folder, value
//! `{"notes": ["<text>", …]}` in the order they were proposed.

use std::collections::BTreeSet;

use hal_sdk::{
    channels,
    json::{Persist, Value},
    *,
};

#[cfg(not(test))]
use hal_sdk::host::{kv_get, kv_set};

#[cfg(test)]
use crate::store::{kv_get, kv_set};

/// The channel the host reads (`src/thread.rs`, `project_notes`).
pub const CHANNEL: &str = "hal.orchestrator.notes/v1";
const KEY: &str = "notes";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Note {
    pub id: u64,
    /// The project's folder, as `host::projects` gives it.
    pub project: String,
    pub text: String,
    pub approved: bool,
    /// Who proposed it, as it was then: the thread may be gone since.
    pub thread: String,
    pub by: String,
    /// The provider plugin's id (`hal.claude`).
    pub provider: String,
}
persist!(Note { id, project, text, approved, thread, by, provider });

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notes {
    pub notes: Vec<Note>,
    pub next: u64,
}
persist!(Notes { notes, next });

/// Publishes a project's approved texts (none: withdraws them).
pub type Publish<'a> = &'a dyn Fn(&str, &[&str]) -> Result<(), String>;

/// What a change does to one note.
pub enum Change {
    Approve,
    Edit(String),
    /// Reject a pending note or delete an approved one.
    Remove,
}

impl Notes {
    pub fn of<'a>(&'a self, project: &'a str) -> impl Iterator<Item = &'a Note> + 'a {
        self.notes.iter().filter(move |n| n.project == project)
    }

    pub fn approved_texts<'a>(&'a self, project: &'a str) -> Vec<&'a str> {
        self.of(project).filter(|n| n.approved).map(|n| n.text.as_str()).collect()
    }

    pub fn pending(&self, project: &str) -> usize {
        self.of(project).filter(|n| !n.approved).count()
    }

    /// Projects with approved notes, each once.
    pub fn projects(&self) -> BTreeSet<&str> {
        self.notes.iter().filter(|n| n.approved).map(|n| n.project.as_str()).collect()
    }

    /// Record `note` (its id is given here) as pending. What to tell the
    /// thread; the same text pending or approved in its project is no new note.
    pub fn propose(&mut self, mut note: Note) -> Result<String, String> {
        let text = note.text.trim().to_owned();
        note.text = text;
        if note.text.is_empty() {
            return Err("Usage: note-propose <text>".to_owned());
        }
        if let Some(same) = self.of(&note.project).find(|n| n.text == note.text) {
            return Ok(if same.approved {
                "The user approved that note already.".to_owned()
            } else {
                "That note waits for the user already.".to_owned()
            });
        }
        self.next += 1;
        note.id = self.next;
        note.approved = false;
        self.notes.push(note);
        Ok("Proposed: the note waits for the user's approval in the project's Notes panel."
            .to_owned())
    }

    /// Apply `change` to note `id`. A change to a project's approved notes
    /// is published first: if that fails nothing changes and `Err` says why.
    pub fn change(&mut self, id: u64, change: Change, publish: Publish<'_>) -> Result<(), String> {
        let mut next = self.clone();
        let at = next.notes.iter().position(|n| n.id == id).ok_or("That note is gone.")?;
        match change {
            Change::Approve => next.notes[at].approved = true,
            Change::Edit(text) => {
                let text = text.trim();
                if text.is_empty() {
                    return Err("A note can't be empty: reject or delete it instead.".to_owned());
                }
                text.clone_into(&mut next.notes[at].text);
            }
            Change::Remove => {
                next.notes.remove(at);
            }
        }
        let project = self.notes[at].project.as_str();
        let texts = next.approved_texts(project);
        if texts != self.approved_texts(project) {
            publish(project, &texts)?;
        }
        *self = next;
        Ok(())
    }
}

/// Publish `texts` as `project`'s approved notes, or withdraw them.
pub fn publish(project: &str, texts: &[&str]) -> Result<(), String> {
    if texts.is_empty() {
        return channels::withdraw(CHANNEL, project);
    }
    let value = Value::Object(
        [(
            "notes".to_owned(),
            Value::Array(texts.iter().map(|t| Value::String((*t).to_owned())).collect()),
        )]
        .into_iter()
        .collect(),
    );
    channels::publish(CHANNEL, project, &value.to_string())
}

/// What's kept; unreadable or never saved: none.
pub fn load() -> Notes {
    kv_get(KEY)
        .and_then(|raw| Value::parse(&raw))
        .and_then(|v| Notes::from_json(&v))
        .unwrap_or_default()
}

pub fn save(notes: &Notes) {
    kv_set(KEY, Some(&notes.to_json().to_string()));
}

/// The local project `thread` belongs to (a worktree's thread is in its
/// main checkout's project).
pub fn project_of(thread: &str) -> Option<String> {
    host::projects().into_iter().find(|p| p.threads.iter().any(|t| t == thread)).map(|p| p.path)
}

/// `note-propose <text>` from `thread`, the thread that ran it, in the
/// project `project_of` says.
pub fn propose(
    notes: &mut Notes,
    thread: Option<&str>,
    args: &[String],
    project_of: impl Fn(&str) -> Option<String>,
) -> Result<String, String> {
    let Some(thread) = thread.filter(|t| !t.is_empty()) else {
        return Err("`note-propose` records a note for the project of the thread that runs it: \
                    run it from a thread of the app."
            .to_owned());
    };
    let Some(project) = project_of(thread) else {
        return Err("This thread is in no project, and a note belongs to a project: nothing \
                    was recorded."
            .to_owned());
    };
    let by = host::thread(thread).and_then(|t| t.title).unwrap_or_else(|| "New thread".to_owned());
    let note = Note {
        project,
        text: args.join(" "),
        thread: thread.to_owned(),
        by,
        provider: host::thread_provider(thread).unwrap_or_default(),
        ..Note::default()
    };
    record(notes, note, tell)
}

/// Record `note` as pending and `tell` the user of it. What to tell its
/// thread; a refused note, or one that waits already, tells the user nothing.
fn record(notes: &mut Notes, note: Note, tell: impl Fn(&Note)) -> Result<String, String> {
    let before = notes.notes.len();
    let said = notes.propose(note)?;
    if notes.notes.len() != before {
        save(notes);
        notes.notes.last().map(tell);
    }
    Ok(said)
}

/// A project's notification that notes wait: one for each project.
fn waiting_key(project: &str) -> String {
    format!("orchestrator.note:{project}")
}

/// What says that `note` waits, in its project named `name`. A click opens
/// that project's Notes panel, whatever became of the note.
fn waiting(note: &Note, name: &str) -> NotificationSpec {
    NotificationSpec {
        key: waiting_key(&note.project),
        kind: "orchestrator.note".into(),
        title: format!("A note for {name} waits for you"),
        body: Some(format!("“{}” proposed: {}", note.by, crate::phone::clip(&note.text, 160))),
        open: Some(Ref::new(crate::notes_pane::KIND, &note.project).as_string()),
        ..Default::default()
    }
}

fn tell(note: &Note) {
    let named = host::projects().into_iter().find(|p| p.path == note.project).map(|p| p.name);
    let folder = || note.project.rsplit('/').next().unwrap_or_default().to_owned();
    if let Err(err) = host::notify(&waiting(note, &named.unwrap_or_else(folder))) {
        host::log(&format!("couldn't say that a note waits: {err}"));
    }
}

/// Take back `project`'s notification once none of its notes waits.
pub fn answered(notes: &Notes, project: &str) {
    if notes.pending(project) == 0 {
        host::withdraw_notification(&waiting_key(project));
    }
}

/// Publish every project's approved notes again (at start). The failures,
/// by project.
pub fn publish_all(notes: &Notes, publish: Publish<'_>) -> Vec<(String, String)> {
    notes
        .projects()
        .into_iter()
        .filter_map(|p| publish(p, &notes.approved_texts(p)).err().map(|e| (p.to_owned(), e)))
        .collect()
}

/// The approved notes' total size, for the panel.
pub fn total(notes: &Notes, project: &str) -> String {
    let texts = notes.approved_texts(project);
    let chars: usize = texts.iter().map(|t| t.chars().count()).sum();
    let n = texts.len();
    let s = |k: usize| if k == 1 { "" } else { "s" };
    format!("{n} approved note{} · {chars} character{}", s(n), s(chars))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn note(project: &str, text: &str) -> Note {
        Note {
            project: project.into(),
            text: text.into(),
            thread: "t1".into(),
            by: "Builder".into(),
            provider: "hal.claude".into(),
            ..Note::default()
        }
    }

    #[test]
    fn the_same_text_twice_in_a_project_is_one_note_and_two_in_two_projects() {
        let mut notes = Notes::default();
        notes.propose(note("/p/a", "Use the plain version.")).unwrap();
        let said = notes.propose(note("/p/a", "  Use the plain version. ")).unwrap();
        assert!(said.contains("waits for the user already"));
        notes.propose(note("/p/b", "Use the plain version.")).unwrap();
        assert_eq!(notes.notes.len(), 2);
        assert_eq!((notes.pending("/p/a"), notes.pending("/p/b")), (1, 1));
        assert_eq!(notes.notes.iter().map(|n| n.id).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(notes.propose(note("/p/a", "  ")).unwrap_err(), "Usage: note-propose <text>");
    }

    #[test]
    fn approve_edit_and_remove_publish_the_approved_set() {
        let seen = RefCell::new(Vec::<(String, Vec<String>)>::new());
        let publish = |p: &str, t: &[&str]| {
            seen.borrow_mut().push((p.into(), t.iter().map(|s| (*s).to_owned()).collect()));
            Ok(())
        };
        let mut notes = Notes::default();
        notes.propose(note("/p", "one")).unwrap();
        notes.propose(note("/p", "two")).unwrap();
        // A pending note's edit publishes nothing.
        notes.change(2, Change::Edit(" two, edited ".into()), &publish).unwrap();
        assert!(seen.borrow().is_empty());
        notes.change(1, Change::Approve, &publish).unwrap();
        notes.change(2, Change::Approve, &publish).unwrap();
        notes.change(1, Change::Edit("one!".into()), &publish).unwrap();
        notes.change(1, Change::Remove, &publish).unwrap();
        notes.change(2, Change::Remove, &publish).unwrap();
        let seen: Vec<_> = seen.into_inner().into_iter().map(|(_, t)| t).collect();
        let want: [&[&str]; 5] =
            [&["one"], &["one", "two, edited"], &["one!", "two, edited"], &["two, edited"], &[]];
        assert_eq!(seen, want);
        assert!(notes.notes.is_empty());
    }

    #[test]
    fn a_failed_publish_changes_nothing() {
        let fail = |_: &str, _: &[&str]| Err("too much in all".to_owned());
        let mut notes = Notes::default();
        notes.propose(note("/p", "one")).unwrap();
        let before = notes.clone();
        assert_eq!(notes.change(1, Change::Approve, &fail).unwrap_err(), "too much in all");
        assert_eq!(notes, before, "still pending");
        // Rejecting a pending note publishes nothing, so it can't fail.
        notes.change(1, Change::Remove, &fail).unwrap();
        assert!(notes.notes.is_empty());
    }

    #[test]
    fn an_empty_edit_or_a_gone_note_is_refused() {
        let ok = |_: &str, _: &[&str]| Ok(());
        let mut notes = Notes::default();
        notes.propose(note("/p", "one")).unwrap();
        assert!(notes.change(1, Change::Edit(" \n ".into()), &ok).unwrap_err().contains("empty"));
        assert_eq!(notes.notes[0].text, "one");
        assert_eq!(notes.change(9, Change::Approve, &ok).unwrap_err(), "That note is gone.");
    }

    /// The row keeps who proposed it, whatever happened to the thread, and
    /// the notes read back as they were saved.
    #[test]
    fn notes_round_trip_with_who_proposed_them() {
        let mut notes = Notes::default();
        notes.propose(note("/p", "a\nmulti-line note")).unwrap();
        notes.notes[0].approved = true;
        let back = Notes::from_json(&Value::parse(&notes.to_json().to_string()).unwrap()).unwrap();
        assert_eq!(back, notes);
        assert_eq!(back.notes[0].by, "Builder");
        assert_eq!(back.projects(), BTreeSet::from(["/p"]));
        assert_eq!(total(&back, "/p"), "1 approved note · 17 characters");
        assert_eq!(total(&back, "/q"), "0 approved notes · 0 characters");
    }

    /// A proposal needs a calling thread in a project: else it says why
    /// and records nothing.
    #[test]
    fn a_proposal_needs_a_calling_thread_in_a_project() {
        let mut notes = Notes::default();
        let in_one = |_: &str| Some("/p".to_owned());
        let err = propose(&mut notes, None, &["x".into()], in_one).unwrap_err();
        assert!(err.contains("run it from a thread of the app"));
        assert!(propose(&mut notes, Some(""), &["x".into()], in_one).is_err());
        let err = propose(&mut notes, Some("t1"), &["x".into()], |_| None).unwrap_err();
        assert!(err.contains("in no project") && err.contains("nothing was recorded"));
        assert!(notes.notes.is_empty());
    }

    /// Each new note is told once, under its project's one key, with the
    /// project, who proposed it and where a click goes. A refused one, and
    /// one that waits already, are not.
    #[test]
    fn a_new_note_is_told_once_and_a_refused_one_never() {
        let told = RefCell::new(Vec::new());
        let tell = |n: &Note| told.borrow_mut().push(waiting(n, "Example app"));
        let mut notes = Notes::default();
        assert!(record(&mut notes, note("/p/a", "  "), tell).is_err());
        assert!(told.borrow().is_empty(), "refused");
        record(&mut notes, note("/p/a", "one"), tell).unwrap();
        record(&mut notes, note("/p/a", " one "), tell).unwrap();
        assert_eq!(told.borrow().len(), 1, "the same text again");
        assert_eq!(load(), notes, "saved");
        record(&mut notes, note("/p/a", "two"), tell).unwrap();
        record(&mut notes, note("/p/b", "two"), tell).unwrap();
        let told = told.into_inner();
        assert_eq!(told[0].key, told[1].key, "a later one replaces it");
        assert_ne!(told[1].key, told[2].key, "another project's");
        assert!(told[0].title.contains("Example app"));
        assert_eq!(told[0].body.as_deref(), Some("“Builder” proposed: one"));
        assert_eq!(told[0].open.as_deref(), Some("hal.orchestrator.Notes:/p/a"));
    }

    /// At start every project with approved notes is published again, once,
    /// with its approved notes only; a refusal is kept for its panel.
    #[test]
    fn approved_notes_are_published_again_at_start() {
        let mut notes = Notes::default();
        for (project, text) in [("/a", "one"), ("/b", "two"), ("/a", "three"), ("/c", "pending")] {
            notes.propose(note(project, text)).unwrap();
        }
        for n in notes.notes.iter_mut().filter(|n| n.project != "/c") {
            n.approved = true;
        }
        notes.notes[2].approved = false;
        let seen = RefCell::new(Vec::new());
        let failures = publish_all(&notes, &|p: &str, t: &[&str]| {
            seen.borrow_mut().push(format!("{p}: {}", t.join(", ")));
            if p == "/b" { Err("too much in all".to_owned()) } else { Ok(()) }
        });
        assert_eq!(seen.into_inner(), ["/a: one", "/b: two"]);
        assert_eq!(failures, [("/b".to_owned(), "too much in all".to_owned())]);
    }
}
