//! Skills from other CLIs' folders (`ImportedSkills`), passed to Claude Code
//! as a small generated plugin.
//!
//! Each session (and each project probe) that is given imports gets a
//! folder of its own under `<data>/claude-imports/`, named uniquely and made
//! by the launch script ([`MAKE_DIR`]) before `claude` starts: only if it
//! made the folder itself (none was there, and the parent is a private
//! folder of ours, mode 0700) does it pass it as an extra `--plugin-dir`,
//! and with repository skills only if it runs in the folder they were found
//! for. It holds
//! `.claude-plugin/plugin.json` (the [`NAMESPACE`] plugin) and, once chosen,
//! one link per skill in `skills/<name>` to the package's folder, so Claude
//! names them `hal-imported:<name>`. [`Prep`] then runs in the order
//! `ImportedSkills` describes, all in the same process:
//!
//! 1. With skills from the repository, a helper ([`TRUST_SCRIPT`]) reads
//!    Claude's own trust records and says only whether one counts
//!    ([`decide_trust`]): repository skills pass only where Claude Code
//!    trusts the folder the resolver looked in, failing closed. Home skills
//!    always pass.
//! 2. `reload_plugins` with the folder still empty: every command and skill
//!    the session has (its own folders, a configured profile's, installed
//!    plugins', the app's), and the plugins it loaded. Their names (and the
//!    part after `plugin:`, and aliases) are reserved. If our plugin isn't
//!    loaded, from our folder alone, no imports.
//! 3. The chosen skills are linked ([`LINK_SCRIPT`]), then `reload_plugins`
//!    and `reload_skills` list them, every list checked again for our
//!    plugin alone, from our folder, and complete. Claude must list nothing
//!    of ours but chosen skills under their names; a chosen skill it doesn't
//!    list (it couldn't read it) is simply not offered.
//!
//! Manual-only skills aren't passed: Claude honours `disable-model-invocation`
//! in SKILL.md, but not Codex's `agents/openai.yaml`, and which one a package
//! uses isn't known here.
//!
//! Until the prep is done the session's first messages wait ([`Prep::done`]).
//! A failure before anything was linked means no imports. Once links may be
//! loaded, nothing can be taken back for sure: a failure or a list that
//! doesn't match then replaces the process with one without imports
//! ([`Next::Restart`]) before anything is sent to it.
use std::collections::BTreeSet;

use hal_sdk::{
    agent::{CommandInfo, ImportedSkill, ImportedSkills},
    json::Value,
};

/// The generated plugin's name: Claude lists its skills as
/// `hal-imported:<name>`.
pub const NAMESPACE: &str = "hal-imported";

/// Request labels of the setup's control requests.
pub const BASE: &str = "imports-base";
pub const LIST: &str = "imports-list";
pub const SKILLS: &str = "imports-skills";

/// Which setup request a control response's id is for (`<label>` or
/// `<label>_<n>`).
pub fn label(request_id: &str) -> Option<&'static str> {
    let label = request_id.split_once('_').map_or(request_id, |(label, _)| label);
    [BASE, LIST, SKILLS].into_iter().find(|l| *l == label)
}

/// Shell function `private <dir>`: a real folder (no link), ours, that
/// only we can read or write (mode 0700). Helpers name every program by its
/// full path: they run in folders a repository controls, and the login
/// `PATH` may look there first.
macro_rules! private {
    () => {
        r#"private() { [ -d "$1" ] && [ ! -L "$1" ] && [ -O "$1" ] && [ "$(/usr/bin/stat -f %Lp -- "$1")" = 700 ]; }
"#
    };
}

/// Shell function `owned <dir> <token>`: `<dir>/.hal-owner` is a real
/// file holding `<token>`. The launch script writes the token it got there,
/// into the folder it has just made: only a folder holding the token it was
/// made with is linked into or removed.
macro_rules! owned {
    () => {
        r#"owned() { [ -f "$1/.hal-owner" ] && [ ! -L "$1/.hal-owner" ] && IFS= read -r got < "$1/.hal-owner" && [ -n "$2" ] && [ "$got" = "$2" ]; }
"#
    };
}

/// Part of the launch script, run before anything else: with a folder in
/// `$3`, makes it (failing if anything is there already), first with
/// `.hal-owner` holding the token `$5`, then `plugin.json` and an empty
/// `skills/`, inside a parent that is private (the `private!` shell
/// function). With a folder in `$4` (the real path the repository's skills
/// were found for), only if the process runs in exactly that folder: the
/// trust check is for it too ([`TRUST_SCRIPT`]). `made` says whether it
/// made it; the script then passes it as `--plugin-dir`, and not otherwise.
pub const MAKE_DIR: &str = concat!(
    private!(),
    r#"imports=$3; made=
if [ -n "$imports" ]; then
  base=${imports%/*}
  here=$(pwd -P && echo x) && here=${here%?x} || here=
  if [ -n "$4" ] && [ "$here" != "$4" ]; then
    echo 'hal-imported: this folder is no longer the one its skills were found for, so none are passed' >&2
  elif (umask 077 && /bin/mkdir -p -- "$base") && private "$base" \
    && /bin/mkdir -m 700 -- "$imports" && [ -n "$5" ] && (set -C && printf '%s\n' "$5" > "$imports/.hal-owner") \
    && /bin/mkdir -- "$imports/.claude-plugin" "$imports/skills" \
    && (set -C && printf '%s\n' '{"name":"hal-imported","description":"Skills from other CLI folders, passed on by Halicarnassus"}' > "$imports/.claude-plugin/plugin.json"); then
    made=1
  else
    echo 'hal-imported: the folder for imported skills could not be made, so there are none' >&2
  fi
fi
"#
);

/// Says whether Claude trusts the folder `$1`, as Claude Code decides it: a
/// `projects.<path>.hasTrustDialogAccepted` of `true` for the folder (its
/// real path) or any folder above it, up to its repository's root (the
/// nearest with a `.git` file or a `.git` folder holding `HEAD`; outside a
/// repository, up to `/`), in `$CLAUDE_CONFIG_DIR/.claude.json` (else
/// `~/.claude.json`). A linked worktree's main checkout doesn't count
/// (Claude asks again there). Prints `CWD <path>\0ROOT <path>\0`, then
/// `TRUSTED <folder>`, or only `UNTRUSTED <why>` when it can't tell. The
/// config is read by JavaScript for Automation and never printed. It runs
/// in the repository: every program by its full path.
pub const TRUST_SCRIPT: &str = r#"PATH=/usr/bin:/bin; export PATH
case $1 in /*) ;; *) echo 'UNTRUSTED the folder has no real path'; exit 0 ;; esac
cd -- "$1" 2>/dev/null || { echo 'UNTRUSTED the folder is not there'; exit 0; }
cwd=$(pwd -P && echo x) || exit 1
cwd=${cwd%?x}
case $cwd in /*) ;; *) echo 'UNTRUSTED the folder has no real path'; exit 0 ;; esac
case $cwd in *'
'*) echo 'UNTRUSTED the folder has a line break in its path'; exit 0 ;; esac
set -- "$cwd"
d=$cwd; root=
while :; do
  if [ -f "$d/.git" ] || [ -f "$d/.git/HEAD" ]; then root=$d; break; fi
  [ "$d" = / ] && break
  d=${d%/*}; [ -n "$d" ] || d=/
  set -- "$@" "$d"
done
if [ -n "${CLAUDE_CODE_IGNORE_PERSISTED_TRUST:-}" ] || [ -n "${CLAUDE_CODE_CUSTOM_OAUTH_URL:-}" ]; then
  echo 'UNTRUSTED the environment says not to read trust records'; exit 0
fi
if [ -s "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/.config.json" ]; then
  echo 'UNTRUSTED a legacy .config.json may hold the trust records'; exit 0
fi
file=$HOME/.claude.json
[ -n "${CLAUDE_CONFIG_DIR:-}" ] && file=$CLAUDE_CONFIG_DIR/.claude.json
[ -f "$file" ] || { echo 'UNTRUSTED there is no config file with trust records'; exit 0; }
size=$(/usr/bin/wc -c < "$file") || exit 1
[ "$size" -le 16000000 ] || { echo 'UNTRUSTED the config is too big'; exit 0; }
js='function run(argv) {
  var text = $.NSString.stringWithContentsOfFileEncodingError(argv[0], $.NSUTF8StringEncoding, null);
  if (!text || text.isNil()) return "UNTRUSTED the config did not read";
  var config;
  try { config = JSON.parse(text.js); } catch (e) { return "UNTRUSTED the config did not read"; }
  var projects = config && config.projects;
  if (!projects || typeof projects !== "object") return "UNTRUSTED there are no trust records";
  for (var i = 1; i < argv.length; i++) {
    var own = Object.prototype.hasOwnProperty.call(projects, argv[i]);
    var entry = own ? projects[argv[i]] : null;
    if (entry && entry.hasTrustDialogAccepted === true) return "TRUSTED " + argv[i];
  }
  return "UNTRUSTED no folder up to the repository root is trusted";
}'
verdict=$(/usr/bin/osascript -l JavaScript -e "$js" "$file" "$@" 2>/dev/null) || verdict='UNTRUSTED the config did not read'
printf 'CWD %s\0ROOT %s\0%s\n' "$cwd" "$root" "$verdict"
exit 0"#;

/// Links `$3 …` (`name path` pairs) into `$1/skills/`: `$1` and its parent
/// must be private (the `private!` shell function), and `$1` hold the token
/// `$2` (`.hal-owner`), as [`MAKE_DIR`] made them. Fails if any is there
/// already.
pub const LINK_SCRIPT: &str = concat!(
    private!(),
    owned!(),
    r#"PATH=/usr/bin:/bin; export PATH
dir=$1; token=$2; shift 2
private "${dir%/*}" && private "$dir" && owned "$dir" "$token" && [ -d "$dir/skills" ] && [ ! -L "$dir/skills" ] && [ -O "$dir/skills" ] || exit 1
while [ $# -ge 2 ]; do
  if [ -e "$dir/skills/$1" ] || [ -L "$dir/skills/$1" ]; then exit 1; fi
  /bin/ln -s -- "$2" "$dir/skills/$1" || exit 1
  shift 2
done"#
);

/// Removes the folders `$2 …` (`name token` pairs) from `$1`, which must
/// be private (the `private!` shell function): only names of the form
/// [`is_generation`] gives, only real folders of ours holding their token
/// (`.hal-owner`). Each is first renamed `.trash-<token>`, then removed: if
/// removing stops partway (a folder it can't empty, or the helper killed),
/// the name still says whose it is, and the next sweep finishes it. Prints
/// `DONE <name> <token>` once nothing of it is left, or for a folder there
/// that isn't the one made with that token (left alone): nothing more to do
/// for it. `rm -r` removes links, not their targets.
pub const SWEEP_SCRIPT: &str = concat!(
    private!(),
    owned!(),
    r#"PATH=/usr/bin:/bin; export PATH
base=$1; shift
private "$base" || exit 0
cd -- "$base" || exit 0
while [ $# -ge 2 ]; do
  d=$1; t=$2; shift 2
  case $d in [sp]*) ;; *) continue ;; esac
  n=${d#?}; a=${n%%-*}; b=${n#*-}
  [ "$a-$b" = "$n" ] && [ -n "$a" ] && [ -n "$b" ] || continue
  case $a$b in *[!0-9]*) continue ;; esac
  case $t in ''|*[!0-9a-f]*) continue ;; esac
  trash=.trash-$t
  if [ -d "$d" ] && [ ! -L "$d" ] && [ -O "$d" ] && owned "$d" "$t" \
    && [ ! -e "$trash" ] && [ ! -L "$trash" ]; then
    /bin/mv -- "$d" "$trash" || continue
  fi
  if [ -d "$trash" ] && [ ! -L "$trash" ] && [ -O "$trash" ]; then
    /bin/rm -rf -- "$base/$trash" 2>/dev/null
  fi
  if [ -e "$trash" ] || [ -L "$trash" ]; then continue; fi
  if [ -d "$d" ] && [ ! -L "$d" ] && [ -O "$d" ] && owned "$d" "$t"; then continue; fi
  echo "DONE $d $t"
done"#
);

/// The `(name, token)` pairs [`SWEEP_SCRIPT`]'s output says are done.
pub fn swept(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .filter_map(|line| {
            let (name, token) = line.strip_prefix("DONE ")?.split_once(' ')?;
            Some((name.to_owned(), token.to_owned()))
        })
        .collect()
}

/// A generated folder's name: `<s|p><digits>-<digits>`.
pub fn is_generation(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix(['s', 'p'])
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(a, b)| digits(a) && digits(b))
}

/// Whether `name` is safe as one path component (the app checks too).
pub fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Whether Claude trusts the folder, from [`TRUST_SCRIPT`]'s output, and
/// why. The folder it resolved must be `expect` (the real path the app's
/// resolver found the skills for), and the trusted folder must be it or one
/// above it, up to the root. Trusted: the checkout it walked (the root, or
/// outside a repository the folder itself), which repository skills must
/// come from. Anything else is `None`.
pub fn decide_trust(output: &str, expect: &str) -> (Option<String>, String) {
    let output = output.trim_end_matches('\n');
    if let Some(why) = output.strip_prefix("UNTRUSTED ") {
        return (None, why.to_owned());
    }
    let mut parts = output.splitn(3, '\0');
    let (Some(cwd), Some(root), Some(verdict)) = (
        parts.next().and_then(|p| p.strip_prefix("CWD ")),
        parts.next().and_then(|p| p.strip_prefix("ROOT ")),
        parts.next(),
    ) else {
        return (None, "the trust check's output didn't read".into());
    };
    if cwd != expect {
        return (None, format!("the folder resolves to {cwd}, not where its skills were found"));
    }
    if !hal_sdk::path::is_absolute(cwd) || !(root.is_empty() || within(cwd, root)) {
        return (None, "the folder's path didn't read".into());
    }
    if let Some(why) = verdict.strip_prefix("UNTRUSTED ") {
        return (None, why.to_owned());
    }
    match verdict.strip_prefix("TRUSTED ") {
        Some(dir) if within(cwd, dir) && (root.is_empty() || within(dir, root)) => {
            let bound = if root.is_empty() { cwd } else { root };
            (Some(bound.to_owned()), format!("{dir} is trusted"))
        }
        _ => (None, "the trust check's answer didn't read".into()),
    }
}

/// `path` is `root` or inside it.
pub fn within(path: &str, root: &str) -> bool {
    path == root || (!root.is_empty() && hal_sdk::path::is_within(path, root))
}

/// What to do next for a [`Prep`].
#[derive(Clone, Debug, PartialEq)]
pub enum Next {
    /// Nothing yet: wait for the next answer.
    Wait,
    /// Link these `(name, folder)` pairs ([`LINK_SCRIPT`]), then call
    /// [`Prep::linked`].
    Link(Vec<(String, String)>),
    /// Ask `reload_plugins` ([`LIST`]), then `reload_skills` ([`SKILLS`]).
    List,
    /// Done ([`Prep::done`]): release what waited.
    Finish,
    /// Done, but links may be loaded that couldn't be confirmed: replace
    /// the process with one without imports, then release what waited.
    Restart,
}

/// Setting up one process's imported skills (module docs). Kept with the
/// session, so a reload knows whether it was finished.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prep {
    /// The generated plugin's folder.
    pub dir: String,
    /// The token the launch script writes in it (`.hal-owner`).
    pub token: String,
    /// What the app sent.
    pub imports: ImportedSkills,
    /// The folder's real path, as the app's resolver found it (the first
    /// of `trust_paths`): trust counts only for it.
    pub expect: String,
    /// Claude trusts the checkout. `None`: still asking.
    pub trusted: Option<bool>,
    /// Trusted: the checkout the trust check walked. Repository skills pass
    /// only from inside it.
    pub bound: String,
    /// Names the session has without imports, lowercased. `None`: not
    /// listed yet.
    pub reserved: Option<Vec<String>>,
    /// The skills linked, or being linked.
    pub chosen: Vec<ImportedSkill>,
    /// Linking was asked for: from now on, links may be loaded.
    pub linking: bool,
    /// The commands the last `reload_plugins` listed (waiting for its
    /// `reload_skills`).
    pub listed: Option<Vec<CommandInfo>>,
    /// Imported skills Claude lists as chosen: `hal-imported:<name>`.
    pub verified: Vec<String>,
    /// The final lists, once done: the session's commands and skills.
    pub commands: Option<Vec<CommandInfo>>,
    pub skills: Option<Vec<String>>,
    pub done: bool,
    /// Why it failed, for the caller to log (not kept).
    pub why: Option<String>,
}
hal_sdk::persist!(Prep {
    dir,
    token,
    imports,
    expect,
    trusted,
    bound,
    reserved,
    chosen,
    linking,
    listed,
    verified,
    commands,
    skills,
    done
});

impl Prep {
    /// A setup for `imports` in `dir`, and whether it needs [`Prep::trust`]
    /// (only for skills from the repository).
    pub fn new(dir: String, imports: ImportedSkills) -> (Self, bool) {
        let ask = has_repo_skills(&imports);
        let expect = imports.trust_paths.first().cloned().unwrap_or_default();
        let prep =
            Self { dir, imports, expect, trusted: (!ask).then_some(false), ..Self::default() };
        (prep, ask)
    }

    /// The folder the process must run in for repository skills to pass
    /// ([`MAKE_DIR`]'s `$4`): [`Prep::expect`], or empty without any.
    pub fn bind_cwd(&self) -> &str {
        if has_repo_skills(&self.imports) { &self.expect } else { "" }
    }

    /// Once released and nothing more can change: keep only what later
    /// events are checked against (which of ours are verified, and the
    /// final commands until the `initialize` answer has been seen).
    pub fn trim(&mut self, initialized: bool) {
        self.imports = ImportedSkills::default();
        self.reserved = None;
        self.chosen.clear();
        self.listed = None;
        self.skills = None;
        if initialized {
            self.commands = None;
        }
    }

    /// Whether `name` (as Claude lists it) may be offered: anything not
    /// ours, and ours only once verified.
    pub fn offers(&self, name: &str) -> bool {
        !is_ours(name) || self.verified.iter().any(|v| v == name)
    }

    /// The trust check answered: trusted, the checkout it walked
    /// ([`decide_trust`]).
    pub fn trust(&mut self, bound: Option<String>) -> Next {
        if self.done {
            return Next::Wait;
        }
        self.trusted = Some(bound.is_some());
        self.bound = bound.unwrap_or_default();
        self.advance()
    }

    /// `reload_plugins` answered, before anything was linked.
    pub fn baseline(&mut self, payload: &Value) -> Next {
        if self.done || self.reserved.is_some() {
            return Next::Wait;
        }
        let names = match self.check(payload).and_then(|_| reserved(payload)) {
            Ok(names) => names,
            Err(err) => return self.fail_with(&err),
        };
        if names.iter().any(|n| is_ours(n)) {
            return self.fail_with(&format!("{NAMESPACE} lists skills of its own"));
        }
        self.reserved = Some(names.into_iter().collect());
        self.advance()
    }

    /// A catalog proves anything only if it's complete (every command named,
    /// with a list of named aliases if any; every plugin with a name and a
    /// path) and our plugin is loaded, once, from our folder: its commands.
    fn check<'a>(&self, payload: &'a Value) -> Result<&'a [Value], String> {
        let commands = payload
            .get("commands")
            .and_then(Value::as_array)
            .ok_or("Claude Code didn't list its commands")?;
        if commands.iter().any(|c| command_names(c).is_none()) {
            return Err("Claude Code listed a command it didn't name in full".into());
        }
        let plugins = payload
            .get("plugins")
            .and_then(Value::as_array)
            .ok_or("Claude Code didn't list its plugins")?
            .iter()
            .map(|p| Some((p.get("name")?.as_str()?, p.get("path")?.as_str()?)))
            .collect::<Option<Vec<_>>>()
            .ok_or("Claude Code listed a plugin without its name or path")?;
        let ours: Vec<&str> =
            plugins.iter().filter(|(name, _)| *name == NAMESPACE).map(|(_, path)| *path).collect();
        match ours[..] {
            [path] if path == self.dir => Ok(commands),
            [] => Err("the generated plugin didn't load".into()),
            _ => Err(format!("another plugin is named {NAMESPACE}")),
        }
    }

    /// Choose once trust and the baseline are known: eligible skills first
    /// (trust, manual-only, safe names), then the first free name of each.
    fn advance(&mut self) -> Next {
        let (Some(trusted), Some(reserved)) = (self.trusted, &self.reserved) else {
            return Next::Wait;
        };
        if self.linking {
            return Next::Wait;
        }
        let mut eligible = self.imports.passable(trusted, false);
        // A repository's only from the checkout whose trust was checked.
        let bound = &self.bound;
        eligible.skills.retain(|s| {
            safe_name(&s.name)
                && hal_sdk::path::is_absolute(&s.path)
                && (s.scope == "home" || (!bound.is_empty() && within(&s.path, bound)))
        });
        self.chosen = eligible.select(reserved).into_iter().cloned().collect();
        if self.chosen.is_empty() {
            self.done = true;
            return Next::Finish;
        }
        self.linking = true;
        Next::Link(self.chosen.iter().map(|s| (s.name.clone(), s.path.clone())).collect())
    }

    /// The links are made (`ok`), or couldn't be (some may be).
    pub fn linked(&mut self, ok: bool) -> Next {
        if self.done {
            return Next::Wait;
        }
        if !ok {
            return self.fail_with("the links couldn't be made");
        }
        Next::List
    }

    /// `reload_plugins` answered after linking.
    pub fn listed(&mut self, payload: &Value) -> Next {
        if self.done || !self.linking {
            return Next::Wait;
        }
        if let Err(err) = self.check(payload) {
            return self.fail_with(&err);
        }
        self.listed = Some(crate::protocol::commands(payload));
        Next::Wait
    }

    /// `reload_skills` answered after `reload_plugins`: check.
    pub fn skills(&mut self, payload: &Value) -> Next {
        let Some(commands) = self.listed.take().filter(|_| !self.done) else {
            return Next::Wait;
        };
        let Some(skills) = payload.get("skills").and_then(Value::as_array) else {
            return self.fail_with("Claude Code didn't list its skills");
        };
        let Some(skills) = skills
            .iter()
            .map(|s| s.get("name").and_then(Value::as_str).map(str::to_owned))
            .collect::<Option<Vec<String>>>()
        else {
            return self.fail_with("Claude Code listed a skill without a name");
        };
        let chosen: Vec<String> =
            self.chosen.iter().map(|s| format!("{NAMESPACE}:{}", s.name)).collect();
        let names = commands.iter().map(|c| &c.name).chain(&skills);
        if let Some(other) = names.filter(|n| is_ours(n)).find(|n| !chosen.contains(n)) {
            return self.fail_with(&format!("Claude Code lists {other}, which wasn't chosen"));
        }
        self.verified =
            chosen.into_iter().filter(|n| commands.iter().any(|c| &c.name == n)).collect();
        self.done = true;
        self.commands = Some(commands.into_iter().filter(|c| self.offers(&c.name)).collect());
        self.skills = Some(skills.into_iter().filter(|s| self.offers(s)).collect());
        Next::Finish
    }

    /// Something failed (a request refused, too slow): no imports.
    pub fn fail(&mut self) -> Next {
        self.fail_with("it failed")
    }

    fn fail_with(&mut self, why: &str) -> Next {
        if self.done {
            return Next::Wait;
        }
        self.why = Some(why.to_owned());
        self.done = true;
        self.verified.clear();
        self.listed = None;
        self.commands = None;
        self.skills = None;
        if self.linking { Next::Restart } else { Next::Finish }
    }
}

/// Whether any of `imports` are from the repository.
fn has_repo_skills(imports: &ImportedSkills) -> bool {
    imports.skills.iter().any(|s| s.scope != "home")
}

/// A command's name and aliases, if it has a name and its aliases (if any)
/// are a list of names.
fn command_names(command: &Value) -> Option<Vec<&str>> {
    let mut names = vec![command.get("name")?.as_str()?];
    match command.get("aliases") {
        None | Some(Value::Null) => {}
        Some(aliases) => {
            for alias in aliases.as_array()? {
                names.push(alias.as_str()?);
            }
        }
    }
    Some(names)
}

/// A name in our plugin's namespace.
fn is_ours(name: &str) -> bool {
    name.strip_prefix(NAMESPACE).is_some_and(|rest| rest.starts_with(':'))
}

/// Every name the session has, as `reload_plugins` lists its commands,
/// lowercased: each command's, the part after `plugin:`, and their aliases.
/// A command not named in full fails it.
fn reserved(payload: &Value) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    let commands = payload.get("commands").and_then(Value::as_array);
    for c in commands.into_iter().flatten() {
        let all = command_names(c).ok_or("Claude Code listed a command it didn't name in full")?;
        for name in all {
            let name = name.to_lowercase();
            if let Some((_, bare)) = name.rsplit_once(':') {
                names.insert(bare.to_owned());
            }
            names.insert(name);
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    #[test]
    fn within_takes_windows_paths() {
        assert!(within("C:/me/app/a", "C:/me/app") && within("/a/b", "/") && within("x", "x"));
        assert!(!within("C:/me/apple", "C:/me/app") && !within("/a", ""));
    }

    use super::*;

    const DIR: &str = "/tmp/gen/s1-1";
    #[cfg(unix)]
    const TOKEN: &str = "0123456789abcdef";
    #[cfg(unix)]
    const OTHER: &str = "fedcba9876543210";
    #[cfg(unix)]
    const OWNER: &str = ".hal-owner";

    fn skill(name: &str, scope: &str, manual_only: bool) -> ImportedSkill {
        ImportedSkill {
            name: name.into(),
            path: format!("/tmp/example-app/.agents/skills/{name}"),
            kind: "agents".into(),
            scope: scope.into(),
            manual_only,
            ..ImportedSkill::default()
        }
    }

    fn imports(skills: Vec<ImportedSkill>) -> ImportedSkills {
        ImportedSkills {
            version: 1,
            generation: 1,
            skills,
            trust_paths: vec!["/tmp/example-app".into()],
        }
    }

    fn prep(skills: Vec<ImportedSkill>) -> Prep {
        Prep::new(DIR.into(), imports(skills)).0
    }

    fn plugins(commands: &str, plugins: &str) -> Value {
        Value::parse(&format!(r#"{{"commands":[{commands}],"plugins":[{plugins}]}}"#)).unwrap()
    }

    fn ours() -> String {
        format!(r#"{{"name":"hal-imported","path":"{DIR}"}}"#)
    }

    fn listed(names: &[&str]) -> Value {
        let commands: Vec<String> = names.iter().map(|n| format!(r#"{{"name":"{n}"}}"#)).collect();
        plugins(&commands.join(","), &ours())
    }

    fn skills(names: &[&str]) -> Value {
        let skills: Vec<String> = names.iter().map(|n| format!(r#"{{"name":"{n}"}}"#)).collect();
        Value::parse(&format!(r#"{{"skills":[{}]}}"#, skills.join(","))).unwrap()
    }

    /// Through linking, ready for the lists.
    fn linked(names: &[&str]) -> Prep {
        let mut p = prep(names.iter().map(|n| skill(n, "home", false)).collect());
        assert!(matches!(p.baseline(&plugins("", &ours())), Next::Link(_)));
        assert_eq!(p.linked(true), Next::List);
        p
    }

    #[test]
    fn native_names_plugin_skills_and_aliases_are_reserved() {
        let payload = plugins(
            r#"{"name":"Deploy"},{"name":"halicarnassus:ui-plugins"},{"name":"tools:lint","aliases":["fmt"]},{"name":"compact"}"#,
            &ours(),
        );
        let (mut p, ask) = Prep::new(
            DIR.into(),
            imports(vec![
                skill("deploy", "home", false),
                skill("ui-plugins", "home", false),
                skill("lint", "home", false),
                skill("fmt", "home", false),
                skill("compact", "home", false),
                skill("notes", "home", false),
                skill("NOTES", "home", false),
            ]),
        );
        assert!(!ask, "home skills need no trust check");
        assert_eq!(
            p.baseline(&payload),
            Next::Link(vec![("notes".into(), "/tmp/example-app/.agents/skills/notes".into())])
        );
    }

    #[test]
    fn repo_skills_wait_for_trust_and_pass_only_when_trusted() {
        let set = vec![skill("review", "repo", false), skill("notes", "home", false)];
        let (mut p, ask) = Prep::new(DIR.into(), imports(set.clone()));
        assert!(ask);
        assert_eq!(p.expect, "/tmp/example-app");
        assert_eq!(p.baseline(&plugins("", &ours())), Next::Wait);
        let Next::Link(links) = p.trust(None) else { panic!("links") };
        assert_eq!(links.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), ["notes"]);

        let mut p = prep(set);
        assert_eq!(p.trust(Some("/tmp/example-app".into())), Next::Wait);
        let Next::Link(links) = p.baseline(&plugins("", &ours())) else { panic!("links") };
        assert_eq!(links.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), ["review", "notes"]);
    }

    #[test]
    fn eligibility_comes_before_names_are_taken() {
        // A manual-only or unsafe package doesn't hide an eligible one of
        // the same name further down.
        let mut unsafe_path = skill("notes", "home", false);
        unsafe_path.path = "relative".into();
        let mut p = prep(vec![
            skill("notes", "repo", true),
            unsafe_path,
            skill("NOTES", "home", false),
            skill("../x", "home", false),
        ]);
        assert_eq!(p.trust(Some("/tmp/example-app".into())), Next::Wait);
        let Next::Link(links) = p.baseline(&plugins("", &ours())) else { panic!("links") };
        assert_eq!(links, [("NOTES".into(), "/tmp/example-app/.agents/skills/NOTES".into())]);
    }

    #[test]
    fn manual_only_skills_are_never_passed() {
        let mut p = prep(vec![skill("manual", "home", true)]);
        assert_eq!(p.baseline(&plugins("", &ours())), Next::Finish);
        assert!(p.done && p.chosen.is_empty());
    }

    #[test]
    fn a_namespace_owned_by_another_plugin_or_an_incomplete_list_means_no_imports() {
        let clash = plugins("", &format!(r#"{},{{"name":"hal-imported","path":"/x"}}"#, ours()));
        for payload in [
            clash,
            plugins("", ""),
            plugins(r#"{"name":"hal-imported:x"}"#, &ours()),
            Value::parse(r#"{"plugins":[]}"#).unwrap(),
            Value::parse(r#"{"commands":[]}"#).unwrap(),
        ] {
            let mut p = prep(vec![skill("notes", "home", false)]);
            assert_eq!(p.baseline(&payload), Next::Finish, "{payload:?}");
            assert!(p.done && !p.offers("hal-imported:x"));
        }
    }

    #[test]
    fn chosen_skills_are_verified_and_one_claude_doesnt_list_is_not_offered() {
        let mut p = linked(&["notes", "gone"]);
        assert_eq!(p.listed(&listed(&["hal-imported:notes", "dup"])), Next::Wait);
        assert_eq!(p.skills(&skills(&["hal-imported:notes", "dup"])), Next::Finish);
        assert_eq!(p.verified, ["hal-imported:notes"]);
        assert_eq!(p.skills.as_deref(), Some(&["hal-imported:notes".into(), "dup".into()][..]));
        assert!(p.offers("hal-imported:notes") && !p.offers("hal-imported:gone"));
    }

    #[test]
    fn a_list_with_something_of_ours_not_chosen_restarts_without_imports() {
        // Claude reads a package under another name.
        let mut p = linked(&["notes"]);
        assert_eq!(p.listed(&listed(&["hal-imported:other"])), Next::Wait);
        assert_eq!(p.skills(&skills(&[])), Next::Restart);
        assert!(p.done && p.verified.is_empty() && p.commands.is_none());
        // Or lets the model see one it shouldn't list at all.
        let mut p = linked(&["notes"]);
        assert_eq!(p.listed(&listed(&["hal-imported:notes"])), Next::Wait);
        assert_eq!(p.skills(&skills(&["hal-imported:extra"])), Next::Restart);
    }

    #[test]
    fn every_list_used_as_proof_is_checked_again() {
        // The final reload loads our namespace from somewhere else.
        let mut p = linked(&["notes"]);
        let moved =
            plugins(r#"{"name":"hal-imported:notes"}"#, r#"{"name":"hal-imported","path":"/x"}"#);
        assert_eq!(p.listed(&moved), Next::Restart);
        // Two of ours.
        let mut p = linked(&["notes"]);
        let two = plugins("", &format!(r#"{},{}"#, ours(), ours()));
        assert_eq!(p.listed(&two), Next::Restart);
        // An incomplete skills list.
        let mut p = linked(&["notes"]);
        assert_eq!(p.listed(&listed(&["hal-imported:notes"])), Next::Wait);
        assert_eq!(p.skills(&Value::parse("{}").unwrap()), Next::Restart);
        let mut p = linked(&["notes"]);
        assert_eq!(p.listed(&listed(&["hal-imported:notes"])), Next::Wait);
        assert_eq!(p.skills(&Value::parse(r#"{"skills":[{"x":1}]}"#).unwrap()), Next::Restart);
    }

    #[test]
    fn a_failure_after_linking_restarts_and_before_it_doesnt() {
        let mut p = prep(vec![skill("notes", "home", false)]);
        assert_eq!(p.fail(), Next::Finish, "nothing linked yet");
        let mut p = prep(vec![skill("notes", "home", false)]);
        assert!(matches!(p.baseline(&plugins("", &ours())), Next::Link(_)));
        assert_eq!(p.fail(), Next::Restart, "the links may be loading");
        assert_eq!(p.linked(true), Next::Wait, "done stays done");
        assert_eq!(linked(&["notes"]).fail(), Next::Restart);
        let mut p = prep(vec![skill("notes", "home", false)]);
        assert!(matches!(p.baseline(&plugins("", &ours())), Next::Link(_)));
        assert_eq!(p.linked(false), Next::Restart);
    }

    #[test]
    fn trust_follows_claudes_lookup_for_the_folder_the_skills_came_from() {
        let out =
            |cwd: &str, root: &str, verdict: &str| format!("CWD {cwd}\0ROOT {root}\0{verdict}\n");
        let yes = |dir: &str| format!("TRUSTED {dir}");
        assert!(decide_trust(&out("/tmp/r/a", "/tmp/r", &yes("/tmp/r")), "/tmp/r/a").0.is_some());
        assert!(decide_trust(&out("/tmp/r/a", "/tmp/r", &yes("/tmp/r/a")), "/tmp/r/a").0.is_some());
        assert!(decide_trust(&out("/tmp/x/y", "", &yes("/")), "/tmp/x/y").0.is_some());
        // Another folder than the resolver's, or a grant outside the chain.
        assert!(decide_trust(&out("/tmp/r/a", "/tmp/r", &yes("/tmp/r")), "/tmp/s/a").0.is_none());
        assert!(decide_trust(&out("/tmp/r/a", "/tmp/r", &yes("/tmp")), "/tmp/r/a").0.is_none());
        assert!(
            decide_trust(&out("/tmp/r/a", "/tmp/r", &yes("/tmp/r/a/b")), "/tmp/r/a").0.is_none()
        );
        assert!(decide_trust(&out("/tmp/r", "/elsewhere", &yes("/tmp/r")), "/tmp/r").0.is_none());
        // Fail closed.
        assert!(decide_trust("UNTRUSTED legacy\n", "/tmp/r").0.is_none());
        assert!(decide_trust(&out("/tmp/r", "/tmp/r", "UNTRUSTED none"), "/tmp/r").0.is_none());
        assert!(decide_trust(&out("/tmp/r", "/tmp/r", "maybe"), "/tmp/r").0.is_none());
        assert!(decide_trust("CWD /tmp/r\0ROOT /tmp/r", "/tmp/r").0.is_none());
        assert!(decide_trust(&out("rel", "", &yes("rel")), "rel").0.is_none());
    }

    #[test]
    fn setup_labels_are_recognized() {
        assert_eq!(label("imports-base_3"), Some(BASE));
        assert_eq!(label("imports-skills"), Some(SKILLS));
        assert_eq!(label("probe-skills"), None);
        assert_eq!(label("imports-baseline"), None);
        assert!(is_ours("hal-imported:x") && !is_ours("hal-importedx") && !is_ours("x"));
    }

    #[test]
    fn repository_skills_pass_only_from_the_checkout_whose_trust_was_checked() {
        let mut elsewhere = skill("other", "repo", false);
        elsewhere.path = "/tmp/example-appx/.agents/skills/other".into();
        let mut p =
            prep(vec![skill("review", "repo", false), elsewhere, skill("notes", "home", false)]);
        assert_eq!(p.trust(Some("/tmp/example-app".into())), Next::Wait);
        let Next::Link(links) = p.baseline(&plugins("", &ours())) else { panic!("links") };
        assert_eq!(links.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), ["review", "notes"]);
        // The launch is bound to the folder only with repository skills.
        assert_eq!(p.bind_cwd(), "/tmp/example-app");
        assert_eq!(prep(vec![skill("notes", "home", false)]).bind_cwd(), "");
    }

    #[test]
    fn a_malformed_catalog_member_means_no_imports() {
        for commands in [
            r#"{"name":"notes","aliases":"x"}"#,
            r#"{"name":"tools","aliases":["ok",3]}"#,
            r#"{"aliases":["notes"]}"#,
            r#"{"name":7}"#,
            r#""notes""#,
        ] {
            let mut p = prep(vec![skill("notes", "home", false)]);
            assert_eq!(p.baseline(&plugins(commands, &ours())), Next::Finish, "{commands}");
            assert!(p.done && p.chosen.is_empty());
        }
        let mut p = prep(vec![skill("notes", "home", false)]);
        let nameless = format!(r#"{},{{"path":"/x"}}"#, ours());
        assert_eq!(p.baseline(&plugins("", &nameless)), Next::Finish);
        let mut p = prep(vec![skill("notes", "home", false)]);
        assert_eq!(p.baseline(&plugins("", r#"{"name":"hal-imported"}"#)), Next::Finish);
        // Null aliases are none.
        let mut p = prep(vec![skill("notes", "home", false)]);
        assert!(matches!(
            p.baseline(&plugins(r#"{"name":"x","aliases":null}"#, &ours())),
            Next::Link(_)
        ));
        // And a malformed member of the final list restarts.
        let mut p = linked(&["notes"]);
        let bad = plugins(r#"{"name":"hal-imported:notes","aliases":{}}"#, &ours());
        assert_eq!(p.listed(&bad), Next::Restart);
    }

    #[test]
    fn a_trimmed_prep_keeps_what_later_events_need() {
        let mut p = linked(&["notes"]);
        assert_eq!(p.listed(&listed(&["hal-imported:notes"])), Next::Wait);
        assert_eq!(p.skills(&skills(&["hal-imported:notes"])), Next::Finish);
        p.trim(false);
        assert!(p.imports.skills.is_empty() && p.chosen.is_empty() && p.reserved.is_none());
        assert!(p.offers("hal-imported:notes") && p.commands.is_some());
        p.trim(true);
        assert!(p.commands.is_none() && p.offers("hal-imported:notes"));
    }

    #[test]
    fn a_prep_reads_back_as_saved() {
        let p = linked(&["notes"]);
        let json = hal_sdk::json::Persist::to_json(&p);
        assert_eq!(<Prep as hal_sdk::json::Persist>::from_json(&json), Some(p));
    }

    #[cfg(unix)]
    fn sh(script: &str, args: &[&str]) -> std::process::Output {
        std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .arg("sh")
            .args(args)
            .output()
            .unwrap()
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("hal-claude-{name}-{}", std::process::id()));
        if base.exists() {
            std::fs::remove_dir_all(&base).unwrap();
        }
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    #[cfg(unix)]
    fn the_folder_is_made_only_fresh_inside_a_real_parent() {
        let base = scratch("make");
        let make = |dir: &std::path::Path| {
            let script = format!(r#"{MAKE_DIR}printf '%s' "$made""#);
            let out = sh(&script, &["chosen", "off", dir.to_str().unwrap(), "", TOKEN]);
            String::from_utf8(out.stdout).unwrap() == "1"
        };
        let folder = base.join("imports/s1-1");
        assert!(make(&folder));
        assert_eq!(std::fs::read_to_string(folder.join(OWNER)).unwrap(), format!("{TOKEN}\n"));
        let manifest = std::fs::read_to_string(folder.join(".claude-plugin/plugin.json")).unwrap();
        assert!(
            Value::parse(&manifest).unwrap().get("name").and_then(Value::as_str) == Some(NAMESPACE)
        );
        assert!(!make(&folder), "never one that's there already");
        // A parent that's a link to somewhere else.
        std::fs::create_dir_all(base.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(base.join("elsewhere"), base.join("linked")).unwrap();
        assert!(!make(&base.join("linked/s1-2")));
        assert!(!base.join("elsewhere/s1-2").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    fn private(dir: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// A folder as the launch script makes it: private, with its token.
    #[cfg(unix)]
    fn generated(dir: &std::path::Path, token: &str) {
        private(dir);
        std::fs::create_dir_all(dir.join("skills")).unwrap();
        std::fs::write(dir.join(OWNER), format!("{token}\n")).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn the_scripts_link_and_sweep_only_ours() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch("imports");
        private(&base);
        let target = base.join("target");
        std::fs::create_dir_all(target.join("inner")).unwrap();
        let dir = base.join("s100-1");
        generated(&dir, TOKEN);
        let (d, t) = (dir.to_str().unwrap(), target.to_str().unwrap());
        assert!(sh(LINK_SCRIPT, &[d, TOKEN, "notes", t]).status.success());
        assert!(dir.join("skills/notes/inner").is_dir());
        assert!(!sh(LINK_SCRIPT, &[d, TOKEN, "notes", t]).status.success(), "never over one");
        // Not into a folder made with another token, or none.
        assert!(!sh(LINK_SCRIPT, &[d, OTHER, "y", t]).status.success());
        assert!(!sh(LINK_SCRIPT, &[d, "", "y", t]).status.success());
        // Not into a skills folder that's a link.
        let other = base.join("s100-2");
        private(&other);
        std::fs::write(other.join(OWNER), format!("{TOKEN}\n")).unwrap();
        std::os::unix::fs::symlink(&target, other.join("skills")).unwrap();
        assert!(!sh(LINK_SCRIPT, &[other.to_str().unwrap(), TOKEN, "x", t]).status.success());
        assert!(!target.join("x").exists());
        // Nor while others may write to the folder or its parent.
        let open = |path: &std::path::Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        open(&dir, 0o770);
        assert!(!sh(LINK_SCRIPT, &[d, TOKEN, "y", t]).status.success());
        open(&dir, 0o700);
        open(&base, 0o777);
        assert!(!sh(LINK_SCRIPT, &[d, TOKEN, "y", t]).status.success());
        assert!(!dir.join("skills/y").exists());
        let b = base.to_str().unwrap();
        // Nor sweeps then, and says nothing is done.
        let out = sh(SWEEP_SCRIPT, &[b, "s100-1", TOKEN]);
        assert!(dir.exists() && swept(&String::from_utf8(out.stdout).unwrap()).is_empty());
        open(&base, 0o700);
        // Only the names given, of our exact form, and real folders.
        for name in ["s100-1-backup", "s100-", "x100-1", "s-1", "p300-1"] {
            generated(&base.join(name), TOKEN);
        }
        std::os::unix::fs::symlink(&target, base.join("s100-4")).unwrap();
        let mut args = vec![b];
        for name in ["s100-1", "s100-2", "s100-1-backup", "s100-", "x100-1", "s-1", "s100-4"] {
            args.extend([name, TOKEN]);
        }
        let out = String::from_utf8(sh(SWEEP_SCRIPT, &args).stdout).unwrap();
        assert!(!dir.exists() && !other.exists());
        for name in ["s100-1-backup", "s100-", "x100-1", "s-1", "p300-1", "s100-4"] {
            assert!(base.join(name).exists(), "{name} stays");
        }
        assert!(target.join("inner").is_dir(), "a link's target stays");
        let done: Vec<String> = swept(&out).into_iter().map(|(n, _)| n).collect();
        // s100-4 is there but isn't one of ours: nothing more to do for it.
        assert_eq!(done, ["s100-1", "s100-2", "s100-4"]);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn a_folder_that_was_there_already_is_never_ours() {
        // Restored from a backup, or a counter that went back: a folder with
        // the name the launch was given.
        let base = scratch("preexisting");
        private(&base.join("imports"));
        let dir = base.join("imports/s5-1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sentinel"), "keep").unwrap();
        let script = format!(r#"{MAKE_DIR}printf '%s' "$made""#);
        let made = sh(&script, &["chosen", "off", dir.to_str().unwrap(), "", TOKEN]);
        assert_eq!(made.stdout, b"", "the launch refuses it");
        assert!(!dir.join(OWNER).exists());
        // Nothing links into it, and cleanup leaves it, and is done with it.
        let t = base.to_str().unwrap();
        assert!(!sh(LINK_SCRIPT, &[dir.to_str().unwrap(), TOKEN, "x", t]).status.success());
        let b = base.join("imports");
        let out = sh(SWEEP_SCRIPT, &[b.to_str().unwrap(), "s5-1", TOKEN]);
        assert_eq!(swept(&String::from_utf8(out.stdout).unwrap()), [("s5-1".into(), TOKEN.into())]);
        assert_eq!(std::fs::read_to_string(dir.join("sentinel")).unwrap(), "keep");
        // An older folder of ours by that name, made with another token,
        // stays too.
        std::fs::write(dir.join(OWNER), format!("{OTHER}\n")).unwrap();
        assert!(sh(SWEEP_SCRIPT, &[b.to_str().unwrap(), "s5-1", TOKEN]).status.success());
        assert!(dir.join("sentinel").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn a_folder_removed_partway_is_finished_by_the_next_sweep() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch("partial");
        private(&base);
        let dir = base.join("s7-1");
        generated(&dir, TOKEN);
        // A subfolder it can't empty.
        let stuck = dir.join("skills/stuck");
        std::fs::create_dir_all(&stuck).unwrap();
        std::fs::write(stuck.join("file"), "x").unwrap();
        std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o500)).unwrap();
        let b = base.to_str().unwrap();
        let sweep =
            || swept(&String::from_utf8(sh(SWEEP_SCRIPT, &[b, "s7-1", TOKEN]).stdout).unwrap());
        assert!(sweep().is_empty(), "not done: the record stays");
        let trash = base.join(format!(".trash-{TOKEN}"));
        assert!(trash.exists() && !dir.exists(), "set aside under its token");
        // Again while it's still stuck: still not done.
        assert!(sweep().is_empty());
        std::fs::set_permissions(
            trash.join("skills/stuck"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        assert_eq!(sweep(), [("s7-1".into(), TOKEN.into())]);
        assert!(!trash.exists() && !dir.exists());
        // Stopped after renaming (or after the marker went): the next sweep
        // finds it by its name.
        generated(&dir, TOKEN);
        std::fs::rename(&dir, &trash).unwrap();
        std::fs::remove_file(trash.join(".hal-owner")).unwrap();
        assert_eq!(sweep(), [("s7-1".into(), TOKEN.into())]);
        assert!(!trash.exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn helpers_never_run_a_program_from_the_repository() {
        // A checkout with its own `wc`, `dirname`, `mkdir`, `ln`, `rm` and
        // `stat`, with `.` first in PATH: none of them runs.
        let base = scratch("planted");
        let repo = base.join("repo");
        let flag = base.join("ran");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        for tool in ["wc", "dirname", "mkdir", "ln", "rm", "mv", "stat", "osascript", "cat"] {
            let path = repo.join(tool);
            std::fs::write(&path, format!("#!/bin/sh\necho {tool} >> '{}'\n", flag.display()))
                .unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
        }
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".claude.json"), r#"{"projects":{}}"#).unwrap();
        let path = format!(".:{}:/usr/bin:/bin", repo.display());
        let run = |script: &str, args: &[&str]| {
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .arg("sh")
                .args(args)
                .current_dir(&repo)
                .env("PATH", &path)
                .env("HOME", &home)
                .env_remove("CLAUDE_CONFIG_DIR")
                .output()
                .unwrap()
        };
        let r = repo.to_str().unwrap();
        let out = run(TRUST_SCRIPT, &[r]);
        assert!(String::from_utf8_lossy(&out.stdout).contains("CWD "), "{out:?}");
        let imports = base.join("imports/s1-1");
        let made = run(
            &format!(r#"{MAKE_DIR}printf '%s' "$made""#),
            &["chosen", "off", imports.to_str().unwrap(), r, TOKEN],
        );
        assert_eq!(made.stdout, b"1");
        let i = imports.to_str().unwrap();
        assert!(run(LINK_SCRIPT, &[i, TOKEN, "notes", r]).status.success());
        let b = base.join("imports");
        assert!(run(SWEEP_SCRIPT, &[b.to_str().unwrap(), "s1-1", TOKEN]).status.success());
        assert!(!imports.exists());
        assert!(!flag.exists(), "ran {:?}", std::fs::read_to_string(&flag));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn generation_names_are_exact() {
        assert!(is_generation("s1765000000-12") && is_generation("p1-1"));
        for name in ["s1-1-backup", "s1-", "s-1", "x1-1", "s1", "s1-1/..", "", "s１-1"] {
            assert!(!is_generation(name), "{name}");
        }
    }

    #[test]
    fn the_trust_script_keeps_path_bytes_and_says_only_the_verdict() {
        if !std::path::Path::new("/usr/bin/osascript").exists() {
            return;
        }
        let base = scratch("trustpaths");
        let home = base.join("home");
        let plain = base.join("repo");
        let newline = base.join("repo\n");
        for repo in [&plain, &newline] {
            std::fs::create_dir_all(repo.join(".git")).unwrap();
            std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        }
        std::fs::create_dir_all(&home).unwrap();
        let secret = "sk-example-not-a-secret";
        let config = format!(
            r#"{{"projects":{{"{}":{{"hasTrustDialogAccepted":true,"mcpServers":{{"x":{{"env":{{"K":"{secret}"}}}}}}}}}}}}"#,
            plain.display()
        );
        std::fs::write(home.join(".claude.json"), config).unwrap();
        let run = |dir: &std::path::Path| {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(TRUST_SCRIPT)
                .arg("sh")
                .arg(dir)
                .env("HOME", &home)
                .env_remove("CLAUDE_CONFIG_DIR")
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        let out = run(&plain);
        assert!(!out.contains(secret), "the config itself never comes out");
        assert!(decide_trust(&out, plain.to_str().unwrap()).0.is_some(), "{out:?}");
        // A sibling whose name ends in a line break doesn't take its grant.
        let out = run(&newline);
        assert!(decide_trust(&out, newline.to_str().unwrap()).0.is_none(), "{out:?}");
        assert!(decide_trust(&out, plain.to_str().unwrap()).0.is_none(), "{out:?}");
        std::fs::remove_dir_all(&base).unwrap();
    }
}
