//! Keyboard shortcut catalog shown in Settings -> Keyboard.
//!
//! Keep every shortcut in [`SHORTCUTS`] so new bindings add a single line here.

/// Platform modifier family used when formatting shortcut keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Other,
}

impl Platform {
    /// Returns the platform for the compiled target.
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }

    const fn primary_modifier(self) -> &'static str {
        match self {
            Self::MacOs => "Cmd",
            Self::Other => "Ctrl",
        }
    }
}

/// Section heading under which a shortcut is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutGroup {
    General,
    SqlEditor,
    TableBrowser,
}

impl ShortcutGroup {
    pub const ALL: [Self; 3] = [Self::General, Self::SqlEditor, Self::TableBrowser];

    pub const fn title(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::SqlEditor => "SQL editor",
            Self::TableBrowser => "Table browser",
        }
    }
}

/// One key in a shortcut chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// `Cmd` on macOS and `Ctrl` on Windows and Linux.
    Primary,
    /// Always `Ctrl` on every platform.
    Ctrl,
    Shift,
    Literal(&'static str),
}

impl Key {
    pub const fn label(self, platform: Platform) -> &'static str {
        match self {
            Self::Primary => platform.primary_modifier(),
            Self::Ctrl => "Ctrl",
            Self::Shift => "Shift",
            Self::Literal(key) => key,
        }
    }
}

/// One row in Settings -> Keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub id: &'static str,
    pub group: ShortcutGroup,
    pub action: &'static str,
    pub chords: &'static [&'static [Key]],
}

impl Shortcut {
    pub const fn new(
        id: &'static str,
        group: ShortcutGroup,
        action: &'static str,
        chords: &'static [&'static [Key]],
    ) -> Self {
        Self {
            id,
            group,
            action,
            chords,
        }
    }

    /// Formats a single chord with spaces between keys, such as `Ctrl N`.
    pub fn format_chord(chord: &[Key], platform: Platform) -> String {
        chord
            .iter()
            .map(|key| key.label(platform))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Formats all alternative chords for this shortcut, separated by ` / `.
    pub fn format_keys(self, platform: Platform) -> String {
        self.chords
            .iter()
            .map(|chord| Self::format_chord(chord, platform))
            .collect::<Vec<_>>()
            .join(" / ")
    }
}

/// Every keyboard shortcut bound in the app today.
pub const SHORTCUTS: &[Shortcut] = &[
    Shortcut::new(
        "shortcut-quick-open",
        ShortcutGroup::General,
        "Quick open",
        &[
            &[Key::Primary, Key::Literal("P")],
            &[Key::Primary, Key::Literal("K")],
        ],
    ),
    Shortcut::new(
        "shortcut-new-query",
        ShortcutGroup::General,
        "New query",
        &[&[Key::Primary, Key::Literal("N")]],
    ),
    Shortcut::new(
        "shortcut-refresh-tab",
        ShortcutGroup::General,
        "Refresh tab",
        &[&[Key::Primary, Key::Literal("R")]],
    ),
    Shortcut::new(
        "shortcut-open-settings",
        ShortcutGroup::General,
        "Open settings",
        &[&[Key::Primary, Key::Literal(",")]],
    ),
    Shortcut::new(
        "shortcut-close-dialog",
        ShortcutGroup::General,
        "Close dialog",
        &[&[Key::Literal("Esc")]],
    ),
    Shortcut::new(
        "shortcut-run-query",
        ShortcutGroup::SqlEditor,
        "Run query",
        &[&[Key::Primary, Key::Literal("Enter")]],
    ),
    Shortcut::new(
        "shortcut-run-script",
        ShortcutGroup::SqlEditor,
        "Run script",
        &[&[Key::Primary, Key::Shift, Key::Literal("Enter")]],
    ),
    Shortcut::new(
        "shortcut-cancel-query",
        ShortcutGroup::SqlEditor,
        "Cancel query",
        &[&[Key::Literal("Esc")]],
    ),
    Shortcut::new(
        "shortcut-show-completions",
        ShortcutGroup::SqlEditor,
        "Show completions",
        &[&[Key::Ctrl, Key::Literal("Space")]],
    ),
    Shortcut::new(
        "shortcut-accept-completion",
        ShortcutGroup::SqlEditor,
        "Accept completion",
        &[&[Key::Literal("Tab")], &[Key::Literal("Enter")]],
    ),
    Shortcut::new(
        "shortcut-toggle-line-comment",
        ShortcutGroup::SqlEditor,
        "Toggle line comment",
        &[&[Key::Primary, Key::Literal("/")]],
    ),
    Shortcut::new(
        "shortcut-copy-result-cell",
        ShortcutGroup::SqlEditor,
        "Copy result cell",
        &[&[Key::Primary, Key::Literal("C")]],
    ),
    Shortcut::new(
        "shortcut-copy-cell",
        ShortcutGroup::TableBrowser,
        "Copy cell",
        &[&[Key::Primary, Key::Literal("C")]],
    ),
    Shortcut::new(
        "shortcut-edit-cell",
        ShortcutGroup::TableBrowser,
        "Edit cell",
        &[&[Key::Literal("Enter")], &[Key::Literal("F2")]],
    ),
    Shortcut::new(
        "shortcut-cancel-edit",
        ShortcutGroup::TableBrowser,
        "Cancel cell edit",
        &[&[Key::Literal("Esc")]],
    ),
    Shortcut::new(
        "shortcut-delete-row",
        ShortcutGroup::TableBrowser,
        "Delete row",
        &[&[Key::Literal("Delete")]],
    ),
];

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{Platform, SHORTCUTS, Shortcut, ShortcutGroup};

    fn find(action: &str) -> Shortcut {
        *SHORTCUTS
            .iter()
            .find(|shortcut| shortcut.action == action)
            .unwrap_or_else(|| panic!("missing shortcut for {action}"))
    }

    #[test]
    fn primary_modifier_formats_for_each_platform() {
        assert_eq!(find("New query").format_keys(Platform::Other), "Ctrl N");
        assert_eq!(find("New query").format_keys(Platform::MacOs), "Cmd N");
        assert_eq!(find("Refresh tab").format_keys(Platform::Other), "Ctrl R");
        assert_eq!(find("Refresh tab").format_keys(Platform::MacOs), "Cmd R");
        assert_eq!(find("Run query").format_keys(Platform::Other), "Ctrl Enter");
        assert_eq!(find("Run query").format_keys(Platform::MacOs), "Cmd Enter");
        assert_eq!(
            find("Run script").format_keys(Platform::Other),
            "Ctrl Shift Enter"
        );
        assert_eq!(
            find("Run script").format_keys(Platform::MacOs),
            "Cmd Shift Enter"
        );
        assert_eq!(find("Open settings").format_keys(Platform::Other), "Ctrl ,");
        assert_eq!(
            find("Toggle line comment").format_keys(Platform::Other),
            "Ctrl /"
        );
        assert_eq!(
            find("Toggle line comment").format_keys(Platform::MacOs),
            "Cmd /"
        );
        assert_eq!(
            find("Accept completion").format_keys(Platform::MacOs),
            "Tab / Enter"
        );
        assert_eq!(find("Open settings").format_keys(Platform::MacOs), "Cmd ,");
        assert_eq!(
            find("Quick open").format_keys(Platform::Other),
            "Ctrl P / Ctrl K"
        );
        assert_eq!(
            find("Quick open").format_keys(Platform::MacOs),
            "Cmd P / Cmd K"
        );
    }

    #[test]
    fn fixed_keys_stay_identical_across_platforms() {
        assert_eq!(
            find("Show completions").format_keys(Platform::Other),
            "Ctrl Space"
        );
        assert_eq!(
            find("Show completions").format_keys(Platform::MacOs),
            "Ctrl Space"
        );
        assert_eq!(find("Edit cell").format_keys(Platform::Other), "Enter / F2");
        assert_eq!(find("Edit cell").format_keys(Platform::MacOs), "Enter / F2");
        assert_eq!(find("Delete row").format_keys(Platform::MacOs), "Delete");
    }

    #[test]
    fn table_has_unique_ids_and_covers_every_group() {
        let mut ids = HashSet::new();
        for shortcut in SHORTCUTS {
            assert!(
                ids.insert(shortcut.id),
                "duplicate shortcut id {}",
                shortcut.id
            );
            assert!(!shortcut.chords.is_empty());
        }
        for group in ShortcutGroup::ALL {
            assert!(
                SHORTCUTS.iter().any(|shortcut| shortcut.group == group),
                "group {group:?} has no shortcuts"
            );
        }
    }
}
