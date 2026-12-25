//! The tabs each connection had open, saved as JSON in
//! `<config_dir>/workspace/<connection_id>.json`, so they reopen when the
//! connection opens again, after a disconnect or a restart.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{atomic_write::write_atomic, model::ConnectionId, redis::RedisKey};

const FORMAT_VERSION: u32 = 1;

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
        let Some(mut workspace) = fs::read_to_string(path(config_dir, id))
            .ok()
            .and_then(|text| serde_json::from_str::<WorkspaceFile<Self>>(&text).ok())
            .filter(|file| file.version == FORMAT_VERSION)
            .map(|file| file.workspace)
        else {
            return Self::default();
        };
        workspace.active = workspace
            .active
            .filter(|&index| index < workspace.tabs.len());
        workspace
    }

    /// Writes the workspace of connection `id` atomically, creating the
    /// folder when missing.
    pub fn save(&self, config_dir: &Path, id: &ConnectionId) -> io::Result<()> {
        let file = WorkspaceFile {
            version: FORMAT_VERSION,
            workspace: self,
        };
        let json = serde_json::to_string_pretty(&file).expect("a workspace serializes to JSON");
        write_atomic(&path(config_dir, id), json.as_bytes())
    }

    /// Removes the workspace of connection `id`. Nothing to remove is fine.
    pub fn delete(config_dir: &Path, id: &ConnectionId) -> io::Result<()> {
        match fs::remove_file(path(config_dir, id)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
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
}
