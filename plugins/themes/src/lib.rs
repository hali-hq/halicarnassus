//! Color themes. Dark is the app's own palette; the others override its
//! tokens at runtime with `host::set_theme`. Pick one from ⌘K ("Theme: …") or
//! the Themes panel; the choice is saved and applied again on launch.
//!
//! To add a theme, add an entry to [`THEMES`]: tokens it doesn't mention keep
//! the dark values (the full list is at the top of the SDK's `el.rs`, plus
//! `ansi-0` … `ansi-15` for terminals).

use hal_sdk::*;

const THEME_KEY: &str = "theme";
const GLASS_KEY: &str = "glass-level";

/// How see-through Glass is: (name, `app-bg` opacity), from frosted to clear.
const GLASS_LEVELS: [(&str, u8); 4] = [("Frosted", 0xe0), ("Smoky", 0xbe), ("Clear", 0x96), ("Crystal", 0x6c)];
const GLASS_DEFAULT: usize = 1;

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
        description: "Neutral zinc surfaces with a coral accent",
        tokens: &[],
        preview: [0x0e0e10ff, 0x131315ff, 0x18181bff, 0x26262bff, 0xe7e7eaff, 0xa1a1aaff, 0xd97757ff],
    },
    Theme {
        id: "light",
        name: "Light",
        description: "White and light zinc, with darker accents for contrast",
        tokens: LIGHT,
        preview: [0xffffffff, 0xf6f6f7ff, 0xf4f4f5ff, 0xe4e4e7ff, 0x18181bff, 0x52525bff, 0xc8603eff],
    },
    Theme {
        id: "oled",
        name: "OLED Black",
        description: "Pure black backgrounds, so OLED screens switch pixels off",
        tokens: OLED,
        preview: [0x000000ff, 0x000000ff, 0x0b0b0cff, 0x1f1f23ff, 0xe7e7eaff, 0xa1a1aaff, 0xd97757ff],
    },
    Theme {
        id: "glass",
        name: "Glass",
        description: "See-through frosted panels over your blurred desktop",
        tokens: GLASS,
        preview: [0x2a2d3aff, 0x23252fff, 0x343744ff, 0x4a4d5cff, 0xf2f2f5ff, 0xb4b6c2ff, 0xe8896aff],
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
    ("accent", 0xe8896aff),
    ("accent-hover", 0xf09c80ff),
    ("accent-soft", 0xe8896a33),
    ("selection", 0xe8896a4d),
    // Black: translucent, as shells paint whole screens with it.
    ("ansi-0", 0x00000047),
];

const LIGHT: &[(&str, u32)] = &[
    ("app-bg", 0xffffffff),
    ("sidebar-bg", 0xf6f6f7ff),
    ("surface", 0xf4f4f5ff),
    ("surface-raised", 0xefeff1ff),
    ("surface-hover", 0xe7e7eaff),
    ("code-bg", 0xf8f8f9ff),
    ("user-bubble", 0xf0f0f2ff),
    ("border", 0xe4e4e7ff),
    ("border-strong", 0xd4d4d8ff),
    ("text", 0x18181bff),
    ("text-muted", 0x52525bff),
    ("text-faint", 0x8b8b94ff),
    ("accent", 0xc8603eff),
    ("accent-hover", 0xb4532fff),
    ("accent-soft", 0xd977572a),
    ("selection", 0xd9775740),
    ("success", 0x16a34aff),
    ("danger", 0xdc2626ff),
    ("danger-soft", 0xdc262614),
    ("warning", 0xb45309ff),
    ("warning-soft", 0xf59e0b1f),
    ("info", 0x0369a1ff),
    ("series-1", 0xc8603eff),
    ("series-2", 0x0284c7ff),
    ("series-3", 0x9333eaff),
    ("series-4", 0xd97706ff),
    ("series-5", 0x16a34aff),
    ("series-6", 0xdb2777ff),
    ("series-7", 0x0d9488ff),
    ("series-8", 0x64748bff),
    ("diff-add-bg", 0x16a34a1c),
    ("diff-del-bg", 0xdc26261c),
    // Terminal: dark enough to read on white; "white" is a mid grey.
    ("ansi-0", 0x27272aff),
    ("ansi-1", 0xc62828ff),
    ("ansi-2", 0x2e7d32ff),
    ("ansi-3", 0x9a6700ff),
    ("ansi-4", 0x1d5fd0ff),
    ("ansi-5", 0x8e3fc4ff),
    ("ansi-6", 0x0f7b8aff),
    ("ansi-7", 0x71717aff),
    ("ansi-8", 0x52525bff),
    ("ansi-9", 0xe0453aff),
    ("ansi-10", 0x3d9a46ff),
    ("ansi-11", 0xb7791fff),
    ("ansi-12", 0x3b82f6ff),
    ("ansi-13", 0xa855f7ff),
    ("ansi-14", 0x0891b2ff),
    ("ansi-15", 0x3f3f46ff),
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
    /// Index into `GLASS_LEVELS`.
    glass_level: usize,
}

impl Themes {
    fn apply(&mut self, id: &str) {
        let Some(theme) = find(id) else { return };
        self.current = theme.id.to_owned();
        let alpha = GLASS_LEVELS[self.glass_level.min(GLASS_LEVELS.len() - 1)].1;
        let tokens: Vec<(String, u32)> = theme
            .tokens
            .iter()
            .map(|&(token, rgba)| match (theme.id, token) {
                // Glass: the background's opacity is the see-through setting.
                ("glass", "app-bg") => (token.to_owned(), (rgba & 0xffff_ff00) | alpha as u32),
                _ => (token.to_owned(), rgba),
            })
            .collect();
        host::set_theme(&tokens);
    }

    /// Set Glass's see-through level (and switch to Glass, if it isn't on).
    fn set_glass_level(&mut self, level: usize) {
        self.glass_level = level.min(GLASS_LEVELS.len() - 1);
        host::kv_set(GLASS_KEY, Some(&self.glass_level.to_string()));
        self.pick("glass");
    }

    /// "See-through" under the Glass card: one button per level.
    fn glass_levels(&self) -> El {
        div()
            .flex_row()
            .items_center()
            .gap(10.)
            .pl(8.)
            .child(text("See-through").text_xs().text_color("text-muted"))
            .child(
                div().flex_row().p(2.).gap(2.).rounded(8.).bg("surface").border(1.).border_color("border").children(
                    GLASS_LEVELS.iter().enumerate().map(|(ix, (name, _))| {
                        let on = ix == self.glass_level;
                        div()
                            .px(10.)
                            .py(3.)
                            .rounded(6.)
                            .text_xs()
                            .cursor_pointer()
                            .text_color(if on { "text" } else { "text-muted" })
                            .when(on, |d| d.bg("surface-raised").medium())
                            .when(!on, |d| d.hover(|s| s.bg("surface-hover")))
                            .on_click(action("glass-level", ix))
                            .child(name.to_string())
                    }),
                ),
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
                div()
                    .grow(1.)
                    .p(6.)
                    .gap(4.)
                    .child(line(40., fg))
                    .child(line(28., muted))
                    .child(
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
            .description("Color themes: Dark, Light, OLED Black and Glass. ⌘K → Theme")
            .panel("themes", "Themes");
        for theme in THEMES {
            m = m.command(theme.id, &format!("Theme: {}", theme.name), None);
        }
        m.command("glass-clearer", "Glass: more see-through", None)
            .command("glass-frostier", "Glass: less see-through", None)
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        self.glass_level = host::kv_get(GLASS_KEY)
            .and_then(|s| s.parse().ok())
            .filter(|l| *l < GLASS_LEVELS.len())
            .unwrap_or(GLASS_DEFAULT);
        let saved = host::kv_get(THEME_KEY).unwrap_or_default();
        self.apply(if find(&saved).is_some() { &saved } else { "dark" });
    }

    fn render(&mut self, _view: &ViewInfo) -> El {
        div()
            .size_full()
            .bg("app-bg")
            .p(12.)
            .gap(8.)
            .scroll_y()
            .child(text("Theme").text_xs().semibold().text_color("text-faint"))
            .children(THEMES.iter().flat_map(|t| {
                let levels = (t.id == "glass" && self.current == "glass").then(|| self.glass_levels());
                std::iter::once(self.card(t)).chain(levels)
            }))
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        match event {
            UiEvent::Command(id) if id == "glass-clearer" => self.set_glass_level(self.glass_level + 1),
            UiEvent::Command(id) if id == "glass-frostier" => self.set_glass_level(self.glass_level.saturating_sub(1)),
            UiEvent::Command(id) => self.pick(&id),
            UiEvent::Action(a) => {
                if let Some(id) = a.strip_prefix("pick:") {
                    self.pick(id);
                } else if let Some(level) = a.strip_prefix("glass-level:").and_then(|l| l.parse().ok()) {
                    self.set_glass_level(level);
                }
            }
            _ => {}
        }
    }
}

export_plugin!(Themes);
