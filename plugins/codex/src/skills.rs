//! Codex resolves an explicit skill by name and by its SKILL.md path.
//!
//! Imported skills ([`Setup`]) are checked before the thread starts: a
//! failure then stops the process ([`Next::Failed`]). Once the thread runs
//! (settled), a failure keeps the process and its roots ([`Next::Kept`]),
//! and what the app offers (the `/` menu, `/name` and `$name` routing) is
//! only what's verified: Codex's own skills, and imported ones listed under
//! the name and folder chosen for them ([`Setup::verified`]). Accepted
//! residual: until the next start, Codex itself may still show the model an
//! import it renamed (one that was eligible when chosen) under its new name.
//! Names of Codex's own, disabled and built-in skills are reserved at start,
//! and for routing always.
use std::collections::{BTreeMap, BTreeSet};

use hal_sdk::{
    SlashCommand,
    agent::{ImportedSkill, ImportedSkills},
    host,
    json::Value,
};

use crate::rpc::{object, str_field, string};

/// The requests that set up a Codex process's skills, by what they're for
/// (the purpose a session's pending request is kept under).
pub const TRUST: &str = "skills-trust";
pub const ROOTS_BASE: &str = "skill-roots-base";
pub const LIST_BASE: &str = "skills-base";
pub const ROOTS: &str = "skill-roots";
pub const LIST: &str = "skills";

/// Whether `purpose` is one of [`Setup`]'s requests: turns wait for them.
pub fn is_setup(purpose: &str) -> bool {
    matches!(purpose, TRUST | ROOTS_BASE | LIST_BASE | ROOTS | LIST)
}

/// Setting up a Codex process's skills: the app's skill root, and the
/// imported skills it may have (`ImportedSkills`), in the order the SDK
/// describes:
///
/// 1. With imports from the repository, `config/read`: is the checkout a
///    trusted project? If not (or it can't tell), only home skills.
/// 2. The app's root alone, and a `skills/list`: what Codex has itself. If
///    either fails, or the list isn't complete for the folder, no imports.
/// 3. The app's root and each chosen skill's folder, and the final list,
///    checked (every list, `skills/changed` ones too): a chosen skill Codex
///    names differently is dropped and the roots set again; once settled,
///    one that can't be is kept but not offered.
///
/// Kept with the session, so a reload carries on (and restores the roots).
#[derive(Clone, Debug, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent persisted facts: trust, one correction, settled, an unreadable last list"
)]
pub struct Setup {
    pub cwd: String,
    /// The app's skills folder (`skills_dir`).
    pub builtin: Option<String>,
    /// Imports not yet chosen from.
    pub imports: Option<ImportedSkills>,
    /// Codex trusts the checkout (step 1).
    pub trusted: bool,
    /// The imported skills it has, as extra roots.
    pub chosen: Vec<ImportedSkill>,
    /// One wrong name was put right already: the next failure falls back.
    pub corrected: bool,
    /// Imported skills taken off again: a list showing one isn't right.
    pub removed: Vec<String>,
    /// How far it fell back after something failed: 1, the app's root
    /// only; 2, no extra roots (only when setting them failed: a wrong
    /// list isn't the app root's doing); 3, it gave up.
    pub fallback: u8,
    /// It was done once: its thread may be running on it, so a later list
    /// (`skills/changed`) never fails it, it only takes imports off.
    pub settled: bool,
    /// Settled, and the last list couldn't be read: no imported skill is
    /// offered until one that can confirms them.
    pub suspect: bool,
}
hal_sdk::persist!(Setup {
    cwd,
    builtin,
    imports,
    trusted,
    chosen,
    corrected,
    removed,
    fallback,
    settled,
    suspect
});

/// What comes after a [`Setup`] step.
#[derive(Debug, PartialEq)]
pub enum Next {
    /// Send this request: (purpose, method, params).
    Request(&'static str, &'static str, Value),
    /// Done: the last answer was the final list.
    Done,
    /// Settled, and something failed (a refused set, a list that can't be
    /// read): the roots stay as they are, and what's offered keeps only
    /// what's still verified ([`Setup::verified`]); its thread goes on.
    Kept,
    /// Imported skills may still be set and it can't take them off: this
    /// app-server mustn't run a turn (see [`Setup::failed`]).
    Failed,
}

impl Setup {
    pub fn new(cwd: &str, builtin: Option<String>, imports: Option<ImportedSkills>) -> Self {
        Self {
            cwd: cwd.to_owned(),
            builtin,
            imports: imports.filter(|i| !i.skills.is_empty()),
            ..Self::default()
        }
    }

    /// The first request.
    pub fn start(&self) -> Next {
        match &self.imports {
            Some(imports) if imports.skills.iter().any(|s| s.scope == "repo") => {
                Next::Request(TRUST, "config/read", trust_query(&self.cwd))
            }
            Some(_) => self.baseline(),
            None => self.roots(),
        }
    }

    /// Set the roots again, then list (after a reload, a `skills/changed`).
    pub fn restore(&self) -> Next {
        self.roots()
    }

    fn baseline(&self) -> Next {
        if self.builtin.is_some() {
            Next::Request(ROOTS_BASE, "skills/extraRoots/set", self.extra_roots(false))
        } else {
            Next::Request(LIST_BASE, "skills/list", list(&self.cwd))
        }
    }

    /// Set the roots it should have now, always explicitly (an empty list
    /// takes off any set before).
    fn roots(&self) -> Next {
        Next::Request(ROOTS, "skills/extraRoots/set", self.extra_roots(true))
    }

    /// Something failed: take the imported skills off and set what's left.
    /// When setting roots failed (`set_failed`) the app's root comes off
    /// next too; a list still showing them after they came off means they
    /// can't be: [`Next::Failed`]. Once settled (its thread runs), nothing
    /// changes: the roots stay as they are, logged, and only what's verified
    /// is offered ([`Setup::verified`]).
    fn fall_back(&mut self, set_failed: bool) -> Next {
        if self.settled {
            log("[codex] couldn't confirm its imported skills: offering only verified ones");
            return Next::Kept;
        }
        self.removed.extend(self.chosen.drain(..).map(|s| s.path));
        self.fallback = if set_failed || self.fallback == 0 { self.fallback + 1 } else { 3 };
        if self.fallback >= 3 {
            log("[codex] couldn't take its imported skills off again");
            return Next::Failed;
        }
        log("[codex] couldn't confirm its imported skills: falling back to its own");
        self.roots()
    }

    /// `skills/extraRoots/set`: the app's skills and, `with_chosen`, each
    /// chosen skill's own folder.
    fn extra_roots(&self, with_chosen: bool) -> Value {
        let builtin =
            self.builtin.as_deref().filter(|_| self.fallback < 2).map(|d| format!("{d}/skills"));
        let chosen = self.chosen.iter().filter(|_| with_chosen).map(|s| s.path.clone());
        let roots = builtin.into_iter().chain(chosen).map(|r| string(&r)).collect();
        object([("extraRoots", Value::Array(roots))])
    }

    /// Whether a listed skill (`name`, its SKILL.md `path`) may be offered
    /// (the `/` menu, mentions): Codex's own, or an imported one under the
    /// name and folder chosen for it. One from a folder imported under
    /// another name, or taken off again, isn't, whatever Codex shows.
    pub fn verified(&self, name: &str, path: &str) -> bool {
        let inside = |folder: &str| path.starts_with(&format!("{folder}/"));
        if let Some(chosen) = self.chosen.iter().find(|c| inside(&c.path)) {
            return !self.suspect
                && chosen.name == name
                && path == format!("{}/SKILL.md", chosen.path);
        }
        !self.removed.iter().any(|r| inside(r))
    }

    /// Whether `result` (a `skills/list` answer) is complete for its folder,
    /// with no error that may be about a chosen or removed package: one
    /// whose verified skills can be offered as they are.
    pub fn readable(&self, result: &Value) -> bool {
        listing(result, &self.cwd, &Errors::About(&self.mine())).is_some()
    }

    /// The chosen and removed package folders.
    fn mine(&self) -> Vec<&str> {
        self.chosen
            .iter()
            .map(|s| s.path.as_str())
            .chain(self.removed.iter().map(String::as_str))
            .collect()
    }

    /// The answer `message` to the request sent for `purpose`.
    pub fn answer(&mut self, purpose: &str, message: &Value) -> Next {
        let next = self.step(purpose, message);
        if next == Next::Done {
            self.settled = true;
        }
        next
    }

    fn step(&mut self, purpose: &str, message: &Value) -> Next {
        let result = message.get("result").filter(|_| message.get("error").is_none());
        match purpose {
            TRUST => {
                let paths = self.imports.as_ref().map(|i| &i.trust_paths[..]).unwrap_or_default();
                self.trusted = result.is_some_and(|r| trusts(r, paths));
                self.baseline()
            }
            ROOTS_BASE if result.is_none() => {
                // Without its own root set, what it has can't be told apart.
                self.imports = None;
                Next::Request(LIST, "skills/list", list(&self.cwd))
            }
            ROOTS_BASE => Next::Request(LIST_BASE, "skills/list", list(&self.cwd)),
            LIST_BASE => {
                let imports = self.imports.take();
                self.chosen = match (result, imports) {
                    (Some(listed), Some(imports)) => {
                        select(listed, &self.cwd, &imports, self.trusted).unwrap_or_default()
                    }
                    _ => Vec::new(),
                };
                self.roots()
            }
            ROOTS if result.is_none() && !(self.chosen.is_empty() && self.removed.is_empty()) => {
                self.fall_back(true)
            }
            ROOTS => Next::Request(LIST, "skills/list", list(&self.cwd)),
            LIST if self.chosen.is_empty() && self.removed.is_empty() => Next::Done,
            LIST => {
                // A chosen package shown under another name is contradicted,
                // whatever else the list holds (errors included): never
                // offered again.
                let renamed =
                    result.map(|r| renamed(r, &self.cwd, &self.chosen)).unwrap_or_default();
                // Taken off before this list: still there means stale.
                let taken_off = self.removed.clone();
                self.removed.extend(renamed.iter().cloned());
                self.chosen.retain(|s| !renamed.contains(&s.path));
                // Only a complete list for this folder, with no error that
                // may be about a chosen or removed package, confirms anything.
                // One that can't, once settled, suspends the imports' routes
                // until one that can ([`Setup::suspect`]).
                let mine = self.mine();
                let Some(listed) =
                    result.and_then(|r| listing(r, &self.cwd, &Errors::About(&mine)))
                else {
                    self.suspect = self.settled;
                    return self.fall_back(false);
                };
                self.suspect = false;
                let mut wrong = mismatched(&listed, &self.chosen);
                let stale = still_listed(&listed, &taken_off);
                if wrong.is_empty() && renamed.is_empty() && !stale {
                    return Next::Done;
                }
                // What the list contradicts is never offered again, whatever
                // comes next (so routes drop it before anything is sent).
                self.removed.extend(wrong.iter().cloned());
                self.chosen.retain(|s| !wrong.contains(&s.path));
                wrong.extend(renamed);
                if stale || self.corrected || self.fallback > 0 {
                    return self.fall_back(false);
                }
                log(&format!(
                    "[codex] {} imported skills listed under other names: left out",
                    wrong.len()
                ));
                self.corrected = true;
                self.roots()
            }
            _ => Next::Done,
        }
    }
}

/// The plugin's log (not in native unit tests, which have no host).
fn log(message: &str) {
    if cfg!(target_arch = "wasm32") {
        host::log(message);
    }
}

fn trust_query(cwd: &str) -> Value {
    object([("includeLayers", Value::Bool(true)), ("cwd", string(cwd))])
}

/// Whether Codex trusts the checkout, from its config (a `config/read`
/// answer with layers) and `keys` (`ImportedSkills::trust_paths`: the
/// entries Codex looks the folder up under, in its order: the folder
/// resolved and as given, then its repository's root likewise). As Codex
/// does (`get_active_project`), the first entry it has decides, even one
/// without a trust level, and only `trusted` trusts; folders in between
/// never count. A project layer Codex disabled vetoes it; its absence
/// proves nothing.
pub fn trusts(config: &Value, keys: &[String]) -> bool {
    let Some(projects) = config.get("config").and_then(|c| c.get("projects")) else {
        return false;
    };
    let disabled = config
        .get("layers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|layer| layer.get("disabledReason").is_some_and(|r| r != &Value::Null));
    if disabled {
        return false;
    }
    keys.iter()
        .find_map(|key| projects.get(key))
        .is_some_and(|project| str_field(project, "trust_level").as_deref() == Some("trusted"))
}

/// The chosen packages a `skills/list` answer for `cwd` shows under another
/// name (at their own SKILL.md): read even from a list with errors, which
/// can't say a package is missing but can say how one is named.
fn renamed(result: &Value, cwd: &str, chosen: &[ImportedSkill]) -> Vec<String> {
    let listed: Vec<(String, String)> = result
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|e| e.get("cwd").and_then(Value::as_str) == Some(cwd))
        .flat_map(|e| e.get("skills").and_then(Value::as_array).into_iter().flatten())
        .filter_map(|s| Some((str_field(s, "path")?, str_field(s, "name")?)))
        .collect();
    chosen
        .iter()
        .filter(|c| {
            let file = format!("{}/SKILL.md", c.path);
            listed.iter().any(|(path, name)| *path == file && *name != c.name)
        })
        .map(|c| c.path.clone())
        .collect()
}

/// Which errors in a skill list make it incomplete (see [`listing`]).
enum Errors<'a> {
    /// Any: the baseline, whose names it reserves, must be whole.
    Any,
    /// Only those that may be about these package folders (an error without
    /// a path may be about anything): one being written elsewhere doesn't
    /// say whether these are there.
    About(&'a [&'a str]),
}

/// The skills (path, name) of a `skills/list` answer for `cwd`, if it's
/// complete: an entry for it, each skill with both, and no error that
/// counts (`errors`).
fn listing(listed: &Value, cwd: &str, errors: &Errors<'_>) -> Option<Vec<(String, String)>> {
    let entry = listed
        .get("data")
        .and_then(Value::as_array)?
        .iter()
        .find(|e| e.get("cwd").and_then(Value::as_str) == Some(cwd))?;
    let counting = entry
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|error| match errors {
            Errors::Any => true,
            Errors::About(folders) => str_field(error, "path").is_none_or(|path| {
                folders.iter().any(|f| path == *f || path.starts_with(&format!("{f}/")))
            }),
        })
        .count();
    if counting > 0 {
        log(&format!("[codex] {counting} errors in its skill list"));
        return None;
    }
    entry
        .get("skills")
        .and_then(Value::as_array)?
        .iter()
        .map(|skill| Some((str_field(skill, "path")?, str_field(skill, "name")?)))
        .collect()
}

/// Whether the list still has a skill from one of `removed`.
fn still_listed(listed: &[(String, String)], removed: &[String]) -> bool {
    listed.iter().any(|(path, _)| removed.iter().any(|r| *path == format!("{r}/SKILL.md")))
}

/// The imported skills Codex should get, given what it lists itself for
/// `cwd` (`listed`, a `skills/list` answer without them: its own, enabled
/// or not, and the app's): home ones and, if it trusts the checkout,
/// repository ones; none only the user may invoke (Codex can't be told);
/// those whose names are free, first one first. `None` if the list isn't
/// complete for `cwd` (no entry for it, or errors in it): then none.
pub fn select(
    listed: &Value,
    cwd: &str,
    imports: &ImportedSkills,
    trusted: bool,
) -> Option<Vec<ImportedSkill>> {
    let native = listing(listed, cwd, &Errors::Any)?;
    let mut passable = imports.passable(trusted, false);
    // One Codex finds itself (perhaps reading its name differently) is
    // never an import.
    passable.skills.retain(|s| {
        let file = format!("{}/SKILL.md", s.path);
        !native.iter().any(|(path, _)| *path == file)
    });
    Some(passable.select(native.into_iter().map(|(_, name)| name)).into_iter().cloned().collect())
}

/// The chosen skills' folders that the final list (`listed`, see
/// [`listing`]) doesn't have under the chosen name.
fn mismatched(skills: &[(String, String)], chosen: &[ImportedSkill]) -> Vec<String> {
    chosen
        .iter()
        .filter(|c| {
            let file = format!("{}/SKILL.md", c.path);
            !skills.iter().any(|(path, name)| *path == file && *name == c.name)
        })
        .map(|c| c.path.clone())
        .collect()
}

pub fn list(cwd: &str) -> Value {
    object([("cwds", Value::Array(vec![string(cwd)]))])
}

/// The skills of a `skills/list` answer for `cwd` that `setup` verifies
/// ([`Setup::verified`]), enabled ones only: as commands, and by name.
pub fn catalog(
    cwd: &str,
    result: &Value,
    setup: &Setup,
) -> (Vec<SlashCommand>, BTreeMap<String, String>) {
    let mut paths = BTreeMap::new();
    let mut commands = Vec::new();
    for entry in result.get("data").and_then(Value::as_array).into_iter().flatten() {
        if entry.get("cwd").and_then(Value::as_str) != Some(cwd) {
            continue;
        }
        for skill in entry.get("skills").and_then(Value::as_array).into_iter().flatten() {
            if skill.get("enabled") != Some(&Value::Bool(true)) {
                continue;
            }
            let (Some(name), Some(path)) = (str_field(skill, "name"), str_field(skill, "path"))
            else {
                continue;
            };
            if paths.contains_key(&name) || !setup.verified(&name, &path) {
                continue;
            }
            paths.insert(name.clone(), path);
            commands.push(SlashCommand {
                name,
                description: str_field(skill, "description").unwrap_or_default(),
                argument_hint: String::new(),
            });
        }
    }
    (commands, paths)
}

pub fn publish(cwd: &str, result: &Value, setup: &Setup) -> BTreeMap<String, String> {
    let (commands, paths) = catalog(cwd, result, setup);
    if let Err(e) =
        host::agent_project_commands(cwd, &commands, &paths.keys().cloned().collect::<Vec<_>>())
    {
        host::log(&format!("[codex] project skills: {e}"));
    }
    paths
}

pub fn with_mentions(input: Value, paths: &BTreeMap<String, String>) -> Value {
    let Value::Array(mut blocks) = input else { return input };
    let mut mentions = BTreeSet::new();
    for block in &blocks {
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        for word in block.get("text").and_then(Value::as_str).unwrap_or_default().split_whitespace()
        {
            // The composer inserts /name for a selected skill. Accept Codex's native $name too.
            if let Some(name) = word.strip_prefix('/').or_else(|| word.strip_prefix('$'))
                && let Some(path) = paths.get(name)
            {
                mentions.insert((name.to_owned(), path));
            }
        }
    }
    blocks.extend(mentions.into_iter().map(|(name, path)| {
        object([("type", string("skill")), ("name", string(&name)), ("path", string(path))])
    }));
    Value::Array(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CWD: &str = "/tmp/example-app";

    fn skill(name: &str, path: &str, scope: &str) -> ImportedSkill {
        ImportedSkill {
            name: name.into(),
            path: path.into(),
            scope: scope.into(),
            ..Default::default()
        }
    }

    fn imports(skills: Vec<ImportedSkill>) -> ImportedSkills {
        ImportedSkills { version: 1, generation: 1, skills, trust_paths: vec![CWD.into()] }
    }

    /// What Codex lists itself: `deploy` (found in `.agents/skills`), `lint`
    /// turned off, and the app's `ui-plugins`.
    fn native() -> Value {
        Value::parse(r#"{"data":[{"cwd":"/tmp/example-app","errors":[],"skills":[
            {"name":"deploy","path":"/tmp/example-app/.agents/skills/deploy/SKILL.md","enabled":true},
            {"name":"lint","path":"/tmp/lint/SKILL.md","enabled":false},
            {"name":"ui-plugins","path":"/tmp/data/agent-skills/skills/ui-plugins/SKILL.md","enabled":true}]}]}"#)
        .unwrap()
    }

    #[test]
    fn its_own_skills_win_and_imports_come_once() {
        let imports = imports(vec![
            skill("deploy", "/tmp/example-app/.claude/skills/deploy", "repo"),
            skill("Deploy", "/tmp/example-app/.agents/skills/deploy", "repo"),
            skill("release", "/tmp/example-app/.claude/skills/release", "repo"),
            skill("lint", "/tmp/home/.claude/skills/lint", "home"),
            skill("UI-Plugins", "/tmp/home/.claude/skills/ui", "home"),
            skill("notes", "/tmp/home/.claude/skills/notes", "home"),
        ]);
        let chosen = select(&native(), CWD, &imports, true).unwrap();
        let paths: Vec<_> = chosen.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(
            paths,
            ["/tmp/example-app/.claude/skills/release", "/tmp/home/.claude/skills/notes"]
        );
    }

    #[test]
    fn repository_skills_need_a_trusted_project() {
        let imports = imports(vec![
            skill("release", "/tmp/example-app/.claude/skills/release", "repo"),
            skill("notes", "/tmp/home/.claude/skills/notes", "home"),
        ]);
        let chosen = select(&native(), CWD, &imports, false).unwrap();
        assert_eq!(chosen.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["notes"]);
        let config = Value::parse(r#"{"config":{"projects":{"/tmp/example-app":{"trust_level":"trusted"},"/tmp/other":{"trust_level":"untrusted"}}}}"#).unwrap();
        assert!(trusts(&config, &[CWD.into()]));
        assert!(!trusts(&config, &["/tmp/other".into()]));
        assert!(!trusts(&config, &["/tmp/nowhere".into()]));
        assert!(!trusts(&Value::Null, &[CWD.into()]));
        // The setup asks for trust first, and without it takes home skills only.
        let mut setup = Setup::new(CWD, Some("/tmp/data/agent-skills".into()), Some(imports));
        assert!(matches!(setup.start(), Next::Request(TRUST, "config/read", _)));
        let untrusted = Value::parse(r#"{"result":{"config":{"projects":{}}}}"#).unwrap();
        assert!(matches!(setup.answer(TRUST, &untrusted), Next::Request(ROOTS_BASE, ..)));
        let ok = Value::parse(r#"{"result":{}}"#).unwrap();
        assert!(matches!(setup.answer(ROOTS_BASE, &ok), Next::Request(LIST_BASE, ..)));
        let listed = object([("result", native())]);
        let Next::Request(ROOTS, _, roots) = setup.answer(LIST_BASE, &listed) else {
            panic!("roots next")
        };
        assert_eq!(
            roots,
            object([(
                "extraRoots",
                Value::Array(vec![
                    string("/tmp/data/agent-skills/skills"),
                    string("/tmp/home/.claude/skills/notes"),
                ])
            )])
        );
    }

    #[test]
    fn manual_only_skills_and_incomplete_lists_import_nothing() {
        let mut manual = skill("by-hand", "/tmp/home/.claude/skills/by-hand", "home");
        manual.manual_only = true;
        let imports =
            imports(vec![manual, skill("notes", "/tmp/home/.claude/skills/notes", "home")]);
        let chosen = select(&native(), CWD, &imports, true).unwrap();
        assert_eq!(chosen.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["notes"]);
        // No list, another folder's, or errors in it: none.
        assert_eq!(select(&Value::Null, CWD, &imports, true), None);
        let other = Value::parse(r#"{"data":[{"cwd":"/tmp/other","skills":[]}]}"#).unwrap();
        assert_eq!(select(&other, CWD, &imports, true), None);
        let broken = Value::parse(
            r#"{"data":[{"cwd":"/tmp/example-app","errors":[{"message":"bad"}],"skills":[]}]}"#,
        )
        .unwrap();
        assert_eq!(select(&broken, CWD, &imports, true), None);
        // The app's root couldn't be set: no imports, straight to the list.
        let mut setup = Setup::new(CWD, Some("/tmp/data/agent-skills".into()), Some(imports));
        assert!(matches!(setup.start(), Next::Request(ROOTS_BASE, ..)));
        let failed = Value::parse(r#"{"error":{"message":"no"}}"#).unwrap();
        assert!(matches!(setup.answer(ROOTS_BASE, &failed), Next::Request(LIST, ..)));
        assert!(setup.imports.is_none() && setup.chosen.is_empty());
    }

    fn roots_of(next: Next) -> Value {
        let Next::Request(ROOTS, "skills/extraRoots/set", roots) = next else {
            panic!("expected roots, got {next:?}")
        };
        roots
    }

    fn extra(roots: &[&str]) -> Value {
        object([("extraRoots", Value::Array(roots.iter().map(|r| string(r)).collect()))])
    }

    fn listing(skills: &[(&str, &str)]) -> Value {
        let skills = skills
            .iter()
            .map(|(name, path)| object([("name", string(name)), ("path", string(path))]))
            .collect();
        object([(
            "result",
            object([(
                "data",
                Value::Array(vec![object([
                    ("cwd", string(CWD)),
                    ("skills", Value::Array(skills)),
                ])]),
            )]),
        )])
    }

    #[test]
    fn a_skill_listed_under_another_name_is_dropped() {
        let mut setup = Setup::new(CWD, None, None);
        setup.chosen = vec![
            skill("release", "/tmp/example-app/.claude/skills/release", "repo"),
            skill("notes", "/tmp/home/.claude/skills/notes", "home"),
        ];
        let listed = listing(&[
            ("release-notes", "/tmp/example-app/.claude/skills/release/SKILL.md"),
            ("notes", "/tmp/home/.claude/skills/notes/SKILL.md"),
        ]);
        let roots = roots_of(setup.answer(LIST, &listed));
        assert_eq!(roots, extra(&["/tmp/home/.claude/skills/notes"]));
        assert!(matches!(setup.answer(ROOTS, &listing(&[])), Next::Request(LIST, ..)));
        let fixed = listing(&[("notes", "/tmp/home/.claude/skills/notes/SKILL.md")]);
        assert_eq!(setup.answer(LIST, &fixed), Next::Done);
        // Every list is checked: the dropped one coming back once its thread
        // runs leaves the session as it is, and isn't offered.
        assert_eq!(setup.answer(LIST, &listed), Next::Kept);
        assert!(
            !setup.verified("release-notes", "/tmp/example-app/.claude/skills/release/SKILL.md")
        );
        // Setups always set their roots explicitly, even to none.
        assert_eq!(roots_of(Setup::new(CWD, None, None).start()), extra(&[]));
        assert_eq!(
            roots_of(Setup::new(CWD, Some("/tmp/d".into()), None).start()),
            extra(&["/tmp/d/skills"])
        );
    }

    #[test]
    fn a_mismatch_clears_the_roots_and_a_failed_set_falls_back() {
        // The only imported skill is listed under another name: its root
        // comes off, leaving an explicitly empty list.
        let mut setup = Setup::new(CWD, None, None);
        setup.chosen = vec![skill("release", "/tmp/example-app/.claude/skills/release", "repo")];
        let renamed = listing(&[("other", "/tmp/example-app/.claude/skills/release/SKILL.md")]);
        assert_eq!(roots_of(setup.answer(LIST, &renamed)), extra(&[]));
        // That set fails: fall back, then the setup has failed (it can't
        // say the roots are off), never done.
        let failed = Value::parse(r#"{"error":{"message":"no"}}"#).unwrap();
        assert_eq!(roots_of(setup.answer(ROOTS, &failed)), extra(&[]));
        assert_eq!(setup.fallback, 1);
        assert_eq!(roots_of(setup.answer(ROOTS, &failed)), extra(&[]));
        assert_eq!(setup.answer(ROOTS, &failed), Next::Failed);

        // With the app's root: a failed first set takes the imports off and
        // keeps the app's root; then a complete list without them is done.
        let mut setup = Setup::new(CWD, Some("/tmp/d".into()), None);
        setup.chosen = vec![skill("notes", "/tmp/home/.claude/skills/notes", "home")];
        assert_eq!(roots_of(setup.answer(ROOTS, &failed)), extra(&["/tmp/d/skills"]));
        assert!(setup.chosen.is_empty());
        assert!(matches!(setup.answer(ROOTS, &listing(&[])), Next::Request(LIST, ..)));
        assert_eq!(setup.answer(LIST, &listing(&[])), Next::Done);
    }

    #[test]
    fn a_running_session_is_never_failed_by_a_later_list() {
        let notes = || vec![skill("notes", "/tmp/home/.claude/skills/notes", "home")];
        let mut setup = Setup::new(CWD, Some("/tmp/d".into()), None);
        setup.chosen = notes();
        let fine = listing(&[("notes", "/tmp/home/.claude/skills/notes/SKILL.md")]);
        assert_eq!(setup.answer(LIST, &fine), Next::Done);
        assert!(setup.settled);
        // Someone writes a skill without a description: Codex lists errors,
        // and still the chosen skill under its name. Nothing changes.
        let with_errors = Value::parse(&format!(
            r#"{{"result":{{"data":[{{"cwd":"{CWD}","errors":[{{"path":"/tmp/x/SKILL.md","message":"missing field `description`"}}],
            "skills":[{{"name":"notes","path":"/tmp/home/.claude/skills/notes/SKILL.md"}}]}}]}}}}"#
        ))
        .unwrap();
        assert_eq!(setup.answer(LIST, &with_errors), Next::Done);
        assert_eq!(setup.chosen, notes());
        assert_eq!(setup.fallback, 0);
        // A list that can't confirm anything: kept as it is, never failed.
        let empty = Value::parse(r#"{"result":{"data":[]}}"#).unwrap();
        assert_eq!(setup.answer(LIST, &empty), Next::Kept);
        assert_eq!(setup.chosen, notes());
        // Nor a refused set.
        let failed = Value::parse(r#"{"error":{"message":"no"}}"#).unwrap();
        assert_eq!(setup.answer(ROOTS, &failed), Next::Kept);
        // The baseline still refuses a list with errors.
        let imports = imports(notes());
        assert_eq!(select(with_errors.get("result").unwrap(), CWD, &imports, true), None);
    }

    #[test]
    fn an_error_that_may_be_about_a_removed_package_proves_nothing() {
        let release = "/tmp/example-app/.claude/skills/release";
        let mut setup = Setup::new(CWD, Some("/tmp/d".into()), None);
        setup.chosen = vec![skill("release", release, "repo")];
        // Listed under another name: it comes off.
        let renamed = listing(&[("other", &format!("{release}/SKILL.md"))]);
        assert_eq!(roots_of(setup.answer(LIST, &renamed)), extra(&["/tmp/d/skills"]));
        assert_eq!(setup.removed, [release]);
        // Gone from the list, but with a parse error on that very package
        // (or one without a path): not proof, so not done, and not settled.
        for error in [
            format!(r#"{{"path":"{release}/SKILL.md","message":"bad"}}"#),
            r#"{"message":"bad"}"#.into(),
        ] {
            let mut setup = setup.clone();
            let list = Value::parse(&format!(
                r#"{{"result":{{"data":[{{"cwd":"{CWD}","errors":[{error}],"skills":[]}}]}}}}"#
            ))
            .unwrap();
            assert_ne!(setup.answer(LIST, &list), Next::Done);
            assert!(!setup.settled);
        }
        // An error about a package elsewhere doesn't stop the proof.
        let elsewhere = Value::parse(&format!(
            r#"{{"result":{{"data":[{{"cwd":"{CWD}","errors":[{{"path":"/tmp/example-app/.agents/skills/draft/SKILL.md","message":"bad"}}],"skills":[]}}]}}}}"#
        ))
        .unwrap();
        assert_eq!(setup.answer(LIST, &elsewhere), Next::Done);
    }

    #[test]
    fn removal_is_confirmed_only_by_a_complete_list_and_keeps_the_app_root() {
        let failed = Value::parse(r#"{"error":{"message":"no"}}"#).unwrap();
        let notes = || vec![skill("notes", "/tmp/home/.claude/skills/notes", "home")];
        // A failed or incomplete final list: the imports come off, the app's
        // root stays (a list isn't its doing).
        for bad in [
            failed,
            Value::parse(r#"{"result":{"data":[]}}"#).unwrap(),
            Value::parse(r#"{"result":{"data":[{"cwd":"/tmp/elsewhere","skills":[]}]}}"#).unwrap(),
        ] {
            let mut setup = Setup::new(CWD, Some("/tmp/d".into()), None);
            setup.chosen = notes();
            assert_eq!(roots_of(setup.answer(LIST, &bad)), extra(&["/tmp/d/skills"]));
            // Another such list can't confirm they're off: failed.
            assert!(matches!(
                setup.answer(ROOTS, &object([("result", object([]))])),
                Next::Request(LIST, ..)
            ));
            assert_eq!(setup.answer(LIST, &bad), Next::Failed);
        }
        // Still listed after it came off: failed, with the app's root kept
        // until then.
        let mut setup = Setup::new(CWD, Some("/tmp/d".into()), None);
        setup.chosen = notes();
        let wrong = listing(&[("note", "/tmp/home/.claude/skills/notes/SKILL.md")]);
        assert_eq!(roots_of(setup.answer(LIST, &wrong)), extra(&["/tmp/d/skills"]));
        assert_eq!(roots_of(setup.answer(LIST, &wrong)), extra(&["/tmp/d/skills"]));
        assert_eq!(setup.fallback, 1);
        assert_eq!(setup.answer(LIST, &wrong), Next::Failed);
    }

    #[test]
    fn a_package_codex_finds_itself_is_never_imported() {
        // Read as `deploy` here, as `deploy-tool` by Codex: still its own.
        let listed = Value::parse(r#"{"data":[{"cwd":"/tmp/example-app","errors":[],"skills":[
            {"name":"deploy-tool","path":"/tmp/example-app/.agents/skills/deploy/SKILL.md","enabled":true}]}]}"#)
        .unwrap();
        let imports = imports(vec![
            skill("deploy", "/tmp/example-app/.agents/skills/deploy", "repo"),
            skill("notes", "/tmp/home/.claude/skills/notes", "home"),
        ]);
        let chosen = select(&listed, CWD, &imports, true).unwrap();
        assert_eq!(chosen.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["notes"]);
    }

    #[test]
    fn trust_is_decided_as_codex_decides_it() {
        // With or without a project config layer (Codex adds one only when
        // the folder has a `.codex/`); an enabled one proves nothing.
        for layers in ["[]", r#"[{"name":{"type":"project"}}]"#] {
            let config = |projects: &str| {
                Value::parse(&format!(
                    r#"{{"config":{{"projects":{projects}}},"layers":{layers}}}"#
                ))
                .unwrap()
            };
            // The folder resolved and as given, then the root likewise.
            let keys: Vec<String> = [
                "/private/tmp/repo/pkg/app",
                "/tmp/repo/pkg/app",
                "/private/tmp/repo",
                "/tmp/repo",
            ]
            .map(String::from)
            .into();
            let trusted = |p: &str| format!(r#""{p}":{{"trust_level":"trusted"}}"#);
            let untrusted = |p: &str| format!(r#""{p}":{{"trust_level":"untrusted"}}"#);
            // Root trusted, folder not listed: trusted.
            assert!(trusts(&config(&format!("{{{}}}", trusted("/tmp/repo"))), &keys));
            // Root trusted, folder untrusted: not.
            let both = format!("{{{},{}}}", trusted("/tmp/repo"), untrusted("/tmp/repo/pkg/app"));
            assert!(!trusts(&config(&both), &keys));
            // Root untrusted, folder trusted: trusted.
            let both =
                format!("{{{},{}}}", untrusted("/private/tmp/repo"), trusted("/tmp/repo/pkg/app"));
            assert!(trusts(&config(&both), &keys));
            // Only a folder in between trusted: not.
            assert!(!trusts(&config(&format!("{{{}}}", trusted("/tmp/repo/pkg"))), &keys));
            // The folder listed without a level hides the trusted root.
            let both = format!(r#"{{{},"/tmp/repo/pkg/app":{{}}}}"#, trusted("/tmp/repo"));
            assert!(!trusts(&config(&both), &keys));
            // The resolved spelling comes first.
            let both = format!(
                "{{{},{}}}",
                untrusted("/private/tmp/repo/pkg/app"),
                trusted("/tmp/repo/pkg/app")
            );
            assert!(!trusts(&config(&both), &keys));
            // An alias Codex wouldn't look up: not.
            assert!(!trusts(&config(&format!("{{{}}}", trusted("/repo-alias"))), &keys));
        }
        // A project layer Codex disabled vetoes it.
        let disabled = Value::parse(
            r#"{"config":{"projects":{"/tmp/repo":{"trust_level":"trusted"}}},
            "layers":[{"name":{"type":"project"},"disabledReason":"untrusted"}]}"#,
        )
        .unwrap();
        assert!(!trusts(&disabled, &["/tmp/repo".into()]));
    }

    #[test]
    fn an_import_codex_names_otherwise_is_never_offered() {
        let deploy = "/tmp/example-app/.claude/skills/deploy";
        let mut setup = Setup::new(CWD, None, None);
        setup.chosen = vec![skill("deploy", deploy, "repo")];
        setup.settled = true;
        // Codex shows the imported folder as `lint`, the name of one of its
        // own that's disabled.
        let list = Value::parse(&format!(
            r#"{{"data":[{{"cwd":"{CWD}","skills":[
            {{"name":"lint","path":"{deploy}/SKILL.md","enabled":true}},
            {{"name":"lint","path":"/tmp/example-app/.agents/skills/lint/SKILL.md","enabled":false}},
            {{"name":"review","path":"/tmp/example-app/.agents/skills/review/SKILL.md","enabled":true}}]}}]}}"#
        ))
        .unwrap();
        let (commands, paths) = catalog(CWD, &list, &setup);
        assert_eq!(commands.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["review"]);
        // `/lint` and `$lint` route to nothing imported.
        let input = Value::parse(r#"[{"type":"text","text":"Use /lint and $lint"}]"#).unwrap();
        assert_eq!(with_mentions(input, &paths).as_array().unwrap().len(), 1);
        // Under its own name it's offered; once taken off, not.
        assert!(setup.verified("deploy", &format!("{deploy}/SKILL.md")));
        setup.removed = vec![setup.chosen.remove(0).path];
        assert!(!setup.verified("deploy", &format!("{deploy}/SKILL.md")));
    }

    #[test]
    fn mentions_use_only_enabled_skills_for_this_cwd() {
        let list = Value::parse(r#"{"data":[{"cwd":"/p","skills":[{"name":"tasks","path":"/a/SKILL.md","enabled":true,"description":"Track work"},{"name":"hidden","path":"/b","enabled":false}]},{"cwd":"/q","skills":[{"name":"other","path":"/c","enabled":true}]}]}"#).unwrap();
        let (commands, paths) = catalog("/p", &list, &Setup::default());
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].description, "Track work");
        let input =
            Value::parse(r#"[{"type":"text","text":"Use /tasks $tasks /hidden $other"}]"#).unwrap();
        let out = with_mentions(input, &paths);
        assert_eq!(out.as_array().unwrap().len(), 2);
        assert_eq!(
            out.as_array().unwrap()[1],
            object([
                ("type", string("skill")),
                ("name", string("tasks")),
                ("path", string("/a/SKILL.md"))
            ])
        );
    }
}
