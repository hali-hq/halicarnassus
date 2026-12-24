//! Plugin views on the phone: the node schema a mounted view's tree arrives
//! in ([`crate::Event::View`]), and the vector scenes it names
//! ([`crate::Event::Scene`]).
//!
//! These mirror the plugin contract's `node`, `style` and `vector-scene`
//! (`plugins/sdk/wit/halicarnassus.wit`), but they're the protocol's own
//! types: the Mac converts to them, so the contract can grow without breaking
//! phones built earlier. Every enum has an `Unknown` arm a newer Mac's
//! additions read as, and enums with data are adjacently tagged
//! (`{"t": "gap", "v": 8}`), so `Unknown` swallows those too.
//!
//! Sizes are the phone's dp, which the Mac treats as its px.

use serde::{Deserialize, Serialize};

use crate::{ImageRef, LinkedImage};

/// What sort of screen a view is drawn for. Plugins see it in `view-info`
/// and may draw a phone layout on purpose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormFactor {
    Desktop,
    #[default]
    Phone,
    Tablet,
    /// One this peer doesn't know yet: the Mac treats it as a phone.
    #[serde(other)]
    Unknown,
}

/// What the Mac's plugins offer the phone ([`crate::Event::Catalog`]), or,
/// as a **computer catalog** ([`crate::Welcome::computer_catalog`],
/// [`crate::Event::ComputerCatalog`]), what its window offers another
/// computer: every panel its pane picker lists and every extension of its
/// extension points, each with its placement ([`PanelOffer::extension_point`]).
/// A computer catalog has no fences or links, and its mounts are checked
/// with [`Catalog::offers_desktop`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    /// Languages of fenced code blocks a running plugin draws, as the Mac
    /// resolves them (a user's plugin wins over a built-in).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fences: Vec<FenceClaim>,
    /// Panels a running plugin draws a phone layout for, by title. Empty
    /// from an older Mac.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub panels: Vec<PanelOffer>,
    /// Web links running plugins show themselves (`manifest.links`), in the
    /// Mac's load order, each with the phone panel that shows it, if any.
    /// Empty from an older Mac.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<LinkOffer>,
    /// Only in a computer catalog: what running plugins publish for the
    /// host's own pane picker (`publish-catalog`), each a reference one of
    /// its panels shows (`hal.changes.pane:new`, `hal.git-history:<repo>`),
    /// in the order they published them. A phone's catalog never has them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<EntryOffer>,
    /// Desktop only: the selected viewer of each offered reference kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub viewers: Vec<ViewerOffer>,
}

/// The panel a paired computer uses for a kind of concrete reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerOffer {
    pub kind: String,
    /// Qualified panel, `<plugin>/<panel>`.
    pub panel: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// Whether `reference` is a launcher (`<kind>:new`): the id after the first `:` is `new`.
pub fn is_launcher(reference: &str) -> bool {
    reference.split_once(':').is_some_and(|(_, id)| id == "new")
}

impl Catalog {
    /// Whether it offers the phone `show` (the reference it mounts) for
    /// `project` and `thread`, by the panel's [scope](PanelOffer::scope):
    /// an app panel with neither, a project panel in a project it
    /// [serves](PanelOffer::serves) and no thread, a thread panel with a
    /// thread (and a project it serves, when given or when it's a scoped
    /// project plugin's). A code block's panel takes neither and is named as
    /// its claim does ([`FenceClaim::reference`]). The Mac checks mounts with
    /// this, and the phone which views to mount again.
    pub fn offers(&self, show: &str, project: Option<&str>, thread: Option<&str>) -> bool {
        match self.panels.iter().find(|p| p.reference() == show) {
            Some(panel) => panel.mounts_with(project, thread),
            None => {
                project.is_none()
                    && thread.is_none()
                    && self.fences.iter().any(|f| f.reference() == show)
            }
        }
    }

    /// Whether a computer catalog ([`crate::Welcome::computer_catalog`])
    /// offers `show` as a desktop mount with this project and thread: one
    /// of its panels, or an extension's [summary](PanelOffer::summary), that
    /// [serves](PanelOffer::serves) `project` (a scoped project plugin's
    /// needs one). A desktop panel takes whatever context the client opens
    /// it in (none, a project, or a thread and its project), as a pane of
    /// the host's window does: its [scope](PanelOffer::scope) places it,
    /// it doesn't restrict the mount. Code blocks aren't offered.
    pub fn offers_desktop(&self, show: &str, project: Option<&str>) -> bool {
        self.desktop_offer(show, project).is_some()
    }

    /// Whether the pane picker in `project` lists the exact published reference `show`.
    pub fn offers_entry(&self, show: &str, project: Option<&str>) -> bool {
        self.entries_for(project).any(|e| e.reference == show)
    }

    /// The offer [`Self::offers_desktop`] goes by, and the plugin and panel
    /// `show` mounts (an extension's summary is its own panel).
    pub fn desktop_offer(&self, show: &str, project: Option<&str>) -> Option<(&PanelOffer, &str)> {
        let serves = |p: &PanelOffer| match (&p.project, project) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(_), Some(q)) => p.serves(q),
        };
        let panel = show.strip_prefix("panel:")?;
        let (plugin, name) = panel.split_once('/')?;
        self.panels.iter().filter(|p| p.plugin == plugin && serves(p)).find_map(|p| {
            if p.panel == name {
                Some((p, p.panel.as_str()))
            } else {
                p.summary.as_deref().filter(|s| *s == name).map(|s| (p, s))
            }
        })
    }

    /// The panels a computer catalog places at extension point `point`, as
    /// the host's window orders them: by [order](PanelOffer::order), then
    /// plugin id.
    pub fn extensions_at<'a>(&'a self, point: &'a str) -> Vec<&'a PanelOffer> {
        let mut out: Vec<&PanelOffer> =
            self.panels.iter().filter(|p| p.extension_point.as_deref() == Some(point)).collect();
        out.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.plugin.cmp(&b.plugin)));
        out
    }

    /// The panels a computer catalog's pane picker lists (offers without
    /// an extension point), in catalog order.
    pub fn picker_panels(&self) -> impl Iterator<Item = &PanelOffer> {
        self.panels.iter().filter(|p| p.extension_point.is_none())
    }

    /// The published entries a pane picker in `project` lists (all of them
    /// without one), as [`Self::desktop_offer`] goes for panels.
    pub fn entries_for<'a>(
        &'a self,
        project: Option<&'a str>,
    ) -> impl Iterator<Item = &'a EntryOffer> {
        self.entries.iter().filter(move |e| match (&e.project, project) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(own), Some(q)) => std::path::Path::new(q).starts_with(own),
        })
    }

    /// The plugin claim a web link follows, as the Mac picks it: the first
    /// offer whose pattern matches, unless a later one of the user's
    /// matches and the first is a built-in's. None: nothing claims it.
    pub fn link_for(&self, url: &str) -> Option<&LinkOffer> {
        let mut found: Option<&LinkOffer> = None;
        for offer in self.links.iter().filter(|o| o.matches(url)) {
            if found
                .is_none_or(|f| f.origin == LinkOrigin::Builtin && offer.origin == LinkOrigin::User)
            {
                found = Some(offer);
            }
        }
        found
    }

    /// The panel to open a web link in on the phone: the claim
    /// [`Self::link_for`] picks, when it names a panel this catalog offers
    /// for the app or a project (mount it with props `{"link": url}`). None:
    /// open it in the browser, as when the claim has no phone panel.
    pub fn link_panel(&self, url: &str) -> Option<&PanelOffer> {
        let offer = self.link_for(url)?;
        let panel = offer.panel.as_deref()?;
        self.panels.iter().find(|p| {
            p.plugin == offer.plugin
                && p.panel == panel
                && matches!(p.scope, PanelScope::App | PanelScope::Project)
        })
    }

    /// The app-wide panels (the phone's drawer), in catalog order.
    pub fn app_panels(&self) -> impl Iterator<Item = &PanelOffer> {
        self.panels.iter().filter(|p| p.scope == PanelScope::App)
    }

    /// The panels beside a conversation in `project`: the project panels it
    /// serves, then the thread panels it serves, each in catalog order.
    pub fn conversation_panels<'a>(
        &'a self,
        project: &'a str,
    ) -> impl Iterator<Item = &'a PanelOffer> + 'a {
        let of = move |scope: PanelScope| {
            self.panels.iter().filter(move |p| p.scope == scope && p.serves(project))
        };
        of(PanelScope::Project).chain(of(PanelScope::Thread))
    }
}

/// Where the phone shows a panel ([`PanelOffer::scope`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelScope {
    /// The whole app (token usage, schedules): mounted with no project and
    /// no thread; the phone lists it in its drawer.
    App,
    /// A project's things (tasks, files): mounted with the project; listed
    /// beside a conversation in it.
    #[default]
    Project,
    /// One conversation's (its changes, its agents): mounted with the
    /// thread; listed beside it, after the project's.
    Thread,
    /// One this peer doesn't know yet: never offered.
    #[serde(other)]
    Unknown,
}

impl PanelScope {
    fn is_project(&self) -> bool {
        *self == PanelScope::Project
    }
}

/// Something a plugin published for the host's pane picker
/// (`publish-catalog`), offered to a paired computer
/// ([`Catalog::entries`]): mount [`Self::reference`] as a view, which the
/// host shows with the plugin's panel for that kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryOffer {
    /// The plugin that published it.
    pub plugin: String,
    /// What it shows, as the host has it (`hal.changes.pane:new`).
    pub reference: String,
    pub title: String,
    /// A built-in icon's name. None: the app's own fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// A second line: a folder, a status…
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// More words to find it by, not shown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    /// The project a project plugin's entries belong to, as for
    /// [`PanelOffer::project`]. None: listed in every project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// A plugin panel the phone may mount ([`crate::Request::MountView`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelOffer {
    /// The plugin's id (`halicarnassus.tasks`).
    pub plugin: String,
    /// The panel's name: mount `panel:<plugin>/<panel>`.
    pub panel: String,
    /// The panel's title, as the Mac lists it.
    pub title: String,
    /// The project ([`crate::Project::path`]) it belongs to: a project
    /// plugin's own repo. None: it works in every project. Mount it only
    /// with a project it [serves](Self::serves).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Where the phone shows it, so what it mounts with. Absent:
    /// [`PanelScope::Project`] (all an older Mac offered).
    #[serde(default, skip_serializing_if = "PanelScope::is_project")]
    pub scope: PanelScope,
    /// A built-in icon's name for it ([`crate::Request::Icon`]), as the
    /// plugin set it. None: the app's own fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Only in a computer catalog: the extension point the host's own
    /// window mounts it at (`hal.conversation/drawer`), as the plugin
    /// extends it (`host.extend`). None: a panel the host's pane picker
    /// lists. A panel at two points is offered once for each.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_point: Option<String>,
    /// Only with [`Self::extension_point`]: another panel of the same
    /// plugin, unqualified, that the point shows apart as a short summary
    /// (the drawer's in the conversation's header). It mounts as this
    /// offer does ([`Catalog::offers_desktop`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Only with [`Self::extension_point`]: where it goes among the point's
    /// extensions, lower first, then by plugin id, as the host orders them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,
    /// The only threads it shows for, as its plugin limits it
    /// (`hal.panels/threads/v1`). It places the panel, it doesn't restrict
    /// a mount. None: every thread, and from an older host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threads: Option<Vec<String>>,
}

impl PanelOffer {
    /// The reference to mount for it: `panel:<plugin>/<panel>`.
    pub fn reference(&self) -> String {
        format!("panel:{}/{}", self.plugin, self.panel)
    }

    /// Whether it's offered in `project`: it works everywhere, or `project`
    /// is its own or a folder inside it (as the Mac serves a scoped project
    /// plugin in threads under its repo).
    pub fn serves(&self, project: &str) -> bool {
        self.project.as_deref().is_none_or(|own| std::path::Path::new(project).starts_with(own))
    }

    /// Whether it shows for `thread` (none: one not started yet).
    pub fn shows_for(&self, thread: Option<&str>) -> bool {
        self.threads.as_ref().is_none_or(|only| only.iter().any(|t| Some(t.as_str()) == thread))
    }

    /// Whether it mounts with this project and thread, by its scope (see
    /// [`Catalog::offers`]).
    pub fn mounts_with(&self, project: Option<&str>, thread: Option<&str>) -> bool {
        match self.scope {
            PanelScope::App => project.is_none() && thread.is_none(),
            PanelScope::Project => thread.is_none() && project.is_some_and(|q| self.serves(q)),
            PanelScope::Thread => {
                thread.is_some() && project.map_or(self.project.is_none(), |q| self.serves(q))
            }
            PanelScope::Unknown => false,
        }
    }
}

/// A web link a plugin shows itself (`link-info`): on the Mac in its
/// viewer, on the phone in its phone panel when it names one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkOffer {
    /// A URL whose `*`s each stand for one path segment ([`link_matches`]).
    pub pattern: String,
    /// The plugin's id (`hal.github-pr`).
    pub plugin: String,
    /// Its panel that shows such a link on the phone (mounted with props
    /// `{"link": "<url>"}`). None: the phone opens the link in the browser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<String>,
    /// Where the plugin comes from, which decides between two claims.
    #[serde(default, skip_serializing_if = "LinkOrigin::is_other")]
    pub origin: LinkOrigin,
}

impl LinkOffer {
    /// Whether `url` is a link it claims.
    pub fn matches(&self, url: &str) -> bool {
        link_pattern_ok(&self.pattern) && link_matches(&self.pattern, url)
    }
}

/// Where a claiming plugin comes from ([`LinkOffer::origin`]): a user's
/// plugin wins over a built-in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkOrigin {
    Builtin,
    User,
    /// A project's plugin, or one this peer doesn't know yet.
    #[default]
    #[serde(other)]
    Other,
}

impl LinkOrigin {
    fn is_other(&self) -> bool {
        *self == LinkOrigin::Other
    }
}

/// Whether a `link-info` pattern may claim links: `http(s)://`, a literal
/// host and some path, so no plugin can take every link of a site, or
/// every link. Others are ignored.
pub fn link_pattern_ok(pattern: &str) -> bool {
    let mut parts = pattern.split('/');
    let scheme = parts.next().unwrap_or_default();
    let (empty, host) = (parts.next(), parts.next().unwrap_or_default());
    (scheme == "https:" || scheme == "http:")
        && empty == Some("")
        && !host.is_empty()
        && !host.contains('*')
        && parts.any(|segment| !segment.is_empty())
}

/// Whether `url` matches a `link-info` pattern: a URL whose `*`s each
/// stand for one non-empty path segment. The link may go on past the
/// pattern with more segments, a query or a fragment. The scheme and host
/// match without case.
pub fn link_matches(pattern: &str, url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let mut have = path.split('/');
    for (ix, want) in pattern.split('/').enumerate() {
        let Some(got) = have.next() else { return false };
        let ok = match want {
            "*" => !got.is_empty(),
            // "https:", "", "github.com"
            _ if ix < 3 => want.eq_ignore_ascii_case(got),
            _ => want == got,
        };
        if !ok {
            return false;
        }
    }
    true
}

/// A fenced block language and the panel that draws it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FenceClaim {
    /// As written after the fence, matched without case.
    pub language: String,
    /// The plugin's id (`hal.diagrams`).
    pub plugin: String,
    /// The panel's name (`fence`): mount `panel:<plugin>/<panel>`.
    pub panel: String,
}

impl FenceClaim {
    /// The reference to mount for it: `panel:<plugin>/<panel>`.
    pub fn reference(&self) -> String {
        format!("panel:{}/{}", self.plugin, self.panel)
    }
}

/// What an enum with data reads a variant it doesn't know as (from a newer
/// peer), whatever its data: `Unknown(Other)`. (`#[serde(other)]` takes only
/// variants without data.) Written back, it's `{"t": "unknown"}`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Other;

impl Serialize for Other {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(1))?;
        map.serialize_entry("t", "unknown")?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for Other {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(deserializer).map(|_| Other)
    }
}

// ---------------------------------------------------------------------------
// Nodes

/// One node of a view's tree. A tree is a flat list whose nodes name their
/// children by index; the root is the **last** node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewNode {
    pub kind: NodeKind,
    /// The plugin's stable identity for it, when it gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Applied in order, later wins. Text styles are inherited down the tree.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub style: Vec<Style>,
    /// Styles over `style` while the pointer is over it (the plugin's
    /// `hover`), painted by the client. Only to a connection granted
    /// [`crate::Feature::DesktopViews`]: a phone's trees never have it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hover: Vec<Style>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<Handler>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    /// On a [`NodeKind::WebMarkdown`] node: the web pictures (`http(s)`) its
    /// markdown and HTML show, by URL as they're written, each with the ref
    /// the Mac serves it under ([`crate::Request::Image`]). The Mac
    /// downloads one when it's asked for it. Empty from an older Mac: the
    /// phone shows their alt text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<LinkedImage>,
}

impl ViewNode {
    /// A node of `kind` with nothing else.
    pub fn new(kind: NodeKind) -> Self {
        ViewNode {
            kind,
            id: None,
            style: Vec::new(),
            hover: Vec::new(),
            children: Vec::new(),
            on: Vec::new(),
            tooltip: None,
            images: Vec::new(),
        }
    }
}

/// What fires a handler, and the action the phone sends back for it
/// ([`crate::Request::ViewAction`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handler {
    pub event: EventKind,
    pub action: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Hover, drag, drop, drag-reference and drop-reference only cross to a
/// desktop view with [`crate::Feature::DesktopEvents`]. Drop-files stays local.
pub enum EventKind {
    /// A tap.
    Click,
    ClickOutside,
    /// A long press on the phone.
    RightClick,
    DropFiles,
    Hover,
    Drag,
    Drop,
    DragReference,
    DropReference,
    CmdClick,
    /// On a markdown node: its links that aren't web pages come back as this
    /// action followed by the link's URL.
    Link,
    MiddleClick,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum NodeKind {
    /// A box; its styles lay it out.
    Container,
    Text {
        content: String,
        selectable: bool,
    },
    /// GitHub-flavored markdown.
    Markdown(String),
    /// A built-in icon by name ([`crate::Request::Icon`] draws it).
    Icon(String),
    /// A picture on the Mac ([`crate::Request::Image`]).
    Image(ImageRef),
    /// A vector scene the plugin set (`image("vector:<name>")` on the Mac),
    /// by name: [`crate::Event::Scene`] brings it, keyed by plugin and name.
    Vector(String),
    /// The pulsing activity dot.
    Spinner,
    /// A text input. `max_lines` over 1: multi-line. The phone edits it
    /// locally and sends its text ([`crate::Request::ViewInput`]).
    TextInput {
        id: String,
        placeholder: String,
        max_lines: u32,
        /// The text the Mac holds for it in this view. None from an older
        /// Mac, which takes no edits.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        /// The last edit of the phone's the Mac applied (its `seq`).
        #[serde(default, skip_serializing_if = "is_zero")]
        edit: u64,
        /// How many times the plugin set the text itself: when it moves, its
        /// value replaces the phone's, focused or not.
        #[serde(default, skip_serializing_if = "is_zero")]
        reset: u64,
        /// Only to a [`crate::Feature::DesktopEvents`] connection: keystrokes the
        /// plugin takes as keys rather than text ("up", "enter", "cmd-enter"), sent
        /// back as [`crate::Request::ViewInputKey`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        intercept: Vec<String>,
    },
    /// A lazily rendered list: `items` are its rows' keys, a row's content
    /// never changing under its key. Its rows come on request
    /// ([`crate::Request::ListRows`]) when `rows` says the Mac sends them
    /// (false from an older Mac).
    List {
        id: String,
        items: Vec<String>,
        follow_tail: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        rows: bool,
    },
    /// Another panel mounted here: the phone mounts `show` with `props` as a
    /// view of its own ([`crate::Request::MountView`]'s `slot`) and draws it
    /// in this node's box. `props` is None from an older Mac, which takes no
    /// such mounts.
    Slot {
        show: String,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        props: Option<String>,
    },
    Overlay(OverlayAnchor),
    Terminal,
    FileView,
    Split {
        id: String,
        horizontal: bool,
        sizes: Vec<f32>,
        /// A title per child, for the phone's tabs; empty or shorter when
        /// the plugin gave none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        titles: Vec<String>,
        /// Only to a [`crate::Feature::DesktopEvents`] connection: no child is
        /// dragged smaller than this (px). 0 from an older host.
        #[serde(default, skip_serializing_if = "is_zero_f32")]
        min_size: f32,
    },
    /// A terminal on one of the plugin's processes, read only: its screen
    /// comes on request ([`crate::Request::TerminalScreen`]). What a newer
    /// Mac sends for `terminal`.
    TerminalText {
        process: String,
    },
    /// A file the plugin opened, read only: its lines come on request
    /// ([`crate::Request::FileLines`]). What a newer Mac sends for
    /// `file-view`.
    FileText {
        file: u32,
        line_numbers: bool,
    },
    /// Markdown written for the web (a GitHub comment): drawn as markdown,
    /// with the HTML GitHub allows drawn too, and the web pictures in the
    /// node's [`ViewNode::images`].
    WebMarkdown(String),
    /// A kind this app doesn't know: draw a placeholder, without children.
    #[serde(untagged)]
    Unknown(Other),
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

fn is_zero_f32(v: &f32) -> bool {
    *v == 0.
}

/// What happened to a text input on the phone ([`crate::Request::ViewInput`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputEvent {
    /// Its text changed (sent debounced): `input-changed` on the Mac.
    #[default]
    Changed,
    /// Enter, or the keyboard's send key: `input-submit`.
    Submit,
    /// It took the keyboard: `input-focus` (true).
    Focus,
    /// It let go of it: `input-focus` (false).
    Blur,
    /// One this peer doesn't know yet: the Mac refuses it.
    #[serde(other)]
    Unknown,
}

/// One row of a lazy list ([`crate::Event::ListRows`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListRow {
    pub key: String,
    /// A tree as a view's: root last. Empty when the row couldn't be drawn
    /// or sent.
    pub nodes: Vec<ViewNode>,
}

/// A command a view's plugin offers ([`crate::Event::ViewCommands`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewCommand {
    /// What [`crate::Request::ViewCommand`] takes.
    pub name: String,
    /// What it says now.
    pub title: String,
    /// For one that turns something on and off: whether it's on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
    /// Only to a [`crate::Feature::DesktopViews`] connection: its default
    /// keys on the host ("cmd-shift-n"), for the client to bind
    /// `<plugin>/<name>` to unless its own keymap rebinds that id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
}

/// A key a desktop view takes while it has the keyboard itself
/// ([`crate::Event::ViewKeys`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyOffer {
    /// What [`crate::Request::ViewKey`] sends: the plugin's key name (one it
    /// declares, as `<plugin>/<name>` binds it) or, for a keystroke it asks
    /// for as such, the keystroke itself ("escape").
    pub name: String,
    /// Its default keystrokes on the host ("shift-s"): what the client
    /// binds unless its keymap rebinds `<plugin>/<name>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defaults: Vec<String>,
}

/// Where on a drop target something was dropped ([`crate::Request::ViewDrop`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropEdge {
    #[default]
    Center,
    Left,
    Right,
    Top,
    Bottom,
    /// One this peer doesn't know yet: the host refuses it.
    #[serde(other)]
    Unknown,
}

/// What a desktop view's plugin registered that changes how the client
/// draws and sends its events ([`crate::Event::ViewBehaviours`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Behaviours {
    /// Nodes whose `click` action is `<prefix>:<stop>` draw as sliders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sliders: Vec<SliderOffer>,
    /// Drop targets whose action starts with `prefix` (whole, or followed
    /// by `:`) are items of a list: a drop lands before or after them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub list_drops: Vec<ListDropOffer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliderOffer {
    pub prefix: String,
    /// At least 2.
    pub stops: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListDropOffer {
    pub prefix: String,
    /// Tabs (true) or rows (false).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub horizontal: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayAnchor {
    BelowLeft,
    BelowRight,
    AboveLeft,
    AboveRight,
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// Styles

/// A theme token (`accent`, `surface`, `text-muted`, …), a literal color, or
/// a token at an opacity. `current` is the text color where it's drawn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum Color {
    Token(String),
    /// 0xRRGGBBAA.
    Rgba(u32),
    /// A token at an opacity, 0 to 1.
    Faded(String, f32),
    #[serde(untagged)]
    Unknown(Other),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum Length {
    Px(f32),
    /// Of the parent: 1 is all of it.
    Fraction(f32),
    Auto,
    #[serde(untagged)]
    Unknown(Other),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    Start,
    Center,
    End,
    Stretch,
    Baseline,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Justify {
    Start,
    Center,
    End,
    Between,
    Around,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weight {
    Light,
    Normal,
    Medium,
    Semibold,
    Bold,
    #[serde(other)]
    Unknown,
}

/// A straight blend between two colors across a node's box.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gradient {
    /// Degrees, as in CSS: 0 runs bottom to top, 90 left to right.
    pub angle: f32,
    pub start: Color,
    pub start_at: f32,
    pub end: Color,
    pub end_at: f32,
}

/// One style property; a node's list applies in order, later wins. Text
/// styles (`text_color` to `strikethrough`) are inherited by descendants.
/// Lengths are px (the phone's dp).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum Style {
    // Layout
    FlexRow,
    FlexCol,
    FlexWrap,
    Grow(f32),
    Shrink(f32),
    Gap(f32),
    Items(Align),
    Justify(Justify),
    SelfAlign(Align),
    W(Length),
    H(Length),
    MinW(Length),
    MinH(Length),
    MaxW(Length),
    MaxH(Length),
    AspectRatio(f32),
    // Spacing
    P(f32),
    Px(f32),
    Py(f32),
    Pt(f32),
    Pr(f32),
    Pb(f32),
    Pl(f32),
    M(f32),
    Mx(f32),
    My(f32),
    Mt(f32),
    Mr(f32),
    Mb(f32),
    Ml(f32),
    // Position
    Absolute,
    Relative,
    Top(f32),
    Right(f32),
    Bottom(f32),
    Left(f32),
    Inset(f32),
    OverflowHidden,
    ScrollY,
    ScrollX,
    /// Sideways only: a vertical drag scrolls what's around it.
    ScrollXOnly,
    // Look
    Bg(Color),
    BgGradient(Gradient),
    Border(f32),
    BorderT(f32),
    BorderR(f32),
    BorderB(f32),
    BorderL(f32),
    BorderColor(Color),
    Rounded(f32),
    Shadow,
    Opacity(f32),
    /// Images: fill the box, cropping.
    ObjectCover,
    /// A vector scene the user can pan and zoom.
    PanZoom,
    // Text (inherited)
    TextColor(Color),
    TextSize(f32),
    FontWeight(Weight),
    Mono,
    Italic,
    LineHeight(f32),
    Truncate,
    TextCenter,
    TextRight,
    Nowrap,
    Underline,
    Strikethrough,
    // Pointer
    /// The pointer's shape over it. Only to a connection granted
    /// [`crate::Feature::DesktopViews`]: a phone's trees never have it.
    Cursor(CursorStyle),
    /// One this app doesn't know: skip it.
    #[serde(untagged)]
    Unknown(Other),
}

/// The pointer's shape over a node ([`Style::Cursor`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorStyle {
    Arrow,
    /// The pointing hand.
    Pointer,
    /// The text I-beam.
    Text,
    ResizeCol,
    ResizeRow,
    /// One this app doesn't know: the cursor style is skipped.
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// Vector scenes

/// Shapes in a `width` × `height` space (y down), drawn into the node that
/// shows it as `fit` says. Later shapes draw over earlier ones; texts over
/// the other shapes, hotspots over everything.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorScene {
    pub width: f32,
    pub height: f32,
    pub fit: VectorFit,
    pub shapes: Vec<VectorShape>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VectorFit {
    /// x and y scale on their own to fill the box; strokes, radii and text
    /// sizes stay in px.
    Stretch,
    /// Scaled evenly to fit, centred; everything scales together.
    Contain,
    /// One this app doesn't know: draw it as `contain`.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum VectorShape {
    Path(VectorPath),
    Rect(VectorRect),
    Circle(VectorCircle),
    Text(VectorText),
    Hotspot(VectorHotspot),
    #[serde(untagged)]
    Unknown(Other),
}

/// How a shape is painted; stroke widths are px.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorPaint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<Color>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke: Option<Color>,
    #[serde(default)]
    pub stroke_width: f32,
    /// Dash and gap lengths; none for a solid stroke.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dash: Option<(f32, f32)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum VectorSegment {
    LineTo((f32, f32)),
    /// Two control points, then the end point.
    CubicTo(((f32, f32), (f32, f32), (f32, f32))),
    /// One this app doesn't know: skip it.
    #[serde(untagged)]
    Unknown(Other),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorPath {
    pub start: (f32, f32),
    pub segments: Vec<VectorSegment>,
    /// Joins the end to the start (and fills the inside).
    #[serde(default)]
    pub closed: bool,
    /// An arrowhead at the end, along the last segment.
    #[serde(default)]
    pub arrow: bool,
    pub paint: VectorPaint,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub radius: f32,
    pub paint: VectorPaint,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorCircle {
    pub x: f32,
    pub y: f32,
    /// In px, so dots stay round in a stretched scene.
    pub radius: f32,
    pub paint: VectorPaint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VectorAlign {
    Start,
    Center,
    End,
    #[serde(other)]
    Unknown,
}

/// Text in a scene. Lines break at `\n` only, `1.25 × size` apart; `x` is
/// where they start, centre or end (`align`), `y` the middle of the block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorText {
    pub x: f32,
    pub y: f32,
    pub content: String,
    pub size: f32,
    pub color: Color,
    pub weight: Weight,
    #[serde(default)]
    pub mono: bool,
    pub align: VectorAlign,
}

/// A place in a scene that does something when tapped: `action` goes back
/// as a [`crate::Request::ViewAction`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorHotspot {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub radius: f32,
    pub action: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tooltip: String,
}
