//! Schema catalog loading and pure-Rust SQL autocompletion.

use std::{
    collections::{BTreeSet, HashSet},
    ops::Range,
};

use super::split::{
    clamp_char_boundary, current_segment_range, match_dollar_tag, prev_is_ident_char,
    scan_block_comment, scan_line_comment, scan_single_quoted,
};
use crate::sql::{ColumnInfo, Dialect, SqlDriver, SqlError, TableKind};

const MAX_COMPLETIONS: usize = 100;

/// One table or view in a [`SchemaCatalog`], along with its columns when
/// described.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogTable {
    pub schema: String,
    pub name: String,
    pub kind: TableKind,
    pub columns: Vec<ColumnInfo>,
}

/// Cached schemas, tables, and columns used to drive SQL completions without
/// hitting the server on every keystroke.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SchemaCatalog {
    pub schemas: Vec<String>,
    pub tables: Vec<CatalogTable>,
}

impl SchemaCatalog {
    /// Loads all visible schemas, tables, and columns from `driver`, prioritizing `"public"`.
    pub async fn load(driver: &dyn SqlDriver) -> Result<Self, SqlError> {
        Self::load_filtered(driver, None, Some("public")).await
    }

    /// Loads schemas filtered by `allowed` (when `Some`) and bulk-loads all
    /// their tables and columns, ordering `preferred` first.
    pub async fn load_filtered(
        driver: &dyn SqlDriver,
        allowed: Option<&BTreeSet<String>>,
        preferred: Option<&str>,
    ) -> Result<Self, SqlError> {
        let mut schemas = driver.schemas().await?;
        if let Some(allowed) = allowed {
            schemas.retain(|schema| allowed.contains(schema));
        }
        if let Some(pref) = preferred
            && let Some(pos) = schemas.iter().position(|schema| schema == pref)
            && pos > 0
        {
            let schema = schemas.remove(pos);
            schemas.insert(0, schema);
        }
        let tables = driver.catalog_tables(&schemas).await?;
        Ok(Self { schemas, tables })
    }

    /// Moves `schema` and its tables to the front while preserving relative order.
    pub fn prioritize_schema(&mut self, schema: &str) {
        if let Some(pos) = self.schemas.iter().position(|s| s == schema)
            && pos > 0
        {
            let focused = self.schemas.remove(pos);
            self.schemas.insert(0, focused);
        }
        let mut front = Vec::with_capacity(self.tables.len());
        let mut rest = Vec::new();
        for table in self.tables.drain(..) {
            if table.schema == schema {
                front.push(table);
            } else {
                rest.push(table);
            }
        }
        front.extend(rest);
        self.tables = front;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CandidateKind {
    Keyword,
    Schema,
    Table,
    Column,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionCandidate {
    pub kind: CandidateKind,
    pub label: String,
    pub insert_text: String,
    pub detail: String,
    pub filter_text: String,
    pub sort_priority: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionResult {
    pub replace_range: Range<usize>,
    pub items: Vec<CompletionCandidate>,
}

/// Computes SQL completion suggestions at `cursor_byte` using `catalog`.
pub fn suggest(
    sql: &str,
    cursor_byte: usize,
    dialect: Dialect,
    catalog: &SchemaCatalog,
) -> CompletionResult {
    let cursor = clamp_char_boundary(sql, cursor_byte);
    let seg_range = current_segment_range(sql, cursor, dialect);
    let seg_sql = &sql[seg_range.clone()];

    let (qualifier, prefix_start) =
        extract_qualifier_and_prefix(sql, seg_range.start, cursor, dialect);
    let replace_range = prefix_start..cursor;
    let prefix_lower = sql[replace_range.clone()].to_ascii_lowercase();

    let statement_tokens = tokenize_sql(seg_sql, dialect);
    let mentions = extract_table_mentions(&statement_tokens);

    let mut ranked: Vec<(u8, CompletionCandidate)> = Vec::new();
    let mut seen: HashSet<(CandidateKind, String)> = HashSet::new();

    match qualifier {
        Qualifier::SchemaTable { schema, table } => {
            for catalog_table in &catalog.tables {
                if catalog_table.schema.eq_ignore_ascii_case(&schema)
                    && catalog_table.name.eq_ignore_ascii_case(&table)
                {
                    push_table_columns(catalog_table, &prefix_lower, 0, &mut seen, &mut ranked);
                }
            }
        }
        Qualifier::Single(qual) => {
            let mut matched_tables = resolve_qualifier_tables(&qual, &mentions, catalog);
            if matched_tables.is_empty() {
                for (idx, table) in catalog.tables.iter().enumerate() {
                    if table.name.eq_ignore_ascii_case(&qual) {
                        matched_tables.push(idx);
                    }
                }
            }
            let has_table_matches = !matched_tables.is_empty();
            for idx in matched_tables {
                push_table_columns(
                    &catalog.tables[idx],
                    &prefix_lower,
                    0,
                    &mut seen,
                    &mut ranked,
                );
            }

            let schema_priority = if has_table_matches { 1 } else { 0 };
            for table in &catalog.tables {
                if table.schema.eq_ignore_ascii_case(&qual) {
                    push_table_candidate(
                        table,
                        &prefix_lower,
                        schema_priority,
                        &mut seen,
                        &mut ranked,
                    );
                }
            }
        }
        Qualifier::None => {
            let before_tokens = tokenize_sql(&sql[seg_range.start..prefix_start], dialect);
            if is_table_context(&before_tokens) {
                for table in &catalog.tables {
                    push_table_candidate(table, &prefix_lower, 0, &mut seen, &mut ranked);
                }
                for schema in &catalog.schemas {
                    push_schema_candidate(schema, &prefix_lower, 1, &mut seen, &mut ranked);
                }
                push_keywords(dialect, &prefix_lower, 3, &mut seen, &mut ranked);
            } else {
                let referenced: HashSet<usize> = resolve_all_mentions(&mentions, catalog);
                for (idx, table) in catalog.tables.iter().enumerate() {
                    if referenced.contains(&idx) {
                        push_table_columns(table, &prefix_lower, 0, &mut seen, &mut ranked);
                    }
                }
                for (idx, table) in catalog.tables.iter().enumerate() {
                    if !referenced.contains(&idx) {
                        push_table_columns(table, &prefix_lower, 1, &mut seen, &mut ranked);
                    }
                }
                for table in &catalog.tables {
                    push_table_candidate(table, &prefix_lower, 2, &mut seen, &mut ranked);
                }
                for schema in &catalog.schemas {
                    push_schema_candidate(schema, &prefix_lower, 3, &mut seen, &mut ranked);
                }
                push_keywords(dialect, &prefix_lower, 4, &mut seen, &mut ranked);
            }
        }
    }

    ranked.sort_by(|(rank_a, cand_a), (rank_b, cand_b)| {
        cand_a
            .sort_priority
            .cmp(&cand_b.sort_priority)
            .then_with(|| rank_a.cmp(rank_b))
            .then_with(|| cand_a.label.cmp(&cand_b.label))
    });
    ranked.truncate(MAX_COMPLETIONS);

    CompletionResult {
        replace_range,
        items: ranked.into_iter().map(|(_, item)| item).collect(),
    }
}

fn push_table_columns(
    table: &CatalogTable,
    prefix_lower: &str,
    sort_priority: u8,
    seen: &mut HashSet<(CandidateKind, String)>,
    out: &mut Vec<(u8, CompletionCandidate)>,
) {
    for col in &table.columns {
        let label = format!("{}.{}.{}", table.schema, table.name, col.column.name);
        let Some(rank) = match_rank(prefix_lower, &col.column.name, Some(&label)) else {
            continue;
        };
        if !seen.insert((CandidateKind::Column, label.clone())) {
            continue;
        }
        out.push((
            rank,
            CompletionCandidate {
                kind: CandidateKind::Column,
                label,
                insert_text: col.column.name.clone(),
                detail: format_column_detail(col),
                filter_text: col.column.name.clone(),
                sort_priority,
            },
        ));
    }
}

fn push_table_candidate(
    table: &CatalogTable,
    prefix_lower: &str,
    sort_priority: u8,
    seen: &mut HashSet<(CandidateKind, String)>,
    out: &mut Vec<(u8, CompletionCandidate)>,
) {
    let label = format!("{}.{}", table.schema, table.name);
    let Some(rank) = match_rank(prefix_lower, &table.name, Some(&label)) else {
        return;
    };
    if !seen.insert((CandidateKind::Table, label.clone())) {
        return;
    }
    out.push((
        rank,
        CompletionCandidate {
            kind: CandidateKind::Table,
            label,
            insert_text: table.name.clone(),
            detail: table_kind_detail(table.kind).to_owned(),
            filter_text: table.name.clone(),
            sort_priority,
        },
    ));
}

fn push_schema_candidate(
    schema: &str,
    prefix_lower: &str,
    sort_priority: u8,
    seen: &mut HashSet<(CandidateKind, String)>,
    out: &mut Vec<(u8, CompletionCandidate)>,
) {
    let Some(rank) = match_rank(prefix_lower, schema, None) else {
        return;
    };
    if !seen.insert((CandidateKind::Schema, schema.to_owned())) {
        return;
    }
    out.push((
        rank,
        CompletionCandidate {
            kind: CandidateKind::Schema,
            label: schema.to_owned(),
            insert_text: schema.to_owned(),
            detail: "schema".to_owned(),
            filter_text: schema.to_owned(),
            sort_priority,
        },
    ));
}

fn push_keywords(
    dialect: Dialect,
    prefix_lower: &str,
    sort_priority: u8,
    seen: &mut HashSet<(CandidateKind, String)>,
    out: &mut Vec<(u8, CompletionCandidate)>,
) {
    let extra = match dialect {
        Dialect::Postgres => POSTGRES_KEYWORDS,
        Dialect::MariaDb => MARIADB_KEYWORDS,
    };
    for &kw in COMMON_KEYWORDS.iter().chain(extra.iter()) {
        let Some(rank) = match_rank(prefix_lower, kw, None) else {
            continue;
        };
        if !seen.insert((CandidateKind::Keyword, kw.to_owned())) {
            continue;
        }
        out.push((
            rank,
            CompletionCandidate {
                kind: CandidateKind::Keyword,
                label: kw.to_owned(),
                insert_text: kw.to_owned(),
                detail: "keyword".to_owned(),
                filter_text: kw.to_owned(),
                sort_priority,
            },
        ));
    }
}

fn format_column_detail(col: &ColumnInfo) -> String {
    let nullability = if col.nullable { "nullable" } else { "not null" };
    let comment = col
        .comment
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty());
    match comment {
        Some(comment) => format!("{} · {nullability} · {comment}", col.column.db_type),
        None => format!("{} · {nullability}", col.column.db_type),
    }
}

fn table_kind_detail(kind: TableKind) -> &'static str {
    match kind {
        TableKind::Table => "table",
        TableKind::View => "view",
        TableKind::MaterializedView => "materialized view",
        TableKind::ForeignTable => "foreign table",
    }
}

fn match_rank(prefix_lower: &str, primary: &str, secondary: Option<&str>) -> Option<u8> {
    if prefix_lower.is_empty() {
        return Some(0);
    }
    let primary_lower = primary.to_ascii_lowercase();
    if primary_lower.starts_with(prefix_lower) {
        return Some(0);
    }
    let secondary_lower = secondary.map(str::to_ascii_lowercase);
    if secondary_lower
        .as_deref()
        .is_some_and(|s| s.starts_with(prefix_lower))
    {
        return Some(1);
    }
    if primary_lower.contains(prefix_lower) {
        return Some(2);
    }
    if secondary_lower
        .as_deref()
        .is_some_and(|s| s.contains(prefix_lower))
    {
        return Some(3);
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
enum Qualifier {
    None,
    Single(String),
    SchemaTable { schema: String, table: String },
}

fn extract_qualifier_and_prefix(
    sql: &str,
    seg_start: usize,
    cursor: usize,
    dialect: Dialect,
) -> (Qualifier, usize) {
    let mut prefix_start = cursor;
    for (rel_idx, ch) in sql[seg_start..cursor].char_indices().rev() {
        if is_ident_char(ch) {
            prefix_start = seg_start + rel_idx;
        } else {
            break;
        }
    }

    if prefix_start > seg_start && sql.as_bytes()[prefix_start - 1] == b'.' {
        let dot1 = prefix_start - 1;
        if let Some((qual1, qual1_start)) = read_ident_before(sql, seg_start, dot1, dialect) {
            if qual1_start > seg_start && sql.as_bytes()[qual1_start - 1] == b'.' {
                let dot0 = qual1_start - 1;
                if let Some((qual0, _)) = read_ident_before(sql, seg_start, dot0, dialect) {
                    return (
                        Qualifier::SchemaTable {
                            schema: qual0,
                            table: qual1,
                        },
                        prefix_start,
                    );
                }
            }
            return (Qualifier::Single(qual1), prefix_start);
        }
    }

    (Qualifier::None, prefix_start)
}

fn read_ident_before(
    sql: &str,
    seg_start: usize,
    end: usize,
    dialect: Dialect,
) -> Option<(String, usize)> {
    if end <= seg_start {
        return None;
    }
    let last_byte = sql.as_bytes()[end - 1];
    if last_byte == b'"' || (dialect == Dialect::MariaDb && last_byte == b'`') {
        let quote = last_byte;
        let bytes = sql.as_bytes();
        let mut i = end - 1;
        let mut content_rev = Vec::new();
        while i > seg_start {
            i -= 1;
            if bytes[i] == quote {
                if i > seg_start && bytes[i - 1] == quote {
                    content_rev.push(quote);
                    i -= 1;
                } else {
                    content_rev.reverse();
                    let ident = String::from_utf8(content_rev).ok()?;
                    return Some((ident, i));
                }
            } else {
                content_rev.push(bytes[i]);
            }
        }
        return None;
    }

    let mut start = end;
    for (rel_idx, ch) in sql[seg_start..end].char_indices().rev() {
        if is_ident_char(ch) {
            start = seg_start + rel_idx;
        } else {
            break;
        }
    }
    if start == end {
        return None;
    }
    let raw = &sql[start..end];
    if raw.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    Some((raw.to_owned(), start))
}

fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '$'
}

#[derive(Debug, PartialEq, Eq)]
enum SqlToken {
    Word(String),
    Quoted(String),
    Dot,
    Comma,
    LParen,
    RParen,
    Other,
}

fn tokenize_sql(sql: &str, dialect: Dialect) -> Vec<SqlToken> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];

        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i = scan_line_comment(sql, i + 2);
            continue;
        }

        if dialect == Dialect::MariaDb && b == b'#' {
            i = scan_line_comment(sql, i + 1);
            continue;
        }

        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = scan_block_comment(sql, i, dialect == Dialect::Postgres);
            continue;
        }

        if b == b'\'' {
            i = scan_single_quoted(sql, i, dialect == Dialect::MariaDb);
            tokens.push(SqlToken::Other);
            continue;
        }

        if dialect == Dialect::Postgres
            && matches!(b, b'E' | b'e')
            && bytes.get(i + 1) == Some(&b'\'')
            && !prev_is_ident_char(sql, i)
        {
            i = scan_single_quoted(sql, i + 1, true);
            tokens.push(SqlToken::Other);
            continue;
        }

        if dialect == Dialect::Postgres
            && b == b'$'
            && !prev_is_ident_char(sql, i)
            && let Some(tag) = match_dollar_tag(sql, i)
        {
            let body_start = i + tag.len();
            i = match sql[body_start..].find(tag) {
                Some(rel) => body_start + rel + tag.len(),
                None => sql.len(),
            };
            tokens.push(SqlToken::Other);
            continue;
        }

        if b == b'"' || (dialect == Dialect::MariaDb && b == b'`') {
            let quote = b;
            i += 1;
            let mut ident = String::new();
            while i < bytes.len() {
                if bytes[i] == quote {
                    i += 1;
                    if bytes.get(i) == Some(&quote) {
                        ident.push(quote as char);
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    let ch = sql[i..].chars().next().unwrap();
                    ident.push(ch);
                    i += ch.len_utf8();
                }
            }
            tokens.push(SqlToken::Quoted(ident));
            continue;
        }

        match b {
            b'.' => {
                tokens.push(SqlToken::Dot);
                i += 1;
                continue;
            }
            b',' => {
                tokens.push(SqlToken::Comma);
                i += 1;
                continue;
            }
            b'(' => {
                tokens.push(SqlToken::LParen);
                i += 1;
                continue;
            }
            b')' => {
                tokens.push(SqlToken::RParen);
                i += 1;
                continue;
            }
            _ => {}
        }

        let ch = sql[i..].chars().next().unwrap();
        if ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }

        if is_ident_char(ch) {
            let start = i;
            i += ch.len_utf8();
            while i < bytes.len() {
                let next_ch = sql[i..].chars().next().unwrap();
                if is_ident_char(next_ch) {
                    i += next_ch.len_utf8();
                } else {
                    break;
                }
            }
            tokens.push(SqlToken::Word(sql[start..i].to_owned()));
            continue;
        }

        tokens.push(SqlToken::Other);
        i += ch.len_utf8();
    }

    tokens
}

#[derive(Debug, PartialEq, Eq)]
struct TableMention {
    schema: Option<String>,
    table: String,
    alias: Option<String>,
}

fn extract_table_mentions(tokens: &[SqlToken]) -> Vec<TableMention> {
    let mut mentions = Vec::new();
    let mut i = 0;

    while i < tokens.len() {
        let Some(keyword) = as_word(&tokens[i]) else {
            i += 1;
            continue;
        };
        let is_from = keyword.eq_ignore_ascii_case("FROM");
        let is_ref_introducer = is_from
            || keyword.eq_ignore_ascii_case("JOIN")
            || keyword.eq_ignore_ascii_case("UPDATE")
            || keyword.eq_ignore_ascii_case("INTO");
        if !is_ref_introducer {
            i += 1;
            continue;
        }
        i += 1;

        loop {
            if tokens.get(i).and_then(as_word).is_some_and(|w| {
                w.eq_ignore_ascii_case("ONLY") || w.eq_ignore_ascii_case("LATERAL")
            }) {
                i += 1;
            }

            let Some(first) = ident_name(tokens.get(i)) else {
                break;
            };
            if matches!(tokens.get(i), Some(SqlToken::Word(w)) if is_clause_keyword(w)) {
                break;
            }
            i += 1;

            let (schema, table) = if matches!(tokens.get(i), Some(SqlToken::Dot))
                && let Some(second) = ident_name(tokens.get(i + 1))
            {
                i += 2;
                (Some(first.to_owned()), second.to_owned())
            } else {
                (None, first.to_owned())
            };

            let mut alias = None;
            if tokens
                .get(i)
                .and_then(as_word)
                .is_some_and(|w| w.eq_ignore_ascii_case("AS"))
            {
                if let Some(a) = ident_name(tokens.get(i + 1)) {
                    alias = Some(a.to_owned());
                    i += 2;
                }
            } else if let Some(SqlToken::Quoted(a)) = tokens.get(i) {
                alias = Some(a.clone());
                i += 1;
            } else if let Some(SqlToken::Word(a)) = tokens.get(i)
                && !is_clause_keyword(a)
            {
                alias = Some(a.clone());
                i += 1;
            }

            mentions.push(TableMention {
                schema,
                table,
                alias,
            });

            if is_from && matches!(tokens.get(i), Some(SqlToken::Comma)) {
                i += 1;
                continue;
            }
            break;
        }
    }

    mentions
}

fn resolve_qualifier_tables(
    qual: &str,
    mentions: &[TableMention],
    catalog: &SchemaCatalog,
) -> Vec<usize> {
    let mut indices = Vec::new();
    for mention in mentions {
        let matches_alias = mention
            .alias
            .as_deref()
            .is_some_and(|alias| alias.eq_ignore_ascii_case(qual));
        let matches_table = mention.table.eq_ignore_ascii_case(qual);
        if !matches_alias && !matches_table {
            continue;
        }
        for idx in resolve_mention(mention, catalog) {
            if !indices.contains(&idx) {
                indices.push(idx);
            }
        }
    }
    indices
}

fn resolve_all_mentions(mentions: &[TableMention], catalog: &SchemaCatalog) -> HashSet<usize> {
    let mut set = HashSet::new();
    for mention in mentions {
        set.extend(resolve_mention(mention, catalog));
    }
    set
}

fn resolve_mention(mention: &TableMention, catalog: &SchemaCatalog) -> Vec<usize> {
    catalog
        .tables
        .iter()
        .enumerate()
        .filter(|(_, table)| {
            table.name.eq_ignore_ascii_case(&mention.table)
                && mention
                    .schema
                    .as_deref()
                    .is_none_or(|schema| table.schema.eq_ignore_ascii_case(schema))
        })
        .map(|(idx, _)| idx)
        .collect()
}

fn is_table_context(before_tokens: &[SqlToken]) -> bool {
    let Some(last) = before_tokens.last() else {
        return false;
    };
    if let SqlToken::Word(word) = last {
        if is_table_keyword(word) {
            return true;
        }
        if word.eq_ignore_ascii_case("ONLY")
            && before_tokens.len() >= 2
            && let SqlToken::Word(prev) = &before_tokens[before_tokens.len() - 2]
        {
            return prev.eq_ignore_ascii_case("FROM") || prev.eq_ignore_ascii_case("UPDATE");
        }
        return false;
    }
    if matches!(last, SqlToken::Comma) {
        let mut depth = 0usize;
        for token in before_tokens[..before_tokens.len() - 1].iter().rev() {
            match token {
                SqlToken::RParen => depth += 1,
                SqlToken::LParen => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                SqlToken::Word(word) if depth == 0 && is_major_clause_keyword(word) => {
                    return word.eq_ignore_ascii_case("FROM");
                }
                _ => {}
            }
        }
    }
    false
}

fn as_word(token: &SqlToken) -> Option<&str> {
    match token {
        SqlToken::Word(word) => Some(word.as_str()),
        _ => None,
    }
}

fn ident_name(token: Option<&SqlToken>) -> Option<&str> {
    match token? {
        SqlToken::Word(name) | SqlToken::Quoted(name) => Some(name.as_str()),
        _ => None,
    }
}

fn is_table_keyword(word: &str) -> bool {
    const TABLE_KEYWORDS: &[&str] = &["FROM", "JOIN", "UPDATE", "INTO", "TABLE", "DESCRIBE"];
    TABLE_KEYWORDS
        .iter()
        .any(|kw| word.eq_ignore_ascii_case(kw))
}

fn is_major_clause_keyword(word: &str) -> bool {
    const CLAUSES: &[&str] = &[
        "SELECT",
        "FROM",
        "WHERE",
        "GROUP",
        "ORDER",
        "HAVING",
        "SET",
        "JOIN",
        "UPDATE",
        "INTO",
        "VALUES",
        "RETURNING",
    ];
    CLAUSES.iter().any(|kw| word.eq_ignore_ascii_case(kw))
}

fn is_clause_keyword(word: &str) -> bool {
    const NON_ALIAS_KEYWORDS: &[&str] = &[
        "WHERE",
        "JOIN",
        "INNER",
        "LEFT",
        "RIGHT",
        "FULL",
        "CROSS",
        "NATURAL",
        "OUTER",
        "ON",
        "USING",
        "SET",
        "VALUES",
        "SELECT",
        "GROUP",
        "ORDER",
        "HAVING",
        "LIMIT",
        "OFFSET",
        "FETCH",
        "UNION",
        "INTERSECT",
        "EXCEPT",
        "RETURNING",
        "WINDOW",
        "FOR",
        "INTO",
        "FROM",
        "UPDATE",
        "DELETE",
        "INSERT",
        "AS",
        "AND",
        "OR",
        "WHEN",
        "THEN",
        "ELSE",
        "END",
        "CASE",
        "DEFAULT",
    ];
    NON_ALIAS_KEYWORDS
        .iter()
        .any(|kw| word.eq_ignore_ascii_case(kw))
}

const COMMON_KEYWORDS: &[&str] = &[
    "ALL",
    "ALTER",
    "ANALYZE",
    "AND",
    "AS",
    "ASC",
    "AVG",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COALESCE",
    "COMMIT",
    "CONSTRAINT",
    "COUNT",
    "CREATE",
    "CROSS",
    "DATABASE",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FOREIGN",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MAX",
    "MIN",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "PRIMARY",
    "RECURSIVE",
    "REFERENCES",
    "RIGHT",
    "ROLLBACK",
    "SCHEMA",
    "SELECT",
    "SET",
    "SUM",
    "TABLE",
    "THEN",
    "TRUE",
    "TRUNCATE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WITH",
];

const POSTGRES_KEYWORDS: &[&str] = &[
    "ARRAY",
    "BIGSERIAL",
    "CONFLICT",
    "DO",
    "FIRST",
    "ILIKE",
    "JSONB",
    "LAST",
    "LATERAL",
    "MATERIALIZED",
    "NOTHING",
    "NULLS",
    "RETURNING",
    "SERIAL",
    "TEMP",
];

const MARIADB_KEYWORDS: &[&str] = &[
    "AUTO_INCREMENT",
    "CHARSET",
    "COLLATE",
    "DESCRIBE",
    "DUPLICATE",
    "ENGINE",
    "FORCE",
    "IGNORE",
    "REGEXP",
    "REPLACE",
    "RLIKE",
    "SHOW",
    "STRAIGHT_JOIN",
    "TEMPORARY",
    "UNSIGNED",
    "USE",
];

#[cfg(test)]
mod tests {
    use async_trait::async_trait;

    use super::*;
    use crate::{
        model::{Column, ColumnKind, Filter, ResultSet},
        sql::{Browse, Outcome, Statement, TableDetails, TableInfo, TableRef},
    };

    fn column_info(name: &str, db_type: &str, nullable: bool, comment: Option<&str>) -> ColumnInfo {
        ColumnInfo {
            column: Column {
                name: name.into(),
                db_type: db_type.into(),
                kind: ColumnKind::Text,
            },
            nullable,
            default: None,
            comment: comment.map(str::to_owned),
        }
    }

    fn sample_catalog() -> SchemaCatalog {
        SchemaCatalog {
            schemas: vec!["public".into(), "analytics".into()],
            tables: vec![
                CatalogTable {
                    schema: "public".into(),
                    name: "users".into(),
                    kind: TableKind::Table,
                    columns: vec![
                        column_info("id", "integer", false, Some("Primary key")),
                        column_info("email", "text", false, None),
                        column_info("bio", "text", true, Some("   ")),
                    ],
                },
                CatalogTable {
                    schema: "public".into(),
                    name: "active_users".into(),
                    kind: TableKind::View,
                    columns: vec![column_info("email", "text", true, None)],
                },
                CatalogTable {
                    schema: "analytics".into(),
                    name: "orders".into(),
                    kind: TableKind::Table,
                    columns: vec![
                        column_info("order_id", "bigint", false, None),
                        column_info("user_id", "integer", false, Some("Owner")),
                        column_info("total_cents", "bigint", true, None),
                    ],
                },
            ],
        }
    }

    #[test]
    fn column_candidates_follow_ui_spec_label_detail_and_filter() {
        let catalog = sample_catalog();
        let sql = "SELECT u. FROM public.users u";
        let cursor = sql.find("u.").unwrap() + 2;
        let res = suggest(sql, cursor, Dialect::Postgres, &catalog);
        assert_eq!(res.replace_range, cursor..cursor);

        let by_name = |name: &str| {
            res.items
                .iter()
                .find(|c| c.insert_text == name)
                .unwrap_or_else(|| panic!("missing column {name}: {:?}", res.items))
        };

        let id = by_name("id");
        assert_eq!(id.kind, CandidateKind::Column);
        assert_eq!(id.label, "public.users.id");
        assert_eq!(id.insert_text, "id");
        assert_eq!(id.filter_text, "id");
        assert_eq!(id.detail, "integer · not null · Primary key");

        let email = by_name("email");
        assert_eq!(email.label, "public.users.email");
        assert_eq!(email.detail, "text · not null");

        let bio = by_name("bio");
        assert_eq!(bio.label, "public.users.bio");
        assert_eq!(bio.detail, "text · nullable");
    }

    #[test]
    fn resolves_aliases_schema_table_and_schema_qualifiers() {
        let catalog = sample_catalog();

        let sql = "SELECT * FROM analytics.orders AS o JOIN public.users u ON u.id = o.us";
        let cursor = sql.len();
        let res = suggest(sql, cursor, Dialect::Postgres, &catalog);
        assert_eq!(&sql[res.replace_range.clone()], "us");
        assert_eq!(res.items.len(), 1);
        assert_eq!(res.items[0].label, "analytics.orders.user_id");
        assert_eq!(res.items[0].insert_text, "user_id");

        let sql = "SELECT analytics.orders.tot";
        let res = suggest(sql, sql.len(), Dialect::Postgres, &catalog);
        assert_eq!(&sql[res.replace_range.clone()], "tot");
        assert_eq!(res.items.len(), 1);
        assert_eq!(res.items[0].label, "analytics.orders.total_cents");
        assert_eq!(res.items[0].insert_text, "total_cents");

        let sql = "SELECT * FROM public.";
        let res = suggest(sql, sql.len(), Dialect::Postgres, &catalog);
        assert_eq!(res.replace_range, sql.len()..sql.len());
        let labels: Vec<_> = res
            .items
            .iter()
            .map(|c| {
                (
                    c.kind,
                    c.label.as_str(),
                    c.insert_text.as_str(),
                    c.detail.as_str(),
                )
            })
            .collect();
        assert_eq!(
            labels,
            [
                (
                    CandidateKind::Table,
                    "public.active_users",
                    "active_users",
                    "view"
                ),
                (CandidateKind::Table, "public.users", "users", "table"),
            ]
        );
    }

    #[test]
    fn table_context_prioritizes_tables_and_schemas_over_keywords() {
        let catalog = sample_catalog();
        let sql = "SELECT * FROM ";
        let res = suggest(sql, sql.len(), Dialect::Postgres, &catalog);
        assert!(!res.items.is_empty());
        assert_eq!(res.items[0].kind, CandidateKind::Table);
        assert_eq!(res.items[0].sort_priority, 0);

        let schema_pos = res
            .items
            .iter()
            .position(|c| c.kind == CandidateKind::Schema)
            .unwrap();
        let kw_pos = res
            .items
            .iter()
            .position(|c| c.kind == CandidateKind::Keyword)
            .unwrap();
        assert!(schema_pos < kw_pos);
        assert!(res.items.iter().all(|c| c.kind != CandidateKind::Column));

        let sql = "SELECT * FROM us";
        let res = suggest(sql, sql.len(), Dialect::Postgres, &catalog);
        assert_eq!(&sql[res.replace_range.clone()], "us");
        assert_eq!(res.items[0].label, "public.users");
        assert_eq!(res.items[0].insert_text, "users");
        assert_eq!(res.items[0].sort_priority, 0);
    }

    #[test]
    fn prioritizes_referenced_table_columns_and_matches_full_column_label() {
        let catalog = sample_catalog();
        let sql = "SELECT * FROM analytics.orders WHERE ";
        let res = suggest(sql, sql.len(), Dialect::Postgres, &catalog);
        let top_three: Vec<_> = res
            .items
            .iter()
            .take(3)
            .map(|c| (c.label.as_str(), c.sort_priority))
            .collect();
        assert_eq!(
            top_three,
            [
                ("analytics.orders.order_id", 0),
                ("analytics.orders.total_cents", 0),
                ("analytics.orders.user_id", 0),
            ]
        );

        let sql = "SELECT USERS";
        let res = suggest(sql, sql.len(), Dialect::Postgres, &catalog);
        assert!(
            res.items
                .iter()
                .any(|c| c.kind == CandidateKind::Column && c.label == "public.users.email"),
            "expected column matched via schema.table.column: {:?}",
            res.items
        );
    }

    #[test]
    fn includes_dialect_specific_keywords_and_isolates_statements() {
        let catalog = sample_catalog();

        let pg = suggest("SELECT 1 IL", 11, Dialect::Postgres, &catalog);
        assert!(pg.items.iter().any(|c| c.label == "ILIKE"));
        let pg_ret = suggest("DELETE FROM users RET", 21, Dialect::Postgres, &catalog);
        assert!(pg_ret.items.iter().any(|c| c.label == "RETURNING"));
        let pg_lat = suggest("SELECT * FROM LAT", 17, Dialect::Postgres, &catalog);
        assert!(pg_lat.items.iter().any(|c| c.label == "LATERAL"));

        let maria = suggest("SHOW", 4, Dialect::MariaDb, &catalog);
        assert!(maria.items.iter().any(|c| c.label == "SHOW"));
        let maria_auto = suggest(
            "CREATE TABLE t (id INT AUTO_",
            28,
            Dialect::MariaDb,
            &catalog,
        );
        assert!(maria_auto.items.iter().any(|c| c.label == "AUTO_INCREMENT"));
        let maria_desc = suggest("DESC", 4, Dialect::MariaDb, &catalog);
        assert!(maria_desc.items.iter().any(|c| c.label == "DESCRIBE"));

        let multi = "SELECT * FROM public.users u; SELECT u.";
        let res = suggest(multi, multi.len(), Dialect::Postgres, &catalog);
        assert!(
            res.items.is_empty(),
            "alias leaked across semicolon: {:?}",
            res.items
        );
    }

    #[test]
    fn ranks_prefix_before_substring_supports_update_and_caps_at_100() {
        let catalog = sample_catalog();

        let sql = "UPDATE public.users u SET u.em";
        let res = suggest(sql, sql.len(), Dialect::Postgres, &catalog);
        assert_eq!(&sql[res.replace_range.clone()], "em");
        assert_eq!(res.items.len(), 1);
        assert_eq!(res.items[0].label, "public.users.email");

        let sql =
            "SELECT * FROM public.users u JOIN analytics.orders o ON u.id = o.user_id WHERE id";
        let res = suggest(sql, sql.len(), Dialect::Postgres, &catalog);
        assert_eq!(res.items[0].label, "public.users.id");
        assert_eq!(res.items[1].label, "analytics.orders.order_id");
        assert_eq!(res.items[2].label, "analytics.orders.user_id");

        let big_catalog = SchemaCatalog {
            schemas: vec!["public".into()],
            tables: vec![CatalogTable {
                schema: "public".into(),
                name: "wide".into(),
                kind: TableKind::Table,
                columns: (0..150)
                    .map(|i| column_info(&format!("col_{i:03}"), "text", true, None))
                    .collect(),
            }],
        };
        let res = suggest("SELECT ", 7, Dialect::Postgres, &big_catalog);
        assert_eq!(res.items.len(), MAX_COMPLETIONS);
    }

    struct MockDriver {
        schemas: Vec<String>,
        tables_per_schema: usize,
    }

    #[async_trait]
    impl SqlDriver for MockDriver {
        fn dialect(&self) -> Dialect {
            Dialect::Postgres
        }
        async fn schemas(&self) -> Result<Vec<String>, SqlError> {
            Ok(self.schemas.clone())
        }
        async fn tables(&self, schema: &str) -> Result<Vec<TableInfo>, SqlError> {
            Ok((0..self.tables_per_schema)
                .map(|i| TableInfo {
                    name: format!("{schema}_t{i:03}"),
                    kind: TableKind::Table,
                })
                .collect())
        }
        async fn describe(&self, table: &TableRef) -> Result<TableDetails, SqlError> {
            Ok(TableDetails {
                columns: vec![column_info(
                    &format!("{}_id", table.name),
                    "integer",
                    false,
                    None,
                )],
                primary_key: Vec::new(),
                foreign_keys: Vec::new(),
                indexes: Vec::new(),
                estimated_rows: None,
            })
        }
        async fn execute(&self, _: &str) -> Result<Vec<Outcome>, SqlError> {
            unimplemented!()
        }
        async fn browse(&self, _: &Browse) -> Result<ResultSet, SqlError> {
            unimplemented!()
        }
        async fn count(&self, _: &TableRef, _: Option<&Filter>) -> Result<u64, SqlError> {
            unimplemented!()
        }
        async fn estimate(&self, _: &TableRef, _: Option<&Filter>) -> Result<u64, SqlError> {
            unimplemented!()
        }
        async fn apply(&self, _: &[Statement]) -> Result<Vec<u64>, SqlError> {
            unimplemented!()
        }
        async fn cancel(&self) -> Result<(), SqlError> {
            unimplemented!()
        }
    }

    #[tokio::test]
    async fn catalog_load_prioritizes_public_and_describes_all_tables() {
        let driver = MockDriver {
            schemas: vec!["analytics".into(), "public".into(), "zz_archive".into()],
            tables_per_schema: 100,
        };
        let catalog = SchemaCatalog::load(&driver).await.unwrap();
        assert_eq!(catalog.schemas, ["public", "analytics", "zz_archive"]);
        assert_eq!(catalog.tables.len(), 300);
        assert!(catalog.tables.iter().all(|t| !t.columns.is_empty()));
    }

    #[tokio::test]
    async fn catalog_load_filtered_excludes_hidden_schemas_and_prioritizes_preferred() {
        let driver = MockDriver {
            schemas: vec!["alpha".into(), "beta".into(), "hidden".into()],
            tables_per_schema: 2,
        };
        let allowed = BTreeSet::from(["alpha".to_owned(), "beta".to_owned()]);
        let catalog = SchemaCatalog::load_filtered(&driver, Some(&allowed), Some("beta"))
            .await
            .unwrap();
        assert_eq!(catalog.schemas, ["beta", "alpha"]);
        assert!(catalog.tables.iter().all(|t| t.schema != "hidden"));
        assert!(catalog.tables[..2].iter().all(|t| t.schema == "beta"));
        assert!(catalog.tables[2..].iter().all(|t| t.schema == "alpha"));
    }

    #[tokio::test]
    async fn prioritize_schema_moves_focused_schema_and_tables_first() {
        let driver = MockDriver {
            schemas: vec!["alpha".into(), "beta".into(), "gamma".into()],
            tables_per_schema: 2,
        };
        let mut catalog = SchemaCatalog::load_filtered(&driver, None, Some("alpha"))
            .await
            .unwrap();
        assert_eq!(catalog.schemas, ["alpha", "beta", "gamma"]);
        catalog.prioritize_schema("gamma");
        assert_eq!(catalog.schemas, ["gamma", "alpha", "beta"]);
        assert!(catalog.tables[..2].iter().all(|t| t.schema == "gamma"));
        assert!(catalog.tables[2..4].iter().all(|t| t.schema == "alpha"));
        assert!(catalog.tables[4..6].iter().all(|t| t.schema == "beta"));
    }
}
