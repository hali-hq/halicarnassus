//! Hal skills available to agent providers, generated for the current install.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use gpui::{App, AppContext as _};

use super::{cli, manager, toolchain, upstream};
use crate::store;

/// How threads refer to the skill.
pub const SKILL: &str = "halicarnassus:ui-plugins";

pub fn plugin_dir() -> PathBuf {
    store::data_dir().join("agent-skills")
}

/// The `hal` CLI next to the app's binary. On Windows it's written with
/// forward slashes (`C:/…/hal.exe`): agents' launchers pass it through Git's
/// `sh`, which turns a JSON argument's `\\` into `\`.
pub fn cli_path() -> PathBuf {
    std::env::current_exe()
        .map(|exe| exe.with_file_name(if cfg!(windows) { "hal.exe" } else { "hal" }))
        .map(|cli| PathBuf::from(super::paths::PluginPath::plugin_path(cli.as_path())))
        .unwrap_or_else(|_| PathBuf::from("hal"))
}

const DESCRIPTION: &str = "Use when the user wants to change Halicarnassus itself, the desktop \
app this conversation runs in: its window, panels, sidebar, conversation view, composer, layouts, \
theme, keybindings or commands, or to add a new panel or plugin to it (rather than to work on the \
project in the current folder). Also for fixing or updating Halicarnassus plugins. In this app, \
panels, panes, themes, toasts and status bars are Halicarnassus plugins: use this skill for them, \
not plugin-authoring (Claude Code mods don't draw in this window).";

/// (Re)write the plugin folder if anything in it changed. What it should hold
/// comes from app state, here; the files are compared and written off the main
/// thread (they're rewritten on every plugin change), one write at a time.
pub fn write(cx: &App) {
    let plan = Plan {
        dir: plugin_dir(),
        manifest: crate::claude::integration::manifest(),
        skill: skill_markdown(cx),
        plugin_skills: plugin_skills(cx),
    };
    let generation = PLANNED.fetch_add(1, Ordering::Relaxed) + 1;
    cx.background_spawn(async move {
        // A newer plan is waiting: it writes instead. Asked again under the
        // lock, so this older one can't land after it.
        if !is_latest(generation) {
            return;
        }
        let _one_at_a_time = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        if is_latest(generation) {
            plan.apply();
        }
    })
    .detach();
}

/// Plans made so far, and the lock the writes take turns on.
static PLANNED: AtomicU64 = AtomicU64::new(0);
static WRITING: Mutex<()> = Mutex::new(());

/// Whether plan `generation` is the newest one made.
fn is_latest(generation: u64) -> bool {
    PLANNED.load(Ordering::Relaxed) == generation
}

/// The plugin folder's contents, made from app state on the main thread.
struct Plan {
    dir: PathBuf,
    manifest: String,
    skill: String,
    /// The skills loaded plugins declare: folder name and `SKILL.md`.
    plugin_skills: Vec<(String, String)>,
}

impl Plan {
    fn apply(self) {
        let dir = self.dir;
        let files = [
            // Remove with `claude_settings`: `hal.claude` writes the same bytes
            // as it launches; this is for an older one.
            (dir.join(".claude-plugin/plugin.json"), self.manifest),
            (dir.join("skills/ui-plugins/SKILL.md"), self.skill),
        ];
        for (path, contents) in files {
            if std::fs::read_to_string(&path).is_ok_and(|old| old == contents) {
                continue;
            }
            let written = path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&path, contents));
            if let Err(err) = written {
                log!("[skill] couldn't write {}: {err}", path.display());
            }
        }
        write_plugin_skills(&dir, &self.plugin_skills);
        ensure_agents_skills_link(&dir);
    }
}

/// Expose `<dir>/skills` at `<dir>/.agents/skills` so agents that discover
/// skills under `.agents/skills/<name>/SKILL.md` (such as `agy acp`) load
/// Halicarnassus's built-in and plugin skills when given `--add-dir <dir>`.
fn ensure_agents_skills_link(dir: &Path) {
    let agents_dir = dir.join(".agents");
    let link = agents_dir.join("skills");
    #[cfg(unix)]
    {
        if std::fs::read_link(&link).is_ok_and(|target| target == Path::new("../skills")) {
            return;
        }
        if let Err(err) = std::fs::create_dir_all(&agents_dir) {
            log!("[skill] couldn't create {}: {err}", agents_dir.display());
            return;
        }
        if let Ok(meta) = std::fs::symlink_metadata(&link) {
            let removed = if meta.is_dir() && !meta.file_type().is_symlink() {
                std::fs::remove_dir_all(&link)
            } else {
                std::fs::remove_file(&link)
            };
            if let Err(err) = removed {
                log!("[skill] couldn't replace {}: {err}", link.display());
                return;
            }
        }
        if let Err(err) = std::os::unix::fs::symlink("../skills", &link) {
            log!("[skill] couldn't link {}: {err}", link.display());
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (agents_dir, link);
    }
}

/// Marks a skill folder as written from a plugin's manifest, so it's removed
/// when the plugin stops declaring it.
const FROM_PLUGIN: &str = ".from-plugin";

/// The skills loaded plugins declare (`manifest.skills`), as folder names and
/// `SKILL.md` contents.
fn plugin_skills(cx: &App) -> Vec<(String, String)> {
    let hal = quote(&cli_path());
    let mut wanted: Vec<(String, String)> = Vec::new();
    for (manifest, root) in super::registry::loaded_manifests(cx) {
        for skill in &manifest.skills {
            let name: String = skill
                .name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
                .collect();
            if name.is_empty() || name == "ui-plugins" || wanted.iter().any(|(n, _)| *n == name) {
                plugin_log!(
                    manifest.id,
                    "[skill] {}: skipping skill {:?} (empty or taken)",
                    manifest.id,
                    skill.name
                );
                continue;
            }
            let scope = root
                .as_ref()
                .map_or_else(String::new, |root| format!("Only for work in {}. ", root.display()));
            let description = format!("{scope}{}", skill.description.trim()).replace('\n', " ");
            let markdown = format!(
                "---\nname: {name}\ndescription: {}\n---\n\n<!-- From the {} plugin's manifest; the app \
                 rewrites this file. -->\n\n`hal` here is the `hal` tool (`mcp__hal__hal`; load it with \
                 ToolSearch `select:mcp__hal__hal`), which talks to the running app and takes a command's \
                 words as a list: `hal call {id} <method> [args…]` is `{{\"args\": [\"call\", \"{id}\", \
                 \"<method>\", …]}}`, and runs this plugin's methods. Use the tool, not a shell; the CLI \
                 `{hal}` is for shell scripts and background commands.\n\n{}\n",
                serde_json::to_string(&description).unwrap_or_default(),
                manifest.id,
                skill.body.trim(),
                id = manifest.id,
            );
            wanted.push((name, markdown));
        }
    }
    wanted
}

/// Write `wanted` as `skills/<name>/SKILL.md`, and remove the skills no plugin
/// declares any more.
fn write_plugin_skills(dir: &Path, wanted: &[(String, String)]) {
    let skills_dir = dir.join("skills");
    for (name, markdown) in wanted {
        let folder = skills_dir.join(name);
        let path = folder.join("SKILL.md");
        if std::fs::read_to_string(&path).is_ok_and(|old| old == *markdown) {
            continue;
        }
        let written = std::fs::create_dir_all(&folder)
            .and_then(|()| std::fs::write(folder.join(FROM_PLUGIN), ""))
            .and_then(|()| std::fs::write(&path, markdown));
        if let Err(err) = written {
            log!("[skill] couldn't write {}: {err}", path.display());
        }
    }
    let Ok(entries) = std::fs::read_dir(&skills_dir) else { return };
    for entry in entries.flatten() {
        let folder = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if folder.join(FROM_PLUGIN).exists() && !wanted.iter().any(|(n, _)| *n == name) {
            let _ = std::fs::remove_dir_all(&folder);
        }
    }
}

/// The `hal` tool (`hal mcp`) for a thread's agent, told which app and which
/// thread it serves. They're in the agent's environment too, but an agent
/// needn't pass all of it on to a server.
pub fn hal_mcp_server(thread: &str) -> crate::agent::protocol::McpServer {
    crate::agent::protocol::McpServer {
        name: "hal".into(),
        command: cli_path().display().to_string(),
        args: vec!["mcp".into()],
        env: [
            (
                "HAL_SOCKET".to_owned(),
                super::paths::PluginPath::plugin_path(cli::socket_path().as_path()),
            ),
            ("HAL_THREAD".to_owned(), thread.to_owned()),
        ]
        .into(),
    }
}

pub(crate) fn quote(path: &Path) -> String {
    let s = path.display().to_string();
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+=:".contains(c)) {
        s
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn skill_markdown(cx: &App) -> String {
    let hal = quote(&cli_path());
    let sdk = upstream::user_sdk_dir()
        .or_else(manager::sdk_dir)
        .map_or_else(|| "<sdk>".into(), |d| d.display().to_string());
    let builtins =
        manager::builtin_root().map_or_else(|| "<plugins>".into(), |d| d.display().to_string());
    let user_dir = manager::user_dir().display().to_string();
    let cargo = toolchain::current(cx).map_or_else(|| "cargo".to_owned(), |t| t.shell_prefix());
    let user_target = quote(&manager::user_target_dir());
    let in_place = if manager::running_from_source() {
        format!(
            "This build runs from its source tree, so `customize` on a built-in returns its folder in \
             {builtins} and you edit it in place (it's the app's own repository)."
        )
    } else {
        format!(
            "`customize` on a built-in copies it into {user_dir}, where the copy replaces the \
             built-in. The app keeps the original it was copied from, to merge future updates. \
             The copy must keep the built-in's crate name and manifest id to count as a copy: \
             change the id and it's a plugin of its own. Otherwise every plugin needs an id of \
             its own: one that declares an id another plugin already uses doesn't load."
        )
    };
    let socket = cli::socket_path().display().to_string();
    let app =
        std::env::current_exe().map_or_else(|_| "<the app's binary>".into(), |exe| quote(&exe));
    format!(
        r#"---
name: ui-plugins
description: {DESCRIPTION}
---

# Changing Halicarnassus

You are running inside Halicarnassus, a desktop app for coding agents. Everything in its window
(layouts, sidebar, conversation, composer, ⌘K palette, Settings) is a WebAssembly
plugin written in Rust. Saving a plugin's source changes nothing that runs: edit freely, and
when a round of edits is done, publish it with `hal build <id>`. That builds the plugin and
hot-swaps it into the open window, keeping its state (`save_state` → `init`), or prints the
compiler errors to you (not to the user) and leaves the previous version running. The
Plugins panel marks plugins with unpublished changes, so publish before you finish: the user
doesn't see your work until you do. Building a new plugin's folder by hand doesn't load it
either; `hal build` does. (The user can turn on live reload for a plugin, which rebuilds it on
every save; `hal status <id>` says when it's on.)

## The `hal` tool

The `hal` tool (`mcp__hal__hal`) talks to the running app. Use it rather than guessing. Its
input is a command's words as a list: `{{"args": ["thread", "list"]}}`,
`{{"args": ["call", "github-pr", "issue-show", "12"]}}`, one word per item and no shell quoting. Below,
`hal thread list` means the tool with `["thread", "list"]`. Load its schema the first time with
ToolSearch (`select:mcp__hal__hal`). It's your tool, not the user's: don't hand them `hal`
commands or ids unless they ask about it.

The same commands run from the shell as `{hal}` (over {socket}). Prefer the tool in this
app's threads: the app shows each call as a tidy row. Use the CLI in scripts, in background
shell commands, and for another instance (`HAL_DATA_DIR=…`, below).

Reading state, `build`, `restart`, `call` and the commands that drive the window run without
asking; `grant`, `revoke`, `reset`, `merge`, `place`, `layout`, `new`, `customize`,
`thread new` and `thread send` need the user's go-ahead (or auto mode's). A thread's own rules
name commands by their first words: `--deny 'hal(thread send)'` keeps a thread from
sending, through the tool and the CLI alike; `hal(call github-pr issue-close)` covers one plugin method.

- `hal thread …` starts and talks to other threads in the app, which the user sees in
  the sidebar: `hal thread new [--cwd DIR] [--model M] [--wait] <prompt…>`
  opens a new tab in your thread's pane and prints its id. It always starts in auto mode;
  limit it with `--deny`/`--ask` rules.
  Use `--background` (alias `--silent`) for a quiet background thread: it skips opening a tab
  (unless `--workspace`/`--pane` is given), mutes finished/error notifications and unseen badges
  (needs-input prompts still alert), and passes background mode to subthreads it starts.
  Toggle it later with `hal thread background <id> [on|off]`; messaging it directly moves it to
  the foreground. A background thread you start works for your thread: it's told to send its
  questions and results to you (`hal thread send`) instead of asking the user, so questions only
  the user can answer, and showing them its screenshots (`hal call preview show`), are yours to
  do. Likewise, if you're a background thread working for another, that thread stands in for
  the user. It nests under your thread
  (`--parent none` doesn't) and always keeps your thread's deny and ask rules. Set it up with `--title`,
  `--instructions TEXT` or `--instructions-file PATH` (added to its system prompt),
  `--role ID` (a role of the project the thread goes to, from Settings → Roles: its first usable
  model with allowance left, that model's effort and account, and its prompt; `hal call
  orchestrator roles` lists the roles of this project), and
  `--deny`/`--allow`/`--ask RULE` (repeatable, e.g. `--deny 'Bash(git push:*)'`, `--deny 'hal(thread send)'`).
  `--workspace <n|name|new>` or `--pane <pane-id>` places its tab there, without
  moving the user (e.g. workers in a workspace of their own: `--workspace new` for the first,
  then the number it printed). `hal thread send <id>
  [--queue] <text…>` sends a message (while it works, the message steers: the agent reads it at its
  next step; while it waits on a prompt, the message goes once the user answers). Send reports,
  findings and sign-offs this way. `--queue` holds a message until the turn ends: only for FYIs
  the recipient shouldn't act on mid-turn. "Sent" means the app took the message; a reply shows
  it was read. What you send this way, or with `new`, is
  marked as from your thread: the recipient reads `[From thread “<title>” (<id>), not typed by
  the user]` above it, and the user sees who sent it. A message that starts with such a line
  came from that thread (or `[From the “<name>” plugin …]`, a plugin), not from the user: answer
  it with `hal thread send <id>`. A steer is read at the agent's next step, not in the
  middle of a long command: `hal thread interrupt <id>` stops its turn, then `send` starts one
  with new instructions. `hal thread fork <id>`
  starts a new thread from its conversation so far. `hal thread wait <id>` waits until it's done (or
  needs the user) and prints its reply. `hal thread show <id>` and `hal thread list` read
  them. Start threads only when the user wants work handed off or run in parallel. Threads the
  user archived are out of `thread list`: `hal thread list --archived [query…]` finds them, and
  `hal thread unarchive <id>` brings one back.
  - A thread the user mentions (`@thread:<slug>`, with a `<thread-context id=…>` block) can be
    passed as is: `<id>` takes the id, `thread:<id>`, the `@thread:` slug or a session id.
  - To wait for another thread's turn to end (say, before touching files it's changing),
    run `{hal} thread wait <id> --timeout 0` as a background shell command: it returns when the
    turn ends, with its reply, and you're told. Don't poll in a loop.
- `hal restart` restarts the app in place on whatever binary is at its path now (after a
  rebuild of the host), keeping conversations, turns in progress and terminals running. Only
  when the user asks.
- `hal whoami` says which instance this is: version, build, app path, data dir. Check it
  before quitting, rebuilding or installing the app. When the app runs from a source tree, its
  `host:` line also says whether the native host is behind that tree. Plugin changes never need
  a restart: publishing one (`hal build <id>`) rebuilds and hot-swaps it. Only host changes
  (`src/`, the WIT, `Cargo.lock`…) need a rebuild and a restart.
- For graphs over conversation history, use `hal query [--format json|csv] <SQL>`.
  The default JSON has `columns` and positional `rows`. `hal query --help` lists the schema.
  For starts per local day and provider, group `thread_stats` by
  `date(created_at,'unixepoch','localtime')` and `provider`. For token, cost, coverage, and
  latency analytics per turn, query the shared `turn_usage` view (group by
  `date(activity_at,'unixepoch','localtime')` and `provider`, reporting `sum(tokens_measured)`
  and `sum(usd_measured)` out of `count(*)` eligible turns alongside `token_coverage` and
  `usd_coverage`, where `estimated` marks API-equivalent catalog/snapshot USD). Use the chart primitives to display the returned rows.
- `hal status` lists every plugin: id, state, source folder, unpublished changes, errors,
  pending updates. `hal status <id>` shows one in full.
- `hal panels` lists layouts, panels, and which kinds of reference plugins show.
- `hal new <name> [idea…]` scaffolds a plugin in the user's plugin folder. It already
  builds and opens in a pane. Prints its id and folder.
- `hal customize <id>` prints the folder to edit for an existing plugin.
- `hal build <id>` publishes your edits: builds now, loads the build into the window and
  waits. Prints compiler errors and exits non-zero if it fails (the previous version keeps
  running). Run it after every round of edits, and fix what it reports: until it succeeds,
  the user's window doesn't have your changes.
- `hal log <id>` prints a plugin's log: what it printed (stdout, stderr, `host::log`) and
  the app's lines about it, marked `app:` (its builds and compiler errors, loads, crashes,
  rejected calls). `hal log` alone is the app's own log. Last 100 lines, `-n <lines>` for
  more; `hal status <id>` ends with the last few. Kept in memory while the app runs.
  `hal log --disk [minutes]` also writes every log to a file for a while, once the user
  allows it in the window; ask for it only when the user wants a log that outlives the app.
- `hal layout <layout>` switches layout (tiling is the built-in one).
- `hal open <ref> [--beside|--replace|--tab]` shows something: `thread:<id>`, `file:<path>`,
  `terminal:<id>` or `panel:<plugin-id>/<panel>`. The layout picks the pane; `--tab` adds
  a tab to it.
  `hal views` lists every view on screen: what it shows, which slot holds it, and which has
  focus (`*`). Then every workspace (by number and name, `*` on screen) with its panes
  (`pane-<id>`, `→` the one `hal open` uses there) and what their tabs show.
  To put something in a given place without moving the user, add `--workspace <n|name|new>`
  (`new`: a new workspace after the others) or `--pane <pane-id>`: it lands there and the
  window stays as it is, unless you add `--focus`. In a pane, `--tab` adds a tab,
  `--replace` shows it instead, `--beside` splits next to it. It prints where it landed.
- `hal commands` and `hal run <command>` list and run plugin commands.
- `hal screenshot <file.png>` saves the window as a PNG to check your work visually. The
  app renders it itself: no permission needed, and it works while the window is in the
  background. Read the PNG to look at it.
- `hal merge <id>` hands a pending update of a customized built-in to a new thread.
- `hal reset <id>` drops the user's copy of a built-in (it's moved to a backup folder).
- `hal processes [id]` lists the processes plugins have started: pid, pty or pipe, running
  or exit code, output size, command.
- `hal notify <title…> [--body …] [--level info|success|warning|error] [--open <ref>] [--key
  <key>] [--sticky]` shows the user a toast (a click opens `<ref>`); `hal notifications` lists
  the ones not yet dismissed, `hal notifications click|dismiss <id>` acts on one.

## Trying a change like a user would

`hal` can drive the window, so check your work by using it, not just by building it. These go
through the same paths as real clicks and typing, and each one waits for the window to catch
up before it returns.

- `hal ui [plugin] [--text]` lists what's on screen, view by view:
  - every clickable element: its action and the text it shows
  - every input: its id, its text, and whether it has focus
  - with `--text`, every text shown as well
- `hal click <action> [plugin]` clicks the element with that action. It takes the exact
  action, else an action it starts up to a `:` (`menu:model` for `menu:model:<thread>`), else
  the one action containing it. It also covers click-outside actions such as `close-menu`.
- `hal keys <keys…>` types into whatever has focus. Characters are typed as given; anything
  else goes in braces: `{{enter}}`, `{{escape}}`, `{{backspace}}`, `{{up}}`, `{{cmd-k}}`.
- `hal input <plugin> <input-id> [text…]` sets an input's text as if it had been typed.
  `hal focus <plugin> <input-id>` focuses an input.
- `hal mouse click <x> <y>` and `hal mouse drag <x1> <y1> <x2> <y2>` send real pointer
  events at window points, hit-tested like a mouse (`click` above skips that). Use them for
  drags, drops and anything that depends on where the press lands; find positions in a
  screenshot (points are half its pixels). `--fast` presses in the same frame the pointer
  arrives, as a quick hand does. `hal mouse scroll <x> <y> <dy>` scrolls what's there by
  `dy` points (positive goes up, toward the start).
- `hal modifiers cmd-shift` holds modifier keys (a real modifiers-changed event);
  `hal modifiers` releases them.

A typical check: `hal click new-thread`, then `hal ui hal.composer` (is the input
focused?), then `hal keys "@rea"` and `hal ui hal.composer` (did the popup open?).

Driving the user's own window works, but it clicks and types in front of them, so it's best for
small checks. For anything longer, or anything that sends messages, use a separate instance
with its own data folder, socket and plugin folder:

- Only start one when you can't check the change any other way. Start it as a background
  shell command, behind the user's windows and with a time limit so it quits even if you
  forget: `HAL_DATA_DIR=/tmp/<name> HAL_BACKGROUND=1 HAL_EXIT_AFTER=1800 {app}`. Never open
  it in front of the user's work (without `HAL_BACKGROUND=1`) unless they agree. Screenshots
  (`hal screenshot`) and driving it work from behind. Talk to it with
  `HAL_DATA_DIR=/tmp/<name> {hal} …` (the CLI, not the tool: the tool talks to this window).
- Add `HAL_GRANT_ALL=1` to test sending messages or switching modes with `hal` through the
  composer: otherwise built-ins refuse to do that for `hal` input, as in the user's window.
- Its plugin folder (`/tmp/<name>/plugins`) starts empty: copy your plugin's folder there
  (without `target`) before starting it, or `hal new` one in it. Built-ins load as usual.
- Stop it when you're done: `HAL_DATA_DIR=/tmp/<name> {hal} whoami` prints its pid (check the
  data folder is yours), then `kill <pid>`. Only ever stop instances you started.

## Choosing how to make a change

Prefer, in this order:

1. Rearranging what exists: `open` a panel in a pane (`panel:<plugin-id>/<panel>`).
2. A new plugin: a panel opened in a pane, a command with a keybinding, theme colors in its
   manifest (or switched at runtime with `host::set_theme`; `hal.themes` is the example). New plugins never conflict with app updates.
3. Customizing a built-in. {in_place} Only do this when the change needs the built-in's own
   code, and keep the diff small and local: every app update to that built-in has to be merged
   into the copy, and small diffs merge cleanly.

If the user asked for something specific, do that; this order is for when there's a choice.

## Writing plugin code

Read these before writing code:

- `{sdk}/src/lib.rs`: the `Plugin` trait, the manifest builder, `export_plugin!`, helpers,
  `json` and the `persist!`/`persist_enum!` macros for saving state.
- `{sdk}/src/el.rs`: the element builder. `div()`, `text()`, `sel_text()`, `markdown()`,
  `icon()`, `image()`, `spinner()`, `text_input()`, `slider()` (register its prefix with
  `host::sliders` in `init`), `list()` (virtualized rows), `mount()` (another panel;
  `.h_auto()` makes it as tall as its content), `overlay()` (menus, popovers), buttons, and
  Tailwind-like styles. Theme tokens and icon names are listed at the top. For an icon of your
  own, call `register_icon(name, svg)` in `init` (a whole SVG document, black on a 24×24
  `viewBox`, at most 32 KB) and pass the `"<your id>/<name>"` it returns wherever an icon name
  goes (`icon()`, `.settings(..)`, menus, `ProviderInfo.icon`); not in Markdown's `icon:`.
- `{sdk}/src/ui.rs` (`hal_sdk::ui`): shared UI components for menus and common controls — prefer
  these over hand-rolling overlays so styling, scrolling and keyboard handling stay consistent:
  - **Filterable dropdowns (`ui::FilterMenu`):** owns `query`, `picked`, `moved`, focus-on-open,
    `↑`/`↓`/`Enter`/`Escape`, and automatic `host::scroll_to_child` on open, navigation, filter
    reset, and async `sync_items`. Call `open(id, initial)`, forward `InputChanged` to
    `on_input_changed` and `InputKey` to `on_key` (`FilterAction`), and draw with
    `view(anchor, close, placeholder)` (borderless filter input pinned above the scrolling list,
    with optional `.width()`, `.max_height()`, `.extra_keys()`, `.header()`, `.footer()`,
    `.empty()` and `.rows()`).
  - **Plain menus:** `ui::menu_frame(anchor, close)` (10px rounded `surface-raised` card with
    `on_click_outside`), `ui::menu_item(label)` (builder with `.icon()`, `.leading()`, `.detail()`,
    `.hint()`, `.description()`, `.selected()` trailing accent check, `.highlighted()`, `.tooltip()`,
    `.on_click()`, always `flex_none`), `ui::menu_heading(label)` / `ui::menu_heading_with_hint`,
    and `ui::menu_separator()`.
  - **Triggers & common controls:** `ui::menu_trigger(label)` (toolbar dropdown chip, or
    `.bordered()` for a select field), `ui::toggle(label, on, action)` / `ui::switch(on, action)`,
    `ui::section_heading(label)` / `ui::section_heading_highlighted`, `ui::chip(label)`,
    `ui::badge(label)`, and `ui::empty_state(title)`.
- Charts, timelines and edges between boxes: `vector(name, &scene)` (in `{sdk}/src/vector.rs`)
  draws a `VectorScene` of paths (lines, Béziers, arrowheads, dashes), rects and circles in
  theme colors, stretched to fill the node (give it a size). Scene units stretch, stroke
  widths and radii stay in px. Call it from `render`: an unchanged scene costs nothing.
  A name is one scene across the plugin's views, kept until `host::clear_vector_scene`:
  clear per-row scenes (`spark-{{id}}`) once their rows go.
- Lists you move through with the keyboard: give the `scroll_y()` box an `id` and call
  `host::scroll_to_child(id, child)` when the highlight moves, so it stays in view (the
  palette and the tiling picker do this). A highlight inside one tall row of a `list()` (an
  option in a long card) needs `host::scroll_to_node(node_id)` instead: give the highlighted
  element an `id` (the conversation's question cards do this).
- Make panels keyboard-first: everything the mouse does should have a key. A view that
  has the keyboard itself (clicked outside an input, or `host::focus_view_itself(view.id)`,
  e.g. after opening something to read) scrolls its biggest `scroll_y()` box with the
  arrows, page up/down and home/end. `host::set_view_keys(&keys)` claims keystrokes for
  then; they arrive as `UiEvent::InputKey` with an empty input id. Declare them with
  `.key(…)` so they can be rebound, and give inputs an `escape` that hands the keyboard
  back to the view. `hal.git-history` (`git-history` in the built-ins) is the example.
- Adapting to the space: `view.width`/`view.height` in `render` are the view's size in px
  (0 before the first layout); the view renders again when they change. Use them to collapse
  a toolbar in a narrow pane (the composer does this).
- Phones: the mobile app can show a panel (a code block's `fence-info` panel, say) on the
  phone, drawn natively from your nodes while your plugin keeps running on the Mac.
  `view.form_factor` says where it's shown: `Desktop` in the Mac's window, `Phone` or `Tablet`
  in the app (there `view.height` is 0 for a view as tall as it draws). On a phone, draw a
  phone layout on purpose: one column, touch targets at least 44 px, nothing that needs hover
  or keys (a tap fires `click`, a long press `right-click`). A copy there reaches the phone's
  clipboard, and a web page opened opens on the phone (`host::open(url, ..)` in the panel a
  link claim names, else its browser; `host::open_url` in its browser); other opening, focus
  and modals don't happen on the Mac. Actions starting with
  `app:` are handled by the app itself and never reach the Mac: `expand_vector_action(name)`
  (`app:expand-vector:<scene name>`) opens this view's vector scene in the phone's full-screen
  viewer.
- Panels on the phone: `.on_phone("<panel>")` after `.panel(..)` in the manifest says the panel
  has a phone layout for a project (`surface-info.form-factors` lists `phone`; empty means
  desktop only). `.on_phone_in("<panel>", PanelScope::App | Project | Thread)` picks where the
  app lists it (`surface-info.phone-scope`): `App` in the drawer, opened full screen, with
  `view.project` and `view.thread` `None` (token usage, schedules); `Project` beside a
  conversation in a project, for every project or only in its own for a project plugin that
  isn't `app_wide`; `Thread` beside a conversation after the project's, with
  `view.thread` the conversation's id and `view.project` its project (its changes, its agents).
  Show what they name, ahead of the workspace (GitHub issues use `view.project` as their repository); both are
  `None` in the Mac's window. `.panel_icon("<panel>", "<icon>")` names the built-in icon it's
  listed with (`surface-info.icon`). Windows and panels without a phone layout never reach the
  phone. `.phone_only("<panel>")` / `.phone_only_in("<panel>", scope)` instead makes a panel the
  phone's alone (`surface-info.desktop` false): ⌘K, pane pickers, `host::surfaces()` and
  `hal panels` leave it out on the Mac, and opening `panel:<id>` there shows why not.
  `.link_on_phone("<pattern>", "<panel>")` after `.link(..)` opens such web links on the phone
  in that `App` or `Project` panel, full screen, with props `{{"link": "<url>"}}` (read it with
  `prop(view, "link")`); without it the phone's browser. `host::phone_views()` lists your views
  a phone has mounted (`views()` lists only the Mac's window), and
  `HostEvent::PhoneViewsChanged` says when that changed: stop work for views that went.
  A timer set while handling one of their events fires as that view's; one set while
  rendering is this Mac's own, and answers "where am I" from this Mac's window.
- Panels in panels on the phone: a `mount(..)` in a phone view works there too, for a panel
  with a phone layout (others show "has no phone layout"). The app mounts that panel as a
  view of its own (its `view.form_factor`, `view.project` and `view.thread` its parent's),
  sized to the slot's box (`.h_auto()`: as tall as it draws), and its taps go to it.
  `.phone_layout("<panel>")` gives a panel a phone layout without listing it on the phone,
  for one shown only inside others. A panel can't show inside itself there, and slots nest 4
  deep at most.
- Panels on another computer: a computer paired with this Mac (Settings → Remote, or
  `hal remote pair` on a headless server) is offered every panel the pane picker lists and every extension (`host::extend`), drawn here with the desktop layout and shown
  there: `view.form_factor` is `Desktop`, and `view.project` / `view.thread` are what it's
  shown for there. While it renders or handles an event (or a timer or worker reply it led to),
  `host::active_thread()`, `host::current_workspace()` (so `workspace::here()`) and
  `host::focused_view()` answer from those, not from this Mac's window, which may show something
  else or not exist (a headless server). Its plugin instance is the same one the window uses,
  so state kept per thread is shared with the window's view of that thread. What its actions
  open (a panel, a file, a thread, a web page), scrolling and focus, copies and notifications
  land on that computer; modals, window moves and screenshots are dropped, and capability
  prompts are declined. `.not_on_computers("<panel>")` keeps a panel that can't work that way
  off them (`surface-info.computers` false): a part of this Mac's window, say.
- Panels only drawn inside others: `.embedded("<panel>")` (`surface-info.listed` false) keeps
  a panel that needs its host's props (a card in Settings, a section of the thread drawer) out
  of ⌘K and the pane pickers, here and on a paired computer, where it would be empty. It still
  mounts in a slot and opens by reference. Extensions' summaries and code blocks' panels are
  left out without it.
- Terminals: with `"process"` in the manifest's `capabilities`, spawn a process with
  `host::process_spawn(id, &SpawnOptions {{ pty: Some((24, 80)), .. }})` (an empty `command` is
  the user's login shell) and show it with `terminal(id)`. The host does the emulation, keys,
  paste, selection, scrollback and PTY resizing; the node fills its box and its screen survives
  hot reloads. Processes outlive reloads too: pick them back up with `host::processes()`, and
  watch `HostEvent::ProcessExited`/`ProcessTitle`. `hal.terminal` (in the built-ins) is the example.
- `{sdk}/wit/halicarnassus.wit`: the contract. Every node kind and style, and every host
  function: threads, items, sending messages, permissions, what's shown (`open`, `views`,
  the catalog), commands, plugins, storage, processes.
- Examples of every feature: the built-in plugins in `{builtins}` (layouts, sidebar,
  conversation, composer, palette, plugin-manager, terminal).

## Running programs and terminals

A plugin can run programs as the user, which the host owns for it. This is a capability:

- Ask for it in the manifest: `manifest(...).capability("process")`. The first time the plugin
  spawns, the app asks the user whether it may run programs; the answer is saved for that
  plugin, by where it was loaded from (built-in, the user's folder, or a project, and its crate
  name), not by its id: copying another plugin's id doesn't copy its grants. A copy made with
  `customize` keeps the built-in's answers. Until they answer, spawning fails, and every plugin
  gets `HostEvent::PluginsChanged` when they do: retry then. If they declined, spawning keeps
  failing; tell the user they can run `{hal} grant <id>` (`{hal} revoke <id>` takes it back).
  To tell these apart, ask `host::capability("process")` after a call fails: `Waiting` (the
  user is being asked), `Unasked`, `Declined`, `Allowed` (the failure was something else) or
  `Unavailable` (not in the manifest). Don't match the error's text. Every capability works
  this way.
  Don't ask for it unless the plugin really runs programs.
- `{sdk}/src/process.rs` has the helpers: `Spawn::new(["git", "status"]).cwd(dir).start("id")`,
  `Spawn::shell().pty(rows, cols)` for the login shell on a pseudo-terminal, `write`, `kill`,
  `forget`, `list`, and `Output`, which reads new output incrementally by absolute offset.
- Programs see the user's login-shell PATH. On a PTY, TERM is xterm-256color. Piped processes
  get stderr merged into stdout.
- Events go only to the plugin that owns the process: `ProcessOutput((id, end))` (at most about
  once per frame; pull the bytes with `Output::read`), `ProcessTitle((id, title))` from a PTY,
  `ProcessExited((id, code))` (code `None` if killed by a signal).
- Processes belong to the plugin id, not the build: they survive hot reloads and crashes. In
  `init`, call `process::list()` to pick them back up (keep read offsets in `save_state` or
  session state). They're stopped when the plugin is disabled or reset, and when the app quits.
- Ids are yours to choose; an id stays taken until you `forget` the exited process. The host
  keeps the last 4 MB of each process's output.
- To show an interactive terminal, spawn with a PTY and render a `terminal` node on that id: the
  host emulates the terminal, sends keys and paste, and resizes the PTY to fit.
- What things cost: `host::resource_usage()` gives the app's memory (split into window/GPU and
  heap) and CPU, each plugin's WebAssembly memory and time, and every process under the app,
  tagged with its thread or plugin. Call it on a ~1 s timer. `host::end_process(pid, force)`
  ends one (needs "process"). `hal.task-manager` is the example.

## Reading files

Plugins can't touch the disk on their own. With the "read-files" capability
(`manifest(...).capability("read-files")`, approved by the user the same way as "process") they
can open text files of any size and list folders:

- `host::read_folder(path)` lists one folder (folders first, by name), with size, modified time
  and whether git ignores each entry.
- `host::file_open(path)` returns a handle and indexes line breaks on a background thread;
  `host::file(handle)` reports size, lines so far, progress, `binary` and errors.
- `host::file_lines(handle, start, count, max_line_bytes)` reads a range of lines from disk.
  Files are never loaded whole, so a multi-GB log costs a few MB.
- To show one, render `file_view(handle)`: the host draws only the visible lines and handles
  scrolling, the scrollbar, a cursor line, selecting lines (drag, shift) and copying them.
  `host::file_view_scroll(handle, line)` jumps to a line; `host::file_view_state(handle)` says
  where the view is and what's selected. Its keys are actions you bind with
  `host::file_view_keys(&[(key, action)])` (declare them with `.key(…)` so they can be rebound).
  A file being written grows on screen; a view at the end follows it. `HostEvent::FileChanged(handle)`
  says when it grew or was replaced (redraw a line count from `host::file` then; don't poll).
- Search with `host::file_find(handle, query, case_sensitive)`: the host scans on a thread and
  highlights matches; `host::file_find_state(handle)` counts them, and
  `host::file_find_next(handle, forward)` moves the cursor to the next one.
- Handles belong to the plugin id (they survive hot reloads); `host::file_close` when done.
  `hal.viewer` (the app's viewer for `file:` references) is the example; `hal.files` lists
  folders.
- Small files whole: `host::read_file(path)` (bytes, up to 16 MB).
  `host::watch(path, true)` sends `HostEvent::PathChanged(path)` when the file, or anything
  under the folder, changes (from the OS's file events, once per burst of changes; no need to
  poll). A project's files: `host::search_files(cwd, query, limit)` reads the host's index,
  and `HostEvent::FilesChanged(cwd)` says when files under `cwd` (or its git state) changed;
  `HostEvent::GitChanged(cwd)` only when its repository's state moved (commit, checkout, staging).

## Workers: heavy work off the main thread

Plugins run on the app's main thread, between frames: a call that takes 20 ms drops frames.
For heavy work (parsing big output, indexing, reading many files), use a worker, like a web
page's Web Worker. `{sdk}/src/worker.rs` has the details and an example.

- A worker is a second copy of the plugin on a thread of its own, with its own state (nothing
  is shared with the plugin). Implement `Worker` (`fn message(&mut self, name, message)`) on a
  type of its own and export it with `export_plugin!(MyPlugin, worker: MyWorker)`.
- The plugin sends it strings with `worker::post(name, message)`; it handles them one at a
  time, in order, and answers with `worker::emit(text)` as often as it likes. Answers arrive as
  `HostEvent::WorkerMessage((name, text))` (a frame's worth at a time), failures (a crash,
  over a minute on one message, a call it can't make) as `HostEvent::WorkerError((name,
  error))`; its next message starts it again from scratch. Use `json` for structured
  messages. Up to 8 named workers per plugin. Don't sleep in a worker: it can't be stopped
  while it sleeps.
- A worker can't see the app. It may call `log`, `now`, `utc_offset`, `home_dir`,
  `worker::emit`, and, if the plugin had the capability when it posted, `read_file`,
  `read_file_range`, `read_folder` ("read-files") and `process`, `process_read` ("process").
  Anything else stops it with a `WorkerError`. It can't ask the user: make one call that needs
  the capability from the plugin first.
- Workers stop when the plugin is reloaded, disabled or removed (`worker::stop(name)` stops
  one), so a new build starts its own: post again from `init` if you need it running.
  What they print goes to the plugin's log, marked `[worker <name>]`.
- When a worker pays: when the main thread would wait on I/O (reading many files, listing big
  folders), or when the answer is much smaller than the work (a count, the matches of a
  search, an index, one page of results). Not when the answer is the same data in another
  shape: the plugin has to decode it again. Measured on a 3 MB diff (20,000 lines kept):
  parsing it costs 2.7 ms on the main thread; with a worker, decoding its answer still costs
  1.3–2.6 ms in a compact line format, and 6 ms as JSON, worse than no worker at all. At
  350 KB it's no gain at all. Send compact text, not JSON, when the answer is big. Measure
  with `HAL_SLOW_CALLS=<ms>` on a release build before and after.

## Web pages

With the "web" capability (built-ins and your copies of them have it without asking), a plugin
can show web pages, drawn by the system's WebKit:

- `host::webview_open(url, on_change)` returns a handle. The page shows nowhere until
  `host::webview_show(node_id, Some(handle))` puts it over one of your nodes (a box with that
  `id`), sized and clipped to it whenever the node is drawn. Call `webview_show` only when the
  pairing changes: each call re-renders. It's a native view above everything you draw, so
  nothing of yours can overlap it (no menus over it); while a window (⌘K, Settings) is open
  it's hidden and a snapshot shows instead, unless that window's own panel shows it.
- When the page's address, title or loading changes you get `UiEvent::Action(on_change)` with
  no view: read `host::webview_state(handle)` (url, title, loading, progress, back/forward,
  error, focused, zoom). `None` means it's gone (the app restarted): open it again.
- `webview_navigate`, `webview_back`, `webview_forward`, `webview_reload`, `webview_stop`,
  `webview_set_zoom`, `webview_find(handle, query, forward)`, `webview_focus` (give the page the
  keyboard) and `webview_close`. A page takes the keyboard when clicked; the host then focuses
  your view, so keys you claim with `set_view_keys` still reach you, and Esc/typing go to the
  page. New windows (`target=_blank`, ⌘-click) open as new tabs.
- `hal.browser` (`http:`/`https:` references) is the example. `host::select_input(id)` focuses
  an input with its text selected (its address bar uses it).

## HTTP to local servers

With the "local-network" capability (built-ins and your copies of them have it without asking),
a plugin can make HTTP(S) requests, streamed, to servers on this Mac and the local network
(Ollama, LM Studio, a dev server): loopback, private and link-local addresses, `localhost`, and
names whose lookup stays local (`nas`, `*.local`, `*.lan`, `*.home.arpa`, `*.internal`) that
resolve to such an address. Other names are refused without a lookup (use the address).
Use `hal_sdk::http`:

- `http::post(url).json(&value).send("chat")?` (or `get`, `request(method, url)`, with
  `.header`, `.bearer`, `.body`, `.timeout_ms`) starts it off the main thread and returns a
  `Response`. At most 8 run at once per plugin.
- Whenever something arrives you get `UiEvent::Action("chat")` with no view, about once a
  frame at most: `response.state()` (status, headers, bytes received, done, error) and
  `response.read()` / `read_string()` for the body bytes since the last read.
- Streams: feed `read()` to `http::Sse` (server-sent events, OpenAI-compatible
  `/v1/chat/completions` with `"stream": true`; `event.is_done()` is `data: [DONE]`) or
  `http::Lines` (NDJSON). A 4xx/5xx status isn't an `error`: read the body, and
  `http::status_error(status, &body)` words it.
- `cancel()` stops one; `forget()` drops it (finished ones stay until then, the oldest going
  past 32). Requests outlive hot reloads (keep `handle` and `offset`, then
  `Response::from_handle`), but not the app restarting: `state()` is then `None`.

## Writing files, screenshots

With the "write-files" capability: `host::write_file(path, bytes)` (atomic, makes folders),
`host::copy_file(src, dst)` (needs "read-files" too), `host::remove_file(path)`, and
`host::screenshot(path, max_width)`, which saves the app window as a PNG just after the call
returns (watch the path to know when). Paths are absolute.

## Driving threads

Sending messages (`host::send`, `queue_message`), answering prompts (`answer_permission`,
`answer_question`), loosening a thread's mode (`set_mode`, or the new-thread default in
`set_new_thread_defaults`, to anything but `Ask`/`Plan`), deleting threads (`delete_thread`) and
starting threads (`start_thread`, `create_plugin`, `move_to_new_worktree`) need the "threads"
capability, approved by the user like "process". Without it the calls that return nothing do nothing;
`host::capability("threads")` says why. Built-ins and the user's copies of them have it without
asking.
Only built-ins may call `set_keybinding`, `set_plugin_enabled`, `customize_plugin`, `reset_plugin`,
`merge_plugin_update`, `install_toolchain` and `remove_toolchain`. While the app handles `hal`
input (`hal click`, `keys`, `input`, `mouse`, `run`), built-ins lose these rights and "threads",
so driving their UI with `hal` can't send messages, answer prompts or loosen a thread's mode.

- `host::start_thread_with(cwd, prompt, &ThreadOptions {{ .. }})` starts a thread without opening it,
  set up before its first message: `model`, `mode`, `effort`, `title`, `instructions` (appended to
  its system prompt, kept with the thread), `rules` (`PermissionRules {{ allow, deny, ask }}` in
  Claude Code's syntax, e.g. `deny: vec!["Bash(git push:*)".into()]`; deny holds in every mode)
  and `parent` (a thread id, e.g. `caller.thread` in `call`; the sidebar nests the new thread
  under it, and it keeps that thread's deny and ask rules; none makes your plugin the parent),
  `background`, and `account` (an account id of the model's provider, from `hal.accounts/v1`; one that
  isn't listed runs on the default). It returns the id or why not (`host::open` the
  id to show it). `ThreadOptions::default()` sets nothing. `host::start_thread(cwd, prompt)` is
  the short form. A `cwd` in a git worktree of a known project joins that project.
- `thread-summary.parent`/`thread-info.parent` say who started a thread;
  `thread-summary.background`/`thread-info.background` say whether it runs in background mode
  (`set-thread-background` toggles it, and `thread-options.background` sets it at creation).
- `host::send_with(thread, text, &[], &SendOptions {{ as_plugin, quiet, meta }})`: `as_plugin`
  sends on your own behalf even as a built-in (the transcript names you; a built-in's lone slash
  command such as `/compact` goes without the sender line, so the CLI still runs it), `quiet`
  keeps the thread's place in the sidebar, and `meta` is (key, value) pairs kept with the
  message and never sent to the agent. Read them back with `host::item_meta(thread, item)` to draw
  your own messages differently in a transcript (the conversation draws an `auto-compact` one as
  a divider). The app adds `hal.*` keys itself: `hal.compact.pre-tokens`/`post-tokens` on a
  `/compact` once it's done. `host::item_time(thread, item)` says when an item entered the
  transcript (unix seconds; none for items from before the app recorded times).
- Events, so you don't poll `host::threads()`: `HostEvent::ThreadInput` (a permission prompt or
  question appeared, `pending: true`, or settled), `ThreadStatusChanged` (running/idle,
  needs-input, unseen, or background state changed), `ThreadItemsChanged((thread, count))` (items added or changed, at most
  about once a frame per thread; compare `host::thread_items` revisions), plus `TurnStarted`/
  `TurnFinished`.

## Agent providers

A provider plugin runs threads through its agent CLI. `sdk::agent` explains it: declare `.capability("agent-provider")` (no approval needed) and
"process", say what you offer with `agent::provide` (its models show in the model picker as
`<plugin-id>:<model>`), answer `agent.start`/`agent.command`/`agent.stop` in `call` with
`agent::Request::parse`, and report what the agent does with `agent::emit`. Keep each session's
state (process, read offset) in `session` storage so a reload or restart picks up where it was.
`host::providers()` and `host::thread_provider(id)` say who runs what.

## Importers

A plugin can bring conversations in from another app as threads (`hal.import` does Claude Code,
Claude Desktop and T3 Code). `sdk::import` explains it: declare `.capability("importer")` (no
approval needed) plus what reading the app's store takes ("read-files", or "process" for a
tool like `sqlite3`), answer `import.list` with `import::offer` and `import.load` with
`import::deliver` (a `Conversation`: folder, the agent session to carry on, the transcript as
`import::Item`s), both from `call` via `import::Request::parse`. Do the reading on timers: a
call has a time limit. `host::home_dir()` and `host::read_file_range` help with other apps'
files. The ⌘K window *Import conversations…* lists every importer's offers.

## Teaching agents a plugin: `call` and skills

A plugin can be driven by an agent: implement `Plugin::call(method, args, caller)`, which
`hal call <plugin-id> <method> [args…]` runs (the tool with `["call", "<plugin-id>", "<method>",
…]`; `<plugin-id>` may be just its last part,
`github-pr` for `hal.github-pr`). `caller` has the calling thread's id and folder; the `Ok`
or `Err` text is returned to the agent. Declare a skill in the manifest with
`.skill(name, description, body)` to teach the methods: Claude Code loads it as `halicarnassus:<name>`, and only the description sits in context until it's used.
Keep the description to when it applies.

A method whose work outlives the call (a network write, say) can start it and answer `Ok` with a
first line of exactly `hal-pending/1 <result-method> <op-id>` (`hal_sdk::pending::line`). `hal
call` then calls `<plugin-id> <result-method> <op-id>` for the same caller, backing off from
250 ms to 2 s, until its first line is anything else, and prints that answer. After 45 s from
the first call it exits non-zero with the last pending answer and the command to check later,
so keep the operation's state where the result method finds it (across a reload too). Any other
answer is printed as it is; `call_plugin` callers and remote machines get the line unchanged.

Plugins reach each other the same way: `host::call_plugin(plugin, method, args)` runs another
plugin's `call` once yours returns (no `thread` in `caller`; `cwd` is the active thread's
folder), and its answer isn't returned. The composer takes `insert <text>` and
`mention <path>…`, which write into the active thread's composer, e.g.
`host::call_plugin("hal.composer", "mention", &[path])`.

A plugin can add to the composer's `@` popup: `host::set_mentionables(&MentionSource {{ kind:
"issue", name: "Issues", icon, folders, open_method: "open-issue", items, .. }})`, where each
`Mentionable` has a `token` (`12`), a `title` and `detail` for the popup row, a `label` for
its chip, an `icon` (empty: the source's), and `context` that's sent to the agent with a message
that mentions it. The composer writes `@issue:12`, draws it as a chip (a click runs your
`open_method` with the token), and appends a `<mention-context …>` block. Sent messages show
it as a chip too, with the label and icon you offer now (an issue that's claimed changes every chip
for it), and a click runs `open_method` again. Offer them again whenever they change (they're
dropped when your plugin reloads); no items withdraws them. `folders` limits them to threads
in those folders (e.g. a repository's checkouts). Add `.draggable_mention(kind, token)` to an
item's row to let users drag that same mention into the composer at its caret.

For data several plugins feed and several show, use a channel (`sdk::channels`) rather than
`call_plugin`: publishers and readers share only its name. `channels::publish("hal.allowance/v1",
key, json)` keeps your latest JSON for that key (`channels::withdraw` takes it back; it goes too
when your plugin reloads or crashes, so publish in `init` and on change; `render` can't publish);
`channels::published(name, project)` lists everyone's values by plugin, then key. A reader lists
`Interest::channels([name])` in `subscribe` and hears `HostEvent::ChannelChanged(name)`, which is
for reading again only: never publish or refresh in answer to it (the host stops telling anyone
of a channel that keeps changing in answer to itself). Version the name; a breaking change takes
a new one.

A thread panel (a section of the conversation's drawer) shows on every thread. To show yours on some
only, call `channels::limit_panel("run", &threads)` before `host::extend` and whenever they change:
the other threads get neither the section nor its summary, here, on phones and on paired
computers (the shared channel `hal.panels/threads/v1`). For app-wide plugins only: a limit from a
project's own plugin is ignored, and its log says so.

In `markdown()`, `![](icon:<name>)` draws a built-in icon in the line and a link's title
(`[a](url "Title")`) shows on hover. `.on_link(action)` on a markdown element sends you the
links the app doesn't open itself (not web pages, `thread:` or `file:`) as
`UiEvent::Action(action + url)`, drawn as chips: your own link scheme, say.

## Plugin prerequisites

Declare prerequisites in the manifest with `.requirement(probe, title, instructions)`.
`RequirementProbe::Executable(name)` checks an executable on PATH. `RequirementProbe::GithubLogin`
checks the active github.com credentials. Welcome and Settings display the instructions and
can prepare an editable setup thread for the requested plugins. Check results gate plugin
activation. After an operation indicates a missing prerequisite, call `host::recheck_requirements()`.
Leave network and repository-specific errors with the operation.

## Plugins in a project

A repository can carry plugins in `<repo>/.halicarnassus/plugins/<crate>/`, committed with it.
The app asks once whether to trust a project's plugins, then builds and loads them like your
own. Later changes to them (your edits, or a `git pull`) are published like any plugin's:
`hal build <id>`, Load changes in the Plugins panel, or the next launch. That question also lists the capabilities each plugin's source asks for, read from its
`.capability("…")` calls before it's built, and allowing it allows those: so pass capabilities
to `.capability` as string literals, or the plugin asks again when it first uses one. Their `Cargo.toml` says `hal-sdk = {{ path = "../../sdk" }}` and has an empty
`[workspace]`; `.halicarnassus/sdk` is a link to the app's SDK that the app makes (and
gitignores). They're scoped to that project: their panels, commands and `call` work only in
threads inside it, unless the manifest says `.app_wide()`.

Rules:

- Don't modify the SDK or the WIT file: the app is compiled against them.
- Dependencies must build with nothing but Rust's wasm32-wasip2 target: no crates with build
  scripts or derive/proc macros, serde included. `hal_sdk::json` and `persist!` cover JSON.
- `render()` runs whenever app state changes, so keep it cheap. Keep state in the plugin
  struct and change it in `handle()`; the host re-renders.
- Every call into the plugin runs on the app's main thread, between frames (8 ms each at
  120 Hz). Work that can take more than a few ms in one call, or that reads more than a few
  files, goes in a worker (`hal_sdk::worker`): reading many files, listing big folders,
  indexing, searching large data. Read files only when they changed (cache by size and
  modified time). See "Workers" above for when a worker pays and when it doesn't.
- Say what you care about with `hal_sdk::interests::subscribe(&[Interest::all(Topic::Threads),
  …])`, in `init`, or at the top of `render` when it follows what your views show (a thread
  per view: `Interest::threads(Topic::ThreadItems, [id])`; repeats cost nothing). Then your
  views render again only when a topic you listed changes or you handled something yourself,
  and you hear only those topics' host events (your processes and watched paths always). Each
  topic in the WIT (`enum topic`) lists the reads and events it covers; leave out one your
  render reads and the view goes stale. A debug build of the app logs such reads. Until you
  first call it, you get everything. When views show different threads (a conversation per
  pane), also call `interests::subscribe_view(view.id, &[…])` in each view's `render`, listing
  everything that view reads: it then renders only for its own thread, not when another
  streams.
- Pick where state outlives the plugin by how long it must last. `save_state` → `init` hands
  state over a clean hot reload only; a crashed plugin can't run it. `hal_sdk::session`
  (`get`/`set`, typed `load`/`save`) is host memory: it survives reloads and crashes but not
  quitting, so write as you go and read it back in `init` (drafts, selections, open tabs).
  `host::kv_get`/`kv_set` is saved to disk and survives restarts (settings); `host::kv_commit("saved:<id>")`
  sends that action once it's synced to disk (then check `host::kv_commit_result`; `None` for a
  commit made before a restart stays `None`, so commit again).
- A plugin with settings adds a section to Settings (⌘,) with `.settings(panel, title, icon)` in
  its manifest: that panel is drawn beside Settings' section list (it isn't offered to panes).
  `hal_sdk::open_settings(Some("<plugin-id>/<panel>"))` opens Settings at it. Follow it with
  `.setting(id, title, keywords)` for each setting in it, so Settings' search finds them;
  search opens the section with `highlighted_setting(view) == Some(id)` (draw headings with
  `settings_heading(label, highlighted)`). To group sections, put yours in another as one of its
  tabs: in `init`, `host::extend(&[settings_subsection(group, panel, title, icon, order)])`,
  where `group` is that section's qualified panel. Agent providers go in
  `SETTINGS_PROVIDERS` (Providers, next to Claude). Any section can be a group.
- A panel that should open over the app instead of in a pane (a picker, a dialog) is declared
  with `.window(name, title, WindowSize::Compact)` (⌘K-like: near the top, as tall as its
  content) or `WindowSize::Dialog` (large, with a title bar and ✕). The host draws the frame;
  don't draw your own card. `host::open("panel:<plugin-id>/<name>")` shows it, ⌘K lists it,
  Esc or a click outside closes it (`host::close_modal()` from code); pass props with
  `host::open_modal(panel, props)`. `host::open_fullscreen(panel, props)` instead gives the
  panel the whole window over the app dimmed nearly to black, with no frame (it draws
  everything, and handles clicks on its background itself); Esc still closes it. When a thread
  opens a window while the user is elsewhere, the app holds it behind a notification: give
  the props an optional `"about"` string (`{{"about": "Tab bar fix (3 files)"}}`) and the
  notification says what it shows.
  `host::open_blocking(panel, props)` is that for something the user must finish (onboarding,
  `hal.onboarding`): Esc doesn't close it, other modals wait, and only your own
  `host::close_modal()` does.
- To show a file full size (images, video, audio, PDFs), don't build a viewer: call
  `host::call_plugin("hal.preview", "show-at", &[index, path, path, …])` (or `"show"` with just
  the paths), which ← and → step through. Words before a path say what it is: `--title <t>`
  once for the set, `--caption <c>` for the path right after it (`--` ends them). `hal.preview`
  is the example of `open_fullscreen`.
- A panel shown while the user holds modifier keys (the shortcut helper, `hal.key-helper`):
  `host::set_modifier_hint(Some("<panel>"), delay_ms)` in `init`. The host mounts it at the
  bottom of the window after the delay, with the props `{{"modifiers": ["cmd", "shift"]}}`,
  and takes it away on release, any key or click; it draws its own card. To draw something in
  your own views while modifiers are held instead (the layout numbers its panes while ⌃ is),
  `host::watch_modifiers(Some("<token>"), delay_ms)` in `init`: you get `UiEvent::Timer(token)`
  when the hold starts, changes or ends, and read it with `host::held_modifiers()`.
- Tell the user something with `host::notify(&NotificationSpec {{ key, kind, level, title, body,
  open, actions, sticky }})`: a toast in the corner, and an entry in `host::notifications()`
  until it's withdrawn (`host::withdraw_notification(key)`), dismissed or clicked. A later one
  with the same key replaces it; `open` is the reference a click shows; `actions` are buttons,
  which (like a click) arrive as `UiEvent::NotificationActivated`. Warnings, errors and
  `sticky` ones stay; the rest fade. At most 20 per 10 s. `hal.notifications` draws the toasts
  (`host::set_toast_panel`) and sends the app's own (a thread needs you, or finished).
- Things on screen are named by references: `thread:<id>`, `file:<path>`, `terminal:<id>`,
  `panel:<plugin-id>/<panel>`, or your own kind (`<plugin-id>:…`); `hal_sdk::Ref` builds them.
  `host::open(ref, placement)` asks the layout to show one; `host::close(ref)` takes it away;
  `hal_sdk::shown(ref)` says whether it's on screen. A panel that shows a kind of reference
  declares it with `.viewer(kind, panel)` and reads it from `Ref::of(view)`.
  `host::publish_catalog` lists things a pane can show (one entry per open item). An entry
  `<kind>:new` ("New terminal") is a launcher: a new pane's picker and ⌘K both list it. Your
  viewer, asked to show it, starts the new thing and calls `hal.layouts`' `show-instead
  [launcher, new ref]` (`hal.terminal`, `hal.browser` and `hal.git-history` do this). If your
  viewer instead resolves the launcher in place from the view's workspace context, set
  `resolves_in_place: true` on that entry so paired computers offer it too. A pane
  you offer should have one, so it's in both lists. A command of yours with the same title
  shares its row in ⌘K: Enter runs the command (its keys show), ⌘Enter places the launcher.
  `host::views()`/`focused_view()` say what's on screen and where focus is (with
  `HostEvent::ViewsChanged`/`FocusChanged`). Pane tabs behind others and workspaces in
  other window tabs aren't on screen: `host::offscreen()` lists what they show (a layout
  reports it with `host::set_offscreen`), so count those too before closing something no
  view shows. `host::open_in_tab(ref)` adds a tab for it to the pane last used.
  The active thread may be one in another workspace: a panel that opens on a folder (git
  history, files, an issue tracker) goes by `hal_sdk::workspace::here()` instead, which
  reads what the layout says the workspace on screen is about (`host::current_workspace`,
  reported with `host::set_workspace_context`): the thread it shows, else its project.
  `host::click_modifiers()` says which modifiers the click you're handling had (⌥-click…).
  `host::user_input_age()` is how long ago the user clicked or pressed a key that moves
  about: a focus or active-thread change right after it was the user's, not an agent's.
  A panel mounted twice gets a view each (`view.id`): keep per-view state keyed by its
  slot (from `views()`), and give each its own input and list ids.
  Mount another panel inside yours with `mount(ref, slot_id, props)`. Every command appears in the ⌘K palette, and
  one with keys gets a keybinding: give anything the user can do by clicking a command too.
  A command whose action depends on state (on/off, Enter/Exit, the current theme) says so:
  `host::set_command_state(name, &CommandState {{ title, on }})`, in `init` and whenever it
  changes; ⌘K shows that title and ticks it while it's on. A command about what a pane of
  yours shows (Go to line, Find) should belong to your panes: `host::scope_commands(&[…])` in `init` makes its keys work only while
  one of your views has the keyboard, and win there over the same keys elsewhere.
  The user can rebind any command in Settings → Keybindings. A key your plugin handles itself
  (in an input's `intercept`) should be declared with `.key(name, title, &["enter"])` and read
  with `host::keys_for(name)` (re-read on `HostEvent::KeybindingsChanged`), so it's rebindable too.
- Never run the app (`cargo run`), and never kill or restart it or its processes: it's the
  app you're running in. A separate test instance you started yourself (above) is the
  exception.
- Only edit the plugin's own folder. User plugins live in `{user_dir}`.
- To see what a plugin is doing, print it: `eprintln!` (or `host::log`) lines go to its log,
  and `hal log <id>` reads them. So the loop is: edit, `hal build <id>`, do the thing (in the
  window, or with `hal click`, `hal keys`, `hal call`), then `hal log <id>`. Take debugging
  prints out again before you finish. For state rather than events, show it on screen and
  read it with `hal ui <id> --text`, or answer a `call` method (`hal call <id> debug`).

Building by hand, if `hal` isn't available (it compiles but doesn't load: the build runs once
the user clicks Load changes in Settings › Plugins, or at the next launch):
`{cargo} build --release --target wasm32-wasip2 --manifest-path <folder>/Cargo.toml --target-dir {user_target}`

## Merging an update

When the app updates a built-in the user has customized, it merges the new version into their
copy by itself if that's clean and builds. Otherwise `hal status` shows the update as pending,
and the Plugins panel offers *Merge with agent*, which writes the merge into the copy and
opens a thread for it. In that thread:

- Conflict markers are diff3-style: `<<<<<<< ours` is the user's version, `||||||| original`
  the built-in they started from, `>>>>>>> theirs` the new built-in.
- Keep the user's changes and adopt the new version's fixes and API changes. Remove every
  marker, then `hal build` until it's clean.
- The message that opened the thread says where backups of both old versions are.
"#
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_mcp_server_is_told_its_thread() {
        let server = super::hal_mcp_server("t-1");
        assert_eq!(server.args, ["mcp"]);
        assert_eq!(server.env["HAL_THREAD"], "t-1");
        // `hal`, or `hal.exe` on Windows.
        assert_eq!(std::path::Path::new(&server.command).file_stem(), Some("hal".as_ref()));
    }

    #[test]
    fn only_the_newest_plan_is_latest() {
        let first = super::PLANNED.fetch_add(1, super::Ordering::Relaxed) + 1;
        assert!(super::is_latest(first));
        super::PLANNED.fetch_add(1, super::Ordering::Relaxed);
        assert!(!super::is_latest(first));
    }

    #[test]
    fn a_plan_writes_its_skills_and_removes_only_dropped_plugin_ones() {
        let dir = std::env::temp_dir().join(format!("hal-skill-plan-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let plan = |skills: &[&str]| super::Plan {
            dir: dir.clone(),
            manifest: "{}".into(),
            skill: "ui".into(),
            plugin_skills: skills.iter().map(|n| ((*n).to_owned(), format!("{n}!"))).collect(),
        };
        plan(&["one", "two"]).apply();
        assert_eq!(std::fs::read_to_string(dir.join(".claude-plugin/plugin.json")).unwrap(), "{}");
        assert_eq!(std::fs::read_to_string(dir.join("skills/ui-plugins/SKILL.md")).unwrap(), "ui");
        assert_eq!(std::fs::read_to_string(dir.join("skills/two/SKILL.md")).unwrap(), "two!");
        assert!(dir.join("skills/two").join(super::FROM_PLUGIN).exists());

        // A folder someone made by hand has no marker: it stays.
        std::fs::create_dir_all(dir.join("skills/mine")).unwrap();
        plan(&["one"]).apply();
        assert!(dir.join("skills/one/SKILL.md").exists());
        assert!(!dir.join("skills/two").exists());
        assert!(dir.join("skills/mine").exists());
        assert!(dir.join("skills/ui-plugins/SKILL.md").exists());

        drop(std::fs::remove_dir_all(&dir));
    }

    #[cfg(unix)]
    #[test]
    fn exposes_skills_under_dot_agents_symlink() {
        let dir = std::env::temp_dir().join(format!("hal-skill-link-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(dir.join("skills/ui-plugins")).unwrap();
        std::fs::write(dir.join("skills/ui-plugins/SKILL.md"), "hi").unwrap();

        super::ensure_agents_skills_link(&dir);
        let link = dir.join(".agents/skills");
        assert_eq!(std::fs::read_link(&link).unwrap(), std::path::Path::new("../skills"));
        assert_eq!(
            std::fs::read_to_string(dir.join(".agents/skills/ui-plugins/SKILL.md")).unwrap(),
            "hi"
        );
        // Idempotent on second call.
        super::ensure_agents_skills_link(&dir);
        assert_eq!(std::fs::read_link(&link).unwrap(), std::path::Path::new("../skills"));

        // Replaces a wrong-target or broken symlink.
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("../nonexistent", &link).unwrap();
        super::ensure_agents_skills_link(&dir);
        assert_eq!(std::fs::read_link(&link).unwrap(), std::path::Path::new("../skills"));

        // Replaces a stray regular directory.
        std::fs::remove_file(&link).unwrap();
        std::fs::create_dir_all(&link).unwrap();
        super::ensure_agents_skills_link(&dir);
        assert_eq!(std::fs::read_link(&link).unwrap(), std::path::Path::new("../skills"));

        drop(std::fs::remove_dir_all(&dir));
    }
}
