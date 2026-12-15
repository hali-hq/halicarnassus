# Projects with extra folders

A project can list extra folders. Every thread in the project can read and edit them, as well
as its own folder. Use case: one product spread over several repositories, worked on together.

## Scenario

1. In Settings → Projects, the user picks a project (its folder is one of the repositories) and
   adds the other repositories under **Extra folders**.
2. A thread in that project starts in the project's folder, as now. Its agent also gets the
   extra folders, and its prompt lists them.
3. The Files pane's header menu lists each project's extra folders under it, so the pane can
   show one of them. Changes, git history, the terminal and `@` mentions stay on the thread's
   folder.
4. "New worktree" in the composer, in such a project, doesn't make a worktree. The first
   message carries a note: the user wants this work in a new worktree; the agent decides
   whether to make one, where, and in which repositories. (#690: maybe every project, later.)
5. A changed list reaches the next session a thread starts or resumes; a running session keeps
   its list.

Out of scope: git panes across repositories, worktrees made in several repositories, a
"workspace" project with no folder of its own, the phone showing the list, schedules (they keep
making real worktrees).

Design challenge (Codex, 2026-12-14) folded in: membership by project, not by path; additive
WIT functions instead of a changed record; the note only from the composer and the phone, not
from `move-to-new-worktree`; Antigravity resume; Local's two path checks; Codex keeping the
list across reloads; Files menu per project.

## Changes

**Saved settings (persisted format).** `ProjectSettings` (`src/settings.rs`) gets
`extra_folders: Vec<String>`, absolute paths, `#[serde(default, skip_serializing_if =
"Vec::is_empty")]`: older settings files load as before; an older build ignores the field.
`is_empty` counts it, so a project with only extra folders keeps its entry. Normalized on save:
trimmed, no blanks, no duplicates, not the project's own folder.

**WIT (additive).** `project-folders: func(path: string) -> list<string>` and
`set-project-folders: func(path: string, folders: list<string>) -> result<_, string>`. The
`project-settings` record doesn't change, so plugins built before it still link.
`set-project-settings` keeps the saved extra folders when it rebuilds the settings.

**Which project.** The thread's project is the group it is listed in
(`AppState::project_of`), so a thread in a worktree outside the repository, and its forks and
subthreads, get the list. A thread with no project gets none.

**Agent protocol (SDK JSON, not WIT).** `StartRequest` and the host's `StartConfig` / protocol
JSON get `dirs: Vec<String>`, empty by default; an older provider ignores it.

**Folders that are gone.** `Thread::prepare_folder` already checks the thread's folder off the
main thread before a session starts. It also takes the project's list and keeps the folders
that are directories. That one checked list fills `dirs` and the prompt.

**Providers.**
- Claude: one `--add-dir <dir>` per folder.
- Codex: the folders as `writableRoots` in the turn's `workspaceWrite` sandbox policy, kept in
  its session across plugin reloads and mode changes. (Plan stays read-only.)
- Antigravity: the folders in `additionalDirectories` for new, loaded and resumed sessions.
- Local: the folders count as inside in both its path checks (before and after links).

**Prompt.** One more `append_system_prompt` part: "This project also includes these folders:
…". Where a provider doesn't apply a new system prompt on resume, the folders it was given
still work; the agent may not be told about a change until a new session.

**Worktree note.** The composer (`plugins/composer/src/lib.rs`, where it now calls
`move-to-new-worktree`): when the thread's project has extra folders, it doesn't call it, and
sends the message with meta `hal.worktree-note` (queued or not: a fresh thread is idle); the
host adds the note, out of sight, to what the agent reads. The phone's new thread in a
worktree (`src/remote/mod.rs`) does the same in the host. The worktree menu
says "Agent decides" instead of "Create on send" there. Not for a lone slash command.
`move-to-new-worktree` and schedules are unchanged.

**Settings UI** (`plugins/settings/src/projects.rs`): an "Extra folders" section, one row per
folder with a remove button, and **Add folder…** (`pick-folder`, its token naming the project).

**Files pane** (`plugins/files/src/pane.rs`): the projects menu lists each project's extra
folders under it; picking one pins the pane there, as a project does.

## Failure paths to test

- An extra folder deleted or renamed: the session starts without it.
- Only extra folders saved for a project (no other setting): they stay after a restart.
- The project's own folder in the list, a duplicate, a blank entry: dropped on save.
- An older provider plugin: starts without the folders, as now.
- A thread in a worktree outside the repository folder: gets the project's folders.
- Worktree note: a schedule's run still makes a real worktree; a lone `/compact` goes as it is.
