//! Per-connection SQL query history persisted as atomic JSON under
//! `<config_dir>/history/<connection_id>.json`.

use std::{
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::model::ConnectionId;

const FORMAT_VERSION: u32 = 1;
const MAX_ENTRIES: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HistoryStatus {
    Ok,
    Error(String),
    Canceled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: u64,
    pub sql: String,
    pub ran_at_unix_secs: u64,
    pub elapsed_ms: u64,
    pub status: HistoryStatus,
}

#[derive(Serialize, Deserialize)]
struct HistoryFile {
    version: u32,
    entries: Vec<HistoryEntry>,
}

/// Persistent newest-first SQL query history for one connection.
pub struct QueryHistory {
    path: PathBuf,
    entries: Vec<HistoryEntry>,
    next_id: u64,
}

impl QueryHistory {
    /// Returns `<config_dir>/history/<id>.json`.
    pub fn path_for(config_dir: &Path, id: &ConnectionId) -> PathBuf {
        config_dir
            .join("history")
            .join(format!("{}.json", id.as_str()))
    }

    /// Loads query history from `path`. Missing, unreadable, or corrupt files
    /// start empty instead of failing.
    pub fn load(path: PathBuf) -> Self {
        let mut entries = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<HistoryFile>(&text).ok())
            .filter(|file| file.version == FORMAT_VERSION)
            .map(|file| file.entries)
            .unwrap_or_default();
        entries.truncate(MAX_ENTRIES);
        let next_id = entries
            .iter()
            .map(|entry| entry.id)
            .max()
            .map_or(1, |max| max.saturating_add(1));
        Self {
            path,
            entries,
            next_id,
        }
    }

    /// Records an executed SQL string, trimming outer whitespace and ignoring
    /// empty strings. Prepends newest-first, caps at 200 entries, and persists
    /// atomically.
    pub fn record(
        &mut self,
        sql: &str,
        elapsed_ms: u64,
        status: HistoryStatus,
    ) -> io::Result<Option<&HistoryEntry>> {
        let trimmed = sql.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let entry = HistoryEntry {
            id: self.next_id,
            sql: trimmed.to_owned(),
            ran_at_unix_secs: now_unix_secs(),
            elapsed_ms,
            status,
        };
        let mut updated = Vec::with_capacity((self.entries.len() + 1).min(MAX_ENTRIES));
        updated.push(entry);
        updated.extend(self.entries.iter().take(MAX_ENTRIES - 1).cloned());
        write_history(&self.path, &updated)?;
        self.entries = updated;
        self.next_id = self.next_id.saturating_add(1);
        Ok(self.entries.first())
    }

    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    pub fn clear(&mut self) -> io::Result<()> {
        if !self.entries.is_empty() || self.path.exists() {
            write_history(&self.path, &[])?;
        }
        self.entries.clear();
        Ok(())
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn write_history(path: &Path, entries: &[HistoryEntry]) -> io::Result<()> {
    let payload = HistoryFile {
        version: FORMAT_VERSION,
        entries: entries.to_vec(),
    };
    let json = serde_json::to_string_pretty(&payload).expect("history serializes to JSON");
    write_atomic(path, json.as_bytes())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let temporary = PathBuf::from(tmp);
    let mut file = File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_for_uses_history_folder_and_connection_id() {
        let dir = Path::new("cfg");
        let path = QueryHistory::path_for(dir, &ConnectionId::new("c123"));
        assert_eq!(path, dir.join("history").join("c123.json"));
    }

    #[test]
    fn records_newest_first_trims_skips_empty_reloads_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let path = QueryHistory::path_for(dir.path(), &ConnectionId::new("pg1"));
        let mut history = QueryHistory::load(path.clone());
        assert!(history.entries().is_empty());

        assert!(
            history
                .record("   \n\t  ", 5, HistoryStatus::Ok)
                .unwrap()
                .is_none()
        );
        assert!(!path.exists());

        let first = history
            .record("  SELECT 1;  ", 12, HistoryStatus::Ok)
            .unwrap()
            .unwrap()
            .clone();
        assert_eq!(first.id, 1);
        assert_eq!(first.sql, "SELECT 1;");
        assert_eq!(first.elapsed_ms, 12);
        assert_eq!(first.status, HistoryStatus::Ok);

        let second = history
            .record("SELECT nope", 4, HistoryStatus::Error("bad column".into()))
            .unwrap()
            .unwrap()
            .clone();
        assert_eq!(second.id, 2);

        let third = history
            .record("SELECT pg_sleep(30)", 450, HistoryStatus::Canceled)
            .unwrap()
            .unwrap()
            .clone();
        assert_eq!(third.id, 3);

        let sqls: Vec<_> = history.entries().iter().map(|e| e.sql.as_str()).collect();
        assert_eq!(sqls, ["SELECT pg_sleep(30)", "SELECT nope", "SELECT 1;"]);

        // No stray `.tmp` file remains next to the history file.
        let mut tmp_name = path.as_os_str().to_os_string();
        tmp_name.push(".tmp");
        assert!(!PathBuf::from(tmp_name).exists());

        // Reload preserves entries and continues monotonically assigning ids.
        let mut reloaded = QueryHistory::load(path.clone());
        assert_eq!(reloaded.entries(), history.entries());
        let fourth = reloaded
            .record("SELECT 4", 1, HistoryStatus::Ok)
            .unwrap()
            .unwrap();
        assert_eq!(fourth.id, 4);

        // Clear persists empty state.
        reloaded.clear().unwrap();
        assert!(reloaded.entries().is_empty());
        assert!(QueryHistory::load(path).entries().is_empty());
    }

    #[test]
    fn caps_history_at_200_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = QueryHistory::path_for(dir.path(), &ConnectionId::new("cap"));
        let mut history = QueryHistory::load(path.clone());

        for i in 1..=210u64 {
            history
                .record(&format!("SELECT {i}"), i, HistoryStatus::Ok)
                .unwrap();
        }
        assert_eq!(history.entries().len(), 200);
        assert_eq!(history.entries().first().unwrap().sql, "SELECT 210");
        assert_eq!(history.entries().last().unwrap().sql, "SELECT 11");

        let reloaded = QueryHistory::load(path);
        assert_eq!(reloaded.entries().len(), 200);
        assert_eq!(reloaded.entries().first().unwrap().id, 210);
    }

    #[test]
    fn corrupt_or_wrong_version_file_starts_empty_and_recovers_on_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = QueryHistory::path_for(dir.path(), &ConnectionId::new("bad"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{ not valid json").unwrap();

        let mut history = QueryHistory::load(path.clone());
        assert!(history.entries().is_empty());
        history.record("SELECT 1", 3, HistoryStatus::Ok).unwrap();
        assert_eq!(QueryHistory::load(path.clone()).entries().len(), 1);

        // Wrong format version also starts empty without panicking.
        fs::write(&path, r#"{"version": 99, "entries": []}"#).unwrap();
        assert!(QueryHistory::load(path).entries().is_empty());
    }
}
