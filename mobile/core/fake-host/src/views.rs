//! Plugin views as the fake Mac draws them: a catalog claiming `mermaid` and
//! `vega-lite` for `panel:hal.diagrams/fence`, fence trees shaped like
//! `hal.diagrams`' (a header with the kind, icon buttons and a copy action;
//! the drawing as a vector scene with a hotspot; an error card for a block it
//! can't draw), `panel:fake/kitchen-sink` with every kind and style in the
//! schema, the panels of `panels.rs` and the interactive ones of
//! `tracker.rs`, `panel:fake/card` (shown in the kitchen sink's slots), and
//! icons for the names those trees use.

use std::collections::{HashMap, HashSet};

use super::tracker::{self, Tracker};
use super::{panels, usage};
use hal_remote_proto::view::{
    Align, Color, EventKind, Gradient, Handler, Justify, Length, NodeKind, Style, VectorAlign,
    VectorCircle, VectorFit, VectorHotspot, VectorPaint, VectorPath, VectorRect, VectorScene,
    VectorSegment, VectorShape, VectorText, Weight,
};
use hal_remote_proto::{
    Catalog, Event, FenceClaim, ImageRef, InputEvent, LinkOffer, LinkOrigin, LinkedImage,
    MAX_SLOT_DEPTH, MAX_VIEWS, Response, ServerMessage, SlotOf, ViewCommand, ViewNode,
};

const DIAGRAMS: &str = "hal.diagrams";
const FENCE: &str = "panel:hal.diagrams/fence";
const KITCHEN_SINK: &str = "panel:fake/kitchen-sink";
/// A small card the kitchen sink shows in its slots, not in the catalog.
const CARD: &str = "panel:fake/card";
/// A panel without a phone layout, which a phone's slot refuses.
const MAC_ONLY: &str = "panel:fake/mac-only";

/// What the Welcome and `Event::Catalog` say when everything has loaded.
pub fn catalog() -> Catalog {
    let claim = |language: &str| FenceClaim {
        language: language.into(),
        plugin: DIAGRAMS.into(),
        panel: "fence".into(),
    };
    let notes = LinkOffer {
        pattern: panels::NOTE_LINKS.into(),
        plugin: "fake".into(),
        panel: Some("notes".into()),
        origin: LinkOrigin::Builtin,
    };
    Catalog {
        fences: vec![claim("mermaid"), claim("vega-lite")],
        panels: panels::offers(),
        links: vec![notes],
        // Phones get no published entries: those are a computer's.
        entries: Vec::new(),
        viewers: Vec::new(),
    }
}

struct View {
    show: String,
    props: String,
    /// The project and thread a panel was mounted for.
    project: Option<String>,
    thread: Option<String>,
    /// The issue the Tasks panel shows, or the model Usage does.
    open: Option<String>,
    /// Usage's range.
    range: String,
    width: f32,
    rev: u64,
    /// "Copied" shows on the copy button.
    copied: bool,
    /// The actions the last tree sent, which are the only ones taken.
    actions: HashSet<String>,
    /// The link handler's prefix, if the last tree had one.
    link: Option<String>,
    /// The actions of the list rows sent, kept across trees (as the Mac
    /// keeps them while their keys are listed).
    row_actions: HashSet<String>,
    /// The tracker's state, for `panel:fake/tracker`.
    tracker: Option<Tracker>,
    /// The commands last sent.
    commands: Option<Vec<ViewCommand>>,
    /// When it was mounted: the console's terminal ticks from then.
    mounted_at: std::time::Instant,
    /// The phone was told the console's terminal has new output and hasn't
    /// asked for its screen since.
    told: bool,
    /// The slot of another view it fills.
    slot: Option<SlotOf>,
    /// Its last tree's slots: id, reference, props.
    slots: HashSet<(String, String, String)>,
    /// Taps on a card.
    taps: u32,
    /// The build log's cursor line (`desktop::LOG`).
    cursor: Option<u64>,
}

/// Every connection's mounted views.
#[derive(Default)]
pub struct Views {
    views: HashMap<(u64, u64), View>,
    /// Scenes each mounted view was sent: (conn, view, plugin/name,
    /// version). Per view, as the protocol says: a view mounted again gets
    /// its scenes again (the app may have dropped them meanwhile).
    sent: HashSet<(u64, u64, String, u64)>,
    /// Plays a Mac whose plugins haven't loaded (`--late-catalog`): an
    /// empty catalog, and mounts refused as not offered.
    withheld: bool,
    /// The threads started with Orchestrate: the only ones with a Run panel.
    leads: Vec<String>,
}

/// What a `Request::ViewInput` says of one of a view's text inputs.
pub struct Edit<'a> {
    pub input: &'a str,
    pub text: &'a str,
    pub seq: u64,
    pub reset: u64,
    pub event: InputEvent,
}

/// What an action did: frames to send now, and whether to clear "Copied"
/// in two seconds.
pub struct Acted {
    pub frames: Vec<String>,
    pub uncopy_later: bool,
    /// Start a thread in the view's project with this title and send the
    /// phone `OpenThread` for it.
    pub start_thread: Option<(Option<String>, String)>,
}

fn event(event: Event) -> String {
    serde_json::to_string(&ServerMessage::Event(event)).unwrap_or_default()
}

impl Views {
    /// What the catalog says now.
    pub fn catalog(&self) -> Catalog {
        if self.withheld {
            return Catalog::default();
        }
        let mut catalog = catalog();
        for p in catalog.panels.iter_mut().filter(|p| p.reference() == panels::RUN) {
            p.threads = Some(self.leads.clone());
        }
        catalog
    }

    /// `thread` was started with Orchestrate.
    pub fn lead(&mut self, thread: &str) {
        self.leads.push(thread.to_owned());
    }

    pub fn withhold(&mut self, withheld: bool) {
        self.withheld = withheld;
    }

    /// A `MountView`, as the Mac answers it: its fields, by name.
    #[allow(clippy::too_many_arguments)]
    pub fn mount(
        &mut self,
        conn: u64,
        view: u64,
        show: String,
        props: String,
        width: f32,
        project: Option<String>,
        thread: Option<String>,
    ) -> Result<Vec<String>, String> {
        if self.views.contains_key(&(conn, view)) {
            return Err("That view is already mounted".into());
        }
        if self.views.keys().filter(|(c, _)| *c == conn).count() >= MAX_VIEWS {
            return Err("Too many views".into());
        }
        if self.withheld {
            eprintln!("conn {conn}: view {view} ({show}) isn't offered yet");
            let reason = format!("“{show}” isn't offered to the phone.");
            return Ok(vec![event(Event::ViewGone { view, reason, not_offered: true })]);
        }
        match panels::check(&show, project.as_deref(), thread.as_deref()) {
            Some(checked) => checked?,
            None if (show == FENCE || show == KITCHEN_SINK)
                && project.is_none()
                && thread.is_none() => {}
            None => return Err(format!("No panel “{show}” with {project:?} and {thread:?}")),
        }
        eprintln!(
            "conn {conn}: mounted view {view} ({show}, {width} wide, {project:?}, {thread:?})"
        );
        Ok(self.insert(conn, view, show, props, width, project, thread, None))
    }

    /// A paired computer's `MountView` of one of `--desktop-panels`' panes.
    #[allow(clippy::too_many_arguments)]
    pub fn mount_desktop(
        &mut self,
        conn: u64,
        view: u64,
        show: String,
        props: String,
        width: f32,
        project: Option<String>,
        thread: Option<String>,
    ) -> Vec<String> {
        eprintln!("conn {conn}: mounted desktop view {view} ({show}, {project:?}, {thread:?})");
        let log = show == super::desktop::LOG;
        let mut frames = self.insert(conn, view, show, props, width, project, thread, None);
        if log {
            frames.push(event(Event::ViewKeys { view, keys: super::desktop::log_keys() }));
        }
        frames
    }

    /// `Request::ViewKey` of a desktop view: the build log's go to line and
    /// find move the client's view of it, as the viewer's do.
    pub fn view_key(&mut self, conn: u64, view: u64, key: &str) -> Result<Vec<String>, String> {
        let v = self.views.get_mut(&(conn, view)).ok_or("No such view")?;
        if v.show != super::desktop::LOG {
            return Err("The view doesn't take that key".into());
        }
        eprintln!("conn {conn}: view {view} key {key}");
        let Some((line, reveal)) = super::desktop::log_key(key, v.cursor) else {
            return Ok(Vec::new());
        };
        v.cursor = Some(line);
        let file = super::tracker::FILE;
        Ok(vec![event(Event::FileViewScroll { view, file, line, reveal })])
    }

    /// A `MountView` into a slot of another view, as the Mac answers it:
    /// only what that view's last tree shows there, not inside itself, not
    /// too deep; with its parent's project and thread.
    pub fn mount_slot(
        &mut self,
        conn: u64,
        view: u64,
        slot: SlotOf,
        show: String,
        props: String,
        width: f32,
    ) -> Result<Vec<String>, String> {
        if self.views.contains_key(&(conn, view)) {
            return Err("That view is already mounted".into());
        }
        if self.views.keys().filter(|(c, _)| *c == conn).count() >= MAX_VIEWS {
            return Err("Too many views".into());
        }
        let Some(parent) = self.views.get(&(conn, slot.parent)) else {
            let reason = "The panel it's in isn't shown.".to_owned();
            return Ok(vec![event(Event::ViewGone { view, reason, not_offered: true })]);
        };
        if !parent.slots.contains(&(slot.id.clone(), show.clone(), props.clone())) {
            return Err(format!("That view has no slot “{}” showing “{show}”.", slot.id));
        }
        let mut around = Some(parent);
        let mut depth = 0;
        while let Some(v) = around {
            if v.show == show {
                return Err(format!("“{show}” can't show inside itself."));
            }
            depth += 1;
            if depth > MAX_SLOT_DEPTH {
                return Err(format!("Panels nest {MAX_SLOT_DEPTH} deep at most on the phone."));
            }
            around = v.slot.as_ref().and_then(|s| self.views.get(&(conn, s.parent)));
        }
        if show == MAC_ONLY {
            return Err("“fake/mac-only” has no phone layout.".into());
        }
        if show != CARD && show != KITCHEN_SINK {
            return Err(format!("No panel “{show}”."));
        }
        let (project, thread) = (parent.project.clone(), parent.thread.clone());
        eprintln!("conn {conn}: mounted view {view} ({show}, {width} wide) in slot {slot:?}");
        Ok(self.insert(conn, view, show, props, width, project, thread, Some(slot)))
    }

    #[allow(clippy::too_many_arguments)]
    fn insert(
        &mut self,
        conn: u64,
        view: u64,
        show: String,
        props: String,
        width: f32,
        project: Option<String>,
        thread: Option<String>,
        slot: Option<SlotOf>,
    ) -> Vec<String> {
        let v_show = show.clone();
        let v = View {
            show,
            props,
            project,
            thread,
            open: None,
            range: usage::RANGES[0].0.to_owned(),
            width,
            rev: 0,
            copied: false,
            actions: HashSet::new(),
            link: None,
            row_actions: HashSet::new(),
            tracker: (v_show == tracker::TRACKER).then(Tracker::new),
            commands: None,
            mounted_at: std::time::Instant::now(),
            told: false,
            slot,
            slots: HashSet::new(),
            taps: 0,
            cursor: None,
        };
        self.views.insert((conn, view), v);
        self.render(conn, view)
    }

    pub fn resize(&mut self, conn: u64, view: u64, width: f32) -> Result<Vec<String>, String> {
        let v = self.views.get_mut(&(conn, view)).ok_or("No such view")?;
        v.width = width;
        Ok(self.render(conn, view))
    }

    /// The views in its slots go with it.
    pub fn unmount(&mut self, conn: u64, view: u64) {
        self.views.remove(&(conn, view));
        self.sent.retain(|(c, v, _, _)| (*c, *v) != (conn, view));
        let children: Vec<u64> = (self.views.iter())
            .filter(|((c, _), v)| *c == conn && v.slot.as_ref().is_some_and(|s| s.parent == view))
            .map(|((_, child), _)| *child)
            .collect();
        for child in children {
            self.unmount(conn, child);
        }
    }

    pub fn closed(&mut self, conn: u64) {
        self.views.retain(|(c, _), _| *c != conn);
        self.sent.retain(|(c, _, _, _)| *c != conn);
    }

    pub fn action(&mut self, conn: u64, view: u64, action: &str) -> Result<Acted, String> {
        let v = self.views.get_mut(&(conn, view)).ok_or("No such view")?;
        let linked = v.link.as_deref().is_some_and(|l| action.starts_with(l));
        if !v.actions.contains(action) && !v.row_actions.contains(action) && !linked {
            return Err("That action isn't in the view".into());
        }
        eprintln!("conn {conn}: view {view} action {action}");
        let mut frames = Vec::new();
        let mut uncopy_later = false;
        let mut start_thread = None;
        if let Some(t) = &mut v.tracker {
            let asked = t.action(action);
            if let Some(capability) = asked.refused {
                eprintln!("conn {conn}: view {view} refused {capability}, as a phone's tap is");
                frames.push(event(Event::CapabilityRefused {
                    view: Some(view),
                    plugin: "fake".into(),
                    capability: capability.into(),
                    reason: "The plugin needs to be allowed to run processes: allow it on the \
                             Mac first."
                        .into(),
                }));
            }
            start_thread = asked.start_thread.map(|title| (v.project.clone(), title));
        } else if action == "copy" {
            let source = fence_props(&v.props).map(|(_, s)| s).unwrap_or_default();
            frames.push(event(Event::CopyText { text: source, view: None }));
            v.copied = true;
            uncopy_later = true;
        } else if action == "card:tap" {
            v.taps += 1;
        } else if let Some(how) = action.strip_prefix("notes:") {
            // As a plugin's `open` of a link, and its `open-url`.
            let url = "https://example.com/notes/7".to_owned();
            frames.push(event(Event::OpenUrl { url, browser: how == "browser", view: None }));
        } else if action == "kitchen:copy" {
            frames
                .push(event(Event::CopyText { text: "From the kitchen sink".into(), view: None }));
        } else if let Some(id) = action.strip_prefix("open:") {
            v.open = Some(id.to_owned());
        } else if action == "back" {
            v.open = None;
        } else if let Some(range) = action.strip_prefix("range:") {
            v.range = range.to_owned();
            v.open = None;
        }
        frames.extend(self.render(conn, view));
        Ok(Acted { frames, uncopy_later, start_thread })
    }

    /// `Request::ViewInput` on the tracker's inputs.
    pub fn input(&mut self, conn: u64, view: u64, edit: Edit<'_>) -> Result<Vec<String>, String> {
        let Edit { input, text, seq, reset, event: input_event } = edit;
        let v = self.views.get_mut(&(conn, view)).ok_or("No such view")?;
        let t = v.tracker.as_mut().ok_or("That input isn't in the view")?;
        eprintln!("conn {conn}: view {view} input {input} {input_event:?} #{seq}: {text:?}");
        match input_event {
            InputEvent::Changed | InputEvent::Submit => {
                t.input(input, text, seq, reset, input_event == InputEvent::Submit)?;
            }
            InputEvent::Focus | InputEvent::Blur => return Ok(Vec::new()),
            InputEvent::Unknown => return Err("The Mac doesn't know that input event".into()),
        }
        Ok(self.render(conn, view))
    }

    /// `Request::ListRows` on the tracker's list.
    pub fn list_rows(
        &mut self,
        conn: u64,
        view: u64,
        list: &str,
        keys: &[String],
    ) -> Result<Vec<String>, String> {
        let v = self.views.get_mut(&(conn, view)).ok_or("No such view")?;
        let t = v.tracker.as_ref().filter(|_| list == "issues").ok_or("No such list")?;
        let rows = t.rows(&keys[..keys.len().min(hal_remote_proto::MAX_ROWS_ASKED)]);
        eprintln!("conn {conn}: view {view} sent {} rows of {list}", rows.len());
        for row in &rows {
            let actions = row.nodes.iter().flat_map(|n| n.on.iter().map(|h| h.action.clone()));
            v.row_actions.extend(actions);
        }
        Ok(vec![event(Event::ListRows { view, list: list.into(), rows })])
    }

    /// `Request::ViewCommand`.
    pub fn command(&mut self, conn: u64, view: u64, name: &str) -> Result<Vec<String>, String> {
        let v = self.views.get_mut(&(conn, view)).ok_or("No such view")?;
        let t = v.tracker.as_mut().ok_or("The view doesn't offer that command")?;
        eprintln!("conn {conn}: view {view} command {name}");
        t.command(name)?;
        Ok(self.render(conn, view))
    }

    /// `Request::TerminalScreen`: the console's ticking build.
    pub fn terminal(&mut self, conn: u64, view: u64, process: &str) -> Result<Response, String> {
        let v = self.views.get_mut(&(conn, view)).ok_or("No such view")?;
        if v.show != tracker::CONSOLE || process != tracker::PROCESS {
            return Err("That terminal isn't in the view".into());
        }
        v.told = false;
        let lines = tracker::screen(v.mounted_at.elapsed().as_secs());
        Ok(Response::TerminalScreen { lines, cols: 80, rows: 24 })
    }

    /// `Request::FileLines`: the console's log.
    pub fn file_lines(
        &self,
        conn: u64,
        view: u64,
        file: u32,
        start: u64,
        count: u32,
    ) -> Result<Response, String> {
        let v = self.views.get(&(conn, view)).ok_or("No such view")?;
        let log = [tracker::CONSOLE, super::desktop::LOG].contains(&v.show.as_str());
        if !log || file != tracker::FILE {
            return Err("That file isn't in the view".into());
        }
        let count = count.min(hal_remote_proto::MAX_FILE_LINES);
        let lines = tracker::file_lines(start, count);
        Ok(Response::FileLines {
            start,
            lines,
            total: tracker::FILE_LINES,
            done: true,
            language: None,
        })
    }

    /// Every two seconds: the consoles' terminals have new output. Each
    /// phone is told once until it asks for the screen.
    pub fn tick(&mut self) -> Vec<(u64, Vec<String>)> {
        let mut out = Vec::new();
        for ((conn, view), v) in &mut self.views {
            if v.show == tracker::CONSOLE && !v.told {
                v.told = true;
                let process = tracker::PROCESS.to_owned();
                out.push((*conn, vec![event(Event::TerminalOutput { view: *view, process })]));
            }
        }
        out
    }

    /// "Copied" is over.
    pub fn uncopy(&mut self, conn: u64, view: u64) -> Vec<String> {
        match self.views.get_mut(&(conn, view)) {
            Some(v) if v.copied => {
                v.copied = false;
                self.render(conn, view)
            }
            _ => Vec::new(),
        }
    }

    /// The scenes the connection lacks, then the tree.
    fn render(&mut self, conn: u64, view: u64) -> Vec<String> {
        let Some(v) = self.views.get_mut(&(conn, view)) else { return Vec::new() };
        let project = v.project.as_deref();
        let (plugin, nodes, scenes) = match v.show.as_str() {
            KITCHEN_SINK => {
                let (nodes, scenes) = kitchen_sink(v.width);
                ("fake".to_owned(), nodes, scenes)
            }
            CARD => ("fake".to_owned(), card(&v.props, v.width, v.taps), Vec::new()),
            panels::TASKS => {
                ("fake".to_owned(), panels::tasks(project, v.open.as_deref()).nodes, Vec::new())
            }
            panels::NOTES => {
                let link = serde_json::from_str::<serde_json::Value>(&v.props).ok();
                let link = link.as_ref().and_then(|p| p["link"].as_str());
                ("fake".to_owned(), panels::notes(project, link).nodes, Vec::new())
            }
            panels::FILES => ("fake".to_owned(), panels::files(project).nodes, Vec::new()),
            panels::GIT => ("fake.site".to_owned(), panels::git().nodes, Vec::new()),
            panels::SITE_CHECKS => {
                ("fake.site".to_owned(), panels::site_checks().nodes, Vec::new())
            }
            panels::USAGE => {
                let (tree, scenes) = usage::usage(&v.range, v.open.as_deref());
                ("fake".to_owned(), tree.nodes, scenes)
            }
            panels::ACTIVITY => {
                ("fake".to_owned(), usage::activity(v.thread.as_deref()).nodes, Vec::new())
            }
            panels::RUN => ("fake".to_owned(), usage::run(v.thread.as_deref()).nodes, Vec::new()),
            tracker::TRACKER => {
                let nodes = v.tracker.as_ref().map(Tracker::tree).unwrap_or_default();
                ("fake".to_owned(), nodes, Vec::new())
            }
            tracker::CONSOLE => ("fake".to_owned(), tracker::console(), Vec::new()),
            show if super::desktop::offers(show) => {
                let (plugin, tree) = super::desktop::tree(show, project);
                (plugin.to_owned(), tree.nodes, Vec::new())
            }
            _ => {
                let (nodes, scenes) = fence(&v.props, v.copied);
                (DIAGRAMS.to_owned(), nodes, scenes)
            }
        };
        v.rev += 1;
        v.slots = (nodes.iter())
            .filter_map(|n| match &n.kind {
                NodeKind::Slot { show, id, props } => {
                    Some((id.clone(), show.clone(), props.clone().unwrap_or_default()))
                }
                _ => None,
            })
            .collect();
        v.actions = nodes.iter().flat_map(|n| n.on.iter().map(|h| h.action.clone())).collect();
        v.link = nodes
            .iter()
            .flat_map(|n| &n.on)
            .find(|h| h.event == EventKind::Link)
            .map(|h| h.action.clone());
        for (_, scene) in &scenes {
            for shape in &scene.shapes {
                if let VectorShape::Hotspot(h) = shape {
                    v.actions.insert(h.action.clone());
                }
            }
        }
        let rev = v.rev;
        let mut frames = Vec::new();
        for (name, scene) in scenes {
            // The version is the scene's own hash: a new drawing, a new version.
            let version = hash(&serde_json::to_string(&scene).unwrap_or_default());
            if self.sent.insert((conn, view, format!("{plugin}/{name}"), version)) {
                frames.push(event(Event::Scene { plugin: plugin.clone(), name, version, scene }));
            }
        }
        frames.push(event(Event::View { view, rev, plugin, nodes }));
        // Its commands, after its tree, when they changed.
        if let Some(v) = self.views.get_mut(&(conn, view))
            && let Some(commands) = v.tracker.as_ref().map(Tracker::commands)
            && v.commands.as_ref() != Some(&commands)
        {
            v.commands = Some(commands.clone());
            frames.push(event(Event::ViewCommands { view, commands }));
        }
        frames
    }
}

fn hash(text: &str) -> u64 {
    // FNV-1a: stable across runs, unlike the std hasher.
    text.bytes()
        .fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

fn fence_props(props: &str) -> Option<(String, String)> {
    let value: serde_json::Value = serde_json::from_str(props).ok()?;
    Some((value["lang"].as_str()?.to_owned(), value["source"].as_str()?.to_owned()))
}

const GREPTILE_BADGE: &str = "https://greptile-static-assets.s3.amazonaws.com/badges/p1.svg?v=7";

/// A pull request's comments as GitHub writes them: a review bot's badges,
/// folded sections, inline HTML and a dependabot body.
const GITHUB_HTML: &str = concat!(
    "<h3>Greptile Summary</h3>\n\n",
    "<a href=\"https://example.com/finding\"><img alt=\"P1\" src=\"https://greptile-static-assets.s3.amazonaws.com/badges/p1.svg?v=7\" align=\"top\"></a> **Missing null check** in `load()`.<br>",
    "It reads <b>bold</b>, <i>italic</i>, <code>code</code>, <s>struck</s>, H<sub>2</sub>O and a <a href=\"https://example.com\">link</a>.\n\n",
    "<details><summary><b>Prompt To Fix With AI</b></summary>\n\n",
    "```markdown\nThis is a comment left during a code review.\n<img src=literal.png>\n```\n\n",
    "</details>\n\n",
    "<details open>\n<summary>Important Files Changed</summary>\n\n",
    "| Filename | Overview |\n|---|---|\n| src/a.rs | Adds <b>X</b><br>and Y |\n\n",
    "</details>\n\n",
    "<p align=\"center\"><img src=\"https://example.com/screenshot.png\" alt=\"A screenshot\" width=\"240\"></p>\n\n",
    "Bumps [serde](https://github.com/serde-rs/serde) from 1.0.1 to 1.0.2.\n",
    "<details>\n<summary>Commits</summary>\n<ul>\n",
    "<li><a href=\"https://github.com/serde-rs/serde/commit/abc\"><code>abc</code></a> Release 1.0.2</li>\n",
    "</ul>\n</details>\n<br />\n\n",
    "[![Dependabot compatibility score](https://dependabot-badges.githubapp.com/badges/compatibility_score?dependency-name=serde)](https://docs.github.com/)\n\n",
    "<img alt=\"A picture that won't load\" src=\"https://example.com/broken.png\">\n\n",
    "<!-- greptile_comment -->\n",
    "<sub>Reviewed by <a href=\"https://greptile.com\">Greptile</a></sub>",
);

// ---------------------------------------------------------------------------
// Building trees

/// A flat tree under construction; the root goes last.
#[derive(Default)]
pub struct Tree {
    pub nodes: Vec<ViewNode>,
}

impl Tree {
    pub fn add(&mut self, kind: NodeKind, style: Vec<Style>, children: Vec<u32>) -> u32 {
        self.nodes.push(ViewNode { style, children, ..ViewNode::new(kind) });
        (self.nodes.len() - 1) as u32
    }

    pub fn on(&mut self, node: u32, event: EventKind, action: &str) {
        self.nodes[node as usize].on.push(Handler { event, action: action.into() });
    }

    fn tooltip(&mut self, node: u32, tooltip: &str) {
        self.nodes[node as usize].tooltip = Some(tooltip.into());
    }

    fn id(&mut self, node: u32, id: &str) {
        self.nodes[node as usize].id = Some(id.into());
    }

    pub fn text(&mut self, content: &str, style: Vec<Style>) -> u32 {
        self.add(NodeKind::Text { content: content.into(), selectable: false }, style, vec![])
    }
}

fn token(name: &str) -> Color {
    Color::Token(name.into())
}

/// A fenced block as `hal.diagrams` draws it.
fn fence(props: &str, copied: bool) -> (Vec<ViewNode>, Vec<(String, VectorScene)>) {
    let mut t = Tree::default();
    let (lang, source) = fence_props(props).unwrap_or_default();
    let drawn = match lang.as_str() {
        "mermaid" if source.trim_start().starts_with("graph") && source.contains("-->") => {
            Ok(flowchart())
        }
        "vega-lite" if source.trim_start().starts_with('{') => Ok(bar_chart()),
        "mermaid" => Err("expected a graph with at least one edge (A --> B)"),
        _ => Err("this isn't a spec the fake host draws"),
    };
    // The header: the kind, then the buttons.
    let kind = t.text(
        if lang == "mermaid" { "Mermaid · flowchart" } else { "Vega-Lite · bar chart" },
        vec![],
    );
    let mut buttons = Vec::new();
    let button = |t: &mut Tree, icon: &str, action: &str, tip: &str, color: Option<&str>| {
        let i = t.add(
            NodeKind::Icon(icon.into()),
            vec![Style::W(Length::Px(16.0)), Style::H(Length::Px(16.0))],
            vec![],
        );
        let mut style = vec![
            Style::P(6.0),
            Style::Rounded(6.0),
            Style::Items(Align::Center),
            Style::Justify(Justify::Center),
        ];
        if let Some(c) = color {
            style.push(Style::TextColor(token(c)));
        }
        let b = t.add(NodeKind::Container, style, vec![i]);
        t.on(b, EventKind::Click, action);
        t.tooltip(b, tip);
        b
    };
    if drawn.is_ok() {
        buttons.push(button(&mut t, "maximize", "expand", "Expand", None));
        buttons.push(button(&mut t, "image", "copy-png", "Copy as PNG", None));
    }
    let (icon, tip, color) = if copied {
        ("check", "Copied source", Some("success"))
    } else {
        ("copy", "Copy source", None)
    };
    buttons.push(button(&mut t, icon, "copy", tip, color));
    let row = t.add(NodeKind::Container, vec![Style::FlexRow, Style::Gap(2.0)], buttons);
    let header = t.add(
        NodeKind::Container,
        vec![
            Style::FlexRow,
            Style::Items(Align::Center),
            Style::Justify(Justify::Between),
            Style::Pl(12.0),
            Style::Pr(6.0),
            Style::Py(2.0),
            Style::BorderB(1.0),
            Style::BorderColor(token("border")),
            Style::TextSize(12.0),
            Style::TextColor(token("text-faint")),
        ],
        vec![kind, row],
    );
    let mut scenes = Vec::new();
    let body = match drawn {
        Ok((name, scene)) => {
            let aspect = scene.width / scene.height;
            let picture = t.add(
                NodeKind::Vector(name.clone()),
                vec![
                    Style::W(Length::Fraction(1.0)),
                    Style::MaxW(Length::Px(scene.width)),
                    Style::AspectRatio(aspect),
                ],
                vec![],
            );
            scenes.push((name, scene));
            t.add(
                NodeKind::Container,
                vec![
                    Style::W(Length::Fraction(1.0)),
                    Style::P(12.0),
                    Style::FlexRow,
                    Style::Justify(Justify::Center),
                ],
                vec![picture],
            )
        }
        Err(why) => {
            let code = t.add(
                NodeKind::Text { content: source.clone(), selectable: true },
                vec![Style::Nowrap],
                vec![],
            );
            let scroller = t.add(
                NodeKind::Container,
                vec![
                    Style::Px(12.0),
                    Style::Py(8.0),
                    Style::Mono,
                    Style::TextSize(12.5),
                    Style::LineHeight(1.5),
                    Style::TextColor(token("text")),
                    Style::ScrollXOnly,
                ],
                vec![code],
            );
            t.id(scroller, "source");
            let note = t.text(&format!("Not drawn: {why}"), vec![]);
            let footer = t.add(
                NodeKind::Container,
                vec![
                    Style::Px(12.0),
                    Style::Py(6.0),
                    Style::BorderT(1.0),
                    Style::BorderColor(token("border")),
                    Style::TextSize(12.0),
                    Style::TextColor(token("text-faint")),
                ],
                vec![note],
            );
            t.add(
                NodeKind::Container,
                vec![Style::FlexCol, Style::W(Length::Fraction(1.0))],
                vec![scroller, footer],
            )
        }
    };
    t.add(
        NodeKind::Container,
        vec![
            Style::FlexCol,
            Style::W(Length::Fraction(1.0)),
            Style::Rounded(8.0),
            Style::Border(1.0),
            Style::BorderColor(token("border")),
            Style::Bg(token("code-bg")),
            Style::OverflowHidden,
        ],
        vec![header, body],
    );
    (t.nodes, scenes)
}

fn paint(fill: Option<Color>, stroke: Option<Color>, width: f32) -> VectorPaint {
    VectorPaint { fill, stroke, stroke_width: width, dash: None }
}

fn label(x: f32, y: f32, content: &str, color: Color) -> VectorShape {
    VectorShape::Text(VectorText {
        x,
        y,
        content: content.into(),
        size: 14.0,
        color,
        weight: Weight::Medium,
        mono: false,
        align: VectorAlign::Center,
    })
}

/// A two-node flowchart, A → B, A a hotspot.
fn flowchart() -> (String, VectorScene) {
    let boxed = |x: f32| {
        VectorShape::Rect(VectorRect {
            x,
            y: 20.0,
            w: 100.0,
            h: 44.0,
            radius: 6.0,
            paint: paint(Some(token("surface-raised")), Some(token("accent")), 1.5),
        })
    };
    let edge = VectorShape::Path(VectorPath {
        start: (130.0, 42.0),
        segments: vec![VectorSegment::CubicTo(((160.0, 42.0), (170.0, 42.0), (200.0, 42.0)))],
        closed: false,
        arrow: true,
        paint: VectorPaint {
            dash: Some((4.0, 3.0)),
            ..paint(None, Some(token("text-muted")), 1.5)
        },
    });
    let scene = VectorScene {
        width: 330.0,
        height: 84.0,
        fit: VectorFit::Contain,
        shapes: vec![
            boxed(30.0),
            boxed(200.0),
            edge,
            label(80.0, 42.0, "Start", token("text")),
            label(250.0, 42.0, "Done", token("text")),
            VectorShape::Hotspot(VectorHotspot {
                x: 30.0,
                y: 20.0,
                w: 100.0,
                h: 44.0,
                radius: 6.0,
                action: "node:A".into(),
                tooltip: "Start\nthe first step".into(),
            }),
        ],
    };
    ("diagram-flow".into(), scene)
}

/// Three bars, stretched to the box.
fn bar_chart() -> (String, VectorScene) {
    let bar = |x: f32, h: f32, series: &str| {
        VectorShape::Rect(VectorRect {
            x,
            y: 100.0 - h,
            w: 20.0,
            h,
            radius: 2.0,
            paint: paint(Some(token(series)), None, 0.0),
        })
    };
    let axis = VectorShape::Path(VectorPath {
        start: (0.0, 100.0),
        segments: vec![VectorSegment::LineTo((100.0, 100.0))],
        closed: false,
        arrow: false,
        paint: paint(None, Some(token("border-strong")), 1.0),
    });
    let dot = VectorShape::Circle(VectorCircle {
        x: 80.0,
        y: 10.0,
        radius: 4.0,
        paint: paint(Some(Color::Faded("accent".into(), 0.6)), None, 0.0),
    });
    let scene = VectorScene {
        width: 100.0,
        height: 100.0,
        fit: VectorFit::Stretch,
        shapes: vec![
            bar(10.0, 40.0, "series-1"),
            bar(40.0, 70.0, "series-2"),
            bar(70.0, 90.0, "series-3"),
            axis,
            dot,
        ],
    };
    ("chart-bars".into(), scene)
}

/// Every kind and style in the schema, for the apps' interpreters.
fn kitchen_sink(width: f32) -> (Vec<ViewNode>, Vec<(String, VectorScene)>) {
    let mut t = Tree::default();
    let mut sections = Vec::new();
    let heading = |t: &mut Tree, title: &str| {
        t.text(
            title,
            vec![Style::FontWeight(Weight::Semibold), Style::TextSize(15.0), Style::Mt(8.0)],
        )
    };

    // Text styles, inherited from a box.
    let h = heading(&mut t, "Text");
    let plain = t.text(&format!("Plain text, the view is {width} wide"), vec![]);
    let styled = [
        ("Bold", Style::FontWeight(Weight::Bold)),
        ("Light", Style::FontWeight(Weight::Light)),
        ("Medium", Style::FontWeight(Weight::Medium)),
        ("Italic", Style::Italic),
        ("Mono", Style::Mono),
        ("Underline", Style::Underline),
        ("Strikethrough", Style::Strikethrough),
        ("Muted", Style::TextColor(token("text-muted"))),
        ("Accent faded", Style::TextColor(Color::Faded("accent".into(), 0.6))),
        ("Literal red", Style::TextColor(Color::Rgba(0xff44_44ff))),
        ("Large", Style::TextSize(20.0)),
        ("Tall lines", Style::LineHeight(2.0)),
    ]
    .map(|(text, style)| t.text(text, vec![style]));
    let wrapped = t.add(
        NodeKind::Container,
        vec![Style::FlexRow, Style::FlexWrap, Style::Gap(8.0)],
        styled.to_vec(),
    );
    let truncated = t.text(
        "A long line that's cut short with an ellipsis rather than wrapping onto the next one",
        vec![Style::Truncate],
    );
    let nowrap = t.text("No wrap: this line runs on past the edge of its box", vec![Style::Nowrap]);
    let centred = t.text("Centred", vec![Style::TextCenter, Style::W(Length::Fraction(1.0))]);
    let right = t.text("Right", vec![Style::TextRight, Style::W(Length::Fraction(1.0))]);
    let selectable = t.add(
        NodeKind::Text { content: "Selectable inside a tappable box".into(), selectable: true },
        vec![],
        vec![],
    );
    let tappable = t.add(
        NodeKind::Container,
        vec![Style::P(8.0), Style::Bg(token("surface-raised")), Style::Rounded(6.0)],
        vec![selectable],
    );
    t.on(tappable, EventKind::Click, "kitchen:copy");
    t.on(tappable, EventKind::RightClick, "kitchen:menu");
    t.tooltip(tappable, "Tap to copy");
    let inherit = t.add(
        NodeKind::Container,
        vec![Style::FlexCol, Style::Gap(4.0), Style::TextColor(token("text"))],
        vec![plain, wrapped, truncated, nowrap, centred, right, tappable],
    );
    sections.extend([h, inherit]);

    // Markdown, with a link handler.
    let h = heading(&mut t, "Markdown");
    let md = t.add(
        NodeKind::Markdown(
            "**Bold**, *italic*, `code`, a [web link](https://example.com) and a [task](mention:task:T-1).\n\n- one\n- two\n\n```rust\nfn main() {}\n```".into(),
        ),
        vec![],
        vec![],
    );
    t.on(md, EventKind::Link, "link:");
    let web =
        t.add(NodeKind::WebMarkdown("Web markdown, drawn as **markdown**.".into()), vec![], vec![]);
    let github = t.add(NodeKind::WebMarkdown(GITHUB_HTML.into()), vec![], vec![]);
    // The badge stands in as the app's icon, the screenshot as itself; the
    // compatibility score has no ref (as from an older Mac) and the broken
    // one's fetch fails: both show their alt text.
    t.nodes[github as usize].images = [
        (GREPTILE_BADGE, "icon"),
        ("https://example.com/screenshot.png", "screenshot"),
        ("https://example.com/broken.png", "w:missing"),
    ]
    .into_iter()
    .map(|(target, image)| LinkedImage { target: target.into(), image: ImageRef(image.into()) })
    .collect();
    sections.extend([h, md, web, github]);

    // Icons, an image, a vector scene, a spinner.
    let h = heading(&mut t, "Icons, image, vector, spinner");
    let icons: Vec<u32> = ["copy", "check", "maximize", "image"]
        .iter()
        .map(|name| {
            t.add(
                NodeKind::Icon((*name).into()),
                vec![Style::W(Length::Px(20.0)), Style::H(Length::Px(20.0))],
                vec![],
            )
        })
        .collect();
    let tinted = t.add(
        NodeKind::Icon("check".into()),
        vec![
            Style::W(Length::Px(20.0)),
            Style::H(Length::Px(20.0)),
            Style::TextColor(token("success")),
        ],
        vec![],
    );
    let spinner = t.add(NodeKind::Spinner, vec![], vec![]);
    let mut row = icons;
    row.extend([tinted, spinner]);
    let icon_row = t.add(
        NodeKind::Container,
        vec![Style::FlexRow, Style::Gap(12.0), Style::Items(Align::Center)],
        row,
    );
    let image = t.add(
        NodeKind::Image(ImageRef("icon".into())),
        vec![
            Style::W(Length::Px(64.0)),
            Style::H(Length::Px(64.0)),
            Style::ObjectCover,
            Style::Rounded(8.0),
        ],
        vec![],
    );
    let (flow_name, flow) = flowchart();
    let vector = t.add(
        NodeKind::Vector(flow_name.clone()),
        vec![
            Style::W(Length::Fraction(1.0)),
            Style::AspectRatio(flow.width / flow.height),
            Style::PanZoom,
        ],
        vec![],
    );
    sections.extend([h, icon_row, image, vector]);

    // Layout: flex, grow and shrink, alignment, sizes, spacing, position.
    let h = heading(&mut t, "Layout");
    let swatch = |t: &mut Tree, label: &str, mut style: Vec<Style>| {
        let text = t.text(label, vec![Style::TextColor(token("app-bg"))]);
        style.extend([Style::Bg(token("accent")), Style::P(6.0), Style::Rounded(4.0)]);
        t.add(NodeKind::Container, style, vec![text])
    };
    let a = swatch(&mut t, "grow 1", vec![Style::Grow(1.0)]);
    let b = swatch(&mut t, "grow 2", vec![Style::Grow(2.0)]);
    let c = swatch(&mut t, "no shrink", vec![Style::Shrink(0.0), Style::SelfAlign(Align::End)]);
    let grow = t.add(
        NodeKind::Container,
        vec![
            Style::FlexRow,
            Style::Gap(6.0),
            Style::H(Length::Px(60.0)),
            Style::Items(Align::Start),
            Style::Justify(Justify::Around),
        ],
        vec![a, b, c],
    );
    let justify: Vec<u32> = [Justify::Start, Justify::Center, Justify::End, Justify::Between]
        .into_iter()
        .map(|j| {
            let x = swatch(&mut t, "a", vec![]);
            let y = swatch(&mut t, "b", vec![]);
            t.add(
                NodeKind::Container,
                vec![
                    Style::FlexRow,
                    Style::Justify(j),
                    Style::Items(Align::Baseline),
                    Style::Gap(4.0),
                ],
                vec![x, y],
            )
        })
        .collect();
    let justified = t.add(
        NodeKind::Container,
        vec![Style::FlexCol, Style::Gap(4.0), Style::Items(Align::Stretch)],
        justify,
    );
    let sized = swatch(
        &mut t,
        "sized",
        vec![
            Style::W(Length::Fraction(0.5)),
            Style::MinW(Length::Px(120.0)),
            Style::MaxW(Length::Px(240.0)),
            Style::H(Length::Auto),
            Style::MinH(Length::Px(30.0)),
            Style::MaxH(Length::Px(80.0)),
            Style::Mx(4.0),
            Style::My(2.0),
            Style::Mt(6.0),
            Style::Mr(1.0),
            Style::Mb(6.0),
            Style::Ml(1.0),
            Style::M(2.0),
            Style::Pt(4.0),
            Style::Pr(4.0),
            Style::Pb(4.0),
            Style::Pl(4.0),
            Style::Px(8.0),
            Style::Py(8.0),
        ],
    );
    let badge = t.text("absolute", vec![Style::TextSize(10.0)]);
    let pinned = t.add(
        NodeKind::Container,
        vec![
            Style::Absolute,
            Style::Top(4.0),
            Style::Right(4.0),
            Style::Bg(token("danger")),
            Style::Px(4.0),
            Style::Rounded(8.0),
        ],
        vec![badge],
    );
    let corner = t.add(
        NodeKind::Container,
        vec![
            Style::Absolute,
            Style::Bottom(4.0),
            Style::Left(4.0),
            Style::W(Length::Px(8.0)),
            Style::H(Length::Px(8.0)),
            Style::Bg(token("success")),
            Style::Rounded(4.0),
        ],
        vec![],
    );
    let inset = t.add(
        NodeKind::Container,
        vec![
            Style::Absolute,
            Style::Inset(30.0),
            Style::Border(1.0),
            Style::BorderColor(token("border-strong")),
        ],
        vec![],
    );
    let positioned = t.add(
        NodeKind::Container,
        vec![
            Style::Relative,
            Style::H(Length::Px(90.0)),
            Style::Bg(token("surface")),
            Style::Rounded(8.0),
        ],
        vec![pinned, corner, inset],
    );
    sections.extend([h, grow, justified, sized, positioned]);

    // Looks: backgrounds, borders, shadow, opacity, scrolling.
    let h = heading(&mut t, "Look");
    let gradient = t.add(
        NodeKind::Container,
        vec![
            Style::H(Length::Px(40.0)),
            Style::BgGradient(Gradient {
                angle: 90.0,
                start: token("accent"),
                start_at: 0.0,
                end: Color::Faded("accent".into(), 0.0),
                end_at: 1.0,
            }),
            Style::Rounded(8.0),
        ],
        vec![],
    );
    let edges = t.add(
        NodeKind::Container,
        vec![
            Style::H(Length::Px(30.0)),
            Style::BorderT(1.0),
            Style::BorderR(2.0),
            Style::BorderB(3.0),
            Style::BorderL(4.0),
            Style::BorderColor(token("accent")),
        ],
        vec![],
    );
    let shadow = swatch(&mut t, "shadow, opacity 0.6", vec![Style::Shadow, Style::Opacity(0.6)]);
    let chips: Vec<u32> =
        (1..=12).map(|i| swatch(&mut t, &format!("chip {i}"), vec![Style::Shrink(0.0)])).collect();
    let scroll_x =
        t.add(NodeKind::Container, vec![Style::FlexRow, Style::Gap(6.0), Style::ScrollX], chips);
    t.id(scroll_x, "chips");
    let lines: Vec<u32> =
        (1..=10).map(|i| t.text(&format!("Line {i} of a box that scrolls"), vec![])).collect();
    let scroll_y = t.add(
        NodeKind::Container,
        vec![Style::FlexCol, Style::H(Length::Px(80.0)), Style::ScrollY, Style::OverflowHidden],
        lines,
    );
    t.id(scroll_y, "lines");
    sections.extend([h, gradient, edges, shadow, scroll_x, scroll_y]);

    // Panels in slots: each a view of its own, mounted by the phone. One as
    // tall as it draws itself, one in a fixed box, and one that would show
    // the kitchen sink inside itself and one without a phone layout (both
    // refused).
    let h = heading(&mut t, "Panels in slots");
    let slot = |t: &mut Tree, id: &str, show: &str, props: &str, style: Vec<Style>| {
        let kind = NodeKind::Slot { show: show.into(), id: id.into(), props: Some(props.into()) };
        let n = t.add(kind, style, vec![]);
        t.id(n, &format!("slot-{id}"));
        n
    };
    let fit =
        slot(&mut t, "fit", CARD, r#"{"title":"Fits its content"}"#, vec![Style::H(Length::Auto)]);
    let fixed = slot(
        &mut t,
        "fixed",
        CARD,
        r#"{"title":"In a 120 dp box"}"#,
        vec![Style::H(Length::Px(120.0)), Style::W(Length::Fraction(1.0))],
    );
    let recursive = slot(&mut t, "self", KITCHEN_SINK, "", vec![Style::H(Length::Auto)]);
    let mac_only = slot(&mut t, "mac", MAC_ONLY, "", vec![Style::H(Length::Auto)]);
    sections.extend([h, fit, fixed, recursive, mac_only]);

    // Kinds the phone doesn't draw (yet), and what an older Mac sends for
    // the interactive ones (inputs without a value, lists without rows, the
    // old terminal and file kinds): placeholders. The interactive kinds
    // themselves are in `panel:fake/tracker` and `panel:fake/console`.
    let h = heading(&mut t, "Not on the phone, or from an older Mac");
    let child = t.text("a child left out", vec![]);
    let later = [
        NodeKind::TextInput {
            id: "i".into(),
            placeholder: "Type…".into(),
            max_lines: 4,
            value: None,
            edit: 0,
            reset: 0,
            intercept: vec![],
        },
        NodeKind::List {
            id: "l".into(),
            items: vec!["a".into(), "b".into()],
            follow_tail: false,
            rows: false,
        },
        NodeKind::Slot { show: "panel:fake/other".into(), id: "s".into(), props: None },
        NodeKind::Terminal,
        NodeKind::FileView,
        NodeKind::Unknown(hal_remote_proto::view::Other),
    ];
    let mut placeholders: Vec<u32> =
        later.into_iter().map(|kind| t.add(kind, vec![], vec![])).collect();
    // One with a child, which the core drops.
    t.nodes[placeholders[1] as usize].children = vec![child];
    placeholders.insert(0, h);
    sections.extend(placeholders);

    let root =
        t.add(NodeKind::Container, vec![Style::FlexCol, Style::Gap(8.0), Style::P(12.0)], sections);
    t.id(root, "kitchen-sink");
    (t.nodes, vec![(flow_name, flow)])
}

/// `panel:fake/card`: its props' title, the width it's drawn at, and a
/// button counting taps (its own actions, not its parent's).
fn card(props: &str, width: f32, taps: u32) -> Vec<ViewNode> {
    let props: serde_json::Value = serde_json::from_str(props).unwrap_or_default();
    let title = props["title"].as_str().unwrap_or("A card");
    let mut t = Tree::default();
    let icon =
        t.add(NodeKind::Icon("list".into()), vec![Style::TextColor(token("accent"))], vec![]);
    let name = t.text(title, vec![Style::FontWeight(Weight::Semibold)]);
    let head = t.add(
        NodeKind::Container,
        vec![Style::FlexRow, Style::Gap(6.0), Style::Items(Align::Center)],
        vec![icon, name],
    );
    let size = t.text(
        &format!("panel:fake/card, mounted {width} wide"),
        vec![Style::TextSize(12.0), Style::TextColor(token("text-muted"))],
    );
    let label = t.text(&format!("Tapped {taps} times"), vec![]);
    let button = t.add(
        NodeKind::Container,
        vec![
            Style::Px(10.0),
            Style::Py(6.0),
            Style::Rounded(6.0),
            Style::Bg(token("accent-soft")),
            Style::SelfAlign(Align::Start),
        ],
        vec![label],
    );
    t.on(button, EventKind::Click, "card:tap");
    t.add(
        NodeKind::Container,
        vec![
            Style::FlexCol,
            Style::Gap(6.0),
            Style::P(10.0),
            Style::Rounded(8.0),
            Style::Border(1.0),
            Style::BorderColor(token("border")),
            Style::Bg(token("surface")),
            Style::W(Length::Fraction(1.0)),
        ],
        vec![head, size, button],
    );
    t.nodes
}

// ---------------------------------------------------------------------------
// Icons

/// A 24×24 stroke icon in the text color, as the Mac's are.
pub fn icon(name: &str) -> Option<VectorScene> {
    let stroke = || paint(None, Some(token("current")), 2.0);
    let line = |points: &[(f32, f32)]| {
        VectorShape::Path(VectorPath {
            start: points[0],
            segments: points[1..].iter().map(|p| VectorSegment::LineTo(*p)).collect(),
            closed: false,
            arrow: false,
            paint: stroke(),
        })
    };
    let outline = |points: &[(f32, f32)]| {
        VectorShape::Path(VectorPath {
            start: points[0],
            segments: points[1..].iter().map(|p| VectorSegment::LineTo(*p)).collect(),
            closed: true,
            arrow: false,
            paint: stroke(),
        })
    };
    let rect = |x: f32, y: f32, w: f32, h: f32, radius: f32| {
        VectorShape::Rect(VectorRect { x, y, w, h, radius, paint: stroke() })
    };
    let shapes = match name {
        "copy" => vec![
            rect(8.0, 8.0, 13.0, 13.0, 2.0),
            line(&[
                (16.0, 8.0),
                (16.0, 5.0),
                (14.0, 3.0),
                (5.0, 3.0),
                (3.0, 5.0),
                (3.0, 14.0),
                (5.0, 16.0),
                (8.0, 16.0),
            ]),
        ],
        "check" => vec![line(&[(20.0, 6.0), (9.0, 17.0), (4.0, 12.0)])],
        "circle-check" => vec![
            VectorShape::Circle(VectorCircle { x: 12.0, y: 12.0, radius: 9.0, paint: stroke() }),
            line(&[(16.0, 9.0), (11.0, 15.0), (8.0, 12.0)]),
        ],
        "orchestra" => vec![
            VectorShape::Circle(VectorCircle { x: 12.0, y: 17.5, radius: 2.5, paint: stroke() }),
            rect(3.0, 7.0, 1.0, 1.0, 0.5),
            rect(8.0, 4.0, 1.0, 1.0, 0.5),
            rect(15.0, 4.0, 1.0, 1.0, 0.5),
            rect(20.0, 7.0, 1.0, 1.0, 0.5),
        ],
        "cpu" => vec![
            rect(5.0, 5.0, 14.0, 14.0, 2.0),
            rect(9.0, 9.0, 6.0, 6.0, 1.0),
            line(&[(9.0, 2.0), (9.0, 5.0)]),
            line(&[(15.0, 2.0), (15.0, 5.0)]),
            line(&[(9.0, 19.0), (9.0, 22.0)]),
            line(&[(15.0, 19.0), (15.0, 22.0)]),
        ],
        "terminal" => vec![
            rect(3.0, 4.0, 18.0, 16.0, 2.0),
            line(&[(7.0, 9.0), (10.0, 12.0), (7.0, 15.0)]),
            line(&[(12.0, 15.0), (17.0, 15.0)]),
        ],
        "list" => vec![
            line(&[(8.0, 6.0), (21.0, 6.0)]),
            line(&[(8.0, 12.0), (21.0, 12.0)]),
            line(&[(8.0, 18.0), (21.0, 18.0)]),
            line(&[(3.0, 6.0), (4.0, 6.0)]),
            line(&[(3.0, 12.0), (4.0, 12.0)]),
            line(&[(3.0, 18.0), (4.0, 18.0)]),
        ],
        "file" => vec![
            outline(&[
                (14.0, 2.0),
                (6.0, 2.0),
                (4.0, 4.0),
                (4.0, 20.0),
                (6.0, 22.0),
                (18.0, 22.0),
                (20.0, 20.0),
                (20.0, 8.0),
            ]),
            line(&[(14.0, 2.0), (14.0, 8.0), (20.0, 8.0)]),
        ],
        "folder" => vec![outline(&[
            (4.0, 20.0),
            (20.0, 20.0),
            (22.0, 18.0),
            (22.0, 8.0),
            (20.0, 6.0),
            (12.0, 6.0),
            (10.0, 3.0),
            (4.0, 3.0),
            (2.0, 5.0),
            (2.0, 18.0),
        ])],
        "git-branch" => vec![
            line(&[(6.0, 3.0), (6.0, 15.0)]),
            VectorShape::Circle(VectorCircle { x: 18.0, y: 6.0, radius: 3.0, paint: stroke() }),
            VectorShape::Circle(VectorCircle { x: 6.0, y: 18.0, radius: 3.0, paint: stroke() }),
            line(&[(18.0, 9.0), (18.0, 11.0), (9.0, 18.0)]),
        ],
        "git-merge" => vec![
            line(&[(6.0, 9.0), (6.0, 21.0)]),
            VectorShape::Circle(VectorCircle { x: 6.0, y: 6.0, radius: 3.0, paint: stroke() }),
            VectorShape::Circle(VectorCircle { x: 18.0, y: 18.0, radius: 3.0, paint: stroke() }),
            // A quarter circle around (15, 9), from the trunk to the circle.
            line(&[
                (6.0, 9.0),
                (6.31, 11.33),
                (7.21, 13.5),
                (8.64, 15.36),
                (10.5, 16.79),
                (12.67, 17.69),
                (15.0, 18.0),
            ]),
        ],
        "chevron-left" => vec![line(&[(15.0, 18.0), (9.0, 12.0), (15.0, 6.0)])],
        "x" => vec![line(&[(18.0, 6.0), (6.0, 18.0)]), line(&[(6.0, 6.0), (18.0, 18.0)])],
        "maximize" => vec![
            line(&[(15.0, 3.0), (21.0, 3.0), (21.0, 9.0)]),
            line(&[(9.0, 21.0), (3.0, 21.0), (3.0, 15.0)]),
            line(&[(21.0, 3.0), (14.0, 10.0)]),
            line(&[(3.0, 21.0), (10.0, 14.0)]),
        ],
        "image" => vec![
            rect(3.0, 3.0, 18.0, 18.0, 2.0),
            VectorShape::Circle(VectorCircle { x: 9.0, y: 9.0, radius: 2.0, paint: stroke() }),
            line(&[(21.0, 15.0), (16.0, 10.0), (5.0, 21.0)]),
        ],
        // The generic icon, for a plugin icon the Mac doesn't have.
        "tool" => vec![
            line(&[(14.0, 6.0), (18.0, 2.0), (22.0, 6.0), (18.0, 10.0), (14.0, 6.0)]),
            line(&[(14.0, 6.0), (3.0, 17.0), (7.0, 21.0), (18.0, 10.0)]),
        ],
        "bot" => vec![
            rect(4.0, 8.0, 16.0, 12.0, 2.0),
            line(&[(12.0, 8.0), (12.0, 4.0)]),
            line(&[(9.0, 13.0), (9.0, 15.0)]),
            line(&[(15.0, 13.0), (15.0, 15.0)]),
        ],
        // A plugin's own (`register-icon`), as the Pi plugin registers: a π.
        "hal.pi/pi" => vec![
            line(&[(4.0, 7.0), (20.0, 7.0)]),
            line(&[(9.0, 7.0), (7.0, 19.0)]),
            line(&[(15.0, 7.0), (15.0, 17.0), (18.0, 19.0)]),
        ],
        // Another plugin's name: a Mac without that plugin draws the generic one.
        name if name.contains('/') => return icon("tool"),
        _ => return None,
    };
    Some(VectorScene { width: 24.0, height: 24.0, fit: VectorFit::Contain, shapes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_action_copies_and_shows_copied_and_forged_ones_are_refused() {
        let mut views = Views::default();
        let props =
            serde_json::json!({"lang": "mermaid", "source": "graph TD\nA --> B"}).to_string();
        let frames = views.mount(1, 7, FENCE.into(), props, 360.0, None, None).unwrap();
        assert_eq!(frames.len(), 2, "the scene, then the tree");
        assert!(frames[0].contains("\"scene\""));
        assert!(views.action(1, 7, "rm -rf").is_err());
        assert!(views.action(2, 7, "copy").is_err(), "another connection's view");
        let acted = views.action(1, 7, "copy").unwrap();
        assert!(acted.uncopy_later);
        assert!(acted.frames[0].contains("copy_text"));
        assert!(acted.frames.last().unwrap().contains("\"check\""));
        assert_eq!(acted.frames.len(), 2, "the scene isn't sent again");
        assert!(views.uncopy(1, 7).last().unwrap().contains("\"copy\""));
        // The hotspot's action is taken.
        assert!(views.action(1, 7, "node:A").is_ok());
    }

    #[test]
    fn the_kitchen_sinks_slots_mount_cards_and_not_itself() {
        let mut views = Views::default();
        views.mount(1, 1, KITCHEN_SINK.into(), String::new(), 360.0, None, None).unwrap();
        let slot = |id: &str| SlotOf { parent: 1, id: id.into() };
        let props = r#"{"title":"Fits its content"}"#.to_owned();
        let frames =
            views.mount_slot(1, 2, slot("fit"), CARD.into(), props.clone(), 300.0).unwrap();
        assert!(frames[0].contains("Fits its content"), "{frames:?}");
        assert!(views.action(1, 2, "card:tap").unwrap().frames[0].contains("Tapped 1 times"));
        assert!(views.action(1, 1, "card:tap").is_err(), "the card's, not its parent's");
        let other = views.mount_slot(1, 3, slot("fit"), CARD.into(), "{}".into(), 300.0);
        assert!(other.unwrap_err().contains("no slot"));
        let itself =
            views.mount_slot(1, 3, slot("self"), KITCHEN_SINK.into(), String::new(), 300.0);
        assert!(itself.unwrap_err().contains("inside itself"));
        let mac = views.mount_slot(1, 3, slot("mac"), MAC_ONLY.into(), String::new(), 300.0);
        assert!(mac.unwrap_err().contains("no phone layout"));
        let orphan =
            views.mount_slot(1, 4, SlotOf { parent: 9, id: "fit".into() }, CARD.into(), props, 1.0);
        assert!(orphan.unwrap()[0].contains("not_offered"));
        views.unmount(1, 1);
        assert!(views.action(1, 2, "card:tap").is_err(), "gone with its parent");
    }

    #[test]
    fn a_view_mounted_again_gets_its_scene_again() {
        let mut views = Views::default();
        let props =
            serde_json::json!({"lang": "mermaid", "source": "graph TD\nA --> B"}).to_string();
        let mount = |views: &mut Views, view: u64| {
            views.mount(1, view, FENCE.into(), props.clone(), 360.0, None, None).unwrap()
        };
        assert!(mount(&mut views, 7)[0].contains("\"scene\""));
        // Another view of the same block on the same connection: its own.
        assert!(mount(&mut views, 8)[0].contains("\"scene\""));
        views.unmount(1, 7);
        let again = mount(&mut views, 7);
        assert_eq!(again.len(), 2, "the scene, then the tree");
        assert!(again[0].contains("\"scene\""));
    }

    #[test]
    fn every_icon_the_trees_use_exists() {
        let props =
            serde_json::json!({"lang": "mermaid", "source": "graph TD\nA --> B"}).to_string();
        let (mut nodes, _) = fence(&props, false);
        nodes.extend(fence(&props, true).0);
        nodes.extend(kitchen_sink(300.0).0);
        nodes.extend(panels::tasks(Some(panels::SITE), None).nodes);
        nodes.extend(panels::tasks(Some(panels::SITE), Some("T-w1ab")).nodes);
        nodes.extend(panels::site_checks().nodes);
        nodes.extend(panels::files(Some(panels::SITE)).nodes);
        nodes.extend(panels::git().nodes);
        nodes.extend(usage::usage("7d", None).0.nodes);
        nodes.extend(usage::usage("7d", Some("opus")).0.nodes);
        nodes.extend(Tracker::new().tree());
        nodes.extend(tracker::console());
        for node in nodes {
            if let NodeKind::Icon(name) = &node.kind {
                assert!(icon(name).is_some(), "{name}");
            }
        }
        for name in panels::offers().iter().filter_map(|p| p.icon.as_deref()) {
            assert!(icon(name).is_some(), "a panel's {name}");
        }
    }

    #[test]
    fn the_tracker_takes_input_rows_commands_and_starts_threads() {
        let mut views = Views::default();
        let project = Some(panels::SITE.to_owned());
        let mount = views.mount(1, 1, tracker::TRACKER.into(), String::new(), 360.0, project, None);
        let frames = mount.unwrap();
        assert!(frames[0].contains(r#""t":"split""#) && frames[0].contains("Detail"));
        assert!(frames[1].contains("view_commands") && frames[1].contains("Show done issues"));
        // Rows on request, and their taps are taken.
        let rows = views.list_rows(1, 1, "issues", &["F-2@1".into(), "nope".into()]).unwrap();
        assert!(rows[0].contains("list_rows") && rows[0].contains("Signup form validation"));
        assert!(!rows[0].contains("nope"));
        assert!(views.action(1, 1, "open:F-2").is_ok());
        // The filter narrows the list; a submit adds an issue and clears.
        let filtered = views
            .input(
                1,
                1,
                Edit {
                    input: "filter",
                    text: "signup",
                    seq: 1,
                    reset: 0,
                    event: InputEvent::Changed,
                },
            )
            .unwrap()
            .concat();
        assert!(filtered.contains(r#""items":["F-2@1*"]"#), "{filtered}");
        views
            .input(
                1,
                1,
                Edit { input: "filter", text: "", seq: 2, reset: 0, event: InputEvent::Changed },
            )
            .unwrap();
        let added = views
            .input(
                1,
                1,
                Edit {
                    input: "new",
                    text: "Write docs",
                    seq: 1,
                    reset: 0,
                    event: InputEvent::Submit,
                },
            )
            .unwrap()
            .concat();
        assert!(added.contains("Write docs") && added.contains(r#""reset":1"#), "{added}");
        assert!(
            views
                .input(
                    1,
                    1,
                    Edit { input: "nope", text: "x", seq: 1, reset: 0, event: InputEvent::Changed }
                )
                .is_err()
        );
        // The picker opens as an overlay that closes from outside.
        let picker = views.action(1, 1, "picker").unwrap().frames.concat();
        assert!(picker.contains("overlay") && picker.contains("picker:close"));
        let done = views.action(1, 1, "status:done").unwrap().frames.concat();
        assert!(!done.contains("overlay"));
        // Commands: the toggle shows in the next commands.
        let toggled = views.command(1, 1, "show-done").unwrap().concat();
        assert!(toggled.contains(r#""on":false"#), "{toggled}");
        assert!(views.command(1, 1, "nope").is_err());
        // A refused capability, and a thread to open.
        let checks = views.action(1, 1, "checks").unwrap();
        assert!(checks.frames[0].contains("capability_refused"));
        views.action(1, 1, "open:F-2").unwrap();
        let start = views.action(1, 1, "start:F-2").unwrap();
        assert_eq!(
            start.start_thread,
            Some((Some(panels::SITE.to_owned()), "F-2: Signup form validation".into()))
        );
    }

    #[test]
    fn the_console_serves_its_screen_and_file_and_ticks_once_until_asked() {
        let mut views = Views::default();
        let project = Some(panels::SITE.to_owned());
        views.mount(1, 2, tracker::CONSOLE.into(), String::new(), 360.0, project, None).unwrap();
        assert_eq!(views.tick().len(), 1);
        assert!(views.tick().is_empty(), "told once");
        let Ok(Response::TerminalScreen { lines, .. }) = views.terminal(1, 2, tracker::PROCESS)
        else {
            panic!()
        };
        assert!(lines[0].starts_with("$ cargo build"));
        assert_eq!(views.tick().len(), 1, "told again once asked");
        let Ok(Response::FileLines { lines, total, .. }) =
            views.file_lines(1, 2, tracker::FILE, 1995, 500)
        else {
            panic!()
        };
        assert_eq!((lines.len(), total), (5, tracker::FILE_LINES));
        assert!(views.file_lines(1, 2, 9, 0, 1).is_err());
    }

    #[test]
    fn panels_mount_for_their_projects_and_tasks_opens_an_issue() {
        let mut views = Views::default();
        let mount = |views: &mut Views, view: u64, show: &str, project: Option<&str>| {
            let project = project.map(str::to_owned);
            views.mount(1, view, show.into(), String::new(), 360.0, project, None)
        };
        assert!(
            mount(&mut views, 1, panels::SITE_CHECKS, Some("/Users/demo/halicarnassus")).is_err()
        );
        assert!(mount(&mut views, 1, panels::SITE_CHECKS, None).is_err());
        assert!(mount(&mut views, 1, panels::SITE_CHECKS, Some(panels::SITE)).is_ok());
        assert!(mount(&mut views, 2, "panel:fake/nope", None).is_err());
        let list = mount(&mut views, 3, panels::TASKS, Some(panels::SITE)).unwrap();
        assert!(list[0].contains("Landing page hero copy") && list[0].contains("open:T-w1ab"));
        assert!(views.action(1, 3, "open:T-ex6p").is_err(), "another project's issue");
        let open = views.action(1, 3, "open:T-w1ab").unwrap();
        assert!(open.frames[0].contains("All issues"));
        assert!(!views.action(1, 3, "back").unwrap().frames[0].contains("All issues"));
        assert!(mount(&mut views, 4, panels::NOTES, None).is_err(), "a project panel needs one");
        assert!(mount(&mut views, 5, panels::FILES, Some("/Users/demo/halicarnassus")).is_ok());
        assert!(mount(&mut views, 6, panels::GIT, Some("/Users/demo/halicarnassus")).is_err());
        let git = mount(&mut views, 7, panels::GIT, Some(panels::SITE)).unwrap();
        assert!(git[0].contains("2 commits ahead"));
    }

    #[test]
    fn before_the_catalog_mounts_are_not_offered_then_they_draw() {
        let mut views = Views::default();
        views.withhold(true);
        assert_eq!(views.catalog(), Catalog::default());
        let gone =
            views.mount(1, 1, panels::TASKS.into(), String::new(), 360.0, site(), None).unwrap();
        assert_eq!(gone.len(), 1);
        assert!(gone[0].contains("view_gone") && gone[0].contains("\"not_offered\":true"));
        views.withhold(false);
        let run = |views: &Views| {
            let panels = views.catalog().panels;
            panels.into_iter().find(|p| p.reference() == panels::RUN).unwrap().threads
        };
        assert_eq!(views.catalog().panels.len(), catalog().panels.len());
        assert_eq!(run(&views), Some(Vec::new()), "no coordinator yet");
        views.lead("t-1");
        assert_eq!(run(&views), Some(vec!["t-1".to_owned()]));
        let tree =
            views.mount(1, 1, panels::TASKS.into(), String::new(), 360.0, site(), None).unwrap();
        assert!(tree[0].contains("\"view\""), "the view is mounted now: {tree:?}");
    }

    fn site() -> Option<String> {
        Some(panels::SITE.to_owned())
    }

    #[test]
    fn usage_mounts_app_wide_and_its_pills_and_rows_work() {
        let mut views = Views::default();
        let mount = |views: &mut Views, view, project: Option<String>, thread: Option<&str>| {
            let thread = thread.map(str::to_owned);
            views.mount(1, view, panels::USAGE.into(), String::new(), 360.0, project, thread)
        };
        assert!(mount(&mut views, 1, site(), None).is_err(), "an app panel takes no project");
        assert!(mount(&mut views, 1, None, Some("t")).is_err(), "nor a thread");
        let frames = mount(&mut views, 1, None, None).unwrap();
        let scenes = frames.iter().filter(|f| f.contains("\"event\":\"scene\"")).count();
        assert_eq!(scenes, 2, "two charts");
        let tree = frames.last().unwrap();
        assert!(tree.contains("range:30d") && tree.contains("open:opus"));
        let wider = views.action(1, 1, "range:30d").unwrap();
        assert!(
            wider.frames.last().unwrap().contains("7800k"),
            "30 days is 4x: {:?}",
            wider.frames
        );
        assert!(wider.frames.iter().all(|f| !f.contains("usage-daily\",\"version")), "same scene");
        let open = views.action(1, 1, "open:opus").unwrap();
        assert!(open.frames.last().unwrap().contains("All models"));
        assert!(open.frames.iter().any(|f| f.contains("usage-opus")), "its own chart");
        assert!(!views.action(1, 1, "back").unwrap().frames.last().unwrap().contains("All models"));
    }

    #[test]
    fn activity_needs_a_thread_and_shows_it() {
        let mut views = Views::default();
        let mount = |views: &mut Views, view, project: Option<String>, thread: Option<&str>| {
            let thread = thread.map(str::to_owned);
            views.mount(1, view, panels::ACTIVITY.into(), String::new(), 360.0, project, thread)
        };
        assert!(mount(&mut views, 1, site(), None).is_err());
        let tree = mount(&mut views, 1, site(), Some("t-42")).unwrap();
        assert!(tree[0].contains("thread t-42"));
    }
}
