//! [`proto::Request::AddProject`] and [`proto::Request::RemoveProject`]
//! end to end through `answer` (#573): `hal project add|remove`'s own
//! code runs, its refusals come back as errors, and a connection that
//! didn't ask for the feature is refused.

use std::path::{Path, PathBuf};

use hal_remote_proto::{self as proto, Request, Response};

use super::{archive::tests::Setup, devices, projects::host_path};

/// A new empty folder, as `AppState` lists it (resolved).
fn new_folder(name: &str) -> PathBuf {
    let dir = dunce::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("hal-remote-open-{name}-{}", devices::random_hex(8)));
    std::fs::create_dir(&dir).unwrap();
    dir
}

fn add(path: &Path) -> Request {
    Request::AddProject { path: path.display().to_string() }
}

fn listed(s: &Setup, path: &Path) -> bool {
    s.app.update(|cx| s.state.read(cx).projects.iter().any(|p| p.path == path))
}

#[test]
#[expect(
    clippy::significant_drop_tightening,
    reason = "the harness keeps its guard for the whole test"
)]
fn a_folder_opens_as_a_project_and_closes_again() {
    let s = Setup::new();
    let folder = new_folder("open");
    assert_eq!(s.ask(1, add(&folder)), Ok(Response::Done));
    assert!(listed(&s, &folder));
    // Again: nothing to do, and no error (`hal project add` runs twice).
    assert_eq!(s.ask(1, add(&folder)), Ok(Response::Done));
    let path = folder.display().to_string();
    assert_eq!(s.ask(1, Request::RemoveProject { path: path.clone() }), Ok(Response::Done));
    assert!(!listed(&s, &folder));
    let gone = s.ask(1, Request::RemoveProject { path }).unwrap_err();
    assert!(gone.contains("No project"), "{gone}");
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
#[expect(
    clippy::significant_drop_tightening,
    reason = "the harness keeps its guard for the whole test"
)]
fn what_isnt_a_folder_here_is_refused() {
    let s = Setup::new();
    let relative = s.ask(1, Request::AddProject { path: "src/app".into() }).unwrap_err();
    assert!(relative.contains("isn't a full path"), "{relative}");
    let missing = s.ask(1, add(Path::new("/no/such/folder/here"))).unwrap_err();
    assert!(missing.contains("/no/such/folder/here"), "{missing}");
    let dir = new_folder("file");
    let file = dir.join("notes.txt");
    std::fs::write(&file, "x").unwrap();
    let not_dir = s.ask(1, add(&file)).unwrap_err();
    assert!(not_dir.contains("isn't a folder"), "{not_dir}");
    std::fs::remove_dir_all(&dir).unwrap();
    // The app's own folder for conversations with no project.
    let scratch = crate::scratch::root();
    std::fs::create_dir_all(&scratch).unwrap();
    let own = s.ask(1, add(&scratch)).unwrap_err();
    assert!(own.contains("can't be a project"), "{own}");
    assert!(!listed(&s, &dunce::canonicalize(&scratch).unwrap()));
}

#[test]
#[expect(
    clippy::significant_drop_tightening,
    reason = "the harness keeps its guard for the whole test"
)]
fn a_connection_without_the_feature_is_refused() {
    let s = Setup::new();
    let folder = new_folder("refused");
    let refused = s.ask(2, add(&folder)).unwrap_err();
    assert!(refused.contains("Update the app"), "{refused}");
    assert!(!listed(&s, &folder));
    assert_eq!(s.ask(1, add(&folder)), Ok(Response::Done));
    let path = folder.display().to_string();
    assert!(s.ask(2, Request::RemoveProject { path }).is_err());
    assert!(listed(&s, &folder));
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_path_starting_with_a_tilde_is_in_this_computers_home() {
    // This computer's own paths, by its own rules: Windows wants a drive.
    let root = if cfg!(windows) { "C:" } else { "" };
    let full = |path: &str| PathBuf::from(format!("{root}{path}"));
    let home = full("/home/ada");
    let home = Some(home.as_path());
    assert_eq!(host_path("~", home), Ok(full("/home/ada")));
    assert_eq!(host_path(" ~/src/app ", home), Ok(full("/home/ada/src/app")));
    assert_eq!(host_path(&format!("{root}/srv/app"), home), Ok(full("/srv/app")));
    // Another user's home, or no home known: not a full path.
    assert!(host_path("~bob/app", home).is_err());
    assert!(host_path("~/app", None).is_err());
    assert!(host_path("", home).is_err());
}

#[test]
fn the_feature_and_requests_read_the_same_on_both_sides() {
    let json = serde_json::to_value(Request::AddProject { path: "~/app".into() }).unwrap();
    assert_eq!(json, serde_json::json!({"request": "add_project", "path": "~/app"}));
    let feature = serde_json::to_value(proto::Feature::Projects).unwrap();
    assert_eq!(feature, serde_json::json!("projects"));
}
