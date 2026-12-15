//! Making a session resumable on another account (`agent.prepare`): Claude
//! Code keeps a session's transcript in its config folder
//! (`projects/<encoded cwd>/<session id>.jsonl`), so `--resume` only works in
//! the folder it was written to. Before a thread resumes under another
//! account's folder, its session is copied across; the old folder keeps its
//! copy.
//!
//! The copy runs as a shell helper process (`copy-<request id>`), so nothing
//! waits on the main thread; its last line says what it did. It answers on
//! the request with the session's new state (`{"config_dir": …}`: Claude's
//! state has nothing else), or why it can't.

use hal_sdk::{
    agent::{self, Event, PrepareRequest},
    host,
    json::Value,
    process::{self, Output, Spawn},
};

/// A copy's helper process is this and the host's request id.
pub const PREFIX: &str = "copy-";

/// The key the session state names its config folder by.
pub const STATE_KEY: &str = "config_dir";

/// Exit code: the folder the session was recorded in doesn't have it.
const SOURCE_MISSING: i32 = 3;

/// `$1` session id, `$2` the folder it last ran in (empty: not recorded),
/// `$3` the target folder (empty: the CLI's default), `$4` the host's home
/// folder (used over `$HOME`, which in Git for Windows' `sh` is an MSYS2
/// POSIX path like `/c/Users/…` rather than `C:/Users/…`). The recorded
/// folder is the only source when there is one: it has the newest
/// transcript, so it wins over a copy already in the target, and a session
/// missing there isn't taken from anywhere else. Only a session with no
/// recorded folder is looked for in the target, then the default folders,
/// then every `~/.claude*`. The sibling folder (subagents, large tool
/// results) and the file history go first, the transcript last and
/// atomically: it marks the session as there, so a half-finished copy is
/// tried again next time. Prints `<what>\t<source>\t<target>` last.
const SCRIPT: &str = r#"set -e
sid=$1 recorded=$2 target=$3 home=${4:-$HOME}
bs='\'
case $home in
  [A-Za-z]:/*|[A-Za-z]:"$bs"*) win=1 ;;
  *) win= ;;
esac
upper_drive() {
  case $1 in
    a) printf A ;; b) printf B ;; c) printf C ;; d) printf D ;; e) printf E ;;
    f) printf F ;; g) printf G ;; h) printf H ;; i) printf I ;; j) printf J ;;
    k) printf K ;; l) printf L ;; m) printf M ;; n) printf N ;; o) printf O ;;
    p) printf P ;; q) printf Q ;; r) printf R ;; s) printf S ;; t) printf T ;;
    u) printf U ;; v) printf V ;; w) printf W ;; x) printf X ;; y) printf Y ;;
    z) printf Z ;; *) printf '%s' "$1" ;;
  esac
}
expand() {
  p=$1
  if [ -n "$win" ]; then
    while :; do
      case $p in
        *"$bs"*) p="${p%%"$bs"*}/${p#*"$bs"}" ;;
        *) break ;;
      esac
    done
  fi
  case $p in
    "~") p=$home ;;
    "~/"*) p=$home/${p#"~/"} ;;
  esac
  if [ -n "$win" ]; then
    case $p in
      /[A-Za-z])
        d=$(upper_drive "${p#/}")
        p="$d:/"
        ;;
      /[A-Za-z]/*)
        rest=${p#/}
        d=$(upper_drive "${rest%%/*}")
        p="$d:/${rest#*/}"
        ;;
      [a-z]:/*)
        d=$(upper_drive "${p%%:*}")
        p="$d:${p#?:}"
        ;;
    esac
  fi
  while [ "$p" != / ] && [ "${p%/}" != "$p" ]; do
    case $win:$p in
      1:[A-Za-z]:/) break ;;
    esac
    p=${p%/}
  done
  printf '%s' "$p"
}
same_dir() {
  [ "$1" = "$2" ] || [ "$1" -ef "$2" ]
}
home=$(expand "$home")
[ -n "$target" ] || target=${CLAUDE_CONFIG_DIR:-$home/.claude}
target=$(expand "$target")
find_in() {
  for f in "$1"/projects/*/"$sid.jsonl"; do
    if [ -f "$f" ]; then printf '%s' "$f"; return 0; fi
  done
  return 1
}
copy() {
  dir=${2%/*}
  project=${dir##*/}
  to=$target/projects/$project
  /bin/mkdir -p "$to"
  if [ -d "$dir/$sid" ]; then
    /bin/mkdir -p "$to/$sid"
    /bin/cp -R "$dir/$sid/." "$to/$sid/"
  fi
  if [ -d "$1/file-history/$sid" ]; then
    /bin/mkdir -p "$target/file-history/$sid"
    /bin/cp -R "$1/file-history/$sid/." "$target/file-history/$sid/"
  fi
  /bin/cp "$2" "$to/$sid.jsonl.hal-tmp"
  /bin/mv -f "$to/$sid.jsonl.hal-tmp" "$to/$sid.jsonl"
  printf 'copied\t%s\t%s\n' "$1" "$target"
}
if [ -n "$recorded" ]; then
  recorded=$(expand "$recorded")
  if ! t=$(find_in "$recorded"); then
    printf 'source-missing\t%s\t%s\n' "$recorded" "$target"
    exit 3
  fi
  if same_dir "$recorded" "$target"; then
    printf 'ready\t\t%s\n' "$target"
    exit 0
  fi
  copy "$recorded" "$t"
  exit 0
fi
if find_in "$target" >/dev/null; then
  printf 'ready\t\t%s\n' "$target"
  exit 0
fi
for c in "${CLAUDE_CONFIG_DIR:-}" "$home/.claude" "$home"/.claude*; do
  [ -n "$c" ] && [ -d "$c" ] || continue
  c=$(expand "$c")
  ! same_dir "$c" "$target" || continue
  if t=$(find_in "$c"); then
    copy "$c" "$t"
    exit 0
  fi
done
printf 'missing\t\t%s\n' "$target"
"#;

/// Normalize a Windows config folder path: backslashes to `/`, MSYS2 drive
/// paths (`/c/…` or `/c`) to `C:/…`, and drive letters uppercase, matching
/// `host::home_dir()` (`C:/Users/…`).
pub fn normalize_windows(path: &str) -> String {
    let p = path.replace('\\', "/");
    let mut chars = p.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some('/'), Some(drive), None) if drive.is_ascii_alphabetic() => {
            format!("{}:/", drive.to_ascii_uppercase())
        }
        (Some('/'), Some(drive), Some('/')) if drive.is_ascii_alphabetic() => {
            format!("{}:/{}", drive.to_ascii_uppercase(), chars.as_str())
        }
        (Some(drive), Some(':'), Some('/')) if drive.is_ascii_lowercase() => {
            format!("{}:/{}", drive.to_ascii_uppercase(), chars.as_str())
        }
        _ => p,
    }
}

/// The helper's command line for `request`, copying into `target` (an
/// account's folder as configured: `~/…`, or empty for the default), with
/// the host's `home` folder.
pub fn command(request: &PrepareRequest, target: &str, home: &str) -> Vec<String> {
    let recorded = request
        .session_state
        .as_ref()
        .and_then(|s| s.get(STATE_KEY))
        .and_then(Value::as_str)
        .unwrap_or_default();
    ["/bin/sh", "-c", SCRIPT, "sh", &request.resume, recorded, target, home]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// `recorded` (a session's state) with its config folder now `dir`.
pub fn state_in(recorded: Option<&Value>, dir: &str) -> Value {
    let mut fields = match recorded {
        Some(Value::Object(fields)) => fields.clone(),
        _ => Default::default(),
    };
    fields.insert(STATE_KEY.into(), Value::String(dir.to_owned()));
    Value::Object(fields)
}

/// Start copying for request `request` into `target`.
pub fn start(request: &str, prepare: &PrepareRequest, target: &str) -> Result<(), String> {
    let home = host::home_dir();
    Spawn::new(command(prepare, target, &home))
        .cwd(&process::temp_dir())
        .start(&format!("{PREFIX}{request}"))
}

/// Stop the copy for request `request` (the host gave up on it). Its
/// transcript goes last, so a copy cut short is never taken for one.
pub fn stop(request: &str) {
    process::kill(&format!("{PREFIX}{request}"));
}

/// Helper process `process` exited with `code`: answer its request with
/// the new folder, or why not.
pub fn finish(process: &str, code: Option<i32>) {
    let Some(request) = process.strip_prefix(PREFIX) else { return };
    let output = Output::new(process).read_string();
    process::forget(process);
    let event = match answer(&output, code, &host::home_dir()) {
        Ok(state) => Event::SessionState { state },
        Err(error) => Event::CommandFailed { command: "agent.prepare".into(), error },
    };
    if let Err(err) = agent::emit(request, &[event]) {
        host::log(&format!("[claude] couldn't answer {request}: {err}"));
    }
}

/// What the helper's `output` and exit `code` mean: the new session state
/// (`config_dir`: where the session is now), or why it can't resume there,
/// as a phrase for the host's notice.
pub fn answer(output: &str, code: Option<i32>, home: &str) -> Result<Value, String> {
    let last = output.lines().rev().find(|l| l.split('\t').count() == 3);
    let fields: Vec<&str> = last.map(|l| l.split('\t').collect()).unwrap_or_default();
    match (code, fields.as_slice()) {
        (Some(0), [_, _, target]) => {
            Ok(Value::Object([(STATE_KEY.into(), Value::String((*target).to_owned()))].into()))
        }
        (Some(SOURCE_MISSING), [_, source, target]) if same_path(source, target, home) => {
            Err(format!("its session is no longer in {}", tidy(source, home)))
        }
        (Some(SOURCE_MISSING), [_, source, _]) => Err(format!(
            "its session isn't in {}, the Claude config folder it last ran in",
            tidy(source, home)
        )),
        _ => {
            let said = output.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
            let how = code.map_or_else(|| "was stopped".to_owned(), |c| format!("exited with {c}"));
            Err(format!("its session couldn't be copied (the copy {how}: {said})"))
        }
    }
}

/// Whether `a` and `b` name the same folder, case-insensitively on Windows.
fn same_path(a: &str, b: &str, home: &str) -> bool {
    if hal_sdk::path::is_windows(home)
        || hal_sdk::path::is_windows(a)
        || hal_sdk::path::is_windows(b)
    {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// `path` for display, with the home folder as `~`.
fn tidy(path: &str, home: &str) -> String {
    match hal_sdk::path::strip_dir(path, home) {
        Some("") if !home.is_empty() => "~".to_owned(),
        Some(rest) if !home.is_empty() => format!("~/{rest}"),
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let n =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hal-copy-{name}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    /// Run the helper with explicit `home` (the host's home folder),
    /// shell `$HOME`, and optional `CLAUDE_CONFIG_DIR`: its answer, as the
    /// plugin reads it.
    fn run_with(
        sid: &str,
        recorded: Option<&str>,
        target: &str,
        home: &str,
        env_home: &str,
        env_config_dir: Option<&str>,
    ) -> Result<Value, String> {
        let request = PrepareRequest {
            resume: sid.into(),
            account: None,
            session_state: recorded.map(|r| {
                Value::Object([(STATE_KEY.to_owned(), Value::String(r.to_owned()))].into())
            }),
        };
        let cmd = command(&request, target, home);
        let mut proc = std::process::Command::new(&cmd[0]);
        proc.args(&cmd[1..]).env("HOME", env_home).current_dir(std::env::temp_dir());
        match env_config_dir {
            Some(dir) => proc.env("CLAUDE_CONFIG_DIR", dir),
            None => proc.env_remove("CLAUDE_CONFIG_DIR"),
        };
        let out = proc.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        answer(&text, out.status.code(), home)
    }

    /// Run the helper with `home` as both the host's home folder and `$HOME`
    /// (and no `CLAUDE_CONFIG_DIR`): its answer, as the plugin reads it.
    fn run(sid: &str, recorded: Option<&Path>, target: &str, home: &Path) -> Result<Value, String> {
        let home_str = home.display().to_string();
        let rec_str = recorded.map(|r| r.display().to_string());
        run_with(sid, rec_str.as_deref(), target, &home_str, &home_str, None)
    }

    /// A start records where the session runs, keeping what else the
    /// state held.
    #[test]
    fn a_start_records_its_folder_in_the_state() {
        assert_eq!(state_in(None, "/a").to_string(), r#"{"config_dir":"/a"}"#);
        let recorded = Value::parse(r#"{"config_dir":"/old","extra":1}"#);
        assert_eq!(
            state_in(recorded.as_ref(), "/b").to_string(),
            r#"{"config_dir":"/b","extra":1}"#
        );
        assert_eq!(state_in(Some(&Value::Null), "/c").to_string(), r#"{"config_dir":"/c"}"#);
    }

    fn dir_of(state: &Value) -> &str {
        state.get(STATE_KEY).and_then(Value::as_str).unwrap()
    }

    #[test]
    fn copies_from_the_recorded_folder_over_a_stale_copy() {
        let home = scratch("recorded");
        let (old, new) = (home.join("old"), home.join("new"));
        write(&old.join("projects/-x/abc.jsonl"), "newest");
        write(&old.join("projects/-x/abc/subagents/a.jsonl"), "sub");
        write(&old.join("file-history/abc/f@v1"), "v1");
        write(&new.join("projects/-x/abc.jsonl"), "stale");
        write(&new.join("projects/-x/abc/subagents/kept.jsonl"), "kept");

        let state = run("abc", Some(&old), &new.display().to_string(), &home).unwrap();
        assert_eq!(dir_of(&state), new.display().to_string());
        assert_eq!(read(&new.join("projects/-x/abc.jsonl")), "newest");
        assert_eq!(read(&new.join("projects/-x/abc/subagents/a.jsonl")), "sub");
        assert_eq!(read(&new.join("projects/-x/abc/subagents/kept.jsonl")), "kept");
        assert_eq!(read(&new.join("file-history/abc/f@v1")), "v1");
        assert!(!new.join("projects/-x/abc.jsonl.hal-tmp").exists());
        assert_eq!(read(&old.join("projects/-x/abc.jsonl")), "newest", "the source stays");

        // Already there and recorded there: nothing to do.
        let same = run("abc", Some(&new), &format!("{}/", new.display()), &home).unwrap();
        assert_eq!(dir_of(&same), new.display().to_string());
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_stale_target_copy_isnt_used_when_the_recorded_folder_lacks_the_session() {
        let home = scratch("stale");
        let (recorded, target) = (home.join("recorded"), home.join("target"));
        std::fs::create_dir_all(&recorded).unwrap();
        write(&target.join("projects/-x/abc.jsonl"), "stale");
        let gone = run("abc", Some(&recorded), &target.display().to_string(), &home).unwrap_err();
        assert_eq!(
            gone,
            "its session isn't in ~/recorded, the Claude config folder it last ran in"
        );
        // Recorded in the target itself, and gone from it.
        let gone = run("abc", Some(&recorded), &recorded.display().to_string(), &home).unwrap_err();
        assert_eq!(gone, "its session is no longer in ~/recorded");
        assert_eq!(read(&target.join("projects/-x/abc.jsonl")), "stale");
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_copy_error_is_an_error() {
        let home = scratch("error");
        let (recorded, target) = (home.join("recorded"), home.join("target"));
        write(&recorded.join("projects/-x/abc.jsonl"), "newest");
        // `projects` can't be made in the target: a file is in its place.
        write(&target.join("projects"), "not a folder");
        let err = run("abc", Some(&recorded), &target.display().to_string(), &home).unwrap_err();
        assert!(err.starts_with("its session couldn't be copied (the copy exited with 1"), "{err}");
        std::fs::remove_dir_all(&home).unwrap();
    }

    /// A → B → A: back in A it continues B's transcript, not A's older copy.
    #[test]
    fn a_to_b_to_a_continues_the_newest_transcript() {
        let home = scratch("aba");
        let (a, b) = (home.join("a"), home.join("b"));
        let transcript = "projects/-x/abc.jsonl";
        write(&a.join(transcript), "turn 1\n");
        run("abc", Some(&a), &b.display().to_string(), &home).unwrap();
        write(&b.join(transcript), "turn 1\nturn 2 in b\n");
        run("abc", Some(&b), &a.display().to_string(), &home).unwrap();
        assert_eq!(read(&a.join(transcript)), "turn 1\nturn 2 in b\n");
        std::fs::remove_dir_all(&home).unwrap();
    }

    /// A session saved before folders were recorded: found in the target,
    /// else in `~/.claude` or another `~/.claude*`; the default target is
    /// `~/.claude` and `~/` folders are expanded.
    #[test]
    fn an_unrecorded_session_is_looked_for() {
        let home = scratch("unrecorded");
        write(&home.join(".claude-old/projects/-x/abc.jsonl"), "old");
        let state = run("abc", None, "~/.claude-work", &home).unwrap();
        assert_eq!(dir_of(&state), home.join(".claude-work").display().to_string());
        assert_eq!(read(&home.join(".claude-work/projects/-x/abc.jsonl")), "old");
        // In the target already: ready.
        assert!(run("abc", None, "~/.claude-work", &home).is_ok());
        // Nowhere: `--resume` says so itself.
        let state = run("nope", None, "", &home).unwrap();
        assert_eq!(dir_of(&state), home.join(".claude").display().to_string());
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn the_answer_is_the_folder_or_why_not() {
        let state = answer("copied\t/a\t/b\n", Some(0), "/Users/me").unwrap();
        assert_eq!(state.to_string(), r#"{"config_dir":"/b"}"#);
        assert!(answer("", None, "/Users/me").unwrap_err().contains("was stopped"));
        assert_eq!(tidy("/Users/me/.claude", "/Users/me"), "~/.claude");
        assert_eq!(tidy("/Users/meg", "/Users/me"), "/Users/meg");
        assert_eq!(tidy("C:/Users/Ada/.claude", "C:/Users/Ada"), "~/.claude");
        assert_eq!(tidy("c:/users/ada/.claude", "C:/Users/Ada"), "~/.claude");
        // Windows case-only difference still reports the same folder.
        assert_eq!(
            answer(
                "source-missing\tC:/Users/Ada/.claude\tC:/Users/ada/.claude\n",
                Some(3),
                "C:/Users/Ada"
            )
            .unwrap_err(),
            "its session is no longer in ~/.claude"
        );
    }

    #[test]
    fn normalizes_windows_and_msys_paths() {
        assert_eq!(normalize_windows(r"C:\Users\Ada\.claude"), "C:/Users/Ada/.claude");
        assert_eq!(normalize_windows("/c/Users/Ada/.claude"), "C:/Users/Ada/.claude");
        assert_eq!(normalize_windows("/C/Users/Ada/.claude"), "C:/Users/Ada/.claude");
        assert_eq!(normalize_windows("/c"), "C:/");
        assert_eq!(normalize_windows("c:/Users/Ada/.claude"), "C:/Users/Ada/.claude");
        assert_eq!(normalize_windows(r"\\nas\share\claude"), "//nas/share/claude");
        assert_eq!(normalize_windows("~/.claude"), "~/.claude");
    }

    /// Reproduces the Windows Git-Bash bug: the host's home (`C:/Users/…`)
    /// differs from MSYS2's `$HOME` (`/c/Users/…`), and aliases to the same
    /// folder must not trigger a self-copy (which fails in `cp -R` once
    /// subagents or `file-history` exist).
    #[test]
    #[cfg(unix)]
    fn resuming_in_the_same_folder_never_copies_onto_itself() {
        let base = scratch("same-folder");
        let real_home = base.join("real");
        let msys_home = base.join("msys");
        std::fs::create_dir_all(&real_home).unwrap();
        std::os::unix::fs::symlink(&real_home, &msys_home).unwrap();
        let claude_dir = real_home.join(".claude");
        write(&claude_dir.join("projects/-x/abc.jsonl"), "turn 1\n");
        write(&claude_dir.join("projects/-x/abc/subagents/a.jsonl"), "sub");
        write(&claude_dir.join("file-history/abc/f@v1"), "v1");

        let real_s = real_home.display().to_string();
        let msys_s = msys_home.display().to_string();
        let rec_s = claude_dir.display().to_string();

        // Shell `$HOME` points at the alias while the host passes `real_home`.
        let state = run_with("abc", Some(&rec_s), "", &real_s, &msys_s, None).unwrap();
        assert_eq!(dir_of(&state), rec_s);
        let state = run_with("abc", Some(&rec_s), "~/.claude", &real_s, &msys_s, None).unwrap();
        assert_eq!(dir_of(&state), rec_s);

        // Even when `recorded` and `target` are distinct paths to the same
        // directory (symlink / case-insensitive Windows alias), `-ef` spots
        // them and skips `copy`.
        let alias_dir = msys_home.join(".claude").display().to_string();
        let state = run_with("abc", Some(&rec_s), &alias_dir, &real_s, &msys_s, None).unwrap();
        assert_eq!(dir_of(&state), alias_dir);
        assert_eq!(read(&claude_dir.join("projects/-x/abc.jsonl")), "turn 1\n");
        assert_eq!(read(&claude_dir.join("file-history/abc/f@v1")), "v1");

        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Windows path normalization inside `SCRIPT`: MSYS2 `/c/…`, backslashes
    /// (`C:\…`), lowercase drive letters (`c:/…`) and `~/` all resolve to
    /// `C:/…` using the host's `home`, never MSYS2's `$HOME`.
    #[test]
    #[cfg(unix)]
    fn windows_paths_normalize_consistently_in_the_helper_script() {
        let home = "C:/Users/Ada";
        let msys_home = "/c/Users/Ada";

        // Target normalization (unrecorded session -> prints `missing` with
        // the normalized target folder).
        for (target, env_cfg, expected) in [
            ("", None, "C:/Users/Ada/.claude"),
            ("~/.claude", None, "C:/Users/Ada/.claude"),
            ("~/.claude-work/", None, "C:/Users/Ada/.claude-work"),
            (r"C:\Users\Ada\.claude-work\", None, "C:/Users/Ada/.claude-work"),
            ("/c/Users/Ada/.claude-work/", None, "C:/Users/Ada/.claude-work"),
            ("c:/Users/Ada/.claude-work", None, "C:/Users/Ada/.claude-work"),
            ("", Some("/c/Users/Ada/.claude-alt"), "C:/Users/Ada/.claude-alt"),
            ("", Some(r"C:\Users\Ada\.claude-alt\"), "C:/Users/Ada/.claude-alt"),
        ] {
            let state = run_with("nope", None, target, home, msys_home, env_cfg).unwrap();
            assert_eq!(dir_of(&state), expected, "target={target:?} env_cfg={env_cfg:?}");
        }

        // Recorded-folder normalization: every Windows/MSYS2 spelling of
        // `~/.claude` matches the default target and tidies to `~/.claude`.
        for recorded in [
            "C:/Users/Ada/.claude",
            r"C:\Users\Ada\.claude",
            "/c/Users/Ada/.claude",
            "/C/Users/Ada/.claude/",
            "c:/Users/Ada/.claude/",
            "~/.claude",
        ] {
            let err = run_with("nope", Some(recorded), "", home, msys_home, None).unwrap_err();
            assert_eq!(err, "its session is no longer in ~/.claude", "recorded={recorded:?}");
        }

        // Different target folder reports the recorded folder tidied to `~`.
        let err =
            run_with("nope", Some("/c/Users/Ada/.claude"), "~/.claude-work", home, msys_home, None)
                .unwrap_err();
        assert_eq!(err, "its session isn't in ~/.claude, the Claude config folder it last ran in");
    }
}
