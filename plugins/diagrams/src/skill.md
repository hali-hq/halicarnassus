The app's conversation view draws diagrams and charts natively, in the app's own colors,
wherever markdown shows a fenced block in these languages: ```mermaid and ```vega-lite. Use them
instead of ASCII-art diagrams; use plain markdown tables for tabular data (they're drawn as tables).
The user sees the drawing in place, can expand it to pan and zoom, and can copy its source. A
block that can't be drawn shows its source with a one-line "Not drawn: …" note, so stick to what's
below.

Only `flowchart`/`graph` and `sequenceDiagram` are drawn from Mermaid. Other kinds (classDiagram,
stateDiagram, erDiagram, gantt, pie, mindmap, timeline…) show as source: use a flowchart instead,
or Vega-Lite for pies and timelines.

## Mermaid flowcharts (`flowchart` / `graph`)

- Directions `TD`/`TB`, `BT`, `LR`, `RL`.
- Shapes: `[rect]`, `(round)`, `([stadium])`, `[[subroutine]]`, `[(database)]`, `((circle))`,
  `(((double circle)))`, `{decision}`, `{{hexagon}}`, `[/slanted/]`, `[/trapezoid\]`, `>flag]`,
  and Mermaid 11's `A@{ shape: cyl, label: "DB" }`.
- Edges `-->`, `---`, `-.->`, `==>`, `~~~` (invisible), `--o`, `--x`, `<-->`, longer ones
  (`--->`) for more space, labels as `-->|text|` or `-- text -->`, chains (`A --> B --> C`) and
  `&` (`A & B --> C`).
- `subgraph id [Title] … end`, nested, with `direction` inside a subgraph no edge crosses;
  edges can point at a subgraph's id.
- `classDef`, `class`, `:::cls`, `style`, `linkStyle`, with hex colors (`#f96`, `#3b2f1e`).
  Colors you set are used as given, so
  prefer leaving colors out: the default look follows the user's theme. If you color something,
  use a few, on purpose, for highlights.
- `click Node href "https://…" "tooltip"` opens a web page; `click Node "file:/abs/path"` (one
  slash, an absolute path; `file:///` doesn't open in the app) opens a file in the app,
  `"thread:<id>"` a thread. Use these to link boxes to the code they describe.
- Labels: quote them when they hold brackets (`A["upload.ts [chunked]"]`), `<br>` for a line break.
  Keep them short: a few words per box, details in the text around the diagram.

## Mermaid sequence diagrams (`sequenceDiagram`)

- `participant`/`actor` with `as` aliases (`participant X@{"type":"database"}` draws a cylinder),
  `box Color Title … end` groups.
- Arrows `->>`, `-->>`, `->`, `-->`, `-x`, `--x`, `-)`, `--)`, `<<->>`, `<<-->>`; activations
  with `+`/`-` or `activate`/`deactivate`.
- `Note left of|right of|over A[,B]: text`.
- `loop`, `alt`/`else`, `opt`, `par`/`and`, `critical`/`option`, `break`, `rect rgb(…)`, nested.
- `autonumber`, `title`.
- Ignored: `create`/`destroy` (the participant is drawn from the top), `link`/`links` menus.

## Vega-Lite charts (```vega-lite, JSON)

- Data: inline `data.values` as a JSON array of objects (or named `datasets`), at most 5,000
  rows. No URLs, no inline CSV strings.
- Marks: `bar`, `line`, `trail`, `area`, `point`, `circle`, `square`, `tick`, `rule`, `text`,
  `rect` (heatmaps, Gantt bars), `arc` (pie; a donut with `innerRadius`); `layer` them.
- Encodings: `x`, `y`, `x2`, `y2`, `color`, `theta`, `size`, `text`, `xOffset`/`yOffset`
  (grouped bars), `detail`, `order`, `href` (a web link per mark), `tooltip`; types quantitative,
  nominal, ordinal, temporal. In an encoding: `aggregate` (count, sum, mean, median, min, max,
  distinct, stdev, …), `bin`, `timeUnit`, `sort`, `stack` (incl. `normalize`), `scale` (linear,
  log, sqrt, pow, time; `domain`, `zero`, `reverse`), axis titles and formats, legend titles,
  and a `condition` with a `test` on `color` only.
- Transforms: `filter` (field predicates, and/or/not, simple `datum.x > 3` tests with no
  negative numbers), `fold`, `aggregate`, `timeUnit`.
- Not drawn (the source shows instead): facet/row/column, repeat, concat, maps, other transforms
  (`calculate`, `window`, `bin` as a transform, `lookup`, `regression`, …), boxplot, errorbar and
  errorband, `radius`/`theta2` channels (radial charts), pre-binned data, `sequence` data, areas
  along x, a pie layered over x/y marks, independent scales (two y axes), `argmax`/`argmin`.
- Ignored, so don't rely on them: `shape`, `strokeDash` and `strokeWidth` encodings (a dashed
  forecast line comes out solid), `opacity` from a field, `trail` widths, legend formats,
  `config`, params and selections, `scheme`, label angles (text isn't rotated: keep category
  labels short). All times are UTC.
- At most 8 colored series: more share one "other" color unless `scale.range` lists colors.
  Otherwise leave colors to the chart (the theme's series colors); every mark gets a tooltip.

## Tips

- One idea per diagram; split a big system into a small overview plus focused ones.
- Flowcharts for structure and flow, sequence diagrams for who-calls-whom over time, Vega-Lite
  for numbers. A table is often better than a chart for a handful of values.
- Expect it to be read at message width: under ~25 boxes, labels under ~30 characters.
