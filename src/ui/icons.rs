//! A tiny embedded icon set (24×24 stroke SVGs, tinted at render time), plus
//! the app icon itself.

use std::{borrow::Cow, sync::Arc, time::Duration};

use anyhow::Result;
use gpui::{
    App, AssetSource, Global, Image, ImageFormat, SharedString, Svg, Task, prelude::*, svg,
};

/// The icon name plugins use for the app icon the user picked. It's drawn in
/// its own colors, not tinted like the rest. `halicarnassus-<name>` (see
/// [`AppIcon::name`]) is one icon in particular, for a picker's previews.
pub const APP_ICON: &str = "halicarnassus";

/// Local-clock boundaries (hours, 0..24) where [`AppIcon::Auto`] transitions:
/// 06:00 → Golden hour (dawn), 08:00 → Midday, 17:00 → Golden hour (sunset),
/// 20:00 → Night.
const AUTO_BOUNDARY_HOURS: [u32; 4] = [6, 8, 17, 20];

impl AppIcon {
    pub const ALL: [AppIcon; 8] = [
        AppIcon::Original,
        AppIcon::PaleBlue,
        AppIcon::Blueprint,
        AppIcon::Midday,
        AppIcon::GoldenHour,
        AppIcon::Night,
        AppIcon::Storm,
        AppIcon::Auto,
    ];

    /// Its name in the contract (`app-icon`) and in icon names.
    pub fn name(self) -> &'static str {
        match self {
            AppIcon::Original => "original",
            AppIcon::PaleBlue => "pale-blue",
            AppIcon::Blueprint => "blueprint",
            AppIcon::GoldenHour => "golden-hour",
            AppIcon::Midday => "midday",
            AppIcon::Night => "night",
            AppIcon::Storm => "storm",
            AppIcon::Auto => "auto",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|icon| icon.name() == name)
    }

    /// Which concrete icon [`AppIcon::Auto`] shows at a given local hour (0..24).
    pub const fn for_local_hour(hour: u32) -> Self {
        match hour {
            6..=7 | 17..=19 => AppIcon::GoldenHour,
            8..=16 => AppIcon::Midday,
            _ => AppIcon::Night,
        }
    }

    /// Seconds from local `(hour, min, sec)` until the next [`AppIcon::Auto`]
    /// transition boundary (at least 1 second).
    pub const fn seconds_until_next_boundary(hour: u32, min: u32, sec: u32) -> u64 {
        let now_secs = (hour as u64) * 3600 + (min as u64) * 60 + (sec as u64);
        let mut i = 0;
        while i < AUTO_BOUNDARY_HOURS.len() {
            let boundary_secs = (AUTO_BOUNDARY_HOURS[i] as u64) * 3600;
            if boundary_secs > now_secs {
                return boundary_secs - now_secs;
            }
            i += 1;
        }
        // Wrap to tomorrow's first boundary (06:00).
        let tomorrow = (24 + AUTO_BOUNDARY_HOURS[0] as u64) * 3600;
        let rem = tomorrow.saturating_sub(now_secs);
        if rem > 0 { rem } else { 1 }
    }

    /// Resolve [`AppIcon::Auto`] to the concrete icon for the current local
    /// time; every other variant returns itself.
    pub fn resolved(self) -> Self {
        match self {
            AppIcon::Auto => {
                let (hour, _, _) = local_hms();
                Self::for_local_hour(hour)
            }
            other => other,
        }
    }

    /// The 512 px PNG (`assets/`, made by `scripts/make-icons.sh`).
    pub fn png(self) -> &'static [u8] {
        match self.resolved() {
            AppIcon::Original => include_bytes!("../../assets/icon.png"),
            AppIcon::PaleBlue => include_bytes!("../../assets/icon-pale-blue.png"),
            AppIcon::Blueprint => include_bytes!("../../assets/icon-blueprint.png"),
            AppIcon::GoldenHour => include_bytes!("../../assets/icon-golden-hour.png"),
            AppIcon::Midday => include_bytes!("../../assets/icon-midday.png"),
            AppIcon::Night => include_bytes!("../../assets/icon-night.png"),
            AppIcon::Storm => include_bytes!("../../assets/icon-storm.png"),
            AppIcon::Auto => unreachable!("resolved() never returns Auto"),
        }
    }

    /// This copy's own, as its bundle has it (`scripts/bundle.sh`): the
    /// original for a release, pale blue for Halicarnassium.
    pub fn for_this_build() -> Self {
        if env!("HAL_RELEASE_VERSION").is_empty() { AppIcon::PaleBlue } else { AppIcon::Original }
    }

    /// The one the user picked (Settings → Appearance), else this copy's own.
    pub fn current() -> Self {
        crate::settings::get(|s| s.app_icon).unwrap_or_else(Self::for_this_build)
    }

    /// `halicarnassus` (the current one) or `halicarnassus-<name>`.
    pub fn from_icon_name(name: &str) -> Option<Self> {
        match name.strip_prefix(APP_ICON)? {
            "" => Some(Self::current()),
            rest => Self::parse(rest.strip_prefix('-')?),
        }
    }
}

pub use crate::settings::AppIcon;

/// Current local `(hour, minute, second)`.
fn local_hms() -> (u32, u32, u32) {
    let Some(t) = crate::log::local_time(crate::store::now_unix()) else { return (12, 0, 0) };
    (
        u32::try_from(t.hour).unwrap_or(12).min(23),
        u32::try_from(t.minute).unwrap_or(0).min(59),
        u32::try_from(t.second).unwrap_or(0).min(59),
    )
}

/// Holds the single sleep-until-next-boundary task while [`AppIcon::Auto`] is
/// active, plus the concrete icon last applied so wakeups that don't cross a
/// boundary avoid unnecessary Dock or view updates.
struct AutoIconState {
    timer: Option<Task<()>>,
    last_applied: Option<AppIcon>,
}

impl Global for AutoIconState {}

/// Set the Dock icon at startup, arm the [`AppIcon::Auto`] boundary timer if
/// active, and re-sync when the Mac wakes from sleep.
pub fn init_dock_icon(cx: &mut App) {
    cx.set_global(AutoIconState { timer: None, last_applied: None });
    sync_dock_icon(cx);
    cx.on_system_wake(|cx| {
        if AppIcon::current() == AppIcon::Auto {
            apply_auto_tick(cx);
        }
    })
    .detach();
}

/// Apply the current Dock icon and arm or cancel the [`AppIcon::Auto`]
/// boundary timer. Called at startup and whenever `SetAppIcon` runs.
pub fn sync_dock_icon(cx: &mut App) {
    crate::set_dock_icon();
    let current = AppIcon::current();
    let resolved = current.resolved();
    if cx.has_global::<AutoIconState>() {
        cx.update_global::<AutoIconState, _>(|state, _| {
            state.last_applied = Some(resolved);
            state.timer = None;
        });
    }
    if current == AppIcon::Auto {
        arm_auto_timer(cx);
    }
}

/// Check whether the local clock moved into a new phase; update the Dock icon
/// and plugin views only if the concrete icon actually changed, then re-arm.
fn apply_auto_tick(cx: &mut App) {
    if AppIcon::current() != AppIcon::Auto {
        if cx.has_global::<AutoIconState>() {
            cx.update_global::<AutoIconState, _>(|state, _| state.timer = None);
        }
        return;
    }
    let resolved = AppIcon::Auto.resolved();
    let changed =
        cx.try_global::<AutoIconState>().is_none_or(|state| state.last_applied != Some(resolved));
    if changed {
        crate::set_dock_icon();
        if cx.has_global::<AutoIconState>() {
            cx.update_global::<AutoIconState, _>(|state, _| state.last_applied = Some(resolved));
        }
        crate::plugins::registry::bump_epoch(cx);
    }
    arm_auto_timer(cx);
}

/// Sleep until 1 second past the next local time-of-day boundary, then re-check.
/// Wakes at most 4 times per day and costs zero CPU in between.
fn arm_auto_timer(cx: &mut App) {
    let (h, m, s) = local_hms();
    // +1s cushion ensures wall-clock `localtime_r` is cleanly inside the new hour.
    let wait = Duration::from_secs(AppIcon::seconds_until_next_boundary(h, m, s) + 1);
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        cx.update(apply_auto_tick);
    });
    if cx.has_global::<AutoIconState>() {
        cx.update_global::<AutoIconState, _>(|state, _| state.timer = Some(task));
    } else {
        cx.set_global(AutoIconState {
            timer: Some(task),
            last_applied: Some(AppIcon::Auto.resolved()),
        });
    }
}

/// `icon` at 512 px, built once (GPUI caches the decoded pixels by the
/// image's id).
fn full_size(icon: AppIcon) -> Arc<Image> {
    let icon = icon.resolved();
    thread_local! {
        static FULL: std::cell::RefCell<std::collections::HashMap<AppIcon, Arc<Image>>> =
            Default::default();
    }
    FULL.with_borrow_mut(|full| {
        Arc::clone(
            full.entry(icon).or_insert_with(|| {
                Arc::new(Image::from_bytes(ImageFormat::Png, icon.png().to_vec()))
            }),
        )
    })
}

/// `icon` for drawing `points` square: resized to that many pixels on a 2×
/// screen with a Lanczos filter, once per size. GPUI shrinks images on the
/// GPU with bilinear sampling and no mipmaps, so the 512 px icon drawn at 56
/// or 88 points came out jagged: fine lines (the blueprint's grid and edges)
/// fell between the samples. At 2× or less, bilinear is fine.
pub fn app_icon_at(icon: AppIcon, points: f32) -> Arc<Image> {
    let icon = icon.resolved();
    thread_local! {
        static SIZED: std::cell::RefCell<std::collections::HashMap<(AppIcon, u32), Arc<Image>>> =
            Default::default();
    }
    // Whole pixels, and not past the source: there's nothing to gain upward.
    // The size comes from a plugin's style, so it may be anything, NaN too.
    let points = if points.is_finite() { points } else { 16. };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "finite and clamped to 1..=1024 just before"
    )]
    let pixels = (points * 2.).ceil().clamp(1., 1024.) as u32;
    SIZED.with_borrow_mut(|sized| {
        Arc::clone(
            sized
                .entry((icon, pixels))
                .or_insert_with(|| resized(icon, pixels).unwrap_or_else(|| full_size(icon))),
        )
    })
}

/// `icon` at `pixels` square, as a PNG; none when that isn't smaller than it
/// is, or it doesn't decode.
fn resized(icon: AppIcon, pixels: u32) -> Option<Arc<Image>> {
    let source = image::load_from_memory_with_format(icon.png(), image::ImageFormat::Png).ok()?;
    if pixels >= source.width() {
        return None;
    }
    let small = source.resize_exact(pixels, pixels, image::imageops::FilterType::Lanczos3);
    let mut png = Vec::new();
    small.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Plus,
    ArrowUp,
    Stop,
    Folder,
    FolderOpen,
    ChevronRight,
    ChevronDown,
    Terminal,
    File,
    Pencil,
    Search,
    Globe,
    Check,
    X,
    Sparkle,
    Claude,
    Codex,
    Antigravity,
    Cpu,
    Copy,
    List,
    Bot,
    Shield,
    Message,
    Tool,
    Alert,
    Paperclip,
    Slash,
    Trash,
    Help,
    Info,
    Puzzle,
    Layout,
    Refresh,
    Command,
    Sidebar,
    /// A panel on the right: the conversation's drawer.
    PanelRight,
    /// A panel with lines of text: the conversation's drawer button.
    Details,
    Columns,
    Rows,
    Grip,
    Fork,
    Code,
    Archive,
    Unarchive,
    Pin,
    Sliders,
    Palette,
    Branch,
    /// A branch merged back in: a branch's icon whose line rejoins.
    GitMerge,
    Glow,
    /// Statuses, as for an issue: to do, backlog, in progress, done, canceled.
    Circle,
    CircleDashed,
    /// A soft dashed ring around a solid dot: subthreads still at work.
    CircleDashedDot,
    CircleHalf,
    CircleCheck,
    CircleX,
    /// Arrows out to two corners: show something bigger (a diagram).
    Maximize,
    Bell,
    BellOff,
    /// A box with an arrow out of its corner: open elsewhere (a browser).
    ExternalLink,
    ArrowLeft,
    /// A framed picture: copy or preview as an image.
    Image,
    /// A screen: this device, in a workspace about another computer.
    Monitor,
    /// A key: a stored secret.
    Key,
    /// A conductor (the ring) and the players in two arcs before them: the
    /// orchestrator.
    Orchestra,
}

impl Icon {
    fn name(self) -> &'static str {
        match self {
            Icon::Plus => "plus",
            Icon::ArrowUp => "arrow-up",
            Icon::Stop => "stop",
            Icon::Folder => "folder",
            Icon::FolderOpen => "folder-open",
            Icon::ChevronRight => "chevron-right",
            Icon::ChevronDown => "chevron-down",
            Icon::Terminal => "terminal",
            Icon::File => "file",
            Icon::Pencil => "pencil",
            Icon::Search => "search",
            Icon::Globe => "globe",
            Icon::Check => "check",
            Icon::X => "x",
            Icon::Claude => "claude",
            Icon::Codex => "codex",
            Icon::Antigravity => "antigravity",
            Icon::Cpu => "cpu",
            Icon::Sparkle => "sparkle",
            Icon::Copy => "copy",
            Icon::List => "list",
            Icon::Bot => "bot",
            Icon::Shield => "shield",
            Icon::Message => "message",
            Icon::Tool => "tool",
            Icon::Alert => "alert",
            Icon::Paperclip => "paperclip",
            Icon::Slash => "slash",
            Icon::Trash => "trash",
            Icon::Help => "help",
            Icon::Info => "info",
            Icon::Puzzle => "puzzle",
            Icon::Layout => "layout",
            Icon::Refresh => "refresh",
            Icon::Command => "command",
            Icon::Sidebar => "sidebar",
            Icon::PanelRight => "panel-right",
            Icon::Details => "details",
            Icon::Columns => "columns",
            Icon::Rows => "rows",
            Icon::Grip => "grip",
            Icon::Fork => "fork",
            Icon::Code => "code",
            Icon::Archive => "archive",
            Icon::Unarchive => "unarchive",
            Icon::Pin => "pin",
            Icon::Sliders => "sliders",
            Icon::Palette => "palette",
            Icon::Branch => "git-branch",
            Icon::GitMerge => "git-merge",
            Icon::Glow => "glow",
            Icon::Circle => "circle",
            Icon::CircleDashed => "circle-dashed",
            Icon::CircleDashedDot => "circle-dashed-dot",
            Icon::CircleHalf => "circle-half",
            Icon::CircleCheck => "circle-check",
            Icon::CircleX => "circle-x",
            Icon::Maximize => "maximize",
            Icon::Bell => "bell",
            Icon::BellOff => "bell-off",
            Icon::ExternalLink => "external-link",
            Icon::ArrowLeft => "arrow-left",
            Icon::Image => "image",
            Icon::Monitor => "monitor",
            Icon::Key => "key",
            Icon::Orchestra => "orchestra",
        }
    }

    fn body(self) -> Cow<'static, str> {
        let body: &'static str = match self {
            Icon::Plus => r#"<path d="M12 5v14M5 12h14"/>"#,
            Icon::ArrowUp => r#"<path d="M12 19V5M5 12l7-7 7 7"/>"#,
            Icon::Stop => r#"<rect x="6" y="6" width="12" height="12" rx="2" fill="black"/>"#,
            Icon::Folder => {
                r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>"#
            }
            Icon::FolderOpen => {
                r#"<path d="M3 17V7a2 2 0 0 1 2-2h4l2 2h6a2 2 0 0 1 2 2v1"/><path d="M3 17l2.5-6a2 2 0 0 1 1.8-1H21l-3 8a2 2 0 0 1-1.9 1.4H5a2 2 0 0 1-2-2.4z"/>"#
            }
            Icon::ChevronRight => r#"<path d="M9 6l6 6-6 6"/>"#,
            Icon::ChevronDown => r#"<path d="M6 9l6 6 6-6"/>"#,
            Icon::Terminal => r#"<path d="M4 17l6-6-6-6M12 19h8"/>"#,
            Icon::File => {
                r#"<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/>"#
            }
            Icon::Pencil => r#"<path d="M16.5 3.5l4 4L8 20H4v-4z"/>"#,
            Icon::Search => r#"<circle cx="11" cy="11" r="7"/><path d="M21 21l-4.3-4.3"/>"#,
            Icon::Globe => {
                r#"<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c2.5 2.7 3.8 5.7 3.8 9s-1.3 6.3-3.8 9c-2.5-2.7-3.8-5.7-3.8-9S9.5 5.7 12 3z"/>"#
            }
            Icon::Check => r#"<path d="M5 12l5 5L20 7"/>"#,
            Icon::X => r#"<path d="M6 6l12 12M18 6L6 18"/>"#,
            Icon::Claude => include_str!("../../assets/provider-icons/claude.svg"),
            Icon::Codex => include_str!("../../assets/provider-icons/codex.svg"),
            Icon::Antigravity => include_str!("../../assets/provider-icons/antigravity.svg"),
            Icon::Cpu => {
                r#"<rect x="6" y="6" width="12" height="12" rx="2"/><rect x="9" y="9" width="6" height="6" rx="1"/><path d="M9 3v3m6-3v3M9 18v3m6-3v3M3 9h3m-3 6h3m12-6h3m-3 6h3"/>"#
            }
            Icon::Sparkle => {
                r#"<path d="M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9z"/><path d="M19 16l.7 1.8 1.8.7-1.8.7L19 21l-.7-1.8-1.8-.7 1.8-.7z"/>"#
            }
            Icon::Copy => {
                r#"<rect x="9" y="9" width="12" height="12" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h10"/>"#
            }
            Icon::List => r#"<path d="M9 6h12M9 12h12M9 18h12M4 6h.01M4 12h.01M4 18h.01"/>"#,
            Icon::Bot => {
                r#"<rect x="4" y="8" width="16" height="12" rx="3"/><path d="M12 4v4M9 13v2M15 13v2"/>"#
            }
            Icon::Shield => r#"<path d="M12 3l8 3v6c0 4.6-3.4 8-8 9-4.6-1-8-4.4-8-9V6z"/>"#,
            Icon::Message => {
                r#"<path d="M21 15a2 2 0 0 1-2 2H8l-5 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/>"#
            }
            Icon::Tool => {
                r#"<path d="M14.7 6.3a4 4 0 0 0-5.4 5.4L3 18l3 3 6.3-6.3a4 4 0 0 0 5.4-5.4l-2.5 2.5-2.4-.6-.6-2.4z"/>"#
            }
            Icon::Alert => r#"<circle cx="12" cy="12" r="9"/><path d="M12 7.5v5M12 16.5h.01"/>"#,
            Icon::Paperclip => {
                r#"<path d="M20.5 11.5l-8.2 8.2a5 5 0 0 1-7.1-7.1l8.5-8.5a3.3 3.3 0 0 1 4.7 4.7l-8.5 8.5a1.7 1.7 0 0 1-2.4-2.4l7.8-7.8"/>"#
            }
            Icon::Slash => {
                r#"<rect x="3" y="3" width="18" height="18" rx="4"/><path d="M14.5 7.5l-5 9"/>"#
            }
            Icon::Trash => {
                r#"<path d="M4 7h16M9.5 7V4.5h5V7M6.5 7l1 13h9l1-13M10 11v5.5M14 11v5.5"/>"#
            }
            Icon::Help => {
                r#"<circle cx="12" cy="12" r="9"/><path d="M9.5 9.2a2.6 2.6 0 0 1 5 .9c0 1.7-2.5 2.2-2.5 3.9M12 17h.01"/>"#
            }
            Icon::Info => r#"<circle cx="12" cy="12" r="9"/><path d="M12 16v-5M12 8h.01"/>"#,
            Icon::Puzzle => {
                r#"<path d="M10 3.5a2 2 0 0 1 4 0V5h4a1 1 0 0 1 1 1v4h-1.5a2 2 0 0 0 0 4H19v4a1 1 0 0 1-1 1h-4v-1.5a2 2 0 0 0-4 0V19H6a1 1 0 0 1-1-1v-4h1.5a2 2 0 0 0 0-4H5V6a1 1 0 0 1 1-1h4z"/>"#
            }
            Icon::Layout => {
                r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16M9 10h12"/>"#
            }
            Icon::Refresh => {
                r#"<path d="M20 11a8 8 0 0 0-14.6-4.5L4 8M4 4v4h4M4 13a8 8 0 0 0 14.6 4.5L20 16M20 20v-4h-4"/>"#
            }
            Icon::Command => {
                r#"<path d="M9 6v12M15 6v12M6 9h12M6 15h12M9 6a3 3 0 1 0-3 3M15 6a3 3 0 1 1 3 3M9 18a3 3 0 1 1-3-3M15 18a3 3 0 1 0 3-3"/>"#
            }
            Icon::Sidebar => {
                r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16"/>"#
            }
            Icon::PanelRight => {
                r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M15 4v16"/>"#
            }
            Icon::Details => {
                r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M7 8.5h10M7 12h10M7 15.5h10"/>"#
            }
            Icon::Columns => {
                r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M12 4v16"/>"#
            }
            Icon::Rows => {
                r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 12h18"/>"#
            }
            Icon::Fork => {
                r#"<circle cx="6" cy="5" r="2"/><circle cx="18" cy="5" r="2"/><circle cx="12" cy="19" r="2"/><path d="M6 7v2a3 3 0 0 0 3 3h6a3 3 0 0 0 3-3V7M12 12v5"/>"#
            }
            Icon::Grip => {
                r#"<path d="M9 6h.01M15 6h.01M9 12h.01M15 12h.01M9 18h.01M15 18h.01" stroke-width="3"/>"#
            }
            // Dots as wide as the grip's, so they stay apart at 12 px.
            Icon::Orchestra => {
                r#"<circle cx="12" cy="17.5" r="2.5"/><path d="M6.5 13h.01M12 10.5h.01M17.5 13h.01M3.5 7.5h.01M8.5 4.5h.01M15.5 4.5h.01M20.5 7.5h.01" stroke-width="3"/>"#
            }
            Icon::Code => r#"<path d="M8 7l-5 5 5 5M16 7l5 5-5 5M14 4l-4 16"/>"#,
            Icon::Archive => {
                r#"<rect x="3" y="4" width="18" height="4" rx="1"/><path d="M5 8v11a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1V8M10 12h4"/>"#
            }
            Icon::Unarchive => {
                r#"<rect x="3" y="4" width="18" height="4" rx="1"/><path d="M5 8v11a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1V8M12 18v-6M9.5 14.5L12 12l2.5 2.5"/>"#
            }
            Icon::Pin => r#"<path d="M12 17v5M9 4h6M10 4v6l-3 4v3h10v-3l-3-4V4"/>"#,
            Icon::Key => {
                r#"<circle cx="7.5" cy="15.5" r="4.5"/><path d="M10.7 12.3L20 3M17 6l2.5 2.5M14.5 8.5l2 2"/>"#
            }
            Icon::Sliders => {
                r#"<path d="M4 6h9M17 6h3M4 12h3M11 12h9M4 18h11M19 18h1"/><circle cx="15" cy="6" r="2"/><circle cx="9" cy="12" r="2"/><circle cx="17" cy="18" r="2"/>"#
            }
            Icon::Palette => {
                r#"<path d="M12 21a9 9 0 1 1 9-9c0 2.2-1.8 3.5-4 3.5h-2a2 2 0 0 0-1.5 3.3c.6.8.1 2.2-1.5 2.2z"/><circle cx="7.5" cy="11" r="1.2"/><circle cx="10" cy="7" r="1.2"/><circle cx="15" cy="7.5" r="1.2"/>"#
            }
            Icon::Branch => {
                r#"<circle cx="6" cy="18" r="2"/><circle cx="6" cy="6" r="2"/><circle cx="18" cy="6" r="2"/><path d="M6 8v8M18 8a6 6 0 0 1-6 6H8"/>"#
            }
            // As `Branch`: 2-unit circles, the side line curving back into
            // the trunk below the fork.
            Icon::GitMerge => {
                r#"<circle cx="6" cy="6" r="2"/><circle cx="18" cy="18" r="2"/><path d="M6 8v12M6 8a10 10 0 0 0 10 10"/>"#
            }
            // A soft round light, solid in the middle and fading to nothing at
            // the edge (roughly Gaussian). It's a mask like every icon, so the
            // tint sets its color and strength in one go: the fade stays
            // smooth and the hue exact, where stacking faint layers rounds
            // each one off and shifts both.
            Icon::Circle => r#"<circle cx="12" cy="12" r="9"/>"#,
            Icon::CircleDashed => return Cow::Owned(circle_dashed_body()),
            Icon::CircleDashedDot => {
                return Cow::Owned(format!(
                    r#"<g stroke-opacity="0.52">{}</g><circle cx="12" cy="12" r="3.3" fill="black" stroke="none"/>"#,
                    circle_dashed_body()
                ));
            }
            Icon::CircleHalf => {
                r#"<circle cx="12" cy="12" r="9"/><path d="M12 3a9 9 0 0 1 0 18z" fill="black"/>"#
            }
            Icon::CircleCheck => {
                r#"<circle cx="12" cy="12" r="9"/><path d="M8.5 12.5l2.5 2.5 4.5-5"/>"#
            }
            Icon::CircleX => r#"<circle cx="12" cy="12" r="9"/><path d="M9 9l6 6M15 9l-6 6"/>"#,
            Icon::Maximize => r#"<path d="M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7"/>"#,
            Icon::ExternalLink => {
                r#"<path d="M15 3h6v6M10 14L21 3M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>"#
            }
            Icon::ArrowLeft => r#"<path d="M19 12H5M12 19l-7-7 7-7"/>"#,
            Icon::Image => {
                r#"<rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="8.5" cy="8.5" r="1.5"/><path d="M21 15l-5-5L5 21"/>"#
            }
            Icon::Monitor => {
                r#"<rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8M12 17v4"/>"#
            }
            Icon::Bell => {
                r#"<path d="M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"/><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"/>"#
            }
            Icon::BellOff => {
                r#"<path d="M8.7 3A6 6 0 0 1 18 8a21.3 21.3 0 0 0 .6 5"/><path d="M17 17H3s3-2 3-9a4.67 4.67 0 0 1 .3-1.7"/><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"/><path d="M2 2l20 20"/>"#
            }
            Icon::Glow => {
                r#"<defs><radialGradient id="g"><stop offset="0" stop-opacity="1"/><stop offset=".2" stop-opacity=".82"/><stop offset=".4" stop-opacity=".5"/><stop offset=".6" stop-opacity=".22"/><stop offset=".8" stop-opacity=".06"/><stop offset="1" stop-opacity="0"/></radialGradient></defs><circle cx="12" cy="12" r="12" fill="url(#g)" stroke="none"/>"#
            }
        };
        Cow::Borrowed(body)
    }

    pub fn path(self) -> SharedString {
        format!("icons/{}.svg", self.name()).into()
    }

    pub fn svg(self) -> Svg {
        svg().path(self.path()).flex_none()
    }

    /// Look an icon up by its asset name ("chevron-down").
    pub fn from_name(name: &str) -> Option<Icon> {
        Icon::ALL.iter().copied().find(|i| i.name() == name)
    }

    /// The icon a plugin names: a built-in one, else a plugin's own
    /// ("<plugin id>/<name>", `register-icon`), else [`Icon::Tool`], saying
    /// why in the log the first time. Tinted by `text_color` either way.
    pub fn named(name: &str, cx: &App) -> Svg {
        if let Some(icon) = Icon::from_name(name) {
            return icon.svg();
        }
        if let Some(bytes) = crate::plugins::registry::icon(name, cx) {
            return svg().data(&bytes).flex_none();
        }
        log_missing(name);
        Icon::Tool.svg()
    }
}

/// Log once per name that an icon name draws the generic icon.
fn log_missing(name: &str) {
    thread_local! {
        static MISSING: std::cell::RefCell<std::collections::HashSet<String>> =
            Default::default();
    }
    let first = MISSING.with_borrow_mut(|missing| {
        // Names come from plugins: keep the set small whatever they send.
        // Checked first: this runs in render, so no String unless it's new.
        !missing.contains(name) && missing.len() < 256 && missing.insert(name.to_owned())
    });
    if first {
        let plugin = crate::plugins::registry::split_qualified(name).map(|(plugin, _)| plugin);
        let why = if plugin.is_some() {
            "its plugin isn't running or didn't register it"
        } else {
            "no built-in icon has that name"
        };
        crate::log::host(plugin, format!("[icons] {name:?} draws the generic icon: {why}"));
    }
}

/// The most bytes a plugin's icon (`register-icon`) may have.
pub const MAX_PLUGIN_ICON_BYTES: usize = 32 * 1024;

/// Whether a plugin may register `svg` as its icon `name`: a short name,
/// and a small, whole SVG document that links to nothing and draws something.
pub fn check_plugin_icon(name: &str, svg: &str) -> Result<(), String> {
    use resvg::usvg;
    let name_ok = (1..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !name_ok {
        return Err(format!("{name:?} isn't an icon name: use 1 to 64 of a-z, 0-9 and '-'."));
    }
    if svg.len() > MAX_PLUGIN_ICON_BYTES {
        return Err(format!(
            "The SVG has {} bytes; an icon may have {MAX_PLUGIN_ICON_BYTES}.",
            svg.len()
        ));
    }
    let doc = usvg::roxmltree::Document::parse(svg).map_err(|e| format!("Not valid XML: {e}."))?;
    if doc.root_element().tag_name().name() != "svg" {
        return Err("Not a whole SVG document: its root must be <svg>.".to_owned());
    }
    // usvg reads the files these link to, when it converts and again when
    // it draws.
    if let Some(linked) = doc
        .descendants()
        .map(|node| node.tag_name().name())
        .find(|tag| matches!(*tag, "image" | "feImage"))
    {
        return Err(format!("Icons can't have <{linked}>."));
    }
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default())
        .map_err(|e| format!("Not a valid SVG: {e}."))?;
    if !tree.root().has_children() {
        return Err("The SVG draws nothing.".to_owned());
    }
    Ok(())
}

impl Icon {
    const ALL: [Icon; 66] = [
        Icon::Plus,
        Icon::ArrowUp,
        Icon::Stop,
        Icon::Folder,
        Icon::FolderOpen,
        Icon::ChevronRight,
        Icon::ChevronDown,
        Icon::Terminal,
        Icon::File,
        Icon::Pencil,
        Icon::Search,
        Icon::Globe,
        Icon::Check,
        Icon::X,
        Icon::Claude,
        Icon::Codex,
        Icon::Antigravity,
        Icon::Cpu,
        Icon::Sparkle,
        Icon::Copy,
        Icon::List,
        Icon::Bot,
        Icon::Shield,
        Icon::Message,
        Icon::Tool,
        Icon::Alert,
        Icon::Paperclip,
        Icon::Slash,
        Icon::Trash,
        Icon::Help,
        Icon::Info,
        Icon::Puzzle,
        Icon::Layout,
        Icon::Refresh,
        Icon::Command,
        Icon::Sidebar,
        Icon::PanelRight,
        Icon::Details,
        Icon::Columns,
        Icon::Rows,
        Icon::Grip,
        Icon::Fork,
        Icon::Code,
        Icon::Archive,
        Icon::Unarchive,
        Icon::Pin,
        Icon::Sliders,
        Icon::Palette,
        Icon::Branch,
        Icon::GitMerge,
        Icon::Glow,
        Icon::Circle,
        Icon::CircleDashed,
        Icon::CircleDashedDot,
        Icon::CircleHalf,
        Icon::CircleCheck,
        Icon::CircleX,
        Icon::Maximize,
        Icon::Bell,
        Icon::BellOff,
        Icon::ExternalLink,
        Icon::ArrowLeft,
        Icon::Image,
        Icon::Monitor,
        Icon::Key,
        Icon::Orchestra,
    ];
}

const CIRCLE_DASHED_SEGMENTS: u8 = 8;
const CIRCLE_DASHED_CENTER: f64 = 12.0;
const CIRCLE_DASHED_RADIUS: f64 = 9.0;
const CIRCLE_DASHED_SWEEP_RATIO: f64 = 0.34;

/// Generates evenly spaced circular arcs on `(12, 12)` with radius `9`, with a
/// dash centered at 12 o'clock (`-PI / 2`), instead of hand-typed coordinates.
///
/// With `stroke-width="2"` and round linecaps, each dash visually extends by
/// `asin(1 / 9)` (~6.4°) on both ends (~12.8° total). Eight segments (45° step)
/// with a 34% path sweep (~15.3°) yield ~28.1° visual dashes and ~16.9° uniform
/// gaps — symmetric across every axis and cleanly separated at 12.5 pt.
fn circle_dashed_body() -> String {
    use std::fmt::Write as _;

    let step = std::f64::consts::TAU / f64::from(CIRCLE_DASHED_SEGMENTS);
    let half_sweep = step * CIRCLE_DASHED_SWEEP_RATIO * 0.5;
    let r = CIRCLE_DASHED_RADIUS;

    // `<path d=""/>` (12 bytes) + up to ~36 bytes per segment.
    let mut out = String::with_capacity(12 + usize::from(CIRCLE_DASHED_SEGMENTS) * 36);
    out.push_str(r#"<path d=""#);
    for i in 0..CIRCLE_DASHED_SEGMENTS {
        let center = -std::f64::consts::FRAC_PI_2 + f64::from(i) * step;
        let a0 = center - half_sweep;
        let a1 = center + half_sweep;
        let x0 = CIRCLE_DASHED_CENTER + r * a0.cos();
        let y0 = CIRCLE_DASHED_CENTER + r * a0.sin();
        let x1 = CIRCLE_DASHED_CENTER + r * a1.cos();
        let y1 = CIRCLE_DASHED_CENTER + r * a1.sin();
        // Writing to a String cannot fail.
        let _ = write!(out, "M{x0:.3} {y0:.3}A{r} {r} 0 0 1 {x1:.3} {y1:.3}");
    }
    out.push_str(r#""/>"#);
    out
}

/// Serves the icon set to GPUI's `svg()` element.
pub struct Assets;

/// A filled round dot, as a mask (tinted at render time). Not one of the
/// icons plugins can name: the host draws it for [`super::spinner`].
pub const DOT_PATH: &str = "shapes/dot.svg";

/// The window buttons' glyphs off the Mac (`plugins::root`), drawn as
/// Windows draws them: 10 px, with hairline strokes. Not for plugins either.
pub const WINDOW_MINIMIZE: &str = "shapes/window-minimize.svg";
pub const WINDOW_MAXIMIZE: &str = "shapes/window-maximize.svg";
pub const WINDOW_RESTORE: &str = "shapes/window-restore.svg";
pub const WINDOW_CLOSE: &str = "shapes/window-close.svg";

/// A [`WINDOW_MINIMIZE`]… glyph's SVG.
fn window_glyph(path: &str) -> Option<&'static [u8]> {
    Some(match path {
        WINDOW_MINIMIZE => {
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" viewBox="0 0 10 10"><path d="M0 5.5h10" stroke="black"/></svg>"#
        }
        WINDOW_MAXIMIZE => {
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" viewBox="0 0 10 10"><rect x=".5" y=".5" width="9" height="9" rx="1" fill="none" stroke="black"/></svg>"#
        }
        WINDOW_RESTORE => {
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="black"><rect x=".5" y="2.5" width="7" height="7" rx="1"/><path d="M2.5 .5h6a1 1 0 0 1 1 1v6"/></svg>"#
        }
        WINDOW_CLOSE => {
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" viewBox="0 0 10 10"><path d="M.6 .6l8.8 8.8M9.4 .6l-8.8 8.8" stroke="black" stroke-width="1.15"/></svg>"#
        }
        _ => return None,
    })
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(svg) = window_glyph(path) {
            return Ok(Some(Cow::Borrowed(svg)));
        }
        if path == DOT_PATH {
            return Ok(Some(Cow::Borrowed(
                br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><circle cx="12" cy="12" r="12" fill="black"/></svg>"#,
            )));
        }
        let Some(name) = path.strip_prefix("icons/").and_then(|p| p.strip_suffix(".svg")) else {
            return Ok(None);
        };
        Ok(Icon::ALL.iter().find(|i| i.name() == name).map(|icon| {
            Cow::Owned(
                format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">{}</svg>"#,
                    icon.body()
                )
                .into_bytes(),
            )
        }))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(Icon::ALL.iter().map(|i| i.path()).filter(|p| p.starts_with(path)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHECK: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M5 12l5 5L20 7" stroke="black"/></svg>"#;

    #[test]
    fn a_plugin_icon_is_a_small_whole_svg_that_draws() {
        assert_eq!(check_plugin_icon("pi", CHECK), Ok(()));
        assert_eq!(check_plugin_icon("a-1", CHECK), Ok(()));
        for name in ["", "Pi", "a/b", "a b", "é", &"a".repeat(65)] {
            assert!(check_plugin_icon(name, CHECK).is_err(), "name {name:?}");
        }
        let refused = |svg: &str| check_plugin_icon("x", svg).unwrap_err();
        assert!(refused("not xml <").starts_with("Not valid XML"));
        assert!(refused(r#"<path d="M0 0h24"/>"#).contains("root must be <svg>"), "a fragment");
        let big = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><!--{}--></svg>"#,
            "x".repeat(40_000)
        );
        assert!(refused(&big).contains("32768"), "too large");
        let image = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="http://www.w3.org/1999/xlink"><path d="M0 0h9" stroke="black"/><x:image href="/etc/hosts"/></svg>"#;
        assert_eq!(refused(image), "Icons can't have <image>.");
        let fe = r#"<svg xmlns="http://www.w3.org/2000/svg"><filter id="f"><feImage href="a.png"/></filter><path d="M0 0h9" stroke="black" filter="url(#f)"/></svg>"#;
        assert_eq!(refused(fe), "Icons can't have <feImage>.");
        assert_eq!(
            refused(r#"<svg xmlns="http://www.w3.org/2000/svg"></svg>"#),
            "The SVG draws nothing."
        );
        // A path usvg can't read parses, and draws nothing.
        let bad_path =
            r#"<svg xmlns="http://www.w3.org/2000/svg"><path d="oops" stroke="black"/></svg>"#;
        assert_eq!(refused(bad_path), "The SVG draws nothing.");
    }

    #[test]
    fn every_icon_is_found_by_its_name_and_draws() {
        for icon in Icon::ALL {
            assert_eq!(Icon::from_name(icon.name()), Some(icon));
            let bytes = Assets.load(icon.path().as_ref()).expect("asset load").expect("svg");
            let svg = std::str::from_utf8(&bytes).expect("utf-8 svg");
            assert_eq!(check_plugin_icon(icon.name(), svg), Ok(()), "{}", icon.name());
        }
        assert_eq!(Icon::from_name("orchestra"), Some(Icon::Orchestra));
    }

    #[test]
    fn app_icons_parse_and_decode() {
        for icon in AppIcon::ALL {
            assert_eq!(AppIcon::parse(icon.name()), Some(icon));
            assert_eq!(AppIcon::from_icon_name(&format!("{APP_ICON}-{}", icon.name())), Some(icon));
            let img = image::load_from_memory_with_format(icon.png(), image::ImageFormat::Png)
                .expect("valid PNG");
            assert_eq!((img.width(), img.height()), (512, 512));
        }
    }

    #[test]
    fn auto_icon_schedule_and_boundaries() {
        for h in 0..24 {
            let expected = match h {
                6..=7 | 17..=19 => AppIcon::GoldenHour,
                8..=16 => AppIcon::Midday,
                _ => AppIcon::Night,
            };
            assert_eq!(AppIcon::for_local_hour(h), expected, "hour {h}");
        }
        assert_eq!(AppIcon::seconds_until_next_boundary(5, 59, 59), 1);
        assert_eq!(AppIcon::seconds_until_next_boundary(6, 0, 0), 2 * 3600);
        assert_eq!(AppIcon::seconds_until_next_boundary(8, 0, 0), 9 * 3600);
        assert_eq!(AppIcon::seconds_until_next_boundary(17, 0, 0), 3 * 3600);
        assert_eq!(AppIcon::seconds_until_next_boundary(20, 0, 0), 10 * 3600);
        assert_eq!(AppIcon::seconds_until_next_boundary(23, 59, 59), 6 * 3600 + 1);
    }

    #[test]
    fn circle_dashed_dot_is_a_faint_ring_around_a_solid_dot() {
        let bytes = Assets
            .load(Icon::CircleDashedDot.path().as_ref())
            .expect("asset load")
            .expect("circle-dashed-dot svg");
        let svg = std::str::from_utf8(&bytes).expect("utf-8 svg");
        assert!(svg.contains(&format!(r#"<g stroke-opacity="0.52">{}</g>"#, circle_dashed_body())));
        assert!(svg.contains(r#"<circle cx="12" cy="12" r="3.3" fill="black" stroke="none"/>"#));
    }

    #[test]
    fn circle_dashed_arcs_are_symmetric_and_separated() {
        let bytes = Assets
            .load(Icon::CircleDashed.path().as_ref())
            .expect("asset load")
            .expect("circle-dashed svg");
        let svg = std::str::from_utf8(&bytes).expect("utf-8 svg");
        let (_, rest) = svg.split_once(r#"<path d=""#).expect("path element");
        let (d, _) = rest.split_once(r#""/>"#).expect("closing path");

        let parse_xy = |s: &str| -> (f64, f64) {
            let (x, y) = s.split_once(' ').expect("x y");
            (x.parse().expect("x"), y.parse().expect("y"))
        };
        let arcs: Vec<((f64, f64), (f64, f64))> = d
            .split('M')
            .filter(|part| !part.is_empty())
            .map(|part| {
                let (start, end) = part.split_once("A9 9 0 0 1 ").expect("arc command");
                (parse_xy(start), parse_xy(end))
            })
            .collect();

        assert_eq!(arcs.len(), 8);

        let step = std::f64::consts::TAU / 8.0;
        let expected_sweep = step * CIRCLE_DASHED_SWEEP_RATIO;
        let expected_gap = step * (1.0 - CIRCLE_DASHED_SWEEP_RATIO);
        // Round linecaps for stroke-width 2 add asin(1 / r) at each end.
        let round_cap_overhang = 2.0 * (1.0 / CIRCLE_DASHED_RADIUS).asin();

        let angle = |(x, y): (f64, f64)| -> f64 {
            let dx = x - CIRCLE_DASHED_CENTER;
            let dy = y - CIRCLE_DASHED_CENTER;
            let radius = dx.hypot(dy);
            assert!(
                (radius - CIRCLE_DASHED_RADIUS).abs() < 0.002,
                "point ({x}, {y}) drifted off circle: r={radius}"
            );
            dy.atan2(dx)
        };
        let cw_delta =
            |from: f64, to: f64| -> f64 { (to - from).rem_euclid(std::f64::consts::TAU) };

        let angles: Vec<(f64, f64)> = arcs.iter().map(|&(p0, p1)| (angle(p0), angle(p1))).collect();
        for (i, &(a0, a1)) in angles.iter().enumerate() {
            let sweep = cw_delta(a0, a1);
            assert!(
                (sweep - expected_sweep).abs() < 0.002,
                "segment {i} sweep {sweep} != {expected_sweep}"
            );

            let (next_a0, _) = angles[(i + 1) % angles.len()];
            let gap = cw_delta(a1, next_a0);
            assert!(
                (gap - expected_gap).abs() < 0.002,
                "gap after segment {i} is {gap} != {expected_gap}"
            );
            assert!(
                gap - round_cap_overhang > 0.25,
                "gap after segment {i} leaves too little visual clearance: {}",
                gap - round_cap_overhang
            );
        }

        // Segment 0 is centered at 12 o'clock (-PI/2), segment 4 at 6 o'clock,
        // and opposite segments are reflections across (12, 12).
        let ((x0, y0), (x1, y1)) = arcs[0];
        assert!(((x0 + x1) * 0.5 - CIRCLE_DASHED_CENTER).abs() < 0.002);
        assert!((y0 - y1).abs() < 0.002);
        assert!(y0 < CIRCLE_DASHED_CENTER);

        let ((bx0, by0), (bx1, by1)) = arcs[4];
        assert!(((bx0 + bx1) * 0.5 - CIRCLE_DASHED_CENTER).abs() < 0.002);
        assert!((by0 - by1).abs() < 0.002);
        assert!(by0 > CIRCLE_DASHED_CENTER);

        for i in 0..4 {
            let ((ax0, ay0), (ax1, ay1)) = arcs[i];
            let ((ox0, oy0), (ox1, oy1)) = arcs[i + 4];
            assert!(((ax0 + ox0) * 0.5 - CIRCLE_DASHED_CENTER).abs() < 0.002);
            assert!(((ay0 + oy0) * 0.5 - CIRCLE_DASHED_CENTER).abs() < 0.002);
            assert!(((ax1 + ox1) * 0.5 - CIRCLE_DASHED_CENTER).abs() < 0.002);
            assert!(((ay1 + oy1) * 0.5 - CIRCLE_DASHED_CENTER).abs() < 0.002);
        }
    }
}
