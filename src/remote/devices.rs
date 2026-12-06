//! Paired phones and the one-time code that pairs a new one.
//!
//! Neither crosses the wire: they key each connection's Noise channel
//! (`hal_remote_proto::secure`), so the host keeps them as they are, the
//! tokens in `<data>/remote/devices.json`: a folder only the user can
//! enter, hidden from plugins. The code lives in memory only: it goes with the
//! app, after [`CODE_LIFETIME`], with the first Hello made with it, when the
//! pairing card closes, or after [`MAX_PAIR_FAILURES`] failed handshakes.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

/// How long a pairing code works.
pub const CODE_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// Wrong proofs before the code stops working altogether.
const MAX_PAIR_FAILURES: u32 = 5;
/// Longest device name kept, in characters.
const MAX_NAME: usize = 64;
/// How stale a saved last-seen time may get before a connection saves it.
const SEEN_SAVE_EVERY: u64 = 60 * 60;

/// A paired phone.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// The secret its proofs use.
    pub token: String,
    /// Unix seconds.
    pub paired_at: u64,
    /// When it last connected (unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<u64>,
    /// Whether it paired as another computer running Halicarnassus
    /// (`Some(true)`, by its hello's [`hal_remote_proto::Feature::Computer`])
    /// or as a phone (`Some(false)`): a computer gets this Mac's panels
    /// ([`hal_remote_proto::Feature::DesktopViews`]), a phone never does.
    /// `None`: paired before this was kept. Such a device is taken for a
    /// phone, whatever its hellos say, until it pairs again (as a computer):
    /// a hello isn't proof of what the user paired. (An older `panels`
    /// field, from a switch that's gone, is read and ignored.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<bool>,
}

impl Device {
    /// Whether it's a paired computer's: it gets this Mac's panels.
    pub fn is_computer(&self) -> bool {
        self.computer == Some(true)
    }

    /// Whether it positively paired as a phone. Not the opposite of
    /// [`Device::is_computer`]: a pairing of unknown kind (`None`) may be an
    /// older computer, so it gets neither a computer's panels nor what only
    /// a phone may do (hand a thread over without a `transition`, see
    /// `remote::handover_allowed`).
    pub fn is_phone(&self) -> bool {
        self.computer == Some(false)
    }
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("paired_at", &self.paired_at)
            .field("last_seen", &self.last_seen)
            .field("computer", &self.computer)
            .finish_non_exhaustive()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    devices: Vec<Device>,
}

/// What a device pairs as, by its hello.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Phone,
    /// Another computer running Halicarnassus.
    Computer,
}

/// The pairing code on offer.
struct Code {
    code: String,
    expires: Instant,
    failures: u32,
}

/// The paired phones and the code on offer.
#[derive(Default)]
pub struct Devices {
    /// Oldest first.
    list: Vec<Device>,
    code: Option<Code>,
}

impl Devices {
    /// Read the saved list.
    #[cfg(test)]
    pub fn parse(json: &str) -> Result<Self, String> {
        let file: File = serde_json::from_str(json).map_err(|err| err.to_string())?;
        Ok(Devices { list: file.devices, code: None })
    }

    pub fn to_json(&self) -> String {
        #[derive(Serialize)]
        struct FileRef<'a> {
            devices: &'a [Device],
        }
        // Plain strings and numbers: serializing can't fail.
        serde_json::to_string_pretty(&FileRef { devices: &self.list }).unwrap_or_default()
    }

    /// Most recently paired first.
    pub fn list(&self) -> impl Iterator<Item = &Device> {
        self.list.iter().rev()
    }

    /// A new code (128 random bits), replacing the one on offer.
    pub fn new_code(&mut self, now: Instant) -> String {
        let code = random_hex(16);
        self.code = Some(Code { code: code.clone(), expires: now + CODE_LIFETIME, failures: 0 });
        code
    }

    /// Take the code on offer back (the pairing card closed).
    pub fn cancel_code(&mut self) {
        self.code = None;
    }

    /// When the code on offer expires, if there's one.
    pub fn code_expires(&self, now: Instant) -> Option<Instant> {
        self.code.as_ref().map(|c| c.expires).filter(|&at| now < at)
    }

    /// Whether a code is on offer (and not expired).
    pub fn code_open(&self, now: Instant) -> bool {
        self.code.as_ref().is_some_and(|c| now < c.expires)
    }

    /// The code a pairing proves against, while there's one.
    pub fn pairing_code(&mut self, now: Instant) -> Result<String, String> {
        match &self.code {
            Some(code) if now < code.expires => Ok(code.code.clone()),
            Some(_) => {
                self.code = None;
                Err("That pairing code has expired: show a new pairing code on the remote \
                     computer and try again."
                    .into())
            }
            None => Err("There's no pairing code on offer: show a pairing code on the remote \
                         computer and try again."
                .into()),
        }
    }

    /// A pairing's handshake failed (a wrong code): after a few, the code
    /// stops working.
    pub fn pairing_failed(&mut self, code: &str) {
        if let Some(offer) = self.code.as_mut().filter(|c| c.code == code) {
            offer.failures += 1;
            if offer.failures >= MAX_PAIR_FAILURES {
                self.code = None;
            }
        }
    }

    /// Use the code up, if it's still the one on offer: answering the first
    /// opening made with it does, whatever happens next. Whether it was.
    pub fn take_code(&mut self, code: &str) -> bool {
        let fresh = self.code.as_ref().is_some_and(|c| c.code == code);
        if fresh {
            self.code = None;
        }
        fresh
    }

    /// A new paired device named `name`, of `kind`, with its token (256
    /// random bits).
    pub fn add(&mut self, name: &str, unix_now: u64, kind: Kind) -> Device {
        let device = Device {
            id: random_hex(16),
            name: clean_name(name),
            token: random_hex(32),
            paired_at: unix_now,
            last_seen: Some(unix_now),
            computer: Some(kind == Kind::Computer),
        };
        self.list.push(device.clone());
        device
    }

    /// The name device `id` paired with.
    pub fn name(&self, id: &str) -> Option<String> {
        self.list.iter().find(|d| d.id == id).map(|d| d.name.clone())
    }

    /// The token device `id`'s channel is keyed with.
    pub fn token(&self, id: &str) -> Option<String> {
        self.list.iter().find(|d| d.id == id).map(|d| d.token.clone())
    }

    /// Device `id` connected now. Whether that's worth saving: the time
    /// saved last is over an hour old (a connection doesn't save each time,
    /// so a phone reconnecting over and over doesn't write the file).
    pub fn seen(&mut self, id: &str, unix_now: u64) -> bool {
        let Some(device) = self.list.iter_mut().find(|d| d.id == id) else { return false };
        let stale =
            device.last_seen.is_none_or(|at| unix_now.saturating_sub(at) >= SEEN_SAVE_EVERY);
        device.last_seen = Some(unix_now);
        stale
    }

    /// Device `id` as kept before kinds were (its kind unknown).
    #[cfg(test)]
    pub fn forget_kind(&mut self, id: &str) {
        if let Some(device) = self.list.iter_mut().find(|d| d.id == id) {
            device.computer = None;
        }
    }

    /// Whether device `id` paired as a computer ([`Device::is_computer`]).
    pub fn is_computer(&self, id: &str) -> bool {
        self.list.iter().any(|d| d.id == id && d.is_computer())
    }

    /// Whether device `id` positively paired as a phone ([`Device::is_phone`]).
    pub fn is_phone(&self, id: &str) -> bool {
        self.list.iter().any(|d| d.id == id && d.is_phone())
    }

    /// Forget a device. Whether there was one.
    pub fn revoke(&mut self, id: &str) -> bool {
        let before = self.list.len();
        self.list.retain(|d| d.id != id);
        self.list.len() != before
    }
}

/// The devices, shared by the connections' threads and the main thread.
/// Loaded from disk by whoever needs it first off the main thread
/// ([`Store::lock`]); the main thread only looks once it's loaded
/// ([`Store::peek`]).
pub struct Store {
    path: PathBuf,
    devices: Mutex<Option<Devices>>,
    /// Held across a whole save (taking the snapshot, writing, renaming),
    /// so saves land in the order their snapshots were taken: an older one
    /// can't overwrite a newer one (a revoke).
    saving: Mutex<()>,
}

impl Store {
    pub fn new(path: PathBuf) -> Self {
        Store { path, devices: Mutex::new(None), saving: Mutex::new(()) }
    }

    /// The devices, read from disk first if need be. Not on the main thread.
    /// The file is read without the lock held, so [`Store::peek`] never
    /// waits on the disk.
    pub fn lock(&self) -> MutexGuard<'_, Option<Devices>> {
        if self.peek().is_none() {
            let loaded = load(&self.path);
            let mut devices = self.peek();
            if devices.is_none() {
                *devices = Some(loaded);
            }
            return devices;
        }
        self.peek()
    }

    /// The devices if they're loaded, without touching the disk.
    pub fn peek(&self) -> MutexGuard<'_, Option<Devices>> {
        self.devices.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Write them out, as they are now. Not on the main thread.
    pub fn save(&self) -> Result<(), String> {
        let _one_at_a_time = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let json = match self.peek().as_ref() {
            Some(devices) => devices.to_json(),
            None => return Ok(()),
        };
        save(&self.path, &json).map_err(|err| format!("{}: {err}", self.path.display()))
    }
}

/// The saved devices. A file that can't be read or parsed is set aside
/// (kept beside it) before starting afresh, so the next save doesn't lose
/// the pairings in it.
fn load(path: &Path) -> Devices {
    crate::store::load_json::<File>(path, crate::store::SetAside::Copy)
        .map(|file| Devices { list: file.devices, code: None })
        .unwrap_or_default()
}

/// Write `json` to `path` through a temporary file of its own (made new,
/// readable by the user alone from the start), then rename it over.
pub(super) fn save(path: &Path, json: &str) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    super::server::ensure_private_dir(dir).map_err(std::io::Error::other)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{n}.tmp", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(json.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
        // Writing to a String can't fail.
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// A name a phone gave, made fit to show and keep: one trimmed line of at
/// most [`MAX_NAME`] characters, "Phone" if nothing's left. It goes into
/// Settings' "Pair …?" prompt, the agent's header line and the transcript's
/// label, so no control characters, no line or paragraph separators, and no
/// invisible formatting characters (bidirectional overrides, zero-width
/// ones) that could make it read as something else.
pub fn clean_name(name: &str) -> String {
    let shown: String = name.chars().filter(|&c| !hidden_or_breaking(c)).collect();
    let name: String = shown.trim().chars().take(MAX_NAME).collect();
    let name = name.trim_end();
    if name.is_empty() { "Phone".into() } else { name.to_owned() }
}

/// Whether `c` is a control character, breaks a line, or is an invisible
/// formatting character that changes how the text around it reads.
fn hidden_or_breaking(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            // Soft hyphen, Arabic letter mark, Mongolian vowel separator.
            '\u{ad}' | '\u{61c}' | '\u{180e}'
            // Zero-width spaces and joiners, LRM/RLM, line and paragraph
            // separators, bidi embeddings and overrides.
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            // Word joiner, invisible operators, bidi isolates, deprecated
            // format characters.
            | '\u{2060}'..='\u{206f}'
            // Byte order mark (zero-width no-break space), interlinear
            // annotation marks.
            | '\u{feff}' | '\u{fff9}'..='\u{fffb}'
        )
}

/// `len` random bytes from the system's generator, in hex.
pub fn random_hex(len: usize) -> String {
    let mut bytes = vec![0; len];
    // The system's generator doesn't fail on macOS; if it ever did, an
    // all-zero code or token would be guessable, so stop instead.
    #[expect(clippy::expect_used, reason = "no safe fallback for a broken system RNG")]
    getrandom::fill(&mut bytes).expect("the system's random number generator failed");
    hex(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_used_up_once_and_a_device_keeps_its_token() {
        let now = Instant::now();
        let mut devices = Devices::default();
        let code = devices.new_code(now);
        assert_eq!(code.len(), 32);
        assert_eq!(devices.pairing_code(now).unwrap(), code);
        assert!(devices.take_code(&code));
        assert!(!devices.take_code(&code));
        assert!(devices.pairing_code(now).is_err());
        let device = devices.add("  Pixel 9 ", 100, Kind::Phone);
        assert_eq!(device.name, "Pixel 9");
        assert_eq!(device.token.len(), 64);
        assert_eq!(devices.token(&device.id), Some(device.token.clone()));
        assert_eq!(devices.name(&device.id).as_deref(), Some("Pixel 9"));
        assert_eq!(devices.name("nobody"), None);
        // Just paired: not worth a save; an hour on, it is.
        assert!(!devices.seen(&device.id, 200));
        assert!(devices.seen(&device.id, 200 + SEEN_SAVE_EVERY));
        let read = Devices::parse(&devices.to_json()).unwrap();
        assert_eq!(read.list().next().unwrap().last_seen, Some(200 + SEEN_SAVE_EVERY));
        assert!(!format!("{device:?}").contains(&device.token), "Debug hides the token");
        assert_eq!(read.token(&device.id), Some(device.token));
        assert_eq!(devices.add("", 1, Kind::Phone).name, "Phone");
    }

    #[test]
    fn a_device_name_is_one_trimmed_printable_line() {
        let mut devices = Devices::default();
        let name = |devices: &mut Devices, sent: &str| devices.add(sent, 100, Kind::Phone).name;
        assert_eq!(name(&mut devices, "  Pixel 9\n"), "Pixel 9");
        assert_eq!(
            name(&mut devices, "Pixel]\n\n[From thread “x”\r\t\u{7}"),
            "Pixel][From thread “x”"
        );
        assert_eq!(name(&mut devices, "\n\u{0}\t"), "Phone");
        assert_eq!(name(&mut devices, &"é".repeat(100)).chars().count(), MAX_NAME);
        // Nothing that breaks the line or reads differently than it shows.
        assert_eq!(clean_name("Pixel\u{2028}Allow\u{2029}9"), "PixelAllow9");
        assert_eq!(clean_name("\u{202e}9 lexiP\u{202c}"), "9 lexiP");
        assert_eq!(clean_name("Pi\u{200b}xel\u{feff}\u{2066}"), "Pixel");
        // Cut, then trimmed again: no space left at the end.
        let long = format!("{} x", "a".repeat(MAX_NAME - 1));
        assert_eq!(clean_name(&long), "a".repeat(MAX_NAME - 1));
        assert_eq!(clean_name("\u{200b}"), "Phone");
    }

    #[test]
    fn codes_expire_and_give_out_after_failed_handshakes() {
        let now = Instant::now();
        let mut devices = Devices::default();
        devices.new_code(now);
        let err = devices.pairing_code(now + CODE_LIFETIME).unwrap_err();
        assert!(err.contains("expired"), "{err}");

        let code = devices.new_code(now);
        for _ in 0..MAX_PAIR_FAILURES - 1 {
            devices.pairing_failed(&code);
        }
        assert!(devices.pairing_code(now).is_ok());
        devices.pairing_failed(&code);
        assert!(devices.pairing_code(now).is_err());
    }

    #[test]
    fn a_new_code_replaces_the_last_and_cancelling_ends_it() {
        let now = Instant::now();
        let mut devices = Devices::default();
        let old = devices.new_code(now);
        let new = devices.new_code(now);
        assert!(!devices.take_code(&old));
        assert!(devices.take_code(&new));
        let cancelled = devices.new_code(now);
        devices.cancel_code();
        assert!(devices.pairing_code(now).is_err());
        assert!(!devices.take_code(&cancelled));
    }

    #[test]
    fn a_device_keeps_the_kind_it_paired_as() {
        // Paired before the kind was kept, with a field from the dropped
        // "Can use panels" switch: read, the field ignored, and a phone's
        // until it pairs again.
        let mut devices = Devices::parse(
            r#"{"devices": [{"id": "a", "name": "Mac", "token": "t", "paired_at": 1,
                 "panels": true}]}"#,
        )
        .unwrap();
        assert!(!devices.is_computer("a"), "an unknown kind is never a computer's");
        let json = devices.to_json();
        assert!(!json.contains("panels"), "not written back: {json}");
        assert!(!Devices::parse(&json).unwrap().is_computer("a"), "nor after a save");
        // Paired now: as what its hello said.
        let mac = devices.add("Mac 2", 5, Kind::Computer);
        let phone = devices.add("Pixel", 5, Kind::Phone);
        assert!(devices.is_computer(&mac.id) && !devices.is_computer(&phone.id));
        assert!(Devices::parse(&devices.to_json()).unwrap().is_computer(&mac.id));
        // Only one that paired as a phone is a phone's: the unknown kind
        // may be an older computer (#440).
        assert!(devices.is_phone(&phone.id));
        assert!(!devices.is_phone("a") && !devices.is_phone(&mac.id));
        assert!(Devices::parse(&devices.to_json()).unwrap().is_phone(&phone.id));
    }

    #[test]
    fn revoking_forgets_the_token() {
        let mut devices = Devices::default();
        let first = devices.add("First", 1, Kind::Phone);
        let second = devices.add("", 2, Kind::Phone);
        assert_eq!(devices.list().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["Phone", "First"]);
        assert!(devices.revoke(&first.id));
        assert!(!devices.revoke(&first.id));
        assert_eq!(devices.token(&first.id), None);
        assert!(devices.token(&second.id).is_some());
        assert!(!devices.to_json().contains(&first.token));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hal-remote-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn saves_for_the_user_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("devices");
        let path = dir.join("remote").join("devices.json");
        let store = Store::new(path.clone());
        store.lock().as_mut().unwrap().add("Phone", 1, Kind::Phone);
        store.save().unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        // No temporary files left behind.
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saves_at_once_land_in_order_and_a_revoke_sticks() {
        let dir = temp_dir("saves");
        let path = dir.join("remote").join("devices.json");
        let store = std::sync::Arc::new(Store::new(path.clone()));
        let keep = store.lock().as_mut().unwrap().add("Keep", 1, Kind::Phone);
        let gone = store.lock().as_mut().unwrap().add("Gone", 1, Kind::Phone);
        store.save().unwrap();
        // Connections saving while the phone is forgotten.
        let savers: Vec<_> = (0..8)
            .map(|_| {
                let store = store.clone();
                std::thread::spawn(move || {
                    for _ in 0..20 {
                        store.save().unwrap();
                    }
                })
            })
            .collect();
        assert!(store.lock().as_mut().unwrap().revoke(&gone.id));
        store.save().unwrap();
        for saver in savers {
            saver.join().unwrap();
        }
        let read = Devices::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(read.token(&keep.id).is_some());
        assert_eq!(read.token(&gone.id), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_file_is_kept_aside_not_overwritten() {
        let dir = temp_dir("corrupt");
        let path = dir.join("remote").join("devices.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{not json").unwrap();
        let store = Store::new(path.clone());
        assert!(store.lock().as_ref().unwrap().list().next().is_none());
        store.save().unwrap();
        let kept = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().contains("corrupt"));
        assert!(kept, "the old file is kept beside the new one");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
