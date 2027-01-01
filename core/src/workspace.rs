//! The tabs each window had open, saved as JSON so they reopen when their
//! connection opens again, after a disconnect or a restart.
//!
//! Each window has a folder of its own ([`window_dir`]), so two windows
//! never write the same file. In it, `workspace/<connection_id>.json` says
//! which tabs a connection had open and holds their SQL ([`Workspace`]), and
//! `layout.json` says where those tabs sit ([`WindowState`]). The first
//! decides: [`restore`] gives a tab without a place one in the focused pane,
//! as for files from before panes, and skips a place without a tab.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{atomic_write::write_atomic, layout::Layout, model::ConnectionId, redis::RedisKey};

const FORMAT_VERSION: u32 = 1;

/// The number of the main window. Windows that a tab moved out to follow.
pub const MAIN_WINDOW: u32 = 1;

/// The folder that window `number` saves in: the config folder for the main
/// window, `<config_dir>/windows/<number>` for another.
pub fn window_dir(config_dir: &Path, number: u32) -> PathBuf {
    if number == MAIN_WINDOW {
        config_dir.to_owned()
    } else {
        config_dir.join("windows").join(number.to_string())
    }
}

/// The numbers of the other windows that were open last time, in order.
pub fn saved_windows(config_dir: &Path) -> Vec<u32> {
    let mut numbers: Vec<u32> = fs::read_dir(config_dir.join("windows"))
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|number| *number > MAIN_WINDOW)
        .collect();
    numbers.sort_unstable();
    numbers
}

/// Whether window `number` saved a tab of one of `connections`.
pub fn has_tabs(config_dir: &Path, number: u32, connections: &[ConnectionId]) -> bool {
    let dir = window_dir(config_dir, number);
    connections
        .iter()
        .any(|id| !Workspace::load(&dir, id).tabs.is_empty())
}

/// Forgets what window `number` saved of `connections`, once the user closed
/// it. The main window always comes back, so its files stay. A file with
/// tabs that the window could not show stays too, and the window's folder
/// with it: one of an unknown connection, or one that does not read.
pub fn forget_window(
    config_dir: &Path,
    number: u32,
    connections: &[ConnectionId],
) -> io::Result<()> {
    if number == MAIN_WINDOW {
        return Ok(());
    }
    let dir = window_dir(config_dir, number);
    let mut keeps = false;
    for entry in fs::read_dir(dir.join("workspace")).into_iter().flatten() {
        let file = entry?.path();
        let known = connections.iter().any(|id| path(&dir, id) == file);
        if read_workspace(&file).is_some_and(|saved| known || saved.tabs.is_empty()) {
            fs::remove_file(file)?;
        } else {
            keeps = true;
        }
    }
    if keeps {
        return Ok(());
    }
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// One connection's open tabs, in strip order. Results, grids and pending
/// row edits are not part of it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Workspace {
    pub tabs: Vec<SavedTab>,
    /// The index in `tabs` of the tab this connection showed last.
    pub active: Option<usize>,
}

/// What a saved tab shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedTab {
    Table {
        schema: String,
        name: String,
    },
    /// The SQL editor tab "Query <number>", with its text, run or not.
    Query {
        number: u32,
        sql: String,
    },
    RedisKey {
        database: u16,
        #[serde(with = "key_text_or_bytes")]
        key: RedisKey,
    },
    RedisConsole,
    S3Folder {
        bucket: String,
        prefix: String,
    },
}

impl SavedTab {
    /// The tab without its SQL. Two tabs of a connection never have the same
    /// identity.
    pub fn identity(&self) -> Self {
        match self {
            Self::Query { number, .. } => Self::Query {
                number: *number,
                sql: String::new(),
            },
            Self::Table { .. }
            | Self::RedisKey { .. }
            | Self::RedisConsole
            | Self::S3Folder { .. } => self.clone(),
        }
    }
}

/// A tab in a window's layout, by its identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPlace {
    pub connection: ConnectionId,
    pub tab: SavedTab,
}

/// A window's frame on the screen, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Where a window's tabs sit, in `layout.json` in its folder.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    pub layout: Layout<SavedPlace>,
    pub bounds: Option<SavedBounds>,
}

impl WindowState {
    /// Reads the layout in the folder `dir`. `None` when it is missing,
    /// corrupt or from another format version.
    pub fn load(dir: &Path) -> Option<Self> {
        let text = fs::read_to_string(dir.join("layout.json")).ok()?;
        serde_json::from_str::<WorkspaceFile<Self>>(&text)
            .ok()
            .filter(|file| file.version == FORMAT_VERSION)
            .map(|file| file.workspace)
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        write_versioned(&dir.join("layout.json"), self)
    }
}

/// A tab to reopen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredTab {
    pub connection: ConnectionId,
    pub tab: SavedTab,
    /// The connection showed this tab last.
    pub last_shown: bool,
}

/// A window's tabs in their panes, from its layout and from the workspaces
/// that its connections saved.
pub fn restore(
    layout: Layout<SavedPlace>,
    workspaces: Vec<(ConnectionId, Workspace)>,
) -> Layout<RestoredTab> {
    let mut left: Vec<RestoredTab> = workspaces
        .into_iter()
        .flat_map(|(connection, workspace)| {
            let active = workspace.active;
            workspace
                .tabs
                .into_iter()
                .enumerate()
                .map(move |(index, tab)| RestoredTab {
                    connection: connection.clone(),
                    tab,
                    last_shown: active == Some(index),
                })
        })
        .collect();
    let mut restored = layout.filter_map(|place| {
        let index = left.iter().position(|tab| {
            tab.connection == place.connection && tab.tab.identity() == place.tab.identity()
        })?;
        Some(left.remove(index))
    });
    for tab in left {
        restored.append(tab);
    }
    restored
}

fn write_versioned(path: &Path, content: impl Serialize) -> io::Result<()> {
    let file = WorkspaceFile {
        version: FORMAT_VERSION,
        workspace: content,
    };
    let json = serde_json::to_string_pretty(&file).expect("a workspace serializes to JSON");
    write_atomic(path, json.as_bytes())
}

#[derive(Serialize, Deserialize)]
struct WorkspaceFile<W> {
    version: u32,
    #[serde(flatten)]
    workspace: W,
}

impl Workspace {
    /// Reads the workspace of connection `id`. A missing, unreadable or
    /// corrupt file, or one from another format version, gives no tabs.
    pub fn load(config_dir: &Path, id: &ConnectionId) -> Self {
        let mut workspace = read_workspace(&path(config_dir, id)).unwrap_or_default();
        workspace.active = workspace
            .active
            .filter(|&index| index < workspace.tabs.len());
        workspace
    }

    /// Writes the workspace of connection `id` atomically, creating the
    /// folder when missing. A file there that does not read, such as one of a
    /// newer krust, may hold SQL: it moves aside to `<id>.unreadable-<n>.json`.
    pub fn save(&self, config_dir: &Path, id: &ConnectionId) -> io::Result<()> {
        let file = path(config_dir, id);
        if file.is_file() && read_workspace(&file).is_none() {
            let aside = (1..)
                .map(|n| file.with_extension(format!("unreadable-{n}.json")))
                .find(|aside| !aside.exists())
                .expect("there are fewer files than numbers");
            fs::rename(&file, aside)?;
        }
        write_versioned(&file, self)
    }

    /// Removes the workspace of connection `id`. Nothing to remove is fine.
    pub fn delete(config_dir: &Path, id: &ConnectionId) -> io::Result<()> {
        match fs::remove_file(path(config_dir, id)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

fn read_workspace(path: &Path) -> Option<Workspace> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str::<WorkspaceFile<Workspace>>(&text)
        .ok()
        .filter(|file| file.version == FORMAT_VERSION)
        .map(|file| file.workspace)
}

fn path(config_dir: &Path, id: &ConnectionId) -> PathBuf {
    config_dir
        .join("workspace")
        .join(format!("{}.json", id.as_str()))
}

/// A Redis key as a JSON string when it is UTF-8, so the file stays
/// readable, and as an array of its bytes otherwise (`F1b`).
mod key_text_or_bytes {
    use serde::{Deserialize, Deserializer, Serialize as _, Serializer};

    use crate::redis::RedisKey;

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Text(String),
        Bytes(Vec<u8>),
    }

    pub fn serialize<S: Serializer>(key: &RedisKey, serializer: S) -> Result<S::Ok, S::Error> {
        match key.as_text() {
            Some(text) => serializer.serialize_str(text),
            None => key.as_bytes().serialize(serializer),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<RedisKey, D::Error> {
        Ok(match Stored::deserialize(deserializer)? {
            Stored::Text(text) => RedisKey::from(text),
            Stored::Bytes(bytes) => RedisKey::from(bytes),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Side, Slot, Target};

    fn id() -> ConnectionId {
        ConnectionId::new("c-one")
    }

    fn every_kind() -> Workspace {
        Workspace {
            tabs: vec![
                SavedTab::Table {
                    schema: "public".into(),
                    name: "orders".into(),
                },
                SavedTab::Query {
                    number: 3,
                    sql: "SELECT 1;\n-- never run\nSELECT 'ü'".into(),
                },
                SavedTab::RedisKey {
                    database: 2,
                    key: RedisKey::from("user:1"),
                },
                SavedTab::RedisConsole,
                SavedTab::S3Folder {
                    bucket: "assets".into(),
                    prefix: "uploads/2026/".into(),
                },
            ],
            active: Some(1),
        }
    }

    #[test]
    fn saves_into_the_workspace_folder_and_loads_back() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join("not-created-yet");

        every_kind().save(&config_dir, &id()).unwrap();
        let file = config_dir.join("workspace").join("c-one.json");
        assert!(file.is_file());
        assert!(!config_dir.join("workspace").join("c-one.json.tmp").exists());
        assert_eq!(Workspace::load(&config_dir, &id()), every_kind());
        assert_eq!(
            Workspace::load(&config_dir, &ConnectionId::new("c-two")),
            Workspace::default(),
            "each connection has its own file"
        );
    }

    #[test]
    fn a_redis_key_that_is_not_utf8_keeps_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace {
            tabs: vec![
                SavedTab::RedisKey {
                    database: 0,
                    key: RedisKey::new(vec![0xff, 0xfe, b':', b'x']),
                },
                SavedTab::RedisKey {
                    database: 0,
                    key: RedisKey::from("[255,254]"),
                },
            ],
            active: Some(0),
        };
        workspace.save(dir.path(), &id()).unwrap();
        assert_eq!(Workspace::load(dir.path(), &id()), workspace);
    }

    #[test]
    fn a_missing_or_corrupt_file_gives_no_tabs() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Workspace::load(dir.path(), &id()), Workspace::default());

        let file = path(dir.path(), &id());
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        for corrupt in [
            "{ not json",
            r#"{"version": 2, "tabs": [{"kind": "redis_console"}], "active": 0}"#,
            r#"{"version": 1, "tabs": [{"kind": "chart"}]}"#,
        ] {
            fs::write(&file, corrupt).unwrap();
            assert_eq!(
                Workspace::load(dir.path(), &id()),
                Workspace::default(),
                "{corrupt}"
            );
        }
    }

    #[test]
    fn an_active_index_past_the_tabs_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path(), &id());
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            r#"{"version": 1, "tabs": [{"kind": "redis_console"}], "active": 1}"#,
        )
        .unwrap();
        assert_eq!(
            Workspace::load(dir.path(), &id()),
            Workspace {
                tabs: vec![SavedTab::RedisConsole],
                active: None,
            }
        );
    }

    #[test]
    fn delete_removes_only_that_connections_file() {
        let dir = tempfile::tempdir().unwrap();
        let other = ConnectionId::new("c-two");
        every_kind().save(dir.path(), &id()).unwrap();
        every_kind().save(dir.path(), &other).unwrap();

        Workspace::delete(dir.path(), &id()).unwrap();
        assert_eq!(Workspace::load(dir.path(), &id()), Workspace::default());
        assert_eq!(Workspace::load(dir.path(), &other), every_kind());
        Workspace::delete(dir.path(), &id()).expect("deleting twice is fine");
    }

    fn table(name: &str) -> SavedTab {
        SavedTab::Table {
            schema: "public".into(),
            name: name.into(),
        }
    }

    fn query(number: u32, sql: &str) -> SavedTab {
        SavedTab::Query {
            number,
            sql: sql.into(),
        }
    }

    fn place(connection: &str, tab: SavedTab) -> SavedPlace {
        SavedPlace {
            connection: ConnectionId::new(connection),
            tab: tab.identity(),
        }
    }

    /// The tabs of each pane, by table name or SQL.
    fn panes(layout: &Layout<RestoredTab>) -> Vec<Vec<String>> {
        layout
            .panes()
            .iter()
            .map(|pane| {
                pane.tabs()
                    .iter()
                    .map(|tab| match &tab.tab {
                        SavedTab::Table { name, .. } => name.clone(),
                        SavedTab::Query { sql, .. } => sql.clone(),
                        other => format!("{other:?}"),
                    })
                    .collect()
            })
            .collect()
    }

    /// A tab on screen, so a test can split its pane.
    struct Open(SavedPlace);

    impl Slot for Open {
        fn is_open(&self) -> bool {
            true
        }
    }

    #[test]
    fn tabs_come_back_in_the_panes_that_held_them() {
        let mut open = Layout::default();
        for tab in [
            place("c-shop", table("orders")),
            place("c-shop", query(2, "")),
            place("c-cache", SavedTab::RedisConsole),
        ] {
            open.append(Open(tab));
        }
        let at = |open: &Layout<Open>, tab: &SavedTab| {
            open.position(|place| place.0.tab == *tab)
                .expect("the tab is there")
        };
        let console = at(&open, &SavedTab::RedisConsole);
        open.move_tab(
            console,
            Target::Side {
                pane: console.pane,
                side: Side::Right,
            },
        );
        let second = at(&open, &query(2, ""));
        open.set_pinned(second, true);
        let state = WindowState {
            layout: open.filter_map(|place| Some(place.0.clone())),
            bounds: Some(SavedBounds {
                x: 10.,
                y: 20.,
                width: 1200.,
                height: 780.,
            }),
        };
        let dir = tempfile::tempdir().unwrap();
        state.save(dir.path()).unwrap();
        let state = WindowState::load(dir.path()).expect("the layout loads");
        assert_eq!(state.bounds.unwrap().width, 1200.);

        // The connection's file decides which tabs there are: it does not
        // know `orders` any more, and `customers` is new to the layout.
        let shop = Workspace {
            tabs: vec![table("customers"), query(2, "SELECT 2")],
            active: Some(1),
        };
        let cache = Workspace {
            tabs: vec![SavedTab::RedisConsole],
            active: Some(0),
        };
        let restored = restore(
            state.layout.clone(),
            vec![
                (ConnectionId::new("c-shop"), shop.clone()),
                (ConnectionId::new("c-cache"), cache),
            ],
        );
        assert_eq!(
            panes(&restored),
            [vec!["SELECT 2"], vec!["RedisConsole", "customers"]]
        );
        assert!(restored.panes()[0].is_pinned(0));
        let last: Vec<bool> = restored.tabs().map(|tab| tab.last_shown).collect();
        assert_eq!(last, [true, true, false]);

        // Without the console its pane is gone.
        let restored = restore(state.layout, vec![(ConnectionId::new("c-shop"), shop)]);
        assert_eq!(panes(&restored), [["SELECT 2", "customers"]]);
    }

    #[test]
    fn files_from_before_panes_open_in_one_pane() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path(), &id());
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            r#"{"version": 1, "tabs": [
                {"kind": "table", "schema": "public", "name": "orders"},
                {"kind": "query", "number": 1, "sql": "SELECT 1"}
            ], "active": 1}"#,
        )
        .unwrap();
        assert_eq!(WindowState::load(dir.path()), None);
        let restored = restore(
            Layout::default(),
            vec![(id(), Workspace::load(dir.path(), &id()))],
        );
        assert_eq!(panes(&restored), [["orders", "SELECT 1"]]);
        assert!(restored.tabs().nth(1).unwrap().last_shown);
    }

    #[test]
    fn each_window_has_its_own_folder() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path();
        assert_eq!(window_dir(config, MAIN_WINDOW), config);
        assert_eq!(saved_windows(config), Vec::<u32>::new());

        every_kind().save(config, &id()).unwrap();
        for number in [10, 2] {
            let window = window_dir(config, number);
            WindowState::default().save(&window).unwrap();
            Workspace {
                tabs: vec![query(number, "")],
                active: None,
            }
            .save(&window, &id())
            .unwrap();
        }
        assert_eq!(saved_windows(config), [2, 10]);
        assert_eq!(Workspace::load(config, &id()), every_kind());
        assert_eq!(
            Workspace::load(&window_dir(config, 10), &id()).tabs,
            [query(10, "")]
        );

        // A window is worth opening again for a tab that it can show.
        let known = [id()];
        assert!(has_tabs(config, 10, &known));
        assert!(!has_tabs(config, 10, &[]));
        Workspace::default()
            .save(&window_dir(config, 10), &id())
            .unwrap();
        assert!(!has_tabs(config, 10, &known));

        for number in [10, 2] {
            forget_window(config, number, &known).unwrap();
        }
        forget_window(config, 2, &known).expect("forgetting twice is fine");
        forget_window(config, MAIN_WINDOW, &known).unwrap();
        assert_eq!(saved_windows(config), Vec::<u32>::new());
        assert_eq!(Workspace::load(config, &id()), every_kind());
    }

    #[test]
    fn a_file_with_tabs_that_a_window_could_not_show_outlives_it() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path();
        let window = window_dir(config, 2);
        let newer = r#"{"version": 2, "tabs": [{"kind": "chart"}]}"#;
        let (shop, gone, chart) = (
            id(),
            ConnectionId::new("c-gone"),
            ConnectionId::new("c-chart"),
        );
        every_kind().save(&window, &shop).unwrap();
        every_kind().save(&window, &gone).unwrap();
        fs::write(path(&window, &chart), newer).unwrap();

        // `connections.json` did not read, so no connection is known.
        forget_window(config, 2, &[]).unwrap();
        assert_eq!(Workspace::load(&window, &shop), every_kind());

        let known = [shop.clone(), chart.clone()];
        forget_window(config, 2, &known).unwrap();
        assert_eq!(Workspace::load(&window, &shop), Workspace::default());
        assert_eq!(Workspace::load(&window, &gone), every_kind());
        assert_eq!(fs::read_to_string(path(&window, &chart)).unwrap(), newer);
        assert!(!has_tabs(config, 2, &known), "nothing to open it for");

        // A tab that opens later does not take the file's place either.
        for sql in ["SELECT 1", "SELECT 2"] {
            let saved = Workspace {
                tabs: vec![query(1, sql)],
                active: None,
            };
            saved.save(&window, &chart).unwrap();
            assert_eq!(Workspace::load(&window, &chart), saved);
        }
        let aside = window.join("workspace").join("c-chart.unreadable-1.json");
        assert_eq!(fs::read_to_string(aside).unwrap(), newer);
        assert_eq!(fs::read_dir(window.join("workspace")).unwrap().count(), 3);
    }
}
