//! Which Claude Code config folder (`CLAUDE_CONFIG_DIR`) sessions run against,
//! and carrying a thread's session over when that changes.
//!
//! The provider saves its choice in its plugin storage. With nothing chosen, the CLI
//! inherits the app's environment: `$CLAUDE_CONFIG_DIR` if it was set when the
//! app started, else `~/.claude`.
//!
//! Claude Code keeps a session's transcript inside its config folder
//! (`projects/<encoded cwd>/<session id>.jsonl`), so `--resume` only works in
//! the folder the session was written to. Each thread records that folder;
//! when it resumes under a different one, [`prepare_resume`] copies the session
//! across first. The old folder keeps its copy.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use gpui::{App, Global};

use crate::plugins::{interests, runtime::wit::hal::plugin::host::Topic};

pub const ENV: &str = "CLAUDE_CONFIG_DIR";

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// `~/.claude`: what the CLI uses when `CLAUDE_CONFIG_DIR` isn't set.
pub fn cli_default() -> PathBuf {
    home().join(".claude")
}

/// The folder used when none is chosen: the app's own `$CLAUDE_CONFIG_DIR`,
/// else `~/.claude`.
pub fn default_dir() -> PathBuf {
    std::env::var_os(ENV).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(cli_default)
}

/// Read the provider's persisted folder for transcript lookup, including when
/// the plugin is unloaded. Transitional installs still have it in settings.
fn active_dir() -> &'static std::sync::Mutex<Option<PathBuf>> {
    static DIR: std::sync::OnceLock<std::sync::Mutex<Option<PathBuf>>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let kv = crate::plugins::config::load_kv(crate::agent::CLAUDE);
        let dir = match kv.get("config-dir") {
            Some(s) => (!s.is_empty()).then(|| PathBuf::from(s)),
            None => crate::settings::get(|s| s.claude_config_dir.clone()),
        };
        std::sync::Mutex::new(dir)
    })
}

pub fn chosen() -> Option<PathBuf> {
    active_dir().lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

pub fn set_active(dir: Option<PathBuf>) {
    *active_dir().lock().unwrap_or_else(std::sync::PoisonError::into_inner) = dir;
}

/// The folder new and resumed sessions use.
pub fn current() -> PathBuf {
    chosen().unwrap_or_else(default_dir)
}

/// Choose a folder (`None` or an empty string: the default). `~` is expanded.
/// The folder must exist: a new one has no login, and sessions can't log in.
pub fn validate(dir: Option<&str>) -> Result<Option<PathBuf>, String> {
    let dir = match dir.map(str::trim).filter(|d| !d.is_empty()) {
        None => None,
        Some(raw) => {
            let path = expand(raw);
            if !path.is_absolute() {
                return Err(format!("Use a full path, such as ~/.claude ({raw} isn't one)."));
            }
            if !path.is_dir() {
                return Err(format!(
                    "{} doesn't exist. Set it up first by running \
                     `CLAUDE_CONFIG_DIR={} claude` in a terminal and logging in.",
                    tidy(&path),
                    tidy(&path),
                ));
            }
            // The default is stored as "nothing chosen" so it keeps following
            // the environment.
            (path != default_dir()).then_some(path)
        }
    };
    Ok(dir)
}

fn expand(raw: &str) -> PathBuf {
    let path = match raw.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            home().join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(raw),
    };
    // Drop trailing slashes and `.` parts so equal folders compare equal.
    path.components().collect()
}

/// A path for display, with the home folder as `~`.
pub fn tidy(path: &Path) -> String {
    match path.strip_prefix(home()) {
        Ok(rest) if !home().as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

#[derive(Default)]
struct FolderChoices {
    found: Vec<String>,
    scanning: bool,
}

impl Global for FolderChoices {}

/// The last folder scan, available to Settings without touching the filesystem.
pub fn cached_found(cx: &App) -> &[String] {
    cx.try_global::<FolderChoices>().map_or(&[], |choices| choices.found.as_slice())
}

/// The inline picker opened in Claude Settings. Coalesce opens during a scan.
pub fn refresh_found(cx: &mut App) {
    refresh_found_in(home(), cx);
}

fn refresh_found_in(home: PathBuf, cx: &mut App) {
    let choices = cx.default_global::<FolderChoices>();
    if choices.scanning {
        return;
    }
    choices.scanning = true;
    let scan = cx.background_executor().spawn(async move {
        let mut dirs: Vec<_> = scan_home(&home).iter().map(|dir| tidy(dir)).collect();
        dirs.sort();
        dirs
    });
    cx.spawn(async move |cx| {
        let found = scan.await;
        cx.update(|cx| {
            let choices = cx.global_mut::<FolderChoices>();
            choices.scanning = false;
            if choices.found != found {
                choices.found = found;
                interests::bump(interests::Change::topic(Topic::Settings), cx);
            }
        });
    })
    .detach();
}

/// Candidate roots for finding a transcript when resuming a thread.
fn found() -> Vec<PathBuf> {
    let mut dirs = scan_home(&home());
    for extra in [default_dir(), current()] {
        if !dirs.contains(&extra) && extra.is_dir() {
            dirs.push(extra);
        }
    }
    dirs.sort();
    dirs
}

/// A home folder counts as a quick pick if Claude Code has used it.
fn scan_home(home: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".claude"))
        .map(|e| e.path())
        .filter(|p| looks_like_config(p))
        .collect()
}

fn looks_like_config(dir: &Path) -> bool {
    dir.is_dir()
        && ["projects", "settings.json", ".claude.json", "history.jsonl"]
            .iter()
            .any(|name| dir.join(name).exists())
}

/// Where a session's transcript is in a config folder, if it's there.
/// The transcript of `session_id` in the config folder `config`, if it's there.
pub fn find_session(config: &Path, session_id: &str) -> Option<PathBuf> {
    let file = format!("{session_id}.jsonl");
    std::fs::read_dir(config.join("projects"))
        .ok()?
        .flatten()
        .map(|project| project.path().join(&file))
        .find(|path| path.is_file())
}

/// The folder the session was last working in, from the end of its
/// transcript: every entry records the session's `cwd`, which follows a `cd`
/// or a move into a worktree. Reads only the last 128 KB; `None` if no whole
/// entry fits in that (or the file can't be read).
pub fn transcript_cwd(transcript: &Path) -> Option<PathBuf> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    const TAIL: u64 = 128 * 1024;
    let mut file = std::fs::File::open(transcript).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut tail = Vec::new();
    #[expect(clippy::verbose_file_reads, reason = "reads from the seek on, not the whole file")]
    file.read_to_end(&mut tail).ok()?;
    // The first line may be cut off; it just won't parse.
    tail.split(|b| *b == b'\n').rev().find_map(|line| {
        let entry: serde_json::Value = serde_json::from_slice(line).ok()?;
        entry.get("cwd")?.as_str().map(PathBuf::from)
    })
}

/// What [`prepare_resume`] found.
#[derive(Debug, PartialEq)]
pub enum Resume {
    /// The session is in the target folder already.
    Ready,
    /// The session was copied from this folder.
    CopiedFrom(PathBuf),
    /// The folder the session was recorded in doesn't have it. Nothing was
    /// copied, and no other folder was used instead: a copy anywhere else may
    /// be older than the session's last run.
    SourceMissing(PathBuf),
    /// No folder has it (a thread saved before folders were recorded).
    Missing,
    /// The folder the session was recorded in is another account's: it's
    /// never read or copied from (it belongs to another login).
    OtherAccount(PathBuf),
    /// The folder the session was recorded in is no account's, and
    /// accounts were used ([`Sources::strict`]): nothing was read or copied.
    NoAccount(PathBuf),
}

/// Where a session may come from ([`prepare_resume`]).
#[derive(Debug, Default)]
pub struct Sources<'a> {
    /// The folders of accounts other than the thread's: never a source.
    pub others: &'a [PathBuf],
    /// Accounts were used: a recorded folder must be the thread's
    /// account's own (`target`), links resolved.
    pub strict: bool,
}

/// Make `session_id` resumable from `target`. `recorded` is the folder the
/// thread last ran in (`None` for threads saved before folders were tracked).
///
/// With a recorded folder, only that folder is a source: it has the newest
/// transcript, so it wins over a copy already in `target` (left there by an
/// earlier switch), and a missing session there is [`Resume::SourceMissing`]
/// rather than a stale copy from `target` or another folder. Only threads
/// with no recorded folder look in `target` and then the other known folders.
/// Neither ever reads `sources.others` (the folders of accounts other than the
/// thread's: a session there belongs to another login), links resolved; with
/// [`Sources::strict`], a recorded folder that isn't `target` isn't read
/// either. Reads the filesystem: never on the main thread.
pub fn prepare_resume(
    session_id: &str,
    recorded: Option<&Path>,
    target: &Path,
    sources: &Sources<'_>,
) -> Result<Resume> {
    let others = sources.others;
    if let Some(recorded) = recorded {
        let real = real(recorded);
        if others.iter().any(|o| self::real(o) == real) {
            return Ok(Resume::OtherAccount(recorded.to_owned()));
        }
        let in_target = real == self::real(target);
        if sources.strict && !in_target {
            return Ok(Resume::NoAccount(recorded.to_owned()));
        }
        let Some(transcript) = find_session(recorded, session_id) else {
            return Ok(Resume::SourceMissing(recorded.to_owned()));
        };
        if in_target {
            return Ok(Resume::Ready);
        }
        copy_session(recorded, &transcript, session_id, target)?;
        return Ok(Resume::CopiedFrom(recorded.to_owned()));
    }
    if find_session(target, session_id).is_some() {
        return Ok(Resume::Ready);
    }
    let mut candidates = vec![default_dir(), cli_default()];
    candidates.extend(found());
    candidates.dedup();
    resume_from(session_id, target, &candidates, others)
}

/// [`prepare_resume`] for a thread with no recorded folder, its session not
/// in `target`: copy it from the first of `candidates` that has it, never
/// from `target` itself or one of `others` (symlinks resolved).
fn resume_from(
    session_id: &str,
    target: &Path,
    candidates: &[PathBuf],
    others: &[PathBuf],
) -> Result<Resume> {
    let others: Vec<PathBuf> = others.iter().map(|p| real(p)).collect();
    let target_real = real(target);
    for source in candidates.iter().filter(|c| {
        let c = real(c);
        c != target_real && !others.contains(&c)
    }) {
        if let Some(transcript) = find_session(source, session_id) {
            copy_session(source, &transcript, session_id, target)?;
            return Ok(Resume::CopiedFrom(source.clone()));
        }
    }
    Ok(Resume::Missing)
}

/// `path` with links resolved, or as it is when it can't be.
fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// Copy the transcript, its sibling folder (subagent transcripts, large tool
/// results) and its file history (for rewinding) from `source` to `target`,
/// replacing what's there.
fn copy_session(source: &Path, transcript: &Path, session_id: &str, target: &Path) -> Result<()> {
    let project = transcript
        .parent()
        .and_then(Path::file_name)
        .context("transcript has no project folder")?;
    let target_project = target.join("projects").join(project);
    std::fs::create_dir_all(&target_project)
        .with_context(|| format!("creating {}", target_project.display()))?;

    // Write the transcript last and atomically: it's what marks the session
    // as present, so a half-finished copy is retried next time.
    let extras = [
        (transcript.with_file_name(session_id), target_project.join(session_id)),
        (
            source.join("file-history").join(session_id),
            target.join("file-history").join(session_id),
        ),
    ];
    for (from, to) in extras {
        if from.is_dir() {
            copy_dir(&from, &to).with_context(|| format!("copying {}", from.display()))?;
        }
    }
    let to = target_project.join(format!("{session_id}.jsonl"));
    let tmp = to.with_extension("jsonl.hal-tmp");
    std::fs::copy(transcript, &tmp).with_context(|| format!("copying {}", transcript.display()))?;
    std::fs::rename(&tmp, &to).with_context(|| format!("moving {} into place", to.display()))?;
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn folder_choices_read_the_cache_and_refresh_only_when_changed(cx: &mut gpui::TestAppContext) {
        use crate::plugins::registry::RenderEpoch;

        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let dir = home.join(".claude-work");
        write(&dir.join("settings.json"), "{}");
        cx.update(|cx| {
            assert!(cached_found(cx).is_empty(), "reading the choices does not scan");
            refresh_found_in(home.clone(), cx);
            assert!(cached_found(cx).is_empty(), "the scan is asynchronous");
        });
        cx.run_until_parked();
        let before = cx.update(|cx| {
            assert_eq!(cached_found(cx), &[tidy(&dir)]);
            let epoch = cx.global::<RenderEpoch>().0;
            assert!(epoch > 0);
            refresh_found_in(home.clone(), cx);
            epoch
        });
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(cx.global::<RenderEpoch>().0, before));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn transcript_cwd_is_the_last_entrys() {
        let dir = std::env::temp_dir().join(format!("hal-cwd-{}", uuid::Uuid::new_v4()));
        let file = dir.join("s.jsonl");
        let big = "x".repeat(200 * 1024);
        write(
            &file,
            &format!(
                "{{\"cwd\":\"/a\"}}\n{{\"type\":\"user\",\"cwd\":\"/b\",\"text\":\"{big}\"}}\n\
                 {{\"type\":\"last-prompt\"}}\n{{\"cwd\":\"/c\",\"message\":{{\"cwd\":\"/nested\"}}}}\n"
            ),
        );
        assert_eq!(transcript_cwd(&file), Some(PathBuf::from("/c")));
        // The last entry with a cwd is past the end of the tail: none found.
        write(&file, &format!("{{\"cwd\":\"/a\",\"text\":\"{big}\"}}\n"));
        assert_eq!(transcript_cwd(&file), None);
        assert_eq!(transcript_cwd(&dir.join("missing.jsonl")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn copies_from_the_recorded_folder_over_a_stale_copy() {
        let root = std::env::temp_dir().join(format!("hal-config-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (old, new) = (root.join("old"), root.join("new"));
        let sid = "abc";
        write(&old.join("projects/-x/abc.jsonl"), "newest");
        write(&old.join("projects/-x/abc/subagents/a.jsonl"), "sub");
        write(&old.join("file-history/abc/f@v1"), "v1");
        write(&new.join("projects/-x/abc.jsonl"), "stale");

        let result = prepare_resume(sid, Some(&old), &new, &Sources::default()).unwrap();
        assert_eq!(result, Resume::CopiedFrom(old.clone()));
        let read = |p: &str| std::fs::read_to_string(new.join(p)).unwrap();
        assert_eq!(read("projects/-x/abc.jsonl"), "newest");
        assert_eq!(read("projects/-x/abc/subagents/a.jsonl"), "sub");
        assert_eq!(read("file-history/abc/f@v1"), "v1");
        // The source is left alone.
        assert!(old.join("projects/-x/abc.jsonl").is_file());

        // Already there and recorded there: nothing to do.
        assert_eq!(
            prepare_resume(sid, Some(&new), &new, &Sources::default()).unwrap(),
            Resume::Ready
        );
        assert_eq!(
            prepare_resume("nope", Some(&old), &new, &Sources::default()).unwrap(),
            Resume::SourceMissing(old.clone())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A unique scratch folder under the temp dir.
    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("hal-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn a_stale_target_copy_isnt_used_when_the_recorded_folder_lacks_the_session() {
        let root = scratch("config-stale");
        let (recorded, target) = (root.join("recorded"), root.join("target"));
        std::fs::create_dir_all(&recorded).unwrap();
        write(&target.join("projects/-x/abc.jsonl"), "stale");
        assert_eq!(
            prepare_resume("abc", Some(&recorded), &target, &Sources::default()).unwrap(),
            Resume::SourceMissing(recorded.clone())
        );
        // Recorded in the target itself, and gone from it: missing too.
        assert_eq!(
            prepare_resume("abc", Some(&recorded), &recorded, &Sources::default()).unwrap(),
            Resume::SourceMissing(recorded.clone())
        );
        // Untouched.
        assert_eq!(std::fs::read_to_string(target.join("projects/-x/abc.jsonl")).unwrap(), "stale");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_copy_error_is_an_error() {
        let root = scratch("config-error");
        let (recorded, target) = (root.join("recorded"), root.join("target"));
        write(&recorded.join("projects/-x/abc.jsonl"), "newest");
        // `projects` can't be made in the target: a file is in its place.
        write(&target.join("projects"), "not a folder");
        assert!(prepare_resume("abc", Some(&recorded), &target, &Sources::default()).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A recorded folder that's another account's (links resolved) is
    /// never read; once accounts were used, nor is one that isn't the
    /// thread's account's own.
    #[cfg(unix)]
    #[test]
    fn a_recorded_session_never_comes_from_another_accounts_folder() {
        let root = scratch("config-recorded");
        let (main, work, alias) = (root.join("main"), root.join("work"), root.join("alias"));
        write(&work.join("projects/-x/abc.jsonl"), "work's");
        std::fs::create_dir_all(&main).unwrap();
        std::os::unix::fs::symlink(&work, &alias).unwrap();
        let others = [work.clone()];
        let sources = Sources { others: &others, strict: false };
        for recorded in [&work, &alias] {
            assert_eq!(
                prepare_resume("abc", Some(recorded), &main, &sources).unwrap(),
                Resume::OtherAccount(recorded.clone())
            );
        }
        let strict = Sources { others: &[], strict: true };
        assert_eq!(
            prepare_resume("abc", Some(&work), &main, &strict).unwrap(),
            Resume::NoAccount(work.clone())
        );
        assert!(!main.join("projects").exists(), "nothing read or copied");
        // Its own folder, through a link: as before.
        assert_eq!(prepare_resume("abc", Some(&alias), &work, &strict).unwrap(), Resume::Ready);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A thread with no recorded folder is looked for in the known folders,
    /// never in another account's: its session there belongs to another
    /// login, and copying it in would move it without the user.
    #[test]
    fn an_unrecorded_session_never_comes_from_another_accounts_folder() {
        let root = scratch("config-accounts");
        let (main, work, other) = (root.join("main"), root.join("work"), root.join("other"));
        write(&work.join("projects/-x/abc.jsonl"), "work's");
        std::fs::create_dir_all(&main).unwrap();
        let candidates = [work.clone(), other];
        assert_eq!(
            resume_from("abc", &main, &candidates, std::slice::from_ref(&work)).unwrap(),
            Resume::Missing
        );
        assert!(!main.join("projects/-x/abc.jsonl").exists());
        // Not another account's: found and copied, as before accounts.
        assert_eq!(resume_from("abc", &main, &candidates, &[]).unwrap(), Resume::CopiedFrom(work));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A → B → A: the session ran in A, then in B; back in A it continues
    /// B's transcript, not the older copy A still has.
    #[test]
    fn a_to_b_to_a_continues_the_newest_transcript() {
        let root = scratch("config-aba");
        let (a, b) = (root.join("a"), root.join("b"));
        let transcript = "projects/-x/abc.jsonl";
        write(&a.join(transcript), "turn 1\n");
        std::fs::create_dir_all(&b).unwrap();

        assert_eq!(
            prepare_resume("abc", Some(&a), &b, &Sources::default()).unwrap(),
            Resume::CopiedFrom(a.clone())
        );
        // The session runs in B and grows there.
        write(&b.join(transcript), "turn 1\nturn 2 in b\n");

        assert_eq!(
            prepare_resume("abc", Some(&b), &a, &Sources::default()).unwrap(),
            Resume::CopiedFrom(b.clone())
        );
        assert_eq!(std::fs::read_to_string(a.join(transcript)).unwrap(), "turn 1\nturn 2 in b\n");

        // B lost it: A's older copy isn't resumed in its place.
        std::fs::remove_file(b.join(transcript)).unwrap();
        assert_eq!(
            prepare_resume("abc", Some(&b), &a, &Sources::default()).unwrap(),
            Resume::SourceMissing(b.clone())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn expands_home() {
        assert_eq!(expand("~/.claude-hub/"), home().join(".claude-hub"));
        assert_eq!(expand("/tmp/./x/"), PathBuf::from("/tmp/x"));
        assert_eq!(expand("~other"), PathBuf::from("~other"));
    }
}
