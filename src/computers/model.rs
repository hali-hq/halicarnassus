//! What the app knows about the computers it's a client of, and what it
//! does about them: pure state, no I/O, so the lifecycle can be tested.
//!
//! Each computer has a [`Link`] (one remote client, `driver.rs`) while it
//! has a key to connect with. Pairing makes a link of its own, beside any
//! computer of the same id already there (pairing it again), and takes
//! that one's place only once the new key is kept.
//!
//! What touches the disk or the Keychain is a [`Job`], run in order on one
//! worker thread ([`run_job`]); its [`Done`] comes back here. Jobs queued
//! later run later, so forgetting a computer while its new key is being
//! saved deletes that key after it's written.

use hal_remote_client::{Changes, Connection, Credentials, Secret, ServerPaths, for_computer};
use hal_remote_proto as proto;
use unicode_properties::{GeneralCategory, UnicodeEmoji, UnicodeGeneralCategory};
use unicode_segmentation::UnicodeSegmentation as _;

use super::{
    Saved,
    secrets::{Key, SecretError, Secrets},
};

/// Which link a callback is from. Never reused, so a late callback from a
/// link that's gone matches nothing.
pub type LinkId = u64;

/// One remote client and its connections.
pub trait Link {
    /// Change the session (soon, off the main thread, in the order asked);
    /// what it asks for is carried out. What changes comes back as
    /// [`Drained`], to [`Computers::drained`].
    fn run(&self, change: Change);
    /// Disconnect for good: later callbacks are dropped.
    fn shut(&self);
}

/// A change to a link's session.
pub type Change = Box<dyn FnOnce(&mut super::panels::Session) + Send>;

/// What a link has for the app.
#[derive(Default)]
pub struct Drained {
    pub changes: Changes,
    /// What its views did ([`super::panels`]).
    pub panels: super::panels::Drained,
    pub out: Vec<Out>,
    /// Projects and threads the computer shares, as kept.
    pub counts: (usize, usize),
}

/// What a link's client asked the app to keep.
#[derive(Debug)]
pub enum Out {
    Paired { paths: ServerPaths, device_id: String, token: Secret, host_name: String },
    PathsChanged(ServerPaths),
}

/// What Settings → Remote (or `hal computers` on a test instance) does.
/// Its `Debug` leaves the pairing link out: it holds the code.
pub enum Action {
    /// Pair with the computer a pairing link names. The digits to compare
    /// show in its state once it answers.
    Add(String),
    Confirm {
        server: String,
        digits: String,
        matches: bool,
    },
    Cancel(String),
    Rename {
        server: String,
        name: String,
        /// None preserves the override. An empty string clears it.
        initials: Option<String>,
    },
    Forget(String),
    Retry(String),
}

impl std::fmt::Debug for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Action::Add(_) => f.write_str("Add(<link>)"),
            Action::Confirm { server, matches, .. } => {
                write!(f, "Confirm {{ server: {server:?}, matches: {matches} }}")
            }
            Action::Cancel(server) => write!(f, "Cancel({server:?})"),
            Action::Rename { server, name, .. } => write!(f, "Rename({server:?}, {name:?})"),
            Action::Forget(server) => write!(f, "Forget({server:?})"),
            Action::Retry(server) => write!(f, "Retry({server:?})"),
        }
    }
}

/// Where a computer (or a pairing) stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Reading its key.
    Loading,
    Connecting,
    /// Pairing: the digits to compare; `confirmed`, the user said they
    /// match (now waiting for Allow on the other computer, or for the key
    /// to be kept).
    Comparing {
        digits: String,
        confirmed: bool,
    },
    Connected,
    /// Not connected; tries again by itself unless `retrying` is false.
    /// `unknown`: the computer said it doesn't know this one (unverified:
    /// the key stays, and pairing again is offered).
    Offline {
        note: String,
        retrying: bool,
        unknown: bool,
    },
    /// Needs pairing (again): no key, or a pairing that stopped.
    Unpaired {
        note: String,
    },
}

/// How a computer looks in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub name: String,
    pub initials: Option<String>,
    pub state: State,
    /// A pairing under way, not (yet) a paired computer.
    pub pairing: bool,
    pub projects: u32,
    pub threads: u32,
    pub paired_at: Option<u64>,
    pub last_connected: Option<u64>,
    /// Something wrong apart from its state: it couldn't be saved.
    pub problem: Option<String>,
}

/// Something for the worker thread.
#[derive(Debug)]
pub enum Job {
    /// Read `server`'s key.
    Load { server: String },
    /// Keep a new pairing: its key, then its entry.
    Pair { link: LinkId, key: Key, saved: Saved },
    /// Keep an entry's new name or paths.
    Save { saved: Saved },
    /// Delete `server`'s key, then its entry.
    Forget { server: String },
}

/// What a job did.
#[derive(Debug)]
pub enum Done {
    Loaded {
        server: String,
        result: Result<Option<Key>, SecretError>,
    },
    /// `Ok(Some(why))`: the key is kept but the entry isn't (Settings
    /// couldn't be written).
    Paired {
        link: LinkId,
        server: String,
        result: Result<Option<String>, String>,
    },
    /// An entry was saved (`None`), or couldn't be (why).
    Saved {
        server: String,
        error: Option<String>,
    },
    Failed {
        what: &'static str,
        error: String,
    },
}

/// Waits between tries to save an entry: Settings may be written again a
/// moment later (a full disk freed, a locked file let go).
const SAVE_RETRIES: [std::time::Duration; 2] =
    [std::time::Duration::from_secs(1), std::time::Duration::from_secs(4)];

/// [`Shelf::put`], tried again after each of [`SAVE_RETRIES`] while it fails.
#[cfg_attr(
    dylint_lib = "hal_lints",
    expect(dyn_fn_in_loop, reason = "`wait` sleeps for seconds; `run_job` hands it on as `dyn`")
)]
fn put(shelf: &dyn Shelf, saved: &Saved, wait: &dyn Fn(std::time::Duration)) -> Result<(), String> {
    let mut result = shelf.put(saved);
    for delay in SAVE_RETRIES {
        if result.is_ok() {
            break;
        }
        wait(delay);
        result = shelf.put(saved);
    }
    result
}

/// Where entries are kept (Settings; in memory in tests).
pub trait Shelf {
    /// Keep `saved`, replacing the one with its id.
    fn put(&self, saved: &Saved) -> Result<(), String>;
    fn remove(&self, server: &str) -> Result<(), String>;
}

/// Carry a job out (on the worker thread: it blocks).
/// `wait` sleeps the worker (between tries to save).
pub fn run_job(
    job: Job,
    secrets: &dyn Secrets,
    shelf: &dyn Shelf,
    wait: &dyn Fn(std::time::Duration),
) -> Option<Done> {
    match job {
        Job::Load { server } => {
            let result = secrets.load(&server);
            Some(Done::Loaded { server, result })
        }
        Job::Pair { link, key, saved } => {
            let server = saved.id.clone();
            let result = match secrets.save(&server, &key) {
                Err(err) => Err(format!("Couldn't keep its key: {err}")),
                Ok(()) => Ok(put(shelf, &saved, wait).err()),
            };
            Some(Done::Paired { link, server, result })
        }
        Job::Save { saved } => {
            let error = put(shelf, &saved, wait).err();
            Some(Done::Saved { server: saved.id, error })
        }
        Job::Forget { server } => {
            let key = secrets.delete(&server).map_err(|err| err.to_string());
            let entry = shelf.remove(&server);
            key.and(entry).err().map(|error| Done::Failed { what: "forget the computer", error })
        }
    }
}

/// A computer, or a pairing under way.
struct Entry {
    saved: Saved,
    /// Not kept yet: a pairing. (Pairing a known computer again makes a
    /// second entry of the same id until it's kept.)
    pairing: bool,
    /// The key was kept and the entry is being saved: it can't be
    /// cancelled any more.
    saving: bool,
    /// This machine's own device id on this server, once loaded or paired.
    /// Memory only: used to tell messages this machine sent from other devices'.
    device_id: Option<String>,
    link: Option<(LinkId, Box<dyn Link>)>,
    state: State,
    /// What its link last said.
    connection: Option<Connection>,
    /// Something the user should know apart from its state (it couldn't be
    /// saved).
    problem: Option<String>,
    projects: u32,
    threads: u32,
    last_connected: Option<u64>,
}

impl Entry {
    fn shut(&mut self) {
        if let Some((_, link)) = self.link.take() {
            link.shut();
        }
    }
}

/// Makes the link for a computer.
pub type NewLink<'a> = &'a mut dyn FnMut(LinkId) -> Box<dyn Link>;

/// The longest name kept for a computer.
const MAX_NAME: usize = 64;

/// The computers and pairings.
#[derive(Default)]
pub struct Computers {
    entries: Vec<Entry>,
    next_link: LinkId,
    /// On a local network, and on Tailscale (what the network monitor last
    /// said; both until it does).
    network: Option<(bool, bool)>,
    jobs: Vec<Job>,
    /// What [`Computers::list`] returns changed.
    changed: bool,
    /// Paired computers given a new link since last asked: what was open
    /// on the old one is opened again on it ([`Computers::take_relinked`]).
    relinked: Vec<String>,
    /// Computers whose pairing completed (again) since last asked: what was
    /// on its way under an earlier pairing of the same server id mustn't go
    /// on the new link ([`Computers::take_repaired`]). A link made from a
    /// kept key (launch, or reading it again) is the same pairing and isn't
    /// one. In memory only: a pairing completes while the app runs.
    repaired: Vec<String>,
}

impl Computers {
    /// Load the kept entries: each reads its key first.
    pub fn load(saved: Vec<Saved>) -> Self {
        let mut computers = Computers::default();
        for mut saved in saved {
            if !proto::mac_id_ok(&saved.id) || computers.paired(&saved.id).is_some() {
                continue;
            }
            saved.initials = saved
                .initials
                .as_deref()
                .and_then(|text| clean_initials(text).ok().flatten())
                .map(str::to_owned);
            computers.jobs.push(Job::Load { server: saved.id.clone() });
            computers.entries.push(Entry {
                saved,
                pairing: false,
                saving: false,
                device_id: None,
                link: None,
                state: State::Loading,
                connection: None,
                problem: None,
                projects: 0,
                threads: 0,
                last_connected: None,
            });
        }
        computers
    }

    /// The jobs to run, in order.
    pub fn take_jobs(&mut self) -> Vec<Job> {
        std::mem::take(&mut self.jobs)
    }

    /// Whether the list changed since last asked.
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// Paired computers given a new link since last asked.
    pub fn take_relinked(&mut self) -> Vec<String> {
        std::mem::take(&mut self.relinked)
    }

    /// Computers whose pairing completed since last asked (a first pairing
    /// or a new one under a server id already known, forgotten or not).
    pub fn take_repaired(&mut self) -> Vec<String> {
        std::mem::take(&mut self.repaired)
    }

    /// Change paired computer `server`'s session, if it has a link now.
    /// Whether it had one.
    pub fn run_on(&self, server: &str, change: Change) -> bool {
        let link = self.paired(server).and_then(|i| self.entries[i].link.as_ref());
        match link {
            Some((_, link)) => {
                link.run(change);
                true
            }
            None => false,
        }
    }

    /// Whether any computer is paired or pairing (worth browsing for).
    pub fn any(&self) -> bool {
        !self.entries.is_empty()
    }

    pub fn list(&self) -> Vec<Listed> {
        self.entries
            .iter()
            .map(|e| Listed {
                id: e.saved.id.clone(),
                name: e.saved.name.clone(),
                initials: e.saved.initials.clone(),
                state: e.state.clone(),
                pairing: e.pairing,
                projects: e.projects,
                threads: e.threads,
                paired_at: (!e.pairing).then_some(e.saved.paired_at),
                last_connected: e.last_connected,
                problem: e.problem.clone(),
            })
            .collect()
    }

    /// Paired computer `server`'s name, as listed.
    pub fn name(&self, server: &str) -> Option<&str> {
        self.paired(server).map(|i| self.entries[i].saved.name.as_str())
    }

    /// Tests: as if `server`'s pairing had just completed.
    #[cfg(test)]
    pub fn paired_again_for_test(&mut self, server: &str) {
        self.repaired.push(server.to_owned());
    }

    /// This machine's own device id on paired computer `server`, once loaded
    /// or paired.
    pub fn device_id(&self, server: &str) -> Option<&str> {
        self.paired(server).and_then(|i| self.entries[i].device_id.as_deref())
    }

    fn paired(&self, server: &str) -> Option<usize> {
        self.entries.iter().position(|e| !e.pairing && e.saved.id == server)
    }

    fn pairing(&self, server: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.pairing && e.saved.id == server)
    }

    fn by_link(&self, link: LinkId) -> Option<usize> {
        self.entries.iter().position(|e| e.link.as_ref().is_some_and(|(id, _)| *id == link))
    }

    fn new_link(
        &mut self,
        new_link: NewLink,
        paths: &ServerPaths,
        credentials: &Credentials,
    ) -> (LinkId, Box<dyn Link>) {
        self.next_link += 1;
        let id = self.next_link;
        let link = new_link(id);
        let network = self.network;
        let (paths, credentials) = (paths.clone(), credentials.clone());
        link.run(Box::new(move |s| {
            if let Some((lan, tailnet)) = network {
                s.network_changed(lan, tailnet);
            }
            s.set_server(paths, credentials);
        }));
        (id, link)
    }

    /// Whether `action` can be done now; `Ok` has the computer's id. Reads
    /// only, so a host call can answer before the action runs.
    pub fn check(&self, action: &Action, hosts: proto::Hosts) -> Result<String, String> {
        let paired = |server: &str| self.paired(server).ok_or("There's no computer with that id.");
        let pairing = |server: &str| {
            self.pairing(server).ok_or("No pairing with that computer is under way.")
        };
        let id = match action {
            Action::Add(link) => {
                let Some(parsed) = proto::PairingLink::parse(link, hosts) else {
                    return Err("That isn't a pairing link. On the other computer, run `hal \
                                remote pair` (or open Settings → Remote) and copy the link it \
                                shows."
                        .into());
                };
                if self.pairing(&parsed.mac_id).is_some_and(|i| self.entries[i].saving) {
                    return Err("That computer is being paired already.".into());
                }
                parsed.mac_id
            }
            Action::Confirm { server, digits, .. } => {
                let State::Comparing { digits: shown, confirmed: false } =
                    &self.entries[pairing(server)?].state
                else {
                    return Err("That pairing isn't waiting for the digits to be compared.".into());
                };
                if shown != digits {
                    return Err("Those aren't the digits the pairing shows now.".into());
                }
                server.clone()
            }
            Action::Cancel(server) => {
                if self.entries[pairing(server)?].saving {
                    return Err("It's paired already: forget it instead.".into());
                }
                server.clone()
            }
            Action::Rename { server, name, initials } => {
                if clean_name(name).is_empty() {
                    return Err("A computer needs a name.".into());
                }
                if let Some(initials) = initials {
                    clean_initials(initials)?;
                }
                paired(server)?;
                server.clone()
            }
            Action::Forget(server) => {
                if !self.entries.iter().any(|e| &e.saved.id == server) {
                    return Err("There's no computer with that id.".into());
                }
                server.clone()
            }
            Action::Retry(server) => {
                paired(server)?;
                server.clone()
            }
        };
        Ok(id)
    }

    /// Do `action` ([`Computers::check`] first); `Ok` has the computer's id.
    pub fn act(
        &mut self,
        action: Action,
        hosts: proto::Hosts,
        new_link: NewLink,
    ) -> Result<String, String> {
        let id = self.check(&action, hosts)?;
        match action {
            Action::Add(link) => self.add(&link, hosts, new_link),
            Action::Confirm { server, matches, .. } => {
                let i = self.pairing(&server);
                if let Some((_, link)) = i.and_then(|i| self.entries[i].link.as_ref()) {
                    link.run(Box::new(move |s| s.confirm_pairing(matches)));
                }
            }
            Action::Cancel(server) => {
                if let Some(i) = self.pairing(&server) {
                    self.entries.remove(i).shut();
                    self.changed = true;
                }
            }
            Action::Rename { server, name, initials } => {
                self.rename(&server, &name, initials.as_deref())?;
            }
            Action::Forget(server) => self.forget(&server),
            Action::Retry(server) => self.retry(&server),
        }
        Ok(id)
    }

    /// Start pairing with the computer `link` (a pairing link's text, as
    /// pasted) names. A pairing already under way with it is replaced.
    fn add(&mut self, link: &str, hosts: proto::Hosts, new_link: NewLink) {
        let Some(parsed) = proto::PairingLink::parse(link, hosts) else { return };
        let server = parsed.mac_id.clone();
        if let Some(i) = self.pairing(&server) {
            self.entries.remove(i).shut();
        }
        let name = match self.paired(&server) {
            Some(i) => self.entries[i].saved.name.clone(),
            None => provisional_name(&parsed),
        };
        let paths = ServerPaths {
            server_id: server.clone(),
            tailnet: parsed.tailnet.clone(),
            lan: parsed.lan.clone(),
        };
        let code = Credentials::PairingCode { code: Secret::new(parsed.code) };
        let link = self.new_link(new_link, &paths, &code);
        self.entries.push(Entry {
            saved: Saved {
                id: server,
                name,
                renamed: false,
                initials: None,
                tailnet: paths.tailnet,
                lan: paths.lan,
                paired_at: 0,
            },
            pairing: true,
            saving: false,
            device_id: None,
            link: Some(link),
            state: State::Connecting,
            connection: None,
            problem: None,
            projects: 0,
            threads: 0,
            last_connected: None,
        });
        self.changed = true;
    }

    fn rename(&mut self, server: &str, name: &str, initials: Option<&str>) -> Result<(), String> {
        let Some(i) = self.paired(server) else { return Ok(()) };
        let name = clean_name(name);
        let entry = &mut self.entries[i];
        let renamed = entry.saved.renamed || entry.saved.name != name || initials.is_none();
        let initials = match initials {
            Some(text) => clean_initials(text)?.map(str::to_owned),
            None => entry.saved.initials.clone(),
        };
        if entry.saved.name == name
            && entry.saved.renamed == renamed
            && entry.saved.initials == initials
        {
            return Ok(());
        }
        entry.saved.name = name;
        entry.saved.renamed = renamed;
        entry.saved.initials = initials;
        self.save(i);
        self.changed = true;
        Ok(())
    }

    /// Forget `server`: disconnect, delete its key and entry, and stop any
    /// pairing with it. (The other computer keeps this one in its list
    /// until it's removed there.)
    fn forget(&mut self, server: &str) {
        self.entries.retain_mut(|e| {
            let gone = e.saved.id == server;
            if gone {
                e.shut();
            }
            !gone
        });
        self.jobs.push(Job::Forget { server: server.to_owned() });
        self.changed = true;
    }

    /// Try now: read the key again if it couldn't be read, else connect
    /// without waiting out the backoff.
    fn retry(&mut self, server: &str) {
        let Some(i) = self.paired(server) else { return };
        let entry = &mut self.entries[i];
        match &entry.link {
            Some((_, link)) => link.run(Box::new(super::panels::Session::retry_now)),
            None if matches!(entry.state, State::Loading) => {}
            None => {
                entry.state = State::Loading;
                self.jobs.push(Job::Load { server: server.to_owned() });
                self.changed = true;
            }
        }
    }

    /// The network changed: on a local network or not, on Tailscale or
    /// not. Every link tries again now.
    pub fn network_changed(&mut self, lan: bool, tailnet: bool) {
        self.network = Some((lan, tailnet));
        for (_, link) in self.entries.iter().filter_map(|e| e.link.as_ref()) {
            link.run(Box::new(move |s| {
                s.network_changed(lan, tailnet);
                s.retry_now();
            }));
        }
        // A key the Keychain kept locked may be readable now.
        let locked: Vec<String> = self
            .entries
            .iter()
            .filter(|e| !e.pairing && e.link.is_none() && e.state == locked_state())
            .map(|e| e.saved.id.clone())
            .collect();
        for server in locked {
            self.retry(&server);
        }
    }

    /// Bonjour found `server` at `addr` on the local network (or lost it).
    pub fn lan(&mut self, server: &str, addr: Option<&str>) {
        for entry in self.entries.iter().filter(|e| e.saved.id == server) {
            if let Some((_, link)) = &entry.link {
                let addr = addr.map(str::to_owned);
                link.run(Box::new(move |s| match addr {
                    Some(addr) => s.lan_found(&addr),
                    None => s.lan_lost(),
                }));
            }
        }
    }

    /// A job finished.
    pub fn done(&mut self, done: Done, new_link: NewLink) {
        match done {
            Done::Loaded { server, result } => self.loaded(&server, result, new_link),
            Done::Paired { link, server, result } => self.kept(link, &server, result),
            Done::Saved { server, error } => self.saved(&server, error),
            Done::Failed { what, error } => log!("[computers] couldn't {what}: {error}"),
        }
    }

    fn loaded(
        &mut self,
        server: &str,
        result: Result<Option<Key>, SecretError>,
        new_link: NewLink,
    ) {
        let Some(i) = self.paired(server) else { return };
        if self.entries[i].link.is_some() || self.entries[i].state != State::Loading {
            return;
        }
        self.changed = true;
        let key = match result {
            Ok(Some(key)) => key,
            Ok(None) => {
                self.entries[i].state = State::Unpaired {
                    note: "The key for that computer is missing. Pair it again.".into(),
                };
                return;
            }
            Err(SecretError::Locked) => {
                self.entries[i].state = locked_state();
                return;
            }
            Err(SecretError::Failed(why)) => {
                log!("[computers] couldn't read a computer's key: {why}");
                self.entries[i].state =
                    State::Offline { note: why, retrying: false, unknown: false };
                return;
            }
        };
        let saved = &self.entries[i].saved;
        let paths = ServerPaths {
            server_id: saved.id.clone(),
            tailnet: saved.tailnet.clone(),
            lan: saved.lan.clone(),
        };
        let device_id = key.device_id.clone();
        let credentials = Credentials::Device { device_id: key.device_id, token: key.token };
        let link = self.new_link(new_link, &paths, &credentials);
        let entry = &mut self.entries[i];
        entry.device_id = Some(device_id);
        entry.link = Some(link);
        entry.state = State::Connecting;
        self.relinked.push(server.to_owned());
    }

    /// A pairing's key (and entry) was kept, or couldn't be.
    fn kept(&mut self, link: LinkId, server: &str, result: Result<Option<String>, String>) {
        let Some(i) = self.by_link(link) else {
            // Cancelled or forgotten meanwhile: forgetting queued the
            // key's deletion after this.
            return;
        };
        self.changed = true;
        let unsaved = match result {
            Ok(unsaved) => unsaved,
            Err(error) => {
                let entry = &mut self.entries[i];
                entry.shut();
                entry.saving = false;
                entry.state = State::Unpaired { note: error };
                if self.paired(server).is_none() {
                    // Its key may be half there: nothing should use it.
                    self.jobs.push(Job::Forget { server: server.to_owned() });
                }
                return;
            }
        };

        // The new link takes the old one's place.
        let old = self.paired(server).map(|old| {
            let mut entry = self.entries.remove(old);
            entry.shut();
            entry.saved
        });
        let Some(i) = self.by_link(link) else { return };
        let entry = &mut self.entries[i];
        entry.pairing = false;
        entry.saving = false;
        entry.problem = unsaved.map(|why| unsaved_note(&why));
        // The user can edit the old entry while the pairing's save is in
        // flight. Carry those edits forward without overwriting its new key.
        let before = (entry.saved.renamed, entry.saved.name.clone(), entry.saved.initials.clone());
        if let Some(old) = old {
            entry.saved.initials = old.initials;
            if old.renamed {
                entry.saved.name = old.name;
                entry.saved.renamed = true;
            }
        }
        let edited =
            before != (entry.saved.renamed, entry.saved.name.clone(), entry.saved.initials.clone());
        self.relinked.push(server.to_owned());
        self.repaired.push(server.to_owned());
        if let Some(connection) = entry.connection.clone() {
            self.connection(i, connection);
        }
        if edited {
            self.save(i);
        }
    }

    /// An entry was saved, or couldn't be.
    fn saved(&mut self, server: &str, error: Option<String>) {
        let Some(i) = self.paired(server) else { return };
        let problem = error.map(|why| unsaved_note(&why));
        if self.entries[i].problem != problem {
            self.entries[i].problem = problem;
            self.changed = true;
        }
    }

    /// Save entry `i`'s changes, unless it's being paired again: that
    /// pairing's entry replaces it, and a save after it would undo it.
    fn save(&mut self, i: usize) {
        let entry = &self.entries[i];
        let repairing = self.pairing(&entry.saved.id).is_some_and(|p| self.entries[p].saving);
        if !entry.pairing && !repairing {
            self.jobs.push(Job::Save { saved: entry.saved.clone() });
        }
    }

    /// A link's changes came: take them (one from a link that's gone does
    /// nothing). What a paired computer shares comes back, with its id, for
    /// [`super::mirror::Mirror::apply`]; a pairing's is dropped.
    pub fn drained(
        &mut self,
        link: LinkId,
        drained: Drained,
    ) -> Option<(String, Changes, super::panels::Drained)> {
        let i = self.by_link(link)?;
        let Drained { changes, panels, out, counts } = drained;
        let entry = &mut self.entries[i];
        let projects = u32::try_from(counts.0).unwrap_or(u32::MAX);
        let threads = u32::try_from(counts.1).unwrap_or(u32::MAX);
        if (projects, threads) != (entry.projects, entry.threads) {
            entry.projects = projects;
            entry.threads = threads;
            self.changed = true;
        }
        if let Some(connection) = changes.connection.clone() {
            self.connection(i, connection);
        }
        for out in out {
            self.out(i, out);
        }
        // Read again: the connection or what came out may have shut it, or
        // made it the paired one.
        let entry = self.by_link(link).map(|i| &self.entries[i])?;
        if entry.pairing {
            return None;
        }
        Some((entry.saved.id.clone(), changes, panels))
    }

    fn connection(&mut self, i: usize, connection: Connection) {
        let mut renamed = false;
        let entry = &mut self.entries[i];
        entry.connection = Some(connection.clone());
        let state = match connection {
            Connection::NotPaired => State::Unpaired { note: String::new() },
            Connection::Connecting { .. } => State::Connecting,
            Connection::Pairing { code, confirmed } => {
                State::Comparing { digits: code, confirmed: confirmed || entry.saving }
            }
            Connection::Connected { host_name, .. } => {
                entry.last_connected = Some(crate::store::now_unix());
                let name = clean_name(&host_name);
                if !entry.saved.renamed && !name.is_empty() && name != entry.saved.name {
                    entry.saved.name = name;
                    renamed = true;
                }
                match &entry.state {
                    // Paired: waiting for the key to be kept.
                    State::Comparing { digits, .. } if entry.pairing => {
                        State::Comparing { digits: digits.clone(), confirmed: true }
                    }
                    _ if entry.pairing => State::Connecting,
                    _ => State::Connected,
                }
            }
            Connection::Waiting { error, unknown_device, .. } => State::Offline {
                note: for_computer(&error),
                retrying: true,
                unknown: unknown_device,
            },
            Connection::Unreachable { reason } => {
                State::Offline { note: for_computer(&reason), retrying: true, unknown: false }
            }
            Connection::Paused => {
                State::Offline { note: String::new(), retrying: false, unknown: false }
            }
            Connection::Refused { message } if entry.pairing => {
                // The pairing is over: drop its link, keep the entry to say why.
                entry.shut();
                State::Unpaired { note: for_computer(&message) }
            }
            // An authenticated refusal of a paired computer (another
            // protocol, say): the key stays, it doesn't retry.
            Connection::Refused { message } => {
                State::Offline { note: for_computer(&message), retrying: false, unknown: false }
            }
        };
        if entry.state != state {
            entry.state = state;
            self.changed = true;
        }
        if renamed {
            self.changed = true;
            self.save(i);
        }
    }

    fn out(&mut self, i: usize, out: Out) {
        match out {
            Out::Paired { paths, device_id, token, host_name } => {
                let entry = &self.entries[i];
                let Some((link, _)) = &entry.link else { return };
                if !entry.pairing || entry.saving {
                    return;
                }
                let link = *link;
                // Pairing again keeps the user's name and initials.
                let old = self.paired(&entry.saved.id).map(|i| &self.entries[i].saved);
                let renamed = old.filter(|old| old.renamed).map(|old| old.name.clone());
                let initials = old.and_then(|old| old.initials.clone());
                let entry = &mut self.entries[i];
                entry.saved.initials = initials;
                match renamed {
                    Some(name) => {
                        entry.saved.name = name;
                        entry.saved.renamed = true;
                    }
                    None => {
                        let name = clean_name(&host_name);
                        if !name.is_empty() {
                            entry.saved.name = name;
                        }
                    }
                }
                entry.saved.tailnet = paths.tailnet;
                entry.saved.lan = paths.lan;
                entry.saved.paired_at = crate::store::now_unix();
                entry.saving = true;
                entry.device_id = Some(device_id.clone());
                let key = Key { device_id, token };
                self.jobs.push(Job::Pair { link, key, saved: entry.saved.clone() });
                self.changed = true;
            }
            Out::PathsChanged(paths) => {
                let entry = &mut self.entries[i];
                entry.saved.tailnet = paths.tailnet;
                entry.saved.lan = paths.lan;
                self.save(i);
            }
        }
    }
}

/// What the list says of a computer Settings couldn't keep.
fn unsaved_note(why: &str) -> String {
    format!("Couldn't save it in Settings ({why}): it may be gone after a restart.")
}

fn locked_state() -> State {
    State::Offline {
        note: "Couldn't read its key: the Keychain is locked, or access to it was declined.".into(),
        retrying: false,
        unknown: false,
    }
}

/// What to call a computer until it says its name: its Tailscale name's
/// first label, else its local address.
fn provisional_name(link: &proto::PairingLink) -> String {
    // A name's first label; an address (a test instance's) whole.
    let host = |addr: &str| addr.rsplit_once(':').map_or(addr, |(host, _)| host).to_owned();
    let from_tailnet =
        link.tailnet.as_deref().map(host).map(|host| match host.parse::<std::net::IpAddr>() {
            Ok(_) => host,
            Err(_) => host.split('.').next().unwrap_or_default().to_owned(),
        });
    let from_tailnet = from_tailnet.filter(|name| !name.is_empty());
    let name = from_tailnet.or_else(|| link.lan.as_deref().map(host));
    clean_name(name.as_deref().unwrap_or("New computer"))
}

/// A name as the list shows it: one line of printable characters, trimmed
/// and cut to [`MAX_NAME`].
fn clean_name(name: &str) -> String {
    let one_line: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    one_line.chars().take(MAX_NAME).collect()
}

/// A blank override uses the automatic initials. Otherwise the override
/// holds one or two visible graphemes, each starting with a letter or digit.
fn clean_initials(text: &str) -> Result<Option<&str>, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let mut graphemes = text.graphemes(true);
    let valid = graphemes.by_ref().take(2).all(|g| {
        g.chars().next().is_some_and(char::is_alphanumeric)
            && g.chars().all(|c| {
                !c.is_whitespace()
                    && !c.is_control()
                    && c.general_category() != GeneralCategory::Format
                    // ASCII digits are also emoji bases, but are fine by themselves.
                    && (c.is_ascii_digit() || !c.is_emoji_char_or_emoji_component())
            })
    });
    if valid && graphemes.next().is_none() {
        Ok(Some(text))
    } else {
        Err(
            "Enter one or two initials starting with letters or numbers, or leave them blank to use the name.",
        )
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
