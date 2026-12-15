use hal_sdk::{DiskChange, unsaved::Draft};

use super::*;
use crate::tiling::unsaved::{ASKED, Phase, draft_of, has_draft, set};

const A: &str = "file:/work/a.txt";

/// Pane 3 with tabs a.txt, b.txt and a thread, showing the thread; a.txt
/// is `draft`.
fn with_draft(draft: Option<Draft>) -> Tiling {
    let mut t = Tiling::default();
    *t.root.pane_mut(3).unwrap() = tabbed(&[A, "file:/work/b.txt", "thread:x"], 2);
    set(draft.map(|d| ("/work/a.txt".to_owned(), d)).into_iter().collect());
    ASKED.with(|a| a.borrow_mut().clear());
    // As the channel says so: a.txt is kept from now on.
    t.unsaved_changed();
    t
}

fn tabs(t: &Tiling) -> Vec<String> {
    t.root.pane(3).unwrap().tab_shows().iter().map(|s| (*s).to_owned()).collect()
}

fn phase(t: &Tiling) -> Option<Phase> {
    t.unsaved.as_ref().map(|u| u.phase.clone())
}

fn asked() -> Vec<(String, String)> {
    ASKED.with(|a| a.borrow().clone())
}

fn now(draft: Option<Draft>) {
    set(draft.map(|d| ("/work/a.txt".to_owned(), d)).into_iter().collect());
}

#[test]
fn closing_the_last_tab_of_a_file_with_unsaved_changes_asks() {
    let mut t = with_draft(Some(Draft::default()));
    assert!(!t.close_tab(3, 0));
    assert_eq!(tabs(&t).len(), 3, "nothing closed");
    let card = t.unsaved.clone().unwrap();
    assert_eq!((card.pane, card.show.as_str(), card.path.as_str()), (3, A, "/work/a.txt"));
    assert_eq!(card.phase, Phase::Asking);
    // Cancel: nothing closes.
    t.unsaved_action("unsaved-cancel");
    assert_eq!((t.unsaved.clone(), tabs(&t).len()), (None, 3));
    // A file without unsaved changes closes at once.
    let mut t = with_draft(None);
    assert!(t.close_tab(3, 0));
    assert_eq!((t.unsaved.clone(), tabs(&t).len()), (None, 2));
}

#[test]
fn another_tab_on_the_file_closes_without_asking() {
    // In the same pane, at a line.
    let mut t = with_draft(Some(Draft::default()));
    let p = t.root.pane_mut(3).unwrap();
    p.add_tab(&format!("{A}:12"));
    p.switch_tab(2);
    assert_eq!(p.show, "thread:x");
    assert!(t.close_tab(3, 0));
    assert_eq!(t.unsaved, None);
    // In another workspace.
    let mut t = with_draft(Some(Draft::default()));
    t.elsewhere = vec![A.to_owned()];
    assert!(t.close_tab(3, 0));
    assert_eq!(t.unsaved, None);
    // Not a file of the same name's prefix.
    let mut t = with_draft(Some(Draft::default()));
    t.elsewhere = vec![format!("{A}x")];
    assert!(!t.close_tab(3, 0));
}

#[test]
fn closing_a_pane_with_one_tab_asks_too() {
    let mut t = Tiling::default();
    t.root.pane_mut(3).unwrap().navigate(A);
    now(Some(Draft::default()));
    assert!(!t.request_close(3));
    assert_eq!(t.unsaved.as_ref().map(|u| u.pane), Some(3));
    assert_eq!(ids(&t), [2, 3]);
}

#[test]
fn discard_closes_the_tab_once_the_changes_are_gone() {
    let mut t = with_draft(Some(Draft::default()));
    t.close_tab(3, 0);
    t.unsaved_action("unsaved-discard");
    assert_eq!(asked(), [("discard".to_owned(), "/work/a.txt".to_owned())]);
    assert_eq!(phase(&t), Some(Phase::Discarding));
    // Not yet: the viewer hasn't dropped them.
    assert!(!t.unsaved_changed());
    now(None);
    assert!(t.unsaved_changed());
    assert_eq!(t.unsaved, None);
    assert_eq!(tabs(&t), ["file:/work/b.txt", "thread:x"]);
}

#[test]
fn save_closes_the_tab_once_saved() {
    let mut t = with_draft(Some(Draft { tries: 2, ..Draft::default() }));
    t.close_tab(3, 0);
    t.unsaved_action("unsaved-save");
    assert_eq!(asked(), [("save".to_owned(), "/work/a.txt".to_owned())]);
    assert_eq!(phase(&t), Some(Phase::Saving { tries: 2 }));
    now(Some(Draft { saving: true, tries: 3, ..Draft::default() }));
    assert!(!t.unsaved_changed());
    assert_eq!(phase(&t), Some(Phase::Saving { tries: 2 }));
    now(None);
    assert!(t.unsaved_changed());
    assert_eq!(tabs(&t), ["file:/work/b.txt", "thread:x"]);
}

#[test]
fn a_failed_save_says_why_and_keeps_the_tab() {
    // An error from an earlier save doesn't count.
    let old = Draft { error: Some("old".into()), tries: 1, ..Draft::default() };
    let mut t = with_draft(Some(old));
    t.close_tab(3, 0);
    t.unsaved_action("unsaved-save");
    assert!(!t.unsaved_changed());
    assert_eq!(phase(&t), Some(Phase::Saving { tries: 1 }));
    now(Some(Draft { error: Some("read-only file".into()), tries: 2, ..Draft::default() }));
    assert!(!t.unsaved_changed());
    assert_eq!(phase(&t), Some(Phase::Failed("Couldn't save: read-only file".into())));
    assert_eq!(tabs(&t).len(), 3);
    // Changed on disk: the viewer's bar decides.
    t.unsaved_action("unsaved-save");
    now(Some(Draft { changed: Some(DiskChange::Deleted), tries: 3, ..Draft::default() }));
    t.unsaved_changed();
    let Some(Phase::Failed(why)) = phase(&t) else { panic!("{:?}", phase(&t)) };
    assert!(why.contains("deleted"), "{why}");
    // Typed into while it saved: asks again.
    t.unsaved_action("unsaved-save");
    now(Some(Draft { tries: 4, ..Draft::default() }));
    t.unsaved_changed();
    assert_eq!(phase(&t), Some(Phase::Asking));
    // Cancel always works.
    t.unsaved_action("unsaved-save");
    t.unsaved_action("unsaved-cancel");
    assert_eq!((t.unsaved.clone(), tabs(&t).len()), (None, 3));
}

#[test]
fn a_tab_edits_the_file_its_reference_names() {
    let _t = with_draft(Some(Draft::default()));
    for show in [A, "file:/work/a.txt:12", "file:/work/a.txt:12:3", "file:/work/a.txt#L4"] {
        assert!(has_draft(show), "{show}");
        assert_eq!(draft_of(show).map(|(p, _)| p).as_deref(), Some("/work/a.txt"), "{show}");
    }
    for show in ["file:/work/a.txt.bak", "file:/work/a.txt:x", "file:/work", "thread:/work/a.txt"] {
        assert!(draft_of(show).is_none(), "{show}");
        assert!(!has_draft(show), "{show}");
    }
}

#[test]
fn editing_a_preview_tab_keeps_it() {
    let mut t = Tiling::default();
    let mut next = t.next_id;
    t.root.insert(3, Pane::new(10, FILES), Axis::Horizontal, false, &mut next);
    t.next_id = next;
    now(None);
    assert_eq!(t.preview_in_tab_tree(10, A, None), Some((10, true)));
    // Edited, then saved: the tab is kept all the same.
    now(Some(Draft::default()));
    assert!(t.unsaved_changed(), "kept: saved with the tree");
    now(None);
    assert!(!t.unsaved_changed());
    let t = Tiling::from_json(&t.to_json()).unwrap();
    let mut t = t;
    // The next click opens a tab of its own.
    assert_eq!(t.preview_in_tab_tree(10, "file:/work/b.txt", Some(A)), Some((10, true)));
    assert_eq!(t.root.pane(10).unwrap().tab_shows(), [FILES, A, "file:/work/b.txt"]);
    // b.txt is the preview tab now: the next click takes its place.
    assert_eq!(
        t.preview_in_tab_tree(10, "file:/work/c.txt", Some("file:/work/b.txt")),
        Some((10, true))
    );
    assert_eq!(t.root.pane(10).unwrap().tab_shows(), [FILES, A, "file:/work/c.txt"]);
    assert!(t.kept.is_empty());
    // Edited and saved again, then closed: a later preview of it isn't kept.
    t.root.pane_mut(10).unwrap().switch_tab(0);
    now(Some(Draft::default()));
    t.unsaved_changed();
    now(None);
    t.unsaved_changed();
    let ix = t.root.pane(10).unwrap().tab_showing(A).unwrap();
    t.root.pane_mut(10).unwrap().close_tab(ix);
    assert!(t.kept.contains(A), "only the channel prunes it");
    assert_eq!(t.preview_in_tab_tree(10, A, Some("file:/work/c.txt")), Some((10, true)));
    assert_eq!(t.preview_in_tab_tree(10, "file:/work/d.txt", Some(A)), Some((10, true)));
    assert_eq!(t.root.pane(10).unwrap().tab_shows(), [FILES, "file:/work/d.txt"]);
}
