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

- **`registry::bump_epoch` re-renders every plugin view on screen.** Each one calls its
  plugin's `render` in WebAssembly, then rebuilds its elements. So does a host-event
  `broadcast`, which also calls every plugin's `on-host-event`.
  - Don't bump or broadcast for a change nothing draws.
  - Never bump in a loop or per delta.
- **Where the time goes:** in a profile of the app with threads working, about 40% of each
  frame was plugin `render` calls, and the rest was layout, prepaint and building elements.
  Both shrink only if fewer views rebuild.

### Cached views

- **`entity.cached(style)` or `AnyView::from(entity).cached(style)` reuses the view's last
  layout and paint** until the entity is notified (or the window refreshes). GPUI then skips
  that subtree's render, layout, prepaint and paint.
- **A cached view needs a definite size from `style`.** It isn't measured from its content,
  so a view that fits its content can't be cached.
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

## Measuring

Measure before and after any change to rendering or invalidation, and put the numbers in the
history entry. Do it on a test instance (`HAL_DATA_DIR=/tmp/<name>`), with its window **in
front**: a covered window draws nothing and would measure as perfect.

- **Draws per second:** launch with `ZED_MEASUREMENTS=1`. GPUI prints `frame duration: …` to
  stderr for every frame it draws. Count the lines over 10 seconds and look at their times.
  - With a thread working and nothing else changing, expect a few draws a second (timers,
    the cursor blink), not one per refresh.
- **Where the main thread goes:** run `sample <pid> 5 -file /tmp/s.txt` and compare the main
  thread's samples in the frame callback (`metal_frame`, `Window::draw`) with the idle wait
  (`mach_msg2_trap`).
  - Inside a frame, look at plugin `call_render`, `PluginView::build`, `compute_layouts`
    (taffy), and `prepaint_as_root` and `paint`.
  - This works on the installed app too. It's read-only.
- **Which plugin views render:** `HAL_TRACE_VIEWS=1` logs each plugin view render with its
  epoch.
- **CPU:** `top -l 3 -s 2 -pid <pid> -stats pid,cpu`. Use it as a quick cross-check, not as
  proof.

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
