//! Where secrets are kept: the macOS Keychain, else a file only the user can
//! read in the data folder's private `remote/` folder (Linux, and test
//! instances with `HAL_SECRETS_FILE=1`, so they never touch the user's
//! Keychain). Separate from the paired computers' keys
//! (`crate::computers::secrets`): another Keychain service, another file.
//!
//! Each value is found by its scope (the owning project's folder, or `""`
//! for threads with no project) and its name. Storing only ever creates:
//! a name that's there already is left alone ([`Vault::add`] says so).
//!
//! Every call blocks (the Keychain may ask the user to unlock it): never on
//! the main thread.

use std::{collections::BTreeMap, path::PathBuf};

pub use crate::computers::secrets::SecretError;

/// A store of secrets, by scope and name.
pub trait Vault: Send + Sync {
    /// `Ok(None)`: there's none of that name in that scope.
    fn get(&self, scope: &str, name: &str) -> Result<Option<String>, SecretError>;
    /// Keep `value` under `name`, unless there's one already: `Ok(false)` then.
    fn add(&self, scope: &str, name: &str, value: &str) -> Result<bool, SecretError>;
    /// Delete it; fine if there's none.
    fn delete(&self, scope: &str, name: &str) -> Result<(), SecretError>;
    /// The names kept in `scope`, sorted. Never reads a value.
    fn names(&self, scope: &str) -> Result<Vec<String>, SecretError>;
}

/// The store this app uses: the Keychain on the Mac (unless
/// `HAL_SECRETS_FILE` is set), the private file elsewhere.
pub fn system() -> Box<dyn Vault> {
    let file = || Box::new(File::new(crate::remote::private_dir().join("secrets.json")));
    #[cfg(target_os = "macos")]
    {
        if std::env::var_os("HAL_SECRETS_FILE").is_some() {
            return file();
        }
        let profile = crate::store::data_dir().to_string_lossy().into_owned();
        Box::new(keychain::Keychain { profile })
    }
    #[cfg(not(target_os = "macos"))]
    file()
}

type Scopes = BTreeMap<String, BTreeMap<String, String>>;

/// Secrets in a JSON file only the user can read (`{scope: {name: value}}`),
/// rewritten whole through a new file renamed over it.
pub struct File {
    path: PathBuf,
    /// One read-change-write at a time.
    lock: std::sync::Mutex<()>,
}

impl File {
    pub fn new(path: PathBuf) -> Self {
        File { path, lock: std::sync::Mutex::new(()) }
    }

    fn read(&self) -> Result<Scopes, SecretError> {
        match std::fs::read(&self.path) {
            // Only the position: serde's own text quotes values, and those
            // are secrets.
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|err| {
                SecretError::Failed(format!(
                    "The secrets file is damaged at line {}, column {}.",
                    err.line(),
                    err.column()
                ))
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Scopes::new()),
            Err(err) => Err(SecretError::Failed(format!("Couldn't read the secrets file: {err}"))),
        }
    }

    fn write(&self, scopes: &Scopes) -> Result<(), SecretError> {
        let failed = |err: &dyn std::fmt::Display| {
            SecretError::Failed(format!("Couldn't save the secrets file: {err}"))
        };
        let json = serde_json::to_string(scopes).map_err(|err| failed(&err))?;
        crate::remote::save_private(&self.path, json.as_bytes()).map_err(|err| failed(&err))
    }
}

impl Vault for File {
    fn get(&self, scope: &str, name: &str) -> Result<Option<String>, SecretError> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.read()?.get(scope).and_then(|names| names.get(name)).cloned())
    }

    fn add(&self, scope: &str, name: &str, value: &str) -> Result<bool, SecretError> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut scopes = self.read()?;
        let names = scopes.entry(scope.to_owned()).or_default();
        if names.contains_key(name) {
            return Ok(false);
        }
        names.insert(name.to_owned(), value.to_owned());
        self.write(&scopes).map(|()| true)
    }

    fn delete(&self, scope: &str, name: &str) -> Result<(), SecretError> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut scopes = self.read()?;
        let Some(names) = scopes.get_mut(scope) else { return Ok(()) };
        if names.remove(name).is_none() {
            return Ok(());
        }
        if names.is_empty() {
            scopes.remove(scope);
        }
        self.write(&scopes)
    }

    fn names(&self, scope: &str) -> Result<Vec<String>, SecretError> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.read()?.get(scope).map(|names| names.keys().cloned().collect()).unwrap_or_default())
    }
}

#[cfg(target_os = "macos")]
mod keychain {
    //! Generic password items in the user's default (login) keychain, as
    //! the computers' keys are (see `crate::computers::secrets`): service
    //! `Halicarnassus secret ["<profile>","<scope>"]` (JSON, so no two
    //! profiles or projects share one), account the secret's name, data the
    //! value.

    use objc2_core_foundation::{
        CFArray, CFBoolean, CFData, CFDictionary, CFRetained, CFString, CFType,
    };
    use objc2_security::{
        SecItemAdd, SecItemCopyMatching, SecItemDelete, errSecAuthFailed, errSecDuplicateItem,
        errSecInteractionNotAllowed, errSecItemNotFound, errSecSuccess, errSecUserCanceled,
        kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword, kSecMatchLimit,
        kSecMatchLimitAll, kSecMatchLimitOne, kSecReturnAttributes, kSecReturnData, kSecValueData,
    };

    use super::{SecretError, Vault};

    pub struct Keychain {
        /// The data folder: another profile's secrets aren't this one's.
        pub profile: String,
    }

    impl Keychain {
        /// The query that finds `name` in `scope` (every name, with none),
        /// plus `extra`.
        fn query(
            &self,
            scope: &str,
            name: Option<&str>,
            extra: &[(&CFString, &CFType)],
        ) -> CFRetained<CFDictionary<CFString, CFType>> {
            let key = serde_json::to_string(&[&self.profile, scope]).unwrap_or_default();
            let service = CFString::from_str(&format!("Halicarnassus secret {key}"));
            let account = name.map(CFString::from_str);
            // SAFETY: extern statics from the Security framework, initialised
            // before any code runs.
            let (class, generic, service_key, account_key) =
                unsafe { (kSecClass, kSecClassGenericPassword, kSecAttrService, kSecAttrAccount) };
            let mut keys: Vec<&CFString> = vec![class, service_key];
            let mut values: Vec<&CFType> = vec![generic.as_ref(), service.as_ref()];
            if let Some(account) = &account {
                keys.push(account_key);
                values.push(account.as_ref());
            }
            for (key, value) in extra {
                keys.push(key);
                values.push(value);
            }
            CFDictionary::from_slices(&keys, &values)
        }
    }

    /// Fixed text: never anything of the item.
    fn status(code: i32, doing: &str) -> Result<(), SecretError> {
        match code {
            c if c == errSecSuccess => Ok(()),
            c if c == errSecInteractionNotAllowed
                || c == errSecUserCanceled
                || c == errSecAuthFailed =>
            {
                Err(SecretError::Locked)
            }
            c => Err(SecretError::Failed(format!("Couldn't {doing} the Keychain (error {c})."))),
        }
    }

    impl Vault for Keychain {
        fn get(&self, scope: &str, name: &str) -> Result<Option<String>, SecretError> {
            // SAFETY: extern statics from the Security framework.
            let (limit, one, return_data) =
                unsafe { (kSecMatchLimit, kSecMatchLimitOne, kSecReturnData) };
            let yes = CFBoolean::new(true);
            let query = self.query(
                scope,
                Some(name),
                &[(limit, one.as_ref()), (return_data, yes.as_ref())],
            );
            let mut result: *const CFType = std::ptr::null();
            // SAFETY: a valid query dictionary; `result` is a valid out
            // pointer, set to a +1 reference (released below) on success.
            let code = unsafe { SecItemCopyMatching(query.as_opaque(), &raw mut result) };
            if code == errSecItemNotFound {
                return Ok(None);
            }
            status(code, "read from")?;
            let Some(result) = std::ptr::NonNull::new(result.cast_mut()) else { return Ok(None) };
            // SAFETY: a non-null object `SecItemCopyMatching` returned, owned
            // by us (the "Copy" rule): released when this drops.
            let result: CFRetained<CFType> = unsafe { CFRetained::from_raw(result) };
            let damaged = || SecretError::Failed("The secret in the Keychain is damaged.".into());
            let data = result.downcast::<CFData>().map_err(|_| damaged())?;
            String::from_utf8(data.to_vec()).map(Some).map_err(|_| damaged())
        }

        fn add(&self, scope: &str, name: &str, value: &str) -> Result<bool, SecretError> {
            let data = CFData::from_bytes(value.as_bytes());
            // SAFETY: an extern static from the Security framework.
            let value_key = unsafe { kSecValueData };
            let add = self.query(scope, Some(name), &[(value_key, data.as_ref())]);
            // SAFETY: a valid attributes dictionary; no result asked for.
            let code = unsafe { SecItemAdd(add.as_opaque(), std::ptr::null_mut()) };
            if code == errSecDuplicateItem {
                return Ok(false);
            }
            status(code, "write to").map(|()| true)
        }

        fn delete(&self, scope: &str, name: &str) -> Result<(), SecretError> {
            let query = self.query(scope, Some(name), &[]);
            // SAFETY: a valid query dictionary.
            let code = unsafe { SecItemDelete(query.as_opaque()) };
            if code == errSecItemNotFound {
                return Ok(());
            }
            status(code, "delete from")
        }

        fn names(&self, scope: &str) -> Result<Vec<String>, SecretError> {
            // The items' attributes only: reading them never asks for the
            // values (nor for the user's permission).
            // SAFETY: extern statics from the Security framework.
            let (limit, all, attributes, account_key) = unsafe {
                (kSecMatchLimit, kSecMatchLimitAll, kSecReturnAttributes, kSecAttrAccount)
            };
            let yes = CFBoolean::new(true);
            let query =
                self.query(scope, None, &[(limit, all.as_ref()), (attributes, yes.as_ref())]);
            let mut result: *const CFType = std::ptr::null();
            // SAFETY: a valid query dictionary; `result` is a valid out
            // pointer, set to a +1 reference (released below) on success.
            let code = unsafe { SecItemCopyMatching(query.as_opaque(), &raw mut result) };
            if code == errSecItemNotFound {
                return Ok(Vec::new());
            }
            status(code, "read from")?;
            let Some(result) = std::ptr::NonNull::new(result.cast_mut()) else {
                return Ok(Vec::new());
            };
            // SAFETY: a non-null object `SecItemCopyMatching` returned, owned
            // by us (the "Copy" rule): released when this drops.
            let result: CFRetained<CFType> = unsafe { CFRetained::from_raw(result) };
            let list = result.downcast::<CFArray>().map_err(|_| {
                SecretError::Failed("The Keychain's list of secrets is damaged.".into())
            })?;
            // SAFETY: with `kSecReturnAttributes` and `kSecMatchLimitAll`,
            // the Security framework returns an array of attribute
            // dictionaries keyed by `CFString`s.
            let list: CFRetained<CFArray<CFDictionary<CFString, CFType>>> =
                unsafe { CFRetained::cast_unchecked(list) };
            let mut names: Vec<String> = (&*list)
                .into_iter()
                .filter_map(|item| {
                    Some(item.get(account_key)?.downcast::<CFString>().ok()?.to_string())
                })
                .collect();
            names.sort();
            Ok(names)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_keeps_each_projects_secrets_for_the_user_alone() {
        let dir = std::env::temp_dir().join(format!("hal-secrets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = File::new(dir.join("secrets.json"));
        assert_eq!(store.get("/a", "TOKEN").unwrap(), None);
        assert!(store.add("/a", "TOKEN", "one\n two ").unwrap());
        // Create only: a second add leaves the first value.
        assert!(!store.add("/a", "TOKEN", "other").unwrap());
        assert_eq!(store.get("/a", "TOKEN").unwrap().as_deref(), Some("one\n two "));
        assert_eq!(store.get("/b", "TOKEN").unwrap(), None, "per project");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.join("secrets.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(store.add("/a", "A_KEY", "x").unwrap());
        assert!(store.add("/b", "OTHER", "y").unwrap());
        assert_eq!(store.names("/a").unwrap(), ["A_KEY", "TOKEN"], "sorted, this project's only");
        assert!(store.names("/c").unwrap().is_empty());
        store.delete("/a", "A_KEY").unwrap();
        store.delete("/a", "TOKEN").unwrap();
        store.delete("/a", "TOKEN").unwrap();
        assert!(store.names("/a").unwrap().is_empty());
        assert_eq!(store.get("/a", "TOKEN").unwrap(), None);
        assert!(store.add("/a", "TOKEN", "three").unwrap());
        // A damaged file is an error, not "none", and isn't overwritten.
        std::fs::write(dir.join("secrets.json"), "{").unwrap();
        let Err(SecretError::Failed(why)) = store.get("/a", "TOKEN") else {
            panic!("not an error")
        };
        assert!(why.contains("damaged") && why.contains("line 1"), "says where: {why}");
        // A value of the wrong shape is never quoted back.
        for (text, value) in
            [(r#"{"/a":"hunter2-sentinel"}"#, "hunter2"), (r#"{"/a":{"PIN":7341}}"#, "7341")]
        {
            std::fs::write(dir.join("secrets.json"), text).unwrap();
            let Err(SecretError::Failed(why)) = store.get("/a", "PIN") else {
                panic!("not an error")
            };
            assert!(why.contains("damaged") && !why.contains(value), "{why}");
        }
        assert!(store.add("/a", "X", "y").is_err());
        assert!(store.names("/a").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
