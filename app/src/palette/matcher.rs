use gpui_kit::SharedString;
use krust_core::{
    model::{ColorPreset, Connection, ConnectionId},
    sql::TableRef,
};

use crate::{
    commands::{Platform, Run},
    shell::tabs::TabTarget,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Table,
    View,
    Column,
    RedisKey,
    S3Folder,
}

impl EntryKind {
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::View => "eye",
            Self::Column => "columns-3",
            Self::RedisKey => "key-round",
            Self::S3Folder => "folder",
        }
    }
}

/// What choosing an entry does. It also keys the entry, so the selection
/// stays on it when the list refreshes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    /// Opens the tab of a table, view, Redis key or S3 folder.
    Open(EntryKind, TabTarget),
    /// Opens a table tab and jumps to a column in it.
    OpenColumn {
        connection: ConnectionId,
        table: TableRef,
        column: String,
    },
    /// Runs a command, such as New query.
    Run(Run),
}

/// The connection an entry is on, or that its command acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryConnection {
    pub name: String,
    pub color: ColorPreset,
    pub production: bool,
}

impl From<&Connection> for EntryConnection {
    fn from(connection: &Connection) -> Self {
        Self {
            name: connection.name.clone(),
            color: connection.color,
            production: connection.production,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteEntry {
    /// What the query matches: a table, column, or key name, or a command's label.
    pub name: String,
    /// `None` for a command that acts on the app, such as Open settings.
    pub connection: Option<EntryConnection>,
    pub pick: Pick,
}

impl PaletteEntry {
    pub fn icon(&self) -> &'static str {
        match &self.pick {
            Pick::Open(kind, _) => kind.icon(),
            Pick::OpenColumn { .. } => EntryKind::Column.icon(),
            Pick::Run(run) => run.icon(),
        }
    }

    pub fn uses_mono(&self) -> bool {
        matches!(
            self.pick,
            Pick::Open(EntryKind::RedisKey | EntryKind::S3Folder, _)
        )
    }

    /// Where a table, column, or key lives: its schema, `schema.table` for a
    /// column, or `DB n` for Redis.
    pub fn database(&self) -> Option<String> {
        match &self.pick {
            Pick::Open(_, TabTarget::Table { table, .. }) => Some(table.schema.clone()),
            Pick::OpenColumn { table, .. } => Some(format!("{}.{}", table.schema, table.name)),
            Pick::Open(_, TabTarget::RedisKey { database, .. }) => Some(format!("DB {database}")),
            Pick::Open(_, _) | Pick::Run(_) => None,
        }
    }

    /// A command's keys, such as `Ctrl N`.
    pub fn keys(&self, platform: Platform) -> Option<String> {
        let Pick::Run(run) = self.pick else {
            return None;
        };
        let command = run.command();
        (!command.chords.is_empty()).then(|| command.format_keys(platform))
    }

    pub fn row_id(&self) -> SharedString {
        let target = match &self.pick {
            Pick::Run(run) => return format!("quick-open-row:action:{}", run.command().id).into(),
            Pick::OpenColumn {
                connection,
                table,
                column,
            } => {
                return format!(
                    "quick-open-row:column:{}:{}.{}:{}",
                    connection.as_str(),
                    table.schema,
                    table.name,
                    column
                )
                .into();
            }
            Pick::Open(_, target) => target,
        };
        match target {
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
            TabTarget::S3Folder { connection, place } => format!(
                "quick-open-row:s3:{}:{}/{}",
                connection.as_str(),
                place.bucket,
                place.prefix
            )
            .into(),
            TabTarget::NewTable {
                connection, number, ..
            } => format!("quick-open-row:new-table:{}:{number}", connection.as_str()).into(),
        }
    }

    /// The row's name, then its connection, database and keys, as many as
    /// it has.
    pub fn aria_label(&self, platform: Platform) -> String {
        let mut parts = vec![self.name.clone()];
        parts.extend(self.connection.as_ref().map(|c| c.name.clone()));
        parts.extend(self.database());
        parts.extend(self.keys(platform));
        parts.join(" · ")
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

impl MatchRank {
    const fn tier(self) -> u8 {
        match self {
            Self::Prefix { .. } => 0,
            Self::Substring { .. } => 1,
            Self::Fuzzy { .. } => 2,
        }
    }
}

pub fn match_name(name: &str, query: &str) -> Option<MatchRank> {
    let needle: Vec<char> = query.trim().to_lowercase().chars().collect();
    score_against_needle(name, &needle)
}

pub fn filter_entries(entries: &[PaletteEntry], query: &str) -> Vec<usize> {
    let query = query.trim();
    if query.is_empty() {
        return entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !matches!(entry.pick, Pick::OpenColumn { .. }))
            .map(|(index, _)| index)
            .collect();
    }
    let has_dot = query.contains('.');
    let needle: Vec<char> = query.to_lowercase().chars().collect();
    let mut ranked: Vec<(u8, bool, MatchRank, String, usize)> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let is_column = matches!(entry.pick, Pick::OpenColumn { .. });
            let rank = score_against_needle(&entry.name, &needle).or_else(|| {
                if !has_dot {
                    return None;
                }
                let Pick::OpenColumn { table, column, .. } = &entry.pick else {
                    return None;
                };
                let qualified = format!("{}.{}", table.name, column);
                score_against_needle(&qualified, &needle)
            })?;
            Some((
                rank.tier(),
                is_column,
                rank,
                entry.name.to_lowercase(),
                index,
            ))
        })
        .collect();
    ranked.sort();
    ranked
        .into_iter()
        .map(|(_, _, _, _, index)| index)
        .collect()
}

pub fn select_after_refresh(
    entries: &[PaletteEntry],
    matches: &[usize],
    selected: Option<&Pick>,
) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    if let Some(pick) = selected
        && let Some(row_index) = matches
            .iter()
            .position(|&entry_index| &entries[entry_index].pick == pick)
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
        EntryConnection, EntryKind, MatchRank, PaletteEntry, Pick, filter_entries, match_name,
        select_after_refresh,
    };
    use crate::{
        commands::{Platform, Run},
        shell::tabs::TabTarget,
    };

    fn on(connection: &str, color: ColorPreset) -> Option<EntryConnection> {
        Some(EntryConnection {
            name: connection.into(),
            color,
            production: false,
        })
    }

    fn table_entry(connection: &str, schema: &str, name: &str) -> PaletteEntry {
        let id = ConnectionId::new(format!("c-{connection}"));
        PaletteEntry {
            name: name.into(),
            connection: on(connection, ColorPreset::Blue),
            pick: Pick::Open(
                EntryKind::Table,
                TabTarget::Table {
                    connection: id,
                    table: TableRef::new(schema, name),
                },
            ),
        }
    }

    fn redis_entry(connection: &str, database: u16, key: &str) -> PaletteEntry {
        let id = ConnectionId::new(format!("c-{connection}"));
        PaletteEntry {
            name: key.into(),
            connection: on(connection, ColorPreset::Red),
            pick: Pick::Open(
                EntryKind::RedisKey,
                TabTarget::RedisKey {
                    connection: id,
                    database,
                    key: RedisKey::from(key),
                },
            ),
        }
    }

    fn action_entry(run: Run, connection: Option<&str>) -> PaletteEntry {
        PaletteEntry {
            name: run.command().label.into(),
            connection: connection.and_then(|name| on(name, ColorPreset::Blue)),
            pick: Pick::Run(run),
        }
    }

    fn names(entries: &[PaletteEntry], query: &str) -> Vec<String> {
        filter_entries(entries, query)
            .into_iter()
            .map(|index| entries[index].name.clone())
            .collect()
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
        assert_eq!(
            entries[0].aria_label(Platform::Other),
            "users · primary · public"
        );
        assert_eq!(
            entries[1].aria_label(Platform::Other),
            "users · analytics · billing"
        );
        assert_eq!(
            entries[2].aria_label(Platform::Other),
            "users:count · cache · DB 2"
        );
    }

    #[test]
    fn select_after_refresh_preserves_selected_entry_by_identity() {
        let initial = [
            table_entry("pg", "public", "big_table"),
            table_entry("pg", "public", "type_matrix"),
        ];
        let chosen = initial[1].pick.clone();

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

    #[test]
    fn actions_and_tables_rank_by_the_same_matcher() {
        let entries = vec![
            action_entry(Run::NewQuery, Some("pg")),
            action_entry(Run::OpenSettings, None),
            action_entry(Run::NewConnection, None),
            table_entry("pg", "public", "news"),
            table_entry("pg", "public", "orders_new"),
        ];

        assert_eq!(
            names(&entries, ""),
            vec![
                "New query",
                "Open settings",
                "New connection",
                "news",
                "orders_new"
            ]
        );
        assert_eq!(
            names(&entries, "new"),
            vec!["news", "New query", "New connection", "orders_new"]
        );
        assert_eq!(names(&entries, "new query"), vec!["New query"]);
        assert_eq!(names(&entries, "settings"), vec!["Open settings"]);
        assert_eq!(names(&entries, "nwcn"), vec!["New connection"]);
    }

    #[test]
    fn action_rows_name_their_connection_and_keys() {
        let new_query = action_entry(Run::NewQuery, Some("Dev Postgres"));
        assert_eq!(new_query.row_id(), "quick-open-row:action:new-query");
        assert_eq!(new_query.icon(), "terminal");
        assert!(!new_query.uses_mono());
        assert_eq!(new_query.database(), None);
        assert_eq!(
            new_query.aria_label(Platform::Other),
            "New query · Dev Postgres · Ctrl N"
        );
        assert_eq!(
            new_query.aria_label(Platform::MacOs),
            "New query · Dev Postgres · Cmd N"
        );
        assert_eq!(
            action_entry(Run::OpenSettings, None).aria_label(Platform::Other),
            "Open settings · Ctrl ,"
        );
        assert_eq!(
            action_entry(Run::NewConnection, None).aria_label(Platform::Other),
            "New connection"
        );
        assert_eq!(
            action_entry(Run::NewConnection, None).keys(Platform::Other),
            None
        );
    }

    #[test]
    fn select_after_refresh_keeps_a_selected_action() {
        let before = [
            action_entry(Run::NewQuery, Some("pg")),
            action_entry(Run::OpenSettings, None),
        ];
        let chosen = before[1].pick.clone();
        let after = vec![
            action_entry(Run::NewQuery, Some("pg")),
            action_entry(Run::Disconnect, Some("pg")),
            action_entry(Run::OpenSettings, None),
            table_entry("pg", "public", "big_table"),
        ];
        let matches = filter_entries(&after, "");
        assert_eq!(
            select_after_refresh(&after, &matches, Some(&chosen)),
            Some(2)
        );
    }

    #[test]
    fn column_entries_stay_out_of_empty_query_and_match_by_name_or_table() {
        let column = PaletteEntry {
            name: "c_jsonb".into(),
            connection: Some(EntryConnection {
                name: "Dev Postgres".into(),
                color: ColorPreset::Teal,
                production: false,
            }),
            pick: Pick::OpenColumn {
                connection: ConnectionId::new("pg"),
                table: TableRef::new("public", "type_matrix"),
                column: "c_jsonb".into(),
            },
        };
        assert_eq!(column.icon(), "columns-3");
        assert_eq!(column.database().as_deref(), Some("public.type_matrix"));
        assert_eq!(
            column.row_id(),
            "quick-open-row:column:pg:public.type_matrix:c_jsonb"
        );
        assert_eq!(
            column.aria_label(Platform::Other),
            "c_jsonb · Dev Postgres · public.type_matrix"
        );

        let entries = vec![
            action_entry(Run::NewQuery, Some("Dev Postgres")),
            table_entry("pg", "public", "type_matrix"),
            table_entry("pg", "public", "big_table"),
            column,
            PaletteEntry {
                name: "c_bit".into(),
                connection: Some(EntryConnection {
                    name: "Dev Postgres".into(),
                    color: ColorPreset::Teal,
                    production: false,
                }),
                pick: Pick::OpenColumn {
                    connection: ConnectionId::new("pg"),
                    table: TableRef::new("public", "type_matrix"),
                    column: "c_bit".into(),
                },
            },
        ];
        // Empty query shows actions and tables, never flooding with columns.
        assert_eq!(filter_entries(&entries, ""), vec![0, 1, 2]);
        // Typing the column name finds the column.
        assert_eq!(filter_entries(&entries, "c_jsonb"), vec![3]);
        // Typing table.column also finds the column.
        assert_eq!(filter_entries(&entries, "type_matrix.c_jsonb"), vec![3]);
        // Searching a table name without a dot does not flood with its columns.
        assert_eq!(filter_entries(&entries, "matr"), vec![1]);
        // Within the same match tier (fuzzy), tables rank ahead of columns.
        assert_eq!(filter_entries(&entries, "bt"), vec![2, 4]);
    }
}
