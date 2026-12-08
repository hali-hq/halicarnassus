//! Marks on a list's scrollbar (`host::set_list_marks`), sent only when
//! they change.
//!
//! Call [`ListMarks::start`] as each view's `render` begins and
//! [`ListMarks::set`] for its list while it renders. A render that draws no
//! list drops what the host kept, and the next `set` sends the marks again.

use std::collections::{BTreeSet, HashMap};

use crate::{ListMark, ListMarkEmphasis, host};

/// One mark: see `list-mark` in the WIT.
#[derive(Clone, PartialEq)]
pub struct Mark {
    /// Its row: an index into the list's items.
    pub row: u32,
    /// How it draws.
    pub emphasis: ListMarkEmphasis,
    /// One line, e.g. "You · Turn 3".
    pub title: String,
    /// What's there, shown as two lines at most.
    pub detail: String,
    /// When it happened (unix seconds), shown as an age.
    pub at: Option<u64>,
}

/// What each view was sent last.
#[derive(Default)]
pub struct ListMarks {
    sent: HashMap<u64, Sent>,
}

struct Sent {
    list: String,
    marks: Vec<Mark>,
    /// The render under way set them.
    set: bool,
}

impl ListMarks {
    /// View `view` starts to render. If its last render set no marks, it
    /// drew no list, so the host let go of them.
    pub fn start(&mut self, view: u64) {
        match self.sent.get_mut(&view) {
            Some(sent) if sent.set => sent.set = false,
            Some(_) => {
                self.sent.remove(&view);
            }
            None => {}
        }
    }

    /// Forget the views not in `live` (closed ones). Forgetting one still
    /// open costs a send at its next render.
    pub fn retain(&mut self, live: &BTreeSet<u64>) {
        self.sent.retain(|view, _| live.contains(view));
    }

    /// Put `marks` (sorted by row) on the scrollbar of list `list` in view
    /// `view`, which is rendering: sent unless they're what it has.
    pub fn set(&mut self, view: u64, list: &str, marks: Vec<Mark>) {
        let sent = self.sent.entry(view).or_insert_with(|| Sent {
            list: String::new(),
            marks: Vec::new(),
            set: false,
        });
        sent.set = true;
        if sent.list == list && sent.marks == marks {
            return;
        }
        let wit: Vec<ListMark> = marks
            .iter()
            .map(|m| ListMark {
                row: m.row,
                emphasis: m.emphasis,
                title: m.title.clone(),
                detail: m.detail.clone(),
                at: m.at,
            })
            .collect();
        host::set_list_marks(list, &wit);
        list.clone_into(&mut sent.list);
        sent.marks = marks;
    }
}
