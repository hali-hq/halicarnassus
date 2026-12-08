//! Where a paired computer's key (the device id and token its pairing
//! returned) is kept: the macOS Keychain, else a file only the user can
//! read in the data folder's private `remote/` folder (Linux, Windows, and
//! test instances with `HAL_SECRETS_FILE=1`, so they never touch the user's
//! Keychain). On Windows the file is encrypted for the user with DPAPI.
//! Tests use [`Fake`].
//!
//! Keys are found by this data folder (the profile) and the server's
//! immutable id, never its name. The id and token are kept as one item, so
//! a write that fails half way can't leave one without the other.
//!
//! Every call blocks (the Keychain may even ask the user to unlock it):
//! never on the main thread.

use std::path::PathBuf;

use hal_remote_client::Secret;
use serde::{Deserialize, Serialize};

/// A paired computer's key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub device_id: String,
    pub token: Secret,
}

/// Why a key couldn't be read or written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretError {
    /// The Keychain is locked, or the user declined to let the app in: try
    /// again later, or when they ask.
    #[cfg_attr(
        all(not(target_os = "macos"), not(test)),
        expect(dead_code, reason = "only the Keychain is ever locked")
    )]
    Locked,
    Failed(String),
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecretError::Locked => {
                f.write_str("The Keychain is locked, or access to it was declined.")
            }
            SecretError::Failed(why) => f.write_str(why),
        }
    }
}

/// A store of keys, by server id.
pub trait Secrets: Send + Sync {
    /// `Ok(None)`: there's none (never kept, or deleted).
    fn load(&self, server: &str) -> Result<Option<Key>, SecretError>;
    /// Keep `key` for `server`, replacing any other.
    fn save(&self, server: &str, key: &Key) -> Result<(), SecretError>;
    /// Delete `server`'s key; fine if there's none.
    fn delete(&self, server: &str) -> Result<(), SecretError>;
}

/// The item's contents: both halves together.
#[derive(Serialize, Deserialize)]
struct Stored {
    device_id: String,
    token: String,
}

impl Stored {
    fn of(key: &Key) -> Self {
        Stored { device_id: key.device_id.clone(), token: key.token.reveal().to_owned() }
    }

    fn key(self) -> Option<Key> {
        // A device id and token are what pairing returned; empty ones
        // mean the item was damaged.
        (!self.device_id.is_empty() && !self.token.is_empty())
            .then(|| Key { device_id: self.device_id, token: Secret::new(self.token) })
    }
}

/// The store this app uses: the Keychain on the Mac (unless
/// `HAL_SECRETS_FILE` is set), the private file elsewhere.
pub fn system() -> Box<dyn Secrets> {
    let file = || Box::new(File::new(crate::remote::private_dir().join("computer-keys.json")));
    #[cfg(target_os = "macos")]
    {
        if std::env::var_os("HAL_SECRETS_FILE").is_some() {
            return file();
        }
        let profile = crate::store::data_dir().to_string_lossy().into_owned();
        Box::new(keychain::Keychain::new(profile))
    }
    #[cfg(not(target_os = "macos"))]
    file()
}

/// Keys in a JSON file only the user can read (`{server id: key}`),
/// rewritten whole through a new file renamed over it. On Windows it's
/// encrypted for the user ([`dpapi`]) before it's written.
pub struct File {
    path: PathBuf,
    /// One read-change-write at a time.
    lock: std::sync::Mutex<()>,
}

impl File {
    pub fn new(path: PathBuf) -> Self {
        File { path, lock: std::sync::Mutex::new(()) }
    }

    fn read(&self) -> Result<std::collections::BTreeMap<String, Stored>, SecretError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                #[cfg(windows)]
                let bytes = dpapi::unprotect(&bytes).map_err(|err| {
                    SecretError::Failed(format!("Couldn't decrypt the computers' keys: {err}"))
                })?;
                serde_json::from_slice(&bytes).map_err(|err| {
                    SecretError::Failed(format!("The computers' keys file is damaged: {err}"))
                })
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(err) => {
                Err(SecretError::Failed(format!("Couldn't read the computers' keys: {err}")))
            }
        }
    }

    fn change(
        &self,
        change: impl FnOnce(&mut std::collections::BTreeMap<String, Stored>),
    ) -> Result<(), SecretError> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut keys = self.read()?;
        change(&mut keys);
        let json = serde_json::to_vec(&keys).map_err(|err| SecretError::Failed(err.to_string()))?;
        #[cfg(windows)]
        let json = dpapi::protect(&json).map_err(|err| {
            SecretError::Failed(format!("Couldn't encrypt the computers' keys: {err}"))
        })?;
        crate::remote::save_private(&self.path, &json)
            .map_err(|err| SecretError::Failed(format!("Couldn't save the computers' keys: {err}")))
    }
}

impl Secrets for File {
    fn load(&self, server: &str) -> Result<Option<Key>, SecretError> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        match self.read()?.remove(server) {
            None => Ok(None),
            Some(stored) => stored.key().map(Some).ok_or_else(|| {
                SecretError::Failed("Its key in the computers' keys file is damaged.".into())
            }),
        }
    }

    fn save(&self, server: &str, key: &Key) -> Result<(), SecretError> {
        self.change(|keys| {
            keys.insert(server.to_owned(), Stored::of(key));
        })
    }

    fn delete(&self, server: &str) -> Result<(), SecretError> {
        self.change(|keys| {
            keys.remove(server);
        })
    }
}

#[cfg(windows)]
mod dpapi {
    //! The keys file's encryption on Windows: DPAPI, scoped to the user
    //! (`CryptProtectData` without `CRYPTPROTECT_LOCAL_MACHINE`), so only
    //! this Windows account can decrypt it. Never asks the user anything.

    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };

    /// `data` encrypted for this user.
    pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
        run(data, true)
    }

    /// What [`protect`] encrypted.
    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
        run(data, false)
    }

    fn run(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(data.len()).map_err(|_| "too large".to_owned())?,
            // Only read: the API takes it as `*const CRYPT_INTEGER_BLOB`.
            pbData: data.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        use std::ptr::null;
        // SAFETY: `input` points at `data`, alive for the call; the optional
        // arguments are null; `output` is a valid out pointer, filled with a
        // buffer the API allocated with `LocalAlloc` on success.
        let ok = unsafe {
            if protect {
                CryptProtectData(
                    &input,
                    null(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            }
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        if output.pbData.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: on success `output` holds `cbData` bytes at `pbData`,
        // ours until freed below.
        let out =
            unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
        // SAFETY: `pbData` came from `LocalAlloc` (the API's contract), freed once.
        unsafe { LocalFree(output.pbData.cast()) };
        Ok(out)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn round_trips_and_hides_the_text() {
            // Long enough that ciphertext can't hold it by chance.
            let token = b"sixteen-char-tok";
            let sealed = super::protect(token).unwrap();
            assert!(!sealed.windows(token.len()).any(|w| w == token));
            assert_eq!(super::unprotect(&sealed).unwrap(), token);
            assert!(super::unprotect(b"not sealed").is_err());
        }
    }
}

#[cfg(target_os = "macos")]
mod keychain {
    //! Generic password items in the user's default (login) keychain,
    //! through `SecItem*`. Service [`SERVICE`], account `<server id>
    //! <profile>`, the data a [`Stored`] as JSON.
    //!
    //! The legacy (file-based) keychain, not the data-protection one:
    //! that one needs an entitlement this app isn't signed with. The item
    //! trusts the app that made it, so the app's signature decides whether
    //! macOS asks before letting a later build read it.

    use objc2_core_foundation::{CFData, CFDictionary, CFRetained, CFString, CFType};
    use objc2_security::{
        SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate, errSecAuthFailed,
        errSecDuplicateItem, errSecInteractionNotAllowed, errSecItemNotFound, errSecSuccess,
        errSecUserCanceled, kSecAttrAccount, kSecAttrLabel, kSecAttrService, kSecClass,
        kSecClassGenericPassword, kSecMatchLimit, kSecMatchLimitOne, kSecReturnData, kSecValueData,
    };

    use super::{Key, SecretError, Secrets, Stored};

    /// The items' service, as Keychain Access lists them.
    const SERVICE: &str = "Halicarnassus computer key";

    pub struct Keychain {
        /// The data folder: keys of other profiles (another data folder,
        /// a test instance) aren't this one's.
        profile: String,
    }

    impl Keychain {
        pub fn new(profile: String) -> Self {
            Keychain { profile }
        }

        fn account(&self, server: &str) -> String {
            format!("{server} {}", self.profile)
        }

        /// The query that finds `server`'s item, plus `extra`.
        fn query(
            &self,
            server: &str,
            extra: &[(&CFString, &CFType)],
        ) -> CFRetained<CFDictionary<CFString, CFType>> {
            let service = CFString::from_str(SERVICE);
            let account = CFString::from_str(&self.account(server));
            // SAFETY: extern statics from the Security framework, initialised
            // before any code runs.
            let (class, generic, service_key, account_key) =
                unsafe { (kSecClass, kSecClassGenericPassword, kSecAttrService, kSecAttrAccount) };
            let mut keys: Vec<&CFString> = vec![class, service_key, account_key];
            let mut values: Vec<&CFType> =
                vec![generic.as_ref(), service.as_ref(), account.as_ref()];
            for (key, value) in extra {
                keys.push(key);
                values.push(value);
            }
            CFDictionary::from_slices(&keys, &values)
        }
    }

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

    impl Secrets for Keychain {
        fn load(&self, server: &str) -> Result<Option<Key>, SecretError> {
            // SAFETY: extern statics from the Security framework.
            let (limit, one, return_data) =
                unsafe { (kSecMatchLimit, kSecMatchLimitOne, kSecReturnData) };
            let yes = objc2_core_foundation::CFBoolean::new(true);
            let query = self.query(server, &[(limit, one.as_ref()), (return_data, yes.as_ref())]);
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
            // Damaged (not ours, or half written by something else): an
            // error, as the file says, not "no key".
            let damaged = || SecretError::Failed("Its key in the Keychain is damaged.".into());
            let data = result.downcast::<CFData>().map_err(|_| damaged())?;
            let stored: Stored = serde_json::from_slice(&data.to_vec()).map_err(|_| damaged())?;
            stored.key().map(Some).ok_or_else(damaged)
        }

        fn save(&self, server: &str, key: &Key) -> Result<(), SecretError> {
            let json = serde_json::to_vec(&Stored::of(key))
                .map_err(|err| SecretError::Failed(err.to_string()))?;
            let data = CFData::from_bytes(&json);
            let label = CFString::from_str(&format!("Halicarnassus: computer {server}"));
            // SAFETY: extern statics from the Security framework.
            let (value_key, label_key) = unsafe { (kSecValueData, kSecAttrLabel) };
            // One that's there already is changed in place: its data is
            // replaced in one step.
            let found = self.query(server, &[]);
            let change: CFRetained<CFDictionary<CFString, CFType>> =
                CFDictionary::from_slices(&[value_key], &[data.as_ref()]);
            // SAFETY: valid dictionaries (CFString keys, CFType values).
            let code = unsafe { SecItemUpdate(found.as_opaque(), change.as_opaque()) };
            if code != errSecItemNotFound {
                return status(code, "write to");
            }
            let add =
                self.query(server, &[(value_key, data.as_ref()), (label_key, label.as_ref())]);
            // SAFETY: a valid attributes dictionary; no result asked for.
            let code = unsafe { SecItemAdd(add.as_opaque(), std::ptr::null_mut()) };
            if code == errSecDuplicateItem {
                // Added meanwhile (another instance of this profile): change it.
                // SAFETY: as above.
                return status(
                    unsafe { SecItemUpdate(found.as_opaque(), change.as_opaque()) },
                    "write to",
                );
            }
            status(code, "write to")
        }

        fn delete(&self, server: &str) -> Result<(), SecretError> {
            let query = self.query(server, &[]);
            // SAFETY: a valid query dictionary.
            let code = unsafe { SecItemDelete(query.as_opaque()) };
            if code == errSecItemNotFound {
                return Ok(());
            }
            status(code, "delete from")
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Writes, reads and deletes a real item in the login keychain,
        /// under a profile no app uses. Ignored: it touches the user's
        /// Keychain (run it by hand: `cargo test --bin halicarnassus
        /// keychain_round_trip -- --ignored`).
        #[test]
        #[ignore = "touches the login keychain"]
        fn keychain_round_trip() {
            let chain = Keychain::new(format!("/tmp/hal-keychain-test-{}", std::process::id()));
            let server = "0123456789abcdef";
            let key = |t: &str| Key {
                device_id: "dev".into(),
                token: hal_remote_client::Secret::new(t.into()),
            };
            chain.delete(server).unwrap();
            assert_eq!(chain.load(server).unwrap(), None);
            chain.save(server, &key("one")).unwrap();
            assert_eq!(chain.load(server).unwrap(), Some(key("one")));
            chain.save(server, &key("two")).unwrap();
            assert_eq!(chain.load(server).unwrap(), Some(key("two")));
            let other = Keychain::new("/tmp/another-profile".into());
            assert_eq!(other.load(server).unwrap(), None, "keyed by profile");
            chain.delete(server).unwrap();
            assert_eq!(chain.load(server).unwrap(), None);
        }
    }
}

/// An in-memory store for tests, which can be made to fail.
#[cfg(test)]
#[derive(Default)]
pub struct Fake {
    pub keys: std::sync::Mutex<std::collections::BTreeMap<String, Key>>,
    /// What the next calls fail with, if anything.
    pub fail: std::sync::Mutex<Option<SecretError>>,
}

#[cfg(test)]
impl Fake {
    fn check(&self) -> Result<(), SecretError> {
        let fail = self.fail.lock().unwrap().clone();
        fail.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
impl Secrets for Fake {
    fn load(&self, server: &str) -> Result<Option<Key>, SecretError> {
        self.check()?;
        Ok(self.keys.lock().unwrap().get(server).cloned())
    }

    fn save(&self, server: &str, key: &Key) -> Result<(), SecretError> {
        self.check()?;
        self.keys.lock().unwrap().insert(server.to_owned(), key.clone());
        Ok(())
    }

    fn delete(&self, server: &str) -> Result<(), SecretError> {
        self.check()?;
        self.keys.lock().unwrap().remove(server);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn key(token: &str) -> Key {
        Key { device_id: "d1".into(), token: Secret::new(token.into()) }
    }

    #[cfg(unix)]
    #[test]
    fn the_file_keeps_keys_for_the_user_alone() {
        let dir = std::env::temp_dir().join(format!("hal-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = File::new(dir.join("computer-keys.json"));
        assert_eq!(store.load("a").unwrap(), None);
        store.save("a", &key("t1")).unwrap();
        store.save("b", &key("t2")).unwrap();
        assert_eq!(store.load("a").unwrap(), Some(key("t1")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let file = std::fs::metadata(dir.join("computer-keys.json")).unwrap();
            assert_eq!(file.permissions().mode() & 0o777, 0o600);
        }
        // On Windows it's encrypted: the JSON's `"token"` key isn't in it.
        #[cfg(windows)]
        assert!(
            !std::fs::read(dir.join("computer-keys.json"))
                .unwrap()
                .windows(7)
                .any(|w| w == b"\"token\"")
        );
        store.save("a", &key("t3")).unwrap();
        assert_eq!(store.load("a").unwrap(), Some(key("t3")));
        store.delete("a").unwrap();
        store.delete("a").unwrap();
        assert_eq!(store.load("a").unwrap(), None);
        assert_eq!(store.load("b").unwrap(), Some(key("t2")));
        // A damaged file is an error, not "no key": nothing is overwritten.
        std::fs::write(dir.join("computer-keys.json"), "{").unwrap();
        assert!(matches!(store.load("b"), Err(SecretError::Failed(_))));
        assert!(store.save("c", &key("t")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_half_empty_item_is_no_key() {
        assert!(Stored { device_id: String::new(), token: "t".into() }.key().is_none());
        assert!(Stored { device_id: "d".into(), token: String::new() }.key().is_none());
    }
}
