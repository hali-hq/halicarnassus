//! Which Halicarnassus this is: version, build, where it runs from and where
//! its data lives. Threads get a short note about it in their system prompt
//! and the details as `HAL_*` environment variables; `hal whoami` prints it.
//!
//! Several copies often run on one machine (the everyday app, test instances
//! with their own `HAL_DATA_DIR`, an installed copy), and a thread that gets
//! this wrong may quit or rebuild the app it's running in.

use std::path::{Path, PathBuf};

use gpui::{AppContext as _, AsyncApp};

use crate::plugins::{cli, manager, skill};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const COMMIT: &str = env!("HAL_BUILD_COMMIT");
pub const BUILT: &str = env!("HAL_BUILD_TIME");

/// The `.app` bundle the binary is in, else the binary itself.
pub fn app_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .map(Path::to_path_buf)
        .unwrap_or(exe)
}

/// What goes into the app's binary and bundle, relative to the source tree: a
/// change to any of these needs a rebuild and a restart to take effect. The
/// built-in plugins aren't here: the app rebuilds and hot-swaps them itself.
const HOST_PATHS: &[&str] = &[
    "src",
    "build.rs",
    "Cargo.toml",
    "Cargo.lock",
    "assets",
    "plugins/sdk/wit",
    "scripts/bundle.sh",
];

/// The source tree this copy was built from and builds its plugins from, if any.
fn source_repo() -> Option<PathBuf> {
    manager::builtin_root()
        .filter(|_| manager::running_from_source())
        .and_then(|plugins| plugins.parent().map(Path::to_path_buf))
}

/// What kind of copy this is, in a few words. `scripts/install.sh` matches
/// "built from the source tree at <path>".
fn kind(app: &Path) -> String {
    let mut kind = match &source_repo() {
        Some(repo) => format!("built from the source tree at {}", repo.display()),
        None if app.starts_with("/Applications") => "installed".to_owned(),
        None => "a standalone copy".to_owned(),
    };
    if std::env::var_os("HAL_DATA_DIR").is_some() {
        kind.push_str("; a separate instance with its own data dir");
    }
    kind
}

fn build() -> String {
    format!("{COMMIT}, built {BUILT}")
}

/// For `hal whoami`. Asks git whether the host is behind its source tree,
/// on a background thread.
pub async fn describe(cx: &mut AsyncApp) -> String {
    let host = match source_repo() {
        Some(repo) => cx.background_spawn(async move { host_status(&repo) }).await,
        None => "not built from a source tree here (an app update replaces it)".to_owned(),
    };
    let app = app_path();
    let plugins =
        manager::builtin_root().map_or("(none found)".into(), |p| p.display().to_string());
    format!(
        "Halicarnassus {VERSION} ({})\n\
         app:       {}\n\
         kind:      {}\n\
         host:      {host}\n\
         data:      {}\n\
         built-ins: {plugins}\n\
         hal:       {}\n\
         socket:    {}\n\
         pid:       {}",
        build(),
        app.display(),
        kind(&app),
        crate::store::data_dir().display(),
        skill::cli_path().display(),
        cli::socket_path().display(),
        std::process::id(),
    )
}

/// Whether the running host is behind the source tree at `repo`: the host
/// files that changed between the commit it was built from and the working
/// tree (uncommitted changes count: a rebuild would pick them up). Runs git,
/// so keep it off the main thread.
fn host_status(repo: &Path) -> String {
    let (commit, dirty) = match COMMIT.strip_suffix("-dirty") {
        Some(commit) => (commit, true),
        None => (COMMIT, false),
    };
    if commit == "unknown" {
        return "can't tell: this build doesn't know its commit".to_owned();
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["diff", "--name-only", commit, "--"])
        .args(HOST_PATHS)
        .output();
    match out {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            host_summary(commit, dirty, &stdout.lines().collect::<Vec<_>>())
        }
        Ok(out) => format!("can't tell: git: {}", String::from_utf8_lossy(&out.stderr).trim()),
        Err(err) => format!("can't tell: couldn't run git: {err}"),
    }
}

/// The `host:` line of `hal whoami`, from the host files changed since `commit`.
/// `scripts/install.sh` stops when it starts with "up to date".
fn host_summary(commit: &str, dirty: bool, changed: &[&str]) -> String {
    const SHOWN: usize = 3;
    if changed.is_empty() {
        return "up to date with its source tree: no restart needed (`hal build <id>` publishes plugin changes)".to_owned();
    }
    let files = changed[..changed.len().min(SHOWN)].join(", ");
    let files = match changed.len().saturating_sub(SHOWN) {
        0 => files,
        more => format!("{files} and {more} more"),
    };
    let count = match changed.len() {
        1 => "1 host file".to_owned(),
        n => format!("{n} host files"),
    };
    let since = if dirty {
        format!("{commit} (it was built with uncommitted changes, some of these may be in it)")
    } else {
        commit.to_owned()
    };
    format!(
        "behind its source tree ({count} changed since {since}: {files}): rebuild and restart to apply"
    )
}

/// Appended to every thread's system prompt. Keep it short: every thread pays
/// for it, in every project.
pub fn prompt() -> String {
    let app = app_path();
    format!(
        "You are running inside Halicarnassus {VERSION} ({}), a desktop app for Claude Code: this \
         instance runs from {} ({}), with its data in {}. Run `hal` commands (`whoami` for \
         details) with the `hal` tool (`mcp__hal__hal` in Claude Code; load it with ToolSearch \
         first), not through a shell: the app shows its calls as tidy rows. The CLI `{}` is only \
         for scripts, background jobs and other instances (`HAL_DATA_DIR`). It's your tool, not \
         the user's: don't suggest `hal` commands or thread ids to them unless they ask about \
         it, point them to the app instead. Don't quit or \
         restart it, or rebuild or replace {}, unless the user asks: this conversation runs \
         inside it.",
        build(),
        app.display(),
        kind(&app),
        crate::store::data_dir().display(),
        skill::cli_path().display(),
        app.display(),
    )
}

/// Environment for each thread's Claude Code process (and so its tools).
pub fn env() -> Vec<(String, String)> {
    vec![
        ("HAL_SOCKET".into(), cli::socket_path().display().to_string()),
        ("HAL_APP".into(), app_path().display().to_string()),
        ("HAL_APP_DATA".into(), crate::store::data_dir().display().to_string()),
        ("HAL_CLI".into(), skill::cli_path().display().to_string()),
        ("HAL_VERSION".into(), VERSION.into()),
        ("HAL_BUILD".into(), COMMIT.into()),
    ]
}

#[cfg(test)]
mod tests {
    use super::host_summary;

    #[test]
    fn up_to_date_says_no_restart() {
        assert!(host_summary("abc", false, &[]).starts_with("up to date"));
    }

    #[test]
    fn behind_lists_a_few_files() {
        let s = host_summary("abc", false, &["src/a.rs", "src/b.rs", "Cargo.lock", "build.rs"]);
        assert!(s.starts_with("behind its source tree"), "{s}");
        assert!(
            s.contains("4 host files changed since abc: src/a.rs, src/b.rs, Cargo.lock and 1 more"),
            "{s}"
        );
    }

    #[test]
    fn dirty_build_is_hedged() {
        let s = host_summary("abc", true, &["src/a.rs"]);
        assert!(
            s.contains("1 host file changed since abc (it was built with uncommitted changes"),
            "{s}"
        );
    }
}
