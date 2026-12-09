//! A paired computer's project folders opened and closed from here (#573):
//! offered only when it grants it, routed to it, and each failure (an older
//! computer, an offline one, a malformed folder) said rather than dropped.

use std::path::PathBuf;

use gpui::App;
use hal_remote_proto::Feature;

use crate::computers::{
    Remotes, ServerState,
    ids::qualify,
    mirror::{
        Mirror,
        tests::{A, info, project, synced},
    },
    routing::{self, Route},
};
use crate::plugins::{
    registry,
    runtime::{Effect, wit::hal::plugin::host::OperationSupport},
};

const PATH: &str = "/srv/project";

/// Server A, connected and synced, sharing `PATH`; it granted `features`.
fn app(features: &[Feature]) -> gpui::TestAppContext {
    let app = registry::tests::bare_app();
    app.update(|cx| {
        let mut mirror = Mirror::default();
        mirror.set_servers(vec![info(A, ServerState::Connected)]);
        let mut changes = synced(vec![project(PATH, &[])], Vec::new());
        changes.granted = Some(features.to_vec());
        mirror.apply(A, changes);
        cx.set_global(Remotes { mirror, ..Remotes::default() });
    });
    app
}

fn toasts(cx: &App) -> String {
    crate::plugins::notifications::describe(cx)
}

fn apply(effect: Effect, app: &gpui::TestAppContext) {
    app.update(|cx| registry::apply_effects("hal.sidebar", vec![effect], cx));
    app.run_until_parked();
}

fn folder(path: &str) -> PathBuf {
    PathBuf::from(qualify(A, path))
}

#[test]
fn opening_folders_is_offered_only_when_the_computer_grants_it() {
    for (features, offered) in [(vec![Feature::Projects], true), (vec![], false)] {
        let app = app(&features);
        app.update(|cx| {
            let support = routing::support(&qualify(A, "~"), "projects", cx);
            assert_eq!(support == OperationSupport::Supported, offered, "{features:?}");
        });
    }
    // An unknown computer: nothing to offer.
    let app = app(&[Feature::Projects]);
    app.update(|cx| {
        let other = qualify("fedcba9876543210", "~");
        assert_eq!(routing::support(&other, "projects", cx), OperationSupport::Unavailable);
    });
}

#[test]
fn another_computers_folder_goes_to_it_and_a_local_one_stays_here() {
    for effect in [Effect::AddProject(folder("~/app")), Effect::RemoveProject(folder(PATH))] {
        assert_eq!(routing::route(&effect), Route::Remote, "{effect:?}");
    }
    let local = Effect::AddProject(PathBuf::from("/Users/me/app"));
    assert_eq!(routing::route(&local), Route::Local);
    let malformed = Effect::RemoveProject(PathBuf::from("remote:nothex:/srv"));
    assert!(matches!(routing::route(&malformed), Route::Refused(_)));
}

#[test]
fn an_older_computer_says_why_it_cant() {
    let app = app(&[]);
    apply(Effect::AddProject(folder("~/app")), &app);
    app.update(|cx| assert!(toasts(cx).contains("That isn't available on"), "{}", toasts(cx)));
}

#[test]
fn a_computer_gone_offline_says_it_failed() {
    // No link to it: the request never goes, and the user hears so.
    let app = app(&[Feature::Projects]);
    apply(Effect::AddProject(folder("~/app")), &app);
    apply(Effect::RemoveProject(folder(PATH)), &app);
    app.update(|cx| {
        let said = toasts(cx);
        assert!(said.contains("Couldn't open the folder on"), "{said}");
        assert!(said.contains("Couldn't close the project on"), "{said}");
    });
}
