# GPUI performance in Halicarnassus

Read this when a change touches rendering, `notify`, `refresh`, timers, animations, the render
epoch or host-event broadcasts. Halicarnassus should idle near 0% CPU and redraw only what
changed. A mistake here doesn't fail a test. It shows up as input lag on someone's big
display, so the review has to catch it.

## Why it matters: input waits behind frames

Input and drawing share the main thread. A key press is handled between frames, so while the
window is busy drawing, clicks and keys queue behind it. At 120 Hz a frame has 8.3 ms, and a
5K display (2560×1440 points) shows more of everything, so every frame costs more than on a
laptop screen. Once frames take most of that budget, the app feels laggy or seems to ignore
input. That happened in November 2026, when the pulsing activity dot rebuilt the whole window
on every display refresh (see `docs/history/2026-11-24.md`).

## How a GPUI frame works

1. **Something invalidates the window:** `cx.notify()` on an entity, `window.refresh()` or
   `cx.refresh_windows()`, a next-frame callback (`on_next_frame`,
   `request_animation_frame`) or a scene animation.
2. **On the next display-link tick** (at the display's refresh rate), GPUI draws:
   - **Render:** `render()` runs for every dirty view, and for every uncached view under a
     view that renders.
   - **Layout:** the element tree is laid out (taffy).
   - **Prepaint and paint:** hitboxes, then the scene.
   - **Present:** the scene goes to the GPU.
3. **Cost:** the GPU side is cheap. Render, layout, prepaint and paint run on the main
   thread, and their cost grows with how much of the window is rebuilt.
4. **When nothing is invalidated, no frame is drawn.** A covered or minimized window gets no
   frames at all. Remember that when measuring.

## Rules

### No frame-rate rebuilds

- **Don't animate with `with_animation`, `request_animation_frame`, or an `on_next_frame` or
  timer loop that notifies every frame.** Each one rebuilds the view, and with uncached
  views the whole window, at the display's refresh rate for as long as it's on screen.
  - **must fix:** anything that keeps a view rebuilding while the app is otherwise idle
    (a spinner, a pulse, a progress shimmer).
- **Use a scene animation for motion:** `svg().with_timed_transformation(...)` (rotation,
  scale, translation, alpha) together with `.with_max_fps(..)`. GPUI moves the sprite and
  presents the scene it already has, without rendering anything. `ui::spinner()` is the
  example. Only SVG sprites support this. If something else has to move, ask whether it
  really needs to.
- **Update text that changes over time at the rate it shows.** A "Working for 12s" label
  changes once a second, so its timer fires once a second, not every frame.

### Invalidate as little as you can

- **`cx.notify()` dirties the entity and every view above it.** Notify the entity whose
  output changed, not a parent or the root.
- **`window.refresh()` and `cx.refresh_windows()` redraw everything and bypass view caches.**
  They're right for changes that really are global (the theme, the keymap, a plugin
  reloading). For one view's data they're a should-fix finding.
- **`observe_global::<G>(|_, cx| cx.notify())` re-renders every observer whenever `G` is
  set.** A global that changes often (per streamed chunk, per keystroke) shouldn't be
  observed this way by many views.
- **Batch bursts.** A stream of small changes should cost one invalidation per frame at most.
  `plugins::mod::items_changed` flushes thread-item changes after 16 ms rather than once per
  delta. Follow that pattern.

### Plugin views

- **How a plugin view redraws.** A plugin view's content is its plugin's node tree.
  - **On an epoch bump:** `registry::bump_epoch` (from an event a plugin handled, a
    host-event `broadcast`, app state changing) doesn't redraw anything by itself. Just
    before the next frame (`Root::epoch_moved`, `view::redraw_changed`), each view drawn in
    the last frame calls its plugin's `render` in WebAssembly again. Only views whose nodes
    changed are notified. When none did, no frame is drawn.
  - **Cached slots:** slots in a box the layout sizes (`view::fill`) are GPUI cached views.
    A pane that didn't change costs nothing in a frame where another pane did. The layout
    itself isn't cached, because of the nesting rule below.
- **What a view draws from outside its nodes must invalidate it itself.** The theme, glass
  (`backdrop-blur`), web pages (`webview-show`), drag and drop, scroll requests and plugin
  loads all refresh the window when they change. Anything new of this kind (a global read in
  `PluginView::build`, a registry lookup, a thread-local) needs the same, or cached views
  show it stale.
  - **must fix:** a new input to `build` with no invalidation.
- **Don't bump or broadcast for a change nothing draws.** Every bump still costs each
  on-screen plugin a `render` call. Every broadcast also calls every plugin's
  `on-host-event`. Never bump in a loop or per delta.
- **Only the plugins a change concerns render.** A plugin declares the topics it cares about
  (`host::subscribe`, see `plugins::interests`). `interests::bump` takes a `Change` (topics,
  maybe one thread, maybe the plugin that handled something), and a view skips `render` unless
  its plugin was concerned since it last rendered. A view can declare for itself
  (`host::subscribe-view`): it then goes by its own declaration, not its plugin's, so of
  several conversations only the one whose thread changed renders. `bump_epoch` is `Change::everything()`:
  fine for rare changes, but a change that can come often (per chunk, per keystroke, per
  timer) should say what it is. Host events go only to plugins that listed their topic.
  - **should fix:** a frequent bump with `bump_epoch` where the topic is known, or a host
    read with no topic (`HostState::reads`) whose result changes without an event.
  - **must fix:** a new host read in a topic's area without `reads(...)`, a new broadcast
    host event missing from `interests::event_change`, or a change to state a topic covers
    that doesn't bump that topic: declared plugins then show it stale.
  - `HAL_NO_INTERESTS=1` ignores declarations, to tell a missed interest from other bugs;
    `HAL_NO_VIEW_INTERESTS=1` ignores only views' own.
- **Where the time goes:** in a profile with threads working, about 40% of each frame was
  plugin `render` calls before views were cached. Interests (T-9iyr) skip the calls for
  plugins a change doesn't concern.
- **Telling whether caching caused a bug:** `HAL_NO_VIEW_CACHE=1` draws every view on
  every frame, as before caching. A bug that goes away with it is a missing invalidation.

### Cached views

- **`entity.cached(style)` or `AnyView::from(entity).cached(style)` reuses the view's last
  layout and paint** until the entity is notified (or the window refreshes). GPUI then skips
  that subtree's render, layout, prepaint and paint.
- **Don't cache a view whose children are cached.** Notifying a view marks every view
  above it dirty. When GPUI renders a dirty cached view again, it does so as a refresh, so
  every cached view inside it renders again too. Cache the leaves that change on their own
  (panes), not the containers around them (the layout).
- **A cached view needs a definite size from `style`.** It isn't measured from its content,
  so a view sized by its content can't be cached: it would collapse. `view::sized_in`
  decides this for slots, working down from the views mounted in a sized box (the
  window, a pane). A box is sized when:
  - it has a set width and height in px;
  - it fills a sized box;
  - it's a split's cell;
  - it grows along a sized flex box that stretches it across, with its minimum on that
    axis zeroed (`flex-1 min-h-0` in a column, as layouts put panes).

  A slot in a sized box is cached. The composer under a transcript and a pane's header are
  sized by their content and stay uncached.
- **Everything a cached view draws must notify it when it changes.** Reading a global,
  another entity, or app state in `render` without observing it gives stale output once the
  view is cached. When you cache a view, list what its render reads, and make sure each of
  those notifies the view.

### Work done during render

- **Render runs on every frame that rebuilds the view, so keep it cheap.**
  - Don't parse, read files, sort big collections, or format large strings in it.
  - Cache derived data keyed by its inputs, as the markdown and highlight caches do.
  - Clone `SharedString`s, not `String`s.
- **Virtualize long content.** Use `list` or `uniform_list` for anything with an unbounded
  number of rows (transcripts, file trees, logs), so only the visible rows are built.

### No disk work on the main thread, plugin calls included

- **A file read or write is quick until it isn't.** Just after the Mac wakes, its Endpoint
  Security checks can hold each file open for a long time. On 2026-11-24 the window froze
  for over a minute (T-y0yc) because every plugin call ended with a storage write, and
  Tasks re-read 200 issue files on every active-thread change.
  - **Plugin storage (`kv-set`) is saved by `plugins::kv_writer`** on its own thread,
    batched per plugin. Don't add a synchronous save back on a call path.
  - **A plugin that reads files from an event handler reads only what changed.** Cache by
    size and modified time, as Tasks' `store::load_all` does. One that lists folders or
    reads many files per event does it in a worker (`hal_sdk::worker`), as Tasks' `scan.rs`
    does: there it cut each refresh from 6–9 ms to 1–2 ms of main-thread time.
  - **should fix:** a plugin call that does I/O over many files, or compute measured over a
    few ms on a release build, on the main thread where a worker would cut it. Check that
    decoding the worker's answer doesn't cost as much as the work (see `project.md`, The
    plugin runtime), and go through `project.md`'s Asynchronous requests from
    plugins: an answer redraws the plugin, so one that can ask again from `render` loops
    at frame rate.
  - **must fix:** new host code that reads or writes files on the main thread per event,
    per render or per plugin call.

### Event loops

- **Effects and the app events they cause are handled in the same pass.** Two plugins
  that answer each other's events (one selects a thread, another reacts by selecting
  another) never let the main thread get back to its run loop.
  - **`plugins::storm` holds broadcasts past 500 in one pass for the next turn** and logs
    "host events in one pass, a loop?" with the events and the effects that kept them
    coming. A loop then costs CPU but leaves the window responsive. That log line is a
    bug to fix in whichever plugin answers its own echo.
  - **A plugin call over 50 ms is logged** ("a call for <event> took N ms") with the
    plugin's name. Look there first when the app stutters.

## Measuring

Measure before and after any change to rendering or invalidation, and put the numbers in the
history entry. Do it on a test instance (`HAL_DATA_DIR=/tmp/<name>`). Counting draws needs
`HAL_FLOAT=1`: its window floats in the screen's corner above other apps without taking
the keyboard, so it keeps drawing, but it sits over the user's work, so ask the user first
and keep it brief. A `HAL_BACKGROUND=1` window (behind everything) measures only what you
drive: input, or the frames `HAL_PUMP_FRAMES=1` plays before a screenshot. A covered window draws nothing and
would measure as perfect, and bringing a window to the front steals the user's keystrokes.
For a "before" on the same build, add `HAL_NO_VIEW_CACHE=1`.

- **Build the "before" first.** Editing while it builds leaks your changes into it. Once
  you've started, build the base from a clean copy (`git archive <base> | tar -x -C
  /tmp/<name>`, with its own `CARGO_TARGET_DIR`), and give it its own data dir: plugins
  rebuilt against a changed WIT won't load in the old host.
- **Measure with the panel you changed on screen,** and the ones it affects: a loop shows
  only while its view draws. The viewer once rendered itself 30 times a second for as long as
  a file was open, unnoticed until someone measured with one open.
- **Slow host calls:** `HAL_SLOW_CALLS=<ms>` on a release build logs every call into a plugin
  that takes longer than that. Look for `canonicalize`, `metadata`, git lookups, `fsync`,
  `remove_file` and thread joins inside `render`, `cx.update` or a host call: after the Mac
  wakes, its security checks can make each one slow.

- **Screenshots show what the window shows.** `hal screenshot` draws a normal frame, with
  unchanged views reused, so a view drawn stale shows up stale in it too.

- **Draws per second:** launch with `GPUI_MEASUREMENTS=1`. GPUI prints `frame duration: …` to
  stderr for every frame it draws. Count the lines over 10 seconds and look at their times.
  - With a thread working and nothing else changing, expect a few draws a second (timers,
    the cursor blink), not one per refresh.
- **Where the main thread goes:** run `sample <pid> 5 -file /tmp/s.txt` and compare the main
  thread's samples in the frame callback (`metal_frame`, `Window::draw`) with the idle wait
  (`mach_msg2_trap`).
  - Inside a frame, look at plugin `call_render`, `PluginView::build`, `compute_layouts`
    (taffy), and `prepaint_as_root` and `paint`.
  - This works on the installed app too. It's read-only.
- **Which plugin views render:** `HAL_TRACE_VIEWS=1` logs each plugin `render` call with its
  epoch ("render"), and each time GPUI draws a view rather than reusing it ("drawn").
- **Why there's work at all:** `HAL_TRACE_EPOCH=1` logs every render epoch with the line that
  bumped it, the plugin and host events delivered, and the effects that asked for a re-render.
  - An idle window should show a few epochs a second at most: timers that change what's
    shown (the Task Manager's once-a-second refresh, say).
  - A steady 30 a second is a loop: a plugin whose render asks for something that counts as a
    change, so it renders again. Two were found this way. Files asked for its project on
    every render, and Changes re-armed a 0 ms timer while it waited for permission to run git.
  - The fix is on whichever side is wrong. Either the effect shouldn't count as a change
    (`registry::rerenders`), or the plugin shouldn't ask again.
- **After a freeze:** the app samples itself when its main thread hasn't answered for 3 s
  (`stall`), into `~/Library/Logs/<app name>/stall-<time>.txt` (a test instance's go in
  `$HAL_DATA_DIR/logs/`). Read the main thread's stack there first: our code (a plugin
  call, a loop of effects) or a wait on the system (Metal, the window server). macOS's own
  hang reports, when it writes one, are in `/Library/Logs/DiagnosticReports/`.
  `HAL_STALL_AT=<secs>` stalls a test instance on purpose.
- **CPU and wake-ups:** `ps -o cputime= -p <pid>` before and after a minute idle, and
  `top -c d -l 2 -s 60 -pid <pid> -stats pid,cpu,idlew,csw` (the second sample). Without
  `-c d`, `top`'s IDLEW and CSW count from launch, not per interval.
- **Measuring moves timers.** `hal ui` and `hal screenshot` draw a frame, so a timer re-armed
  from `render` ticks once per call: don't poll with them while counting timers. A window
  that gets no frames (covered, the display asleep) stops those timers altogether; a panel
  that looks frozen then isn't a bug.

## What to report

- **must fix:** anything that redraws at frame rate while nothing changes, or blocks the main
  thread (see `project.md`, GPUI and the main thread).
- **should fix:**
  - an invalidation broader than the change (`refresh_windows` for one view's data, a
    `bump_epoch` for something not drawn, notifying a parent);
  - unbatched per-delta invalidation;
  - a cached view that reads state it isn't notified about;
  - expensive work in render that could be cached.
- **consider:** an uncached view with a definite size that changes rarely, which could be
  cached.
