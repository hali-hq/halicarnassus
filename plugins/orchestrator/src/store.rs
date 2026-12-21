//! What's kept (`host::kv_*`): the computer's roles with the two
//! thresholds, each project's own roles, and which thread was started with
//! which role.

use std::collections::BTreeSet;

use hal_sdk::{
    json::{Persist, Value},
    *,
};

use crate::prompts;

#[cfg(not(test))]
use hal_sdk::host::{kv_get, kv_set};
#[cfg(test)]
pub use tests::{kv_get, kv_set};

const ROLES_KEY: &str = "roles";
/// Stored roles that didn't read are kept here, once, before the shipped
/// ones replace them.
const UNREADABLE_KEY: &str = "roles-unreadable";
/// A project's own roles are kept under this prefix and its folder.
const PROJECT_KEY: &str = "roles:";
/// The projects whose new threads start with Orchestrate on: a JSON list
/// of folders. Apart from the roles, so setting it copies no roles.
const ORCHESTRATE_NEW_KEY: &str = "orchestrate-new";
/// Each thread's record is kept under this prefix and its id.
const RECORD_KEY: &str = "record:";
/// The role that can't be removed.
pub const COORDINATOR: &str = "coordinator";

/// One entry of a role's list: a model on an account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Candidate {
    /// An exact, qualified id (`hal.codex:gpt-6.3-astra`).
    pub model: String,
    pub effort: Option<String>,
    /// An account id of the model's provider; `None`: its default.
    pub account: Option<String>,
}
persist!(Candidate { model, effort, account });

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Role {
    /// Never changes; `--role` takes it.
    pub id: String,
    pub title: String,
    pub prompt: String,
    /// In the user's order.
    pub candidates: Vec<Candidate>,
}
persist!(Role { id, title, prompt, candidates });

#[derive(Clone, Debug, PartialEq)]
pub struct Roles {
    pub roles: Vec<Role>,
    /// Skip a model with less than this share left, in percent.
    pub floor: u32,
    /// Tell the coordinator under this share, in percent (stage 2).
    pub warn: u32,
    /// Shipped roles whose default model was filled from the catalog (or
    /// that had models already), so it's never filled again.
    pub filled: Vec<String>,
}
persist!(Roles { roles, floor, warn, filled });

impl Default for Roles {
    fn default() -> Self {
        let roles = SHIPPED
            .iter()
            .map(|s| Role {
                id: s.id.to_owned(),
                title: s.title.to_owned(),
                prompt: s.prompt.to_owned(),
                candidates: Vec::new(),
            })
            .collect();
        Roles { roles, floor: 10, warn: 20, filled: Vec::new() }
    }
}

/// A model family a shipped role starts on.
pub struct Family {
    /// The provider plugin.
    pub provider: &'static str,
    /// Words every id of the family has.
    pub words: &'static [&'static str],
    pub label: &'static str,
    pub effort: &'static str,
}

pub struct Shipped {
    pub id: &'static str,
    pub title: &'static str,
    pub prompt: &'static str,
    /// `None`: it takes the composer's model.
    pub family: Option<Family>,
}

const fn family(
    provider: &'static str,
    words: &'static [&'static str],
    label: &'static str,
    effort: &'static str,
) -> Family {
    Family { provider, words, label, effort }
}

pub const SHIPPED: [Shipped; 5] = [
    Shipped { id: COORDINATOR, title: "Coordinator", prompt: prompts::COORDINATOR, family: None },
    Shipped {
        id: "builder",
        title: "Builder",
        prompt: prompts::BUILDER,
        family: Some(family("hal.claude", &["claude", "opus"], "Claude Opus", "medium")),
    },
    Shipped {
        id: "code-reviewer",
        title: "Code reviewer",
        prompt: prompts::CODE_REVIEWER,
        family: Some(family("hal.codex", &["gpt", "astra"], "GPT Astra", "high")),
    },
    Shipped {
        id: "visual-reviewer",
        title: "Visual reviewer",
        prompt: prompts::VISUAL_REVIEWER,
        family: Some(family("hal.antigravity", &["gemini", "neon"], "Gemini Neon", "high")),
    },
    Shipped {
        id: "design-challenger",
        title: "Design challenger",
        prompt: prompts::DESIGN_CHALLENGER,
        family: Some(family("hal.codex", &["gpt", "astra"], "GPT Astra", "high")),
    },
];

pub fn shipped(id: &str) -> Option<&'static Shipped> {
    SHIPPED.iter().find(|s| s.id == id)
}

impl Roles {
    pub fn get(&self, id: &str) -> Option<&Role> {
        self.roles.iter().find(|r| r.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Role> {
        self.roles.iter_mut().find(|r| r.id == id)
    }

    /// The ids, for an error that lists them.
    pub fn ids(&self) -> String {
        self.roles.iter().map(|r| r.id.as_str()).collect::<Vec<_>>().join(", ")
    }

    /// A new role titled `title`; its id is made from the title. `None`
    /// for a blank title.
    pub fn add(&mut self, title: &str) -> Option<String> {
        let title = title.trim();
        let base: String = title
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        if base.is_empty() {
            return None;
        }
        let mut id = base.clone();
        let mut n = 2;
        while self.get(&id).is_some() {
            id = format!("{base}-{n}");
            n += 1;
        }
        let role = Role { id: id.clone(), title: title.to_owned(), ..Role::default() };
        self.roles.push(role);
        Some(id)
    }

    /// Set the floor and the warn level (whole percents, each at most 100),
    /// the floor no higher than the warn level: else a model would be
    /// skipped before anyone is warned. On an error nothing changes.
    pub fn set_thresholds(&mut self, floor: u32, warn: u32) -> Result<(), String> {
        if floor > 100 || warn > 100 {
            return Err("A threshold is a whole number from 0 to 100.".to_owned());
        }
        if floor > warn {
            return Err(format!(
                "The floor ({floor}%) can't be above the warn level ({warn}%): a model would be \
                 skipped before anyone is warned."
            ));
        }
        (self.floor, self.warn) = (floor, warn);
        Ok(())
    }

    /// Remove a role; the coordinator stays.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.roles.len();
        self.roles.retain(|r| r.id != id || r.id == COORDINATOR);
        self.roles.len() != before
    }

    /// Put right what stored data can get wrong: roles with no id or the
    /// same id twice, a missing coordinator, thresholds out of range.
    fn repaired(mut self) -> Self {
        let mut seen: Vec<String> = Vec::new();
        self.roles.retain(|r| {
            let keep = !r.id.is_empty() && !seen.contains(&r.id);
            seen.push(r.id.clone());
            keep
        });
        if self.get(COORDINATOR).is_none()
            && let Some(c) = Roles::default().roles.into_iter().find(|r| r.id == COORDINATOR)
        {
            self.roles.insert(0, c);
        }
        self.floor = self.floor.min(100);
        self.warn = self.warn.min(100);
        self
    }
}

/// Stored roles as read: `raw` (`None`: never saved). The second value is
/// set when `raw` doesn't read: the shipped roles stand in.
pub fn parse(raw: Option<&str>) -> (Roles, bool) {
    let Some(raw) = raw else { return (Roles::default(), false) };
    match Value::parse(raw).and_then(|v| Roles::from_json(&v)) {
        Some(roles) => (roles.repaired(), false),
        None => (Roles::default(), true),
    }
}

pub fn load() -> Roles {
    let raw = kv_get(ROLES_KEY);
    let (mut roles, unreadable) = parse(raw.as_deref());
    if unreadable && kv_get(UNREADABLE_KEY).is_none() {
        kv_set(UNREADABLE_KEY, raw.as_deref());
    }
    if upgrade_prompts(&mut roles) {
        save(&roles);
    }
    roles
}

/// Give a shipped role the prompt shipped now when it still has an older
/// shipped one: a prompt the user edited is left alone. Whether any changed.
pub fn upgrade_prompts(roles: &mut Roles) -> bool {
    let mut changed = false;
    let older = prompts::stage1::ALL.into_iter().chain([
        ("coordinator", prompts::stage2::COORDINATOR),
        ("coordinator", prompts::stage5::COORDINATOR),
    ]);
    for (id, old) in older {
        if let (Some(role), Some(now)) = (roles.roles.iter_mut().find(|r| r.id == id), shipped(id))
            && role.prompt == old
            && old != now.prompt
        {
            now.prompt.clone_into(&mut role.prompt);
            changed = true;
        }
    }
    changed
}

pub fn save(roles: &Roles) {
    kv_set(ROLES_KEY, Some(&roles.to_json().to_string()));
}

/// A project's own roles as stored: `{"roles": [..], "filled": [..]}`,
/// with no thresholds (those are the computer's). `None` when it doesn't
/// read, or its `roles` isn't a list: the defaults must not stand in.
pub fn parse_project(raw: &str) -> Option<Roles> {
    let value = Value::parse(raw)?;
    value.get("roles")?.as_array()?;
    let roles = Roles::from_json(&value)?;
    Some(roles.repaired())
}

/// `project`'s own roles, if it has some that read (shipped prompts
/// upgraded). Ones that don't read are kept once under
/// `roles-unreadable:<folder>`; the project then uses the computer's.
pub fn load_project(project: &str) -> Option<Roles> {
    let raw = kv_get(&format!("{PROJECT_KEY}{project}"))?;
    let Some(mut roles) = parse_project(&raw) else {
        let kept = format!("{UNREADABLE_KEY}:{project}");
        if kv_get(&kept).is_none() {
            kv_set(&kept, Some(&raw));
        }
        return None;
    };
    if upgrade_prompts(&mut roles) {
        save_project(project, Some(&roles));
    }
    Some(roles)
}

/// Keep `project`'s own roles, or remove them (`None`).
pub fn save_project(project: &str, roles: Option<&Roles>) {
    let raw = roles.map(|r| {
        let pairs = [("roles", r.roles.to_json()), ("filled", r.filled.to_json())];
        Value::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()).to_string()
    });
    kv_set(&format!("{PROJECT_KEY}{project}"), raw.as_deref());
}

/// The projects whose new threads start with Orchestrate on. A value that
/// doesn't read: none (Off everywhere).
pub fn orchestrate_new() -> BTreeSet<String> {
    let Some(raw) = kv_get(ORCHESTRATE_NEW_KEY) else { return BTreeSet::new() };
    let Some(list) = Value::parse(&raw) else { return BTreeSet::new() };
    let folders = list.as_array().into_iter().flatten().filter_map(Value::as_str);
    folders.map(str::to_owned).collect()
}

pub fn save_orchestrate_new(projects: &BTreeSet<String>) {
    let list = Value::Array(projects.iter().map(|p| Value::String(p.clone())).collect());
    kv_set(ORCHESTRATE_NEW_KEY, (!projects.is_empty()).then(|| list.to_string()).as_deref());
}

/// A thread started with a role, as it was then.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    pub role: String,
    /// The role's title then (it can be renamed or removed since).
    pub title: String,
    /// What the thread was started on.
    pub model: Option<String>,
    pub account: Option<String>,
    pub reason: String,
}
persist!(Record { role, title, model, account, reason });

/// Keep `thread`'s record. One key per thread: none is ever dropped.
pub fn save_record(thread: &str, record: &Record) {
    kv_set(&format!("{RECORD_KEY}{thread}"), Some(&record.to_json().to_string()));
}

/// `thread`'s record, if it was started with a role.
pub fn record(thread: &str) -> Option<Record> {
    let raw = kv_get(&format!("{RECORD_KEY}{thread}"))?;
    Record::from_json(&Value::parse(&raw)?)
}

/// What a worker says of itself (`hal call orchestrator status`), until
/// its next turn starts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub text: String,
    /// It said it's done (`--done`).
    pub done: bool,
}
persist!(Status { text, done });

const STATUS_KEY: &str = "status:";

pub fn status(thread: &str) -> Option<Status> {
    let raw = kv_get(&format!("{STATUS_KEY}{thread}"))?;
    Status::from_json(&Value::parse(&raw)?)
}

/// Set `thread`'s status, or clear it (`None`). Whether it changed.
pub fn set_status(thread: &str, status: Option<&Status>) -> bool {
    let key = format!("{STATUS_KEY}{thread}");
    let raw = status.map(|s| s.to_json().to_string());
    if kv_get(&key) == raw {
        return false;
    }
    kv_set(&key, raw.as_deref());
    true
}

/// Whether an alert under `key` was sent (`alerts::warned_key`).
pub fn warned(key: &str) -> bool {
    kv_get(key).is_some()
}

pub fn set_warned(key: &str) {
    kv_set(key, Some("1"));
}

#[cfg(test)]
pub mod tests {
    use std::{cell::RefCell, collections::HashMap};

    use super::*;

    thread_local! {
        /// The kv in tests: each test runs on its own thread.
        static KV: RefCell<HashMap<String, String>> = RefCell::default();
    }

    pub fn kv_get(key: &str) -> Option<String> {
        KV.with_borrow(|kv| kv.get(key).cloned())
    }

    pub fn kv_set(key: &str, value: Option<&str>) {
        KV.with_borrow_mut(|kv| match value {
            Some(value) => kv.insert(key.to_owned(), value.to_owned()),
            None => kv.remove(key),
        });
    }

    #[test]
    fn roles_round_trip_and_older_shapes_get_defaults() {
        let mut roles = Roles::default();
        roles.roles[1].candidates.push(Candidate {
            model: "hal.claude:claude-opus-5-5".into(),
            effort: Some("medium".into()),
            account: Some("work".into()),
        });
        roles.floor = 15;
        let (back, unreadable) = parse(Some(&roles.to_json().to_string()));
        assert_eq!((back, unreadable), (roles, false));
        // Saved before the thresholds and `filled`: their defaults.
        let old = r#"{"roles":[{"id":"coordinator","title":"Lead","prompt":"p"},
            {"id":"builder","title":"Builder","candidates":[{"model":"hal.claude:opus"}]}]}"#;
        let (old, _) = parse(Some(old));
        assert_eq!((old.floor, old.warn), (10, 20));
        assert!(old.filled.is_empty());
        assert_eq!(old.get("builder").unwrap().candidates[0].effort, None);
    }

    /// A project's list keeps no thresholds, and a value that isn't a list
    /// of roles doesn't read as the shipped ones.
    #[test]
    fn a_project_list_reads_only_with_a_roles_array() {
        let raw = r#"{"roles":[{"id":"coordinator","title":"Lead","prompt":"p"},
            {"id":"builder","title":"Builder"}],"filled":["builder"]}"#;
        let back = parse_project(raw).unwrap();
        assert_eq!(
            back.roles.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["coordinator", "builder"]
        );
        assert_eq!(back.filled, ["builder"]);
        for bad in [r#"{"roles":false}"#, r#"{"filled":[]}"#, "{not json", "[]", r#"{"roles":{}}"#]
        {
            assert_eq!(parse_project(bad), None, "{bad}");
        }
        // An empty list reads, and gets its coordinator back.
        let empty = parse_project(r#"{"roles":[]}"#).unwrap();
        assert_eq!(empty.ids(), "coordinator");
    }

    /// A project's value that doesn't read is kept once, and the project
    /// has no list of its own; one that reads gets newer shipped prompts.
    #[test]
    fn a_project_list_that_does_not_read_is_kept_once() {
        kv_set("roles:/demo", Some(r#"{"roles":false}"#));
        assert_eq!(load_project("/demo"), None);
        assert_eq!(kv_get("roles-unreadable:/demo").as_deref(), Some(r#"{"roles":false}"#));
        assert_eq!(kv_get("roles:/demo").as_deref(), Some(r#"{"roles":false}"#), "kept");
        kv_set("roles:/demo", Some("{later"));
        assert_eq!(load_project("/demo"), None);
        assert_eq!(kv_get("roles-unreadable:/demo").as_deref(), Some(r#"{"roles":false}"#), "once");
        assert_eq!(load_project("/none"), None, "never saved");

        let mut roles = Roles::default();
        prompts::stage1::BUILDER.clone_into(&mut roles.get_mut("builder").unwrap().prompt);
        save_project("/demo", Some(&roles));
        let back = load_project("/demo").unwrap();
        assert_eq!(back.get("builder").unwrap().prompt, prompts::BUILDER);
        assert!(!kv_get("roles:/demo").unwrap().contains("floor"), "no thresholds");
        save_project("/demo", None);
        assert_eq!(kv_get("roles:/demo"), None);
    }

    #[test]
    fn unreadable_roles_fall_back_to_the_shipped_ones() {
        let (roles, unreadable) = parse(Some("{not json"));
        assert!(unreadable);
        assert_eq!(roles, Roles::default());
        assert_eq!(parse(None), (Roles::default(), false), "never saved");
        assert!(parse(Some("[1, 2]")).1, "not the shape");
    }

    #[test]
    fn stored_roles_are_repaired() {
        let raw = r#"{"roles":[{"id":"x","title":"X"},{"id":"x","title":"X again"},
            {"id":"","title":"No id"}],"floor":400}"#;
        let (roles, _) = parse(Some(raw));
        let ids: Vec<&str> = roles.roles.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["coordinator", "x"], "the coordinator is put back");
        assert_eq!(roles.floor, 100);
    }

    #[test]
    fn roles_are_added_renamed_and_removed_by_id() {
        let mut roles = Roles::default();
        assert_eq!(roles.add("Security reviewer").as_deref(), Some("security-reviewer"));
        assert_eq!(roles.add("Security  reviewer!").as_deref(), Some("security-reviewer-2"));
        assert_eq!(roles.add("  "), None);
        // Renamed: the id stays.
        roles.get_mut("security-reviewer").unwrap().title = "Auditor".into();
        assert_eq!(roles.get("security-reviewer").unwrap().title, "Auditor");
        assert!(roles.remove("security-reviewer"));
        assert!(roles.get("security-reviewer").is_none());
        assert!(!roles.remove(COORDINATOR), "the coordinator stays");
        assert!(roles.get(COORDINATOR).is_some());
        assert!(roles.ids().starts_with("coordinator, builder"));
    }

    /// A record names a role that may be gone since: it keeps the title.
    #[test]
    fn records_read_back_with_their_title() {
        let old = r#"{"role":"removed","title":"Old role","model":"hal.claude:opus","reason":"r"}"#;
        let back = Record::from_json(&Value::parse(old).unwrap()).unwrap();
        assert_eq!((back.title.as_str(), back.account), ("Old role", None));
    }

    #[test]
    fn older_shipped_prompts_are_upgraded_and_edited_ones_kept() {
        let mut roles = Roles::default();
        for (id, old) in prompts::stage1::ALL {
            old.clone_into(&mut roles.get_mut(id).unwrap().prompt);
        }
        roles.get_mut("builder").unwrap().prompt = "My own builder prompt.".into();
        assert!(upgrade_prompts(&mut roles));
        assert_eq!(roles.get("builder").unwrap().prompt, "My own builder prompt.");
        for id in ["coordinator", "code-reviewer", "visual-reviewer", "design-challenger"] {
            assert_eq!(roles.get(id).unwrap().prompt, shipped(id).unwrap().prompt, "{id}");
        }
        assert!(!upgrade_prompts(&mut roles), "once");
        let reviewer = &roles.get("code-reviewer").unwrap().prompt;
        assert!(reviewer.contains("hal call orchestrator status --done"));
        let coordinator = &roles.get(COORDINATOR).unwrap().prompt;
        assert!(coordinator.contains("--role <id> --model <the model chosen>"));
        assert!(coordinator.contains("no agent files"));
    }

    #[test]
    fn the_stage2_coordinator_gets_the_first_run_step_and_an_edited_one_is_kept() {
        let mut roles = Roles::default();
        prompts::stage2::COORDINATOR.clone_into(&mut roles.get_mut(COORDINATOR).unwrap().prompt);
        assert!(upgrade_prompts(&mut roles));
        let now = &roles.get(COORDINATOR).unwrap().prompt;
        assert_eq!(now, shipped(COORDINATOR).unwrap().prompt);
        assert!(now.contains("On the first run in a project"), "{now}");
        assert!(now.contains("set-models"), "{now}");

        // Already current: nothing to save.
        assert!(!upgrade_prompts(&mut roles));
        assert!(!upgrade_prompts(&mut Roles::default()), "a fresh install");

        let edited = format!("{}\n- My own rule.", prompts::stage2::COORDINATOR);
        roles.get_mut(COORDINATOR).unwrap().prompt.clone_from(&edited);
        assert!(!upgrade_prompts(&mut roles));
        assert_eq!(roles.get(COORDINATOR).unwrap().prompt, edited);
    }

    #[test]
    fn the_stage5_coordinator_sets_up_the_roles_of_the_project() {
        let mut roles = Roles::default();
        prompts::stage5::COORDINATOR.clone_into(&mut roles.get_mut(COORDINATOR).unwrap().prompt);
        assert!(upgrade_prompts(&mut roles));
        let now = &roles.get(COORDINATOR).unwrap().prompt;
        assert!(now.contains("set up the roles of this project"), "{now}");
        assert!(now.contains("change only this project's roles"), "{now}");
        let edited = format!("{}\n- Mine.", prompts::stage5::COORDINATOR);
        roles.get_mut(COORDINATOR).unwrap().prompt.clone_from(&edited);
        assert!(!upgrade_prompts(&mut roles));
        assert_eq!(roles.get(COORDINATOR).unwrap().prompt, edited);
    }

    #[test]
    fn every_shipped_prompt_has_the_same_shape() {
        for s in &SHIPPED {
            for part in
                ["Role: ", "\nInputs: ", "\nRules:\n", "\nSteps:\n", "\nStop when: ", "\nReport: "]
            {
                assert!(s.prompt.contains(part), "{} lacks {part:?}", s.id);
            }
        }
    }
}
