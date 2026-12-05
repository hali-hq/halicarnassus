//! Skills from other CLIs' folders ([`ImportedSkills`]), passed on to `agy`.
//!
//! `agy` finds skills itself in `.agents/skills` (and `.agent`, `_agents`,
//! `_agent`) from the folder up to the repository root, in
//! `~/.gemini/config/skills`, `~/.agents/skills`, its plugins and its
//! built-ins. It only loads skills that are real files: a symlinked skill
//! folder is dropped. So each skill chosen for it is copied into a private
//! package (`<package>/.agents/skills/<name>/`), one per process, and the
//! package goes to the workspace (`--add-dir`, `additionalDirectories`).
//! Never a home or config folder: only the copies.
//!
//! A package is a workspace folder to `agy`, and workspace skills win over
//! global and built-in ones of the same name (measured with agy 1.5.25:
//! one named `swarm` hid the built-in, one named like a `~/.agents/skills`
//! skill hid that). So what `agy` has is found first, from `agy` itself
//! ([`Prep`]): the process opens a throwaway session while the package is
//! still empty, and every name its `available_commands_update` lists is
//! reserved. `agy` looks skills up again for each session, so the real
//! session, opened once the copies are made, lists them. Throwaway
//! sessions are remembered for good: nothing they say later counts.
//!
//! - **Trust:** `agy acp` loads a repository's `.agents/skills` whether or
//!   not the folder is trusted (measured), but the `agy` CLI asks whether to
//!   trust a project and keeps the answer in
//!   `~/.gemini/antigravity-cli/settings.json` (`trustedWorkspaces`).
//!   Repository skills pass only when one of the checkout's
//!   [`ImportedSkills::trust_paths`] is listed there, exactly. Anything
//!   that can't be read counts as untrusted. Home skills always pass.
//! - **Copies** are made by the app's CLI (`hal skills stage`, the host's
//!   `skill_stage`), run as a child process: the plugin can't open files,
//!   and a shell can't open them without following links. It opens each
//!   part of a skill relative to its folder without following links,
//!   checks what it opened, bounds entries, depth and bytes as it copies
//!   (only copies that pass count against the package), reads each copy
//!   with the resolver's own rules, and moves the passing ones into the
//!   package in one rename. A copy never makes a skill looser: one that's
//!   only the user's (to the resolver, the copy or Codex's
//!   `agents/openai.yaml`) passes only as a plain
//!   `disable-model-invocation: true`, which `agy` honours (in `/`, not in
//!   the model's list; measured). Same-named candidates are tried in
//!   order, [`MAX_PER_NAME`] at most, until one passes. Output that isn't
//!   complete (a crash, the deadline, an older app) passes nothing: the
//!   package's skills are removed before the session opens.
//! - The checks hold for what `agy` loads when its session opens: the
//!   package is in its workspace, so a turn could change it afterwards.
//! - **Limits:** nothing here defends against someone who can already
//!   write to the user's trusted repository, home skills folders or the
//!   app's data folder (planting files in the package or staging, racing
//!   the copy). A copy or withdrawal that fails leaves at most a stray
//!   folder in the app's own, removed at the next start.
//! - **What's offered** is what `agy` lists for the real session.
//!   Accepted residual: a native skill installed between the throwaway
//!   session and the real one, under the name of a skill passed on, is
//!   hidden by it; the real list is checked against what was copied and
//!   anything unexpected is logged.
use hal_sdk::{
    agent::{ImportedSkill, ImportedSkills},
    json::Value,
};

/// Process id prefixes for the helpers, followed by the owner (a session's
/// or a probe's process id) for those that have one.
pub const TRUST: &str = "skills-trust:";
pub const COPY: &str = "skills-copy:";
/// Removing a package's skills after a copy that didn't finish: its own
/// id, so stopping the copier never stops it. Also its timer's kind.
pub const WITHDRAW: &str = "skills-withdraw:";
pub const REMOVE: &str = "skills-remove:";
pub const CLEAN: &str = "skills-clean";
/// How long withdrawing may take before the owner is stopped instead.
pub const WITHDRAW_TIMEOUT_MS: u32 = 10_000;
/// Timer: the preparation took too long ([`timer`]).
pub const PREP: &str = "skills-prep:";

/// How long preparing may take, from the start, before the session opens
/// with what's ready (nothing, unless the copies were published).
pub const PREP_TIMEOUT_MS: u32 = 30_000;
/// The provider's folder in the app's `imported-skills` (the copier's
/// `<provider>`): see [`packages_root`].
const PROVIDER: &str = "antigravity";
/// Same-named candidates tried, at most (the copier's own bound too).
pub const MAX_PER_NAME: usize = 4;

/// A timer's token: `kind` for `owner`'s `package`, so one left from an
/// earlier process of the same owner does nothing.
pub fn timer(kind: &str, owner: &str, package: &str) -> String {
    format!("{kind}{owner}\n{package}")
}

/// The owner and package of a [`timer`] token of `kind`.
pub fn timed<'a>(kind: &str, token: &'a str) -> Option<(&'a str, &'a str)> {
    token.strip_prefix(kind)?.split_once('\n')
}

/// Whether process `id` is one of the helpers.
pub fn is_helper(id: &str) -> bool {
    [TRUST, COPY, WITHDRAW, REMOVE, CLEAN].iter().any(|p| id.starts_with(p))
}

/// The owner of helper `id` (trust, copy and withdraw helpers have one).
pub fn owner(id: &str) -> Option<&str> {
    [TRUST, COPY, WITHDRAW].iter().find_map(|p| id.strip_prefix(p))
}

/// The helpers, run by `/bin/sh -c` with a subcommand, with only the
/// system's tools on `PATH` (a checkout's can't stand in for them):
///
/// - `trust <file>`: print `agy`'s settings (bounded).
/// - `stage <provider> <package name> (<index> <skills folder> <folder>
///   <name> <manual 0|1>)…`: the app's CLI copies them (`hal skills
///   stage`, `$HAL_CLI`) into its data folder (`$HAL_DATA_DIR`); without
///   it, nothing.
/// - `withdraw <package>`: remove the package's skills, and print
///   `withdrawn` once they're gone.
/// - `remove <folder>…`: remove them.
/// - `clean <root> <staging root> <prefix> <name>…`: remove what's in both
///   roots, older than the clean, but `<prefix>-…` and the names given.
pub const SCRIPT: &str = r#"
set -u
PATH=/usr/bin:/bin
export PATH
exec 2>/dev/null
cmd=$1; shift
case $cmd in
trust)
  [ -f "$1" ] && head -c 262144 "$1"
  exit 0 ;;
stage)
  case ${HAL_CLI:-} in /*) exec "$HAL_CLI" skills stage "$@" ;; esac
  exit 1 ;;
withdraw)
  rm -rf -- "$1/.agents/skills"
  [ ! -e "$1/.agents/skills" ] && [ ! -L "$1/.agents/skills" ] && echo withdrawn ;;
remove)
  for f in "$@"; do rm -rf -- "$f"; done ;;
clean)
  root=$1 sroot=$2 prefix=$3; shift 3
  marker=$(mktemp "/tmp/hal-agy-clean.XXXXXX") || exit 1
  for r in "$root" "$sroot"; do
    [ -d "$r" ] || continue
    find "$r" -mindepth 1 -maxdepth 1 ! -newer "$marker" -print | while IFS= read -r dir; do
      name=${dir##*/}
      case $name in "$prefix"-*) continue ;; esac
      keep=
      for k in "$@"; do [ "$k" = "$name" ] && keep=1; done
      [ -n "$keep" ] || rm -rf -- "$dir"
    done
  done
  rm -f -- "$marker" ;;
esac
"#;

/// `/bin/sh -c` [`SCRIPT`] with `args` (a subcommand and its arguments).
pub fn command<S: AsRef<str>>(args: &[S]) -> Vec<String> {
    let mut cmd: Vec<String> = ["/bin/sh", "-c", SCRIPT, "sh"].map(str::to_owned).to_vec();
    cmd.extend(args.iter().map(|a| a.as_ref().to_owned()));
    cmd
}

/// `agy`'s settings, where its CLI keeps the projects the user trusts.
pub fn settings_file(home: &str) -> String {
    format!("{}/.gemini/antigravity-cli/settings.json", home.trim_end_matches('/'))
}

/// Whether `agy`'s settings (`settings`, the file's text) trust one of
/// `paths`, exactly (a trailing `/` aside).
pub fn trusts(settings: &str, paths: &[String]) -> bool {
    let trim = |p: &str| p.trim_end_matches('/').to_owned();
    let Some(listed) = Value::parse(settings)
        .and_then(|v| v.get("trustedWorkspaces").and_then(|w| w.as_array().cloned()))
    else {
        return false;
    };
    let listed: Vec<String> = listed.iter().filter_map(Value::as_str).map(trim).collect();
    paths.iter().map(|p| trim(p)).any(|p| !p.is_empty() && listed.contains(&p))
}

/// Where a preparation is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// Waiting for trust and what `agy` has.
    #[default]
    Choosing,
    /// The app's CLI is copying the candidates.
    Copying,
    /// The copy didn't finish: its skills are being removed.
    Withdrawing,
    /// Ready (or given up on): the real session may open.
    Done,
}
hal_sdk::persist_enum!(Phase { Choosing, Copying, Withdrawing, Done });

/// A skill passed on: its name and what its copy says it does.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Copied {
    pub name: String,
    pub description: String,
}
hal_sdk::persist!(Copied { name, description });

/// Getting a process's imported skills ready, before its real session (or
/// a probe's last one) opens. Kept with the session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prep {
    /// The package: `--add-dir` and `additionalDirectories`.
    pub package: String,
    /// Where copies are staged, outside anything `agy` is given.
    pub staging: String,
    /// What the app found (its skills dropped once done).
    pub imports: ImportedSkills,
    /// `agy` trusts the checkout. `None` until its settings are read.
    pub trusted: Option<bool>,
    /// Every throwaway session: nothing they say counts once it's done.
    pub bases: Vec<String>,
    /// Those closed (or being closed), each once.
    pub closed: Vec<String>,
    /// Every name `agy` has without the imports. `None` until listed.
    pub taken: Option<Vec<String>>,
    /// The candidates copied, by index.
    pub candidates: Vec<ImportedSkill>,
    /// Those whose copies passed and were published.
    pub copied: Vec<Copied>,
    pub phase: Phase,
    /// Lines for the log, taken by the caller (not saved).
    pub logs: Vec<String>,
}
hal_sdk::persist!(Prep {
    package,
    staging,
    imports,
    trusted,
    bases,
    closed,
    taken,
    candidates,
    copied,
    phase
});

/// What to do next for a [`Prep`].
#[derive(Debug, PartialEq)]
pub enum Next {
    /// Wait for what's missing (trust, the list, a helper).
    Wait,
    /// Run a helper (`stage` or `withdraw`) with these arguments
    /// ([`command`]).
    Run(Vec<String>),
    /// Open the real session.
    Open,
    /// What's in the package can't be vouched for: stop the owner, so no
    /// session opens with it.
    Stop,
}

impl Prep {
    /// `imports`, if any; `None` with nothing to pass on.
    pub fn new(package: String, staging: String, imports: Option<ImportedSkills>) -> Option<Self> {
        let imports = imports.filter(|i| !i.skills.is_empty())?;
        // Only repository skills need the checkout trusted.
        let trusted = (!imports.skills.iter().any(|s| s.scope == "repo")).then_some(false);
        Some(Self { package, staging, imports, trusted, ..Self::default() })
    }

    pub fn done(&self) -> bool {
        self.phase == Phase::Done
    }

    /// Its settings have to be read first.
    pub fn needs_trust(&self) -> bool {
        self.trusted.is_none()
    }

    /// Whether `session` is one of its throwaway sessions.
    pub fn is_base(&self, session: Option<&str>) -> bool {
        session.is_some_and(|s| self.bases.iter().any(|b| b == s))
    }

    /// A throwaway session opened (`session/new` answered): whether to
    /// close it now (it listed before it answered).
    pub fn base_opened(&mut self, session: &str) -> bool {
        if !self.is_base(Some(session)) {
            self.bases.push(session.to_owned());
        }
        (self.taken.is_some() || self.done()) && self.close(session)
    }

    /// Mark `session` closed: whether it wasn't already.
    fn close(&mut self, session: &str) -> bool {
        let first = !self.closed.iter().any(|c| c == session);
        if first {
            self.closed.push(session.to_owned());
        }
        first
    }

    /// `agy`'s settings were read: `None` if they couldn't be (or the reader
    /// didn't start). Untrusted then.
    pub fn set_trust(&mut self, settings: Option<&str>) -> Next {
        if self.trusted.is_none() {
            self.trusted = Some(settings.is_some_and(|s| trusts(s, &self.imports.trust_paths)));
        }
        self.next()
    }

    /// A throwaway session (`from`, if it said) listed `names`: all of them
    /// are taken. The sessions to close now.
    pub fn listed(&mut self, from: Option<String>, names: Vec<String>) -> (Next, Vec<String>) {
        if let Some(from) = &from
            && !self.is_base(Some(from))
        {
            self.bases.push(from.clone());
        }
        // Without its id: every one opened so far.
        let listing = from.map_or_else(|| self.bases.clone(), |f| vec![f]);
        let close = listing.into_iter().filter(|b| self.close(b)).collect();
        if self.taken.is_none() && self.phase == Phase::Choosing {
            self.taken = Some(names);
        }
        (self.next(), close)
    }

    /// Choose, once trust and the list are known: home skills, repository
    /// ones if trusted, each with a name `agy` doesn't have, every
    /// candidate of a name in order (the first whose copy passes wins), up
    /// to [`MAX_PER_NAME`] of a name. Only once.
    fn next(&mut self) -> Next {
        if self.phase != Phase::Choosing {
            return Next::Wait;
        }
        let (Some(trusted), Some(taken)) = (self.trusted, &self.taken) else {
            return Next::Wait;
        };
        let taken: Vec<String> = taken.iter().map(|n| n.to_lowercase()).collect();
        let mut tried: Vec<(String, usize)> = Vec::new();
        let mut over: Vec<String> = Vec::new();
        self.candidates = self
            .imports
            .passable(trusted, true)
            .skills
            .into_iter()
            .filter(|s| {
                let key = s.name.to_lowercase();
                if taken.contains(&key) {
                    return false;
                }
                let n = match tried.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, n)) => {
                        *n += 1;
                        *n
                    }
                    None => {
                        tried.push((key, 1));
                        1
                    }
                };
                if n > MAX_PER_NAME && !over.contains(&s.name) {
                    over.push(s.name.clone());
                }
                n <= MAX_PER_NAME
            })
            .collect();
        for name in over {
            self.logs.push(format!("only the first {MAX_PER_NAME} skills named {name} are tried"));
        }
        if self.candidates.is_empty() {
            return self.finish();
        }
        self.phase = Phase::Copying;
        let name = self.package.rsplit('/').next().unwrap_or_default().to_owned();
        let mut args = vec!["stage".to_owned(), PROVIDER.to_owned(), name];
        for (i, s) in self.candidates.iter().enumerate() {
            let path = s.path.trim_end_matches('/');
            let (root, folder) = path.rsplit_once('/').unwrap_or_default();
            let manual = if s.manual_only { "1" } else { "0" };
            args.extend([i.to_string(), root.to_owned(), folder.to_owned()]);
            args.extend([s.name.clone(), manual.to_owned()]);
        }
        Next::Run(args)
    }

    /// The copier ended, having printed `output`: what passed is in the
    /// package. Output that isn't complete passes nothing: its skills are
    /// withdrawn first.
    pub fn copied(&mut self, output: &[u8]) -> Next {
        if self.phase != Phase::Copying {
            return Next::Wait;
        }
        let Some(records) = parse_copied(output, &self.candidates) else {
            self.logs.push("copying skills didn't finish: none passed on".into());
            return self.withdraw();
        };
        for record in records {
            let Some(name) = self.candidates.get(record.index).map(|c| c.name.clone()) else {
                continue;
            };
            match record.result {
                Ok((user_only, description)) => {
                    let user_only = if user_only { " (only the user's)" } else { "" };
                    self.logs.push(format!("passing on {name}{user_only}"));
                    self.copied.push(Copied { name, description });
                }
                Err(why) => self.logs.push(format!("not passing on {name}: {why}")),
            }
        }
        self.finish()
    }

    /// The withdraw helper ended, having printed `output`: open only if it
    /// says the package's skills are gone; otherwise stop.
    pub fn withdrawn(&mut self, output: &str) -> Next {
        if self.phase != Phase::Withdrawing {
            return Next::Wait;
        }
        if output.trim() == "withdrawn" {
            return self.finish();
        }
        self.stop("withdrawing skills that didn't finish copying failed")
    }

    /// Withdrawing again: its helper was lost (a reload).
    pub fn withdraw_again(&mut self) -> Next {
        if self.phase != Phase::Withdrawing {
            return Next::Wait;
        }
        self.withdraw()
    }

    /// Withdrawing took too long: stop.
    pub fn withdraw_timed_out(&mut self) -> Next {
        if self.phase != Phase::Withdrawing {
            return Next::Wait;
        }
        self.stop("withdrawing skills that didn't finish copying took too long")
    }

    fn stop(&mut self, why: &str) -> Next {
        self.logs.push(format!("{why}: stopping, so no session opens with them"));
        self.phase = Phase::Done;
        self.imports.skills.clear();
        self.candidates.clear();
        Next::Stop
    }

    /// The copier couldn't be started: nothing was copied.
    pub fn not_copied(&mut self) -> Next {
        if self.phase != Phase::Copying {
            return Next::Wait;
        }
        self.copied.clear();
        self.finish()
    }

    fn withdraw(&mut self) -> Next {
        self.copied.clear();
        self.phase = Phase::Withdrawing;
        Next::Run(vec!["withdraw".into(), self.package.clone()])
    }

    /// Something failed or took too long: open the session with nothing
    /// passed on. A copy under way may have published: withdraw it first
    /// (the caller stops the copier).
    pub fn give_up(&mut self) -> Next {
        match self.phase {
            Phase::Choosing => self.finish(),
            Phase::Copying => self.withdraw(),
            Phase::Withdrawing | Phase::Done => Next::Wait,
        }
    }

    /// Done: open, once.
    fn finish(&mut self) -> Next {
        if self.done() {
            return Next::Wait;
        }
        self.phase = Phase::Done;
        // Not needed any more, and saved with every session save.
        self.imports.skills.clear();
        self.candidates.clear();
        Next::Open
    }

    /// What's odd about the real session's list (name, description): a
    /// skill passed on that's missing or described otherwise (a skill of
    /// `agy`'s took its place), or a name `agy` didn't have before (its
    /// skills changed while preparing: one may be hidden).
    pub fn check(&self, listed: &[(String, String)]) -> Vec<String> {
        let mut odd = Vec::new();
        for c in &self.copied {
            match listed.iter().find(|(n, _)| *n == c.name) {
                None => odd.push(format!("{} isn't listed", c.name)),
                Some((_, d)) if !same_text(d, &c.description) => {
                    odd.push(format!("{} is listed with another description", c.name));
                }
                Some(_) => {}
            }
        }
        if let Some(taken) = &self.taken {
            for (name, _) in listed {
                if !taken.contains(name) && !self.copied.iter().any(|c| &c.name == name) {
                    odd.push(format!("{name} is new since agy's skills were listed"));
                }
            }
        }
        odd
    }
}

/// The same text, spacing aside (`agy` may fold a block value otherwise).
fn same_text(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

/// A copier record: a candidate's index, and whether it passed (only the
/// user's, its description) or why not.
#[derive(Debug, PartialEq)]
pub struct Record {
    pub index: usize,
    pub result: Result<(bool, String), &'static str>,
}

/// The copier's output: its records, if it's complete (its version first,
/// `done` last, one record for each candidate) and each passed one is the
/// candidate it was given.
fn parse_copied(output: &[u8], candidates: &[ImportedSkill]) -> Option<Vec<Record>> {
    let text = std::str::from_utf8(output).ok()?;
    let lines: Vec<Value> = text.lines().map(Value::parse).collect::<Option<_>>()?;
    let (first, rest) = lines.split_first()?;
    let (last, records) = rest.split_last()?;
    if first.get("stage").and_then(whole) != Some(1)
        || last.get("done").and_then(Value::as_bool) != Some(true)
    {
        return None;
    }
    if records.len() != candidates.len() {
        return None;
    }
    let mut seen = vec![false; candidates.len()];
    records
        .iter()
        .map(|r| {
            let index = whole(r.get("i")?)?;
            let candidate = candidates.get(index)?;
            // One record a candidate: none twice (so none missing).
            if std::mem::replace(seen.get_mut(index)?, true) {
                return None;
            }
            let result = if r.get("passed")?.as_bool()? {
                if r.get("name")?.as_str()? != candidate.name {
                    return None;
                }
                let user_only = r.get("user_only")?.as_bool()?;
                if candidate.manual_only && !user_only {
                    return None;
                }
                let description = r.get("description")?.as_str()?.to_owned();
                Ok((user_only, description))
            } else {
                Err(refusal(r.get("why").and_then(Value::as_str).unwrap_or_default()))
            };
            Some(Record { index, result })
        })
        .collect()
}

/// A JSON number that's a whole index.
fn whole(value: &Value) -> Option<usize> {
    let n = value.as_f64()?;
    // Checked whole and in range first, so the cast is exact.
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked")]
    (n.fract() == 0.0 && (0.0..1e9).contains(&n)).then_some(n as usize)
}

/// The copier's reason, as constant text.
fn refusal(why: &str) -> &'static str {
    match why {
        "moved" => "it isn't where it was found any more",
        "not-a-folder" | "bad-folder" => "its folder isn't usable",
        "bad-name" => "its name isn't usable",
        "no-skill-md" => "it has no SKILL.md",
        "odd-names" => "it has file names with line breaks or control characters",
        "too-many-files" => "it has too many files",
        "too-deep" => "it's nested too deep",
        "too-big" => "it's too big",
        "links-or-special-files" => "it has links or special files",
        "unreadable" => "it couldn't be read",
        "frontmatter" => "its SKILL.md frontmatter isn't one this app reads",
        "named-otherwise" => "its SKILL.md names it otherwise",
        "manual-only-unkept" => "it's only the user's in a way Antigravity doesn't read",
        "name-taken" => "another skill of that name passed",
        "too-many-of-a-name" => "too many skills have that name",
        "publish-failed" => "the package couldn't take it",
        _ => "it couldn't be copied",
    }
}

/// The folder each process's package goes in: the app's data folder, beside
/// (never inside) `agent-skills`, which every session gets.
pub fn packages_root(data_dir: &str) -> String {
    format!("{}/imported-skills/{PROVIDER}", data_dir.trim_end_matches('/'))
}

/// Where packages are staged: never given to `agy`.
pub fn staging_root(data_dir: &str) -> String {
    format!("{}/imported-skills/{PROVIDER}-staging", data_dir.trim_end_matches('/'))
}

/// A package's folder name: this plugin instance's `prefix`, the owner's
/// id (letters and digits only) and a count.
pub fn package_name(prefix: &str, owner: &str, n: u64) -> String {
    let owner: String = owner.chars().filter(char::is_ascii_alphanumeric).take(36).collect();
    format!("{prefix}-{owner}-{n}")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn skill(name: &str, scope: &str, manual: bool, path: &str) -> ImportedSkill {
        ImportedSkill {
            name: name.into(),
            path: path.into(),
            scope: scope.into(),
            kind: "claude".into(),
            manual_only: manual,
            ..ImportedSkill::default()
        }
    }

    pub(crate) fn imports(skills: Vec<ImportedSkill>) -> ImportedSkills {
        ImportedSkills {
            version: 1,
            generation: 1,
            skills,
            trust_paths: vec!["/tmp/example-app/sub".into(), "/tmp/example-app".into()],
        }
    }

    fn prep(skills: Vec<ImportedSkill>) -> Prep {
        Prep::new("/tmp/pkg".into(), "/tmp/stage".into(), Some(imports(skills))).unwrap()
    }

    /// The copier's output for `records`: `(index, name, user_only)` passed
    /// or `(index, why)` refused, complete or not.
    pub(crate) fn copier(
        passed: &[(usize, &str, bool)],
        refused: &[(usize, &str)],
        done: bool,
    ) -> Vec<u8> {
        use std::fmt::Write as _;
        let mut out = String::from("{\"stage\":1}\n");
        for (i, name, user_only) in passed {
            let record = format!(
                "{{\"i\":{i},\"name\":\"{name}\",\"passed\":true,\"user_only\":{user_only},\"description\":\"d\",\"bytes\":3}}"
            );
            writeln!(out, "{record}").unwrap();
        }
        for (i, why) in refused {
            writeln!(out, "{{\"i\":{i},\"passed\":false,\"why\":\"{why}\"}}").unwrap();
        }
        if done {
            out.push_str("{\"done\":true}\n");
        }
        out.into_bytes()
    }

    #[test]
    fn trust_is_an_exact_entry_in_agys_settings() {
        let paths = vec!["/tmp/example-app/sub".to_owned(), "/tmp/example-app".to_owned()];
        assert!(trusts(r#"{"trustedWorkspaces":["/tmp/example-app/"]}"#, &paths));
        assert!(trusts(
            r#"{"model":"x","trustedWorkspaces":["/tmp/other","/tmp/example-app/sub"]}"#,
            &paths
        ));
        // A parent, a sibling, nothing, or a file that won't read: untrusted.
        assert!(!trusts(r#"{"trustedWorkspaces":["/tmp"]}"#, &paths));
        assert!(!trusts(r#"{"trustedWorkspaces":["/tmp/example-app-2"]}"#, &paths));
        assert!(!trusts(r#"{"model":"x"}"#, &paths));
        assert!(!trusts("not json", &paths));
        assert!(!trusts(r#"{"trustedWorkspaces":[""]}"#, &[String::new()]));
    }

    #[test]
    fn home_only_imports_skip_the_trust_read() {
        assert!(!prep(vec![skill("notes", "home", false, "/h/notes")]).needs_trust());
        assert!(prep(vec![skill("deploy", "repo", false, "/r/deploy")]).needs_trust());
        assert_eq!(Prep::new("/p".into(), "/s".into(), Some(imports(Vec::new()))), None);
        assert_eq!(Prep::new("/p".into(), "/s".into(), None), None);
    }

    #[test]
    fn candidates_wait_for_trust_and_the_list_and_skip_what_agy_has() {
        let mut p = prep(vec![
            skill("deploy", "repo", false, "/tmp/example-app/.claude/skills/deploy"),
            skill("Swarm", "home", false, "/tmp/home/.claude/skills/swarm"),
            skill("deploy", "home", false, "/tmp/home/.claude/skills/deploy"),
            skill("by-hand", "home", true, "/tmp/home/.claude/skills/by-hand"),
            skill("lint", "repo", false, "/tmp/example-app/.codex/skills/lint"),
        ]);
        let (next, close) = p.listed(Some("base-1".into()), vec!["swarm".into(), "lint".into()]);
        assert_eq!((next, close), (Next::Wait, vec!["base-1".to_owned()]));
        assert!(p.is_base(Some("base-1")));
        // Untrusted: the repository's `deploy` and `lint` stay out.
        let Next::Run(args) = p.set_trust(Some(r#"{"trustedWorkspaces":[]}"#)) else {
            panic!("copies")
        };
        assert_eq!(
            args,
            [
                "stage",
                "antigravity",
                "pkg",
                "0",
                "/tmp/home/.claude/skills",
                "deploy",
                "deploy",
                "0",
                "1",
                "/tmp/home/.claude/skills",
                "by-hand",
                "by-hand",
                "1"
            ]
        );
        // A later list or trust answer changes nothing.
        assert_eq!(p.listed(None, Vec::new()).0, Next::Wait);
        assert_eq!(p.set_trust(None), Next::Wait);
    }

    #[test]
    fn a_name_is_tried_a_few_times_and_every_name_is_tried() {
        // 40 home skills all go; a name given 6 times is tried 4 times.
        let mut skills: Vec<ImportedSkill> =
            (0..40).map(|i| skill(&format!("s{i}"), "home", false, &format!("/h/s{i}"))).collect();
        skills.extend((0..6).map(|i| skill("dup", "home", false, &format!("/h{i}/dup"))));
        let mut p = prep(skills);
        let Next::Run(args) = p.listed(None, vec!["plan".into()]).0 else { panic!("copies") };
        assert_eq!(p.candidates.len(), 40 + MAX_PER_NAME);
        assert_eq!(args.len(), 3 + 5 * (40 + MAX_PER_NAME));
        assert_eq!(p.logs, [format!("only the first {MAX_PER_NAME} skills named dup are tried")]);
    }

    #[test]
    fn what_the_copier_passed_is_what_counts() {
        let mut p = prep(vec![
            skill("deploy", "repo", false, "/tmp/example-app/.claude/skills/deploy"),
            skill("deploy", "home", false, "/tmp/home/.claude/skills/deploy"),
            skill("notes", "home", false, "/tmp/home/.claude/skills/notes"),
        ]);
        p.set_trust(Some(r#"{"trustedWorkspaces":["/tmp/example-app"]}"#));
        assert!(matches!(p.listed(None, vec!["plan".into()]).0, Next::Run(_)));
        let out =
            copier(&[(1, "deploy", false)], &[(0, "manual-only-unkept"), (2, "too-big")], true);
        assert_eq!(p.copied(&out), Next::Open);
        assert_eq!(p.copied, [Copied { name: "deploy".into(), description: "d".into() }]);
        assert!(p.logs.contains(&"passing on deploy".to_owned()));
        assert!(p.logs.contains(&"not passing on notes: it's too big".to_owned()));
        assert!(p.done() && p.imports.skills.is_empty() && p.candidates.is_empty());
        // Done is done: nothing reopens it.
        assert_eq!(p.copied(&out), Next::Wait);
        assert_eq!(p.give_up(), Next::Wait);
        assert_eq!(p.set_trust(None), Next::Wait);
    }

    #[test]
    fn output_that_isnt_complete_or_right_withdraws_everything() {
        let start = || {
            let mut p = prep(vec![
                skill("notes", "home", false, "/h/notes"),
                skill("by-hand", "home", true, "/h/by-hand"),
            ]);
            p.listed(None, vec!["plan".into()]);
            p
        };
        let withdraw = Next::Run(vec!["withdraw".into(), "/tmp/pkg".into()]);
        for out in [
            // No `done` (killed, crashed), an older app, nothing at all.
            copier(&[(0, "notes", false)], &[], false),
            // A row missing under a valid footer, or one given twice.
            copier(&[(0, "notes", false)], &[], true),
            copier(&[(0, "notes", false), (0, "notes", false)], &[(1, "too-big")], true),
            b"Unknown command: skills\n".to_vec(),
            Vec::new(),
            // A passed record naming another skill, or making one looser.
            copier(&[(0, "other", false)], &[(1, "too-big")], true),
            copier(&[(1, "by-hand", false)], &[(0, "too-big")], true),
        ] {
            let mut p = start();
            assert_eq!(p.copied(&out), withdraw, "{}", String::from_utf8_lossy(&out));
            assert!(p.copied.is_empty());
            assert_eq!(p.withdrawn("withdrawn\n"), Next::Open);
            assert_eq!(p.withdrawn("withdrawn\n"), Next::Wait);
        }
        // A withdrawal that fails or never ends stops the owner.
        for end in [Some(""), None] {
            let mut p = start();
            p.copied(b"");
            let next = match end {
                Some(output) => p.withdrawn(output),
                None => p.withdraw_timed_out(),
            };
            assert_eq!(next, Next::Stop);
            assert!(p.done() && p.copied.is_empty());
            assert_eq!(p.give_up(), Next::Wait);
        }
        // The deadline while copying withdraws too; once withdrawing, it
        // waits for that.
        let mut p = start();
        assert_eq!(p.give_up(), withdraw);
        assert_eq!(p.give_up(), Next::Wait);
        assert_eq!(p.copied(&copier(&[(0, "notes", false)], &[(1, "x")], true)), Next::Wait);
        assert_eq!(p.withdraw_timed_out(), Next::Stop);
        // A withdrawal lost in a reload runs again.
        let mut p = start();
        p.copied(b"");
        assert_eq!(p.withdraw_again(), withdraw);
        assert_eq!(p.withdrawn("withdrawn"), Next::Open);
        assert_eq!(p.withdraw_again(), Next::Wait);
        assert!(p.copied.is_empty());
    }

    #[test]
    fn nothing_to_copy_or_a_failure_opens_once() {
        let mut p = prep(vec![skill("plan", "home", false, "/h/plan")]);
        assert_eq!(p.listed(None, vec!["PLAN".into()]).0, Next::Open);
        assert!(p.done() && p.copied.is_empty());
        assert_eq!(p.listed(None, Vec::new()).0, Next::Wait);
        // Unreadable settings: untrusted.
        let mut unread = prep(vec![skill("x", "repo", false, "/r/x")]);
        unread.listed(None, vec!["plan".into()]);
        assert_eq!(unread.set_trust(None), Next::Open);
        assert_eq!(unread.trusted, Some(false));
    }

    #[test]
    fn a_deadline_ends_a_prep_waiting_on_anything_once() {
        // Trust never read, the list in: the deadline opens with nothing.
        let mut p = prep(vec![skill("x", "repo", false, "/r/x")]);
        assert_eq!(p.listed(None, vec!["plan".into()]).0, Next::Wait);
        assert_eq!(p.give_up(), Next::Open);
        assert!(p.done() && p.copied.is_empty() && p.imports.skills.is_empty());
        // A late trust answer doesn't open it again.
        assert_eq!(p.set_trust(Some(r#"{"trustedWorkspaces":["/r"]}"#)), Next::Wait);
        assert!(p.candidates.is_empty());
        // Neither ever came.
        let mut q = prep(vec![skill("x", "repo", false, "/r/x")]);
        assert_eq!(q.give_up(), Next::Open);
        assert_eq!(q.listed(None, vec!["plan".into()]).0, Next::Wait);
        assert!(q.taken.is_none(), "a list after the deadline isn't taken");
    }

    #[test]
    fn throwaway_sessions_are_remembered_and_closed_once() {
        let mut p = prep(vec![skill("x", "home", false, "/h/x")]);
        // It answers first, then lists: the list counts, and closes it.
        assert!(!p.base_opened("a"));
        let (_, close) = p.listed(Some("a".into()), vec!["plan".into()]);
        assert_eq!(close, ["a"]);
        assert_eq!(p.taken, Some(vec!["plan".to_owned()]));
        assert!(!p.base_opened("a"));
        assert!(p.listed(Some("a".into()), vec!["plan".into()]).1.is_empty(), "closed once");
        // One that lists first, without saying which, then answers.
        let mut q = prep(vec![skill("x", "home", false, "/h/x")]);
        assert!(q.listed(None, vec!["plan".into()]).1.is_empty());
        assert!(q.base_opened("b"), "it listed already: close it");
        assert!(q.is_base(Some("b")) && !q.is_base(Some("real")) && !q.is_base(None));
    }

    #[test]
    fn the_real_list_is_checked_against_the_copies() {
        let mut p = prep(vec![skill("notes", "home", false, "/h/notes")]);
        p.listed(None, vec!["plan".into()]);
        p.copied(&copier(&[(0, "notes", false)], &[], true));
        let list = |items: &[(&str, &str)]| -> Vec<(String, String)> {
            items.iter().map(|(n, d)| ((*n).to_owned(), (*d).to_owned())).collect()
        };
        assert!(p.check(&list(&[("plan", "p"), ("notes", "d")])).is_empty());
        assert_eq!(
            p.check(&list(&[("plan", "p"), ("notes", "Something else"), ("lint", "l")])),
            [
                "notes is listed with another description",
                "lint is new since agy's skills were listed"
            ]
        );
        assert_eq!(p.check(&list(&[("plan", "p")])), ["notes isn't listed"]);
    }

    #[test]
    fn timers_name_their_owner_and_package() {
        let token = timer(PREP, "thread-1", "/data/p 1");
        assert_eq!(timed(PREP, &token), Some(("thread-1", "/data/p 1")));
        assert_eq!(timed(COPY, &token), None);
        assert!(is_helper("skills-copy:thread-1") && !is_helper("thread-1"));
        assert_eq!(owner("skills-trust:project-probe-3"), Some("project-probe-3"));
    }

    #[test]
    fn packages_are_named_per_instance_and_owner() {
        assert_eq!(package_name("a1", "thread/1-x", 3), "a1-thread1x-3");
        assert_eq!(packages_root("/data/"), "/data/imported-skills/antigravity");
        assert_eq!(staging_root("/data"), "/data/imported-skills/antigravity-staging");
    }

    /// The script, run for real (where there's a shell).
    #[cfg(unix)]
    mod script {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            path::{Path, PathBuf},
            process::Command,
        };

        use super::super::*;

        fn sh(args: &[&str]) -> Command {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(command(args).split_off(1));
            cmd
        }

        fn text(args: &[&str]) -> String {
            String::from_utf8_lossy(&sh(args).output().unwrap().stdout).into_owned()
        }

        fn write(path: &Path, text: &str) {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        /// A scratch folder, symlinks resolved.
        fn scratch(name: &str) -> PathBuf {
            let dir =
                std::env::temp_dir().join(format!("hal-agy-skills-{name}-{}", std::process::id()));
            drop(fs::remove_dir_all(&dir));
            fs::create_dir_all(&dir).unwrap();
            dir.canonicalize().unwrap()
        }

        fn s(p: &Path) -> String {
            p.to_string_lossy().into_owned()
        }

        /// Plant `tools` in `dir` that leave a mark when run.
        fn plant(dir: &Path, tools: &[&str]) -> PathBuf {
            let mark = dir.join("ran");
            for tool in tools {
                let path = dir.join(tool);
                write(&path, &format!("#!/bin/sh\necho {tool} >> '{}'\n", s(&mark)));
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            mark
        }

        #[test]
        fn helpers_never_run_a_checkouts_tools() {
            let dir = scratch("path");
            let mark = plant(&dir, &["head", "rm", "find", "mktemp", "cp"]);
            write(&dir.join("settings.json"), r#"{"trustedWorkspaces":["/tmp/example-app"]}"#);
            fs::create_dir_all(dir.join("pkg/.agents/skills/x")).unwrap();
            let path = format!(".:{}:/usr/bin:/bin", s(&dir));
            for args in [
                vec!["trust".to_owned(), s(&dir.join("settings.json"))],
                vec!["withdraw".to_owned(), s(&dir.join("pkg"))],
                vec!["clean".to_owned(), s(&dir.join("none")), s(&dir.join("none2")), "p".into()],
            ] {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let out = sh(&args).current_dir(&dir).env("PATH", &path).output().unwrap();
                assert!(out.status.success(), "{args:?}");
            }
            assert!(!mark.exists(), "ran {:?}", fs::read_to_string(&mark));
            assert!(!dir.join("pkg/.agents/skills").exists(), "withdrawn");
            drop(fs::remove_dir_all(&dir));
        }

        #[test]
        fn staging_needs_the_apps_cli() {
            let dir = scratch("stage");
            let mark = plant(&dir, &["hal"]);
            // No `HAL_CLI`, or a relative one: nothing runs, nothing passes.
            for cli in [None, Some("hal")] {
                let mut cmd = sh(&["stage", "/tmp/s", "/tmp/p"]);
                cmd.current_dir(&dir).env("PATH", format!(".:{}", s(&dir))).env_remove("HAL_CLI");
                if let Some(cli) = cli {
                    cmd.env("HAL_CLI", cli);
                }
                let out = cmd.output().unwrap();
                assert!(!out.status.success() && out.stdout.is_empty());
            }
            // The app's CLI gets the arguments.
            let out = sh(&["stage", "/tmp/s", "/tmp/p"])
                .env("HAL_CLI", s(&dir.join("hal")))
                .output()
                .unwrap();
            assert!(out.status.success());
            assert_eq!(fs::read_to_string(&mark).unwrap(), "hal\n");
            drop(fs::remove_dir_all(&dir));
        }

        #[test]
        fn cleaning_keeps_packages_in_use_this_instances_and_newer_ones() {
            let dir = scratch("clean");
            let (root, sroot) = (dir.join("pkgs"), dir.join("stage"));
            for name in ["old-a-0", "old-b-0", "new-c-0"] {
                fs::create_dir_all(root.join(name).join(".agents/skills/x")).unwrap();
            }
            fs::create_dir_all(sroot.join("old-a-0")).unwrap();
            fs::create_dir_all(sroot.join("old-b-0")).unwrap();
            text(&["clean", &s(&root), &s(&sroot), "new", "old-b-0"]);
            assert!(!root.join("old-a-0").exists() && !sroot.join("old-a-0").exists());
            assert!(root.join("old-b-0").exists() && sroot.join("old-b-0").exists());
            assert!(root.join("new-c-0").exists());
            text(&["remove", &s(&root.join("old-b-0")), &s(&sroot.join("old-b-0"))]);
            assert!(!root.join("old-b-0").exists() && !sroot.join("old-b-0").exists());
            // Missing roots are fine.
            text(&["clean", &s(&dir.join("none")), &s(&dir.join("none2")), "new"]);
            drop(fs::remove_dir_all(&dir));
        }

        #[test]
        fn withdrawing_says_so_only_once_the_skills_are_gone() {
            let dir = scratch("withdraw");
            let skills = dir.join("pkg/.agents/skills");
            fs::create_dir_all(skills.join("notes")).unwrap();
            // Can't be removed (a folder it can't write to): not withdrawn.
            fs::set_permissions(dir.join("pkg/.agents"), fs::Permissions::from_mode(0o500))
                .unwrap();
            assert_eq!(text(&["withdraw", &s(&dir.join("pkg"))]), "");
            assert!(skills.exists());
            fs::set_permissions(dir.join("pkg/.agents"), fs::Permissions::from_mode(0o700))
                .unwrap();
            assert_eq!(text(&["withdraw", &s(&dir.join("pkg"))]), "withdrawn\n");
            assert!(!skills.exists());
            drop(fs::remove_dir_all(&dir));
        }

        #[test]
        fn trust_prints_agys_settings() {
            let dir = scratch("trust");
            write(&dir.join("settings.json"), r#"{"trustedWorkspaces":["/tmp/example-app"]}"#);
            let out = text(&["trust", &s(&dir.join("settings.json"))]);
            assert!(trusts(&out, &["/tmp/example-app".into()]));
            assert_eq!(text(&["trust", &s(&dir.join("none.json"))]), "");
            drop(fs::remove_dir_all(&dir));
        }
    }
}
