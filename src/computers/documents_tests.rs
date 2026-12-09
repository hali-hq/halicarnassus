use super::*;

const S: &str = "0123456789abcdef";

/// A folder of its own for test `name`, empty.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hal-documents-{}-{name}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    dir
}

#[test]
fn handles_name_a_server_and_ref_and_only_documents_are_handles() {
    let h = handle(S, &proto::ImageRef("d:00ab".into()));
    assert_eq!(h, format!("remote:{S}:document/d:00ab"));
    assert_eq!(parse(&h), Some((S, "d:00ab")));
    assert!(is_handle(&h));
    // A picture's handle, a thread, a local path: not documents.
    let picture = super::super::images::handle(S, "t1", &proto::ImageRef("f:1".into()));
    assert!(!is_handle(&picture));
    assert!(!is_handle(&qualify(S, "t1")));
    assert!(!is_handle("/tmp/a.pdf"));
    assert!(!is_handle(&format!("remote:{S}:document/")));
    assert!(crate::computers::ids::refuse_path(&h).is_err());
}

#[test]
fn a_document_that_came_is_written_and_what_didnt_says_why() {
    use base64::Engine as _;
    let dir = scratch("save");
    let encode = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let pdf = Ok(Response::Document { data_base64: encode(b"%PDF-1.4 test") });
    let file = save(pdf, &dir).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"%PDF-1.4 test");
    // Offline, or the computer refused (a ref it never sent).
    let offline = save(Err(Error::Disconnected), &dir).unwrap_err();
    assert_eq!(offline, "That computer isn't connected.");
    let refused = save(Err(Error::Host { reason: "No such document.".into() }), &dir).unwrap_err();
    assert!(refused.contains("No such document."), "{refused}");
    // Too big, broken, or not a document at all: nothing written.
    let most = usize::try_from(proto::MAX_DOCUMENT_BYTES / 3 * 4 + 8).unwrap();
    let huge = Ok(Response::Document { data_base64: "A".repeat(most) });
    assert!(save(huge, &dir).unwrap_err().contains("too big"));
    let broken = Ok(Response::Document { data_base64: "not base64!".into() });
    assert!(save(broken, &dir).is_err());
    assert!(save(Ok(Response::Done), &dir).is_err());
    assert_eq!(file, dir.join(FILE));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn closing_the_page_removes_its_file() {
    let dir = scratch("close");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("d-1.pdf"), b"%PDF").unwrap();
    let page = u32::MAX - 7;
    SAVED.lock().unwrap().insert(page, dir.clone());
    closed(page).expect("its folder").join().unwrap();
    assert!(!dir.exists());
    // Closed again, or a page that never had one: nothing to do.
    assert!(closed(page).is_none());
}

#[test]
fn a_document_that_came_after_its_page_closed_goes_at_once() {
    let dir = scratch("late");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(FILE), b"%PDF").unwrap();
    let page = u32::MAX - 8;
    keep(page, dir.clone(), false).expect("removed").join().unwrap();
    assert!(!dir.exists());
    assert!(closed(page).is_none(), "nothing kept for it");
    // Still open: kept until the page closes.
    std::fs::create_dir_all(&dir).unwrap();
    assert!(keep(page, dir.clone(), true).is_none());
    assert!(dir.exists());
    closed(page).expect("its folder").join().unwrap();
    assert!(!dir.exists());
}

#[test]
fn a_sweep_removes_what_an_earlier_run_left() {
    let base = scratch("sweep");
    std::fs::create_dir_all(base.join("12")).unwrap();
    std::fs::write(base.join("12").join(FILE), b"%PDF").unwrap();
    sweep(&base);
    assert!(!base.exists());
    // Nothing there: nothing to do.
    sweep(&base);
}
