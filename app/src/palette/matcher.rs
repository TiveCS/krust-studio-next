use gpui_kit::SharedString;
use krust_core::model::ColorPreset;

use crate::shell::tabs::TabTarget;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Table,
    View,
    RedisKey,
}

impl EntryKind {
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::View => "eye",
            Self::RedisKey => "key-round",
        }
    }

    pub const fn uses_mono(self) -> bool {
        matches!(self, Self::RedisKey)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteEntry {
    pub kind: EntryKind,
    pub name: String,
    pub database: String,
    pub connection_name: String,
    pub connection_color: ColorPreset,
    pub production: bool,
    pub target: TabTarget,
}

impl PaletteEntry {
    pub fn row_id(&self) -> SharedString {
        match &self.target {
            TabTarget::Table { connection, table } => format!(
                "quick-open-row:table:{}:{}.{}",
                connection.as_str(),
                table.schema,
                table.name
            )
            .into(),
            TabTarget::RedisKey {
                connection,
                database,
                key,
            } => format!(
                "quick-open-row:redis:{}:db{}:{}",
                connection.as_str(),
                database,
                key.display()
            )
            .into(),
            TabTarget::Query { connection, number } => {
                format!("quick-open-row:query:{}:{number}", connection.as_str()).into()
            }
            TabTarget::RedisConsole { connection } => {
                format!("quick-open-row:redis-console:{}", connection.as_str()).into()
            }
            TabTarget::NewTable {
                connection, number, ..
            } => format!("quick-open-row:new-table:{}:{number}", connection.as_str()).into(),
        }
    }

    pub fn aria_label(&self) -> String {
        format!(
            "{} · {} · {}",
            self.name, self.connection_name, self.database
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchRank {
    Prefix {
        extra_chars: usize,
    },
    Substring {
        start: usize,
        extra_chars: usize,
    },
    Fuzzy {
        gaps: usize,
        span: usize,
        start: usize,
        name_len: usize,
    },
}

pub fn match_name(name: &str, query: &str) -> Option<MatchRank> {
    let needle: Vec<char> = query.trim().to_lowercase().chars().collect();
    score_against_needle(name, &needle)
}

pub fn filter_entries(entries: &[PaletteEntry], query: &str) -> Vec<usize> {
    let query = query.trim();
    if query.is_empty() {
        return (0..entries.len()).collect();
    }
    let needle: Vec<char> = query.to_lowercase().chars().collect();
    let mut ranked: Vec<(MatchRank, String, usize)> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let rank = score_against_needle(&entry.name, &needle)?;
            Some((rank, entry.name.to_lowercase(), index))
        })
        .collect();
    ranked.sort();
    ranked.into_iter().map(|(_, _, index)| index).collect()
}

pub fn select_after_refresh(
    entries: &[PaletteEntry],
    matches: &[usize],
    selected_target: Option<&TabTarget>,
) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    if let Some(target) = selected_target
        && let Some(row_index) = matches
            .iter()
            .position(|&entry_index| &entries[entry_index].target == target)
    {
        return Some(row_index);
    }
    Some(0)
}

fn score_against_needle(name: &str, needle: &[char]) -> Option<MatchRank> {
    let candidate: Vec<char> = name.to_lowercase().chars().collect();
    if needle.is_empty() {
        return Some(MatchRank::Prefix {
            extra_chars: candidate.len(),
        });
    }
    if needle.len() > candidate.len() {
        return None;
    }
    if candidate.starts_with(needle) {
        return Some(MatchRank::Prefix {
            extra_chars: candidate.len() - needle.len(),
        });
    }
    if let Some(start) = candidate
        .windows(needle.len())
        .position(|window| window == needle)
    {
        return Some(MatchRank::Substring {
            start,
            extra_chars: candidate.len() - needle.len(),
        });
    }
    let mut query_index = 0;
    let mut first = 0;
    let mut prev = None;
    let mut gaps = 0;
    for (pos, &ch) in candidate.iter().enumerate() {
        if ch == needle[query_index] {
            if query_index == 0 {
                first = pos;
            } else if let Some(last) = prev
                && pos > last + 1
            {
                gaps += 1;
            }
            prev = Some(pos);
            query_index += 1;
            if query_index == needle.len() {
                return Some(MatchRank::Fuzzy {
                    gaps,
                    span: pos - first + 1,
                    start: first,
                    name_len: candidate.len(),
                });
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use krust_core::{
        model::{ColorPreset, ConnectionId},
        redis::RedisKey,
        sql::TableRef,
    };

    use super::{
        EntryKind, MatchRank, PaletteEntry, filter_entries, match_name, select_after_refresh,
    };
    use crate::shell::tabs::TabTarget;

    fn table_entry(connection: &str, schema: &str, name: &str) -> PaletteEntry {
        let id = ConnectionId::new(format!("c-{connection}"));
        PaletteEntry {
            kind: EntryKind::Table,
            name: name.into(),
            database: schema.into(),
            connection_name: connection.into(),
            connection_color: ColorPreset::Blue,
            production: false,
            target: TabTarget::Table {
                connection: id,
                table: TableRef::new(schema, name),
            },
        }
    }

    fn redis_entry(connection: &str, database: u16, key: &str) -> PaletteEntry {
        let id = ConnectionId::new(format!("c-{connection}"));
        PaletteEntry {
            kind: EntryKind::RedisKey,
            name: key.into(),
            database: format!("DB {database}"),
            connection_name: connection.into(),
            connection_color: ColorPreset::Red,
            production: false,
            target: TabTarget::RedisKey {
                connection: id,
                database,
                key: RedisKey::from(key),
            },
        }
    }

    #[test]
    fn prefix_beats_substring_beats_fuzzy() {
        let entries = vec![
            table_entry("pg", "public", "u_s_e_r_archive"),
            table_entry("pg", "public", "app_users"),
            table_entry("pg", "public", "users_log"),
            table_entry("pg", "public", "users"),
            table_entry("pg", "public", "orders"),
        ];

        let matched: Vec<&str> = filter_entries(&entries, "user")
            .into_iter()
            .map(|index| entries[index].name.as_str())
            .collect();

        assert_eq!(
            matched,
            vec!["users", "users_log", "app_users", "u_s_e_r_archive"]
        );
        assert!(matches!(
            match_name("users", "user"),
            Some(MatchRank::Prefix { extra_chars: 1 })
        ));
        assert!(matches!(
            match_name("app_users", "user"),
            Some(MatchRank::Substring { start: 4, .. })
        ));
        assert!(matches!(
            match_name("u_s_e_r_archive", "user"),
            Some(MatchRank::Fuzzy { .. })
        ));
    }

    #[test]
    fn matching_is_case_insensitive() {
        let entries = vec![
            table_entry("pg", "public", "Big_Table"),
            table_entry("pg", "public", "Type_Matrix"),
            redis_entry("cache", 0, "Session:User:42"),
        ];

        let matched: Vec<&str> = filter_entries(&entries, "BT")
            .into_iter()
            .map(|index| entries[index].name.as_str())
            .collect();
        assert_eq!(matched, vec!["Big_Table"]);

        let matched: Vec<&str> = filter_entries(&entries, "MATRIX")
            .into_iter()
            .map(|index| entries[index].name.as_str())
            .collect();
        assert_eq!(matched, vec!["Type_Matrix"]);

        let matched: Vec<&str> = filter_entries(&entries, "user:42")
            .into_iter()
            .map(|index| entries[index].name.as_str())
            .collect();
        assert_eq!(matched, vec!["Session:User:42"]);
    }

    #[test]
    fn non_matching_query_returns_nothing() {
        let entries = vec![
            table_entry("pg", "public", "big_table"),
            table_entry("pg", "public", "type_matrix"),
        ];

        assert!(filter_entries(&entries, "zzz").is_empty());
        assert!(filter_entries(&entries, "elbat").is_empty());
        assert!(filter_entries(&entries, "big_table_extra").is_empty());
        assert_eq!(match_name("ab", "abc"), None);
    }

    #[test]
    fn empty_query_preserves_order_and_same_named_tables_stay_distinct() {
        let entries = vec![
            table_entry("primary", "public", "users"),
            table_entry("analytics", "billing", "users"),
            redis_entry("cache", 2, "users:count"),
        ];

        assert_eq!(filter_entries(&entries, ""), vec![0, 1, 2]);
        assert_eq!(filter_entries(&entries, "   "), vec![0, 1, 2]);
        assert_eq!(filter_entries(&entries, "users"), vec![0, 1, 2]);
        assert_ne!(entries[0].row_id(), entries[1].row_id());
        assert_eq!(entries[0].aria_label(), "users · primary · public");
        assert_eq!(entries[1].aria_label(), "users · analytics · billing");
        assert_eq!(entries[2].aria_label(), "users:count · cache · DB 2");
    }

    #[test]
    fn select_after_refresh_preserves_selected_entry_by_identity() {
        let initial = [
            table_entry("pg", "public", "big_table"),
            table_entry("pg", "public", "type_matrix"),
        ];
        let chosen = initial[1].target.clone();

        let expanded = vec![
            table_entry("pg", "alpha", "alpha_table"),
            table_entry("pg", "public", "big_table"),
            table_entry("pg", "public", "type_matrix"),
        ];
        let matches = filter_entries(&expanded, "");
        assert_eq!(
            select_after_refresh(&expanded, &matches, Some(&chosen)),
            Some(2)
        );

        let closed_matches = filter_entries(&expanded, "alpha");
        assert_eq!(
            select_after_refresh(&expanded, &closed_matches, None),
            Some(0)
        );
        assert_eq!(select_after_refresh(&expanded, &[], Some(&chosen)), None);
    }
}
