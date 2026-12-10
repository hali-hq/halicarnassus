//! Whole charts, parsed and placed: the layout's promises, on realistic
//! model-written source.

use hal_sdk::{VectorRect, VectorShape};
use std::fmt::Write as _;

use super::layout::{Placed, Rect, Seg};
use super::*;
use crate::diagram::{Estimate, look};

/// A photo-upload service's architecture, as a model wrote it.
const UPLOAD_FLOW: &str = r#"flowchart TD
  subgraph ingest [Ingest: services/upload/ingest]
    R["upload.ts<br>acceptUpload"] -->|chunked parts| L[pendingChunks]
    L --> W{{waitForChunks<br>10-min limit}}
    R --> E["resize.ts<br>makeVariants"]
    E --> T[encode → store]
    T --> S[commitUpload]
    S -.->|retry every 2s| D[(Blob store / CDN)]
    S --> F[notifyOwner]
    F --> C[indexMetadata]
  end
  C ==> LOG[/audit log/]
  subgraph review [Review: services/upload/review]
    J1[Size + type rules] --> J3[scoreContent]
    J2[Vision model] --> J4([flag_image])
  end
  LOG --> J1
  LOG --> J2
  classDef hot fill:#3b2f1e,stroke:#d8bc8c
  class W,S hot
  click E href "https://github.com" "Open the PR"
"#;

const PIPELINE: &str = "flowchart LR
    A[Source code] --> B[Lint]
    B --> C[Unit tests]
    C --> D{Tests pass?}
    D -->|Yes| E[Build image]
    D -->|No| F[Notify author]
    E --> G[Push to registry]
    G --> H[Deploy to staging]
    H --> I[Integration tests]
    I --> J{OK?}
    J -->|Yes| K[Deploy to prod]
    J -->|No| F
    F --> A";

const DECISIONS: &str = "flowchart TD
    Start([User opens app]) --> Auth{Logged in?}
    Auth -->|No| Login[Show login screen]
    Login --> Creds{Valid credentials?}
    Creds -->|No| Error[Show error message] --> Login
    Creds -->|Yes| Home
    Auth -->|Yes| Home[Home dashboard]
    Home --> Choice{What next?}
    Choice -->|Browse| Catalog[Product catalog]
    Choice -->|Search| Search[Search results]
    Choice -->|Account| Settings[Account settings]
    Catalog --> Cart[Add to cart]
    Search --> Cart
    Cart --> Checkout[[Checkout flow]]
    Checkout --> Done([Order placed])";

const NESTED: &str = "flowchart TB
    subgraph Client
        direction LR
        UI[Web UI] --> SDK[JS SDK]
    end
    subgraph Backend
        subgraph API [API layer]
            direction LR
            GW[Gateway] --> Auth[Auth service]
            GW --> Orders[Orders service]
        end
        subgraph Data [Data layer]
            PG[(Postgres)]
            Redis[(Redis cache)]
        end
        Orders --> PG
        Orders --> Redis
        Auth --> PG
    end
    SDK --> GW
    Orders -.-> Queue[[Event queue]]
    Queue --> Worker[Background worker]
    Worker --> PG";

const GROUP_LINKS: &str = "flowchart LR
  user((User)) --> web
  subgraph web [Frontend]
    direction TB
    pages[Pages] --> store[State store]
  end
  subgraph svc [Services]
    direction TB
    api[REST API] --> jobs[Job runner]
  end
  web --> svc
  svc --> db[(Database)]";

/// What models write when they explain a request's path: long labels,
/// a loop to itself, a cache miss going back up.
const REQUEST: &str = "graph TD
    A[Client] -->|HTTP request| B(Load Balancer)
    B --> C{Route}
    C -->|/api| D[API Server handles authentication, validation and the business logic for every call]
    C -->|/static| E[CDN]
    D --> F[(Database)]
    D --> G[(Cache)]
    G -.->|miss| F
    D -->|retry| D
    F --> H>Audit log]
    E --> A";

/// Bottom to top, with groups an edge crosses and one nobody does.
const UPWARDS: &str = "flowchart BT
    subgraph infra [Infrastructure]
        k8s[Kubernetes] --> nodes[Node pool]
    end
    subgraph apps [Applications]
        web[Web app] --> api[API]
    end
    subgraph tools [Tooling]
        ci[CI] ~~~ cd[CD]
    end
    nodes --> web
    nodes --> api
    api --> db[(Postgres)]";

const SAMPLES: [(&str, &str); 7] = [
    ("upload", UPLOAD_FLOW),
    ("pipeline", PIPELINE),
    ("decisions", DECISIONS),
    ("nested", NESTED),
    ("group-links", GROUP_LINKS),
    ("request", REQUEST),
    ("upwards", UPWARDS),
];

fn placed(src: &str) -> (Graph, Placed) {
    let g = parse::parse(src).unwrap();
    let p = layout::layout(&g, &mut Estimate).unwrap();
    (g, p)
}

/// Points along a route, every few px.
fn samples(p: &Placed, e: usize) -> Vec<(f32, f32)> {
    let Some(route) = &p.edges[e] else { return Vec::new() };
    let mut out = vec![route.start];
    let mut at = route.start;
    for seg in &route.segs {
        for k in 1..=24 {
            let t = k as f32 / 24.;
            out.push(match *seg {
                Seg::Line(b) => (at.0 + (b.0 - at.0) * t, at.1 + (b.1 - at.1) * t),
                Seg::Cubic(c1, c2, b) => {
                    let u = 1. - t;
                    let f = |p0: f32, p1: f32, p2: f32, p3: f32| {
                        u * u * u * p0 + 3. * u * u * t * p1 + 3. * u * t * t * p2 + t * t * t * p3
                    };
                    (f(at.0, c1.0, c2.0, b.0), f(at.1, c1.1, c2.1, b.1))
                }
            });
        }
        at = seg.end();
    }
    out
}

fn inside(r: Rect, (x, y): (f32, f32), inset: f32) -> bool {
    x > r.x + inset && x < r.x + r.w - inset && y > r.y + inset && y < r.y + r.h - inset
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

fn end_node(e: End) -> Option<usize> {
    match e {
        End::Node(n) => Some(n),
        End::Group(_) => None,
    }
}

#[test]
fn edges_go_around_nodes_not_through_them() {
    for (name, src) in SAMPLES {
        let (g, p) = placed(src);
        for (ei, e) in g.edges.iter().enumerate() {
            let ends = [end_node(e.from), end_node(e.to)];
            for pt in samples(&p, ei) {
                for (n, r) in p.nodes.iter().enumerate() {
                    if !ends.contains(&Some(n)) {
                        assert!(!inside(*r, pt, 1.), "{name}: edge {ei} runs through node {n}");
                    }
                }
            }
        }
    }
}

#[test]
fn nodes_do_not_overlap_and_groups_hold_their_own() {
    for (name, src) in SAMPLES {
        check_boxes(name, src);
    }
}

/// Group boxes hold their nodes and keep apart, in chart `src`.
fn check_boxes(name: &str, src: &str) {
    let (g, p) = placed(src);
    for a in 0..p.nodes.len() {
        for b in a + 1..p.nodes.len() {
            assert!(!overlaps(p.nodes[a], p.nodes[b]), "{name}: nodes {a} and {b} overlap\n{src}");
        }
    }
    let within = |mut at: Option<usize>, gi: usize| {
        while let Some(h) = at {
            if h == gi {
                return true;
            }
            at = g.groups[h].parent;
        }
        false
    };
    for (gi, b) in p.groups.iter().enumerate() {
        let b = b.expect("every group is drawn").rect;
        for (n, r) in p.nodes.iter().enumerate() {
            if within(g.nodes[n].group, gi) {
                assert!(
                    inside(b, (r.x, r.y), 0.) && inside(b, (r.x + r.w, r.y + r.h), 0.),
                    "{name}: node {n} is outside group {gi}\n{src}"
                );
            } else {
                assert!(!overlaps(b, *r), "{name}: node {n} is inside group {gi}\n{src}");
            }
        }
        for (gj, other) in p.groups.iter().enumerate().skip(gi + 1) {
            if !within(Some(gi), gj) && !within(Some(gj), gi) {
                let other = other.unwrap().rect;
                assert!(!overlaps(b, other), "{name}: groups {gi} and {gj} overlap\n{src}");
            }
        }
    }
}

#[test]
fn clusters_that_tie_stay_in_order() {
    // Sibling clusters with the same key once came out in a different
    // order in different ranks: their boxes overlapped.
    for (k, src) in [
        "graph TD; subgraph G0; n0_0; n0_1; end; subgraph G1; n1_0; n1_1; end; subgraph G2; n2_0; n2_1; end; subgraph G3; n3_0; n3_1; n3_2; end; subgraph G4; n4_0; n4_1; n4_2; end; n1_0 --> n2_0; n0_0 --> n2_0; n1_0 --> n0_0; n2_0 --> n4_0; n1_0 --> n0_0; n2_0 --> n3_0; n2_0 --> n1_0",
        "graph BT; subgraph G0; n0_0; n0_1; end; subgraph G1; n1_0; n1_1; end; subgraph G2; n2_0; n2_1; n2_2; end; subgraph G3; n3_0; n3_1; end; subgraph G4; n4_0; end; n0_0 --> n3_0; n4_0 --> n3_0; n1_0 --> n4_0; n4_0 --> n2_0; n4_0 --> n0_0",
        "graph LR; subgraph G0; n0_0; end; subgraph G1; n1_0; n1_1; n1_2; end; subgraph G2; n2_0; n2_1; end; subgraph G3; n3_0; n3_1; n3_2; end; n3_0 --> n1_0; n0_0 --> n3_0; n2_0 --> n0_0; n1_0 --> n0_0; n2_0 --> n2_0; n0_0 --> n1_0; n3_0 --> n3_0; n1_0 --> n3_0",
    ]
    .iter()
    .enumerate()
    {
        check_boxes(&format!("tie {k}"), src);
    }
}

#[test]
fn random_clusters_stay_boxes() {
    // A small fixed-seed generator: the same charts every run.
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for round in 0..2000 {
        let dir = ["TD", "LR", "BT", "RL"][next(4)];
        let groups = 1 + next(5);
        let mut src = format!("graph {dir}\n");
        let mut nodes = Vec::new();
        // Sometimes a group nests in the one before (its `end` waits).
        let mut open = 0;
        for gi in 0..groups {
            if gi > 0 && next(3) != 0 {
                src += "end\n";
                open -= 1;
            }
            writeln!(src, "subgraph G{gi}").ok();
            open += 1;
            for k in 0..1 + next(3) {
                writeln!(src, "n{gi}_{k}").ok();
                nodes.push(format!("n{gi}_{k}"));
            }
        }
        src += &"end\n".repeat(open);
        // Links to groups' ids too.
        for gi in 0..groups {
            if next(4) == 0 {
                nodes.push(format!("G{gi}"));
            }
        }
        for k in 0..next(4) {
            writeln!(src, "free{k}").ok();
            nodes.push(format!("free{k}"));
        }
        for _ in 0..next(10) {
            let (a, b) = (next(nodes.len()), next(nodes.len()));
            writeln!(src, "{} --> {}", nodes[a], nodes[b]).ok();
        }
        check_boxes(&format!("round {round}"), &src);
    }
}

/// The CPU time this thread has used: what drawing costs, without the time a
/// busy machine kept the thread waiting. Timed by the clock, a run beside
/// other test processes took 4 s for what takes 0.6 s alone.
fn thread_cpu() -> std::time::Duration {
    #[cfg(unix)]
    {
        let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `now` is a valid timespec for the call to write.
        let read = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) };
        assert_eq!(read, 0, "no thread CPU clock: {}", std::io::Error::last_os_error());
        std::time::Duration::new(
            u64::try_from(now.tv_sec).unwrap_or(0),
            u32::try_from(now.tv_nsec).unwrap_or(0),
        )
    }
    // No thread CPU clock here: the time since the first call stands in.
    #[cfg(not(unix))]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed()
    }
}

#[test]
fn many_ranks_stay_quick() {
    // Long edges (`-------->` spans 8 ranks) down a 300-node chain: about
    // 4800 doubled ranks, many lanes; refused or laid out, quickly.
    let chain =
        (0..300).map(|i| format!("n{i} -------->n{}", i + 1)).collect::<Vec<_>>().join("\n");
    for src in
        [format!("graph TD\n{chain}"), format!("graph LR\nsubgraph S\n{chain}\nend\nx --> n5")]
    {
        let started = thread_cpu();
        let drawn = draw(&src, &mut Estimate);
        let took = thread_cpu() - started;
        println!("many ranks: {took:?}, drawn: {}", drawn.is_ok());
        let limit = if cfg!(debug_assertions) { 3. } else { 0.3 };
        assert!(took.as_secs_f32() < limit, "{took:?}");
    }
}

#[test]
fn edges_do_not_cross_group_titles() {
    for (name, src) in SAMPLES {
        let (g, p) = placed(src);
        for (gi, b) in p.groups.iter().enumerate() {
            let b = b.unwrap();
            let (w, _) = Estimate.one(&g.groups[gi].title, look::SMALL_SIZE);
            let title = Rect { x: b.title.0, y: b.title.1 - 7., w: w * 1.05, h: 14. };
            for ei in 0..g.edges.len() {
                for pt in samples(&p, ei) {
                    assert!(!inside(title, pt, 0.), "{name}: edge {ei} crosses {gi}'s title");
                }
            }
        }
    }
}

#[test]
fn edges_leave_a_node_from_separate_points() {
    let (g, p) = placed(DECISIONS);
    // `Choice` has three edges out of it.
    let choice = g.nodes.iter().position(|n| n.label == "What next?").unwrap();
    let starts: Vec<(f32, f32)> = g
        .edges
        .iter()
        .enumerate()
        .filter(|(_, e)| e.from == End::Node(choice))
        .map(|(ei, _)| p.edges[ei].as_ref().unwrap().start)
        .collect();
    assert_eq!(starts.len(), 3);
    for a in 0..3 {
        for b in a + 1..3 {
            assert!((starts[a].0 - starts[b].0).abs() > 4., "{starts:?}");
        }
    }
}

#[test]
fn long_edges_get_lanes() {
    // A → D skips two ranks; B and C sit between, in its way.
    let (_, p) = placed("graph TD\nA --> B --> C --> D\nA --> D");
    let route = p.edges[3].as_ref().unwrap();
    assert!(route.segs.len() >= 3, "{route:?}");
}

#[test]
fn subgraphs_keep_their_own_direction() {
    let (g, p) = placed(
        "flowchart TD\n  subgraph steps [Build steps]\n    direction LR\n    a[Fetch] --> b[Compile] --> c[Package]\n  end\n  start([Push]) --> steps\n  steps --> done([Release])",
    );
    let ix = |label: &str| g.nodes.iter().position(|n| n.label == label).unwrap();
    // The steps run left to right in a top-down chart…
    let (fetch, compile) = (p.nodes[ix("Fetch")], p.nodes[ix("Compile")]);
    assert!((fetch.cy() - compile.cy()).abs() < 1. && fetch.x + fetch.w < compile.x);
    // …the chart itself top to bottom.
    let (push, release) = (p.nodes[ix("Push")], p.nodes[ix("Release")]);
    assert!(push.y + push.h < fetch.y && compile.y + compile.h < release.y);
    // As in Mermaid, a group an edge crosses goes the chart's way: `SDK`
    // links out of Client.
    let (g, p) = placed(NESTED);
    let ix = |label: &str| g.nodes.iter().position(|n| n.label == label).unwrap();
    let (ui, sdk) = (p.nodes[ix("Web UI")], p.nodes[ix("JS SDK")]);
    assert!(ui.y + ui.h < sdk.y);
    // In a left-to-right chart, a top-down group stacks.
    let (g, p) = placed(GROUP_LINKS);
    let ix = |label: &str| g.nodes.iter().position(|n| n.label == label).unwrap();
    let (pages, store) = (p.nodes[ix("Pages")], p.nodes[ix("State store")]);
    assert!(pages.y + pages.h < store.y);
}

#[test]
fn edges_to_a_group_stop_at_its_side() {
    let (g, p) = placed(GROUP_LINKS);
    // `web --> svc`: from Frontend's right side to Services' left side.
    assert_eq!((g.edges[3].from, g.edges[3].to), (End::Group(0), End::Group(1)));
    let route = p.edges[3].as_ref().unwrap();
    let (web, svc) = (p.groups[0].unwrap().rect, p.groups[1].unwrap().rect);
    let end = route.segs.last().unwrap().end();
    assert!((route.start.0 - (web.x + web.w)).abs() < 1., "{route:?} {web:?}");
    assert!((end.0 - svc.x).abs() < 1., "{route:?} {svc:?}");
}

#[test]
fn directions_flip_the_drawing() {
    let at = |src: &str| {
        let (_, p) = placed(src);
        (p.nodes[0], p.nodes[1])
    };
    let (a, b) = at("graph BT\nA --> B");
    assert!(a.y > b.y + b.h);
    let (a, b) = at("graph RL\nA --> B");
    assert!(a.x > b.x + b.w);
    let (a, b) = at("graph LR\nA --> B");
    assert!(a.x + a.w < b.x);
}

#[test]
fn lays_out_down_the_page_without_overlaps() {
    let src = "flowchart TD\nA[One] --> B[Two] & C[Three] & D[Four]\nB --> E\nC --> E\nD --> E";
    let scene = draw(src, &mut Estimate).unwrap().scene;
    assert!(scene.width > 0. && scene.height > 0.);
    let rects: Vec<&VectorRect> = scene
        .shapes
        .iter()
        .filter_map(|s| match s {
            VectorShape::Rect(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(rects.len(), 5);
    let (a, b, c, d, e) = (rects[0], rects[1], rects[2], rects[3], rects[4]);
    assert!(a.y + a.h < b.y && b.y + b.h < e.y);
    let mut row = [b, c, d];
    row.sort_by(|p, q| p.x.total_cmp(&q.x));
    assert!(row[0].x + row[0].w < row[1].x && row[1].x + row[1].w < row[2].x);
    for r in rects {
        assert!(r.x >= 0. && r.y >= 0. && r.x + r.w <= scene.width && r.y + r.h <= scene.height);
    }
}

#[test]
fn clicks_become_hotspots_on_top() {
    let scene =
        draw("graph LR\nA --> B\nclick B \"https://example.com\"", &mut Estimate).unwrap().scene;
    let last = scene.shapes.last().unwrap();
    assert!(matches!(last, VectorShape::Hotspot(h) if h.action == "https://example.com"));
}

#[test]
fn nothing_to_draw_says_so() {
    assert!(draw("graph TD", &mut Estimate).is_err());
    // An empty group alone is something.
    assert!(draw("graph TD\nsubgraph A\nend", &mut Estimate).is_ok());
}

#[test]
fn too_big_says_so_instead_of_laying_out() {
    // 200 × 200 links from one line.
    let side = |p: &str| (0..200).map(|i| format!("{p}{i}")).collect::<Vec<_>>().join(" & ");
    let bomb = format!("graph TD\n{} --> {}", side("a"), side("b"));
    let err = draw(&bomb, &mut Estimate).err().unwrap();
    assert!(err.contains("too big"), "{err}");
    let groups =
        (0..150).map(|i| format!("subgraph g{i}\nn{i}\nend")).collect::<Vec<_>>().join("\n");
    assert!(draw(&format!("graph TD\n{groups}"), &mut Estimate).is_err());
    let nodes = (0..500).map(|i| format!("n{i}")).collect::<Vec<_>>().join("\n");
    assert!(draw(&format!("graph TD\n{nodes}"), &mut Estimate).is_err());
    // A long chain with every node linked from the first: lanes past the cap.
    let chain = (0..399).map(|i| format!("n{i} --> n{}", i + 1)).collect::<Vec<_>>().join("\n");
    let fan = (2..400).map(|i| format!("n0 --> n{i}")).collect::<Vec<_>>().join("\n");
    assert!(draw(&format!("graph TD\n{chain}\n{fan}"), &mut Estimate).is_err());
}

#[test]
fn biggest_allowed_stays_quick() {
    // 100 nested groups, 400 nodes, 1000 edges: laid out (or refused), not hung.
    let mut src = String::from("graph LR\n");
    for i in 0..100 {
        writeln!(src, "subgraph g{i}").ok();
    }
    for i in 0..400 {
        writeln!(src, "n{i}").ok();
    }
    for _ in 0..100 {
        src += "end\n";
    }
    for i in 0..1000 {
        writeln!(src, "n{} --> n{}", (i * 7) % 400, (i * 13 + 1) % 400).ok();
    }
    // And without groups: random links, a ladder of long edges, a wide fan.
    let random = (0..1000)
        .map(|i| format!("n{} --> n{}", (i * 7) % 400, (i * 13 + 1) % 400))
        .collect::<Vec<_>>()
        .join("\n");
    let ladder = (0..399)
        .map(|i| format!("n{i} --> n{}\nn{i} --> n{}", i + 1, (i + 9).min(399)))
        .collect::<Vec<_>>()
        .join("\n");
    let fan = (1..400).map(|i| format!("n0 -->|go| n{i}")).collect::<Vec<_>>().join("\n");
    for (name, src) in [
        ("nested", src),
        ("random", format!("graph TD\n{random}")),
        ("ladder", format!("graph LR\n{ladder}")),
        ("fan", format!("graph TD\n{fan}")),
    ] {
        let started = thread_cpu();
        let drawn = draw(&src, &mut Estimate);
        let took = thread_cpu() - started;
        println!("{name}: {took:?}, drawn: {}", drawn.is_ok());
        // Natively these take tens of ms; the plugin's main thread can't
        // wait a second. Debug builds are some 20 times slower.
        let limit = if cfg!(debug_assertions) { 3. } else { 0.3 };
        assert!(took.as_secs_f32() < limit, "{name}: {took:?}");
    }
}

#[test]
fn any_prefix_of_real_source_draws_or_says_why() {
    for (_, src) in SAMPLES {
        for (cut, _) in src.char_indices() {
            let _ = draw(&src[..cut], &mut Estimate);
        }
    }
    let junk = [
        "graph TD\n[[[[",
        "graph\n-->-->",
        "graph TD\nA-->|",
        "graph TD\nA@{",
        "graph LR\nA o",
        "graph TD\nsubgraph\nend\nend\nend",
        "graph TD\nA --> A\nA --> A",
        "graph TD\nA <--> B\nB <--> A\nA ~~~ B",
        "graph TD\nsubgraph A\nB\nend\nB --> A\nA --> B\nA --> A",
        "graph TD\nsubgraph A\nsubgraph B\nend\nend\nA --> B\nB --> A",
    ];
    for src in junk {
        let _ = draw(src, &mut Estimate);
    }
}

#[test]
fn two_tier_labels_dashed_subgraphs_and_custom_fill_contrast() {
    let src = r#"flowchart TD
      client[Client app<br>photo, metadata] --> up
      fb[Fallback store<br>degraded mode] -.-> queue
      subgraph ingest [Upload service]
        up[Uploader<br>edge worker] --> queue[Upload queue<br>buffers parts]
      end
      style fb fill:#5c2d16,stroke:#a85527
    "#;
    let scene = draw(src, &mut Estimate).unwrap().scene;
    let texts: Vec<_> = scene
        .shapes
        .iter()
        .filter_map(|s| match s {
            VectorShape::Text(t) => Some(t),
            _ => None,
        })
        .collect();
    // `<br>` splits into a semibold title + smaller muted subtitle.
    let up_title = texts.iter().find(|t| t.content == "Uploader").expect("title");
    let up_sub = texts.iter().find(|t| t.content == "edge worker").expect("subtitle");
    assert_eq!(up_title.size, look::TEXT_SIZE);
    assert_eq!(up_title.weight, hal_sdk::Weight::Semibold);
    assert_eq!(up_sub.size, look::SMALL_SIZE);
    assert!(up_sub.y > up_title.y);
    // Dark custom hex fill without `color:` automatically receives light ink.
    let fb_title = texts.iter().find(|t| t.content == "Fallback store").expect("fallback title");
    assert!(matches!(fb_title.color, Color::Rgba(0xf5f5_f5ff)));
    // Default subgraph container uses a dashed border and its nodes get a
    // cohesive translucent tint over an opaque card-background backing.
    let rects: Vec<_> = scene
        .shapes
        .iter()
        .filter_map(|s| match s {
            VectorShape::Rect(r) => Some(r),
            _ => None,
        })
        .collect();
    assert!(rects.iter().any(|r| r.paint.dash.is_some()), "expected dashed subgraph container");
    assert!(
        rects.iter().any(|r| matches!(
            &r.paint.fill,
            Some(Color::Faded((tok, a))) if tok == "series-3" && (*a - 0.20).abs() < 0.02
        )),
        "expected cohesive tinted node inside subgraph"
    );
}

#[test]
#[ignore = "writes SVGs to look at"]
fn dump() {
    for (name, src) in SAMPLES {
        let scene = draw(src, &mut Estimate).unwrap().scene;
        let path = format!("/tmp/flowchart-{name}.svg");
        std::fs::write(&path, svg::svg(&scene)).unwrap();
        println!("{path}: {} × {}", scene.width, scene.height);
    }
}
