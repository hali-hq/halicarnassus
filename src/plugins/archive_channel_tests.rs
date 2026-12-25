//! [`channels::ARCHIVE_CHANNEL`]: said once for each change of the archive,
//! wherever it was made, and for nothing else.

use gpui::App;

use super::{
    channels,
    registry::{apply_effects, tests::bare_app},
    runtime::Effect,
    state_changed,
};
use crate::app_state::{self, AppState, NewThread};

/// The channels marked by what `change` did to the app state.
fn marked(
    change: impl FnOnce(&mut AppState, &mut gpui::Context<AppState>),
    cx: &mut App,
) -> Vec<String> {
    app_state::get(cx).update(cx, change);
    let changes = app_state::get(cx).update(cx, |s, _| s.take_changes());
    state_changed(changes, cx);
    channels::take_marked(cx)
}

#[test]
fn archive_changes_are_told_once_and_thread_changes_are_not() {
    let app = bare_app();
    let dir = std::env::temp_dir().join(format!("hal-archive-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    app.update(|cx| {
        let mut ids = Vec::new();
        let start = |s: &mut AppState, cx: &mut gpui::Context<AppState>| {
            for _ in 0..2 {
                let thread = NewThread::default();
                let id = s.start_thread_with(dir.clone(), None, thread, cx).update(cx, |t, _| {
                    t.push_for_test(crate::thread::ItemKind::Notice {
                        text: "hi".into(),
                        error: false,
                        divider: false,
                    });
                    t.id.clone()
                });
                ids.push(id);
            }
        };
        assert!(marked(start, cx).is_empty(), "new threads");
        let told = [channels::ARCHIVE_CHANNEL.to_owned()];
        let archive = |s: &mut AppState, cx: &mut gpui::Context<AppState>| {
            s.archive_thread(&ids[0], cx).unwrap();
        };
        assert_eq!(marked(archive, cx), told);
        assert!(marked(|_, _| {}, cx).is_empty(), "said already");
        assert!(marked(|s, cx| s.select_thread(&ids[1], cx), cx).is_empty(), "another thread");
        // Deleted for good, as a phone or `hal thread delete` does.
        assert_eq!(marked(|s, cx| s.delete_thread(&ids[0], cx), cx), told);
        // Restored.
        let archive = |s: &mut AppState, cx: &mut gpui::Context<AppState>| {
            s.archive_thread(&ids[1], cx).unwrap();
        };
        assert_eq!(marked(archive, cx), told);
        let restore = |s: &mut AppState, cx: &mut gpui::Context<AppState>| {
            s.unarchive_thread(&ids[1], cx).unwrap();
        };
        assert_eq!(marked(restore, cx), told);
        // A live one deleted: not in the archive.
        assert!(marked(|s, cx| s.delete_thread(&ids[1], cx), cx).is_empty(), "a live thread");
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The archive's rows name their project, which its settings can rename.
#[test]
fn a_renamed_project_is_news_for_the_archive() {
    let app = bare_app();
    let dir = std::env::temp_dir().join(format!("hal-renamed-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    app.update(|cx| {
        app_state::get(cx).update(cx, |s, cx| {
            s.start_thread_with(dir.clone(), None, NewThread::default(), cx);
            // As before the rename: what the settings say now is another.
            s.projects[0].name = "Old name".into();
        });
        channels::take_marked(cx);
        let saved = |cx: &mut App| {
            apply_effects("hal.settings", vec![Effect::SyncProjectName(dir.clone())], cx);
            channels::take_marked(cx)
        };
        assert_eq!(saved(cx), [channels::ARCHIVE_CHANNEL]);
        assert_ne!(app_state::get(cx).read(cx).projects[0].name, "Old name");
        // Other settings saved: the name is the same.
        assert!(saved(cx).is_empty());
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A phone's counts leave out what's under a live thread of the project, so
/// they change when that thread goes, with the archive as it was.
#[test]
fn a_live_parent_deleted_or_moved_is_news_for_the_archive() {
    let app = bare_app();
    let dir = std::env::temp_dir().join(format!("hal-parents-{}", uuid::Uuid::new_v4()));
    let (from, to) = (dir.join("from"), dir.join("to"));
    std::fs::create_dir_all(from.join("inner")).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    app.update(|cx| {
        let start = |parent: Option<&str>, cx: &mut App| {
            let new = NewThread {
                parent: parent.map(|p| crate::thread::ThreadParent::Thread(p.to_owned())),
                ..NewThread::default()
            };
            app_state::get(cx).update(cx, |s, cx| {
                s.start_thread_with(from.clone(), None, new, cx).update(cx, |t, _| {
                    t.push_for_test(crate::thread::ItemKind::Notice {
                        text: "hi".into(),
                        error: false,
                        divider: false,
                    });
                    t.id.clone()
                })
            })
        };
        let parent = start(None, cx);
        let worker = start(Some(&parent), cx);
        let childless = start(None, cx);
        let told = [channels::ARCHIVE_CHANNEL.to_owned()];
        let archive = |s: &mut AppState, cx: &mut gpui::Context<AppState>| {
            s.archive_thread(&worker, cx).unwrap();
        };
        assert_eq!(marked(archive, cx), told);
        let moved = |id: &str, cx: &mut App| {
            marked(|s, cx| s.move_thread_to_folder(id, &to, cx).unwrap(), cx)
        };
        assert!(moved(&childless, cx).is_empty(), "it started nothing archived");
        assert_eq!(moved(&parent, cx), told);
        assert!(marked(|_, _| {}, cx).is_empty(), "said already");
        assert!(marked(|s, cx| s.delete_thread(&childless, cx), cx).is_empty());
        assert_eq!(marked(|s, cx| s.delete_thread(&parent, cx), cx), told);
    });
    std::fs::remove_dir_all(&dir).unwrap();
}
