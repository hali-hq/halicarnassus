# Plugin views on the phone

Status: design for T-7ig1 (plumbing), the base for T-f3mp (code blocks in conversations),
T-ex6p (panel catalog), T-egkd (interactive panels) and T-osl2 (send to phone). Decided with
the user on 2026-11-28.

## The idea

Plugins keep running on the Mac. A phone **mounts a view** of a plugin panel on the Mac, the
Mac calls the plugin's `render` as it does for a pane in its window, and instead of painting
the node tree it converts it to the remote protocol's own node schema and sends it. The phone's
shared core (`mobile/core`) folds the tree into a model that Compose and SwiftUI draw
natively. Taps come back as the handler's action and reach the plugin's `handle`.

- No WASM on the phone. iOS has no JIT, App Store guideline 2.5.2 forbids downloaded code,
  and nearly every host import reads Mac state anyway.
- Custom plugins (`user.*`, project plugins in `<repo>/.halicarnassus/plugins`) work like
  built-ins: the phone never sees their code, only what they draw. `hal build` redraws them
  on the phone too.
- Plugins draw a **phone layout on purpose**: `view-info` gets a form factor.
- One drawing primitive on the phone for vectors: diagrams, charts and icons are all vector
  scenes.

```mermaid
sequenceDiagram
    participant A as Phone app (Compose / SwiftUI)
    participant C as mobile/core
    participant R as Mac: src/remote
    participant V as Mac: remote views
    participant P as Plugin (WASM)
    A->>C: mount_view(reference, props, width)
    C->>R: MountView {view, show, props, width, form_factor}
    R->>V: mount (resolve reference, allocate view id)
    V->>P: render(view-info)
    P-->>V: list<node> (+ set-vector-scene)
    V-->>C: Scene {key, scene} (new ones only), View {view, rev, nodes}
    C-->>A: take_changes(): views, scenes
    A->>C: view_action(view, action)
    C->>R: ViewAction {view, rev, action}
    R->>V: verify the action is in the tree, dispatch
    V->>P: handle(view-info, action)
    P->>V: request-render, effects
    V-->>C: View {view, rev+1, nodes}
```

## Scope of T-7ig1

In: the protocol, the Mac's windowless views, the WIT's form factor, the core model, the fake
host's fixtures, and enough node support for code-block renderers: `container`, `text`,
`markdown`, `icon`, `image` (files and `vector:` scenes), `spinner`, with `click` handlers,
vector hotspots and markdown `link` handlers.

Out (later issues), but in the schema from the start so the protocol needn't change:
`list` rows (`render-item`), `text-input`, `overlay`, `slot`, `split`, `terminal`,
`file-view`, `web-markdown` drawn as markdown, drag and drop, hover. Until their issue lands
the core turns them into `UiKind::Unsupported` and the apps draw a small placeholder.

## Protocol (`crates/remote-proto`)

All additions are new request kinds, events and optional fields, so `PROTOCOL` stays 2 (see
"Compatibility" in its docs). An older Mac answers the new requests with an error and the
phone falls back (code blocks draw as code).

### Requests

```rust
/// Mount a view of a plugin panel for this connection. `view` is the app's own handle,
/// unique on this connection (the core allocates it). Replies `Done`; the tree comes as
/// `Event::View`. Errors: unknown reference, a window panel, too many views (64).
MountView { view: u64, show: String /* reference, e.g. "panel:hal.diagrams/fence" */,
            props: String, width: f32, height: f32 /* 0: fits its content */,
            form_factor: FormFactor },
ResizeView { view: u64, width: f32, height: f32 },
UnmountView { view: u64 },
/// A handler fired on the phone. `rev`: the tree it was drawn from.
ViewAction { view: u64, rev: u64, action: String },
/// A built-in icon, as a vector scene (cached by the core for this Mac version).
Icon { name: String },   // reply: Response::Icon { scene: Option<VectorScene> }
```

`FormFactor` is `Desktop | Phone | Tablet` with `#[serde(other)] Unknown`. Sizes are in the
phone's dp, which the Mac treats as its px (a plugin's px are points on the Mac too).

### Events

```rust
/// The whole tree of a mounted view, when it changed. `rev` goes up by one each time.
View { view: u64, rev: u64, nodes: Vec<ViewNode> },
/// A vector scene a sent tree names (`image("vector:<name>")`), sent before the first tree
/// that names it and again when its version changes. Keyed per plugin.
Scene { plugin: String, name: String, version: u64, scene: VectorScene },
/// The view can't be shown any more: the plugin crashed, was removed, or the reference
/// stopped resolving. The app falls back (a code block draws as code).
ViewGone { view: u64, reason: String },
/// What the Mac's plugins offer the phone. Sent at the hello and when it changes.
Catalog(Catalog),
/// Effects of a phone action that belong on the phone (see "Where effects go").
CopyText { text: String },
```

`Catalog` holds `fences: Vec<FenceClaim { language, plugin, panel }>` now (what
`registry.fence_for` resolves, running plugins only, user plugins winning as on the Mac);
T-ex6p adds `panels`. Also sent in `Welcome` as an optional `catalog` field.

### Whole trees, not patches

The Mac sends a view's whole flat node list whenever `render` returns something different
(it already compares `tree.nodes == nodes` on the desktop; there is no node-level diff). The
core diffs if the apps need it. Code-block trees are a few dozen nodes. Measure a big panel
(Tasks) in T-ex6p before adding patches.

### The node schema

`ViewNode` mirrors WIT's `node` (`kind`, `id`, `style`, `children`, `on`, `tooltip`), with
`hover` dropped. It is **the protocol's own type**, converted from the WIT types on the Mac,
never the WIT types serialized as they are, so the WIT can grow without breaking phones.

- `NodeKind`, `Style`, `EventKind` and `Color` are serde enums with `#[serde(other)]
  Unknown`. Check with a test that `other` works with the tagging chosen (adjacently tagged,
  `{"t": "gap", "v": 8}`, for variants with data).
- Unknown styles are skipped; an unknown kind becomes `Unsupported` (its children are
  dropped with it).
- `image(path)` becomes an `ImageRef` through the connection's existing `convert::Images`
  allowlist (`file`, `f:<fnv>`), so the phone can only fetch files a tree it was sent names.
  `vector:<name>` stays as is and pairs with `Event::Scene`. `thumbnail:` and
  `scoped-image:` resolve to their file first.
- `web-markdown` nodes carry `images` (`ViewNode::images`, a list of `LinkedImage`s): the
  `http(s)` pictures their markdown and HTML show (`<img src>`, `![](…)`), as written, at
  most 64, each with a ref `w:<fnv of the URL>` from `convert::Images::web`. The Mac finds
  them with `ui::markdown::web_pictures`, which reads the text as `Document::for_web` does,
  only when the tree changes, skips text without `![` or `<img`, and is remembered for the
  last 256 texts (`Images::web_markdown`). A hash collision keeps the first URL's ref.
  Nothing is fetched then: when the phone asks for a `w:` ref
  (`Request::Image`), the Mac downloads it on the request's own thread with
  `remote_image::for_phone` (the same public-addresses-only agent, size limit, 4-at-a-time
  slots and on-disk cache as its own markdown) and answers once it's here, so only the
  picture that asked redraws. PNG, JPEG, GIF and WebP go as they are; SVG (review bots'
  badges) is drawn to a PNG at 3× (at most 2048 px a side, two at a time, refused past
  the 16 MB image limit; `Response::Image::scale`: pixels per dp, absent when 1), kept
  beside the download as `<hash of the SVG>.phone.png` and pruned with it. Refs are stable, so the phone's Coil cache keeps them; the Mac keeps the last 4096,
  like `f:` refs, for any paired phone, and a dropped one comes back the next time a
  tree names it. An older phone ignores `images` and shows alt text; an older Mac sends
  none, with the same result.
- Vector scenes mirror WIT's `vector-scene` (shapes, paints, hotspots, `fit`).

## The Mac side

### Remote views (new module, e.g. `src/remote/views.rs`)

A `RemoteViews` global, not a GPUI entity per view and no hidden window:

- `RemoteView { conn, handle, view_id, plugin, surface, reference, props, size,
  form_factor, generation, rendered_epoch, rev, last_nodes, scenes_sent }`.
- **Mount:** `registry::resolve_reference`, refuse window panels (as `build_slot` does),
  allocate `registry.next_view_id`, `interests::view_mounted`, render at once, send.
- **Render:** factor the window-free part of `PluginView::refresh` (the `registry::call` to
  `render` inside `with_read_check`, the skip check on generation, size and
  `interests::changed_since`, `check_tree`) into one function both use. The desktop path must
  behave as before.
- **Re-render:** observe the `RenderEpoch` global, as `Root` does, and walk only the remote
  views, at most once per frame, through the remote module's existing `arm_flush` batching.
  A plugin's new generation (hot swap) re-renders; a plugin that stops or goes sends
  `ViewGone`.
- **Unmount:** on `UnmountView`, on connection close and on device revocation, do what
  `forget_view` does for the desktop.
- **Lists of the window's views** (`views`, `focused-view`, `ViewsChanged`) don't include
  remote views. Fine for now; revisit with T-ex6p.

### Actions

The phone can only fire actions the Mac sent it. The handler for `ViewAction` checks:

- the view is this connection's;
- `action` is a handler action of a node in the current or previous tree (exact match), or a
  hotspot action in a scene that tree shows, or a markdown `link` handler's action followed
  by a URL that appears in that node's markdown.

Then it dispatches `UiEvent::Action` through `registry::dispatch` with the remote view's
`view-info`, as a click on the Mac would.

### Where effects go

Effects of a dispatch that came from a phone must not land on the Mac's screen. While a
remote view's dispatch runs, mark the origin. Then:

| Effect | From a phone action |
|---|---|
| `copy-to-clipboard` | `Event::CopyText` to that phone |
| `open` (a reference) | dropped for now (T-egkd: the phone opens it) |
| `request-render`, timers, storage, host calls | as usual |
| focus, open-modal, screenshot, window moves | dropped |
| `copy-image-to-clipboard` | dropped for now |

### Images, icons and secrets

- Image nodes reuse `convert::Images`. While in there, fix the gap the investigation found:
  `read_image` (`src/remote/mod.rs`) doesn't call `remote::is_secret`, contrary to the comment
  on `Images::file`. Check it there for every served file.
- `Request::Icon` converts the embedded 24×24 stroke SVG (`src/ui/icons.rs`) to a
  `VectorScene` once (resvg/usvg are already in the tree through GPUI) and caches it. The
  core caches by Mac version. Strokes and fills carry `Color::Token("current")` so the app
  tints them with the text color.

### The form factor in the WIT

`view-info` gets `form-factor: form-factor` (`enum form-factor { desktop, phone, tablet }`),
`desktop` for every view in the Mac's window. Add it to the SDK's `ViewInfo` and regenerate
`plugins/sdk/src/bindings.rs`. Document it in the `ui-plugins` skill: draw a phone layout
when it says `phone`; touch targets at least 44 px; nothing depends on hover or keys.

### Limits

64 mounted views per connection. A tree over 1 MiB or a scene over 4 MiB isn't sent: the view
gets `ViewGone` with the reason. Rendering stays on the main thread as on the desktop, so
remote views add the cost of one plugin `render` each, only when their interests changed.

## The core (`mobile/core`)

The core keeps mounted views, remounts them after a reconnect (as it reopens threads), and
turns the wire tree into a model the apps draw without knowing the protocol.

### API on `HalClient`

```rust
fn mount_view(&self, show: String, props: String, width: f32, height: f32) -> u64;
fn resize_view(&self, view: u64, width: f32, height: f32);
fn unmount_view(&self, view: u64);
fn view_action(&self, view: u64, action: String);
/// The app's colors for theme tokens (`accent`, `surface`, `text-muted`, …), 0xRRGGBBAA.
fn set_theme(&self, tokens: HashMap<String, u32>, dark: bool);
async fn icon(&self, name: String) -> Option<UiScene>;
```

The form factor is the core's (`Phone`, or `Tablet` once the apps say so). `Changes` gains
`views: Vec<ViewUpdate>`, `scenes: Vec<UiScene>`, `copy_text: Option<String>` and
`catalog: Option<Vec<FenceClaim>>`.

### Fences in transcripts

`MdBlock::Code` gains `fence: Option<String>`: the reference to mount (`panel:<plugin>/<panel>`)
when the catalog claims its language and the block is closed. Props are
`{"lang": <language>, "source": <code>}`, as the Mac's markdown builds them. A new catalog
re-emits open transcripts. A block still streaming stays code, as on the Mac.

### The model

```rust
enum ViewUpdate { Tree(UiTree), Gone { view: u64, reason: String } }

struct UiTree { view: u64, rev: u64, root: u32, nodes: Vec<UiNode> }

struct UiNode {
    kind: UiKind,
    /// The plugin's id, else a stable position key: Compose/SwiftUI identity.
    key: String,
    style: UiStyle,
    children: Vec<u32>,
    /// What a tap, long press… fires: pass to `view_action`.
    on_tap: Option<String>,
    on_long_press: Option<String>,   // right-click
    tooltip: Option<String>,
}

enum UiKind {
    Container,
    Text { content: String, selectable: bool },
    Markdown { blocks: Vec<MdBlock>, link_action: Option<String> },
    Icon { name: String },            // drawn with the scene from `icon(name)`
    Image { image: String },          // an ImageRef: `image(..)` as for transcripts
    Vector { scene: String },         // a UiScene key
    Spinner,
    Unsupported { what: String },
}
```

`UiStyle` is the node's style list **folded** (later wins), with text styles **inherited**
down the tree and colors resolved through the app's token table, so the apps never track
cascade or tokens:

- layout: `direction` (row, column, none), `wrap`, `grow`, `shrink`, `gap`, `align_items`,
  `justify`, `align_self`;
- size: `width`, `height`, `min_*`, `max_*` (`UiLength`: points, fraction, auto), and
  `aspect_ratio`;
- spacing and position: `padding`, `margin` (`UiSides`), `position` (relative or absolute,
  with insets);
- overflow: `overflow_hidden`, `scroll` (none, y, x);
- look: `background` (color or gradient), `border` (`UiSides` and a color), `radius`,
  `shadow`, `opacity`, `object_cover`, `pan_zoom`;
- `text`: `UiText { color, size, weight, mono, italic, line_height, truncate, align, nowrap,
  underline, strikethrough }`, inherited and resolved;
- `font-family`, `cursor`, `window-drag` and `halo` are dropped.

`UiScene { key, width, height, fit, shapes }` mirrors the wire scene, with colors resolved;
`key` is `<plugin>/<name>@<version>`. The core drops scenes no mounted view names.

Unknown token: the core logs it once and uses the text color (or transparent for
backgrounds). Neon's spec (T-f3mp) decides the phone's token table; the core only applies it.

## The fake host

`mobile/core/fake-host` serves:

- the catalog: `mermaid` and `vega-lite` claimed by `panel:hal.diagrams/fence`;
- a transcript with a mermaid block, a vega-lite block, a block it can't draw, and one still
  streaming;
- fence trees shaped like `hal.diagrams`' (header with a title, icons and a copy action, the
  vector scene with a hotspot, and the error card), with `Copied` shown after the copy action
  for two seconds and a `CopyText` event;
- a `panel:fake/kitchen-sink` view using every style and kind in the schema, for the
  interpreters;
- icons for the names those trees use.

## Order of work (T-7ig1)

1. **Milestone 1, committed early:** protocol types with serde round-trip and
   unknown-variant tests; the core model, `HalClient` API and `Changes`, with tests of folding,
   inheritance, token resolution and fence tagging; the fake host's fixtures. This unblocks the
   Compose work (T-f3mp) against the fake host.
2. **Milestone 2:** the Mac's remote views, render and re-render, conversion, scenes, icons,
   image refs, action checks, phone-origin effects, the `is_secret` fix, the WIT form factor.
   Host tests with a fake connection: mount, re-render on interest change, hot swap, `ViewGone`,
   a forged action refused, a copy routed to the phone.
3. **Milestone 3:** end to end on a test instance with the emulator app: a real `hal.diagrams`
   block in a real transcript reaches the phone's core. Review (`rust-review`), merge.

## Panels (T-ex6p)

The phone lists a project's plugin panels in a pane to the right of a conversation (drag the
conversation left), as tabs, and mounts the one picked. Only panels that say they have a phone
layout are listed; the rest are hidden. They draw in the phone's own theme.

### Opt-in

`surface-info` gets `form-factors: list<form-factor>`: the screens besides the Mac's window the
panel has a layout for. Empty (every panel today) means desktop only; `desktop` in the list
changes nothing. The SDK's builder takes `.on_phone("<panel>")` after `.panel(..)`. Layouts and
window panels are never offered, whatever they say.

A panel the Mac shouldn't offer at all sets `desktop: false` on `surface-info` (the SDK's
`.phone_only(..)`/`.phone_only_in(..)`; true for every other panel, T-jd8z): the Mac's catalog,
pane pickers, `host::surfaces()` and `hal panels` leave it out and `open(panel:…)` there refuses
it, while the phone lists it as before. A field rather than reading `desktop` in `form-factors`,
because an empty list already means the Mac and `[phone]` means both.

### The catalog

`Catalog.panels: Vec<PanelOffer { plugin, panel, title, project: Option<String> }>`, beside
`fences`, built in `views::catalog` from running plugins whose panel lists `phone`. Built only
when plugins change (`plugins_changed`), compared with the last one, and sent to full
connections when it differs, as the fences are.

- `project`: a **scoped** project plugin's repo (`PluginEntry::project_root`, the folder holding
  `.halicarnassus/plugins/`). None for built-in and user plugins, and also for a project plugin
  that asked to be app-wide (`manifest.app_wide`): the Mac serves those in every project
  (`PluginEntry::serves`), so the phone lists them everywhere too. Tasks is app-wide, so it
  shows in every project, and shows that project's issues.
- One entry per panel id: when a plugin id is loaded twice, the one `active` picks, as for
  fences. Sorted by title.

### Project context

`MountView` gains `project: Option<String>` (absent from older phones: none). The Mac accepts a
project only if it's one of the projects it last sent in `Event::Projects`
(`Remote::sent_projects`), and a scoped project plugin's panel only with its own project.

The view learns it through `view-info.project: option<string>`: the project folder a phone
mounted it for. Every view in the Mac's window has none, so desktop behaviour doesn't change;
a plugin that cares falls back to what it did before (Tasks: its pin, else the workspace). Tasks
takes `view.project` as its repo when set, ahead of its pin and the workspace.

### MountView

Accepts `panel:<plugin>/<panel>` references of the catalog's fences and panels, nothing else.
Catalog panels are looked up in the catalog the Mac last built (kept in `RemoteViews`), not
through `resolve_reference`: that one filters scoped plugins by the Mac's active thread, which
says nothing about what the phone shows.

### The core

- `Changes.catalog: Option<PhoneCatalog { fences, panels }>`, where a `PanelInfo` has `show`
  (the reference), `title`, `plugin` and `project`.
- `HalClient::panels_for(project) -> Vec<PanelInfo>`: the global panels and that project's own,
  in catalog order.
- `mount_view(show, props, width, height, project)`, `project` defaulting to none in Kotlin and
  Swift. A view remounts with the same project after a reconnect.

### The fake host

Its projects get two opted-in panels, `panel:fake/tasks` (a header, issues grouped by status,
tappable rows that open an issue and a Back row) and `panel:fake/notes` (a short static card),
plus `panel:fake/site-checks`, scoped to the `website` project, so per-project filtering shows.

After review: a scoped panel's project matches as on the Mac, by folder prefix
(`PanelOffer::serves`: a project inside the repo counts). A fence's view takes no project. When
the catalog changes, a mounted panel it no longer offers in the view's project goes with
`ViewGone`. Views mounted for a project the Mac removes go too.

### Views the Mac doesn't offer yet

After a restart in place the phone is back before the plugins load, so its mounts name panels
the catalog doesn't offer yet. The Mac answers those mounts `Done`, then sends
`ViewGone { not_offered: true }` (additive; error replies are only text). It sends the same
when a new catalog drops a mounted panel. Other refusals (a project it didn't send, the wrong
project, a window, too many views) stay error replies, and other endings (crash, too big, the
project removed) have `not_offered` false.

The core keeps a view gone as `not_offered` under its handle, without its tree, and tells the
app `ViewUpdate::Gone { waiting: true }`. The app keeps the handle and draws its fallback.
When a later `Catalog` (or a Welcome's) offers its `show` (a fence with no project, or a panel
in its project), the core mounts it again with the same props, project and latest size, and
the trees come as usual. Unmounting it forgets it. Any other `Gone` is final, as before.

Both sides decide what's offered with one rule, `Catalog::offers(show, project)` in the
protocol crate: a panel in a project it serves, or a code block's panel (no project) named as its
claim names it (`panel:<plugin>/<panel>`, the only form the phone mounts). So a code block's view
also goes as `not_offered` when its plugin stops, and comes back with it.

## Panel scopes (T-2o14)

A phone panel says where it belongs: the app, a project or a conversation (thread). The phone
places it by that, without knowing the plugin.

| Scope | Examples | On the phone | Mounted with |
|---|---|---|---|
| `app` | Token usage, Schedules | The drawer's Panels section, full screen | no project, no thread |
| `project` | Tasks, Files, Git history | A tab in the project's hub (the floating bottom bar, or its More sheet) | its project |
| `thread` | Changes, Agents, Background | The pane beside a conversation | its thread (and its project) |

The table first put project panels in the pane beside a conversation too; the Project Hub
(2026-11-29) moved them to tabs in the project's own screen, so the pane beside a
conversation holds only its thread's panels.
Later the same day the conversation (or a new thread being drafted) became a pane sliding
over its project's hub rather than a screen pushed on top: a swipe right shows the hub
(Tasks, Files…) with the conversation peeking at its edge, and the Projects drawer (Macs,
Needs input, app panels, projects) opens over both from the hub's menu or project name.

### The manifest

The WIT gets `enum panel-scope { app, project, thread }` and `surface-info.phone-scope:
panel-scope`, read only when `form-factors` lists `phone`. The SDK's
`.on_phone(panel)` stays and means `project`, so Tasks needs no change; `.on_phone_in(panel,
PanelScope::App)` picks another. `.panel(..)` sets `project`.

A **scoped** project plugin (not `app_wide`) runs for its own repo only, so an `app` panel of
one can't be app-wide: the Mac offers it as a `project` panel of that repo instead.

### The catalog

`PanelOffer.scope: PanelScope` (`App | Project | Thread`, `#[serde(other)] Unknown`), written
only when it isn't `project`, so an older Mac's offers read as `project`, which they are. An
older phone ignores the field and lists an app panel beside every conversation; the Mac
refuses its mounts there (they carry a project). The Android app is the only phone so far
and is built from this tree, so that's accepted.

`Catalog::offers(show, project, thread)`, one rule for both sides:

- `app`: no project and no thread;
- `project`: a project the panel serves, and no thread;
- `thread`: a thread; a project, when given, one the panel serves (a scoped plugin's thread
  panel needs one);
- `Unknown`: never (the phone doesn't know where it goes);
- a code block's panel: no project, no thread, as before.

A project panel without a project is no longer offered: it was, for an unscoped plugin's, which
nothing used. The mount check tells a refused scope apart from a panel the catalog doesn't
list: the first is an error reply ("“Tasks” is shown for a project."), the second stays
`ViewGone { not_offered }`, so remounting after a restart works for all three scopes.

### Thread context

`MountView.thread: Option<String>` (absent: none). The Mac accepts only a thread it sent this
phone (`Remote::sent_threads`), as it does projects, and tells the view the thread's own
project (a different project from the phone is refused; none is filled in). A view mounted for a thread goes
(`ViewGone`, not `not_offered`) when the Mac stops sending that thread. The plugin sees it as
`view-info.thread: option<string>`, none for every view in the Mac's window, so desktop
behaviour doesn't change. No plugin reads it yet; Changes, Agents and Background do in their
own issues.

### The core

- `PanelInfo.scope: PanelScope` (`App | Project | Thread`).
- `HalClient::app_panels()`: the drawer's, in catalog order.
- `HalClient::panels_for(project)`: the conversation pane's, its project's panels then its
  thread panels, each in catalog order (`Catalog::app_panels` and `Catalog::conversation_panels`
  in the protocol crate, so the phone and the fake host share them).
- `mount_view(show, props, width, height, project, thread)`, both defaulting to none: pass the
  project for project panels, the thread (and its project) for thread panels, neither for app
  panels. A view remounts with the same project and thread.

### The fake host

Adds `panel:fake/usage`, an app panel shaped like Token usage (a header with range pills, two
vector-scene charts, rows that open a detail with a back row), and `panel:fake/activity`, a
thread panel that shows the thread it was mounted for.

## Interactive panels (T-egkd)

Plugin panels on the phone become usable, not only readable: text inputs, menus and popovers,
lazy lists, splits, read-only terminals and files, a panel's commands, and what a tap may
start (a thread to open, a capability nobody can grant from the phone). Decided with the user
on 2026-11-29 (see T-egkd's comment); this section is the plumbing: protocol, Mac, core and
fake host. The Android drawing and the plugins' phone layouts build on it.

Everything is additive: new request kinds, events and optional fields. `PROTOCOL` stays 2. An
older Mac sends none of the new fields, so the core shows those nodes as it did
(`Unsupported`), and answers the new requests with an error.

### Text inputs

On the Mac a plugin's input holds its own text (`plugins::inputs`), keyed by plugin and input
id; `input-spec` has no value. A phone's view gets **its own** text per input, kept in the
remote view on the Mac, so the Mac's window and each phone edit separately.

- **The node:** `NodeKind::TextInput` gains `value: Option<String>` (what the Mac holds for
  this view; `None` from an older Mac, which takes no edits), `edit: u64` (the last phone edit
  the Mac applied, by the phone's sequence number) and `reset: u64` (how many times the plugin
  set the text itself). `max_lines > 1` is a multi-line input. `intercept` keys aren't sent.
- **Edits:** `Request::ViewInput { view, input, text, cursor, seq, reset, event }`, `event` one of
  `changed`, `submit`, `focus`, `blur`. The Mac checks the input is in the view's tree (or
  the one before), keeps `text` and `edit = seq`, and dispatches what the Mac's input sends:
  `input-changed`, `input-submit` or `input-focus`, with the view's `view-info`, from the
  phone. The app sends `changed` debounced (about 300 ms after typing stops) and `submit` at
  once; no per-keystroke round trips, and none of it redraws the Mac's window.
- **Resets win over late edits:** `reset` is the plugin's last reset the phone had seen. The
  Mac ignores the text of an edit whose `reset` is older than its own (a debounced edit made
  before the cleared tree arrived would undo the clear), but still delivers its event, with the
  Mac's text. So a second submit made before the cleared tree arrives reaches the plugin empty:
  the accepted trade-off.
- **The plugin's answer:** `set-input-text` and `replace-input-range` during a phone's
  dispatch change that view's text (not the Mac's input of the same id), bump `reset`, and
  send the view again. Chips, focus and selection effects are dropped there.
- **Who wins (the core):** while the field is focused the phone's own text wins over any tree.
  When the tree's `reset` moves past the last one the core saw, the plugin replaced the text
  (cleared after submit): that wins, focused or not. Unfocused, a tree whose `edit` is older
  than the phone's last edit keeps the phone's text (that edit is on its way); otherwise the
  tree's value. So "the edit was seen" is `edit >= seq`.
- After a reconnect the view is mounted afresh with empty inputs; the core sends each input's
  unsent or unacknowledged text again (`changed`) once the first tree names the input.

### Menus and popovers (`overlay`)

Nothing new on the wire: an `overlay` node's children are the menu, its parent is the anchor.
The core gives `UiKind::Overlay { anchor, dismiss, anchor_node }`: `dismiss` is the
`click-outside` action on the overlay or its only child (what the SDK's `overlay()` docs ask
for), fired when the sheet is swiped away or a tap lands outside the popover; `anchor_node`
the parent's index. Phones and the Fold's cover screen draw a bottom sheet; at 660 dp or wider
an anchored popover by `anchor` (below-left …).

### Lazy lists (`list`)

- **The node:** `NodeKind::List` gains `rows: bool`, true from a Mac that answers row requests.
  Its `items` are the row keys, as the WIT's `list-spec` has them: a row's content never
  changes under its key (plugins give a new key instead).
- **Rows:** `Request::ListRows { view, list, keys }` (at most 64 keys, each in the list now or
  in the tree before) replies `Done`; the rows come as `Event::ListRows { view, list, rows:
  [{key, nodes}] }`, each row a tree like a view's (root last), rendered by the plugin's
  `render-item` with the view's `view-info`. Events stay under `MAX_TREE_BYTES` (split over
  several, a row bigger than that alone arrives with no nodes). Their scenes come first, as
  for trees, and their actions may be fired. A new build of the plugin sends the rows the
  phone holds again.
- **The core** keeps rows by key per view and list, forgets keys a new tree's list dropped,
  and asks only for keys it doesn't hold and hasn't asked for:
  `HalClient::list_rows(view, list, start, count)` takes the range of rows on screen.
  `Changes::rows` brings the rows that arrived, folded like trees.

### Splits

The WIT's `split-spec` gains `titles: list<string>` (one per child; the SDK's `split()`
leaves it empty, `.pane_titles(..)` sets it), drawn only by the phone. `NodeKind::Split` gains
`titles`. The core: `UiKind::Split { id, horizontal, sizes, titles }`, a title per child (its
number when the plugin gave none). Compact widths show tabs; 660 dp and wider, side by side.
Dragging dividers isn't offered on the phone.

### Terminals and files (read only)

Sent as new kinds (an older phone reads them as `Unknown`, as it read `terminal` and
`file-view` before): `NodeKind::TerminalText { process }` and `NodeKind::FileText { file,
line_numbers }`. Their content isn't in the tree, so output and big files don't resend trees:

- `Request::TerminalScreen { view, process }` replies `Response::TerminalScreen { lines,
  cols, rows }`: the screen as text, emulated from the process's buffered output off the main
  thread. `Event::TerminalOutput { view, process }` says new output arrived; the Mac sends it
  once until the phone asks for the screen again, so the phone's fetching paces it.
- `Request::FileLines { view, file, start, count }` (count at most 500) replies
  `Response::FileLines { start, lines, total, done }`, read off the main thread from the
  plugin's open file (`file-open`), lines cut at 4 KiB.

Only processes and files a node of the view's tree names, as for images.

### Panel commands

Opt-in, as panels are: `command-info.form-factors: list<form-factor>` (empty, every command
so far: the Mac only); the SDK's `.command_on_phone("<name>")` after `.command(..)` adds
`phone`. Mac-only commands (opening a pane) stay off the phone that way.

`Event::ViewCommands { view, commands: [{name, title, on}] }`: the view's plugin's commands
marked for the phone, titled and ticked as ⌘K shows them (`set-command-state`), sent
after the first tree and whenever it changes. `Request::ViewCommand { view, command }` runs
one listed: `ui-event::command(name)` dispatched **with the view's `view-info`** (the Mac's
⌘K passes none), from the phone. The app shows them in the ⋮ sheet of the panels pane's tab
strip.

### Capabilities from a phone

A phone's dispatch (and the effects, commands and plugin calls it leads to) never asks for a
capability. Where a call would have asked (`grants::gate` with `ask`), it fails as declined:
"The user declined to let this plugin … from the phone: allow it on the Mac first", so older
plugins matching "declined" read it as a refusal. `host.capability` says `declined`. The phone
gets `Event::CapabilityRefused { view, plugin, capability, reason }` (one per plugin and
capability every few seconds at most); the core puts it in `Changes::refused` and the app
shows it on the panel. Capabilities already granted work as usual. Nothing waits on a prompt:
none is made. A timer or worker reply that fires later isn't the phone's and asks as usual.

### Opening from a phone

`open`, `open-in-tab`, `open-choosing` of a `thread:<id>` reference, and `select-thread`,
during a phone's dispatch send that phone `Event::OpenThread { thread }`; the core puts it in
`Changes::open_thread` and the app opens that conversation. Tasks' "start a thread" creates the
thread (`start-thread`) and then opens it, so the phone opens the new conversation. Other
references stay dropped; nothing opens on the Mac's screen.

### The core's API

```rust
fn view_input(&self, view: u64, input: String, text: String, cursor: u32, event: InputEvent);
fn list_rows(&self, view: u64, list: String, start: u32, count: u32);
fn view_commands(&self, view: u64) -> Vec<UiCommand>;
fn run_view_command(&self, view: u64, command: String);
async fn terminal_screen(&self, view: u64, process: String) -> Result<TerminalScreen, ClientError>;
async fn file_lines(&self, view: u64, file: u32, start: u64, count: u32) -> Result<FileLines, ClientError>;
```

`Changes` gains `rows: Vec<UiRows>`, `commands: Vec<UiCommands>`, `refused:
Vec<CapabilityNotice>`, `open_thread: Option<String>` and `terminals: Vec<TerminalChanged>`.
`UiKind` gains `TextInput`, `Overlay`, `LazyList` (not `List`, which Kotlin bindings can't
name), `Split`, `Terminal` and `FileView`.

### The fake host

`panel:fake/tracker`, a Tasks-like project panel: a split (list and detail, titled), a
filter `text-input` and a "new issue" one that submits, a lazy list of issues, a status
picker `overlay`, commands (`New issue`, `Refresh`, a toggle), a "Run checks" button that
needs a capability the fake Mac refuses, and "Start thread" that makes a thread and sends
`OpenThread`. `panel:fake/console` shows a terminal and a file.

## Panels in panels (T-dh55)

A plugin view that mounts another panel (`mount(ref, slot_id, props)`, a `slot` node) draws
that panel on the phone too, as the Mac's window does. The phone mounts it as a view of its
own, so it renders, re-renders and takes taps exactly like a top-level one.

```mermaid
sequenceDiagram
    participant A as Phone app
    participant C as mobile/core
    participant R as Mac: remote views
    R-->>C: View {parent, nodes: [.., Slot {id, show, props}]}
    C-->>A: UiKind::Slot {id, show, props, fit}
    A->>C: mount_slot(parent, id, show, props, width, height)
    C->>R: MountView {view, show, props, .., slot: {parent, id}}
    R->>R: parent's tree shows that slot? no cycle, not too deep?
    R-->>C: View {view, ..}: drawn in the slot's box
```

### Protocol

- `NodeKind::Slot` gains `props: Option<String>`. None from an older Mac: the core keeps
  drawing a placeholder there, since that Mac can't take the mount.
- `MountView` gains `slot: Option<SlotOf { parent, id }>` (absent from an older phone).
- A `MountView` with `form_factor: Desktop` is refused, top-level or in a slot: a phone's
  view never gets the Mac window's layout.

### The Mac

- The catalog isn't asked: the parent's current or previous tree, or a list row the phone
  was sent, must show slot `id` with that `show` and `props` (exact), so the phone can only
  mount what a plugin it may see mounts. The parent's project, thread and form factor are
  the child's, whatever the phone sends.
- **Phone layouts only:** the panel must have a phone layout (`form-factors` has `phone` or
  `tablet`), else "has no phone layout". A panel written for the Mac's window would get
  phone taps it doesn't expect. A panel meant only for other panels' slots declares
  `.phone_layout(panel)` in the SDK: WIT `panel-scope::nested`, so it has the phone form
  factor but `phone_panels` (the catalog) leaves it out. `hal.usage/card` stays Mac-only (it's
  a Settings card; the phone has its own Allowance panel), so a phone's slot refuses it.
- `panel:` references are looked up by the parent's project (`panel_for_project`), not the
  Mac's active thread, and phone-only panels count (T-jd8z). Other kinds go through
  `resolve_reference`. Window panels are refused, as `build_slot` does.
- **Cycles:** a panel whose plugin and surface any view around it shows is refused ("can't
  show inside itself"), and slots nest `MAX_SLOT_DEPTH` (4) deep at most. The Mac's own
  window has neither check.
- **Limits:** a child is a view like any other, so it counts against the 64.
- **Before the plugins load** (a restart in place, the phone back first): a slot whose panel
  isn't found yet is taken and waits (`pending`), drawing nothing. Every plugin change
  (`set_catalog`) wakes it. Once the registry is ready it's checked as above, then drawn,
  or ended with why.
- **Lifetime:** a child goes with its parent. Unmounted by the phone: silently (the phone
  drops it too). Ended by the Mac (catalog, project or thread gone, plugin failed): each
  child gets its own `ViewGone`, with the parent's `not_offered`. Children of a view whose
  trees (current and previous) stop showing their slot end for good.

### The core

`HalClient::mount_slot(parent, slot, show, props, width, height)`. `UiKind::Slot { id,
show, props, fit }`, `fit` being the plugin's `h_auto` (mount with height 0). The core
remounts a child after its parent (after a reconnect or when the catalog brings the parent
back), keeps it waiting while the parent waits, and unmounting the parent forgets its
children.

### The app

`PluginSlotNode` (`PluginSlot.kt`) mounts once the slot's box has a width, reports whole-dp
width (and height unless `fit`) with `resize_view`, draws the child's tree with
`PluginViewTree` (so taps go to the child's handle), and unmounts on dispose, including when
`show` or `props` change. A refused mount shows its reason in faint text.

### The fake host

The kitchen sink has a "Panels in slots" section: `panel:fake/card` fitting its content, the
same card in a 120 dp box (each counts its own taps), and a slot showing the kitchen sink
itself, which the fake Mac refuses as a cycle. Its older-Mac slot placeholder stays.

## Web links and phone views (GitHub pull requests)

For the GitHub pull request phone view: web pages a phone's tap opens, links a plugin shows
in its own phone panel, and what a plugin can see of the views phones mounted.

### Opening web pages

During a phone's dispatch, `open-url(url)` and `open`/`open-in-tab`/`open-choosing` of an
`http(s)://` reference send that phone `Event::OpenUrl { url, browser }` (additive: an
older phone ignores it). `open-url` sets `browser`: the plugin asked for the browser, as the
Mac's `open-url` opens it past any link claim (the pull request's "Open on GitHub"). `open`
of a link leaves it unset, so the phone follows its link offers, as the Mac's `open` does.

### Link offers

`link-info` gains `phone-panel: option<string>`, set with the SDK's
`.link_on_phone(pattern, panel)` after `.link(pattern, kind)`: one of the plugin's `app` or
`project` phone panels. The catalog gets `links: Vec<LinkOffer { pattern, plugin, panel,
origin }>` (left out when empty): every claim the Mac weighs in `link_reference`, in load
order, whether or not it names a phone panel, with its origin (`builtin`, `user`, else
`other`). `Catalog::link_for(url)` picks the claim as the Mac does (the first match, unless a
later user plugin's matches and the first is a built-in's), and `Catalog::link_panel(url)` its
panel when the catalog offers it for the app or a project; else the link goes to the browser,
as when the winning claim names none. The pattern matcher (`link_matches`,
`link_pattern_ok`) moved to the protocol crate, so both sides share it.

The phone mounts the panel full screen with props `{"link": "<url>"}`: an app panel with
no project, a project panel with the project on screen when the panel serves it, else the
first project the Mac sent that it serves (none: the browser). Thread panels aren't opened
for links. The Mac's mount check takes it as any catalog panel; props aren't checked for
top-level mounts.

The core: `HalClient::link_panel(url) -> Option<LinkPanel { panel, props }>`, and
`Changes::open_url: Option<OpenUrl { url, panel }>`, with `panel` resolved when the changes
are taken (none when `browser`).

### What a plugin sees of phone views

`host::views()` lists the Mac's window only. `phone-views: func() -> list<view-entry>` lists
the calling plugin's views phones have mounted (no other plugin's): `reference` as mounted
(`panel:<plugin>/<panel>`), `props` as mounted, `slot` `"phone"`, and `parent` the view whose
slot mounted it. It reads `Topic::Views`. `host-event::phone-views-changed` goes to that plugin
alone when one of its phone views is mounted or goes (unmounted, its connection closed, the
catalog stopped offering it, its project or thread removed, it failed): coalesced, delivered
after the change rather than inside the mount or render. The Mac keeps the list beside
`RemoteViews::views` (`listed`), because a view leaves that map while it renders. The PR
plugin uses it to stop following a pull request (`gh event listen`) once no phone shows it.

### The fake host

`panel:fake/notes` claims `https://example.com/notes/*` (`Catalog::links`), shows the link
it was opened for, and has two rows: one `open`s a note (`OpenUrl` without `browser`: the
phone opens Notes again for it), one `open-url`s it (`browser`).

