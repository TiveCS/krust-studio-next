//! The Settings dialog: General, Keyboard and About.

use std::path::{Path, PathBuf};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    label::Label,
    switch::Switch,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{
    connections::{CONFIG_DIR_ENV, FILE_NAME, StoreError, config_dir},
    preferences::{self, Preferences},
};

use crate::{
    AppState,
    commands::{COMMANDS, Command, Platform, ShortcutGroup},
    connections::Connections,
    theme::{Palette, lucide},
};

pub const REPOSITORY_URL: &str = "https://github.com/TiveCS/krust-studio-next";

/// Sections shown in the left menu of the Settings dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    General,
    Keyboard,
    About,
}

impl Section {
    pub const ALL: [Self; 3] = [Self::General, Self::Keyboard, Self::About];

    pub const fn id(self) -> &'static str {
        match self {
            Self::General => "settings-section-general",
            Self::Keyboard => "settings-section-keyboard",
            Self::About => "settings-section-about",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Keyboard => "Keyboard",
            Self::About => "About",
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::General => "sliders-horizontal",
            Self::Keyboard => "keyboard",
            Self::About => "info",
        }
    }
}

/// Resolves the folder that holds `connections.json`, preferring the active
/// store's path and falling back to [`config_dir`] (which honours
/// `KRUST_CONFIG_DIR`).
pub fn config_folder(connections: &Connections) -> Option<PathBuf> {
    if let Some(dir) = connections.path().and_then(Path::parent) {
        return Some(dir.to_path_buf());
    }
    if let Some(StoreError::Load { path, .. } | StoreError::Save { path, .. }) =
        connections.load_error()
        && let Some(dir) = path.parent()
    {
        return Some(dir.to_path_buf());
    }
    config_dir()
}

/// Returns the workspace license string from `Cargo.toml`, if non-empty.
pub fn workspace_license() -> Option<&'static str> {
    option_env!("CARGO_PKG_LICENSE").filter(|license| !license.is_empty())
}

pub struct SettingsDialog {
    section: Section,
    config_dir_input: Entity<InputState>,
    /// Where preferences are saved; `None` keeps changes for this run only.
    config_dir: Option<PathBuf>,
    preferences: Entity<Preferences>,
    save_error: Option<SharedString>,
    body_scroll: ScrollHandle,
}

/// Opens the modal Settings dialog.
pub fn open_settings_dialog(
    state: &AppState,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SettingsDialog> {
    let folder = config_folder(state.connections.read(cx));
    let preferences = state.preferences.clone();
    let dialog = cx.new(|cx| SettingsDialog::new(folder, preferences, window, cx));
    let content = dialog.clone();
    window.open_dialog(cx, move |surface, _, _| {
        surface
            .w(px(680.))
            .p_0()
            .close_button(false)
            .on_ok(|_, _, _| false)
            .child(content.clone())
    });
    dialog
}

impl SettingsDialog {
    fn new(
        folder: Option<PathBuf>,
        preferences: Entity<Preferences>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path_text = folder.as_ref().map_or_else(
            || format!("Not configured (set {CONFIG_DIR_ENV})"),
            |path| path.display().to_string(),
        );
        let config_dir_input = cx.new(|cx| InputState::new(window, cx).default_value(path_text));
        Self {
            section: Section::General,
            config_dir_input,
            config_dir: folder,
            preferences,
            save_error: None,
            body_scroll: ScrollHandle::new(),
        }
    }

    fn set_uppercase_keywords(&mut self, on: bool, cx: &mut Context<Self>) {
        let updated = self.preferences.update(cx, |preferences, cx| {
            preferences.uppercase_keywords = on;
            cx.notify();
            *preferences
        });
        self.save_error = self
            .config_dir
            .as_deref()
            .and_then(|dir| updated.save(dir).err())
            .map(|error| format!("Could not save {}: {error}", preferences::FILE_NAME).into());
        cx.notify();
    }

    fn select(&mut self, section: Section, cx: &mut Context<Self>) {
        if self.section == section {
            return;
        }
        self.section = section;
        self.body_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }
}

impl Render for SettingsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let mono = cx.theme().mono_font_family.clone();
        v_flex()
            .id("settings-dialog")
            .test_support()
            .w_full()
            .text_color(palette.text)
            .text_size(px(13.))
            .child(self.render_header(&palette))
            .child(
                h_flex()
                    .h(px(552.))
                    .items_start()
                    .child(self.render_menu(&palette, cx))
                    .child(self.render_content(&palette, mono, cx)),
            )
    }
}

impl SettingsDialog {
    fn render_header(&self, palette: &Palette) -> impl IntoElement {
        h_flex()
            .px_5()
            .h(px(48.))
            .border_b_1()
            .border_color(palette.border)
            .child(
                Label::new("Settings")
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text),
            )
            .child(div().flex_1())
            .child(
                Label::new("Esc")
                    .text_size(px(11.))
                    .text_color(palette.muted)
                    .mr_3(),
            )
            .child(
                Button::new("settings-close")
                    .ghost()
                    .xsmall()
                    .icon(lucide("x"))
                    .tooltip("Close")
                    .accessibility_label("Close")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
    }

    fn render_menu(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("settings-menu")
            .w(px(184.))
            .h_full()
            .flex_none()
            .bg(palette.panel)
            .border_r_1()
            .border_color(palette.border)
            .p_3()
            .gap_1()
            .children(Section::ALL.into_iter().map(|section| {
                let selected = self.section == section;
                let color = if selected {
                    palette.text
                } else {
                    palette.muted
                };
                h_flex()
                    .id(section.id())
                    .test_support()
                    .role(Role::Tab)
                    .aria_label(section.label())
                    .aria_selected(selected)
                    .h(px(30.))
                    .px_2()
                    .gap_2()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(selected, |item| item.bg(palette.elevated))
                    .when(!selected, |item| item.hover(|item| item.bg(palette.hover)))
                    .child(lucide(section.icon()).size(px(14.)).text_color(color))
                    .child(
                        Label::new(section.label())
                            .text_size(px(13.))
                            .font_weight(if selected {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(color),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.select(section, cx)))
            }))
    }

    fn render_content(
        &self,
        palette: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let body = match self.section {
            Section::General => self.render_general(palette, mono, cx).into_any_element(),
            Section::Keyboard => self.render_keyboard(palette, mono).into_any_element(),
            Section::About => self.render_about(palette, mono).into_any_element(),
        };
        v_flex()
            .id("settings-body")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.body_scroll)
            .p_5()
            .gap_4()
            .child(body)
    }

    fn render_general(
        &self,
        palette: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hint = if self.config_dir.is_some() {
            format!(
                "Holds {FILE_NAME}, {} and query history. Set {CONFIG_DIR_ENV} to override.",
                preferences::FILE_NAME
            )
        } else {
            format!("Set {CONFIG_DIR_ENV} to choose where {FILE_NAME} is stored.")
        };
        let uppercase_keywords = self.preferences.read(cx).uppercase_keywords;
        v_flex()
            .id("settings-general")
            .test_support()
            .gap_4()
            .child(section_title("General", palette))
            .child(
                v_flex()
                    .p_4()
                    .gap_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.panel)
                    .child(
                        Label::new("Config folder")
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text),
                    )
                    .child(
                        Label::new(hint)
                            .text_size(px(12.))
                            .text_color(palette.muted),
                    )
                    .child(
                        div().pt_1().child(
                            Input::new(&self.config_dir_input)
                                .id("settings-config-dir")
                                .aria_label("Config folder")
                                .readonly(true)
                                .small()
                                .font_family(mono),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .p_4()
                    .gap_3()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.panel)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .child(
                                Label::new("Uppercase SQL keywords as you type")
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text),
                            )
                            .child(
                                Label::new(
                                    "In the query editor, select becomes SELECT once you type \
                                     the space after it.",
                                )
                                .text_size(px(12.))
                                .text_color(palette.muted),
                            )
                            .when_some(self.save_error.clone(), |text, error| {
                                text.child(
                                    Label::new(error)
                                        .text_size(px(12.))
                                        .text_color(palette.danger),
                                )
                            }),
                    )
                    .child(
                        Switch::new("settings-uppercase-keywords")
                            .checked(uppercase_keywords)
                            .accessibility_label("Uppercase SQL keywords as you type")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.set_uppercase_keywords(*checked, cx);
                            })),
                    ),
            )
    }

    fn render_keyboard(&self, palette: &Palette, mono: SharedString) -> impl IntoElement {
        let platform = Platform::current();
        v_flex()
            .id("settings-keyboard")
            .test_support()
            .gap_4()
            .child(section_title("Keyboard", palette))
            .children(ShortcutGroup::ALL.into_iter().map(|group| {
                let items: Vec<Command> = COMMANDS
                    .iter()
                    .copied()
                    .filter(|command| command.group == group && !command.chords.is_empty())
                    .collect();
                let last = items.len().saturating_sub(1);
                v_flex()
                    .gap_2()
                    .child(
                        Label::new(group.title().to_uppercase())
                            .id(group.title())
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.muted),
                    )
                    .child(
                        v_flex()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(palette.border)
                            .bg(palette.panel)
                            .children(items.into_iter().enumerate().map(|(index, command)| {
                                render_shortcut_row(
                                    command,
                                    platform,
                                    index < last,
                                    palette,
                                    mono.clone(),
                                )
                            })),
                    )
            }))
    }

    fn render_about(&self, palette: &Palette, mono: SharedString) -> impl IntoElement {
        let version = format!("krust v{}", krust_core::VERSION);
        let license = workspace_license();
        v_flex()
            .id("settings-about")
            .test_support()
            .gap_4()
            .child(section_title("About", palette))
            .child(
                v_flex()
                    .p_4()
                    .gap_1()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.panel)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_baseline()
                            .child(
                                Label::new("krust")
                                    .text_size(px(16.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text),
                            )
                            .child(
                                Label::new(format!("v{}", krust_core::VERSION))
                                    .font_family(mono.clone())
                                    .text_size(px(12.))
                                    .text_color(palette.muted),
                            ),
                    )
                    .child(
                        Label::new("A desktop data studio for Postgres, MariaDB, Redis and S3.")
                            .text_size(px(12.))
                            .text_color(palette.muted),
                    ),
            )
            .child(
                v_flex()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.panel)
                    .child(about_row(
                        "settings-about-version",
                        "Version",
                        true,
                        palette,
                        Label::new(version)
                            .font_family(mono.clone())
                            .text_size(px(12.))
                            .text_color(palette.text),
                    ))
                    .child(about_row(
                        "settings-about-repo",
                        "Repository",
                        license.is_some(),
                        palette,
                        h_flex()
                            .id("settings-repo-link")
                            .test_support()
                            .role(Role::Link)
                            .aria_label(REPOSITORY_URL)
                            .gap_1()
                            .items_center()
                            .cursor_pointer()
                            .child(
                                Label::new(REPOSITORY_URL)
                                    .font_family(mono.clone())
                                    .text_size(px(12.))
                                    .text_color(palette.accent),
                            )
                            .child(
                                lucide("external-link")
                                    .size(px(12.))
                                    .text_color(palette.accent),
                            )
                            .on_click(|_, _, cx| cx.open_url(REPOSITORY_URL)),
                    ))
                    .when_some(license, |card, license| {
                        card.child(about_row(
                            "settings-about-license",
                            "License",
                            false,
                            palette,
                            Label::new(license)
                                .font_family(mono)
                                .text_size(px(12.))
                                .text_color(palette.text),
                        ))
                    }),
            )
    }
}

fn section_title(title: &'static str, palette: &Palette) -> impl IntoElement {
    Label::new(title)
        .id(title)
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.text)
}

fn render_shortcut_row(
    command: Command,
    platform: Platform,
    divider: bool,
    palette: &Palette,
    mono: SharedString,
) -> impl IntoElement {
    let summary = format!("{}: {}", command.label, command.format_keys(platform));
    let mut keys = h_flex().gap_1().items_center().flex_none();
    for (index, chord) in command.chords.iter().enumerate() {
        if index > 0 {
            keys = keys.child(
                Label::new("/")
                    .id(("chord-or", index))
                    .text_size(px(11.))
                    .text_color(palette.muted),
            );
        }
        let text = Command::format_chord(chord, platform);
        keys = keys.child(
            div()
                .px_2()
                .py(px(2.))
                .rounded(px(4.))
                .bg(palette.elevated)
                .border_1()
                .border_color(palette.border)
                .child(
                    Label::new(text)
                        .id(("chord", index))
                        .font_family(mono.clone())
                        .text_size(px(11.))
                        .text_color(palette.text),
                ),
        );
    }

    h_flex()
        .id(SharedString::from(format!("shortcut-{}", command.id)))
        .test_support()
        .aria_label(summary)
        .min_h(px(28.))
        .px_3()
        .py_1()
        .gap_3()
        .items_center()
        .justify_between()
        .when(divider, |row| row.border_b_1().border_color(palette.border))
        .child(
            Label::new(command.label)
                .text_size(px(13.))
                .text_color(palette.text),
        )
        .child(keys)
}

fn about_row(
    id: &'static str,
    label: &'static str,
    divider: bool,
    palette: &Palette,
    value: impl IntoElement,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .test_support()
        .min_h(px(34.))
        .px_3()
        .py_1()
        .gap_3()
        .items_center()
        .justify_between()
        .when(divider, |row| row.border_b_1().border_color(palette.border))
        .child(
            Label::new(label)
                .text_size(px(12.))
                .text_color(palette.muted),
        )
        .child(value)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AssetSource as _, assets::AllAssets};
    use krust_core::connections::{ConnectionStore, MemorySecrets, StoreError};

    use super::{Section, config_folder, workspace_license};
    use crate::connections::Connections;

    #[test]
    fn bundled_icons_used_by_settings_exist() {
        for name in [
            "settings",
            "sliders-horizontal",
            "keyboard",
            "info",
            "external-link",
            "x",
        ] {
            let path = format!("icons/{name}.svg");
            assert!(
                AllAssets.load(&path).unwrap().is_some(),
                "missing bundled icon {path}"
            );
        }
    }

    #[test]
    fn settings_sections_cover_only_general_keyboard_and_about() {
        let labels: Vec<&str> = Section::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(labels, vec!["General", "Keyboard", "About"]);
    }

    #[test]
    fn config_folder_uses_store_directory_and_load_error_parent() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConnectionStore::open(dir.path(), Arc::new(MemorySecrets::default()));
        let connections = Connections::new(store);
        assert_eq!(config_folder(&connections).as_deref(), Some(dir.path()));

        let broken = Connections::new(Err(StoreError::Load {
            path: dir.path().join("connections.json"),
            reason: "bad json".into(),
        }));
        assert_eq!(config_folder(&broken).as_deref(), Some(dir.path()));
    }

    #[test]
    fn workspace_license_comes_from_cargo_toml() {
        assert_eq!(workspace_license(), Some("MIT"));
    }
}
