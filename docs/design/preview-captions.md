# Preview captions: design (T-xob0, T-4t09, T-85cw) (agreed with the user, 2026-12-02)

Problem: when an agent shows pictures with `hal call preview show <png>…`, the user sees only
file names ("30c-a4c9-narrow-tabs-dark.png"): they can't tell what they're looking at or what
to check. Once the preview is closed it's gone, and the transcript row gives no clue it was
there or how to get it back. The held-window notification (user not in the thread) says
nothing about what's shown either.

## 1. The command

```
hal call preview show    [--title <t>] [--caption <c>] <path> [--caption <c>] <path> …
hal call preview show-at <n> [same as above]
```

- `--title` names the whole set (once; a second one is an error).
- `--caption` applies to the path right after it. A `--caption` with no path after it is an
  error. Paths without one have no caption.
- `--` ends options: everything after it is a path, even if it starts with `-`.
- Any other word starting with `--` is an error naming the options.
- Plain `show <path>…` and `show-at <n> <path>…` keep working exactly as before (other plugins
  call `show-at` with absolute paths; those never start with `--`).
- Example:
  `hal call preview show --title "Remote panels: tab bar fix" --caption "6 tabs, dark: check the overflow fade" a.png --caption "Empty pane, light" b.png`

## 2. One shared parser (`plugins/sdk/hal-call/src/lib.rs`)

Everyone who reads these words uses the same function: the preview plugin, the Mac
conversation plugin (via `hal_sdk::hal_call`), the host's phone conversion
(`src/remote/convert.rs`, new path dependency on `plugins/sdk/hal-call`), and the phone core
(`mobile/core`, already depends on it). Shape (names may be adjusted by the builder, but
keep it one function):

```rust
pub struct PreviewShow { pub title: Option<String>, pub files: Vec<PreviewFile>, pub start: usize }
pub struct PreviewFile { pub path: String, pub caption: Option<String> }
/// `method` is `show` or `show-at`; `args` the words after it. Paths come back as given
/// (relative ones are the caller's to resolve).
pub fn preview_show(method: &str, args: &[String]) -> Result<PreviewShow, String>;
/// Whether `hal call <given>` names the preview (`preview`, `hal.preview`).
pub fn is_preview(given: &str) -> bool;
```

Unit-test it well (flags in every position, `--`, errors, show-at index, JSON-number index
arriving as a word).

`describe()` (the row text shared by Mac and phones): a preview `show`/`show-at` reads
"Halicarnassus · Preview · show" with detail = the title, else the captions joined " · ",
else the file names.

## 3. The preview window (`plugins/preview/src/lib.rs`)

- Top bar: with a title, the title is the heading (with "2 of 3" beside it) and the subtitle
  becomes "a.png · /folder" (remote: "Image · On <computer>"). Without a title, as today.
- The current file's caption: a band under the picture, above the thumbnail strip, centered,
  `text_sm`, light on the dark backdrop, wrapping, at most 3 lines (`max_lines`), max width
  about 960. Nothing (no empty band) when it has no caption.
- Thumbnail tooltips: the caption, else the file name.
- Title and captions persist with the items (`persist!`), and `save_state`'s filtering of
  remote handles keeps captions aligned with the items it keeps.
- Reply nudge: when a `show`/`show-at` from the CLI (`caller.plugin` is None) has no title
  and no caption, the reply adds one line asking for `--title`/`--caption` next time.
- Held-window notification: the preview passes `{"about": "<title, else first caption> (<n>
  files)"}` (just the text when one file) as the props of `host::open_fullscreen`. The host's
  `src/plugins/held.rs` reads an optional string `about` from any held window's props and
  makes the body "<Plugin>: <about>. Click to go to the thread and see it."; without it, as
  today. Document `about` where `open_fullscreen` is documented for plugin authors
  (`src/plugins/skill.rs`). Generic: any plugin's window can say what it is.

## 4. The Mac transcript card (`plugins/conversation`)

A finished, successful `hal call preview show|show-at` tool item in a local thread draws as
its own card, lifted out of the folded tool group so it's always visible (like a message,
on the agent's side):

- Header: the preview icon and "Preview · <title>" (no title: "Preview · 3 files" or the file
  name for one).
- A wrapping row of thumbnails (about 160×110, `object_cover`, rounded, border, `code-bg`),
  each with its caption under it (`text_xs`, muted, the thumbnail's width, at most 2 lines).
  Files that aren't images get an icon tile with the file name, as the preview's strip does.
- Click a thumbnail: reopen that call's set exactly as the agent showed it (title and
  captions included) at that picture, via `host::call_plugin("hal.preview", "show-at",
  [ix, "--title", …, "--caption", …, path, …])` with paths absolute (resolved against the
  thread's cwd). Click the header: reopen at the call's start.
- Running, failed, or in a remote thread (paths aren't on this computer): the normal tool row.
- New code in its own file (`plugins/conversation/src/preview_card.rs`), with the smallest
  possible hooks in `lib.rs`: other branches are editing `lib.rs`.

## 5. The phone

- Protocol (`crates/remote-proto`): `Tool.image_captions: Vec<String>`,
  `#[serde(default, skip_serializing_if = "Vec::is_empty")]`, the same length as
  `Tool.images` when not empty, "" for a picture without one. Additive: older phones ignore
  it, older Macs don't send it. Add a round-trip test like its neighbours.
- `src/remote/convert.rs` `tool_images` uses the shared parser and carries (path, caption)
  pairs, filtered together by `Images::file`, so captions stay aligned.
- Phone core (`mobile/core/src/views.rs`): the tool view carries the captions, and a preview
  card view (title from the tool's input via the shared parser; the images with their
  captions) for a successful preview show call.
- Android (Compose) and iOS (SwiftUI): the same card as the Mac (title, thumbnails, captions;
  tap opens that call's set in the full-screen gallery at that picture), and the gallery
  shows the current picture's caption (and title), wherever it was opened from.
- `mobile/core/fake-host` shows a captioned preview call, so screenshots exercise it.

## 6. Docs

- The preview plugin's `SKILL` text (that's the `halicarnassus:preview` skill): always pass
  `--title` and a `--caption` per picture saying what changed and what to look at.
- `AGENTS.md`, "Show visible changes before merging them": the same, with an example.
