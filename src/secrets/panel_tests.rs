//! The Secrets panel's host side: a project's names on
//! [`super::NAMES_CHANNEL`], and deleting one.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use gpui::TestAppContext;

use super::store::{File, SecretError, Vault};

/// The file store, whose deletes and reads fail while `broken` is set.
struct Flaky {
    file: File,
    broken: AtomicBool,
}

impl Flaky {
    fn check(&self) -> Result<(), SecretError> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(SecretError::Failed("The store is unavailable.".into()));
        }
        Ok(())
    }
}

impl Vault for Flaky {
    fn get(&self, scope: &str, name: &str) -> Result<Option<String>, SecretError> {
        self.file.get(scope, name)
    }
    fn add(&self, scope: &str, name: &str, value: &str) -> Result<bool, SecretError> {
        self.file.add(scope, name, value)
    }
    fn delete(&self, scope: &str, name: &str) -> Result<(), SecretError> {
        self.check()?;
        self.file.delete(scope, name)
    }
    fn names(&self, scope: &str) -> Result<Vec<String>, SecretError> {
        self.check()?;
        self.file.names(scope)
    }
}

struct Setup {
    app: TestAppContext,
    vault: Arc<Flaky>,
    dir: std::path::PathBuf,
}

impl Setup {
    fn new(name: &str) -> Self {
        let app = TestAppContext::single();
        app.executor().allow_parking();
        let dir = std::env::temp_dir().join(format!("hal-secrets-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = File::new(dir.join("secrets.json"));
        let vault = Arc::new(Flaky { file, broken: AtomicBool::new(false) });
        app.update(|cx| super::use_vault(vault.clone(), cx));
        Setup { app, vault, dir }
    }

    fn run(&self, f: impl AsyncFnOnce(&mut gpui::AsyncApp) + 'static) {
        let (done, finished) = std::sync::mpsc::channel();
        self.app
            .spawn(move |mut cx| async move {
                f(&mut cx).await;
                let _ = done.send(());
            })
            .detach();
        for _ in 0..500 {
            self.app.run_until_parked();
            if finished.try_recv().is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("not done")
    }

    fn list(&self, scope: &str) {
        let scope = scope.to_owned();
        self.run(async move |cx| super::list(scope, None, cx).await);
    }

    fn delete(&self, scope: &str, name: &str) {
        let (scope, name) = (scope.to_owned(), name.to_owned());
        self.run(async move |cx| super::delete(scope, name, cx).await);
    }

    /// What the panel reads for `scope`.
    fn shown(&self, scope: &str) -> Option<serde_json::Value> {
        self.app.update(|cx| {
            crate::plugins::channels::published(super::NAMES_CHANNEL, None, cx)
                .into_iter()
                .find(|v| v.plugin == "hal.host" && v.key == scope)
                .map(|v| {
                    let mut value: serde_json::Value = serde_json::from_str(&v.value).unwrap();
                    assert!(value["revision"].is_u64());
                    value.as_object_mut().unwrap().remove("revision");
                    value
                })
        })
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_project_lists_its_own_names_only() {
    let s = Setup::new("list");
    s.list("/a");
    assert_eq!(s.shown("/a").unwrap(), serde_json::json!({ "names": [], "error": null }));
    for (scope, name) in [("/a", "TOKEN"), ("/a", "API_KEY"), ("/b", "OTHER"), ("", "LOOSE")] {
        s.vault.add(scope, name, "s3ntinel").unwrap();
    }
    s.list("/a");
    s.list("");
    assert_eq!(s.shown("/a").unwrap()["names"], serde_json::json!(["API_KEY", "TOKEN"]));
    assert_eq!(s.shown("").unwrap()["names"], serde_json::json!(["LOOSE"]));
    assert_eq!(s.shown("/b"), None, "nobody asked for it");
    let all = s.app.update(|cx| {
        crate::plugins::channels::published(super::NAMES_CHANNEL, None, cx)
            .into_iter()
            .map(|v| v.value)
            .collect::<String>()
    });
    assert!(!all.contains("s3ntinel"), "never a value");
}

#[test]
fn a_deleted_name_goes_and_get_says_its_missing() {
    let s = Setup::new("delete");
    s.vault.add("/a", "TOKEN", "s3ntinel").unwrap();
    s.vault.add("/a", "OTHER", "x").unwrap();
    s.list("/a");
    s.delete("/a", "TOKEN");
    assert_eq!(s.shown("/a").unwrap(), serde_json::json!({ "names": ["OTHER"], "error": null }));
    assert_eq!(s.vault.get("/a", "TOKEN").unwrap(), None);
    // Deleted elsewhere meanwhile: no error, the list is fresh.
    s.vault.delete("/a", "OTHER").unwrap();
    s.delete("/a", "OTHER");
    assert_eq!(s.shown("/a").unwrap(), serde_json::json!({ "names": [], "error": null }));
}

#[test]
fn a_delete_that_fails_keeps_the_name_and_says_why() {
    let s = Setup::new("fail");
    s.vault.add("/a", "TOKEN", "s3ntinel").unwrap();
    s.list("/a");
    s.vault.broken.store(true, Ordering::SeqCst);
    s.delete("/a", "TOKEN");
    let revision = |s: &Setup| {
        s.app.update(|cx| crate::plugins::channels::published(super::NAMES_CHANNEL, None, cx))[0]
            .value
            .clone()
    };
    let first = revision(&s);
    // The same failure again is news all the same: the panel stops waiting.
    s.delete("/a", "TOKEN");
    assert_ne!(revision(&s), first);
    let shown = s.shown("/a").unwrap();
    assert_eq!(shown["names"], serde_json::json!(["TOKEN"]), "the row stays");
    assert_eq!(shown["error"], "Couldn't delete TOKEN: The store is unavailable.");
    assert_eq!(s.vault.file.get("/a", "TOKEN").unwrap().as_deref(), Some("s3ntinel"));
    // Fixed again: the next delete goes through and clears the error.
    s.vault.broken.store(false, Ordering::SeqCst);
    s.delete("/a", "TOKEN");
    assert_eq!(s.shown("/a").unwrap(), serde_json::json!({ "names": [], "error": null }));
}
