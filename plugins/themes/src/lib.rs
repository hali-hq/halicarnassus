//! Color themes. Dark is the app's own palette; the others override its
//! tokens at runtime with `host::set_theme`. Pick one from ⌘K ("Theme: …") or
//! the Themes panel; the choice is saved and applied again on launch.
//!
//! To add a theme, add an entry to [`THEMES`]: tokens it doesn't mention keep
//! the dark values (the full list is at the top of the SDK's `el.rs`, plus
//! `ansi-0` … `ansi-15` for terminals).

use hal_sdk::*;

const THEME_KEY: &str = "theme";
const SEE_THROUGH_KEY: &str = "see-through";
const BLUR_KEY: &str = "blur";
const MOTION_KEY: &str = "motion";

/// The app icons (the host's `app-icon` names) and what the picker calls them.
const APP_ICONS: [(&str, &str); 3] =
    [("original", "Original"), ("pale-blue", "Pale blue"), ("blueprint", "Blueprint")];

/// How see-through the window is, for any theme: (name, the background's
/// opacity). Above "Off" the desktop shows through the panes, blurred.
const SEE_THROUGH: [(&str, u8); 5] =
    [("Off", 0xff), ("Frosted", 0xe0), ("Smoky", 0xbe), ("Clear", 0x96), ("Crystal", 0x6c)];
/// Glass is always see-through: "Off" means this level for it.
const GLASS_SEE_THROUGH: usize = 2;
/// How strongly what shows through is blurred (and ⌘P's glass): (name, radius).
const BLUR: [(&str, f32); 4] = [("Off", 0.), ("Soft", 12.), ("Medium", 30.), ("Strong", 60.)];
const BLUR_DEFAULT: usize = 2;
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
        description: "See-through frosted panels over your blurred desktop",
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
    ("series-2", 0x65a30dff),
    ("series-3", 0x9333eaff),
    ("series-4", 0xd97706ff),
    ("series-5", 0x16a34aff),
    ("series-6", 0xdb2777ff),
    ("series-7", 0x0d9488ff),
    ("series-8", 0x64748bff),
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
    /// Indexes into `SEE_THROUGH`, `BLUR` and `MOTION`.
    see_through: usize,
    blur: usize,
    motion: usize,
}

/// Tell the host what moves at `level` of `MOTION`.
fn apply_motion(level: usize) {
    let (_, _, windows, panes) = MOTION[level.min(MOTION.len() - 1)];
    host::set_motion(windows, panes);
}

impl Themes {
    fn apply(&mut self, id: &str) {
        let Some(theme) = find(id) else { return };
        self.current = theme.id.to_owned();
        let mut level = self.see_through.min(SEE_THROUGH.len() - 1);
        if theme.id == "glass" && level == 0 {
            level = GLASS_SEE_THROUGH;
        }
        let alpha = SEE_THROUGH[level].1 as u32;
        let mut tokens: Vec<(String, u32)> =
            theme.tokens.iter().map(|&(t, rgba)| (t.to_owned(), rgba)).collect();
        if level > 0 {
            // The panes go see-through: the background at the level's opacity,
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
        host::set_theme(&tokens);
    }

    fn set_see_through(&mut self, level: usize) {
        self.see_through = level.min(SEE_THROUGH.len() - 1);
        host::kv_set(SEE_THROUGH_KEY, Some(&self.see_through.to_string()));
        let current = self.current.clone();
        self.apply(&current);
    }

    fn set_blur(&mut self, level: usize) {
        self.blur = level.min(BLUR.len() - 1);
        host::kv_set(BLUR_KEY, Some(&self.blur.to_string()));
        host::set_blur(BLUR[self.blur].1);
    }

    fn set_motion(&mut self, level: usize) {
        self.motion = level.min(MOTION.len() - 1);
        host::kv_set(MOTION_KEY, Some(&self.motion.to_string()));
        apply_motion(self.motion);
    }

    /// The app icon picker: each icon as a tile, the one in use marked.
    fn app_icons() -> El {
        let current = host::app_icon();
        div().flex_row().gap(8.).children(APP_ICONS.iter().map(|(name, label)| {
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

    /// A row of buttons, one per level, the current one raised.
    fn levels(label: &str, names: &[&str], on: usize, act: &str) -> El {
        div()
            .flex_row()
            .items_center()
            .gap(10.)
            .child(div().w(84.).child(text(label.to_owned()).text_xs().text_color("text-muted")))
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
            .bg(app.clone())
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
                    .child(text(theme.description).text_xs().text_color("text-muted")),
            )
            .when(on, |d| d.child(icon("check").size(14.).text_color("accent")))
    }
}

impl Plugin for Themes {
    fn manifest(&self) -> Manifest {
        let mut m = manifest("hal.themes", "Themes")
            .description("Color themes: Dark, Light, OLED Black and Glass. Settings → Appearance")
            .settings("themes", "Appearance", "palette")
            .setting("theme", "Theme", "dark light oled black glass colors")
            .setting("see-through", "See-through", "transparent translucent opacity window desktop")
            .setting("blur", "Blur", "frosted glass backdrop")
            .setting("motion", "Motion", "animation animate transitions fade glide reduce motion")
            .setting("app-icon", "App icon", "icon dock logo blueprint blue original")
            .command("settings", "Appearance…", None);
        for theme in THEMES {
            m = m.command(theme.id, &format!("Theme: {}", theme.name), None);
        }
        for (ix, (_, label, ..)) in MOTION.iter().enumerate() {
            m = m.command(&format!("motion-{ix}"), &format!("Motion: {label}"), None);
        }
        for (name, label) in APP_ICONS {
            m = m.command(&format!("app-icon-{name}"), &format!("App icon: {label}"), None);
        }
        m.command("clearer", "Appearance: more see-through", None)
            .command("frostier", "Appearance: less see-through", None)
            .command("more-blur", "Appearance: more blur", None)
            .command("less-blur", "Appearance: less blur", None)
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        // Nothing of the app's: Appearance draws only what it keeps itself.
        interests::subscribe(&[]);
        let saved = |key: &str, len: usize| {
            host::kv_get(key).and_then(|s| s.parse().ok()).filter(|l: &usize| *l < len)
        };
        self.see_through = saved(SEE_THROUGH_KEY, SEE_THROUGH.len()).unwrap_or(0);
        self.blur = saved(BLUR_KEY, BLUR.len()).unwrap_or(BLUR_DEFAULT);
        host::set_blur(BLUR[self.blur].1);
        self.motion = saved(MOTION_KEY, MOTION.len()).unwrap_or(MOTION_DEFAULT);
        apply_motion(self.motion);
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
            .child(div().pt(8.).child(settings_heading("Appearance", matches!(hl, Some("see-through" | "blur")))))
            .child(Self::levels(
                "See-through",
                &SEE_THROUGH.map(|(name, _)| name),
                if self.current == "glass" && self.see_through == 0 { GLASS_SEE_THROUGH } else { self.see_through },
                "see-through",
            ))
            .child(Self::levels("Blur", &BLUR.map(|(name, _)| name), self.blur, "blur"))
            .child(
                text("For every theme: see-through panes show your desktop, blurred. Blur also frosts ⌘P's new pane.")
                    .text_xs()
                    .text_color("text-faint"),
            )
            .child(div().pt(8.).child(settings_heading("Motion", hl == Some("motion"))))
            .child(Self::levels("Motion", &MOTION.map(|(name, ..)| name), self.motion, "motion"))
            .child(
                text(
                    "Windows (⌘K, the mini-agent, Settings) fade in and out as they open and close. \
                     With panes, they glide to make room as you drag one, which costs a little \
                     smoothness on a big window. Nothing moves while macOS's Reduce motion is on.",
                )
                .text_xs()
                .text_color("text-faint"),
            )
            .child(div().pt(8.).child(settings_heading("App icon", hl == Some("app-icon"))))
            .child(Self::app_icons())
            .child(
                text("In the Dock and ⌘Tab while the app runs, and in the app. Finder keeps the one the app came with.")
                    .text_xs()
                    .text_color("text-faint"),
            )
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(id) if id == "clearer" => self.set_see_through(self.see_through + 1),
            UiEvent::Command(id) if id == "frostier" => {
                self.set_see_through(self.see_through.saturating_sub(1))
            }
            UiEvent::Command(id) if id == "more-blur" => self.set_blur(self.blur + 1),
            UiEvent::Command(id) if id == "less-blur" => self.set_blur(self.blur.saturating_sub(1)),
            UiEvent::Command(id) if id == "settings" => open_settings(Some("hal.themes/themes")),
            UiEvent::Command(id) if id.starts_with("motion-") => {
                if let Ok(level) = id.trim_start_matches("motion-").parse() {
                    self.set_motion(level);
                }
            }
            UiEvent::Command(id) if id.starts_with("app-icon-") => {
                set_app_icon(id.trim_start_matches("app-icon-"));
            }
            UiEvent::Command(id) => self.pick(&id),
            UiEvent::Action(a) => {
                if let Some(name) = a.strip_prefix("app-icon:") {
                    set_app_icon(name);
                } else if let Some(id) = a.strip_prefix("pick:") {
                    self.pick(id);
                } else if let Some(level) =
                    a.strip_prefix("see-through:").and_then(|l| l.parse().ok())
                {
                    self.set_see_through(level);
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

export_plugin!(Themes);
