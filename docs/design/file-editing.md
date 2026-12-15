# File editing in the viewer: design (#696, #697; agreed with the user, 2026-12-14)

Status: approved by the user (2026-12-14) after one design challenge. Stage 1 is #696, stage 2
#697. Changes from draft 1 are listed at the end. On 2026-12-15 the user raised the size limit
from 50 MB to 500 MB, with the file read straight into the rope, and the line limit from 16 KiB
to 64 KiB (measured: frames stay near 6 ms; at 256 KiB some take 20 ms).

## Problem

Files open in the viewer (`hal.viewer`) from the Files pane, ⌘P, `hal open` and links in a
conversation. The viewer is read-only: to fix a typo in a config file or a note, the user has to
leave the app. We want basic editing in the same pane, with the viewer's syntax colours, line
numbers, soft wrap and Find kept.

Decided with the user:

- Our own editor in the host's `file-view` element, not `gpui-component` (it builds against
  our GPUI with a one-line patch, but brings ~190k lines, 44 crates, its own theme and keys,
  and ties GPUI upgrades to its releases).
- A rope (`ropey`) holds the text while editing.
- Mac only. Phone and remote views stay read-only, with no edit support planned.
- No auto-indent.
- Files are always editable (no edit mode), up to 500 MB.
- Closing the last tab of a file with unsaved changes asks: Save, Discard or Cancel.
- Unsaved text survives a restart in place. Quitting drops it, without asking.

## 1. The scenario

1. The user opens `config.toml` from the Files pane. It shows as today.
2. They click a line: the caret goes there. They type. Colours, line numbers, wrap and Find
   keep working on the edited text. ⌘Z / ⌘⇧Z undo and redo. The tab and the header show a dot
   for unsaved changes.
3. ⌘S saves. The dot goes away.
4. They close the tab. If no other tab shows the file and it has unsaved changes, a card asks:
   **Save**, **Discard** or **Cancel**.
5. An agent restarts the app in place after a merge. Opening the file shows its unsaved text
   and the dot.

A file is editable when it is 500 MB (524,288,000 bytes) or less, valid UTF-8, not binary, and
has no line longer than 64 KiB. Others show read-only with today's keys, and the header says
why ("Read-only: a line is longer than 64 KB"). Binary files keep today's notice.

What it must not do:

- Never write the file without ⌘S or **Save** (no autosave).
- Never overwrite a change made on disk that the user hasn't seen.
- Never lose unsaved text because a tab or pane closed, whatever closed it.
- Never make reading a file slower: until the user clicks into a file, it is read from disk
  exactly as today.

## 2. Host

### 2.1 Drafts (`src/textfiles/draft.rs`, new)

The text being edited is a **draft**, kept by the host per plugin and canonical path, not per
handle or view. Every handle and every view of that path (`a`, `a:12`, two panes) shows the
same draft. A draft is:

```rust
struct Draft {
    rope: Rope,
    state: u64,                 // id of the current text; each edit group gets a new one
    saved: Option<u64>,         // id of the text on disk; None when nothing matches it
    undo: Vec<Snapshot>,        // (rope clone, selection, state id); ropes share nodes
    redo: Vec<Snapshot>,
    disk: Stamp,                // what the draft was loaded from or last saved as
    seen: Option<Stamp>,        // a change on disk the user chose to keep their text over
    changed_on_disk: Option<Change>, // Changed | Deleted, until resolved
    saving: bool,
    error: Option<String>,
    line_ending: &'static str,  // the file's first line ending, "\n" if none
    indent: &'static str,       // "\t" if the first indented line starts with one, else 4 spaces
}
```

- **When it exists.** A draft loads, on a background thread, when a view of an editable file
  gets the keyboard (a click, or focus moving to it). It is dropped when it is clean and no
  view of it has the keyboard. A dirty draft stays until it is saved or discarded, whether or
  not any tab shows it. Keys typed before the load finishes are kept and applied after it (a
  few milliseconds for most files).
- **Loading** refuses a file over 500 MB from its size, then reads at most 500 MB + 1 byte
  straight into the rope (`Rope::from_reader`; the text is never held twice, so a draft takes
  about 1.14 times the file), checking UTF-8 as it goes, then the line length. A load that
  finishes after its draft was dropped, or after a newer load started, is thrown away.
- **Undo** keeps rope snapshots: a ropey clone shares its nodes, so a snapshot costs only what
  changed. Typing merges into one step until a pause of a second, a caret move, a different
  kind of edit, an IME composition ending, or a save. Up to 200 steps; the oldest go first.
  `dirty = Some(state) != saved`. Undo back to the saved text clears the dot; after the saved
  step is trimmed, nothing matches it until the next save.
- **Line endings.** Lines split on `\n` only (`ropey` configured for LF). A `\r` before it is
  part of the line ending: hidden, never split from the `\n` by a move or a delete, and kept on
  save. Enter inserts the file's line ending.

### 2.2 The view (`src/ui/file_view.rs`, split into a module)

Read-only drawing is unchanged. With a draft, lines come from the rope instead of the disk: an
enum `Source { Disk(Arc<TextFile>), Draft(DraftRef) }` with `line_count`, `block`, `changes`.

- **Caret and selection by column.** `Sel { anchor: Pos, head: Pos }`, `Pos { line, byte }`,
  moved by grapheme. x ↔ byte uses the monospace grid the view already uses, with tabs as the
  four spaces `expand_tabs` draws (`src/highlight.rs:607`), not tab stops. Up and down keep a
  goal column and walk wrapped rows with `walk_forward` / `walk_back`.
- **Typing and IME.** `FileView` implements `EntityInputHandler` with UTF-16 offsets into the
  document (ropey's conversions) and registers an `ElementInputHandler` while it has a draft,
  as `text_input.rs` does. Marked text is underlined; one composition is one undo step.
- **Drawing.** Selection as a background on byte ranges of each row, caret as a 2 px bar, no
  blink.
- **Two panes on one file** share one `FileView` as today (scroll, caret). Each pane's element
  hit-tests with the bounds it was painted at, not the last bounds any pane drew.
- **Mouse.** Click places the caret, drag selects, shift-click extends, double-click selects a
  word.
- **Copy and cut** take the whole selection from the rope (no 1 MB / 32 MB cut-off).
- **Keys.** The edit actions join the existing `file-view-keys` table with an `edit-` prefix
  (`edit-left`, `edit-delete-back`, `edit-undo`…). With a draft, only `edit-` actions and
  `copy` apply; other keys without ⌘/⌃ go to the input handler. Defaults live in the host as
  today.

### 2.3 Colours and Find after an edit

- `FileHighlights` gets `invalidate_from(line)`: it drops cached blocks and saved parse states
  from that line's block down and bumps an epoch, so work started before the edit can't store
  its result. Blocks above the edit stay.
- With a draft, Find scans a rope clone on a background thread and keeps the `Find` shape.
  Each edit cancels the running scan and starts another after 150 ms. A remote view's Find
  still reads the disk, as today.
- A keystroke redraws the views of that draft only.

### 2.4 Changes on disk

While a draft exists, the host watches its path (the app's watcher). Each wake runs a check on
a background thread: `Stamp = (dev, inode, length, mtime in ns)` of the path, following
symlinks.

- Same stamp as `disk`: nothing (our own save, or a touch that changed nothing).
- Different, draft clean: reload in the background, keeping the caret line. Wakes are
  coalesced; a reload in progress is restarted, not queued.
- Different, draft dirty: `changed_on_disk = Changed` (or `Deleted`). The header shows a bar
  with **Reload** (drop my text, load the disk) and **Keep mine** (sets `seen` to that stamp;
  a later different stamp raises the bar again).
- Growth past 500 MB or invalid UTF-8 on a reload: a clean draft is dropped and the view goes
  read-only; a dirty draft is kept, with the bar.

### 2.5 Saving

`file-save` starts a save on a background thread; one at a time per draft (a second ⌘S while
saving saves again afterwards).

1. Resolve symlinks. A dangling symlink is refused ("the link points to a missing file").
2. The folder must exist (no `create_dir_all`, unlike `write_atomic`). A file without write
   permission is refused ("read-only file"), checked from its metadata without opening it.
3. Check the stamp. If it differs from `disk` and from `seen`, don't write: raise the bar.
4. Write beside the file, copy the file's permission bits onto it, rename over the target.
5. On success: `disk` = the new stamp, `saved` = the state id the save started from (typing
   during the save leaves the draft dirty), `seen` = none. On failure: the draft stays as it
   is and `error` says why. The draft is never discarded while a write runs.

The viewer's manifest declares "write-files". Built-ins get their shipped capabilities without
a prompt (`src/processes/grants.rs:198`), so there is none.

### 2.6 Closing with unsaved changes

Drafts outlive tabs (2.1), so closing never loses text. The card only lets the user decide at
the moment they close:

- The viewer publishes the paths with dirty drafts, and each one's `saving` / `error` state,
  on an SDK channel (`sdk::channels`). No WIT change.
- Layouts checks that channel in `close_tab` (every tab, not only a pane's last;
  `plugins/layouts/src/tiling/tabs.rs:89`) and in `request_close`, before it closes anything.
  It asks when the tab shows a `file:` reference whose path has a dirty draft and no other tab
  in any workspace shows that path.
- The card says "“config.toml” has unsaved changes." with **Cancel**, **Discard** and
  **Save**. It remembers the workspace, pane, tab and path it is about. Discard and Save use
  `call-plugin("hal.viewer", "discard" | "save", [path])`. After Save the card shows "Saving…"
  and closes the tab when the channel says the path is clean; on an error it shows the error and
  stays. Cancel always works.
- Closing a whole workspace, undo and redo don't ask. If they close the last tab of a dirty
  file, the viewer shows a toast: "config.toml has unsaved changes" with **Open**.

### 2.7 Restart in place

The restart handoff (`src/handoff.rs`, as `src/plugins/inputs.rs:70` does for inputs) carries
every dirty draft, shown or not: plugin, path, text, selection and `disk` stamp. The new field
defaults to empty for older builds. At start they go straight into the draft map, so the
viewer's channel and layouts' close check see them before anything renders. When the file is
opened, the draft is already there; if its stamp changed meanwhile, the bar shows. A draft
whose file no longer exists is written to `<data dir>/recovered/<name>` and a toast names it.
Undo history doesn't carry over.

### 2.8 WIT (additions only)

```wit
/// Let your file views of `handle` edit it (Mac only). Refused, with the reason, for files
/// that aren't editable (over 500 MB, binary, not UTF-8, a line over 64 KiB).
file-edit: func(handle: u32) -> result<_, string>;
/// The draft of file `handle`'s path, if there is one.
file-edit-state: func(handle: u32) -> option<file-edit-info>;
/// Save the draft (needs "write-files"). Returns once the save has started; the result
/// shows in `file-edit-state`.
file-save: func(handle: u32) -> result<_, string>;
/// `keep: false` drops the draft (also when the disk can't be read); `true` keeps the text
/// over the change on disk the bar shows.
file-edit-resolve: func(handle: u32, keep: bool);

enum disk-change { changed, deleted }

record file-edit-info {
    dirty: bool, saving: bool,
    changed-on-disk: option<disk-change>,
    error: option<string>,             // why the last load or save failed
}
```

Edit keys go through the existing `file-view-keys` (2.2). The plugin hears about changes
through the existing `file-changed(handle)`, sent when `file-edit-info` changes (not per
keystroke). The save and discard methods the layouts card calls take a path, because the
viewer maps paths to handles itself.

## 3. Viewer plugin (`plugins/viewer`)

- Calls `file-edit` after `file-open` for text files; shows the refusal in the header.
- `save` command (⌘S); `save` and `discard` `call-plugin` methods by path.
- Header: the unsaved dot, the "Changed on disk" bar, save errors.
- Publishes dirty paths on the SDK channel; shows the toast when the last tab of a dirty file
  closes without the card.
- Declares the `edit-` keys with `key-info` so Settings can rebind them.
- Markdown files: editing happens in source view; the preview stays read-only.

## 4. Remote and phone views

Unchanged. They read the disk: a remote mirror shows the saved file, read-only, with no caret.

## 5. Tests

Unit tests (host): draft loading limits (exactly 50 MB editable, one byte more not; a 16 KiB
line editable, one byte more not), stale load results dropped, undo/redo and the saved state
(save, undo, type: dirty; type during a save: dirty after it), merge breaks, CRLF moves and
deletes, lone CR, empty file, no final newline, mixed endings, paste, tab mapping on wrapped
rows, UTF-16 offsets with emoji and a composition after a tab, cut of a large selection, the
stamp check (same-size edit, delete, replace, our own save, Keep mine then another change),
save refusals (dangling link, missing folder, read-only file), save through a symlink, mode
kept, forced write and rename failures, the handoff with and without the new field and with a
deleted file.

Layouts (unit): the card on the last tab of a dirty file, not with another tab on it; Cancel,
Discard, Save, failed Save; closing one tab of several asks too.

In a test instance: typing, IME (Japanese) and the emoji picker; the bar when an agent edits a
dirty file; restart in place with unsaved text; a 50 MB file typed in at the top and the end,
measured before and after (frame time under 8 ms, idle CPU, peak memory).

## 6. Size and stages

Production code, estimated: drafts, undo and stamps ~450 lines, caret, keys and mouse ~450,
IME ~220, drawing ~150, colours and Find ~200, save ~150, disk changes ~150, handoff and
recovery ~150, WIT and plumbing ~80, viewer ~250, layouts card and checks ~200. About
**2,400–2,800 lines**, plus tests. The challenger estimated 3,000–4,000 for draft 1; draft 2
removes the per-view drafts, the append path, long-line slicing, the catalog field and a WIT
function.

1. Host: drafts, editing in `file-view`, save, disk changes, handoff, WIT.
2. Viewer and layouts: header, keys, channel, close card, toast (blocked by 1).

## Changes from draft 1 (challenge findings)

| Finding | Change |
|---|---|
| 1. Save from the close card can't report back | Viewer publishes draft state on an SDK channel; the card waits for it |
| 2. Close paths that skip the card | Drafts outlive tabs, so no path loses text; `close_tab` checks too; workspace close and undo show a toast |
| 3. Aliases, handles freed while dirty, shared geometry | Drafts per path, not per handle; hit tests use each element's own bounds |
| 4. Saved state by history index | Stable state ids; saves break merging; typing during a save stays dirty |
| 5. Same-size and deleted changes not seen; append guess | Own stamp check with inode and ns mtime; recheck before rename; no append path |
| 6. No permission prompt; `write_atomic` creates folders | Prompt promise removed; folder must exist; read-only files refused; mode kept |
| 7. Restart: deleted files, hidden drafts | Handoff carries every dirty draft by path; deleted files go to `recovered/` |
| 8. Long lines and the 1 MB copy cut-off | Lines over 16 KiB make a file read-only; copy and cut from the rope |
| 9. Tabs, IME, CRLF | Tabs as 4 spaces; document UTF-16 offsets; one undo step per composition; CRLF atomic |
| 10. Performance and memory | Drafts load on focus and drop when clean and unfocused; epochs; per-draft redraws; measured |
| 11. Trait, WIT, estimate | `Source` enum; keys in `file-view-keys`; channel instead of a catalog field; new estimate |
