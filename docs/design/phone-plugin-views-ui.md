# Plugin views on the phone: UI and interaction spec

Status: design for **T-f3mp** (Android Compose UI, `hal.diagrams` phone layout, and SwiftUI notes for T-rbdz), building on [`docs/design/phone-plugin-views.md`](phone-plugin-views.md) (T-7ig1).

## 1. Theme-token table (`set_theme`)

`HalClient::set_theme(tokens, dark)` resolves every plugin `Color::Token` and `Color::Faded` inside `mobile/core` before trees and scenes reach the UI layer.

### Encoding and lifecycle

- **Byte order:** `0xRRGGBBAA` (`u32`), matching desktop `src/ui/theme.rs` and `plugins/themes/src/lib.rs`. Android's `Color.toArgb()` is `0xAARRGGBB`, so Kotlin converts explicitly:
  ```kotlin
  fun Color.toRgbaUInt(): UInt {
      val argb = toArgb().toUInt()
      return ((argb and 0x00FFFFFFu) shl 8) or (argb shr 24)
  }
  ```
- **When sent:** `Hub` calls `set_theme(tokens, dark)` on every `Machine` at startup, whenever the user changes **Settings → Appearance → Theme**, whenever system dark/light mode changes while `HalThemeChoice.SYSTEM` is active, and on every newly created `Machine`.
- **`dark` flag:** `false` for Light (`HalColors.isLight == true`), `true` for Dark, OLED Black, and Glass.
- **Special `"current"` token (icons):** `Request::Icon` scenes carry `Color::Token("current")` so each `Icon` node tints the icon with its own inherited `UiText.color`. `"current"` is **not** in the global token map; it must stay distinct in `UiScene` paints (e.g. a `UiColor::Current` / `Option<u32>` sentinel — see [Core coordination notes](#7-core-coordination-notes)) and resolve at draw time to the `Icon` node's `style.text.color`.

### Complete token mapping (`0xRRGGBBAA`)

All 60 desktop tokens (`src/ui/theme.rs`, `plugins/themes/src/lib.rs`, `plugins/sdk/src/el.rs`) are populated so no built-in or custom plugin hits an unknown-token fallback.

#### Semantic UI and series tokens

| Token | Dark | Light | OLED Black | Glass | `HalColors` field |
|---|---|---|---|---|---|
| `app-bg` | `0x0e0e10ff` | `0xf6f1e4ff` | `0x000000ff` | `0x23252fff` | `appBg` |
| `sidebar-bg` | `0x131315ff` | `0xede6d6ff` | `0x000000ff` | `0x1e2029ff` | `sidebarBg` |
| `surface` | `0x18181bff` | `0xebe4d3ff` | `0x0b0b0cff` | `0xffffff0f` | `surface` |
| `surface-raised` | `0x1f1f23ff` | `0xe6deccff` | `0x151517ff` | `0x353845e6` | `surfaceRaised` |
| `surface-hover` | `0x26262bff` | `0xdfd6c2ff` | `0x1d1d20ff` | `0xffffff17` | `surfaceHover` |
| `code-bg` | `0x141417ff` | `0xf1ebddff` | `0x000000ff` | `0x00000021` | `codeBg` |
| `user-bubble` | `0x232328ff` | `0xeae2d0ff` | `0x161618ff` | `0xffffff14` | `userBubble` |
| `border` | `0x26262bff` | `0xdbd2bdff` | `0x1f1f23ff` | `0xffffff1c` | `border` |
| `border-strong` | `0x34343bff` | `0xcbc0a8ff` | `0x2e2e33ff` | `0xffffff29` | `borderStrong` |
| `divider` | `0x26262bff` | `0xdbd2bdff` | `0x1f1f23ff` | `0xffffff1c` | `border` (alias) |
| `text` | `0xe7e7eaff` | `0x2e2a22ff` | `0xe7e7eaff` | `0xf2f2f5ff` | `text` |
| `text-muted` | `0xa1a1aaff` | `0x5f584bff` | `0xa1a1aaff` | `0xc3c5cfff` | `textMuted` |
| `text-faint` | `0x6b6b76ff` | `0x8f8676ff` | `0x6b6b76ff` | `0x9699a8ff` | `textFaint` |
| `accent` | `0xd8bc8cff` | `0x8b6b3dff` | `0xd8bc8cff` | `0xdfc69aff` | `accent` |
| `accent-hover` | `0xe4cda5ff` | `0x765a32ff` | `0xe4cda5ff` | `0xebd6b2ff` | `accentHover` |
| `accent-soft` | `0xd8bc8c2a` | `0x8b6b3d24` | `0xd8bc8c2a` | `0xdfc69a33` | `accentSoft` |
| `selection` | `0xd8bc8c3d` | `0x8b6b3d33` | `0xd8bc8c3d` | `0xdfc69a4d` | `selection` |
| `success` | `0x4ade80ff` | `0x16a34aff` | `0x4ade80ff` | `0x4ade80ff` | `success` |
| `danger` | `0xf87171ff` | `0xdc2626ff` | `0xf87171ff` | `0xf87171ff` | `danger` |
| `danger-soft` | `0xf8717120` | `0xdc262614` | `0xf8717120` | `0xf8717120` | `dangerSoft` |
| `warning` | `0xfbbf24ff` | `0xb45309ff` | `0xfbbf24ff` | `0xfbbf24ff` | `warning` |
| `warning-soft` | `0xfbbf2418` | `0xf59e0b1f` | `0xfbbf2418` | `0xfbbf2418` | `warningSoft` |
| `info` | `0x7dd3fcff` | `0x0369a1ff` | `0x7dd3fcff` | `0x7dd3fcff` | `info` |
| `diff-add-bg` | `0x4ade8018` | `0x16a34a1c` | `0x4ade8018` | `0x4ade8018` | `diffAddBg` |
| `diff-del-bg` | `0xf8717118` | `0xdc26261c` | `0xf8717118` | `0xf8717118` | `diffDelBg` |
| `series-1` | `0x6ea8feff` | `0x2563ebff` | `0x6ea8feff` | `0x6ea8feff` | `series[0]` |
| `series-2` | `0xa3e635ff` | `0x65a30dff` | `0xa3e635ff` | `0xa3e635ff` | `series[1]` |
| `series-3` | `0xc084fcff` | `0x9333eaff` | `0xc084fcff` | `0xc084fcff` | `series[2]` |
| `series-4` | `0xfbbf24ff` | `0xd97706ff` | `0xfbbf24ff` | `0xfbbf24ff` | `series[3]` |
| `series-5` | `0x4ade80ff` | `0x16a34aff` | `0x4ade80ff` | `0x4ade80ff` | `series[4]` |
| `series-6` | `0xf472b6ff` | `0xdb2777ff` | `0xf472b6ff` | `0xf472b6ff` | `series[5]` |
| `series-7` | `0x2dd4bfff` | `0x0d9488ff` | `0x2dd4bfff` | `0x2dd4bfff` | `series[6]` |
| `series-8` | `0x94a3b8ff` | `0x64748bff` | `0x94a3b8ff` | `0x94a3b8ff` | `series[7]` |

#### Syntax and ANSI tokens

OLED Black and Glass inherit the Dark syntax/ANSI values (Glass overrides `ansi-0` to `0x00000047`).

| Token | Dark / OLED / Glass | Light |
|---|---|---|
| `syntax-comment` | `0x6f7280ff` | `0x8f8676ff` |
| `syntax-keyword` | `0xc099ffff` | `0x7c3aedff` |
| `syntax-operator` | `0x89ddffff` | `0x0369a1ff` |
| `syntax-string` | `0x9ece6aff` | `0x2e7d32ff` |
| `syntax-number` | `0xff9e64ff` | `0xc2410cff` |
| `syntax-constant` | `0xff9e64ff` | `0xc2410cff` |
| `syntax-function` | `0x82aaffff` | `0x1d4ed8ff` |
| `syntax-type` | `0x4fd6beff` | `0x0f766eff` |
| `syntax-tag` | `0xff757fff` | `0xbe123cff` |
| `syntax-attribute` | `0xffc777ff` | `0xa16207ff` |
| `syntax-variable` | `0xe0af68ff` | `0x9a3412ff` |
| `ansi-0` … `ansi-7` | `1f1f23ff` (`00000047` Glass), `f87171ff`, `4ade80ff`, `fbbf24ff`, `60a5faff`, `c084fcff`, `2dd4bfff`, `d4d4d8ff` | `2e2a22ff`, `c62828ff`, `2e7d32ff`, `9a6700ff`, `1d5fd0ff`, `8e3fc4ff`, `0f7b8aff`, `7d7566ff` |
| `ansi-8` … `ansi-15` | `6b6b76ff`, `fca5a5ff`, `86efacff`, `fde68aff`, `93c5fdff`, `d8b4feff`, `5eead4ff`, `fafafaff` | `5f584bff`, `e0453aff`, `3d9a46ff`, `b7791fff`, `3b82f6ff`, `a855f7ff`, `0891b2ff`, `48423aff` |

## 2. Mapping `UiStyle` and `UiNode` to Compose

### Units and the Text size setting

- **Layout, spacing, borders, radii, icons, and vector-box dimensions:** `1 px` from the Mac = `1.dp` in Compose. `mount_view` and `resize_view` report widths and heights in `dp`.
- **Text in UI nodes (`UiText.size`):** `1 px` = `1.sp`. Because `HalTheme` already multiplies `LocalDensity.fontScale` by `HalFontScale.scale` (Compact `0.80×` … XL `1.12×`), `.sp` automatically respects both Android's accessibility font scale and Halicarnassus's **Text size** setting with no extra multiplier.
  - Default inherited root text size (when a plugin doesn't set `text_size`): `14.sp` (matching Android's `labelMedium`/`bodySmall` tier rather than desktop's tighter `13px`).
  - Line height: `UiText.line_height` is a multiplier (`1.5` → `(size * 1.5f).sp`); when unset, default to `(size * 1.4f).sp`.
- **Text inside `VectorScene` (`VectorText`):** **Does not use `fontScale`.** Plugins lay out diagram boxes on the Mac using `host::measure_text` at exact scene units. Scaling vector text with `fontScale` would overflow boxes and collide with edges. Vector text converts scene units directly via `frame.unit * density.density` (pure `dp → px`), and users read small labels comfortably by tapping into the full-screen pinch-zoom viewer.

### Modifier order (box model, outside → inside)

Compose applies modifiers outer-to-inner; every `UiNode` builds its modifier chain in this fixed order so CSS/GPUI semantics hold:

1. **Parent flex participation:** `weight(grow, fill = true)` when inside a `Row`/`Column` and `grow > 0`; `align` / `alignByBaseline` for `align_self`.
2. **Margin:** `Modifier.padding(start, top, end, bottom)` from `style.margin`.
3. **Opacity:** `Modifier.graphicsLayer { alpha = opacity.coerceIn(0f, 1f) }` when `opacity < 1f` (affects shadow, border, background, and subtree as one layer).
4. **Shadow:** `Modifier.shadow(elevation = 8.dp, shape = shape, clip = false)` when `style.shadow` is true (matches GPUI `shadow_lg()`).
5. **Size constraints and dimensions (order matters!):**
   - First `min_w`/`max_w` and `min_h`/`max_h` (`widthIn` / `heightIn` for `Px`; fraction min/max via custom `layout` modifier when present).
   - Second explicit `w` / `h`:
     - `UiLength.Px(v)` → `width(v.dp)` / `height(v.dp)`
     - `UiLength.Fraction(f)` → `fillMaxWidth(f.coerceIn(0f, 1f))` / `fillMaxHeight(f.coerceIn(0f, 1f))`
     - `UiLength.Auto` → omitted (intrinsic size)
   - Third `aspect_ratio(r)`: `Modifier.aspectRatio(r)` when `r.isFinite() && r > 0f`.
   - *Why `max_w` precedes `fillMaxWidth`*: `hal.diagrams` emits `.w_full().max_w(max_w).aspect_ratio(w / h)`. Placing `widthIn(max = maxW)` **before** `fillMaxWidth()` clamps the incoming `maxWidth` first, then fills up to that cap, then `aspectRatio` derives the height. Reversing the two would let `fillMaxWidth()` tighten `minWidth` past `maxW` and ignore the cap.
6. **Clip:** `Modifier.clip(shape)` when `overflow_hidden` is true, or when `radius > 0` and the node has a background, border, image, or clickable ripple. `shape = RoundedCornerShape(radius.coerceAtLeast(0f).dp)` (values `>= 9999` map to `CircleShape` or `RoundedCornerShape(50)`).
7. **Background:**
   - Solid color: `Modifier.background(color, shape)`.
   - Linear gradient (`BgGradient`): `Modifier.drawBehind` converting CSS angle `θ` (`0°` = bottom→top, `90°` = left→right, `180°` = top→bottom) into start/end points along the box's projected half-diagonal:
     ```
     dx = sin(rad), dy = -cos(rad)
     halfLen = (|dx| * w + |dy| * h) / 2
     start = center - (dx, dy) * halfLen
     end   = center + (dx, dy) * halfLen
     ```
     Color stops use `startAt.coerceIn(0f, 1f)` and `endAt.coerceIn(0f, 1f)`. Non-finite values skip the gradient.
8. **Border:**
   - If all 4 sides are equal and `> 0`: `Modifier.border(width.dp, borderColor, shape)`.
   - If sides differ (e.g. `header`'s `border_b(1.)` or `not_drawn`'s `border_t(1.)`): `Modifier.drawWithContent` drawing crisp strokes along only the non-zero edges (inset by `w / 2` so 1 dp lines never clip).
   - Default `borderColor` when unset: theme `border`.
9. **Touch / interaction:** `combinedClickable` / `pointerInput` (see [Section 3](#3-touch-and-feedback)), inside clip so ripples stay rounded.
10. **Scroll:**
    - `scroll == Y`: `Modifier.verticalScroll(rememberScrollState())`
    - `scroll == X`: `Modifier.horizontalScroll(rememberScrollState())` (Compose's touch scroll is directional, so horizontal drag scrolls sideways while vertical drag naturally bubbles to the transcript `LazyColumn` — satisfying both `scroll-x` and `scroll-x-only`).
11. **Inner padding:** `Modifier.padding(start, top, end, bottom)` from `style.padding`.

### Flex layout and absolute positioning

| `UiStyle` property | Compose mapping |
|---|---|
| `direction = Row`, `wrap = false` | Single-line horizontal flex (`UiFlexRow`) |
| `direction = Column` or `None`, `wrap = false` | Single-line vertical flex (`UiFlexColumn`; `None` stacks block children vertically as in GPUI `div()`) |
| `direction = Row`, `wrap = true` | `FlowRow(horizontalArrangement, verticalArrangement)` with `gap.dp` on both axes |
| `direction = Column`, `wrap = true` | `FlowColumn(verticalArrangement, horizontalArrangement)` with `gap.dp` on both axes |
| `grow > 0` | Main-axis flex weight (`flex: grow 1 0`); takes proportional share of remaining space and may shrink below intrinsic size (`min_w_0`/`min_h_0`) |
| `shrink` (when `grow == 0`) | Handled by `UiFlexRow`/`UiFlexColumn` custom `Layout` pass: `shrink == 0` (`flex_none`) keeps intrinsic size; `shrink > 0` (default `1`) shrinks proportionally only when children exceed main-axis max constraint |
| `gap` | Spacing between adjacent flow children; preserved as a minimum gap even with `Justify.Between` / `Justify.Around` |
| `justify` | `Start`, `Center`, `End`, `Between` (edges flush, equal space between, `>= gap`), `Around` (equal space around each) |
| `align_items` | `Start`, `Center`, `End`, `Stretch` (remeasure/constrain cross-axis to container cross size), `Baseline` (first-baseline alignment in rows) |
| `align_self` | Overrides parent's `align_items` for that child (`ParentDataModifier`) |
| `position = Absolute` | Partitioned out of the flow children and placed in an enclosing `Box` / same `Layout` pass over the container's measured bounds using `top`, `right`, `bottom`, `left` insets (`dp`). When opposite edges are both set (`left` + `right` or `top` + `bottom`) and explicit size is `Auto`, the child stretches between them. Absolute children never consume `gap` or flex space. |

*Implementation note:* Writing a focused ~140-line `UiFlexLayout` (`Layout` composable with a small `FlexChildData` `ParentDataModifier` carrying `grow`, `shrink`, `alignSelf`, and `absoluteInsets`) handles `Row`, `Column`, `Stretch`, `shrink`, `gap + SpaceBetween`, and `Absolute` children in a single measure pass without `IntrinsicSize` crashes or extra wrapper `Box` nodes. `FlowRow`/`FlowColumn` handle `wrap = true`.

### Node kinds (`UiKind`)

| `UiKind` | Compose rendering |
|---|---|
| `Container` | `UiFlexLayout` / `FlowRow` / `FlowColumn` rendering `children` keyed by `child.key` |
| `Text { content, selectable }` | `Text` styled from inherited `UiText` (`color`, `size.sp`, `weight`, `mono` → `CodeFont`, `italic`, `line_height`, `align` → `Start`/`Center`/`End`, `underline`/`strikethrough`, `nowrap` → `softWrap = false`, `truncate` → `maxLines = 1, overflow = TextOverflow.Ellipsis`). Wrapped in `SelectionContainer` only when `selectable` is true (see [Section 3](#3-touch-and-feedback)). |
| `Markdown { blocks, link_action }` | Reuses `Markdown.kt` with a `LocalPluginLinkHandler`: `http(s)://` opens externally, image links open `LocalGallery`, and custom links (when `link_action != null`) fire `view_action(view, link_action + url)`. |
| `Icon { name }` | Fetches `UiScene` via `machine.icon(name)` (LRU-cached in memory per `Machine`), painted with `VectorSceneCanvas` tinted with `style.text.color`. Default size `16.dp` when `w`/`h` are `Auto`. |
| `Markdown` from `web-markdown` | The core reads its HTML as the Mac does (`mobile/core/src/markdown/html.rs`, html5ever): `<details>` is `MdBlock::Details` (a 44 dp row with a chevron and the summary, folded unless `open`, state in `rememberSaveable`); `<br>`, `<b>`, `<i>`, `<code>`, `<s>`, `<a href>` are breaks, styles and links; `<sub>`/`<sup>`/`<small>` are `MdSpan.small` (0.8 em); `<p>`, `<div>`, `<li>`, `<h1>`–`<h6>` start paragraphs and headings; comments and other tags go, their text stays. Web pictures are spans with an `MdPicture` (Mac ref, HTML `width`/`height`), loaded through `HalImage`: a paragraph of only pictures draws them at their size (or the HTML's, px as dp, divided by `HalImageFetcher.scale` for SVG the Mac drew at 3×) no wider than the line; among text, as `InlineTextContent` 1.2 em tall (or the HTML's width). Alt text shows while one loads, if it fails, or without a ref. Table cells with pictures draw them the same way (Renovate's linked age and confidence badges). A table wider than the line scrolls sideways in its card, with a fade at the right edge while there's more. `<pre>` is a code block, its white space kept. Tapping a picture follows its link, else opens the gallery. Transcripts and plain `markdown` keep HTML as text, as on the Mac. |
| `Image { image }` | Coil `AsyncImage` with `HalImage(image, LocalHostId.current)` and `ContentScale.Crop` (`object_cover`) or `ContentScale.Fit`. |
| `Vector { scene }` | Looks up `UiScene` in `Machine`'s scene map by key and paints it on Compose `Canvas` (`VectorSceneCanvas`). Supports hotspots and `pan_zoom` (or tap-to-expand when inline). |
| `Spinner` | `PulsingDot(color = HalTheme.colors.accent, size = 8.dp)` (honors Android's animator-duration scale). |
| `Slot { id, show, props, fit }` | `PluginSlotNode`: another panel, mounted as its own view (`mount_slot`, T-dh55) once the box has a width. Sized from the box's constraints (`BoxWithConstraints`), not its content: its max width, and its max height unless `fit` or the height is unbounded (a scrolling column), which mount at height 0 and `fillMaxWidth`; else `fillMaxSize`. Its tree draws with `PluginViewTree`, so taps go to its own handle. Loading: an 8 dp `PulsingDot` in a 48 dp box. Refused: the reason in `labelSmall` `textFaint`. |
| `Unsupported { what }` | Quiet muted placeholder pill (`surface` background, `1.dp` `border`, `textFaint` `labelSmall`: `"Update the app to show <what>"`), never crashing or blanking sibling nodes. |

### Vector scene painter (`Canvas`)

One `VectorSceneCanvas` composable draws both diagrams/charts and built-in icons, matching `src/plugins/vector.rs`:

1. **Frame transform:**
   - `VectorFit.Stretch`: `sx = boxW / scene.width`, `sy = boxH / scene.height`, `origin = (0, 0)`, `unit = density` (stroke widths, dashes, corner radii, circle radii, and text sizes stay in `dp` regardless of stretch).
   - `VectorFit.Contain`: `s = min(boxW / scene.width, boxH / scene.height)`, centered `origin = ((boxW - scene.width * s) / 2, (boxH - scene.height * s) / 2)`, `sx = sy = unit = s` (everything scales uniformly).
   - Non-finite or non-positive dimensions draw nothing.
2. **Shapes (in paint order, clipped to canvas bounds):**
   - `Path`: `moveTo`, `lineTo`, `cubicTo`, `close`. Closed paths fill then stroke (butt cap, miter join). Open paths stroke with round cap/join when solid, or butt cap with `PathEffect.dashPathEffect(floatArrayOf(on * unit, off * unit))` when dashed.
   - **Arrowheads (`path.arrow == true`):** Exact geometry from `src/plugins/vector.rs`: `length = 4.5 * w + 3 * density` (wait: in scene units `length = 4.5 * strokePx + 3 * unit`? Actually in `vector.rs`, `arrow_size(width)` takes already-scaled `width = stroke_width * unit` and returns `(4.5 * width + 3.0 * px_scale, 2.0 * width + 1.5 * px_scale)` — using `dp` pixels: `val pxPerDp = density; length = 4.5f * strokePx + 3f * pxPerDp; half = 2f * strokePx + 1.5f * pxPerDp`), pull the last segment back by `0.6 * length` along the end tangent so the rounded cap hides inside the filled triangle.
   - `Rect`: rounded rect with `r = (rect.radius * unit).coerceIn(0f, min(w, h) / 2f)`, fill then stroke.
   - `Circle`: centered at `map(x, y)` with radius `circle.radius * unit`, fill then stroke.
   - `Text`: drawn **after** all geometric shapes (in text-shape order), using Android `Canvas.nativeCanvas` + cached `android.graphics.Paint` (or Compose `TextMeasurer`). Lines split on `\n`, spaced by `1.25f * textSizePx`, block vertically centered on `map(x, y).y`, horizontally aligned `Start`/`Center`/`End` on `map(x, y).x`. Skip lines whose `textSizePx < 2f` or that fall outside clipped bounds.
     - *Font-metric safety:* Android's Roboto runs slightly wider than macOS SF Pro at some weights. When a diagram is in a tight box and a measured label overflows slightly, `Paint.textScaleX` can be gently nudged only if needed, or (if the core/plugin passes measured rooms later) shrunk to fit; for v1, `Paint.measureText` with `Typeface.DEFAULT` / `Typeface.MONOSPACE` and standard `FontWeight` keeps labels crisp and well-centered.
   - `Hotspot`: invisible at rest; highlighted with `accent` (`1.5.dp` stroke) + `accent.copy(alpha = 0.10f)` fill when pressed or when its tooltip callout is active.

## 3. Touch and feedback

Actions round-trip to the Mac over LAN (~10–20 ms) or Tailscale/cellular (~100–400 ms). Touch feedback must therefore be **local and immediate**.

### Tap and pressed state

- **Immediate visual press:** Any node with `on_tap != null` uses `Modifier.combinedClickable` with a Material ripple (`ripple(color = HalTheme.colors.accent)`) clipped to the node's corner radius, plus a subtle pressed background/scale response (`MutableInteractionSource.collectIsPressedAsState()`).
- **Immediate haptic:** `HalHaptics.click(view)` fires on tap release before the network request completes.
- **In-flight debounce / pending state:** When a tap dispatches `view_action(view, action)`, track `(tappedNodeKey, sentAtRev = tree.rev)` in the view's local Compose state:
  - Ignore rapid duplicate taps on the same node for 250 ms while `tree.rev == sentAtRev`.
  - If `tree.rev` hasn't advanced after 180 ms (slow Tailscale link), gently dim the tapped control to `0.6f` alpha until a new `rev` arrives or 2 s elapses. On fast LAN links (< 180 ms) this never flashes.

### Long press (right-click and tooltips)

| Node capabilities | Tap | Long press |
|---|---|---|
| `on_tap` only | Fires `on_tap` | Ignored (no accidental activation) |
| `on_long_press` (right-click) | Fires `on_tap` if set | `LONG_PRESS` haptic + fires `on_long_press` |
| `tooltip` (no `on_long_press`) | Fires `on_tap` if set | Light haptic + shows anchored tooltip bubble (`surfaceRaised`, `1.dp` `borderStrong`, `6.dp` radius, auto-dismisses on outside tap or after 2.5 s) |
| Both `on_long_press` and `tooltip` | Fires `on_tap` if set | `on_long_press` wins (it is an explicit plugin action) |

### Vector hotspots on touch

Desktop relies on hover for hotspots (`click` nodes in Mermaid, bar/point tooltips in Vega-Lite). On a touchscreen:

- **Hotspot with `action` (link or plugin action):**
  - Tap: flashes the `accent` highlight for 220 ms, fires `HalHaptics.click`, and dispatches: `http(s)://` opens via `LocalUriHandler`; other actions go to `view_action`.
  - Long press (when `tooltip` is non-empty): shows the tooltip callout above the hotspot without firing the action.
- **Hotspot with empty `action` and non-empty `tooltip` (Vega-Lite data marks):**
  - Tap: highlights the mark and pins a clean floating tooltip callout above it (clamped inside the card/screen). Tapping another mark moves the callout; tapping empty space or scrolling dismisses it.
- **Hit-testing:** Topmost hotspot wins (reverse shape order). On touch, expand hit-test radius by `6.dp` around small hotspots (such as scatter-plot dots) and pick the nearest centroid within the expanded box so tiny data points are genuinely tappable.

### Minimum touch targets

- Phone-aware plugins (`hal.diagrams`) size interactive controls to at least **`44.dp × 44.dp`** natively.
- For unadapted plugins that emit smaller interactive nodes (e.g. a desktop `24px` `icon_button`), the interpreter enforces a minimum `44.dp` touch target via `Modifier.minimumInteractiveComponentSize()` (or `sizeIn(minWidth = 44.dp, minHeight = 44.dp)` when the node is smaller and unconstrained) so nothing becomes untappable.

### Text selection interaction

`Transcript.kt` wraps `ItemBody.Assistant`'s `Markdown` inside `SelectionContainer`. Inside a mounted plugin view, wrap the tree root in `DisableSelection` so tapping buttons, long-pressing tooltips, or panning/zooming diagrams never summons Android's text-selection loupe. Individual `UiKind.Text(selectable = true)` nodes (like error-card source code) re-enable selection locally with `SelectionContainer`.

## 4. Code-block card in a transcript

### Lifecycle and states

```mermaid
flowchart TD
    A["MdBlock.Code arrives"] --> B{"block.fence != null?"}
    B -- "No (streaming, unclaimed, or older Mac)" --> C["Plain CodeBlock"]
    B -- "Yes (closed claimed fence)" --> D{"Cached UiTree or connected?"}
    D -- "Offline & no cache" --> E["Plain CodeBlock + 'Offline' note"]
    D -- "Connected, no cache yet" --> F["Loading card (reserved height)"]
    D -- "Cached UiTree exists" --> G["Render cached UiTree (remount quietly)"]
    F -- "ViewUpdate.Tree" --> H{"Plugin drew OK or error card"}
    G -- "ViewUpdate.Tree" --> H
    F -- "ViewUpdate.Gone" --> I["Fallback to plain CodeBlock"]
    H -- "ViewUpdate.Gone" --> I
    H -- "Tap diagram or expand pill" --> J["Full-screen VectorViewer"]
```

1. **Streaming (`block.fence == null`):** Renders as the existing `CodeBlock(block.code, label = block.language)`. Zero layout churn while tokens stream; switches once the closing fence arrives and the core tags `block.fence`.
2. **Loading (mounted, awaiting first `ViewUpdate.Tree`):**
   - Same visual frame as `CodeBlock`: `RoundedCornerShape(8.dp)`, `1.dp` `colors.border`, `colors.codeBg`.
   - Header: language label (`block.language`, `labelSmall`, `textFaint`) on the left, working local **Copy** button on the right (copies `block.code` immediately — no need to wait for the Mac).
   - Body: reserved height of **`180.dp`** (or the last measured height for this `(threadId, fenceKey)` if previously scrolled off-screen), centered `PulsingDot(size = 8.dp)`.
   - When the tree arrives, `Modifier.animateContentSize(tween(180))` transitions smoothly to the true height.
3. **Offline without cache:** If `machine.connection` is not `Connected` and no cached `UiTree` exists for this block, render the plain `CodeBlock` with a quiet bottom bar (`"Offline — showing source"`) instead of an infinite spinner. As soon as the connection returns, mount and transition to the diagram.
4. **Drawn (`ViewUpdate.Tree`):**
   - Renders `PluginViewTree` directly (no double border — the fence plugin draws its own card frame, matching desktop).
   - **Recycling and the 64-view Mac limit:** `ThreadViewModel` keeps an in-memory LRU cache (`fenceKey → (UiTree, measuredHeightDp)`) keyed by hash of `(fence, language, code)`. Each `FenceBlock` mounts on `DisposableEffect` when visible in the `LazyColumn` and unmounts on dispose, so off-screen blocks free their Mac view slots while scrolling back up shows the cached tree immediately with zero jump or loading flash.
   - **Width reporting:** Pass the card's actual measured width in `dp` (`onSizeChanged`, quantized to whole `dp` so sub-pixel jitters don't spam `resize_view`) to `mount_view` / `resize_view` with `height = 0f` (fit content). Wait until width > 0 before calling `mount_view` so the first Mac render already knows the exact phone width.
5. **Plugin error card (`hal.diagrams`'s `not_drawn`):**
   - Arrives as a normal `ViewUpdate.Tree` and draws through the same interpreter: header with language + Copy, horizontally scrollable monospace source (`selectable = true`), and bottom divider with `"Not drawn: <reason>"`.
6. **`ViewGone` or older Mac:**
   - Older Mac: `block.fence` is `null` → plain `CodeBlock`.
   - `ViewGone`: gracefully falls back to `CodeBlock(block.code, label = block.language)` (with a subtle muted footer line `"Diagram unavailable"` only if `reason` is non-empty, leaving the full source readable and copyable).

### Full-screen expansion with pinch-zoom and pan (`VectorViewer`)

Because `open-modal` is dropped for phone-origin actions, full-screen diagram inspection is native to the phone app — modeled on `Gallery.kt`'s `ImageViewer` and reusable for any `UiKind.Vector` scene:

- **How to enter:**
  - Tap anywhere on an inline `UiKind.Vector` (outside a hotspot), **or**
  - Tap a header button whose click action uses the reserved app-handled action `app:expand-vector:<scene name>` (`hal_sdk::expand_vector_action(name)`, handled locally by the phone app without going to the Mac), **or**
  - For plugins that draw an inline vector without an `app:expand-vector:` button in their header, tap the non-overlapping `Expand` footer row below the card (never overlaid on top of the drawing).
- **Canvas & theme:** Opens a full-screen edge-to-edge `Dialog` (`usePlatformDefaultWidth = false, decorFitsSystemWindows = false`) on **`colors.codeBg.compositeOver(colors.appBg)`** (not `Color.Black`, so Light mode's dark ink on cream parchment stays legible!).
- **Gestures (native, zero round-trips):**
  - **Pinch to zoom:** `1×` to `8×` around the two-finger centroid.
  - **Drag to pan:** One finger pans freely whenever `zoom > 1×` (and allows gentle recentering).
  - **Double-tap:** Zooms to `2.5×` centered on the tap point, or smoothly resets to `1×` fit if already zoomed.
  - **Single tap (outside a hotspot):** Toggles the floating top bar chrome.
  - **Crisp vectors:** The zoom/pan transform (`View` equivalent) is fed into `VectorSceneCanvas`'s `Frame` (not `graphicsLayer` bitmap scaling!), so text, strokes, and arrowheads stay razor-sharp at `8×`.
- **Top chrome (`safeDrawingPadding()`):**
  - Left: diagram title / language pill (e.g. `mermaid · flowchart`), translucent pill matching `menuBg`.
  - Right: **Fit / 100%** chip (visible only when `zoom > 1.05×` or panned), **Copy source** button (copies `block.code` locally, haptics + checkmark), and **Close** (`×`) circle button.
- **Back gesture:** Closes the viewer cleanly.

### Copy (`copy_text`)

- Plugin-driven Copy (header button inside a `UiTree`): dispatches `view_action` → Mac runs `host::copy_to_clipboard` → core delivers `Changes.copy_text` → `Machine` writes to Android `ClipboardManager` and triggers `HalHaptics.confirm`. The plugin's own timer turns the header button into a green checkmark (`Copied`) for 1.5 s; on Android < 13 (which has no system clipboard toast), `Machine` also emits a brief snackbar notice.
- Local Copy (loading card, fallback `CodeBlock`, and full-screen `VectorViewer`): copies `block.code` straight to `ClipboardManager` with zero latency.

## 5. `hal.diagrams` phone layout (`FormFactor::Phone`)

When `view.form_factor == FormFactor::Phone` (and `Tablet` keeps desktop-like proportions with touch targets), `plugins/diagrams/src/lib.rs` renders a phone-tailored fence card:

| Element | Desktop (`FormFactor::Desktop`) | Phone (`FormFactor::Phone`) |
|---|---|---|
| **Outer frame (`block`)** | `rounded(8.)`, `border(1.)`, `border-color("border")`, `bg("code-bg")`, `overflow_hidden()` | Same (matches Android `CodeBlock` 1:1) |
| **Header height & padding** | `pl(12.) pr(6.) py(2.)` (~29 px) | `min_h(44.) pl(12.) pr(4.)` |
| **Header title** | `text_xs()` (11 px), `text-faint` | `text_size(13.)`, `medium()`, `text-faint`, `truncate()`, `flex_1().min_w_0()` |
| **Header buttons** | 3 × `24×24` icon buttons: `maximize`, `copy-png`, `copy` | `44×44 px` `maximize` icon button (when drawn; uses `app:expand-vector:<scene name>` via `expand_vector_action`, handled locally by the phone's `VectorViewer`) + `44 px`-tall `copy` icon (`16px`) + `"Copy"` / `"Copied"` (`13px`, `px(10.)`), tinted `"success"` when copied. Drops `copy-png` (unsupported on remote clients). |
| **Diagram body padding** | `p(12.)` | `p(10.)` (maximizes drawing width on 360–412 dp screens) |
| **Max inline height** | `MAX_INLINE_HEIGHT = 800.`, `MIN_HEIGHT_SCALE = 0.75` | `PHONE_MAX_INLINE_HEIGHT = 380.`, `PHONE_MIN_HEIGHT_SCALE = 0.55` (keeps tall flowcharts readable without swallowing a full phone viewport; tap expands to full screen) |
| **Error card source** | `px(12.) py(8.)`, `mono`, `12.5px`, `line_height(1.5)`, `scroll_x_only` | `px(12.) py(10.)`, `mono`, `14px`, `line_height(1.5)`, `scroll_x_only` (matches Android `CodeBlock`) |
| **Error card footer** | `px(12.) py(6.)`, `11px`, `text-faint`, `"Not drawn: {why}"` | `px(12.) py(8.)`, `13px`, `text-muted`, `alert` (`14px`) + `"Not drawn: {why}"` |

## 6. Notes for SwiftUI (iOS, T-rbdz)

The iOS app consumes the same UniFFI `UiTree` / `UiNode` / `UiStyle` / `UiScene` types from `mobile/core`:

- **Theme tokens:** Pack `UIColor` resolved against `UITraitCollection` (or the app's `HalColors`) in sRGB to `0xRRGGBBAA` (`UInt32`) and call `setTheme(tokens:dark:)` on appearance change.
- **Flex layout:** Implement a `Layout`-protocol `UiFlexLayout` (iOS 16+) using `LayoutValueKey` for `grow`, `shrink`, `alignSelf`, and `absoluteInsets`. SwiftUI's `Layout` protocol makes `flex-wrap`, `shrink`, `justify`, `Stretch`, and absolute overlay placement straightforward in one type. Map `UiLength.fraction` via `.containerRelativeFrame` or parent-proposed size inside `UiFlexLayout`.
- **Per-side borders:** Use an `.overlay` with a `Canvas` or `Rectangle` edges (`.border` only draws uniform borders).
- **Typography & Dynamic Type:** Map `UiText.size` using `@ScaledMetric` (relative to `.body`) so iOS Dynamic Type and the app's text-size preference apply cleanly. Keep `VectorText` inside `Canvas` unscaled in scene units (matching Android).
- **Vector `Canvas` & full-screen viewer:** Draw `UiScene` inside SwiftUI `Canvas { ctx, size in … }` using `Path` (`move`, `addLine`, `addCurve`, `closeSubpath`), `StrokeStyle(lineWidth:lineCap:lineJoin:dash:)`, and `ctx.resolve(Text(...))` for labels. Use `.fullScreenCover` with `MagnifyGesture` + `DragGesture` (iOS 17+, within the app's iOS 18 minimum) updating the scene `Frame` directly so zoom stays vector-sharp.
- **Touch & haptics:** Custom `ButtonStyle` for immediate press feedback (`configuration.isPressed`), `.sensoryFeedback(.impact(flexibility: .soft), trigger:)` (iOS 17+, within the app's iOS 18 minimum) / `UIImpactFeedbackGenerator`, `.onLongPressGesture` for `on_long_press` / `.popover` tooltips, `.frame(minWidth: 44, minHeight: 44)` + `.contentShape(Rectangle())` for touch targets.
- **Clipboard:** Write `changes.copyText` to `UIPasteboard.general.string`. Unlike Android 13+, iOS shows no system banner on clipboard write, so show a brief subtle toast or rely on the plugin's `Copied` state.
- **Recycling & 64-view cap:** Mount in `.onAppear` / `.task` and unmount in `.onDisappear`, backed by an LRU `UiTree` cache in the thread's `@Observable` view model to keep `LazyVStack` scroll smooth.

## 7. Core coordination notes

Small details to align with T-7ig1 (`mobile/core`):

1. **Icon `"current"` color in `UiScene`:** `UiScene` paints need a way to preserve `Color::Token("current")` (e.g. `UiColor::Current` alongside `UiColor::Rgba(u32)`, or `Option<u32>` with a `current: bool` flag) so `Icon` nodes can tint their vector scene with the node's own inherited `UiText.color` without re-fetching per color.
2. **Fence props:** `MdBlock::Code` has `fence: Option<String>`. Including `fence_props: Option<String>` (or letting the app serialize `{"lang": language, "source": code}`) avoids duplicating JSON escaping across Kotlin and Swift; either works cleanly.

---

## 8. Panels pane (T-ex6p)

Whole plugin panels that opt in to the phone (`surface-info.form-factors` containing `phone` or `tablet`) live in a right-hand **Panels pane** attached to the open conversation, scoped to that conversation's project. Only opted-in panels appear; desktop-only panels are omitted rather than listed or squeezed.

### Gesture, layout modes, and conflict resolution

`PaneState` extends from a two-stop drawer (`[0, +drawerWidth]`) to a three-position model (`PaneSide`: `Drawer`, `Center`, `Panels`) with two responsive layout modes driven by `BoxWithConstraints`:

```mermaid
flowchart LR
    D["Drawer (left)\nMachinesDrawer"] <-->|"drag right / back"| C["Conversation (center)\nThreadScreen"]
    C <-->|"drag left / top-bar button"| P["Panels pane (right)\nProject panels + tabs"]
```

#### Compact / Phone mode (`maxWidth < 660.dp` — portrait phones, Fold cover screen)

- **Three-stop sliding sheet (`SlidingPane`):**
  - **Left underneath:** `MachinesDrawer`, width `min(maxWidth - 52.dp, 440.dp)`.
  - **Center on top:** `ThreadScreen` (full width), translating from `-panelsWidth` to `+drawerWidth`.
  - **Right underneath:** `PanelsPane`, width `min(maxWidth - 52.dp, 440.dp)` — symmetric to the drawer. On a 412 dp phone this gives **360 dp** of panel width; on a 360 dp Fold cover screen it gives **308 dp**, leaving a **52 dp** peeking strip of the conversation on the left with the same `0.45` scrim, `14.dp` soft edge shadow, and tap/drag-right-to-return affordance.
- **No cross-over in one drag:** A gesture starting from `Drawer` (`offset > 0`) clamps at `0` (`Center`) and never shoots straight into `Panels`; likewise a gesture starting from `Panels` (`offset < 0`) clamps at `0`. Only a drag starting at `Center` commits either right (`Drawer`) or left (`Panels`, when a thread is open). When `NoThreadPane` is shown (`canOpenPanels = false`), left drags clamp at `0`.
- **Horizontal scroller conflicts (`NestedScrollConnection`):**
  - Inside the conversation (`CodeBlock`, markdown `Table`, `UiScroll.X` nodes, `AttachmentRow`):
    - `onPreScroll`: if `state.offset != 0f` (a pane slide is already in motion), consume `available.x` into `state.dragBy` so the slide stays smooth.
    - `onPostScroll`: horizontal scrollers consume first. Leftover `available.x > 0` (dragging right past the start of a scroller) slides toward `Drawer`; leftover `available.x < 0` (dragging left past the end of a scroller, when `canOpenPanels`) slides toward `Panels`.
    - `onPreFling`: if `state.offset != 0f`, settle the pane with `available.x` and consume the horizontal fling.
  - Inside the Panels pane (scrollable tab strip, `UiScroll.X` code blocks inside Tasks descriptions):
    - A complementary `NestedScrollConnection` lets inner horizontal scrollers scroll left/right first; once scrolled back to the start, leftover `available.x > 0` (dragging right) closes the Panels pane back toward `Center`. Dragging right on vertically scrolling or static panel content closes it directly.
  - **Android edge-back gesture:** Android reserves ~24–32 dp along screen edges for system Back. Because `draggable` spans the full conversation body (Discord-style), dragging left anywhere across the middle of the screen reveals the Panels pane without triggering system Back.
- **Top-bar toggle button:** `ThreadScreen`'s `TopAppBar` adds a right-hand action icon (`Icons.Outlined.ViewSidebar` / panels icon, `48.dp` target) showing an `accent` dot when the current project has opted-in panels (and tinted `accent` while open). This gives one-tap access for accessibility users, one-handed use, and side-by-side Fold mode.
- **Back priority:**
  1. Modal viewers/sheets (`VectorViewer`, `GalleryViewer`, `ModelSheet`, `ContextSheet`) close first via their own `BackHandler`.
  2. In compact overlay mode, if `PaneSide.Panels` is open, `BackHandler` closes the Panels pane back to `Center` (the conversation).
  3. At `Center`, `BackHandler(enabled = backOpensDrawer)` opens the Drawer (existing behavior).
  4. At `Drawer`, Back exits the app (existing behavior).
- **Focus & accessibility:** Opening either `Drawer` or `Panels` clears focus and hides the soft keyboard. Hidden layers receive the `Hidden` modifier (no keyboard focus or TalkBack semantics).

#### Expanded / Fold inner screen & tablet mode (`maxWidth >= 660.dp`)

- Galaxy Z Fold inner displays measure ~690–707 dp in portrait and ~820 dp in landscape; tablets are wider still. At `maxWidth >= 660.dp`, the Panels pane **docks beside the conversation** instead of covering it with a scrim:
  - **Docked width:** `(maxWidth * 0.44f).coerceIn(300.dp, 420.dp)` — e.g. 311 dp panels + 396 dp conversation on a 707 dp Fold portrait screen, or 362 dp + 461 dp in landscape, separated by a `1.dp` `colors.border` vertical divider.
  - **Open/close:** Starts closed until opened (state kept across fold/rotation via `PaneState`). Tapping the top-bar Panels button or dragging left on the conversation smoothly animates the docked pane in from the right; tapping the top-bar button again, tapping the panel header's close (`×`) button, or dragging right on the panel header closes it. Both panes remain simultaneously interactive with no scrim.
  - **Drawer & Back:** Dragging right still reveals `MachinesDrawer` as before. Because the docked Panels pane is a non-modal sibling beside a fully visible conversation, Back opens the Drawer (while the header `×` and top-bar toggle dismiss the side pane).
  - **Form factor:** Even docked on a Fold or tablet, the panel is 300–420 dp wide — phone column width — so Tasks draws its touch/phone layout for both `FormFactor::Phone` and `FormFactor::Tablet`.

### Header, tabs, and empty state

The Panels pane uses `colors.sidebarBg` for its top chrome (`statusBarsPadding()`), a `1.dp` `colors.border` divider, and `halCanvasBackground(colors)` for the panel body (`navigationBarsPadding()` respected inside content).

| Panel count for project | Header chrome | Body |
|---|---|---|
| **0 panels** | Single header row: `"Panels"` + quiet project subtitle on the left, Close (`×`) on the right. | Calm `EmptyState`: `"No panels for <project>"` / `"Plugins that support the phone appear here."` (Or `"Offline"` / `"Connect to your Mac to load panels."` if disconnected before the catalog has arrived.) |
| **1 panel** (e.g. Tasks only) | **No redundant tab bar.** Single `52.dp` header row: panel title (`titleMedium`, `colors.text`) + quiet project name subtitle (`labelSmall`, `colors.textFaint`) on the left, Close (`×`) button (`44.dp` target) on the right. | The single mounted panel filling `weight(1f)`. |
| **2+ panels** | Compact project eyebrow (`ProjectAvatar(14.dp)` + project name, `labelSmall`, `colors.textFaint`) over a horizontally scrollable tab strip (`LazyRow` / `horizontalScroll`, `44.dp` min tab height) taking `weight(1f)` with Close (`×`) pinned on the right. Active tab uses `colors.text` semibold + a `2.dp` `colors.accent` bottom indicator; inactive tabs use `colors.textMuted`. | The selected mounted panel filling `weight(1f)`. |

- **How many tabs fit:** Each tab takes its title width + `24.dp` horizontal padding (~72–104 dp). **3–4 tabs** fit visibly without scrolling on a 360 dp phone pane (2–3 on a 308 dp Fold cover screen); **5+ tabs** scroll horizontally smoothly without fighting the pane drag gesture.
- **Tab selection persistence:** Remembered per `(hostId, project)` in `PanelsHost` (and `rememberSaveable`). Switching threads within the same project keeps the selected tab and live mounted view. If the selected panel disappears from a catalog update, fall back cleanly to the first remaining panel (or the empty state).

### Lifecycle, sizing, loading, offline, and gone states

- **Project-scoped host (`PanelsHost`):** Modeled on `FenceHost`, owned by a `ViewModel` inside a `ScopedStore` keyed by `"panels:${machine.hostId}:${machine.instanceId}:${project}"`. Surviving rotation and same-project thread switches avoids unmount/remount flicker and preserves Tasks' open issue state; switching projects or unpairing unmounts every live view cleanly.
- **Mounting & sizing:** Mount only the selected panel (keeping up to 4 recently visited tabs per project in an LRU so switching between two tabs is instant), passing `project`, `widthDp`, and `heightDp` (actual measured body size in whole `dp`, quantized to avoid jitter) so full-height flex panels (`size_full` + `flex_1` + `scroll_y`) lay out pinned headers and scrollable lists accurately.
  - **Auto-scroll safety (generic, no plugin special cases):** If the rendered `UiTree` contains any `UiScroll.Y` node, `PluginViewTree` receives tight `Modifier.fillMaxSize()` so the plugin owns its sticky header and scroll region. If the tree has no `UiScroll.Y` node, wrap it in `Modifier.fillMaxSize().verticalScroll(rememberScrollState())` so tall simple panels never clip.
- **Loading:** If a cached `UiTree` exists for `(project, show)`, render it immediately while remounting quietly. Otherwise show a centered `PulsingDot(size = 10.dp)` with `"Loading <title>…"` (`labelMedium`, `colors.textFaint`).
- **Offline:**
  - With a cached `UiTree`: show the cached tree under a thin muted bar (`"Offline — showing last view"`), keeping issues readable without a connection.
  - Without a cache: centered `CloudOff` icon + `"Offline"` + `"Connect to your Mac to view <title>."` + quiet `"Retry"` `TextButton`.
- **Panel gone (`ViewUpdate.Gone(view, reason, waiting)`):**
  - When `waiting = true` (the Mac restarted in place and its plugins haven't finished loading yet, or a plugin is reloading): keep the view handle mounted (do not call `unmountView`) and keep its cache entry intact. Panels show the calm loading state (`"Loading <title>…"` or `"Loading panels…"` if the catalog is temporarily empty) instead of the gone/Retry screen; inline code-block fences show plain code without the `"Diagram unavailable"` footnote. As soon as the Mac's catalog offers the view again, `mobile/core` remounts it under the same handle and delivers `ViewUpdate.Tree`.
  - When `waiting = false` (final): drop any cached tree for that view and show a calm `EmptyState` (`"<title> isn't available"`, body `reason` if non-blank, plus a `"Retry"` `TextButton` that remounts it). If a catalog update removed the panel entirely, switch to the next remaining panel or the 0-panel empty state.
- **Vector expansion:** `PanelsHost` also hosts a `VectorViewer` so any `UiKind.Vector` inside a panel (e.g. a diagram inside a Tasks issue description or future chart panel) expands full-screen just like inline transcript diagrams.

### Tasks phone layout (`FormFactor::Phone | FormFactor::Tablet`)

`.halicarnassus/plugins/tasks` opts its `"tasks"` panel into `FormFactor::Phone` and `FormFactor::Tablet` and renders a dedicated read-only touch layout whenever `matches!(view.form_factor, FormFactor::Phone | FormFactor::Tablet)`:

- **Don't repeat the pane chrome (rule for all phone panels):** The Panels pane header already shows the panel's title (header/tab) and the current project (eyebrow/subtitle). Phone layouts should **not** repeat the panel title or project name in their own top header — start directly with useful content or controls (for Tasks: the open count, Sort pill, and Done toggle).
- **Project scope:** Driven by `view.project` (wired by the plumbing branch). No desktop project switcher dropdown or "Follow workspace" menu; no `text_input` or `overlay` nodes anywhere in the phone tree; no write/mutation controls (editing, creating, commenting, status/priority/size pickers, init, claim/unclaim, start thread) — those wait for T-egkd.
- **List view:**
  - **Control bar (`min_h(48.)`, `border_b(1.)`):** Left shows open issue count (`"12 open"`, or `"12 open · 8 closed"` when showing closed). Right shows two `44.dp`-tall single-tap action pills:
    - **Sort pill** (e.g. `"Priority"`): taps cycle `Priority → Size → Newest → Updated` via `"sort:<next>"` (no overlay menu needed).
    - **Done pill** (`"Done"`): toggles `pane.show_closed` via `"toggle-closed"`, highlighted in `accent-soft` / `accent` border when active.
  - **Status group headers:** `status_dot` + `status.title()` (`13px` semibold, `text-muted`) + count (`12px`, `text-faint`), padded cleanly (`px(14.) pt(14.) pb(6.)`).
  - **Issue rows (`min_h(56.)`, `px(14.) py(11.)`, `border_b(1.)` `border`, `on_click("open:<id>")`):**
    - **Line 1:** `priority_icon` + issue title (`15px`, `medium`, `text`, wrapping naturally rather than single-line truncating so titles stay legible on 308–360 dp screens).
    - **Line 2 (indented under title, wrapping row):** monospace ID (`T-ex6p`, `12px`, `text-faint`), `size_badge` when set, up to 3 label `chip`s, `"blocked"` (`warning`) when open blockers exist, claimed `bot` icon (`accent` or `success` when finished on branch), and comment count (`message` icon + count) when non-empty.
  - **Empty list:** Calm message (`"No open issues."` with hint to tap `"Done"` if closed issues exist, or `"No issues tracked in this project yet."`).
- **Issue detail view (opened on row tap via `"open:<id>"`):**
  - **Header (`min_h(48.)`, `border_b(1.)`):** `44.dp`-tall `"‹ All issues"` back button (`on_click("back")`, `accent`, skipping desktop `focus_filter_soon` on phone/tablet) on the left; monospace issue ID on the right.
  - **Scrollable body (`scroll_y`, keyed by `phone-detail:<key>:<id>` so jumping between linked issues resets scroll to top):**
    - Selectable title (`18px`, `semibold`, `line_height(1.3)`).
    - Read-only metadata wrap row: status pill (`status_dot` + title), priority pill (`priority_icon` + title), size pill (when set), and label chips.
    - Quiet dates line (`"Created … · Updated …"`).
    - Read-only claim banner card when claimed (`bot` icon + `"Claimed by …"` / `"Done on its branch by …"`, no Open/Unclaim buttons).
    - **Dependencies (`Blocked by` / `Blocks`):** Each linked issue is a `44.dp`-tall tappable card (`on_click("open:<id>")`) showing status dot, ID, title, and status so users can navigate dependency chains directly inside the panel.
    - **Description:** Rendered with `markdown(...)` (scrollable code blocks, links, tables, selectable text).
    - **Activity:** Section heading `"Activity (N)"` followed by comment cards (author, optional thread title, timestamp, markdown body, and inline attached images without desktop `file:` open clicks).
- **Empty / blocked / scanning states:**
  - Scanning first load: centered `spinner()`.
  - Blocked on file access: plain message noting Tasks needs file access on the Mac.
  - No `.tasks/` folder: plain read-only message (`"This project doesn't have a .tasks/ tracker yet."`) without the desktop project list or Init button.

### Notes for SwiftUI (iOS, T-rbdz)

- **Three-stop gesture & iPad/landscape split:** Drive horizontal translation with a single `DragGesture(minimumDistance: 12)` (checking horizontal dominance `|dx| > |dy|`) clamped per drag so `Drawer` and `Panels` never cross over in one swipe, alongside `horizontalSizeClass == .regular` (iPad / large landscape) switching cleanly to a side-by-side `HStack` with an animated trailing `PanelsPane` (`300–420 pt`) and no scrim.
- **System back swipe:** iOS's interactive pop gesture uses the left screen edge; dragging left anywhere on the conversation avoids it completely, and a trailing navigation-bar toolbar button provides one-tap toggle + VoiceOver parity.
- **Tabs & persistence:** Use a `ScrollView(.horizontal, showsIndicators: false)` tab strip for 2+ panels (hiding it for 1 panel, matching Android) and store selected panel + live `PanelsHost` handles in a project-scoped `@Observable` object so rotation and same-project thread switches keep views mounted.
- **Full-height vs auto-height panels:** Give `PluginViewTree` `.frame(maxWidth: .infinity, maxHeight: .infinity)` when the tree contains any `UiScroll.y` node, and wrap in `ScrollView(.vertical)` otherwise. Pass measured `(width, height)` in points from `GeometryReader` (quantized to whole points) to `mountView` / `resizeView`.
- **Tasks layout:** Zero iOS-specific plugin code — the Mac renders the exact same `FormFactor::Phone` / `FormFactor::Tablet` Tasks tree for both Android and iOS.

---

## 9. App-wide panels (T-2o14, T-vhzx)

App-wide plugin panels (e.g. **Token usage**, **Schedules**, **Task Manager**) do not belong to a single project or conversation. Instead of living in the conversation's right-hand pane, they sit in a dedicated **Panels** section at the top of the sliding drawer and open **full screen** in the conversation's place, just like opening a thread.

All panel scope filtering comes from `mobile/core` (`HalClient::app_panels()` and `HalClient::panels_for(...)`); Android and iOS never inspect plugin IDs or reimplement scope rules.

### Drawer section ("Panels")

- **Placement:** Inside `MachinesDrawer`'s `MachineProjectsBody`, at the very top of the scrollable `LazyColumn` — directly below `MacSwitcherHeader`, `ConnectionBanner`, and any `Waiting to send` items, and **above** the `PROJECTS` heading.
  - If a Mac has app-wide panels even when `projects` is empty, the `LazyColumn` still renders the `Panels` section above the `"No projects on your Mac yet"` empty state so app-wide tools stay reachable.
- **Hidden while empty:** When `machine.appPanels` is empty (no opted-in app-wide panels in the catalog, or older Mac), the section renders **nothing** — no heading, no divider, no extra vertical spacing.
- **Row anatomy (icon + title):**
  - Eyebrow heading: `"PANELS"` (`labelSmall`, uppercase, `colors.textFaint`, `padding(start = 16.dp, top = 10.dp, bottom = 4.dp)`), matching `"PROJECTS"`.
  - Each panel row matches the drawer's rounded row geometry (`padding(horizontal = 8.dp, vertical = 1.dp)`, `HalTheme.shapes.control` / `8.dp`, **`heightIn(min = 44.dp)`**):
    - **Leading icon badge (`32.dp`, `HalTheme.shapes.item` / `6.dp`):** Renders the panel's Mac icon (`panel.icon`, fetched via `machine.requestIcon(name)` and drawn with `VectorSceneCanvas` at `17.dp`) when supplied by the catalog, falling back cleanly to a generic neutral icon (`Icons.Outlined.GridView`, `17.dp`) when `icon` is absent or loading. Background is `colors.accentSoft` with `colors.accent` tint when selected, else `colors.surfaceHover` with `colors.textMuted` tint.
    - **Title:** `panel.title` (`bodyMedium`, `SemiBold` when selected else `Medium`, `colors.text`, single-line ellipsis).
    - **Selected state:** `colors.selection` row background and `semantics { selected = true }` whenever `(machine.hostId, panel.show)` is the active full-screen panel (mutually exclusive with a selected thread row).
    - **Feedback:** `HalHaptics.click(view)` on tap. Tapping the already-open app-wide panel simply closes the drawer without remounting.
- **One panel vs. several:**
  - **1 panel (e.g. Token usage only):** Eyebrow `"PANELS"`, single `44.dp` row, followed by a subtle `HorizontalDivider(padding(horizontal = 12.dp, vertical = 6.dp), color = colors.border)` before `"PROJECTS"`. Compact and balanced (~76 dp total).
  - **2–4 panels:** Stacked `44.dp` rows (`2.dp` vertical gap) under `"PANELS"`, then the same divider before `"PROJECTS"`. All remain visible at a glance above the first project.
  - **5+ panels:** Flows naturally in the same drawer `LazyColumn` (no nested scroll container).

### Full-screen app panel screen (`AppPanelScreen`)

App-wide panels occupy the foreground slot of `SlidingPane` alongside `ThreadScreen` and `NoThreadPane`:

```mermaid
flowchart LR
    D["Drawer (left)\nPanels section + Projects"] <-->|"tap panel / swipe right / Back"| A["Full-screen AppPanelScreen\n(no right-hand pane)"]
    D <-->|"tap thread / swipe right / Back"| T["ThreadScreen\n(+ right-hand PanelsPane)"]
```

- **Active content model:** `PairedNav` tracks one foreground `ActiveContent` (`None`, `Thread(hostId, threadId)`, or `AppPanel(hostId, show, title)`), persisted across process death and rotation via `rememberSaveable`. Opening an app-wide panel switches `ActiveContent` to `AppPanel`, closes the drawer (`pane.animateDrawer(false)`), and closes any open right-hand project pane (`pane.animatePanels(false)`).
- **Top bar:** Standard `TopAppBar` (`halTopAppBarColors()`) + `1.dp` `colors.border` divider — identical height and chrome to `ThreadScreen`:
  - **Left navigation button:** `Icons.Filled.Menu` (`48.dp` target, `"Open threads"` / drawer toggle) calling `pane.animateDrawer(true)`.
  - **Title:** Live `panel.title` from `machine.appPanels` matching `show`, falling back to the saved title snapshot (`titleLarge`, single-line ellipsis).
  - **Subtitle:** Quiet Mac name (`labelMedium`, `colors.textFaint`) shown **only when multiple Macs are paired** (`machines.size > 1`), omitted for single-Mac setups.
  - **Right actions:** None (no right-hand Panels toggle because app-wide panels have no project/conversation side pane).
  - **Plugin chrome rule:** Because the app's `TopAppBar` already displays the panel title, app-wide plugins must **not** repeat their title in their own top header.
- **Sliding drawer & Back behavior:**
  - `SlidingPane` receives `backOpensDrawer = hasOpenContent` (`true` for both `Thread` and `AppPanel`) and `canOpenPanels = active is Thread` (`false` for `AppPanel`, so left swipes clamp cleanly at `0`).
  - **Dragging right** anywhere on the panel (or past the leading edge of any horizontal scroller via `contentNested`) slides the drawer open.
  - **System Back priority:**
    1. Full-screen `VectorViewer` dialog closes first.
    2. Otherwise, when the drawer is closed, Back slides the drawer open — matching `ThreadScreen`.
    3. When the drawer is open, Back exits the app (existing behavior).
  - **Unpairing:** If the active panel's Mac is unpaired, `ActiveContent` resets to `None` and the drawer opens.
- **Rotation & Fold inner screen (`>= 660.dp`):**
  - `AppPanelViewModel` (holding `AppPanelHost`, modeled on `PanelsHost` with `project = null`) lives in `paneStore` (`ScopedStore`), keyed by `"app-panel:${machine.hostId}:${machine.instanceId}:$show"`.
  - Rotation and Fold unfold/fold preserve the mounted view handle and cached `UiTree` with zero unmount/remount flicker. `onSizeChanged` reports quantized whole-dp `(widthDp, heightDp)` via `machine.resizeView(handle, widthDp, heightDp)` so the plugin re-lays out seamlessly at the new width.
  - **Fold inner screen / tablet:** Because `canOpenPanels = false`, there is no docked side pane — the app-wide panel gets the **entire inner screen width** (690–820+ dp), allowing dashboards like Token usage to expand into multi-column layouts. The drawer still slides over from the left (capped at `440.dp`) with the standard `0.45` scrim.
- **Auto-scroll & vector expansion:**
  - Mounted with `project = null`, `props = "{}"`, and actual measured `(widthDp, heightDp)` once `widthDp > 0 && heightDp > 0`.
  - Shares the generic `PanelTreeContent` container with `PanelsPane`: trees containing any `UiScroll.Y` node receive tight `Modifier.fillMaxSize()` (the plugin owns its pinned header and scroll region); trees without `UiScroll.Y` are wrapped in `verticalScroll(rememberScrollState())`.
  - Hosts `VectorViewer` so tapping any chart/vector scene or `app:expand-vector:<name>` button opens full-screen vector pinch-zoom (`1×–8×`).
  - Shows `SnackbarHost` for `machine.notices` when the drawer is closed (`!pane.open`), and respects `navigationBarsPadding()`.

### States (loading, offline, gone, waiting)

`AppPanelScreen` shares the exact state treatments of `PanelsPane`:

| State | Condition | UI |
|---|---|---|
| **Loading (cached)** | `MountedViewState.Loading` with cached `UiTree` | Render cached `UiTree` immediately while remounting quietly. |
| **Loading (fresh)** | `MountedViewState.Loading` without cache, connected | Centered `PulsingDot(10.dp)` + `"Loading <title>…"`. |
| **Offline (cached)** | Disconnected, cached `UiTree` present | Thin muted banner (`CloudOff` + `"Offline — showing last view"`) over the cached `UiTree`. |
| **Offline (no cache)** | Disconnected, no cache | Centered `CloudOff` + `"Offline"` + `"Connect to your Mac to view <title>."` + `"Retry"` `TextButton` (`machine::retry`). |
| **Waiting (restart / reload)** | `MountedViewState.Gone(waiting = true)` | Keep the view handle mounted (do **not** unmount) and preserve the cache; show calm `"Loading <title>…"`. Automatically recovers when `mobile/core` remounts on the next catalog update. |
| **Gone (final)** | `MountedViewState.Gone(waiting = false)` | Drop cached tree; show calm `"<title> isn't available"`, optional `reason` (max 4 lines), and `"Retry"` `TextButton` to remount from scratch. |

### Token usage and Allowance phone layouts (`plugins/usage`, `FormFactor::Phone | FormFactor::Tablet`)

`hal.usage` opts two app-wide panels into the phone drawer (`PanelScope::App`):
- **`Token usage`** (`hal.usage/pane`, icon `"columns"`): Overview, Thread drill-down, and an in-view `Overview | Allowance` switcher.
- **`Allowance`** (`hal.usage/allowance`, icon `"sliders"`, T-6h92): dedicated full-screen rate-limit allowance dashboard (`plugins/usage/src/allowance/phone.rs`) with urgent-first summary tiles (tap-to-filter when 2+ providers), 44 dp+ touch targets, stacked bucket/balance rows, read-only grouped reset offers (`"Reset on your Mac"`), `"Reset outcome unclear"` recovery cards with Refresh, error banners preserving cached bars, `"Set up on your Mac"` setup notes, folded `not-applicable` rows, and a two-column layout at Fold inner / tablet widths (`>= 600 dp` or `FormFactor::Tablet`).

When `matches!(view.form_factor, FormFactor::Phone | FormFactor::Tablet)`:

- **Isolated remote state:** Remote phone/tablet views store their state in a dedicated `HashMap<u64, RemotePane>` (capped at 64 entries with LRU eviction that clears uploaded vector scenes) rather than desktop's `Panes` slot map, so desktop `HostEvent::ViewsChanged` never prunes an active phone session, while `forget_threads()` still clears deleted threads from remote views.
- **In-view navigation (no `hal.layouts`):** A remote view starts on `Source::Overview` regardless of its `panel:hal.usage/pane` reference. Tapping a thread switches `pane.source` to `Source::Thread(id)` directly inside the view; tapping Back returns to `Source::Overview`. Never calls `hal.layouts` `show-instead`, `host::open`, `host::focus_view_itself`, or desktop keyboard claims.
- **Dropped desktop-only elements:**
  - Repeated `"Token usage"` title and the `"Token usage ▾"` overlay thread picker (`OverlayAnchor` is desktop-only).
  - Bottom keyboard-shortcut hints bar.
  - Hover-only styles and tooltips as the sole source of data (every key metric is visible inline; chart hotspots open on tap).
  - `"Open conversation"` (`open-convo`) and `"go to message"` (`reveal`) buttons (`host::open` is dropped for phone-origin actions).
  - Desktop `‹ › − + Fit` timeline zoom buttons (replaced by native pinch-zoom in `VectorViewer`).

#### Overview layout: 344 dp Fold cover vs. Fold inner / tablet (`>= 600 dp`)

| Section | Compact phone & Fold cover (`< 600 dp`, tested at `344 dp`) | Fold inner screen & tablet (`>= 600 dp`) |
|---|---|---|
| **Pinned control bar** (`border_b(1.)`) | Single wrapping row (`px(12.) py(8.) gap(8.)`): **Range segmented strip** (`Today`, `7d`, `30d`, `All`) taking `flex_1()` + **`$` / `Tok` toggle** on the right. Every segment has **`min_h(44.)`**. Fits on one row at 344 dp (wraps cleanly at XL font scales). Refreshing spinner sits inline when reloading. | Same bar on one spacious row with comfortable horizontal padding (`px(16.)`). |
| **Active filters** (when filtered) | Wrapping row directly under controls (or top of scroll body): `44.dp`-tall removable accent chips (`"halicarnassus ×"`, `"Claude ×"`) + `"Clear"` when both are active. | Same. |
| **KPI summary cards** | **Explicit 2×2 grid** (two `flex_row` pairs of `flex_1().min_w_0()` cards, `gap(8.)`): Row 1 = `Total cost` + `Saved by cache`; Row 2 = `Total tokens` + `Activity`. Compact typography (`18px` semibold mono value, `11px` muted subtitle) so `$2,673.20` and `1.06B` never clip at `156 dp` card width. | **Single 4-column row** (`4 × flex_1().min_w_0()`, `gap(10.)`). |
| **Hourly / Daily stacked bars** | Full-width card (`chart_w = (pane_w - 48.).max(220.)`, height `176 dp`). Header: title (`"Hourly spend"` / `"Daily tokens"`) + `44×44 dp` `maximize` button (`expand_vector_action`). Compact non-interactive color legend below header. Tight left margin (`pad_l = 44.`) and sparser x-axis step (`>= 58 dp` between labels; compact `"0h"`/`"12h"` or `"Nov 27"`) prevent label collision. Tapping any bar highlights it and pins a native callout with the exact cost, tokens, turns, and provider split. | Full-width card (`chart_w = pane_w - 56.`, height `210 dp`), standard `pad_l = 54.`, richer x-axis labels, same `maximize` button and tap callouts. |
| **By provider & model** | Full-width card. **`120×120 dp` donut centered on top** (total in center, tap for split callout), followed by full-width **`min_h(44.)` tappable provider filter rows** (color dot, name, share%, primary + secondary figures, active highlight). Divider, then **two-line model rows** (Line 1: dot + model name + primary figure; Line 2: `secondary · N turns`) over `4 dp` progress bar. | **Left column of a 2-column split** (`flex_row`, `gap(12.)`) alongside `By project`. Donut (`128×128 dp`) sits beside provider rows when card width `>= 340 dp`, else stacks cleanly above. |
| **By project** | Full-width card below provider/model. Header `"By project"` + `"Tap to filter"`. Each row is **`min_h(44.)`** tappable (`filter-project:<path>`): Line 1 = project name + primary figure; Line 2 = `"N threads · M turns"` + `secondary · share%`; Line 3 = `4 dp` accent progress bar. | **Right column of the 2-column split** beside `By provider & model`. |
| **Top threads** | Full-width card. Header `"Top threads"` + `"By cost"` / `"By tokens"`. Each row is **`min_h(56.)`** tappable (`source:<thread_id>`): Line 1 = provider dot + naturally wrapping title (`14px` medium) + right-aligned primary figure (`mono` semibold) + `chevron-right`; Line 2 = project pill, optional `"archived"` pill, `"N turns · secondary"`; Line 3 = `4 dp` provider-colored progress bar. | Same clean structure with generous title room and comfortable `px(14.)` padding. |

#### Range pills & `$` / `Tokens` toggle

- **Range pills:** 4-segment control (`Today` | `7d` | `30d` | `All`) firing `range:today|7d|30d|all`. Active segment uses `accent-soft` fill + `accent` text (`medium`) for unmistakable contrast in Dark, Light, OLED Black, and Glass themes.
- **`$` / `Tokens` toggle:** Two-segment control (`$` | `Tok`) firing `units`. Switches KPI emphasis border, bar chart metric, donut total & slices, model/project/thread sorting, and primary/secondary figures everywhere identically to desktop, and persists via `UNITS_KEY` (`kv_set`).

#### Drill-down into a thread's timeline & Back

- **Pinned header (`min_h(48.)`, `border_b(1.)`):**
  - Left: `44.dp`-tall **`‹ Overview`** button (`arrow-left` icon + `"Overview"`, `accent`, firing `source:overview`).
  - Right: `44.dp`-tall **`$` / `Tok`** toggle (`units`).
- **Scrollable body (`scroll_y`, keyed per thread so opening a new thread starts at top):**
  1. **Thread header:** Wrapping thread title (`17px`, semibold, `text`) + quiet subtitle (`project · N turns`, plus `FAKE_NOTE` banner if fixture is active).
  2. **Totals grid:** 2×2 on compact (`< 600 dp`) or single row on wide (`>= 600 dp`): `Cost`, `Saved by cache` (with hit rate %), `Main agent` tokens, and `Subagents` (when present), plus any estimation/unrecorded coverage note.
  3. **Timeline chart card (`VectorScene`, `phone-timeline-<key>`):**
     - Header: `"Timeline"` + `44×44 dp` `maximize` button (`expand_vector_action`) for full-screen `1×–8×` pinch-zoom.
     - Compact color legend (`cache read`, `cache written`, `uncached`, `output`).
     - Unified vector scene (`width = chart_w`, `height = 196 dp` compact / `224 dp` wide) drawing:
       - Idle gap bands (`≈`, warning tint when cache expired);
       - Stacked vertical turn bars scaled to the max turn;
       - Cache warm/cold strip (`success` / `text-faint`);
       - Context (blue `info`) & cumulative cost (sand `accent`) lines with inline peak legend;
       - Clean start/mid/end local clock labels;
       - Per-turn `VectorHotspot`s with empty action and rich tooltip callout (`Turn N · HH:MM · $cost · saved · tokens`), so tapping any bar pops up details immediately with zero round-trip.
  4. **Turn-by-turn breakdown card (`Turns (N)`):**
     - Replaces desktop's untappable `3 px` interactive bar divs with comfortable `min_h(52.)` tappable rows (`bar:<turn>|-`) that expand/collapse to inspect individual requests:
       - **Row:** `Turn #` + local clock + optional `"running"` / `"↻ rewrite"` badge; right-aligned cost/tokens + expand chevron; optional 1-line user prompt preview (`text-muted`); secondary line (`model · N req · saved · subagents`); `4 dp` horizontal stacked breakdown bar using the same 4 part colors.
       - **Expanded requests:** Shows full `in · read · written · out` line plus each main request (`Req k/n`, clock, model, cost/saved, tokens).
     - **Tree-size cap:** Paginates turns at 30 per page (`‹ Prev` / `Next ›`, `44.dp` targets), truncates inline user prompt previews to 120 characters, and caps expanded inline request rows at 25 (with a `"+N more requests"` summary) so the wire tree stays bounded well under the 1 MiB protocol limit even on very long threads.
  5. **Archived thread state:** Clean message with `44.dp`-tall `"Unarchive & view timeline"` and `"Back to overview"` buttons.

### Notes for SwiftUI (iOS, T-rbdz)

- **Drawer section:** Mirror Android's `Panels` section above `Projects` inside the drawer `List`/`ScrollView`, hidden when `client.appPanels()` is empty, with `44 pt` rows and active selection highlight.
- **Full-screen panel & navigation:** Present an app-wide panel in the main detail slot with a standard navigation bar (`Menu` drawer button + panel title, no trailing project-panels button), mounting with `project: nil`. Reuse `PanelViewContent` and `VectorViewer` across both the side pane and full-screen app panels.
- **Token usage:** Zero iOS-specific plugin code — the Mac renders the exact same `FormFactor::Phone` / `FormFactor::Tablet` Token usage views for both Android and iOS.

---

## 10. Conversation panels: Agents and Background (T-cpc9)

`hal.agents` and `hal.background` opt their `"section"` panels in as conversation-scoped phone and tablet panels (`.on_phone_in("section", PanelScope::Thread)`), titled `"Agents"` (`"bot"` icon) and `"Background"` (`"terminal"` icon). They appear as tabs beside `Tasks` in the conversation's right-hand Panels pane and read the open conversation from `view.thread` (falling back to the `"thread"` prop). Both are read-only; stopping a subagent or background task waits for T-egkd.

### Shared behavior

- **No repeated chrome:** Neither panel repeats `"Agents"`, `"Background"`, or the project name; the Panels pane tab strip and eyebrow already show them.
- **Isolated remote state:** Both plugins keep phone/tablet view state in a dedicated `HashMap<u64, RemotePane>` (64-entry LRU, reset on thread change, pruned on `ThreadDeleted`) separate from desktop drawer selection, `ViewsChanged` pruning, keyboard shortcuts, and desktop `reveal`/`output`/`stop` actions.
- **Touch & readability:** Every tappable row (`min_h(56.)`) and button/pill (`min_h(44.)`) meets the 44 dp minimum; titles wrap naturally (`15px` medium) instead of single-line truncating; no `hover`, `tooltip`, `overlay`, or `text_input` nodes.
- **Wire-size safety:** Lists paginate at 40 items per page (`"Show more"`), steps and prompts expand incrementally with hard caps, and background output is byte-capped at 48 KiB per tree so wire payloads stay well below `MAX_TREE_BYTES` (1 MiB).

### Agents (`plugins/agents/src/phone.rs`)

- **List view:** Compact summary bar (`"N working · M total"` with pulsing spinner, or `"N agents"` / `"· K failed"`) plus an `"Active"` filter pill when both working and finished agents exist (auto-clearing once none run). Each row shows status indicator, wrapping title, colored status dot + metadata (`model · effort · tools · tokens · duration · in the background`), optional `kind` badge, and live latest tool line while working.
- **Detail view (`‹ All agents` + status pill):** Selectable title, metadata badges (`kind`, `model`, `effort`, `background`), stats line, live `"Working on"` card while running, `"Steps"` card showing the latest 15 tool steps (`•` / `✓` / `✗`, expandable via `"Show earlier steps"` up to 80), `"Prompt"` card (600-char preview with `"Show full prompt"` up to 4,000 chars), and `"Result"` / `"Error"` markdown card (up to 4,000 chars) with a `44.dp` `"Copy"` button (`host::copy_to_clipboard` → phone clipboard, `"Copied"` feedback for 1.5 s).

### Background (`plugins/background/src/phone.rs`)

- **List view:** Compact summary bar (`"N running · M total"` or `"N tasks"` / `"· K failed"`) plus a `"Running"` filter pill when mixed. Each row shows status indicator, wrapping title, colored status dot + exit code / duration / age, and an `"output"` badge when `output_file` is present.
- **Detail view & live output (`‹ All tasks` + status pill):** Selectable title, kind badge (`Bash` / `Monitor` / `Terminal` / `Command`), non-zero exit badge, timing line, horizontally scrollable monospace `"Command"` card (when distinct from title), optional summary card, and `"Output"` section with `44.dp` `"Copy"` button:
  - Opens `task.output_file` lazily via `host::file_open` (`"read-files"` capability, bounded 8-file LRU, stale handles closed on reload via session state) in event handlers — never inside `render()`.
  - Caches the last 120 ANSI-stripped, `\r`-collapsed lines (expandable via `"Show earlier lines"` up to 600 lines, capped at 48 KiB) in a `scroll_x()` monospace code box and updates live on `HostEvent::FileChanged` with zero polling.
  - Handles loading, binary files, missing/deleted files (with `"Try again"`), and `"read-files"` permission states cleanly; falls back to `host::task_report` or the launching tool call's output when `output_file` is absent (such as Codex background terminals).

---

## 11. Interactive plugin panels & Tasks editing (T-egkd)

Interactive `UiKind`s (`TextInput`, `Overlay`, `LazyList`, `Split`, `Terminal`, `FileView`), per-panel `⋮` command sheets, capability-refusal banners, and `open_thread` navigation turn phone plugin panels from read-only views into full interactive tools (`PluginInteractive.kt`, `PluginView.kt`, `PanelsPane.kt`, `ProjectHubScreen.kt`, `AppPanelScreen.kt`).

### Interactive node kinds (`UiKind`)

| `UiKind` | Compact (`< 660 dp`, phones & Fold cover) | Expanded (`>= 660 dp`, Fold inner & tablets) |
|---|---|---|
| **`TextInput`** | Native `BasicTextField(TextFieldState)` with `min_h(44.dp)`, `BringIntoViewRequester`, and `ime` + `navigationBars` inset union on all panel hosts (Project Hub hides its floating tab bar while the keyboard is open). Local text wins while focused; debounced `InputEvent.CHANGED` (~300 ms); immediate `FOCUS`, `BLUR` (flushing pending edits first), and `SUBMIT` (single-line keyboard Send). Adopts core `value` immediately when unfocused or when the plugin resets the field (e.g. clears after submit). Cursor reported as UTF-8 byte offset. | Same. |
| **`Overlay`** | Presented as a native `HalSheet` (`ModalBottomSheet` in `colors.menuBg`, drag handle, scrollable for long menus). Strips single-child desktop popover card chrome so menu rows span full width cleanly. Swipe-away, scrim tap, or Back fires `dismiss`. | Presented as an anchored `Popup` positioned relative to `anchorNode`'s window bounds by `UiOverlayAnchor` (`BelowLeft`, `BelowRight`, `AboveLeft`, `AboveRight`), flipping vertically when space runs out and clamping inside window margins (`maxWidth = 320.dp`, `maxHeight = 420.dp` scrollable). Outside tap or Back fires `dismiss`. |
| **`LazyList`** | `LazyColumn` keyed by item key. Requests visible range plus overscan (`-5..+10`) via `machine.listRows(view, list, start, count)` as scroll position or `items` changes, rendering cached `UiRow`s through `RenderUiNode` with lightweight 44 dp skeletons while loading. Supports `followTail` and `scrollEndPadding` (bottom bar clearance). | Same. |
| **`Split`** | Scrollable `44.dp` tab bar using `titles` (or 1-based numbers when unnamed) with `2.dp colors.accent` active indicator above the active child pane. Selected tab remembered per `(view, splitId)`. | Side-by-side `Row` (`horizontal == true`) or stacked `Column` weighted by normalized `sizes` shares, separated by crisp `1.dp colors.border` dividers. |
| **`Terminal`** | Read-only monospace view (`CodeFont`, `12.5.sp`, vertical + horizontal scroll, `SelectionContainer`) calling `machine.terminalScreen(view, process)` on mount and pacing refetches to at most once per second while on screen when `Changes.terminals` ticks. | Same. |
| **`FileView`** | Read-only `LazyColumn` paging `machine.fileLines(view, file, start, 100)` on demand with a bounded 30-page LRU cache, optional right-aligned monospace line-number gutter, and synchronized horizontal scroll across lines. | Same. |

### Panel chrome: `⋮` commands, capability refusal, and `open_thread`

- **`⋮` commands button & sheet (`PanelCommandsSheet`):**
  - Placed in `PanelsPane` (both single-panel and multi-panel headers, to the left of Close `×`), `ProjectHubScreen`'s `HubTopBar` (when viewing a project panel), and `AppPanelScreen`'s `TopAppBar`.
  - Hidden whenever the mounted view's `view_commands` list is empty.
  - Opens a `HalSheet` titled with the panel name; strips redundant `"<PanelTitle>: "` prefixes from command labels; shows a `colors.accent` checkmark (`Icons.Outlined.Check`) for toggle commands (`on != null`); tapping fires `machine.runViewCommand(view, command.name)` and dismisses.
- **Capability refused banner (`CapabilityRefusedBanner`):**
  - Phone taps never trigger a permission prompt on either device. When `Changes.refused` arrives for a view, `MountedPanelView` shows a calm, dismissible warning banner (`colors.warningCardBg`, lock icon, `"<capability> isn't allowed for <plugin>"`, reason / `"Allow it on the Mac first."`, 44 dp dismiss `×`) directly above the panel body.
- **`open_thread` navigation:**
  - `Changes.open_thread` routes through `MachineOwner.openThread` → `Hub.requestOpenThread`, opening the requested conversation on the phone and closing any compact side panels pane so the thread is immediately visible.

### Tasks phone editing (`.halicarnassus/plugins/tasks/src/phone.rs`)

Tasks upgrades from read-only to full one-handed phone editing while keeping `RemotePane` isolated from desktop slot state and `save_state()`:

- **Phone commands (`.command_on_phone`):** `"Tasks: New issue"` (`new`), `"Tasks: Refresh"` (`refresh`), and `"Tasks: Show done issues"` (`toggle-closed`, with live toggle state). `"Tasks: Open"` remains Mac-only.
- **List view:** Filter `text_input` (`max_lines = 1`) with clear (`×`) button + `"+ New"` accent button; summary count + Sort `overlay` picker pill (`Priority`, `Size`, `Newest`, `Updated`) + `"Done"` toggle pill; `"Start tracking tasks here"` (`init`) on repos without `.tasks/`.
- **New issue form:** Dedicated scrollable view (`"‹ Cancel"` header hooked by Android Back, Title `text_input` with keyboard Send submit, optional multiline Description `text_input`, and full-width `"Create issue"` button) that saves to `.tasks/` and opens the new issue immediately.
- **Detail view:**
  - Header with `"‹ All issues"` back button, monospace ID, and `44×44` Edit pencil button (toggles inline Title + Description inputs with `"Save"` / `"Cancel"`).
  - Status, Priority, and Size interactive pills opening `overlay` menus (bottom sheet `< 660 dp`, anchored popover `>= 660 dp`).
  - One-handed action row: `"Start a thread"` (creates a thread, claims the issue, and opens the new conversation on the phone via `open_thread`), `"Mark done"` / `"Reopen"`, and `"Claim"` when mounted with a thread context.
  - Claim banner with `"Open thread"` (or `"Restore & open"`) and `"Unclaim"` buttons.
  - Activity section with multiline `"Add a comment…"` `text_input` and `"Comment"` button at the bottom.

---

## 12. Corner radius scale

The phone app and every plugin's phone layout share one disciplined corner radius scale matching the Mac app (`plugins/sdk/src/ui.rs`, `plugins/sdk/src/el.rs`, `plugins/conversation`, `plugins/composer`, `plugins/themes`). **No hard-coded `RoundedCornerShape(N.dp)` or ad-hoc `.rounded(N.)` literals** outside these tokens:

| Token | Value (`px` = `dp`) | Android (`Theme.kt`) | Rust SDK (`hal_sdk::ui`) | Surfaces |
|---|---|---|---|---|
| **Badge** | `4` | `HalTheme.radii.badge` / `HalTheme.shapes.badge` | `ui::BADGE_RADIUS` | Compact status/metadata badges (`HalPill`, `Draft`, `Waiting`, `Running`, issue size & label tags), skeleton bars, color swatches. |
| **Item** | `6` | `HalTheme.radii.item` / `HalTheme.shapes.item` | `ui::MENU_ITEM_RADIUS` | Menu rows inside a `10 dp` popover (`10 - 4 = 6`), segmented-control segments inside an `8 dp` track (`8 - 2 = 6`), compact borderless triggers/buttons (`Copy`, `Expand`, `ModelChip`, `ModeChip`, collapsible transcript rows), tooltips, nested icon tiles/thumbnails (`≤ 36 dp` avatars, `PanelIconBadge`, `ThemeMiniPreview`, comment images). |
| **Control / Card** | `8` | `HalTheme.radii.control` / `HalTheme.shapes.control` & `.card` (`.tabTop` for top-only tab corners) | `ui::CONTROL_RADIUS` & `ui::CARD_RADIUS` | Workhorse radius: every rectangular button, text input, search field, filter/choice/picker chip, selectable drawer/sheet/list row, segmented-control track, and standard content card (code blocks, fences, tables, notices, thumbnails, Settings cards, plugin cards, `Terminal`/`FileView` frames). |
| **Menu / Overlay** | `10` | `HalTheme.radii.menu` / `HalTheme.shapes.menu` | `ui::MENU_RADIUS` | Floating elevated surfaces and container cards that wrap `6 dp` menu items (with `4 dp` padding) or `8 dp` controls: anchored popovers, `AlertDialog`, floating outbox card, callout/action container cards (`PermissionCard`, `QuestionCard`, `ConfirmCode`, Tasks claim banner). |
| **Sheet / Composer / Bubble** | `16` | `HalTheme.radii.sheet` / `HalTheme.shapes.sheetTop` (top corners), `.composer`, `.bubble` | — (host/composer) | Bottom sheets (`HalSheet`, `AppearanceSheet` top corners), floating composer card, and user message bubbles — matching desktop `plugins/composer` (`16 px`) and `plugins/conversation` (`16 px`). |
| **Pill** | Full (`50%`) | `HalTheme.shapes.pill` (`CircleShape`) | `.rounded_full()` | **True pills, circles, status dots, switches, and circular buttons only:** status/activity dots, `AttentionCountPill`, circular icon buttons (`Send`, `Stop`, `Start`, `ContextRing`, scroll-to-end, viewer close/copy), stacked progress bars, active tab underline indicator, viewer overlay pills, `FloatingTabBar` capsule + active slot, and the stadium `+ New thread` FAB. |

### Nesting and icon-tile rules

- **Concentric nesting:** When one rounded shape sits inside another with uniform padding `p`, pick the smaller token matching `outer - p` (e.g., `10 dp` popover + `4 dp` padding → `6 dp` menu item; `8 dp` segmented track + `2 dp` padding → `6 dp` segment; `10 dp` callout card → `8 dp` buttons/options; `8 dp` row/card → `6 dp` nested icon tile or preview). Never give a nested element a radius equal to or larger than its container.
- **Square avatars and app icons:** Use `HalTheme.shapes.iconFor(size)` (`≤ 20 dp` → `badge` `4 dp`, `≤ 36 dp` → `item` `6 dp`, `≤ 56 dp` → `control` `8 dp`, larger hero icons → `composer` `16 dp`) instead of fractional `size * 0.28f` or `size / 4` formulas.
- **SwiftUI (iOS):** Mirror the same five constants (`4 / 6 / 8 / 10 / 16` + `.capsule`) in a shared `HalRadii` enum alongside the color tokens.

---

## 13. GitHub pull requests (`plugins/github-pr/src/phone.rs`)

Two phone-only panels of `hal.github-pr` (the Mac keeps its own pane and viewer), both with the `git-branch` icon:

| Panel | Scope | Where | Shows |
|---|---|---|---|
| `phone-pr` "Pull request" | thread | the pane beside a conversation | the pull request linked to the thread (its branch's, one it opened, or one it mentions: the conversation drawer's links). Several are listed first ("‹ Linked pull requests" goes back); none: an empty state that says when one will show. |
| `prs` "PRs" | project | a tab in the project hub | Mine / To review / Open, in a repository picked from a sheet under the tabs (this project's, ones picked lately on the Mac or phone, All of GitHub, or one typed as `owner/repo`); a tap opens one ("‹ PRs" goes back). Mounted with `props.link` (a pull request link tapped on the phone, `link_on_phone`), it shows that one at once, with no back row. |

**List rows:** the title (wrapped), `#n · author · age` (`owner/repo` too for All of GitHub), a review badge (`Approved` / `Changes`, 4 dp, tinted) and the checks' icon, so the two never read alike.

**A pull request** is one scrolling page: with no back row, a row with `owner/repo#n`, Refresh and Open on GitHub (otherwise those two sit in the back row); the title (selectable, full width); the state badge with `#n` and `+adds −dels · N files`; `author · updated …` (and the repository when it isn't the list's); `head → base`; a status card of what holds it up (checks, which expand failed and running first and 10 passed ones before "Show all N checks"; the review verdict; unresolved conversations, with a chevron, which open the Timeline; conflicts, which are resolved on the Mac); a link to its conversation when another thread is linked; errors; **Comment** and **Review** (not on your own) in the page, not a bottom bar, since the hub's floating tabs cover a panel's bottom; then a 44 dp segmented control: **Summary** (reviewers with their verdicts, labels, the description as markdown), **Timeline** (a comment box, then commits, comments and reviews newest first, 40 at a time; a review's code comments fold under it), **Files** (a 52 dp row per file: status letter, name, folder, counts).

**A file's diff** replaces the page: "‹ Files" (the phone's Back too), `‹ 1 / 2 ›`, the path (wrapped, selectable) and counts, a note when the diff was cut short (above the list, never in a footer), then the diff as a lazy list. Lines **wrap** under their text, never scroll sideways; the gutter is sized to the largest line number; under 600 dp one line-number column (the new number, or the old one for a removed line), both from 600 dp; under 380 dp 11.5 sp text. `+`/`−` signs take `success`/`danger`; hunk headers have rules above and below. How rows look goes in the list's id (`DiffLook`), so a change redraws them.

**Review** opens a card in place of the buttons: Approve / Changes / Comment, a box (marked required for Changes and Comment), a compact Cancel and the verdict's button, which takes the rest of the row so "Request changes" fits a 344 dp cover screen. Posting clears the box by giving it a new id (`input_gen`): the phone keeps typed text per input id, and the plugin can't set a phone input outside the phone's own tap. Merging, resolving conflicts and starting a review thread stay on the Mac. `gh` runs only if the Mac already lets the plugin run programs (a phone can't grant it).

**Live updates:** a phone view counts as showing its pull request while the phone has it mounted (`host::phone_views()`, `host-event::phone-views-changed`), so `gh event listen` follows it as it does a Mac pane, and stops when the phone moves on or lets it go. Phone views count as on screen, never as Mac panes: they aren't in the Mac's catalog.
