//! Every command a person can run by its keys or from the quick open
//! palette, in one table: [`COMMANDS`]. Settings -> Keyboard lists the
//! commands that have keys; the palette offers the ones it can [`Run`] right
//! now, which [`Run::applies`] decides from a [`Situation`].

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

    const fn alt_modifier(self) -> &'static str {
        match self {
            Self::MacOs => "Option",
            Self::Other => "Alt",
        }
    }
}

/// Section heading under which a shortcut is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutGroup {
    General,
    SqlEditor,
    TableBrowser,
    S3Browser,
}

impl ShortcutGroup {
    pub const ALL: [Self; 4] = [
        Self::General,
        Self::SqlEditor,
        Self::TableBrowser,
        Self::S3Browser,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::SqlEditor => "SQL editor",
            Self::TableBrowser => "Table browser",
            Self::S3Browser => "S3 browser",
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
    /// `Option` on macOS and `Alt` on Windows and Linux.
    Alt,
    Shift,
    Literal(&'static str),
}

impl Key {
    pub const fn label(self, platform: Platform) -> &'static str {
        match self {
            Self::Primary => platform.primary_modifier(),
            Self::Ctrl => "Ctrl",
            Self::Alt => platform.alt_modifier(),
            Self::Shift => "Shift",
            Self::Literal(key) => key,
        }
    }
}

/// One command: its label in plain words, its keys (none for a command the
/// palette runs but no key does), and what the palette runs for it (none for
/// keys that act in place, such as Edit cell).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    pub id: &'static str,
    pub group: ShortcutGroup,
    pub label: &'static str,
    pub chords: &'static [&'static [Key]],
    pub run: Option<Run>,
}

impl Command {
    const fn new(
        id: &'static str,
        group: ShortcutGroup,
        label: &'static str,
        chords: &'static [&'static [Key]],
    ) -> Self {
        Self {
            id,
            group,
            label,
            chords,
            run: None,
        }
    }

    /// The same command, offered in the palette.
    const fn runs(self, run: Run) -> Self {
        Self {
            run: Some(run),
            ..self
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

    /// Formats all alternative chords for this command, separated by ` / `.
    pub fn format_keys(self, platform: Platform) -> String {
        self.chords
            .iter()
            .map(|chord| Self::format_chord(chord, platform))
            .collect::<Vec<_>>()
            .join(" / ")
    }
}

/// What the palette runs. The shell carries each one out with the same code
/// as its key, button or menu item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Run {
    NewQuery,
    NewTable,
    NewKey,
    CommandConsole,
    RefreshTab,
    RunQuery,
    RunScript,
    CloseTab,
    SplitRight,
    SplitDown,
    MoveToNewWindow,
    Connect,
    Disconnect,
    NewConnection,
    OpenSettings,
}

impl Run {
    pub const ALL: [Self; 15] = [
        Self::NewQuery,
        Self::NewTable,
        Self::NewKey,
        Self::CommandConsole,
        Self::RefreshTab,
        Self::RunQuery,
        Self::RunScript,
        Self::CloseTab,
        Self::SplitRight,
        Self::SplitDown,
        Self::MoveToNewWindow,
        Self::Connect,
        Self::Disconnect,
        Self::NewConnection,
        Self::OpenSettings,
    ];

    /// The command in [`COMMANDS`] that runs this.
    pub fn command(self) -> &'static Command {
        COMMANDS
            .iter()
            .find(|command| command.run == Some(self))
            .expect("every Run has a command in COMMANDS")
    }

    /// A lucide icon name.
    pub const fn icon(self) -> &'static str {
        match self {
            Self::NewQuery => "terminal",
            Self::NewTable | Self::NewKey | Self::NewConnection => "plus",
            Self::CommandConsole => "square-terminal",
            Self::RefreshTab => "refresh-cw",
            Self::RunQuery => "play",
            Self::RunScript => "fast-forward",
            Self::CloseTab => "x",
            Self::SplitRight => "columns-2",
            Self::SplitDown => "rows-2",
            Self::MoveToNewWindow => "app-window",
            Self::Connect => "plug",
            Self::Disconnect => "unplug",
            Self::OpenSettings => "settings",
        }
    }

    /// Whether it acts on the active connection, which the palette then
    /// names beside it.
    pub const fn on_connection(self) -> bool {
        matches!(
            self,
            Self::NewQuery
                | Self::NewTable
                | Self::NewKey
                | Self::CommandConsole
                | Self::Connect
                | Self::Disconnect
        )
    }

    /// Whether it does something in `now`. The palette offers only these.
    pub fn applies(self, now: &Situation) -> bool {
        use ActiveConnection as C;
        match self {
            Self::NewQuery => matches!(now.connection, Some(C::Sql { .. })),
            Self::NewTable => matches!(now.connection, Some(C::Sql { has_schema: true })),
            Self::NewKey | Self::CommandConsole => matches!(now.connection, Some(C::Redis)),
            Self::RefreshTab => matches!(
                now.tab,
                Some(ActiveTab::Table | ActiveTab::RedisKey | ActiveTab::S3Folder)
            ),
            Self::RunQuery | Self::RunScript => {
                matches!(now.tab, Some(ActiveTab::Query { can_run: true }))
            }
            Self::CloseTab | Self::MoveToNewWindow => now.tab.is_some(),
            Self::SplitRight | Self::SplitDown => now.can_split,
            Self::Connect => matches!(now.connection, Some(C::Closed | C::Failed)),
            Self::Disconnect => matches!(
                now.connection,
                Some(C::Connecting | C::Sql { .. } | C::Redis | C::S3)
            ),
            Self::NewConnection => now.can_add_connection,
            Self::OpenSettings => true,
        }
    }
}

/// What the palette's commands depend on, read from the shell as it opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Situation {
    /// `connections.json` loaded, so a connection can be added.
    pub can_add_connection: bool,
    /// The connection the sidebar shows; `None` when there is none.
    pub connection: Option<ActiveConnection>,
    /// The active tab; `None` when no tab is open.
    pub tab: Option<ActiveTab>,
    /// The focused pane has a tab to split off.
    pub can_split: bool,
}

/// The session of the active connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveConnection {
    /// Not connected yet, or disconnected.
    Closed,
    /// Connecting, or waiting for its SSH host key to be trusted.
    Connecting,
    /// Open on Postgres or MariaDB. `has_schema` when there is a schema a
    /// New table can go in.
    Sql {
        has_schema: bool,
    },
    Redis,
    S3,
    Failed,
}

/// What the active tab shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveTab {
    Table,
    /// A table that is not created yet.
    NewTable,
    /// A query tab; `can_run` when it is not running or reconnecting.
    Query {
        can_run: bool,
    },
    RedisKey,
    RedisConsole,
    S3Folder,
}

/// The commands the palette offers in `now`, in table order.
pub fn offered(now: &Situation) -> impl Iterator<Item = (&'static Command, Run)> + '_ {
    COMMANDS.iter().filter_map(move |command| {
        let run = command.run?;
        run.applies(now).then_some((command, run))
    })
}

const NO_KEYS: &[&[Key]] = &[];

/// Every command in the app. Settings -> Keyboard lists each group's
/// commands with keys in this order; the palette lists the commands it can
/// run in this order when nothing is typed, so the first rows are the safe,
/// common ones.
pub const COMMANDS: &[Command] = &[
    Command::new(
        "quick-open",
        ShortcutGroup::General,
        "Quick open",
        &[
            &[Key::Primary, Key::Literal("P")],
            &[Key::Primary, Key::Literal("K")],
        ],
    ),
    Command::new(
        "new-query",
        ShortcutGroup::General,
        "New query",
        &[&[Key::Primary, Key::Literal("N")]],
    )
    .runs(Run::NewQuery),
    Command::new("new-table", ShortcutGroup::General, "New table", NO_KEYS).runs(Run::NewTable),
    Command::new("new-key", ShortcutGroup::General, "Add new key", NO_KEYS).runs(Run::NewKey),
    Command::new(
        "command-console",
        ShortcutGroup::General,
        "Open command console",
        NO_KEYS,
    )
    .runs(Run::CommandConsole),
    Command::new(
        "refresh-tab",
        ShortcutGroup::General,
        "Refresh tab",
        &[&[Key::Primary, Key::Literal("R")]],
    )
    .runs(Run::RefreshTab),
    Command::new(
        "run-query",
        ShortcutGroup::SqlEditor,
        "Run query",
        &[&[Key::Primary, Key::Literal("Enter")]],
    )
    .runs(Run::RunQuery),
    Command::new(
        "run-script",
        ShortcutGroup::SqlEditor,
        "Run script",
        &[&[Key::Primary, Key::Shift, Key::Literal("Enter")]],
    )
    .runs(Run::RunScript),
    Command::new(
        "close-tab",
        ShortcutGroup::General,
        "Close tab",
        &[&[Key::Primary, Key::Literal("W")]],
    )
    .runs(Run::CloseTab),
    Command::new(
        "next-tab",
        ShortcutGroup::General,
        "Next tab",
        &[&[Key::Ctrl, Key::Literal("Tab")]],
    ),
    Command::new(
        "prev-tab",
        ShortcutGroup::General,
        "Previous tab",
        &[&[Key::Ctrl, Key::Shift, Key::Literal("Tab")]],
    ),
    Command::new(
        "reopen-closed-tab",
        ShortcutGroup::General,
        "Reopen closed tab",
        &[&[Key::Primary, Key::Shift, Key::Literal("T")]],
    ),
    Command::new(
        "split-right",
        ShortcutGroup::General,
        "Split right",
        &[&[Key::Primary, Key::Literal("\\")]],
    )
    .runs(Run::SplitRight),
    Command::new("split-down", ShortcutGroup::General, "Split down", NO_KEYS).runs(Run::SplitDown),
    Command::new(
        "move-to-new-window",
        ShortcutGroup::General,
        "Move to new window",
        NO_KEYS,
    )
    .runs(Run::MoveToNewWindow),
    Command::new("connect", ShortcutGroup::General, "Connect", NO_KEYS).runs(Run::Connect),
    Command::new("disconnect", ShortcutGroup::General, "Disconnect", NO_KEYS).runs(Run::Disconnect),
    Command::new(
        "new-connection",
        ShortcutGroup::General,
        "New connection",
        NO_KEYS,
    )
    .runs(Run::NewConnection),
    Command::new(
        "open-settings",
        ShortcutGroup::General,
        "Open settings",
        &[&[Key::Primary, Key::Literal(",")]],
    )
    .runs(Run::OpenSettings),
    Command::new(
        "close-dialog",
        ShortcutGroup::General,
        "Close dialog",
        &[&[Key::Literal("Esc")]],
    ),
    Command::new(
        "save-value",
        ShortcutGroup::General,
        "Save in value editor",
        &[&[Key::Primary, Key::Literal("S")]],
    ),
    Command::new(
        "cancel-query",
        ShortcutGroup::SqlEditor,
        "Cancel query",
        &[&[Key::Literal("Esc")]],
    ),
    Command::new(
        "show-completions",
        ShortcutGroup::SqlEditor,
        "Show completions",
        &[&[Key::Ctrl, Key::Literal("Space")]],
    ),
    Command::new(
        "accept-completion",
        ShortcutGroup::SqlEditor,
        "Accept completion",
        &[&[Key::Literal("Tab")], &[Key::Literal("Enter")]],
    ),
    Command::new(
        "toggle-line-comment",
        ShortcutGroup::SqlEditor,
        "Toggle line comment",
        &[&[Key::Primary, Key::Literal("/")]],
    ),
    Command::new(
        "select-next-occurrence",
        ShortcutGroup::SqlEditor,
        "Select next occurrence",
        &[&[Key::Primary, Key::Literal("D")]],
    ),
    Command::new(
        "select-all-occurrences",
        ShortcutGroup::SqlEditor,
        "Select all occurrences",
        &[&[Key::Primary, Key::Shift, Key::Literal("L")]],
    ),
    Command::new(
        "add-cursor-click",
        ShortcutGroup::SqlEditor,
        "Add cursor with mouse",
        &[&[Key::Alt, Key::Literal("Click")]],
    ),
    Command::new(
        "select-line",
        ShortcutGroup::SqlEditor,
        "Select line",
        &[&[Key::Primary, Key::Literal("L")]],
    ),
    Command::new(
        "delete-line",
        ShortcutGroup::SqlEditor,
        "Delete line",
        &[&[Key::Primary, Key::Shift, Key::Literal("K")]],
    ),
    Command::new(
        "move-line-up",
        ShortcutGroup::SqlEditor,
        "Move line up",
        &[&[Key::Alt, Key::Literal("Up")]],
    ),
    Command::new(
        "move-line-down",
        ShortcutGroup::SqlEditor,
        "Move line down",
        &[&[Key::Alt, Key::Literal("Down")]],
    ),
    Command::new(
        "copy-line-up",
        ShortcutGroup::SqlEditor,
        "Copy line up",
        &[&[Key::Shift, Key::Alt, Key::Literal("Up")]],
    ),
    Command::new(
        "copy-line-down",
        ShortcutGroup::SqlEditor,
        "Copy line down",
        &[&[Key::Shift, Key::Alt, Key::Literal("Down")]],
    ),
    Command::new(
        "go-to-line",
        ShortcutGroup::SqlEditor,
        "Go to line",
        &[&[Key::Primary, Key::Literal("G")]],
    ),
    Command::new(
        "copy-result-cell",
        ShortcutGroup::SqlEditor,
        "Copy result cell",
        &[&[Key::Primary, Key::Literal("C")]],
    ),
    Command::new(
        "open-result-cell",
        ShortcutGroup::SqlEditor,
        "Open result cell in editor",
        &[&[Key::Shift, Key::Literal("Enter")]],
    ),
    Command::new(
        "copy-cell",
        ShortcutGroup::TableBrowser,
        "Copy cells or rows",
        &[&[Key::Primary, Key::Literal("C")]],
    ),
    Command::new(
        "cut-cells",
        ShortcutGroup::TableBrowser,
        "Cut cells or rows",
        &[&[Key::Primary, Key::Literal("X")]],
    ),
    Command::new(
        "paste-cells",
        ShortcutGroup::TableBrowser,
        "Paste cells",
        &[&[Key::Primary, Key::Literal("V")]],
    ),
    Command::new(
        "select-all-rows",
        ShortcutGroup::TableBrowser,
        "Select all rows",
        &[&[Key::Primary, Key::Literal("A")]],
    ),
    Command::new(
        "extend-selection",
        ShortcutGroup::TableBrowser,
        "Extend selection",
        &[
            &[Key::Shift, Key::Literal("Arrow")],
            &[Key::Shift, Key::Literal("Click")],
        ],
    ),
    Command::new(
        "pick-row",
        ShortcutGroup::TableBrowser,
        "Add or take out a row",
        &[&[Key::Primary, Key::Literal("Click")]],
    ),
    Command::new(
        "clear-selection",
        ShortcutGroup::TableBrowser,
        "Clear selection",
        &[&[Key::Literal("Esc")]],
    ),
    Command::new(
        "edit-cell",
        ShortcutGroup::TableBrowser,
        "Edit cell",
        &[&[Key::Literal("Enter")], &[Key::Literal("F2")]],
    ),
    Command::new(
        "open-cell-in-editor",
        ShortcutGroup::TableBrowser,
        "Open cell in editor",
        &[&[Key::Shift, Key::Literal("Enter")]],
    ),
    Command::new(
        "peek-reference",
        ShortcutGroup::TableBrowser,
        "Peek at referenced row",
        &[&[Key::Alt, Key::Literal("Enter")]],
    ),
    Command::new(
        "next-cell",
        ShortcutGroup::TableBrowser,
        "Next cell while editing",
        &[&[Key::Literal("Tab")]],
    ),
    Command::new(
        "prev-cell",
        ShortcutGroup::TableBrowser,
        "Previous cell while editing",
        &[&[Key::Shift, Key::Literal("Tab")]],
    ),
    Command::new(
        "cancel-edit",
        ShortcutGroup::TableBrowser,
        "Cancel cell edit",
        &[&[Key::Literal("Esc")]],
    ),
    Command::new(
        "set-cell-null",
        ShortcutGroup::TableBrowser,
        "Set NULL",
        &[&[Key::Primary, Key::Shift, Key::Literal("Backspace")]],
    ),
    Command::new(
        "use-cell-default",
        ShortcutGroup::TableBrowser,
        "Use default",
        &[&[Key::Primary, Key::Alt, Key::Literal("Backspace")]],
    ),
    Command::new(
        "duplicate-row",
        ShortcutGroup::TableBrowser,
        "Duplicate rows",
        &[
            &[Key::Primary, Key::Literal("D")],
            &[Key::Primary, Key::Shift, Key::Literal("D")],
        ],
    ),
    Command::new(
        "delete-row",
        ShortcutGroup::TableBrowser,
        "Delete or restore rows",
        &[&[Key::Literal("Delete")]],
    ),
    Command::new(
        "undo-edit",
        ShortcutGroup::TableBrowser,
        "Undo pending change",
        &[&[Key::Primary, Key::Literal("Z")]],
    ),
    Command::new(
        "redo-edit",
        ShortcutGroup::TableBrowser,
        "Redo pending change",
        &[&[Key::Primary, Key::Shift, Key::Literal("Z")]],
    ),
    Command::new(
        "open-review",
        ShortcutGroup::TableBrowser,
        "Review & apply",
        &[&[Key::Primary, Key::Literal("S")]],
    ),
    Command::new(
        "apply-review",
        ShortcutGroup::TableBrowser,
        "Apply in Review",
        &[&[Key::Primary, Key::Literal("Enter")]],
    ),
    Command::new(
        "s3-open-folder",
        ShortcutGroup::S3Browser,
        "Open folder",
        &[&[Key::Literal("Enter")]],
    ),
    Command::new(
        "s3-parent-folder",
        ShortcutGroup::S3Browser,
        "Parent folder",
        &[&[Key::Literal("Backspace")]],
    ),
    Command::new(
        "s3-select-all",
        ShortcutGroup::S3Browser,
        "Select all",
        &[&[Key::Primary, Key::Literal("A")]],
    ),
    Command::new(
        "s3-copy-uri",
        ShortcutGroup::S3Browser,
        "Copy S3 URI",
        &[&[Key::Primary, Key::Literal("C")]],
    ),
    Command::new(
        "s3-delete",
        ShortcutGroup::S3Browser,
        "Delete object",
        &[&[Key::Literal("Delete")]],
    ),
];

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use gpui_kit::{AssetSource as _, assets::AllAssets};

    use super::{
        ActiveConnection, ActiveTab, COMMANDS, Command, Platform, Run, ShortcutGroup, Situation,
        offered,
    };

    fn find(label: &str) -> Command {
        *COMMANDS
            .iter()
            .find(|command| command.label == label)
            .unwrap_or_else(|| panic!("missing command {label}"))
    }

    fn labels(now: Situation) -> Vec<&'static str> {
        offered(&now).map(|(command, _)| command.label).collect()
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
        assert_eq!(
            find("Delete or restore rows").format_keys(Platform::MacOs),
            "Delete"
        );
    }

    #[test]
    fn table_has_unique_ids_and_covers_every_group() {
        let mut ids = HashSet::new();
        for command in COMMANDS {
            assert!(
                ids.insert(command.id),
                "duplicate command id {}",
                command.id
            );
            assert!(
                !command.chords.is_empty() || command.run.is_some(),
                "{} has no keys and the palette cannot run it",
                command.label
            );
        }
        for group in ShortcutGroup::ALL {
            assert!(
                COMMANDS
                    .iter()
                    .any(|command| command.group == group && !command.chords.is_empty()),
                "group {group:?} has no shortcuts"
            );
        }
    }

    #[test]
    fn every_run_has_exactly_one_command() {
        for run in Run::ALL {
            let count = COMMANDS
                .iter()
                .filter(|command| command.run == Some(run))
                .count();
            assert_eq!(count, 1, "{run:?} is run by {count} commands");
            assert_eq!(run.command().run, Some(run));
        }
    }

    #[test]
    fn without_a_connection_only_app_commands_are_offered() {
        let now = Situation {
            can_add_connection: true,
            ..Situation::default()
        };
        assert_eq!(labels(now), vec!["New connection", "Open settings"]);

        let broken_store = Situation::default();
        assert_eq!(labels(broken_store), vec!["Open settings"]);
    }

    #[test]
    fn an_open_sql_connection_offers_query_and_table_commands() {
        let now = Situation {
            can_add_connection: true,
            connection: Some(ActiveConnection::Sql { has_schema: true }),
            tab: None,
            can_split: false,
        };
        assert_eq!(
            labels(now),
            vec![
                "New query",
                "New table",
                "Disconnect",
                "New connection",
                "Open settings"
            ]
        );

        let no_schema = Situation {
            connection: Some(ActiveConnection::Sql { has_schema: false }),
            ..now
        };
        assert!(labels(no_schema).contains(&"New query"));
        assert!(!labels(no_schema).contains(&"New table"));
    }

    #[test]
    fn the_active_tab_decides_run_refresh_and_close() {
        let sql = |tab| Situation {
            can_add_connection: true,
            connection: Some(ActiveConnection::Sql { has_schema: true }),
            tab: Some(tab),
            can_split: false,
        };

        let query = labels(sql(ActiveTab::Query { can_run: true }));
        assert!(query.contains(&"Run query"));
        assert!(query.contains(&"Run script"));
        assert!(query.contains(&"Close tab"));
        assert!(!query.contains(&"Refresh tab"));

        let running = labels(sql(ActiveTab::Query { can_run: false }));
        assert!(!running.contains(&"Run query"));
        assert!(!running.contains(&"Run script"));
        assert!(running.contains(&"Close tab"));

        let table = labels(sql(ActiveTab::Table));
        assert!(table.contains(&"Refresh tab"));
        assert!(!table.contains(&"Run query"));

        let new_table = labels(sql(ActiveTab::NewTable));
        assert!(!new_table.contains(&"Refresh tab"));
        assert!(new_table.contains(&"Close tab"));
    }

    #[test]
    fn a_tab_splits_off_only_a_pane_with_another_tab() {
        let one = Situation {
            tab: Some(ActiveTab::Table),
            ..Situation::default()
        };
        assert_eq!(
            labels(one),
            vec![
                "Refresh tab",
                "Close tab",
                "Move to new window",
                "Open settings"
            ]
        );
        let two = labels(Situation {
            can_split: true,
            ..one
        });
        assert!(two.contains(&"Split right") && two.contains(&"Split down"));
        assert_eq!(find("Split right").format_keys(Platform::Other), "Ctrl \\");
    }

    #[test]
    fn redis_and_closed_connections_offer_their_own_commands() {
        let redis = labels(Situation {
            can_add_connection: true,
            connection: Some(ActiveConnection::Redis),
            tab: Some(ActiveTab::RedisKey),
            can_split: false,
        });
        assert_eq!(
            redis,
            vec![
                "Add new key",
                "Open command console",
                "Refresh tab",
                "Close tab",
                "Move to new window",
                "Disconnect",
                "New connection",
                "Open settings"
            ]
        );

        for state in [ActiveConnection::Closed, ActiveConnection::Failed] {
            let offered = labels(Situation {
                can_add_connection: true,
                connection: Some(state),
                tab: None,
                can_split: false,
            });
            assert_eq!(offered, vec!["Connect", "New connection", "Open settings"]);
        }

        let connecting = labels(Situation {
            can_add_connection: true,
            connection: Some(ActiveConnection::Connecting),
            tab: None,
            can_split: false,
        });
        assert_eq!(
            connecting,
            vec!["Disconnect", "New connection", "Open settings"]
        );
    }

    #[test]
    fn bundled_icons_used_by_commands_exist() {
        for run in Run::ALL {
            let path = format!("icons/{}.svg", run.icon());
            assert!(
                AllAssets.load(&path).unwrap().is_some(),
                "missing bundled icon {path}"
            );
        }
    }
}
