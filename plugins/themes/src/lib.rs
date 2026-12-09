//! Color themes. Dark is the app's own palette; the others override its
//! tokens at runtime with `host::set_theme`. Pick one from ⌘K ("Theme: …") or
//! the Themes panel; the choice is saved and applied again on launch.
//!
//! To add a theme, add an entry to [`THEMES`]: tokens it doesn't mention keep
//! the dark values (the full list is at the top of the SDK's `el.rs`, plus
//! `ansi-0` … `ansi-15` for terminals).

use hal_sdk::{
    interests::{Interest, Topic},
    *,
};

const THEME_KEY: &str = "theme";
const SEE_THROUGH_KEY: &str = "see-through";
const BLUR_KEY: &str = "blur";
const MOTION_KEY: &str = "motion";
const UI_FONT_KEY: &str = "font-ui";
const MONO_FONT_KEY: &str = "font-mono";
/// Text sizes in px that the host takes (`set-text-size`).
const TEXT_SIZE_MIN: f32 = 9.;
const TEXT_SIZE_MAX: f32 = 24.;
/// Where Appearance is shown: its size fields get the saved sizes as it opens.
const PANEL: &str = "panel:hal.themes/themes";

/// A font on offer: (the family `set-fonts` gets, "" for the app's own;
/// what the picker calls it; the family that draws its name).
type FontChoice = (&'static str, &'static str, &'static str);

/// For everything but code. The host bundles all but the system font.
const UI_FONTS: [FontChoice; 4] = [
    ("", "System (SF Pro)", ".SystemUIFont"),
    ("Inter", "Inter", "Inter"),
    ("Geist", "Geist", "Geist"),
    ("IBM Plex Sans", "IBM Plex Sans", "IBM Plex Sans"),
];
/// [`UI_FONTS`] off the Mac, where the system's font isn't SF Pro.
const UI_FONTS_PC: [FontChoice; 4] = [
    ("", "System", ".SystemUIFont"),
    ("Inter", "Inter", "Inter"),
    ("Geist", "Geist", "Geist"),
    ("IBM Plex Sans", "IBM Plex Sans", "IBM Plex Sans"),
];
/// For code, diffs, file views and terminals. The host bundles these but
/// Menlo, and loads SF Mono from macOS.
const MONO_FONTS: [FontChoice; 6] = [
    ("", "Menlo", "Menlo"),
    (".SF NS Mono", "SF Mono", ".SF NS Mono"),
    ("JetBrains Mono", "JetBrains Mono", "JetBrains Mono"),
    ("Geist Mono", "Geist Mono", "Geist Mono"),
    ("CommitMono", "Commit Mono", "CommitMono"),
    ("IBM Plex Mono", "IBM Plex Mono", "IBM Plex Mono"),
];
/// [`MONO_FONTS`] off the Mac, where the app's own is JetBrains Mono (so it
/// isn't offered twice) and there's no SF Mono to load.
const MONO_FONTS_PC: [FontChoice; 4] = [
    ("", "JetBrains Mono", "JetBrains Mono"),
    ("Geist Mono", "Geist Mono", "Geist Mono"),
    ("CommitMono", "Commit Mono", "CommitMono"),
    ("IBM Plex Mono", "IBM Plex Mono", "IBM Plex Mono"),
];

/// Whether a translucent theme shows the desktop through the window: the
/// host keeps it opaque on Windows (`hal.root`), where it would show the
/// desktop unblurred.
fn can_see_through() -> bool {
    see_through_on(hal_sdk::util::host_os())
}

/// Whether the window can show the desktop through it on `os`.
fn see_through_on(os: &str) -> bool {
    os != "windows"
}

/// Whether the host blurs what shows through: only the Mac's has a backdrop
/// to blur (`ui::backdrop`).
fn can_blur() -> bool {
    hal_sdk::util::on_mac()
}

/// What a theme's card says. Glass's see-through and blur hold only where
/// the host does them ([`can_see_through`], [`can_blur`]).
fn theme_description(theme: &Theme) -> &'static str {
    match theme.id {
        "glass" if !can_see_through() => {
            "Cool slate panels with light-catching edges and a sand accent"
        }
        "glass" if !can_blur() => "Translucent slate panels over your desktop",
        _ => theme.description,
    }
}

/// Where the app icon shows, under the icons. Only the Mac's host sets the
/// running app's icon (`set_dock_icon`); elsewhere it's the app's own.
fn app_icon_note() -> &'static str {
    if hal_sdk::util::on_mac() {
        "In the Dock and ⌘Tab while the app runs, and in the app. Auto follows the local clock \
         (Midday, Golden hour, Night). Finder keeps the one the app came with."
    } else {
        "Shown inside the app only. Auto follows the local clock (Midday, Golden hour, Night)."
    }
}

/// Which font a picker sets.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Ui,
    Mono,
}

impl Slot {
    fn name(self) -> &'static str {
        match self {
            Slot::Ui => "ui",
            Slot::Mono => "mono",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        match name {
            "ui" => Some(Slot::Ui),
            "mono" => Some(Slot::Mono),
            _ => None,
        }
    }

    fn choices(self) -> &'static [FontChoice] {
        match self {
            Slot::Ui if hal_sdk::util::on_mac() => &UI_FONTS,
            Slot::Ui => &UI_FONTS_PC,
            Slot::Mono if hal_sdk::util::on_mac() => &MONO_FONTS,
            Slot::Mono => &MONO_FONTS_PC,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Slot::Ui => UI_FONT_KEY,
            Slot::Mono => MONO_FONT_KEY,
        }
    }

    /// Where its text size is saved, and its field's id.
    fn size_key(self) -> &'static str {
        match self {
            Slot::Ui => "text-size",
            Slot::Mono => "code-text-size",
        }
    }

    /// The app's own text size in px: most interface text, and code's.
    fn default_size(self) -> f32 {
        match self {
            Slot::Ui => 13.,
            Slot::Mono => 12.5,
        }
    }

    /// Its text size's ⌘K commands start with this.
    fn size_command(self) -> &'static str {
        match self {
            Slot::Ui => "Text size",
            Slot::Mono => "Code text size",
        }
    }
}

/// The app icons (the host's `app-icon` names) and what the picker calls them.
const APP_ICONS: [(&str, &str); 8] = [
    ("original", "Original"),
    ("pale-blue", "Pale blue"),
    ("blueprint", "Blueprint"),
    ("midday", "Midday"),
    ("golden-hour", "Golden hour"),
    ("night", "Night"),
    ("storm", "Storm"),
    ("auto", "Auto"),
];

// The former segmented controls stored indexes. These stops also keep the
// palette's "more"/"less" commands useful for larger adjustments.
const TRANSPARENCY_PRESETS: [u8; 5] = [0, 12, 25, 41, 58];
const BLUR_PRESETS: &[u8] = &[0, 12, 30, 60];
const TRANSPARENCY_KEY: &str = "transparency-percent";
const LIGHT_TRANSPARENCY_KEY: &str = "transparency-percent:light";
const BLUR_RADIUS_KEY: &str = "blur-radius";
const SLIDER_MAX: u8 = 100;

fn default_transparency(theme_id: &str) -> u8 {
    if theme_id == "light" { 0 } else { 12 }
}

fn transparency_key(theme_id: &str) -> &'static str {
    if theme_id == "light" { LIGHT_TRANSPARENCY_KEY } else { TRANSPARENCY_KEY }
}

fn saved_transparency(theme_id: &str) -> u8 {
    let default = default_transparency(theme_id);
    if theme_id == "light" {
        return host::kv_get(LIGHT_TRANSPARENCY_KEY)
            .and_then(|s| s.parse::<u8>().ok())
            .map_or(default, |v| v.min(SLIDER_MAX));
    }
    // Glass used the Smoky preset when the old Transparency control was Off.
    let mut legacy_transparency = TRANSPARENCY_PRESETS;
    if theme_id == "glass" {
        legacy_transparency[0] = legacy_transparency[2];
    }
    saved_slider(TRANSPARENCY_KEY, SEE_THROUGH_KEY, &legacy_transparency, default)
}

fn saved_slider(key: &str, old_key: &str, presets: &[u8], default: u8) -> u8 {
    if let Some(value) = host::kv_get(key).and_then(|s| s.parse::<u8>().ok()) {
        return value.min(SLIDER_MAX);
    }
    let value = host::kv_get(old_key)
        .and_then(|s| s.parse::<usize>().ok())
        .and_then(|index| presets.get(index).copied())
        .unwrap_or(default);
    host::kv_set(key, Some(&value.to_string()));
    value
}

fn next_preset(current: u8, presets: &[u8], increase: bool) -> u8 {
    if increase {
        presets.iter().copied().find(|&value| value > current).unwrap_or(SLIDER_MAX)
    } else {
        presets.iter().rev().copied().find(|&value| value < current).unwrap_or(0)
    }
}
/// What moves (`host::set_motion`): (name, the command's, windows, panes).
/// Windows fade and settle in and out as they open and close (⌘K, the
/// mini-agent, Settings); panes glide to make room as one is dragged.
const MOTION: [(&str, &str, bool, bool); 3] = [
    ("Off", "off", false, false),
    ("Windows", "windows only", true, false),
    ("Windows and panes", "windows and panes", true, true),
];
/// Windows only: panes gliding costs a frame of several ms per refresh while they move
/// (see the 2026-11-24 history), so it waits to be asked for.
const MOTION_DEFAULT: usize = 1;
/// Dark's own panes (it overrides nothing), for making them see-through.
const DARK_PANES: [(&str, u32); 2] = [("app-bg", 0x0e0e10ff), ("sidebar-bg", 0x131315ff)];

struct Theme {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    /// Token overrides on top of the dark palette (0xRRGGBBAA).
    tokens: &'static [(&'static str, u32)],
    /// Colors for the preview card: app-bg, sidebar-bg, surface, border,
    /// text, text-muted, accent.
    preview: [u32; 7],
}

const THEMES: &[Theme] = &[
    Theme {
        id: "dark",
        name: "Dark",
        description: "Neutral zinc surfaces with a sand accent",
        tokens: &[],
        preview: [
            0x0e0e10ff, 0x131315ff, 0x18181bff, 0x26262bff, 0xe7e7eaff, 0xa1a1aaff, 0xd8bc8cff,
        ],
    },
    Theme {
        id: "light",
        name: "Light",
        description: "Warm parchment and cream, easy on the eyes, with darker accents",
        tokens: LIGHT,
        preview: [
            0xf6f1e4ff, 0xede6d6ff, 0xebe4d3ff, 0xdbd2bdff, 0x2e2a22ff, 0x5f584bff, 0x8b6b3dff,
        ],
    },
    Theme {
        id: "oled",
        name: "OLED Black",
        description: "Pure black backgrounds, so OLED screens switch pixels off",
        tokens: OLED,
        preview: [
            0x000000ff, 0x000000ff, 0x0b0b0cff, 0x1f1f23ff, 0xe7e7eaff, 0xa1a1aaff, 0xd8bc8cff,
        ],
    },
    Theme {
        id: "glass",
        name: "Glass",
        description: "Transparent frosted panels over your blurred desktop",
        tokens: GLASS,
        preview: [
            0x2a2d3aff, 0x23252fff, 0x343744ff, 0x4a4d5cff, 0xf2f2f5ff, 0xb4b6c2ff, 0xdfc69aff,
        ],
    },
];

/// The window shows the desktop through it, blurred: a translucent `app-bg`
/// tells the host to make the window see-through. Panels are tints over it,
/// borders are light catching edges, and menus and popovers stay nearly
/// opaque so they read over anything.
const GLASS: &[(&str, u32)] = &[
    ("app-bg", 0x16171db8),
    ("sidebar-bg", 0x0000001f),
    ("surface", 0xffffff0f),
    ("surface-raised", 0x353845e6),
    ("surface-hover", 0xffffff17),
    ("code-bg", 0x00000021),
    ("user-bubble", 0xffffff14),
    ("border", 0xffffff1c),
    ("border-strong", 0xffffff29),
    ("text", 0xf2f2f5ff),
    ("text-muted", 0xc3c5cfff),
    ("text-faint", 0x9699a8ff),
    ("accent", 0xdfc69aff),
    ("accent-hover", 0xebd6b2ff),
    ("accent-soft", 0xdfc69a33),
    ("selection", 0xdfc69a4d),
    // Black: translucent, as shells paint whole screens with it.
    ("ansi-0", 0x00000047),
];

const LIGHT: &[(&str, u32)] = &[
    ("app-bg", 0xf6f1e4ff),
    ("sidebar-bg", 0xede6d6ff),
    ("surface", 0xebe4d3ff),
    ("surface-raised", 0xe6deccff),
    ("surface-hover", 0xdfd6c2ff),
    ("code-bg", 0xf1ebddff),
    ("user-bubble", 0xeae2d0ff),
    ("border", 0xdbd2bdff),
    ("border-strong", 0xcbc0a8ff),
    ("text", 0x2e2a22ff),
    ("text-muted", 0x5f584bff),
    ("text-faint", 0x8f8676ff),
    ("accent", 0x8b6b3dff),
    ("accent-hover", 0x765a32ff),
    ("accent-soft", 0x8b6b3d24),
    ("selection", 0x8b6b3d33),
    ("success", 0x16a34aff),
    ("danger", 0xdc2626ff),
    ("danger-soft", 0xdc262614),
    ("warning", 0xb45309ff),
    ("warning-soft", 0xf59e0b1f),
    ("info", 0x0369a1ff),
    ("series-1", 0x2563ebff),
    ("series-2", 0x9e6b0bff),
    ("series-3", 0x7e22ceff),
    ("series-4", 0xc8521aff),
    ("series-5", 0x1b8744ff),
    ("series-6", 0xcc2968ff),
    ("series-7", 0x0d8278ff),
    ("series-8", 0x606b7bff),
    ("diff-add-bg", 0x16a34a1c),
    ("diff-del-bg", 0xdc26261c),
    // Code: dark enough to read on cream.
    ("syntax-comment", 0x8f8676ff),
    ("syntax-keyword", 0x7c3aedff),
    ("syntax-operator", 0x0369a1ff),
    ("syntax-string", 0x2e7d32ff),
    ("syntax-number", 0xc2410cff),
    ("syntax-constant", 0xc2410cff),
    ("syntax-function", 0x1d4ed8ff),
    ("syntax-type", 0x0f766eff),
    ("syntax-tag", 0xbe123cff),
    ("syntax-attribute", 0xa16207ff),
    ("syntax-variable", 0x9a3412ff),
    // Terminal: dark enough to read on cream; "white" is a mid warm grey.
    ("ansi-0", 0x2e2a22ff),
    ("ansi-1", 0xc62828ff),
    ("ansi-2", 0x2e7d32ff),
    ("ansi-3", 0x9a6700ff),
    ("ansi-4", 0x1d5fd0ff),
    ("ansi-5", 0x8e3fc4ff),
    ("ansi-6", 0x0f7b8aff),
    ("ansi-7", 0x7d7566ff),
    ("ansi-8", 0x5f584bff),
    ("ansi-9", 0xe0453aff),
    ("ansi-10", 0x3d9a46ff),
    ("ansi-11", 0xb7791fff),
    ("ansi-12", 0x3b82f6ff),
    ("ansi-13", 0xa855f7ff),
    ("ansi-14", 0x0891b2ff),
    ("ansi-15", 0x48423aff),
];

const OLED: &[(&str, u32)] = &[
    ("app-bg", 0x000000ff),
    ("sidebar-bg", 0x000000ff),
    ("surface", 0x0b0b0cff),
    ("surface-raised", 0x151517ff),
    ("surface-hover", 0x1d1d20ff),
    ("code-bg", 0x000000ff),
    ("user-bubble", 0x161618ff),
    ("border", 0x1f1f23ff),
    ("border-strong", 0x2e2e33ff),
];

fn find(id: &str) -> Option<&'static Theme> {
    THEMES.iter().find(|t| t.id == id)
}

#[derive(Default)]
struct Themes {
    current: String,
    /// Transparency in percent and blur radius in points.
    see_through: u8,
    blur: u8,
    motion: usize,
    /// The families picked ("" for the app's own).
    ui_font: String,
    mono_font: String,
    /// The font picker that's open.
    open: Option<Slot>,
    /// Text sizes in px, interface and code (`Slot::default_size` for the
    /// app's own).
    ui_size: f32,
    mono_size: f32,
    /// Whether Appearance was on screen, to fill its fields as it opens.
    shown: bool,
}

/// `14`, `13.5`: a size as the field shows it.
fn size_text(size: f32) -> String {
    format!("{}", (size * 10.).round() / 10.)
}

/// A size typed into the field, if it's one the host takes.
fn parse_size(text: &str) -> Option<f32> {
    let text = text.trim();
    let text = text.strip_suffix("px").unwrap_or(text).trim_end();
    text.parse::<f32>().ok().filter(|s| (TEXT_SIZE_MIN..=TEXT_SIZE_MAX).contains(s))
}

/// Tell the host what moves at `level` of `MOTION`.
fn apply_motion(level: usize) {
    let (_, _, windows, panes) = MOTION[level.min(MOTION.len() - 1)];
    host::set_motion(windows, panes);
}

/// `theme`'s tokens at `see_through` percent transparency. At 0 every
/// theme's `app-bg` is opaque, Glass's included.
fn theme_tokens(theme: &Theme, see_through: u8) -> Vec<(String, u32)> {
    let alpha = (u32::from(100 - see_through.min(SLIDER_MAX)) * 255 + 50) / 100;
    let mut tokens: Vec<(String, u32)> =
        theme.tokens.iter().map(|&(t, rgba)| (t.to_owned(), rgba)).collect();
    if see_through > 0 || theme.id == "glass" {
        // The panes go transparent: the background at the level's opacity,
        // the sidebar a lighter tint over it (it's drawn on top). Glass's
        // sidebar is a tint already.
        let base = |token: &str| {
            tokens
                .iter()
                .find(|(t, _)| t == token)
                .map(|(_, v)| *v)
                .or_else(|| DARK_PANES.iter().find(|(t, _)| *t == token).map(|(_, v)| *v))
        };
        let mut set = vec![];
        if let Some(bg) = base("app-bg") {
            set.push(("app-bg", (bg & 0xffff_ff00) | alpha));
        }
        if theme.id != "glass"
            && let Some(sidebar) = base("sidebar-bg")
        {
            set.push(("sidebar-bg", (sidebar & 0xffff_ff00) | (alpha / 2)));
        }
        for (token, value) in set {
            tokens.retain(|(t, _)| t != token);
            tokens.push((token.to_owned(), value));
        }
    }
    tokens
}

impl Themes {
    fn apply(&mut self, id: &str) {
        let Some(theme) = find(id) else { return };
        theme.id.clone_into(&mut self.current);
        // On Windows the window stays opaque (`hal.root`), so a translucent
        // `app-bg` would only blend with the window's own grey.
        self.see_through = if can_see_through() { saved_transparency(theme.id) } else { 0 };
        host::set_theme(&theme_tokens(theme, self.see_through));
    }

    fn set_transparency(&mut self, level: u8) {
        self.see_through = level.min(SLIDER_MAX);
        host::kv_set(transparency_key(&self.current), Some(&self.see_through.to_string()));
        let current = self.current.clone();
        self.apply(&current);
    }

    fn set_blur(&mut self, level: u8) {
        self.blur = level.min(SLIDER_MAX);
        host::kv_set(BLUR_RADIUS_KEY, Some(&self.blur.to_string()));
        host::set_blur(f32::from(self.blur));
    }

    fn set_motion(&mut self, level: usize) {
        self.motion = level.min(MOTION.len() - 1);
        host::kv_set(MOTION_KEY, Some(&self.motion.to_string()));
        apply_motion(self.motion);
    }

    fn font(&self, slot: Slot) -> &str {
        match slot {
            Slot::Ui => &self.ui_font,
            Slot::Mono => &self.mono_font,
        }
    }

    /// Pick `family` for `slot`, save it and tell the host. Only what's on
    /// offer: anything else is the app's own.
    fn set_font(&mut self, slot: Slot, family: &str) {
        let family = slot.choices().iter().find(|c| c.0 == family).map_or("", |c| c.0);
        match slot {
            Slot::Ui => family.clone_into(&mut self.ui_font),
            Slot::Mono => family.clone_into(&mut self.mono_font),
        }
        host::kv_set(slot.key(), (!family.is_empty()).then_some(family));
        host::set_fonts(&self.ui_font, &self.mono_font);
    }

    fn size(&self, slot: Slot) -> f32 {
        match slot {
            Slot::Ui => self.ui_size,
            Slot::Mono => self.mono_size,
        }
    }

    /// Set `slot`'s text size, save it and tell the host.
    fn set_size(&mut self, slot: Slot, size: f32) {
        let size = size.clamp(TEXT_SIZE_MIN, TEXT_SIZE_MAX);
        match slot {
            Slot::Ui => self.ui_size = size,
            Slot::Mono => self.mono_size = size,
        }
        let saved = (size != slot.default_size()).then(|| size_text(size));
        host::kv_set(slot.size_key(), saved.as_deref());
        host::set_text_size(self.ui_size, self.mono_size);
    }

    /// Set `slot`'s text size from a command, and show it in its field.
    fn command_size(&mut self, slot: Slot, size: f32) {
        self.set_size(slot, size);
        host::set_input_text(slot.size_key(), &size_text(self.size(slot)));
    }

    /// Put the saved sizes in their fields (they start empty).
    fn fill_size_fields(&self) {
        for slot in [Slot::Ui, Slot::Mono] {
            host::set_input_text(slot.size_key(), &size_text(self.size(slot)));
        }
    }

    /// A text size field, in px: it applies as soon as it holds a size the
    /// host takes. Empty, it shows the app's own.
    fn size_field(slot: Slot) -> El {
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .child(
                div()
                    .w(56.)
                    .px(8.)
                    .py(4.)
                    .rounded(8.)
                    .bg("surface")
                    .border(1.)
                    .border_color("border")
                    .text_sm()
                    .tooltip(format!(
                        "{} in px, {TEXT_SIZE_MIN}–{TEXT_SIZE_MAX}",
                        slot.size_command()
                    ))
                    .child(
                        text_input(slot.size_key(), size_text(slot.default_size())).max_lines(1),
                    ),
            )
            .child(text("px").text_xs().text_color("text-muted"))
    }

    /// A font picker: the current font, named in itself, that opens a list
    /// of them all, each named in itself.
    fn font_picker(&self, label: &str, slot: Slot) -> El {
        let current = self.font(slot);
        let choices = slot.choices();
        let (_, name, family) =
            choices.iter().find(|c| c.0 == current).copied().unwrap_or(choices[0]);
        let open = self.open == Some(slot);
        let menu = || {
            ui::menu_frame(OverlayAnchor::BelowLeft, "font-close").w(200.).children(
                choices.iter().map(|&(value, name, family)| {
                    ui::menu_item(name)
                        .font_family(family)
                        .selected(value == current)
                        .on_click(format!("font:{}:{value}", slot.name()))
                }),
            )
        };
        let field = ui::menu_trigger(name)
            .bordered()
            .font_family(family)
            .on_click(format!("font-open:{}", slot.name()))
            .menu_opt(open.then(menu))
            .into_el()
            .w(200.);
        div()
            .flex_row()
            .items_center()
            .gap(10.)
            .child(div().w(150.).child(text(label.to_owned()).text_xs().text_color("text-muted")))
            .child(field)
            .child(Self::size_field(slot))
    }

    /// The app icon picker: each icon as a tile, the one in use marked.
    fn app_icons() -> El {
        let current = host::app_icon();
        div().flex_row().flex_wrap().gap(8.).children(APP_ICONS.iter().map(|(name, label)| {
            let on = current == *name;
            div()
                .flex_col()
                .items_center()
                .gap(6.)
                .p(10.)
                .w(104.)
                .rounded(8.)
                .border(1.)
                .border_color(if on { "accent" } else { "border" })
                .when(on, |d| d.bg("accent-soft"))
                .when(!on, |d| d.hover(|s| s.bg("surface-hover")))
                .cursor_pointer()
                .on_click(format!("app-icon:{name}"))
                .child(icon(&format!("halicarnassus-{name}")).size(56.))
                .child(text(*label).text_xs().text_color(if on { "text" } else { "text-muted" }))
        }))
    }

    fn slider_row(label: &str, prefix: &str, value: u8, unit: &str) -> El {
        div()
            .flex_row()
            .items_center()
            .gap(10.)
            .child(div().w(92.).child(text(label.to_owned()).text_xs().text_color("text-muted")))
            .child(div().flex_1().min_w_0().max_w(240.).child(slider(prefix, u32::from(value))))
            .child(text(format!("{value}{unit}")).w(48.).text_xs().text_color("text-muted"))
    }

    /// A row of buttons, one per level, the current one raised.
    fn levels(label: &str, names: &[&str], on: usize, act: &str) -> El {
        div()
            .flex_row()
            .items_center()
            .gap(10.)
            .child(div().w(92.).child(text(label.to_owned()).text_xs().text_color("text-muted")))
            .child(
                div()
                    .flex_row()
                    .p(2.)
                    .gap(2.)
                    .rounded(8.)
                    .bg("surface")
                    .border(1.)
                    .border_color("border")
                    .children(names.iter().enumerate().map(|(ix, name)| {
                        let selected = ix == on;
                        div()
                            .px(10.)
                            .py(3.)
                            .rounded(6.)
                            .text_xs()
                            .cursor_pointer()
                            .text_color(if selected { "text" } else { "text-muted" })
                            .when(selected, |d| d.bg("surface-raised").medium())
                            .when(!selected, |d| d.hover(|s| s.bg("surface-hover")))
                            .on_click(action(act, ix))
                            .child(name.to_string())
                    })),
            )
    }

    fn pick(&mut self, id: &str) {
        if find(id).is_some() {
            self.apply(id);
            host::kv_set(THEME_KEY, Some(id));
        }
    }

    fn card(&self, theme: &Theme) -> El {
        let [app, sidebar, surface, border, fg, muted, accent] = theme.preview.map(rgba);
        let line = |width: f32, color: Color| div().w(width).h(4.).rounded(2.).bg(color);
        let preview = div()
            .flex_row()
            .w(88.)
            .h(56.)
            .flex_none()
            .rounded(6.)
            .overflow_hidden()
            .border(1.)
            .border_color("border-strong")
            .bg(app)
            .child(
                div()
                    .w(24.)
                    .h_full()
                    .bg(sidebar)
                    .border_r(1.)
                    .border_color(border.clone())
                    .p(5.)
                    .gap(4.)
                    .child(line(12., muted.clone()))
                    .child(line(10., muted.clone())),
            )
            .child(
                div().grow(1.).p(6.).gap(4.).child(line(40., fg)).child(line(28., muted)).child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(4.)
                        .p(3.)
                        .rounded(3.)
                        .bg(surface)
                        .border(1.)
                        .border_color(border)
                        .child(div().grow(1.).h(3.))
                        .child(div().size(6.).rounded_full().bg(accent)),
                ),
            );
        let on = self.current == theme.id;
        div()
            .flex_row()
            .items_center()
            .gap(12.)
            .p(8.)
            .rounded(8.)
            .border(1.)
            .border_color(if on { "accent" } else { "border" })
            .when(on, |d| d.bg("accent-soft"))
            .when(!on, |d| d.hover(|s| s.bg("surface-hover")))
            .cursor_pointer()
            .on_click(action("pick", theme.id))
            .child(preview)
            .child(
                div()
                    .grow(1.)
                    .gap(2.)
                    .child(text(theme.name).text_sm().medium().text_color("text"))
                    .child(text(theme_description(theme)).text_xs().text_color("text-muted")),
            )
            .when(on, |d| d.child(icon("check").size(14.).text_color("accent")))
    }
}

impl Plugin for Themes {
    fn manifest(&self) -> Manifest {
        let mut m = manifest("hal.themes", "Themes")
            .description("Color themes: Dark, Light, OLED Black and Glass. Settings → Appearance")
            .settings("themes", "Appearance", "palette")
            .setting("theme", "Theme", "dark light oled black glass colors");
        if can_see_through() {
            m = m.setting(
                "transparency",
                "Transparency",
                "see-through transparent translucent opacity window desktop",
            );
        }
        if can_blur() {
            m = m.setting("blur", "Blur", "frosted glass backdrop");
        }
        m = m
            .setting("motion", "Motion", "animation animate transitions fade glide reduce motion")
            .setting(
                "fonts",
                "Fonts",
                "font typeface interface code terminal monospace inter geist jetbrains plex sf \
                 text size code size bigger smaller larger zoom accessibility",
            )
            .setting(
                "app-icon",
                "App icon",
                "icon dock logo blueprint blue original golden hour sunset midday daylight clouds cumulus night moon stars torch storm lightning rain auto time of day sky mountain rock",
            )
            .command("settings", "Appearance…", None);
        for theme in THEMES {
            m = m.command(theme.id, &format!("Theme: {}", theme.name), None);
        }
        for (ix, (_, label, ..)) in MOTION.iter().enumerate() {
            m = m.command(&format!("motion-{ix}"), &format!("Motion: {label}"), None);
        }
        for (slot, what) in [(Slot::Ui, "Interface font"), (Slot::Mono, "Code font")] {
            for (ix, (_, name, _)) in slot.choices().iter().enumerate() {
                m = m.command(
                    &format!("font-{}-{ix}", slot.name()),
                    &format!("{what}: {name}"),
                    None,
                );
            }
        }
        for (name, label) in APP_ICONS {
            m = m.command(&format!("app-icon-{name}"), &format!("App icon: {label}"), None);
        }
        for slot in [Slot::Ui, Slot::Mono] {
            let (name, what) = (slot.name(), slot.size_command());
            let own = size_text(slot.default_size());
            m = m
                .command(&format!("size-{name}-larger"), &format!("{what}: larger"), None)
                .command(&format!("size-{name}-smaller"), &format!("{what}: smaller"), None)
                .command(
                    &format!("size-{name}-reset"),
                    &format!("{what}: reset to {own} px"),
                    None,
                );
        }
        if can_see_through() {
            m = m.command("clearer", "Appearance: more transparency", None).command(
                "frostier",
                "Appearance: less transparency",
                None,
            );
        }
        if can_blur() {
            m = m.command("more-blur", "Appearance: more blur", None).command(
                "less-blur",
                "Appearance: less blur",
                None,
            );
        }
        m.build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Which views are open: Appearance's text size field gets the saved
        // size as it opens (inputs start empty).
        interests::subscribe(&[Interest::all(Topic::Views)]);
        self.shown = shown(PANEL);
        let saved = |slot: Slot| {
            host::kv_get(slot.size_key())
                .and_then(|s| parse_size(&s))
                .unwrap_or_else(|| slot.default_size())
        };
        self.ui_size = saved(Slot::Ui);
        self.mono_size = saved(Slot::Mono);
        host::set_text_size(self.ui_size, self.mono_size);
        if self.shown {
            self.fill_size_fields();
        }
        let saved = |key: &str, len: usize| {
            host::kv_get(key).and_then(|s| s.parse().ok()).filter(|l: &usize| *l < len)
        };
        host::sliders(&[(SEE_THROUGH_KEY.into(), 101), (BLUR_KEY.into(), 101)]);
        self.blur = saved_slider(BLUR_RADIUS_KEY, BLUR_KEY, BLUR_PRESETS, 60);
        host::set_blur(f32::from(self.blur));
        self.motion = saved(MOTION_KEY, MOTION.len()).unwrap_or(MOTION_DEFAULT);
        apply_motion(self.motion);
        // A saved name this build doesn't offer is the app's own.
        let saved = |slot: Slot| {
            let name = host::kv_get(slot.key()).unwrap_or_default();
            slot.choices().iter().find(|c| c.0 == name).map_or("", |c| c.0).to_owned()
        };
        self.ui_font = saved(Slot::Ui);
        self.mono_font = saved(Slot::Mono);
        host::set_fonts(&self.ui_font, &self.mono_font);
        let mut saved = host::kv_get(THEME_KEY).unwrap_or_default();
        // OLED Islands was briefly a theme; its gaps are a layout setting now.
        if saved == "oled-islands" {
            saved = "oled".into();
        }
        self.apply(if find(&saved).is_some() { &saved } else { "dark" });
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        let hl = highlighted_setting(view);
        let hl = hl.as_deref();
        div()
            .size_full()
            .p(18.)
            .gap(8.)
            .scroll_y()
            .child(settings_heading("Theme", hl == Some("theme")))
            .children(THEMES.iter().map(|t| self.card(t)))
            .child(div().pt(8.).child(settings_heading("Fonts", hl == Some("fonts"))))
            .child(self.font_picker("Interface", Slot::Ui))
            .child(self.font_picker("Code and terminal", Slot::Mono))
            .when(can_see_through(), |d| {
                d.child(div().pt(8.).child(settings_heading(
                    "Appearance",
                    matches!(hl, Some("transparency" | "blur")),
                )))
                .child(Self::slider_row(
                    "Transparency",
                    SEE_THROUGH_KEY,
                    self.see_through,
                    "%",
                ))
            })
            .when(can_blur(), |d| d.child(Self::slider_row("Blur", BLUR_KEY, self.blur, " pt")))
            .child(div().pt(8.).child(settings_heading("Motion", hl == Some("motion"))))
            .child(Self::levels("Motion", &MOTION.map(|(name, ..)| name), self.motion, "motion"))
            .child(div().pt(8.).child(settings_heading("App icon", hl == Some("app-icon"))))
            .child(Self::app_icons())
            .child(text(app_icon_note()).text_xs().text_color("text-faint"))
    }

    fn on_host_event(&mut self, event: HostEvent) {
        if matches!(event, HostEvent::ViewsChanged) {
            self.on_views_changed();
        }
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(id) if id == "clearer" => {
                self.set_transparency(next_preset(self.see_through, &TRANSPARENCY_PRESETS, true))
            }
            UiEvent::Command(id) if id == "frostier" => {
                self.set_transparency(next_preset(self.see_through, &TRANSPARENCY_PRESETS, false))
            }
            UiEvent::Command(id) if id == "more-blur" => {
                self.set_blur(next_preset(self.blur, BLUR_PRESETS, true))
            }
            UiEvent::Command(id) if id == "less-blur" => {
                self.set_blur(next_preset(self.blur, BLUR_PRESETS, false))
            }
            UiEvent::Command(id) if id == "settings" => open_settings(Some("hal.themes/themes")),
            UiEvent::Command(id) if id.starts_with("size-") => {
                let Some((slot, step)) = id.trim_start_matches("size-").split_once('-') else {
                    return;
                };
                let Some(slot) = Slot::parse(slot) else { return };
                let size = match step {
                    "larger" => self.size(slot) + 1.,
                    "smaller" => self.size(slot) - 1.,
                    _ => slot.default_size(),
                };
                self.command_size(slot, size);
            }
            UiEvent::InputChanged(state) => {
                let slot = [Slot::Ui, Slot::Mono].into_iter().find(|s| s.size_key() == state.id);
                // Half-typed ("1" on the way to "16") isn't a size yet.
                if let Some(slot) = slot
                    && let Some(size) = parse_size(&state.text)
                    && size != self.size(slot)
                {
                    self.set_size(slot, size);
                }
            }
            UiEvent::Command(id) if id.starts_with("motion-") => {
                if let Ok(level) = id.trim_start_matches("motion-").parse() {
                    self.set_motion(level);
                }
            }
            UiEvent::Command(id) if id.starts_with("font-") => {
                let pick = id.trim_start_matches("font-").split_once('-').and_then(|(slot, ix)| {
                    let slot = Slot::parse(slot)?;
                    Some((slot, slot.choices().get(ix.parse::<usize>().ok()?)?.0))
                });
                if let Some((slot, family)) = pick {
                    self.set_font(slot, family);
                }
            }
            UiEvent::Command(id) if id.starts_with("app-icon-") => {
                set_app_icon(id.trim_start_matches("app-icon-"));
            }
            UiEvent::Command(id) => self.pick(&id),
            UiEvent::Action(a) => {
                if a == "font-close" {
                    self.open = None;
                } else if let Some(slot) = a.strip_prefix("font-open:").and_then(Slot::parse) {
                    self.open = if self.open == Some(slot) { None } else { Some(slot) };
                } else if let Some((slot, family)) =
                    a.strip_prefix("font:").and_then(|f| f.split_once(':'))
                    && let Some(slot) = Slot::parse(slot)
                {
                    self.open = None;
                    self.set_font(slot, family);
                } else if let Some(name) = a.strip_prefix("app-icon:") {
                    set_app_icon(name);
                } else if let Some(id) = a.strip_prefix("pick:") {
                    self.pick(id);
                } else if let Some(level) =
                    a.strip_prefix("see-through:").and_then(|l| l.parse().ok())
                {
                    self.set_transparency(level);
                } else if let Some(level) = a.strip_prefix("blur:").and_then(|l| l.parse().ok()) {
                    self.set_blur(level);
                } else if let Some(level) = a.strip_prefix("motion:").and_then(|l| l.parse().ok()) {
                    self.set_motion(level);
                }
            }
            _ => {}
        }
    }
}

/// Ask the host for app icon `name`; why it wouldn't goes to the log.
fn set_app_icon(name: &str) {
    if let Err(err) = host::set_app_icon(name) {
        host::log(&format!("[themes] {err}"));
    }
}

impl Themes {
    fn on_views_changed(&mut self) {
        let now = shown(PANEL);
        if now && !self.shown {
            self.fill_size_fields();
        }
        self.shown = now;
    }
}

export_plugin!(Themes);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_px_from_9_to_24() {
        assert_eq!(parse_size("16"), Some(16.));
        assert_eq!(parse_size(" 13.5 px "), Some(13.5));
        assert_eq!(parse_size("1"), None);
        assert_eq!(parse_size("30"), None);
        assert_eq!(parse_size("big"), None);
        assert_eq!(size_text(14.), "14");
        assert_eq!(size_text(13.5), "13.5");
    }

    #[test]
    fn light_theme_defaults_to_zero_transparency_and_uses_its_own_key() {
        assert_eq!(default_transparency("light"), 0);
        assert_eq!(default_transparency("dark"), 12);
        assert_eq!(default_transparency("oled"), 12);
        assert_eq!(default_transparency("glass"), 12);
        assert_eq!(transparency_key("light"), LIGHT_TRANSPARENCY_KEY);
        assert_eq!(transparency_key("dark"), TRANSPARENCY_KEY);
    }

    fn token(tokens: &[(String, u32)], name: &str) -> Option<u32> {
        tokens.iter().find(|(t, _)| t == name).map(|&(_, v)| v)
    }

    #[test]
    fn oled_is_pure_black_at_zero_transparency() {
        let oled = find("oled").unwrap();
        let tokens = theme_tokens(oled, 0);
        assert_eq!(token(&tokens, "app-bg"), Some(0x0000_00ff));
    }

    #[test]
    fn only_windows_keeps_the_window_opaque() {
        assert!(see_through_on("macos"));
        assert!(see_through_on("linux"));
        assert!(!see_through_on("windows"));
    }

    #[test]
    fn see_through_makes_app_bg_translucent_on_the_mac_and_linux() {
        let dark = find("dark").unwrap();
        let tokens = theme_tokens(dark, 12);
        assert_eq!(token(&tokens, "app-bg").map(|v| v & 0xff), Some(224));
    }

    #[test]
    fn glass_is_opaque_at_zero_transparency() {
        let glass = find("glass").unwrap();
        assert_eq!(token(&theme_tokens(glass, 0), "app-bg"), Some(0x1617_1dff));
        assert_eq!(token(&theme_tokens(glass, 12), "app-bg").map(|v| v & 0xff), Some(224));
    }

    #[test]
    fn every_theme_has_an_opaque_app_bg_at_zero_transparency() {
        for theme in THEMES {
            let tokens = theme_tokens(theme, 0);
            let bg = token(&tokens, "app-bg").or(Some(DARK_PANES[0].1));
            assert_eq!(bg.map(|v| v & 0xff), Some(0xff), "{}", theme.id);
        }
    }
}
