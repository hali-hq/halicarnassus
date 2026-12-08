//! The font families text is drawn in (Settings → Appearance → Fonts,
//! `set-fonts`): one for the interface, one for code and terminals. And how
//! big text is (`set-text-size`): every text size the app and its plugins ask
//! for is scaled by it, but not spacing, icons or the terminal (which has its
//! own size). Interface text and code text each have their own size.
//!
//! The app bundles a few open-licensed families (`assets/fonts`, each with
//! its OFL) and loads macOS's SF Mono, so the Themes panel can offer them
//! whether or not they're installed. Any installed family works too.

use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
};

use gpui::{App, Pixels, SharedString, px};

/// The app's own families, used until a plugin picks others.
pub const DEFAULT_UI: &str = ".SystemUIFont";
/// Menlo on the Mac; elsewhere it isn't installed, so the bundled JetBrains Mono.
pub const DEFAULT_MONO: &str = if cfg!(target_os = "macos") { "Menlo" } else { "JetBrains Mono" };
/// The app's own text sizes in px, which `set-text-size` is measured against:
/// most of the interface's text, and code's (code blocks, file views).
pub const DEFAULT_TEXT_SIZE: f32 = 13.;
pub const DEFAULT_MONO_SIZE: f32 = 12.5;
/// The text sizes `set-text-size` takes, in px; others are clamped to them.
pub const TEXT_SIZES: std::ops::RangeInclusive<f32> = 9.0..=24.0;

thread_local! {
    static UI: RefCell<SharedString> = const { RefCell::new(SharedString::new_static(DEFAULT_UI)) };
    static MONO: RefCell<SharedString> = const { RefCell::new(SharedString::new_static(DEFAULT_MONO)) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    /// The text sizes picked, in px.
    static SIZE: Cell<f32> = const { Cell::new(DEFAULT_TEXT_SIZE) };
    static MONO_SIZE: Cell<f32> = const { Cell::new(DEFAULT_MONO_SIZE) };
}

macro_rules! bundled {
    ($($path:literal),* $(,)?) => {
        [$(include_bytes!(concat!("../../assets/fonts/", $path)).as_slice()),*]
    };
}

/// Every bundled face. Families pick the nearest weight they have, so
/// regular, medium, semibold and bold (and italics) are enough.
const BUNDLED: [&[u8]; 39] = bundled![
    "inter/Inter-Regular.ttf",
    "inter/Inter-Italic.ttf",
    "inter/Inter-Medium.ttf",
    "inter/Inter-SemiBold.ttf",
    "inter/Inter-SemiBoldItalic.ttf",
    "inter/Inter-Bold.ttf",
    "geist/Geist-Regular.ttf",
    "geist/Geist-Italic.ttf",
    "geist/Geist-Medium.ttf",
    "geist/Geist-SemiBold.ttf",
    "geist/Geist-SemiBoldItalic.ttf",
    "geist/Geist-Bold.ttf",
    "ibm-plex-sans/IBMPlexSans-Regular.ttf",
    "ibm-plex-sans/IBMPlexSans-Italic.ttf",
    "ibm-plex-sans/IBMPlexSans-Medium.ttf",
    "ibm-plex-sans/IBMPlexSans-SemiBold.ttf",
    "ibm-plex-sans/IBMPlexSans-SemiBoldItalic.ttf",
    "ibm-plex-sans/IBMPlexSans-Bold.ttf",
    "geist-mono/GeistMono-Regular.ttf",
    "geist-mono/GeistMono-Italic.ttf",
    "geist-mono/GeistMono-Medium.ttf",
    "geist-mono/GeistMono-SemiBold.ttf",
    "geist-mono/GeistMono-SemiBoldItalic.ttf",
    "geist-mono/GeistMono-Bold.ttf",
    "jetbrains-mono/JetBrainsMono-Regular.ttf",
    "jetbrains-mono/JetBrainsMono-Italic.ttf",
    "jetbrains-mono/JetBrainsMono-Medium.ttf",
    "jetbrains-mono/JetBrainsMono-SemiBold.ttf",
    "jetbrains-mono/JetBrainsMono-SemiBoldItalic.ttf",
    "jetbrains-mono/JetBrainsMono-Bold.ttf",
    "ibm-plex-mono/IBMPlexMono-Regular.ttf",
    "ibm-plex-mono/IBMPlexMono-Italic.ttf",
    "ibm-plex-mono/IBMPlexMono-Medium.ttf",
    "ibm-plex-mono/IBMPlexMono-SemiBold.ttf",
    "ibm-plex-mono/IBMPlexMono-SemiBoldItalic.ttf",
    "ibm-plex-mono/IBMPlexMono-Bold.ttf",
    "commit-mono/CommitMono-400-Regular.ttf",
    "commit-mono/CommitMono-400-Italic.ttf",
    "commit-mono/CommitMono-700-Regular.ttf",
];

/// SF Mono ships with macOS but isn't installed for apps to ask for by
/// name; loaded from here it's the family ".SF NS Mono".
const SF_MONO: [&str; 2] =
    ["/System/Library/Fonts/SFNSMono.ttf", "/System/Library/Fonts/SFNSMonoItalic.ttf"];

/// Load the bundled families and SF Mono, once at launch.
pub fn register(cx: &mut App) {
    let mut fonts: Vec<Cow<'static, [u8]>> = BUNDLED.iter().map(|&b| Cow::Borrowed(b)).collect();
    fonts.extend(SF_MONO.iter().filter_map(|path| std::fs::read(path).ok().map(Cow::Owned)));
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        eprintln!("[fonts] bundled fonts: {err:#}");
    }
}

/// Every bundled font face, for off-screen rasterizers (e.g. `resvg`).
pub fn bundled() -> &'static [&'static [u8]] {
    &BUNDLED
}

/// The interface's family.
pub fn ui() -> SharedString {
    UI.with_borrow(Clone::clone)
}

/// Code's and terminals' family.
pub fn mono() -> SharedString {
    MONO.with_borrow(Clone::clone)
}

/// `size` px of interface text, scaled to the text size picked.
pub fn scaled(size: f32) -> Pixels {
    px(size * SIZE.get() / DEFAULT_TEXT_SIZE)
}

/// `size` px of code text, scaled to the code text size picked.
pub fn scaled_mono(size: f32) -> Pixels {
    px(size * MONO_SIZE.get() / DEFAULT_MONO_SIZE)
}

/// `set-text-size`: interface text `ui` px where the app's own is 13, code
/// text `mono` px where it's 12.5. Not a number: the app's own. Whether
/// anything changed.
pub fn set_text_sizes(ui: f32, mono: f32) -> bool {
    let pick = |size: f32, default: f32| {
        if size.is_finite() { size.clamp(*TEXT_SIZES.start(), *TEXT_SIZES.end()) } else { default }
    };
    let (ui, mono) = (pick(ui, DEFAULT_TEXT_SIZE), pick(mono, DEFAULT_MONO_SIZE));
    let same = |cell: &'static std::thread::LocalKey<Cell<f32>>, v: f32| {
        (cell.get() - v).abs() < f32::EPSILON
    };
    if same(&SIZE, ui) && same(&MONO_SIZE, mono) {
        return false;
    }
    SIZE.set(ui);
    MONO_SIZE.set(mono);
    GENERATION.set(GENERATION.get() + 1);
    true
}

/// Bumped whenever the families or the text size change, for what keeps measured text.
pub fn generation() -> u64 {
    GENERATION.get()
}

/// `set-fonts`: "" keeps the app's own. Whether anything changed.
pub fn set(ui: &str, mono: &str) -> bool {
    let pick = |name: &str, default: &'static str| {
        let name = name.trim();
        if name.is_empty() { SharedString::new_static(default) } else { name.to_owned().into() }
    };
    let (ui, mono) = (pick(ui, DEFAULT_UI), pick(mono, DEFAULT_MONO));
    let changed = UI.with_borrow(|old| *old != ui) || MONO.with_borrow(|old| *old != mono);
    if changed {
        UI.set(ui);
        MONO.set(mono);
        GENERATION.set(GENERATION.get() + 1);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_names_mean_the_apps_own_and_only_changes_count() {
        assert!(set("Inter", " JetBrains Mono "));
        assert_eq!((ui().as_ref(), mono().as_ref()), ("Inter", "JetBrains Mono"));
        let at = generation();
        assert!(!set("Inter", "JetBrains Mono"));
        assert_eq!(generation(), at);
        assert!(set("", ""));
        assert_eq!((ui().as_ref(), mono().as_ref()), (DEFAULT_UI, DEFAULT_MONO));
        assert!(generation() > at);
    }

    #[test]
    fn text_sizes_scale_from_the_apps_own_and_are_clamped() {
        assert!(set_text_sizes(26., DEFAULT_MONO_SIZE));
        assert_eq!(scaled(13.), px(24.));
        assert_eq!(scaled_mono(12.5), px(12.5));
        assert!(!set_text_sizes(30., DEFAULT_MONO_SIZE));
        assert!(set_text_sizes(f32::NAN, 15.));
        assert_eq!(scaled(13.), px(13.));
        assert_eq!(scaled_mono(12.5), px(15.));
        assert!(set_text_sizes(6.5, 6.25));
        assert_eq!(scaled(26.), px(18.));
        assert_eq!(scaled_mono(25.), px(18.));
        set_text_sizes(DEFAULT_TEXT_SIZE, DEFAULT_MONO_SIZE);
    }
}
