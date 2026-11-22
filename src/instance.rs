//! Which Halicarnassus this is: version, build, where it runs from and where
//! its data lives. Threads get a short note about it in their system prompt
//! and the details as `HAL_*` environment variables; `hal whoami` prints it.
//!
//! Several copies often run on one machine (the everyday app, test instances
//! with their own `HAL_DATA_DIR`, an installed copy), and a thread that gets
//! this wrong may quit or rebuild the app it's running in.

use std::path::{Path, PathBuf};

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

/// What kind of copy this is, in a few words.
fn kind(app: &Path) -> String {
    let source = manager::builtin_root()
        .filter(|_| manager::running_from_source())
        .and_then(|plugins| plugins.parent().map(Path::to_path_buf));
    let mut kind = match &source {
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

/// For `hal whoami`.
pub fn describe() -> String {
    let app = app_path();
    let plugins = manager::builtin_root().map_or("(none found)".into(), |p| p.display().to_string());
    format!(
        "Halicarnassus {VERSION} ({})\n\
         app:       {}\n\
         kind:      {}\n\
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

/// Appended to every thread's system prompt. Keep it short: every thread pays
/// for it, in every project.
pub fn prompt() -> String {
    let app = app_path();
    format!(
        "You are running inside Halicarnassus {VERSION} ({}), a desktop app for Claude Code: this \
         instance runs from {} ({}), with its data in {}. The `hal` tool (or the CLI `{}`) talks to \
         this instance (`whoami` for details); it's your tool, not the user's: don't suggest `hal` commands or thread \
         ids to them unless they ask about it, point them to the app instead. Don't quit or \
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
