//! The Krust dark theme: the token colors from "Look and type" in
//! `docs/plan.md`, applied through the gpui-kit theme so components pick
//! them up.

use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, Icon, Theme, ThemeSet};
use gpui_kit::{App, Hsla, SharedString, rgb};
use krust_core::model::ColorPreset;

const THEME: &str = include_str!("krust-theme.json");

/// The design's fonts. krust does not bundle them, so each applies only when
/// the system has it installed; otherwise the system UI font and the
/// gpui-kit monospace default stay.
const UI_FONT: &str = "Geist";
const MONO_FONT: &str = "JetBrains Mono";

pub fn install(cx: &mut App) {
    let set: ThemeSet = serde_json::from_str(THEME).expect("krust-theme.json is a valid theme");
    let config = Rc::new(set.themes.into_iter().next().expect("one theme"));
    let installed = cx.text_system().all_font_names();
    let has = |family: &str| installed.iter().any(|name| name == family);
    let (ui_font, mono_font) = (has(UI_FONT), has(MONO_FONT));
    Theme::update(cx, |theme| {
        theme.apply_config(&config);
        if ui_font {
            theme.font_family = UI_FONT.into();
        }
        if mono_font {
            theme.mono_font_family = MONO_FONT.into();
        }
    });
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
    use gpui_kit::{AssetSource as _, assets::AllAssets};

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
}
