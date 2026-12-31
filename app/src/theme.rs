//! The Krust dark theme: the token colors from "Look and type" in
//! `docs/plan.md`, applied through the gpui-kit theme so components pick
//! them up.

use std::{borrow::Cow, rc::Rc, sync::Arc};

use gpui_kit::component::highlighter::HighlightTheme;
use gpui_kit::component::{ActiveTheme as _, Icon, Theme, ThemeMode, ThemeSet};
use gpui_kit::{App, Hsla, SharedString, TextSystem, rgb, rgba};
use krust_core::model::ColorPreset;

const THEME: &str = include_str!("krust-theme.json");

const UI_FONT: &str = "Geist";
const MONO_FONT: &str = "JetBrains Mono";

const FONTS: [&[u8]; 6] = [
    include_bytes!("../assets/fonts/Geist-Regular.ttf"),
    include_bytes!("../assets/fonts/Geist-Medium.ttf"),
    include_bytes!("../assets/fonts/Geist-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Geist-Bold.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf"),
];

fn add_fonts(text_system: &TextSystem) {
    text_system
        .add_fonts(FONTS.iter().map(|font| Cow::Borrowed(*font)).collect())
        .expect("the bundled fonts load");
}

pub fn install(cx: &mut App) {
    let set: ThemeSet = serde_json::from_str(THEME).expect("krust-theme.json is a valid theme");
    let config = Rc::new(set.themes.into_iter().next().expect("one theme"));
    add_fonts(cx.text_system());
    Theme::update(cx, |theme| {
        theme.apply_config(&config);
        theme.highlight_theme = editor_theme();
        theme.font_family = UI_FONT.into();
        theme.mono_font_family = MONO_FONT.into();
    });
}

/// The code editor's colors. The theme file has no `highlight` section, and
/// without one gpui-kit keeps its light editor theme, which drew the SQL
/// editor white. This keeps gpui-kit's dark syntax colors and sets the
/// editor's surfaces to the Krust tokens.
fn editor_theme() -> Arc<HighlightTheme> {
    let mut editor = (*HighlightTheme::default_dark()).clone();
    editor.name = "Krust Dark".into();
    editor.appearance = ThemeMode::Dark;
    let style = &mut editor.style;
    style.editor_background = Some(rgb(0x07080A).into());
    style.editor_gutter_background = Some(rgb(0x07080A).into());
    style.editor_foreground = Some(rgb(0xEDEEF0).into());
    // `#0F1013` over the background. It is painted above line decorations, so
    // it lets the tint of an error line through.
    style.editor_active_line = Some(rgba(0xEDEEF009).into());
    style.editor_line_number = Some(rgb(0x5C6069).into());
    style.editor_active_line_number = Some(rgb(0x8A8E97).into());
    // JSON keys; gpui-kit's own color hardly differs from plain text.
    style.syntax.property = serde_json::from_str(r##"{ "color": "#6C9EF8" }"##).ok();
    Arc::new(editor)
}

/// The design's color roles, read from the installed theme. Views take
/// their colors from here, so each role maps to a theme token in one place.
#[derive(Clone, Copy)]
pub struct Palette {
    /// `#07080A`, behind the tab content.
    pub background: Hsla,
    /// `#0B0C0E`: rail, sidebar, title bar, tab strip, status bar.
    pub panel: Hsla,
    /// `#121316`: inputs, the active rail button, the selected segment.
    pub elevated: Hsla,
    pub hover: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    /// Rust `#F07A3A`.
    pub accent: Hsla,
    pub danger: Hsla,
    pub warning: Hsla,
    pub success: Hsla,
}

impl Palette {
    pub fn of(cx: &App) -> Self {
        let theme = cx.theme();
        Self {
            background: theme.background,
            panel: theme.sidebar,
            elevated: theme.muted,
            hover: theme.accent,
            border: theme.border,
            text: theme.foreground,
            muted: theme.muted_foreground,
            accent: theme.primary,
            danger: theme.danger,
            warning: theme.warning,
            success: theme.success,
        }
    }
}

/// A lucide icon by name, such as `database`.
pub fn lucide(name: &str) -> Icon {
    Icon::empty().path(SharedString::from(format!("icons/{name}.svg")))
}

pub fn connection_color(color: ColorPreset) -> Hsla {
    rgb(color.rgb()).into()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AssetSource as _, TextSystem, assets::AllAssets};

    use super::{MONO_FONT, UI_FONT, add_fonts};

    /// Loads the fonts into the real platform text system (DirectWrite,
    /// Core Text or cosmic-text), not the test platform's no-op one.
    #[test]
    fn bundled_fonts_load_on_the_platform_text_system() {
        let text_system =
            TextSystem::new(gpui_kit::platform::current_platform(false).text_system());
        add_fonts(&text_system);
        let names = text_system.all_font_names();
        for family in [UI_FONT, MONO_FONT] {
            assert!(
                names.iter().any(|name| name == family),
                "{family} is not among {names:?}"
            );
        }
    }

    #[test]
    fn bundled_icons_used_by_ssh_prompts_exist() {
        for name in ["lock", "shield", "shield-alert", "circle-alert"] {
            let path = format!("icons/{name}.svg");
            assert!(
                AllAssets.load(&path).unwrap().is_some(),
                "missing bundled icon {path}"
            );
        }
    }

    #[test]
    fn bundled_icons_used_by_shell_and_sql_editor_exist() {
        for name in [
            "plus",
            "refresh-cw",
            "pencil",
            "unplug",
            "table",
            "terminal",
            "x",
            "play",
            "fast-forward",
            "square",
            "clock",
            "database",
            "folder",
            "trash",
            "circle-check",
            "circle-alert",
            "corner-down-right",
            "ban",
            "pin",
            "pin-off",
            "columns-2",
            "rows-2",
            "panel-top",
            "app-window",
            "square-arrow-down-left",
        ] {
            let path = format!("icons/{name}.svg");
            assert!(
                AllAssets.load(&path).unwrap().is_some(),
                "missing bundled icon {path}"
            );
        }
    }

    #[test]
    fn bundled_icons_used_by_redis_exist() {
        for name in [
            "key-round",
            "folder",
            "chevron-down",
            "chevron-right",
            "search",
            "database",
            "plus",
            "terminal",
            "refresh-cw",
            "trash",
            "clock",
            "play",
            "x",
            "circle-alert",
            "circle-check",
        ] {
            let path = format!("icons/{name}.svg");
            assert!(
                AllAssets.load(&path).unwrap().is_some(),
                "missing bundled icon {path}"
            );
        }
    }
}
