//! Which Halicarnassus this is: version, build, where it runs from and where
//! its data lives. Threads get a short note about it in their system prompt
//! and the details as `HAL_*` environment variables; `hal whoami` prints it.
//!
//! Several copies often run on one machine (the everyday app, test instances
//! with their own `HAL_DATA_DIR`, an installed copy), and a thread that gets
//! this wrong may quit or rebuild the app it's running in.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use gix::bstr::{BStr, BString, ByteSlice as _};
use gpui::{App, AppContext as _, AsyncApp};

use crate::plugins::{cli, manager, runtime::wit::hal::plugin::host as h, skill};

/// Cargo.toml's version, or a release build's tag (see `build.rs`).
pub const VERSION: &str = env!("HAL_VERSION");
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
        None if cfg!(target_os = "macos") => {
            "not built from a source tree here (an app update replaces it)".to_owned()
        }
        None => "not built from a source tree here (a newer release replaces it)".to_owned(),
    };
    let app = app_path();
    let plugins =
        manager::builtin_root().map_or_else(|| "(none found)".into(), |p| p.display().to_string());
    format!(
        "{name} {VERSION} ({})\n\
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
        name = crate::locations::APP_NAME,
    )
}

/// Whether the running host is behind the source tree at `repo`: the host
/// files that changed between the commit it was built from and the working
/// tree (uncommitted changes count: a rebuild would pick them up). Walks the
/// tree with `gix`, so keep it off the main thread.
fn host_status(repo: &Path) -> String {
    let dirty = COMMIT.ends_with("-dirty");
    match changed_host_files(repo) {
        Ok(changed) => host_summary(
            COMMIT.trim_end_matches("-dirty"),
            dirty,
            &changed.iter().map(String::as_str).collect::<Vec<_>>(),
        ),
        Err(err) => format!("can't tell: {err}"),
    }
}

/// The host files changed in `repo` since the commit this build came from.
/// Runs `gix` in-process (read-only, no `git` subprocess).
fn changed_host_files(repo: &Path) -> Result<Vec<String>, String> {
    changed_host_files_since(repo, COMMIT.trim_end_matches("-dirty"))
}

/// The host files in `repo_path` whose tracked working-tree state differs from
/// `commit` (equivalent to `git diff --name-only <commit> -- <HOST_PATHS>`), less
/// WIT files whose changes are all in comments and blank lines.
fn changed_host_files_since(repo_path: &Path, commit: &str) -> Result<Vec<String>, String> {
    if commit == "unknown" {
        return Err("this build doesn't know its commit".to_owned());
    }
    let fmt_err = |ctx: &str, err: anyhow::Error| format!("{ctx}: {err:#}");
    let repo = crate::git::open_repo_result(repo_path)
        .map_err(|err| fmt_err(&format!("couldn't open {}", repo_path.display()), err))?;
    let commit_obj = repo
        .rev_parse_single(commit)
        .map_err(|err| fmt_err(&format!("unknown commit {commit}"), err.into()))?
        .object()
        .map_err(|err| fmt_err(&format!("couldn't read commit {commit}"), err.into()))?
        .peel_to_commit()
        .map_err(|err| fmt_err(&format!("{commit} is not a commit"), err.into()))?;
    let commit_tree_id = commit_obj
        .tree_id()
        .map_err(|err| fmt_err(&format!("couldn't read tree for {commit}"), err.into()))?
        .detach();
    // `gix` captures the process's cwd and prepends `repo.prefix()` to
    // relative pathspecs; `:(top,literal)` anchors `HOST_PATHS` to the
    // repository root regardless of where the app was launched from.
    let patterns: Vec<BString> =
        HOST_PATHS.iter().map(|p| BString::from(format!(":(top,literal){p}"))).collect();
    let iter = repo
        .status(gix::progress::Discard)
        .map_err(|err| fmt_err("couldn't inspect git status", err.into()))?
        .head_tree(commit_tree_id)
        .untracked_files(gix::status::UntrackedFiles::None)
        .tree_index_track_renames(gix::status::tree_index::TrackRenames::Disabled)
        .index_worktree_rewrites(None)
        .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
        .into_iter(patterns)
        .map_err(|err| fmt_err("couldn't walk git status", err.into()))?;

    let mut tree_index: BTreeSet<BString> = BTreeSet::new();
    let mut index_worktree: BTreeSet<BString> = BTreeSet::new();
    for item in iter {
        let item = item.map_err(|err| fmt_err("git status failed", err.into()))?;
        match item {
            gix::status::Item::TreeIndex(change) => {
                tree_index.insert(change.location().to_owned());
            }
            gix::status::Item::IndexWorktree(change) => {
                index_worktree.insert(change.rela_path().to_owned());
            }
        }
    }

    let mut changed: BTreeSet<BString> = BTreeSet::new();
    let mut overlap: Vec<BString> = Vec::new();
    for path in &tree_index {
        if index_worktree.contains(path) {
            overlap.push(path.clone());
        } else {
            changed.insert(path.clone());
        }
    }
    for path in index_worktree {
        if !tree_index.contains(&path) {
            changed.insert(path);
        }
    }

    if !overlap.is_empty() || changed.iter().any(|path| is_wit(path.as_bstr())) {
        let commit_tree = repo
            .find_tree(commit_tree_id)
            .map_err(|err| fmt_err(&format!("couldn't open tree for {commit}"), err.into()))?;
        let workdir = repo.workdir().unwrap_or(repo_path);
        let check_filemode = repo.config_snapshot().boolean("core.fileMode").unwrap_or(cfg!(unix));
        for path in overlap {
            if !worktree_matches_tree(&commit_tree, workdir, path.as_bstr(), check_filemode) {
                changed.insert(path);
            }
        }
        // The host's bindings are generated from the WIT's code, not its
        // comments: an edit to comments alone needs no rebuild or restart.
        changed.retain(|path| {
            !(is_wit(path.as_bstr()) && wit_comments_only(&commit_tree, workdir, path.as_bstr()))
        });
    }

    Ok(changed.into_iter().map(|p| p.to_str_lossy().into_owned()).collect())
}

/// Whether `rel_path` in `workdir` has the exact same raw bytes and mode as in
/// `commit_tree` (used only for the rare path changed in both `commit → index`
/// and `index → worktree`). Compares raw bytes without applying clean filters
/// (e.g. `eol`/`text` attributes or LFS), so a filtered file in the overlap
/// set conservatively reports as changed.
fn worktree_matches_tree(
    commit_tree: &gix::Tree<'_>,
    workdir: &Path,
    rel_path: &BStr,
    check_filemode: bool,
) -> bool {
    let Ok(rel) = gix::path::from_bstr(rel_path) else {
        return false;
    };
    let abs = workdir.join(rel.as_ref());
    let Ok(entry) = commit_tree.lookup_entry_by_path(rel.as_ref()) else {
        return false;
    };
    let meta = match std::fs::symlink_metadata(&abs) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return entry.is_none(),
        Err(_) => return false,
    };
    let Some(entry) = entry else {
        return false;
    };
    let mode = entry.mode();
    #[cfg(not(unix))]
    let _ = check_filemode;
    if mode.is_blob() {
        if !meta.file_type().is_file() {
            return false;
        }
        #[cfg(unix)]
        if check_filemode {
            use std::os::unix::fs::PermissionsExt as _;
            let is_exec = meta.permissions().mode() & 0o111 != 0;
            if is_exec != mode.is_executable() {
                return false;
            }
        }
        let Ok(obj) = entry.object() else {
            return false;
        };
        if meta.len() != obj.data.len() as u64 {
            return false;
        }
        std::fs::read(&abs).is_ok_and(|bytes| bytes == obj.data)
    } else if mode.is_link() {
        if !meta.file_type().is_symlink() {
            return false;
        }
        let Ok(obj) = entry.object() else {
            return false;
        };
        let Ok(target) = std::fs::read_link(&abs) else {
            return false;
        };
        gix::path::into_bstr(target).is_ok_and(|b| b.as_ref() == obj.data.as_bstr())
    } else {
        false
    }
}

fn is_wit(path: &BStr) -> bool {
    path.ends_with(b".wit")
}

/// Whether the WIT file `rel_path` in `workdir` has the same code as in
/// `commit_tree`, its comments and blank lines aside. False when either side
/// can't be read, so it counts as changed.
fn wit_comments_only(commit_tree: &gix::Tree<'_>, workdir: &Path, rel_path: &BStr) -> bool {
    let Ok(rel) = gix::path::from_bstr(rel_path) else {
        return false;
    };
    let Ok(Some(entry)) = commit_tree.lookup_entry_by_path(rel.as_ref()) else {
        return false;
    };
    let Ok(before) = entry.object() else {
        return false;
    };
    let Ok(now) = std::fs::read(workdir.join(rel.as_ref())) else {
        return false;
    };
    wit_code(&before.data).eq(wit_code(&now))
}

/// A WIT file's lines without their `//` comments (`///` docs included),
/// indentation or blank lines. WIT has no string literals for a `//` to hide
/// in. `/* */` comments are kept as code, so an edit inside one counts as a
/// change.
fn wit_code(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.lines()
        .map(|line| line.find("//").map_or(line, |at| &line[..at]).trim())
        .filter(|line| !line.is_empty())
}

/// How many host files changed since this build, as last asked
/// (`app-info`'s `host-changes`), and when.
#[derive(Default)]
struct HostChanges {
    count: Option<u32>,
    asked: Option<std::time::Instant>,
    asking: bool,
}

impl gpui::Global for HostChanges {}

/// Ask git again at most this often while something reads `host-changes`.
const HOST_CHANGES_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// The app's icon file. Looked for once: `app-info` asks on every call, on the
/// main thread, and neither the bundle nor the tree it came from moves.
fn app_icon() -> &'static Option<PathBuf> {
    static ICON: OnceLock<Option<PathBuf>> = OnceLock::new();
    ICON.get_or_init(|| {
        let icon = app_path().join("Contents/Resources/icon.png");
        match (icon.is_file(), source_repo()) {
            (true, _) => Some(icon),
            // This copy's own icon, in the tree it was built from.
            (false, Some(repo)) => {
                Some(repo.join("assets").join(match crate::settings::AppIcon::for_this_build() {
                    crate::settings::AppIcon::PaleBlue => "icon-pale-blue.png",
                    _ => "icon.png",
                }))
                .filter(|p| p.is_file())
            }
            (false, None) => None,
        }
    })
}

/// `app-info` for plugins. `host-changes` is what git said last; whether
/// it's time to ask again is `host_changes_stale`.
pub fn details(cx: &App) -> h::AppDetails {
    let icon = app_icon().clone();
    h::AppDetails {
        version: VERSION.to_owned(),
        commit: COMMIT.to_owned(),
        built: BUILT.to_owned(),
        app_path: app_path().display().to_string(),
        data_dir: crate::store::data_dir().display().to_string(),
        icon: icon.map(|p| p.display().to_string()),
        source_tree: source_repo().map(|p| p.display().to_string()),
        host_changes: cx.try_global::<HostChanges>().and_then(|c| c.count),
    }
}

/// Whether `host-changes` is due to be asked again (see `refresh_host_changes`).
pub fn host_changes_stale(cx: &App) -> bool {
    let Some(changes) = cx.try_global::<HostChanges>() else { return source_repo().is_some() };
    source_repo().is_some()
        && !changes.asking
        && changes.asked.is_none_or(|at| at.elapsed() >= HOST_CHANGES_TTL)
}

/// Ask git how many host files changed since this build, in the background,
/// and draw plugins' views again if the answer is new.
pub fn refresh_host_changes(cx: &mut App) {
    let Some(repo) = source_repo() else { return };
    if !host_changes_stale(cx) {
        return;
    }
    let changes = cx.default_global::<HostChanges>();
    changes.asking = true;
    changes.asked = Some(std::time::Instant::now());
    cx.spawn(async move |cx| {
        let changed = cx.background_spawn(async move { changed_host_files(&repo) }).await;
        cx.update(|cx| {
            let count = match changed {
                Ok(files) => Some(u32::try_from(files.len()).unwrap_or(u32::MAX)),
                Err(err) => {
                    log!("[instance] can't tell whether the host is behind its source: {err}");
                    None
                }
            };
            let changes = cx.default_global::<HostChanges>();
            changes.asking = false;
            if changes.count != count {
                changes.count = count;
                crate::plugins::registry::bump_epoch(cx);
                cx.refresh_windows();
            }
        })
    })
    .detach();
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

/// Tells every agent that the conversation can fold its short updates in with
/// its tool calls (the conversation plugin's quiet mode, `quiet::fold_updates`
/// there): what the user must know mustn't be only in one.
const FOLDED_UPDATES_NOTE: &str = "The conversation can fold a short update that you write \
    between tool calls in with those calls, so the user may not read it. What they must know (a \
    finding, a risk, a change they didn't ask for) goes in your final reply, or in a message \
    that ends on your question when you need their answer.";

/// Appended to every thread's system prompt. Keep it short: every thread pays
/// for it, in every project.
pub fn prompt() -> String {
    let app = app_path();
    format!(
        "You are running inside Halicarnassus {VERSION} ({}), a desktop app for coding agents: this \
         instance runs from {} ({}), with its data in {}. Run `hal` commands (`whoami` for \
         details) with the `hal` tool (`mcp__hal__hal` in Claude Code; load it with ToolSearch \
         first), not through a shell: the app shows its calls as tidy rows. The CLI `{}` is only \
         for the shell, where the tool can't reach: scripts, background commands and secrets \
         (below). It's your \
         tool, not the user's: don't suggest `hal` commands or thread ids to them unless they \
         ask about it, point them to the app instead. Don't quit or \
         restart it, or rebuild or replace {}, unless the user asks: this conversation runs \
         inside it. When you need a secret the user hasn't given you (a token, a password), \
         run `hal secret ask NAME --why <reason>` and end your turn: a message tells you once \
         it's provided. Then read it in a shell (the tool refuses), only inside `$(hal secret \
         get NAME)` or with a redirect (`hal secret get NAME > file`), never bare: what a \
         command prints goes into the conversation. {FOLDED_UPDATES_NOTE}",
        build(),
        app.display(),
        kind(&app),
        crate::store::data_dir().display(),
        skill::cli_path().display(),
        app.display(),
    )
}

/// One line telling every provider what the conversation view draws, so a
/// model draws a diagram instead of ASCII art (Claude Code assumes a
/// terminal). None when no plugin draws ```` ```mermaid ```` blocks.
pub fn drawing_note(provider: &str, cx: &gpui::App) -> Option<String> {
    let registry = cx.try_global::<crate::plugins::registry::PluginRegistry>()?;
    let config = cx.global::<crate::plugins::config::UiConfig>();
    let mermaid = registry.fence_for("mermaid", config)?;
    // The built-in's kinds and skill; a plugin of the user's may draw others.
    let ours = mermaid.starts_with("hal.diagrams/");
    let charts = registry.fence_for("vega-lite", config).is_some();
    let skill = crate::agent::plugins::announced(provider).and_then(|p| p.diagrams_skill);
    Some(format_drawing_note(ours, charts, skill.as_deref()))
}

fn format_drawing_note(ours: bool, charts: bool, skill: Option<&str>) -> String {
    let hint = match (ours, skill) {
        (true, Some(name)) => {
            format!(" (load the `{name}` skill first: it lists what's drawn and how to style it)")
        }
        _ => String::new(),
    };
    format!(
        "This app draws ```mermaid {}{} and markdown tables in the conversation: use them, never \
         ASCII-art diagrams{hint}.",
        if ours { "flowcharts and sequence diagrams" } else { "diagrams" },
        if charts { ", ```vega-lite charts" } else { "" },
    )
}

/// What the app gives every agent through `hal`, so it needn't run `hal
/// help` to learn it: skills don't reach every provider. A plugin's line
/// shows only while that plugin is loaded.
pub fn capabilities_note(cx: &gpui::App) -> String {
    let registry = cx.try_global::<crate::plugins::registry::PluginRegistry>();
    let config = cx.try_global::<crate::plugins::config::UiConfig>();
    let has = |id: &str| {
        // `hal browser` reads the pages only a Mac's window has.
        (id != "hal.browser" || cfg!(target_os = "macos"))
            && registry.zip(config).is_some_and(|(r, c)| r.active(id, c).is_some())
    };
    format_capabilities(has, !crate::headless())
}

/// The capabilities block. Without a window (`--headless`), only `hal
/// open` reaches the user, routed to the paired computer their turn came
/// from: a preview, a toast and the browser's pages stay on this one.
fn format_capabilities(has: impl Fn(&str) -> bool, window: bool) -> String {
    let orchestrator = has("hal.orchestrator");
    let mut show = String::from("- Show the user something: ");
    if window && has("hal.preview") {
        show.push_str("`hal call preview show <file>` for a picture, PDF or video. ");
    }
    // Headless, `hal open` reaches only the paired computer a turn came
    // from (a phone's turn has no pane). A kind of reference with its
    // plugin off finds nothing to show it.
    if !window {
        show.push_str("for a turn from a paired computer, ");
    }
    show.push_str("`hal open <ref>` puts a ");
    if has("hal.viewer") {
        show.push_str("file, ");
    }
    if has("hal.browser") {
        show.push_str("web page, ");
    }
    show.push_str("thread or panel beside the conversation.");
    if window {
        show.push_str(" `hal notify <title>` tells them.");
    }
    let lines = [
        Some(
            "- Threads: the user sees each thread in the sidebar. `hal thread new --background \
             <prompt>` starts a worker that reports to you. `hal thread send <id> <text>` sends a \
             message, `hal thread show <id>` reads a thread."
                .to_owned(),
        ),
        orchestrator.then(|| {
            "- Roles: `hal call orchestrator roles` lists the roles of this project and the model \
             that each gets now, `hal thread new --role <id> <prompt>` starts a thread with one. \
             When the user asks, add and change the roles of this project, their prompts and their \
             models (`hal call orchestrator help`)."
                .to_owned()
        }),
        Some("- Models and allowance: `hal models`, `hal quota`.".to_owned()),
        Some(show),
        (window && has("hal.browser"))
            .then(|| "- Web pages: `hal browser` reads and captures pages in the app.".to_owned()),
        has("hal.github-pr")
            .then(|| "- Issues and pull requests: `hal call github-pr help`.".to_owned()),
        orchestrator.then(|| {
            "- Project notes: `hal call orchestrator note-propose <text>` proposes a note that \
             stays for this project. The user approves it."
                .to_owned()
        }),
        Some(
            "- Other computers: `hal computers`. Many commands take `--on <computer>`.".to_owned(),
        ),
        Some("- Saved conversations: `hal query` (read `hal query --help` first).".to_owned()),
    ];
    let list = lines.into_iter().flatten().collect::<Vec<_>>().join("\n");
    format!(
        "What the app gives you through `hal` (`hal <command> --help` has the details):\n{list}\n\n\
         The user reads your replies in the app, on a computer or a phone. Other threads can work \
         in the same folder."
    )
}

/// Environment for each thread's agent process (and so its tools).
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
    use std::path::Path;
    use std::process::Command;

    use super::{
        HOST_PATHS, changed_host_files_since, format_capabilities, format_drawing_note,
        host_summary,
    };

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn cli_changed_host_files(dir: &Path, commit: &str) -> Vec<String> {
        let mut args = vec!["diff", "--name-only", commit, "--"];
        args.extend_from_slice(HOST_PATHS);
        let mut files: Vec<String> = git(dir, &args).lines().map(str::to_owned).collect();
        files.sort();
        files
    }

    #[test]
    fn changed_host_files_matches_git_diff_across_states() {
        let tmp = crate::git::tests::tmp();
        let repo = &tmp.0;
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("plugins/a")).unwrap();
        std::fs::write(repo.join("src/a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(repo.join("build.rs"), "fn main() {}\n").unwrap();
        std::fs::write(repo.join("plugins/a/lib.rs"), "// plugin\n").unwrap();

        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["add", "."]);
        git(repo, &["commit", "-q", "-m", "base"]);
        let base_full = git(repo, &["rev-parse", "HEAD"]).trim().to_owned();
        let base_short = base_full.get(..10).expect("sha");

        let check = |label: &str| {
            let got = changed_host_files_since(repo, base_short).unwrap();
            let want = cli_changed_host_files(repo, base_short);
            assert_eq!(got, want, "{label}");
        };

        // 1. Clean checkout at base commit.
        check("clean");
        assert!(changed_host_files_since(repo, base_short).unwrap().is_empty());

        // 2. Committed change outside HOST_PATHS does not count.
        std::fs::write(repo.join("plugins/a/lib.rs"), "// updated plugin\n").unwrap();
        git(repo, &["commit", "-qam", "plugin only"]);
        check("plugin only commit");
        assert!(changed_host_files_since(repo, base_short).unwrap().is_empty());

        // 3. Committed change inside HOST_PATHS counts.
        std::fs::write(repo.join("src/a.rs"), "fn a() { let _ = 1; }\n").unwrap();
        git(repo, &["commit", "-qam", "host change"]);
        check("committed host change");

        // 4. Untracked file inside HOST_PATHS is NOT reported by `git diff <commit>`.
        std::fs::write(repo.join("src/untracked.rs"), "// new\n").unwrap();
        check("untracked file ignored");

        // 5. Unstaged edit to tracked host file counts.
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        check("unstaged host edit");

        // 6. Staged new host file counts.
        std::fs::write(repo.join("src/staged.rs"), "// staged\n").unwrap();
        git(repo, &["add", "src/staged.rs"]);
        check("staged new host file");

        // 7. Overlap: worktree edit reverting `src/a.rs` back to base commit's exact bytes.
        std::fs::write(repo.join("src/a.rs"), "fn a() {}\n").unwrap();
        check("worktree reverts committed change back to base");

        // 8. Overlap: staged new file deleted from worktree (absent in base and worktree).
        std::fs::remove_file(repo.join("src/staged.rs")).unwrap();
        check("staged new file deleted in worktree");

        // 9. Deleted tracked file in index with untracked file recreated at same path.
        git(repo, &["rm", "-q", "build.rs"]);
        std::fs::write(repo.join("build.rs"), "fn main() {}\n").unwrap();
        check("deleted in index, recreated untracked");

        // 10. Unknown commit and `"unknown"` return Err.
        assert!(changed_host_files_since(repo, "unknown").is_err());
        assert!(changed_host_files_since(repo, "deadbeefdeadbeef").is_err());
        assert!(changed_host_files_since(&repo.join("missing"), base_short).is_err());
    }

    #[test]
    fn wit_edits_to_comments_alone_are_not_host_changes() {
        let tmp = crate::git::tests::tmp();
        let repo = &tmp.0;
        let wit = repo.join("plugins/sdk/wit/halicarnassus.wit");
        std::fs::create_dir_all(wit.parent().unwrap()).unwrap();
        std::fs::write(
            &wit,
            "interface host {\n    /// Unix seconds.\n    now: func() -> u64;\n}\n",
        )
        .unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["add", "."]);
        git(repo, &["commit", "-q", "-m", "base"]);
        let base = git(repo, &["rev-parse", "HEAD"]).trim().to_owned();
        let changed = || changed_host_files_since(repo, &base).unwrap();

        // Docs reworded, a comment and a blank line added, a trailing comment
        // and new indentation: no code changed.
        std::fs::write(
            &wit,
            "// The contract.\n\ninterface host {\n    /// Seconds since 1970 (UTC).\n        now: func() -> u64; // cheap\n}\n",
        )
        .unwrap();
        assert!(changed().is_empty(), "comments only, uncommitted");
        git(repo, &["commit", "-qam", "docs"]);
        assert!(changed().is_empty(), "comments only, committed");

        // A new function is a change, with or without its doc comment.
        std::fs::write(
            &wit,
            "interface host {\n    /// Unix seconds.\n    now: func() -> u64;\n    today: func() -> u32;\n}\n",
        )
        .unwrap();
        assert_eq!(changed(), ["plugins/sdk/wit/halicarnassus.wit"]);

        // A code line commented out is a change too.
        std::fs::write(
            &wit,
            "interface host {\n    /// Unix seconds.\n    // now: func() -> u64;\n}\n",
        )
        .unwrap();
        assert_eq!(changed(), ["plugins/sdk/wit/halicarnassus.wit"]);

        // Comment-only WIT edits beside a real host change: only the latter counts.
        git(repo, &["checkout", "-q", "--", "."]);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/x.rs"), "fn x() {}\n").unwrap();
        git(repo, &["add", "src/x.rs"]);
        let docs = std::fs::read_to_string(&wit).unwrap().replace("Seconds", "Whole seconds");
        std::fs::write(&wit, docs).unwrap();
        assert_eq!(changed(), ["src/x.rs"]);
        git(repo, &["rm", "-q", "--cached", "src/x.rs"]);
        std::fs::remove_file(repo.join("src/x.rs")).unwrap();

        // A WIT file the build didn't have, or one that's gone, is a change.
        std::fs::write(&wit, "interface host {}\n").unwrap();
        std::fs::write(repo.join("plugins/sdk/wit/extra.wit"), "// only a comment\n").unwrap();
        git(repo, &["add", "."]);
        std::fs::remove_file(&wit).unwrap();
        assert_eq!(
            changed(),
            ["plugins/sdk/wit/extra.wit", "plugins/sdk/wit/halicarnassus.wit"],
            "added and deleted"
        );
    }

    #[test]
    fn drawing_note_names_the_skill_the_provider_announces() {
        let claude = format_drawing_note(true, true, Some("halicarnassus:diagrams"));
        assert!(claude.contains("`halicarnassus:diagrams` skill first"));
        assert!(claude.contains("```vega-lite"));

        let other = format_drawing_note(true, true, Some("diagrams"));
        assert!(other.contains("`diagrams` skill first"), "{other}");
        assert!(!other.contains("Claude"), "{other}");

        // A provider that announces no skill (Local) gets no hint.
        let local = format_drawing_note(true, true, None);
        assert!(!local.contains("skill"), "{local}");
        assert!(local.contains("```vega-lite"), "{local}");

        let custom = format_drawing_note(false, false, Some("halicarnassus:diagrams"));
        assert!(!custom.contains("skill"));
        assert!(!custom.contains("vega-lite"));
    }

    #[test]
    fn capabilities_name_a_plugins_lines_only_while_it_is_loaded() {
        let all = format_capabilities(|_| true, true);
        for part in [
            "hal call orchestrator roles",
            "--role <id> <prompt>` starts a thread with one",
            "note-propose",
            "hal call preview show",
            "hal notify",
            "hal browser",
            "hal call github-pr help",
            "hal open <ref>` puts a file, web page, thread",
            "hal query --help",
        ] {
            assert!(all.contains(part), "{part} missing:\n{all}");
        }

        let no_orchestrator = format_capabilities(|id| id != "hal.orchestrator", true);
        assert!(!no_orchestrator.contains("orchestrator"), "{no_orchestrator}");
        assert!(!no_orchestrator.contains("--role"), "{no_orchestrator}");
        assert!(no_orchestrator.contains("hal call github-pr help"));

        // No plugin of the list: the host's lines still read whole.
        let none = format_capabilities(|_| false, true);
        for gone in ["orchestrator", "preview", "hal browser", "github-pr"] {
            assert!(!none.contains(gone), "{gone}:\n{none}");
        }
        assert!(
            none.contains(
                "- Show the user something: `hal open <ref>` puts a thread or panel beside"
            ),
            "{none}"
        );
        assert!(none.contains("`hal notify <title>` tells them."), "{none}");
        assert!(none.ends_with("in the same folder."), "{none}");
        assert!(!none.contains("\n\n- ") && !none.contains("  "), "{none}");
    }

    /// A headless server: only `hal open` reaches the user (on the paired
    /// computer that sent the turn); a preview, a toast and the browser don't.
    #[test]
    fn without_a_window_only_hal_open_shows_the_user_something() {
        let headless = format_capabilities(|_| true, false);
        for gone in ["preview", "hal notify", "hal browser"] {
            assert!(!headless.contains(gone), "{gone}:\n{headless}");
        }
        let open = "- Show the user something: for a turn from a paired computer, `hal open <ref>` \
                    puts a file, web page, thread or panel beside the conversation.";
        assert!(headless.contains(open), "{headless}");
        assert!(!format_capabilities(|_| true, true).contains("paired computer,"));
        assert!(headless.contains("hal call orchestrator roles"), "{headless}");
    }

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
