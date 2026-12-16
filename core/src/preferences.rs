//! App-wide preferences, saved as JSON in `<config_dir>/preferences.json`.

use std::{fs, io, path::Path};

use serde::{Deserialize, Serialize};

use crate::atomic_write::write_atomic;

/// The file in the config folder that holds [`Preferences`].
pub const FILE_NAME: &str = "preferences.json";

/// Choices that apply to the whole app. A field the file lacks takes its
/// default, so a file from an older krust still loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    /// The SQL editor upper-cases a keyword once the space or punctuation
    /// after it is typed.
    pub uppercase_keywords: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            uppercase_keywords: true,
        }
    }
}

impl Preferences {
    /// Reads `<config_dir>/preferences.json`. A missing, unreadable or
    /// corrupt file gives the defaults instead of failing.
    pub fn load(config_dir: &Path) -> Self {
        fs::read_to_string(config_dir.join(FILE_NAME))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Writes `<config_dir>/preferences.json` atomically, creating the
    /// folder when missing.
    pub fn save(&self, config_dir: &Path) -> io::Result<()> {
        let json = serde_json::to_string_pretty(self).expect("preferences serialize to JSON");
        write_atomic(&config_dir.join(FILE_NAME), json.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFF: Preferences = Preferences {
        uppercase_keywords: false,
    };

    #[test]
    fn a_missing_file_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = Preferences::load(dir.path());
        assert!(loaded.uppercase_keywords);
        assert_eq!(loaded, Preferences::default());
    }

    #[test]
    fn saves_atomically_into_the_config_folder_and_loads_back() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join("not-created-yet");

        OFF.save(&config_dir).unwrap();
        assert!(config_dir.join("preferences.json").is_file());
        assert!(!config_dir.join("preferences.json.tmp").exists());
        assert_eq!(Preferences::load(&config_dir), OFF);

        Preferences::default().save(&config_dir).unwrap();
        assert_eq!(Preferences::load(&config_dir), Preferences::default());
    }

    #[test]
    fn a_corrupt_file_gives_the_defaults_until_the_next_save() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE_NAME), "{ not json").unwrap();
        assert_eq!(Preferences::load(dir.path()), Preferences::default());

        OFF.save(dir.path()).unwrap();
        assert_eq!(Preferences::load(dir.path()), OFF);
    }

    #[test]
    fn missing_fields_take_defaults_and_unknown_fields_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);

        fs::write(&path, "{}").unwrap();
        assert_eq!(Preferences::load(dir.path()), Preferences::default());

        fs::write(&path, r#"{"uppercase_keywords": false, "added_later": 1}"#).unwrap();
        assert_eq!(Preferences::load(dir.path()), OFF);
    }
}
