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
    /// What a foreign key can point at.
    pub keys: Vec<CatalogKey>,
}

/// A `PRIMARY KEY` or `UNIQUE` key of a [`CatalogTable`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogKey {
    /// In key order.
    pub columns: Vec<String>,
    pub primary: bool,
}

/// Cached schemas, tables, and columns used to drive SQL completions without
/// hitting the server on every keystroke.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SchemaCatalog {
    pub schemas: Vec<String>,
    pub tables: Vec<CatalogTable>,
    /// The database (MariaDB) or schema (Postgres) unqualified names resolve
    /// in. Table completions from it insert the bare name; tables from any
    /// other schema, or every table when this is `None`, insert
    /// `schema.table`.
    pub focused_schema: Option<String>,
}

impl SchemaCatalog {
    /// Loads all visible schemas, tables, and columns from `driver`, prioritizing `"public"`.
    pub async fn load(driver: &dyn SqlDriver) -> Result<Self, SqlError> {
        Self::load_filtered(driver, None, Some("public")).await
    }

    /// Loads schemas filtered by `allowed` (when `Some`) and bulk-loads all
    /// their tables and columns, ordering `preferred` first and focusing it
    /// (see [`Self::focused_schema`]).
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
        Ok(Self {
            schemas,
            tables,
            focused_schema: preferred.map(str::to_owned),
        })
    }

    /// Marks `schema` as the focused schema and moves it and its tables to
    /// the front while preserving relative order.
    pub fn focus_schema(&mut self, schema: &str) {
        self.focused_schema = Some(schema.to_owned());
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
///
/// Suggestions follow the clause the cursor is in: statement-starting
/// keywords on an empty statement, tables after `FROM` or `JOIN`, columns
/// where an expression is expected, and the keywords that can follow a
/// finished table reference or expression.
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

    let mut out = Candidates {
        dialect,
        catalog,
        prefix_lower: &prefix_lower,
        ranked: Vec::new(),
        seen: HashSet::new(),
    };

    match qualifier {
        Qualifier::SchemaTable { schema, table } => {
            for catalog_table in &catalog.tables {
                if catalog_table.schema.eq_ignore_ascii_case(&schema)
                    && catalog_table.name.eq_ignore_ascii_case(&table)
                {
                    out.table_columns(catalog_table, 0);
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
                out.table_columns(&catalog.tables[idx], 0);
            }

            let schema_priority = if has_table_matches { 1 } else { 0 };
            for table in &catalog.tables {
                if table.schema.eq_ignore_ascii_case(&qual) {
                    // The schema is already typed, so insert the bare name.
                    out.table(table, schema_priority, false);
                }
            }
        }
        Qualifier::None => {
            let before_tokens = tokenize_sql(&sql[seg_range.start..prefix_start], dialect);
            let referenced = resolve_all_mentions(&mentions, catalog);
            complete_unqualified(&before_tokens, &referenced, &mut out);
        }
    }

    let Candidates { mut ranked, .. } = out;
    // A name that starts with what was typed beats one that only contains it,
    // whatever its kind; within that, the clause's priority decides. Keywords
    // keep the order they were pushed in (the sort is stable), which puts the
    // likeliest first; names sort by label.
    ranked.sort_by(|(rank_a, cand_a), (rank_b, cand_b)| {
        let is_name = |c: &CompletionCandidate| c.kind != CandidateKind::Keyword;
        (*rank_a > 0)
            .cmp(&(*rank_b > 0))
            .then_with(|| cand_a.sort_priority.cmp(&cand_b.sort_priority))
            .then_with(|| rank_a.cmp(rank_b))
            .then_with(|| is_name(cand_a).cmp(&is_name(cand_b)))
            .then_with(|| {
                if is_name(cand_a) {
                    cand_a.label.cmp(&cand_b.label)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
    });
    ranked.truncate(MAX_COMPLETIONS);

    CompletionResult {
        replace_range,
        items: ranked.into_iter().map(|(_, item)| item).collect(),
    }
}

/// Fills `out` for a cursor that follows no `qualifier.`, by the clause the
/// tokens before the cursor put it in.
fn complete_unqualified(before: &[SqlToken], referenced: &HashSet<usize>, out: &mut Candidates) {
    let dialect = out.dialect;
    let catalog = out.catalog;
    if let Some(next) = before.last().and_then(as_word).map(follow_up_keywords) {
        out.keyword_list(next, 0);
    }
    match classify(before) {
        Clause::StatementStart => {
            out.keyword_list(STATEMENT_STARTERS, 0);
            out.keyword_list(dialect_starters(dialect), 0);
        }
        Clause::Subquery => {
            out.keyword_list(&["SELECT", "WITH", "VALUES"], 0);
            out.expression_operands(referenced, Section::Where);
        }
        Clause::Schema => {
            for schema in &catalog.schemas {
                out.schema(schema, 0);
            }
        }
        Clause::TableRef => {
            for table in &catalog.tables {
                out.table(table, 0, true);
            }
            for schema in &catalog.schemas {
                out.schema(schema, 1);
            }
            out.all_keywords(3);
        }
        Clause::AfterTableRef(keyword) => {
            out.keyword_list(&after_table_keywords(keyword, dialect), 0);
            out.all_keywords(3);
        }
        Clause::InsertColumns(mention) => {
            for idx in resolve_mention(&mention, catalog) {
                out.table_columns(&catalog.tables[idx], 0);
            }
        }
        Clause::Operand(section) => out.expression_operands(referenced, section),
        Clause::AfterOperand(section) => {
            out.keyword_list(&after_operand_keywords(section, dialect), 0);
            out.all_keywords(3);
            out.columns(referenced, 4, 4);
        }
        Clause::Alias => {}
        Clause::Keywords => out.all_keywords(3),
        Clause::Unknown => {
            out.columns(referenced, 0, 1);
            for table in &catalog.tables {
                out.table(table, 2, true);
            }
            for schema in &catalog.schemas {
                out.schema(schema, 3);
            }
            out.all_keywords(4);
        }
    }
}

/// Collects ranked candidates, each label once, keeping the first (highest
/// priority) push of a label.
struct Candidates<'a> {
    dialect: Dialect,
    catalog: &'a SchemaCatalog,
    prefix_lower: &'a str,
    ranked: Vec<(u8, CompletionCandidate)>,
    seen: HashSet<(CandidateKind, String)>,
}

impl Candidates<'_> {
    fn push(&mut self, rank: u8, candidate: CompletionCandidate) {
        if self.seen.insert((candidate.kind, candidate.label.clone())) {
            self.ranked.push((rank, candidate));
        }
    }

    /// Columns of referenced tables at `referenced_priority`, then every
    /// other column at `other_priority`.
    fn columns(
        &mut self,
        referenced: &HashSet<usize>,
        referenced_priority: u8,
        other_priority: u8,
    ) {
        let catalog = self.catalog;
        for (idx, table) in catalog.tables.iter().enumerate() {
            if referenced.contains(&idx) {
                self.table_columns(table, referenced_priority);
            }
        }
        for (idx, table) in catalog.tables.iter().enumerate() {
            if !referenced.contains(&idx) {
                self.table_columns(table, other_priority);
            }
        }
    }

    /// Where an expression is expected: columns of the tables the statement
    /// names first, then the clause's own keywords, then everything else.
    fn expression_operands(&mut self, referenced: &HashSet<usize>, section: Section) {
        let catalog = self.catalog;
        let has_referenced = !referenced.is_empty();
        for (idx, table) in catalog.tables.iter().enumerate() {
            if referenced.contains(&idx) {
                self.table_columns(table, 0);
            }
        }
        self.keyword_list(operand_keywords(section), 1);
        // With no table named yet (a select list before FROM), every column
        // is a fair guess; once tables are named, others are a long shot.
        let other_priority = if has_referenced { 3 } else { 1 };
        for (idx, table) in catalog.tables.iter().enumerate() {
            if !referenced.contains(&idx) {
                self.table_columns(table, other_priority);
            }
        }
        for table in &catalog.tables {
            self.table(table, 2, true);
        }
        for schema in &catalog.schemas {
            self.schema(schema, 3);
        }
        self.all_keywords(4);
    }

    fn table_columns(&mut self, table: &CatalogTable, sort_priority: u8) {
        for col in &table.columns {
            let label = format!("{}.{}.{}", table.schema, table.name, col.column.name);
            let Some(rank) = match_rank(self.prefix_lower, &col.column.name, Some(&label)) else {
                continue;
            };
            self.push(
                rank,
                CompletionCandidate {
                    kind: CandidateKind::Column,
                    label,
                    insert_text: insertable_ident(self.dialect, &col.column.name),
                    detail: format_column_detail(col),
                    filter_text: col.column.name.clone(),
                    sort_priority,
                },
            );
        }
    }

    /// A table candidate. With `qualify_outside_focus`, a table outside the
    /// catalog's focused schema inserts as `schema.table` so it resolves
    /// without a `USE` or `search_path` change.
    fn table(&mut self, table: &CatalogTable, sort_priority: u8, qualify_outside_focus: bool) {
        let label = format!("{}.{}", table.schema, table.name);
        let Some(rank) = match_rank(self.prefix_lower, &table.name, Some(&label)) else {
            return;
        };
        let in_focus = self
            .catalog
            .focused_schema
            .as_deref()
            .is_some_and(|focused| focused == table.schema);
        let name = insertable_ident(self.dialect, &table.name);
        let insert_text = if qualify_outside_focus && !in_focus {
            format!("{}.{name}", insertable_ident(self.dialect, &table.schema))
        } else {
            name
        };
        self.push(
            rank,
            CompletionCandidate {
                kind: CandidateKind::Table,
                label,
                insert_text,
                detail: table_kind_detail(table.kind).to_owned(),
                filter_text: table.name.clone(),
                sort_priority,
            },
        );
    }

    fn schema(&mut self, schema: &str, sort_priority: u8) {
        let Some(rank) = match_rank(self.prefix_lower, schema, None) else {
            return;
        };
        self.push(
            rank,
            CompletionCandidate {
                kind: CandidateKind::Schema,
                label: schema.to_owned(),
                insert_text: insertable_ident(self.dialect, schema),
                detail: "schema".to_owned(),
                filter_text: schema.to_owned(),
                sort_priority,
            },
        );
    }

    fn keyword_list(&mut self, keywords: &[&str], sort_priority: u8) {
        for &kw in keywords {
            let Some(rank) = match_rank(self.prefix_lower, kw, None) else {
                continue;
            };
            self.push(
                rank,
                CompletionCandidate {
                    kind: CandidateKind::Keyword,
                    label: kw.to_owned(),
                    insert_text: kw.to_owned(),
                    detail: "keyword".to_owned(),
                    filter_text: kw.to_owned(),
                    sort_priority,
                },
            );
        }
    }

    fn all_keywords(&mut self, sort_priority: u8) {
        self.keyword_list(COMMON_KEYWORDS, sort_priority);
        self.keyword_list(dialect_keywords(self.dialect), sort_priority);
    }
}

/// `name` as it can be typed: bare when the dialect reads it back unchanged
/// without quotes, quoted through the dialect otherwise.
fn insertable_ident(dialect: Dialect, name: &str) -> String {
    let mut chars = name.chars();
    let plain = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')
        // Postgres folds unquoted names to lower case.
        && (dialect == Dialect::MariaDb || !name.bytes().any(|b| b.is_ascii_uppercase()));
    if plain {
        name.to_owned()
    } else {
        dialect.quote_ident(name)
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
    /// A string or dollar-quoted literal.
    Literal,
    Star,
    /// Any other punctuation or operator.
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
            tokens.push(SqlToken::Literal);
            continue;
        }

        if dialect == Dialect::Postgres
            && matches!(b, b'E' | b'e')
            && bytes.get(i + 1) == Some(&b'\'')
            && !prev_is_ident_char(sql, i)
        {
            i = scan_single_quoted(sql, i + 1, true);
            tokens.push(SqlToken::Literal);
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
            tokens.push(SqlToken::Literal);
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
            b'*' => {
                tokens.push(SqlToken::Star);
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

/// The part of a statement an expression sits in, which decides the
/// keywords that can follow it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Select,
    /// `WHERE`, `ON`, `HAVING` and other boolean conditions.
    Where,
    GroupBy,
    OrderBy,
    Set,
    Values,
    With,
    Limit,
}

/// The keyword that introduced a table reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableKeyword {
    From,
    Join,
    Update,
    Into,
    Other,
}

/// Where the cursor sits, judged from the tokens before it.
#[derive(Debug, PartialEq, Eq)]
enum Clause {
    /// Nothing before the cursor in this statement.
    StatementStart,
    /// Just inside `(` where a subquery can start.
    Subquery,
    /// A schema or database name: MariaDB `USE`.
    Schema,
    /// A table name: after `FROM`, `JOIN`, `UPDATE`, `INTO`, …
    TableRef,
    /// After a complete table reference, where a clause keyword comes next.
    AfterTableRef(TableKeyword),
    /// Inside `INSERT INTO t (`, where the target's columns go.
    InsertColumns(TableMention),
    /// Where an expression starts.
    Operand(Section),
    /// After a complete expression.
    AfterOperand(Section),
    /// A new name, such as an alias after `AS`, where nothing fits.
    Alias,
    /// Only a keyword fits, such as after `IS` or `LEFT`.
    Keywords,
    Unknown,
}

fn classify(before: &[SqlToken]) -> Clause {
    let Some(last) = before.last() else {
        return Clause::StatementStart;
    };
    if let Some(word) = as_word(last) {
        let upper = word.to_ascii_uppercase();
        match upper.as_str() {
            "USE" if before.len() == 1 => return Clause::Schema,
            "EXPLAIN" if before.len() == 1 => return Clause::StatementStart,
            "AS" => return classify_as(&before[..before.len() - 1]),
            "UNION" | "INTERSECT" | "EXCEPT" | "IS" | "LEFT" | "RIGHT" | "FULL" | "INNER"
            | "CROSS" | "OUTER" | "NATURAL" | "INSERT" | "DELETE" | "CREATE" | "DROP" | "ALTER"
            | "PRIMARY" | "FOREIGN" | "IF" => return Clause::Keywords,
            _ => {}
        }
    }
    if is_table_context(before) {
        return Clause::TableRef;
    }

    let mut depth = 0usize;
    for (idx, token) in before.iter().enumerate().rev() {
        match token {
            SqlToken::RParen => depth += 1,
            SqlToken::LParen => {
                if depth == 0 {
                    return classify_in_paren(before, idx);
                }
                depth -= 1;
            }
            SqlToken::Word(word) if depth == 0 => {
                if let Some(keyword) = table_keyword(word) {
                    let tail = &before[idx + 1..];
                    return if is_table_ref_list(tail, keyword) {
                        Clause::AfterTableRef(keyword)
                    } else {
                        Clause::Keywords
                    };
                }
                if let Some(section) = section_at(before, idx) {
                    return operand_or_after(before, section);
                }
            }
            _ => {}
        }
    }
    Clause::Unknown
}

/// The cursor follows `AS`, and `before_as` is what came before it. After a
/// select-list expression or a table reference, `AS` starts an alias.
/// Elsewhere (`WITH x AS`, `CAST(x AS`, `CREATE VIEW v AS`) a keyword or
/// type follows.
fn classify_as(before_as: &[SqlToken]) -> Clause {
    match classify(before_as) {
        Clause::AfterOperand(Section::Select)
        | Clause::AfterTableRef(
            TableKeyword::From | TableKeyword::Join | TableKeyword::Update | TableKeyword::Into,
        ) => Clause::Alias,
        _ => Clause::Keywords,
    }
}

/// `before[open]` is a `(` that is still open at the cursor.
fn classify_in_paren(before: &[SqlToken], open: usize) -> Clause {
    let outside = &before[..open];
    let inside = &before[open + 1..];
    if let Some(mention) = insert_target(outside) {
        return match before.last() {
            Some(SqlToken::LParen | SqlToken::Comma) => Clause::InsertColumns(mention),
            _ => Clause::Keywords,
        };
    }
    if inside.first().and_then(as_word).is_some_and(|word| {
        word.eq_ignore_ascii_case("SELECT") || word.eq_ignore_ascii_case("WITH")
    }) {
        return classify(inside);
    }
    let opener = outside.last();
    let subquery_opener = match opener {
        None | Some(SqlToken::LParen) => true,
        Some(SqlToken::Word(word)) => ["AS", "IN", "EXISTS", "ANY", "ALL", "SOME"]
            .iter()
            .any(|kw| word.eq_ignore_ascii_case(kw)),
        _ => false,
    };
    if inside.is_empty() && subquery_opener {
        return Clause::Subquery;
    }
    let after_values = opener
        .and_then(as_word)
        .is_some_and(|word| word.eq_ignore_ascii_case("VALUES"));
    let after_table_name = outside.len() >= 2
        && ident_name(outside.last()).is_some()
        && outside[..outside.len() - 1]
            .iter()
            .rev()
            .find_map(as_word)
            .is_some_and(|word| word.eq_ignore_ascii_case("TABLE"));
    if after_table_name {
        // A column definition list: `CREATE TABLE t (`.
        return Clause::Keywords;
    }
    operand_or_after(
        before,
        if after_values {
            Section::Values
        } else {
            Section::Where
        },
    )
}

/// The table an `INSERT INTO t` or `REPLACE INTO t` names, when `outside`
/// ends with it.
fn insert_target(outside: &[SqlToken]) -> Option<TableMention> {
    let n = outside.len();
    let table = ident_name(outside.last())?;
    let (schema, into_at) = if n >= 4 && matches!(outside[n - 2], SqlToken::Dot) {
        (ident_name(outside.get(n - 3)).map(str::to_owned), n - 4)
    } else {
        (None, n.checked_sub(2)?)
    };
    as_word(&outside[into_at])
        .is_some_and(|word| word.eq_ignore_ascii_case("INTO"))
        .then(|| TableMention {
            schema,
            table: table.to_owned(),
            alias: None,
        })
}

fn table_keyword(word: &str) -> Option<TableKeyword> {
    let upper = word.to_ascii_uppercase();
    Some(match upper.as_str() {
        "FROM" => TableKeyword::From,
        "JOIN" => TableKeyword::Join,
        "UPDATE" => TableKeyword::Update,
        "INTO" => TableKeyword::Into,
        "TABLE" | "DESCRIBE" => TableKeyword::Other,
        _ => return None,
    })
}

/// Whether `tokens` are exactly one table reference (a comma list of them
/// after `FROM`): `[ONLY] [schema.]table [[AS] alias]`, with a column list
/// after `INTO t`.
fn is_table_ref_list(tokens: &[SqlToken], keyword: TableKeyword) -> bool {
    let mut i = 0;
    loop {
        if tokens.get(i).and_then(as_word).is_some_and(|word| {
            word.eq_ignore_ascii_case("ONLY") || word.eq_ignore_ascii_case("LATERAL")
        }) {
            i += 1;
        }
        match tokens.get(i) {
            Some(SqlToken::Word(word)) if !is_clause_keyword(word) => {}
            Some(SqlToken::Quoted(_)) => {}
            _ => return false,
        }
        i += 1;
        if matches!(tokens.get(i), Some(SqlToken::Dot)) {
            if ident_name(tokens.get(i + 1)).is_none() {
                return false;
            }
            i += 2;
        }
        if keyword == TableKeyword::Into && matches!(tokens.get(i), Some(SqlToken::LParen)) {
            let mut depth = 0usize;
            while let Some(token) = tokens.get(i) {
                i += 1;
                match token {
                    SqlToken::LParen => depth += 1,
                    SqlToken::RParen => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            return depth == 0 && i == tokens.len();
        }
        if tokens
            .get(i)
            .and_then(as_word)
            .is_some_and(|word| word.eq_ignore_ascii_case("AS"))
        {
            i += 1;
            if ident_name(tokens.get(i)).is_none() {
                return false;
            }
            i += 1;
        } else {
            match tokens.get(i) {
                Some(SqlToken::Word(word)) if !is_clause_keyword(word) => i += 1,
                Some(SqlToken::Quoted(_)) => i += 1,
                _ => {}
            }
        }
        match tokens.get(i) {
            None => return true,
            Some(SqlToken::Comma) if keyword == TableKeyword::From => i += 1,
            Some(_) => return false,
        }
    }
}

/// The section the keyword at `before[idx]` opens, if it opens one.
fn section_at(before: &[SqlToken], idx: usize) -> Option<Section> {
    let word = as_word(&before[idx])?.to_ascii_uppercase();
    Some(match word.as_str() {
        "SELECT" | "RETURNING" => Section::Select,
        "WHERE" | "ON" | "HAVING" | "USING" => Section::Where,
        "BY" => match idx
            .checked_sub(1)
            .and_then(|prev| as_word(&before[prev]))
            .map(str::to_ascii_uppercase)
            .as_deref()
        {
            Some("GROUP") => Section::GroupBy,
            Some("ORDER") => Section::OrderBy,
            _ => Section::Where,
        },
        "SET" => Section::Set,
        "VALUES" => Section::Values,
        "WITH" => Section::With,
        "LIMIT" | "OFFSET" => Section::Limit,
        _ => return None,
    })
}

/// Whether the cursor in `section` starts an expression or follows one.
fn operand_or_after(before: &[SqlToken], section: Section) -> Clause {
    const EXPECT_OPERAND: &[&str] = &[
        "SELECT",
        "DISTINCT",
        "WHERE",
        "ON",
        "HAVING",
        "AND",
        "OR",
        "NOT",
        "BY",
        "SET",
        "WHEN",
        "THEN",
        "ELSE",
        "CASE",
        "LIKE",
        "ILIKE",
        "RLIKE",
        "REGEXP",
        "IN",
        "BETWEEN",
        "RETURNING",
        "VALUES",
        "EXISTS",
        "ALL",
        "ANY",
        "SOME",
        "USING",
        "LIMIT",
        "OFFSET",
        "WITH",
        "RECURSIVE",
    ];
    let after = match before.last() {
        Some(SqlToken::Word(word)) => !EXPECT_OPERAND
            .iter()
            .any(|kw| word.eq_ignore_ascii_case(kw)),
        Some(SqlToken::Quoted(_) | SqlToken::Literal | SqlToken::RParen) => true,
        // `SELECT *` and `t.*` end an operand; `a * b` needs one.
        Some(SqlToken::Star) => match before.len().checked_sub(2).map(|i| &before[i]) {
            None | Some(SqlToken::Comma | SqlToken::Dot) => true,
            Some(SqlToken::Word(word)) => {
                word.eq_ignore_ascii_case("SELECT") || word.eq_ignore_ascii_case("DISTINCT")
            }
            Some(_) => false,
        },
        Some(_) | None => false,
    };
    match (section, after) {
        (Section::With | Section::Limit, false) => Clause::Keywords,
        (_, false) => Clause::Operand(section),
        (_, true) => Clause::AfterOperand(section),
    }
}

/// Keywords that complete the word before the cursor, such as `BY` after
/// `ORDER`.
fn follow_up_keywords(word: &str) -> &'static [&'static str] {
    match word.to_ascii_uppercase().as_str() {
        "GROUP" | "ORDER" => &["BY"],
        "LEFT" | "RIGHT" | "FULL" => &["JOIN", "OUTER"],
        "INNER" | "CROSS" | "OUTER" | "NATURAL" => &["JOIN"],
        "INSERT" => &["INTO"],
        "DELETE" => &["FROM"],
        "IS" => &["NULL", "NOT", "TRUE", "FALSE", "DISTINCT"],
        "NOT" => &["NULL", "EXISTS", "IN", "LIKE", "BETWEEN"],
        "CREATE" => &["TABLE", "VIEW", "INDEX", "SCHEMA", "DATABASE", "UNIQUE"],
        "DROP" => &["TABLE", "VIEW", "INDEX", "SCHEMA", "DATABASE", "IF"],
        "ALTER" => &["TABLE", "VIEW", "SCHEMA", "DATABASE"],
        "IF" => &["EXISTS", "NOT"],
        "PRIMARY" | "FOREIGN" => &["KEY"],
        "UNION" => &["ALL", "SELECT"],
        "INTERSECT" | "EXCEPT" => &["SELECT"],
        "EXPLAIN" => &["ANALYZE"],
        _ => &[],
    }
}

fn after_table_keywords(keyword: TableKeyword, dialect: Dialect) -> Vec<&'static str> {
    const FROM: &[&str] = &[
        "WHERE", "JOIN", "INNER", "LEFT", "RIGHT", "CROSS", "GROUP", "ORDER", "LIMIT", "UNION",
        "AS",
    ];
    let mut out: Vec<&'static str> = match keyword {
        TableKeyword::From => FROM.to_vec(),
        TableKeyword::Join => [&["ON", "USING"][..], FROM].concat(),
        TableKeyword::Update => vec!["SET", "AS"],
        TableKeyword::Into => vec!["VALUES", "SELECT"],
        TableKeyword::Other => Vec::new(),
    };
    match (dialect, keyword) {
        (Dialect::Postgres, TableKeyword::From) => out.push("RETURNING"),
        (Dialect::MariaDb, TableKeyword::Into) => out.push("SET"),
        _ => {}
    }
    out
}

fn after_operand_keywords(section: Section, dialect: Dialect) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = match section {
        Section::Select => vec!["FROM", "AS", "AND", "OR", "IS", "IN", "LIKE", "NOT"],
        Section::Where => vec![
            "AND", "OR", "NOT", "IS", "IN", "LIKE", "BETWEEN", "GROUP", "ORDER", "LIMIT", "HAVING",
            "JOIN", "UNION",
        ],
        Section::GroupBy => vec!["HAVING", "ORDER", "LIMIT", "UNION"],
        Section::OrderBy => vec!["ASC", "DESC", "LIMIT", "OFFSET"],
        Section::Set => vec!["WHERE"],
        Section::With => vec!["SELECT", "INSERT", "UPDATE", "DELETE"],
        Section::Limit => vec!["OFFSET"],
        Section::Values => Vec::new(),
    };
    match (dialect, section) {
        (Dialect::Postgres, Section::Where) => out.extend(["ILIKE", "RETURNING"]),
        (Dialect::Postgres, Section::OrderBy) => out.push("NULLS"),
        (Dialect::Postgres, Section::Set) => out.push("RETURNING"),
        (Dialect::MariaDb, Section::Where) => out.push("REGEXP"),
        _ => {}
    }
    out
}

fn operand_keywords(section: Section) -> &'static [&'static str] {
    match section {
        Section::Select => &[
            "DISTINCT", "CASE", "CAST", "COALESCE", "COUNT", "SUM", "AVG", "MIN", "MAX",
        ],
        Section::Where => &["NOT", "EXISTS", "NULL", "TRUE", "FALSE", "CASE"],
        Section::Set | Section::Values => &["DEFAULT", "NULL"],
        _ => &[],
    }
}

/// Keywords that start a statement in either dialect.
const STATEMENT_STARTERS: &[&str] = &[
    "SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "CREATE", "ALTER", "DROP", "TRUNCATE",
    "EXPLAIN", "BEGIN", "COMMIT", "ROLLBACK", "SET", "GRANT", "REVOKE", "ANALYZE", "SHOW",
];

fn dialect_starters(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::Postgres => &["VALUES", "TABLE", "COPY", "VACUUM", "CALL", "COMMENT"],
        Dialect::MariaDb => &["DESCRIBE", "USE", "REPLACE", "CALL", "START"],
    }
}

fn dialect_keywords(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::Postgres => POSTGRES_KEYWORDS,
        Dialect::MariaDb => MARIADB_KEYWORDS,
    }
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
        sql::{Browse, Outcome, ReferencingKey, Statement, TableDetails, TableInfo, TableRef},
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
            collation: None,
            on_update: None,
            attributes: Vec::new(),
            check: None,
            generated: false,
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
                    keys: Vec::new(),
                },
                CatalogTable {
                    schema: "public".into(),
                    name: "active_users".into(),
                    kind: TableKind::View,
                    columns: vec![column_info("email", "text", true, None)],
                    keys: Vec::new(),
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
                    keys: Vec::new(),
                },
            ],
            focused_schema: Some("public".into()),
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
                keys: Vec::new(),
            }],
            focused_schema: None,
        };
        let res = suggest("SELECT ", 7, Dialect::Postgres, &big_catalog);
        assert_eq!(res.items.len(), MAX_COMPLETIONS);
    }

    fn wide_catalog(focused: Option<&str>) -> SchemaCatalog {
        SchemaCatalog {
            schemas: vec!["public".into(), "analytics".into()],
            tables: vec![
                CatalogTable {
                    schema: "public".into(),
                    name: "wide".into(),
                    kind: TableKind::Table,
                    columns: (0..150)
                        .map(|i| column_info(&format!("col_{i:03}"), "text", true, None))
                        .collect(),
                    keys: Vec::new(),
                },
                CatalogTable {
                    schema: "analytics".into(),
                    name: "orders".into(),
                    kind: TableKind::Table,
                    columns: vec![column_info("order_id", "bigint", false, None)],
                    keys: Vec::new(),
                },
            ],
            focused_schema: focused.map(str::to_owned),
        }
    }

    fn labels(res: &CompletionResult) -> Vec<&str> {
        res.items.iter().map(|c| c.label.as_str()).collect()
    }

    #[test]
    fn statement_start_offers_statement_keywords_not_columns() {
        let catalog = wide_catalog(Some("public"));
        for (sql, dialect) in [
            ("", Dialect::Postgres),
            ("  \n", Dialect::MariaDb),
            ("SELECT 1;\n", Dialect::Postgres),
            ("-- note\n", Dialect::MariaDb),
        ] {
            let res = suggest(sql, sql.len(), dialect, &catalog);
            assert!(
                res.items.iter().all(|c| c.kind == CandidateKind::Keyword),
                "{sql:?}: {:?}",
                labels(&res)
            );
            for kw in [
                "SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "CREATE", "ALTER", "DROP",
            ] {
                assert!(labels(&res).contains(&kw), "{sql:?} lacks {kw}");
            }
        }
        let maria = suggest("", 0, Dialect::MariaDb, &catalog);
        for kw in ["SHOW", "DESCRIBE", "USE"] {
            assert!(labels(&maria).contains(&kw), "MariaDB start lacks {kw}");
        }

        let res = suggest("sel", 3, Dialect::Postgres, &catalog);
        assert_eq!(labels(&res), ["SELECT"]);
        let res = suggest("EXPLAIN ", 8, Dialect::Postgres, &catalog);
        assert_eq!(res.items[0].label, "ANALYZE");
        assert!(labels(&res).contains(&"SELECT"));
    }

    #[test]
    fn table_inserts_bare_in_focused_schema_and_qualified_elsewhere() {
        let sql = "SELECT * FROM ";
        let insert = |catalog: &SchemaCatalog, dialect, label: &str| {
            suggest(sql, sql.len(), dialect, catalog)
                .items
                .into_iter()
                .find(|c| c.label == label)
                .unwrap_or_else(|| panic!("missing {label}"))
                .insert_text
        };

        let focused = wide_catalog(Some("public"));
        assert_eq!(insert(&focused, Dialect::Postgres, "public.wide"), "wide");
        assert_eq!(
            insert(&focused, Dialect::Postgres, "analytics.orders"),
            "analytics.orders"
        );

        let unfocused = wide_catalog(None);
        assert_eq!(
            insert(&unfocused, Dialect::MariaDb, "public.wide"),
            "public.wide"
        );

        // Also where a table name is only one guess among columns.
        let res = suggest("SELECT wid", 10, Dialect::MariaDb, &unfocused);
        let wide = res.items.iter().find(|c| c.label == "public.wide").unwrap();
        assert_eq!(wide.insert_text, "public.wide");

        // Names that need quotes get the dialect's quotes.
        let odd = SchemaCatalog {
            schemas: vec!["my-db".into()],
            tables: vec![CatalogTable {
                schema: "my-db".into(),
                name: "Order Items".into(),
                kind: TableKind::Table,
                columns: vec![column_info("Total", "int", true, None)],
                keys: Vec::new(),
            }],
            focused_schema: None,
        };
        assert_eq!(
            insert(&odd, Dialect::MariaDb, "my-db.Order Items"),
            "`my-db`.`Order Items`"
        );
        assert_eq!(
            insert(&odd, Dialect::Postgres, "my-db.Order Items"),
            "\"my-db\".\"Order Items\""
        );
        let col = suggest("SELECT Tot", 10, Dialect::Postgres, &odd);
        assert_eq!(col.items[0].insert_text, "\"Total\"");
        let col = suggest("SELECT Tot", 10, Dialect::MariaDb, &odd);
        assert_eq!(col.items[0].insert_text, "Total");

        // A typed schema qualifier keeps the bare name.
        let res = suggest("SELECT * FROM analytics.", 24, Dialect::Postgres, &focused);
        assert_eq!(res.items[0].insert_text, "orders");
    }

    #[test]
    fn suggestions_follow_the_clause_at_the_cursor() {
        let catalog = sample_catalog();
        let first = |sql: &str| {
            let res = suggest(sql, sql.len(), Dialect::Postgres, &catalog);
            res.items[0].label.clone()
        };
        let top = |sql: &str, n: usize| {
            let res = suggest(sql, sql.len(), Dialect::Postgres, &catalog);
            res.items
                .iter()
                .take(n)
                .map(|c| (c.kind, c.label.clone()))
                .collect::<Vec<_>>()
        };

        // After a table reference, clause keywords come first.
        assert_eq!(first("SELECT * FROM public.users u "), "WHERE");
        assert_eq!(
            first("SELECT * FROM public.users AS u, analytics.orders "),
            "WHERE"
        );
        assert_eq!(
            first("SELECT * FROM users u JOIN analytics.orders o "),
            "ON"
        );
        assert_eq!(first("UPDATE users "), "SET");
        assert_eq!(first("INSERT INTO users (id, email) "), "VALUES");
        assert!(
            top("SELECT * FROM users u ", 11)
                .iter()
                .all(|(kind, _)| *kind == CandidateKind::Keyword)
        );
        // Typing a keyword prefix there finds it first.
        assert_eq!(first("SELECT * FROM users u WH"), "WHERE");
        assert_eq!(first("SELECT * F"), "FROM");

        // After a finished expression, what can follow it.
        assert_eq!(first("SELECT id "), "FROM");
        assert_eq!(first("SELECT * "), "FROM");
        assert_eq!(first("SELECT * FROM users WHERE id = 1 "), "AND");
        assert_eq!(first("SELECT * FROM users WHERE email = 'a' "), "AND");
        assert_eq!(first("SELECT * FROM users ORDER BY id "), "ASC");
        assert_eq!(first("SELECT * FROM users GROUP BY id "), "HAVING");
        assert_eq!(first("SELECT * FROM users ORDER "), "BY");
        assert_eq!(first("SELECT * FROM users LEFT "), "JOIN");
        assert_eq!(first("SELECT * FROM users WHERE email IS "), "NULL");
        assert_eq!(first("WITH x AS (SELECT 1) "), "SELECT");

        // Where an expression starts, the named tables' columns.
        for sql in [
            "SELECT * FROM public.users WHERE ",
            "SELECT * FROM public.users WHERE id = 1 AND ",
            "SELECT * FROM public.users ORDER BY ",
            "SELECT * FROM public.users GROUP BY id, ",
            "UPDATE public.users SET ",
            "SELECT * FROM public.users WHERE id IN (SELECT id FROM public.users WHERE ",
        ] {
            assert_eq!(
                top(sql, 3),
                [
                    (CandidateKind::Column, "public.users.bio".to_owned()),
                    (CandidateKind::Column, "public.users.email".to_owned()),
                    (CandidateKind::Column, "public.users.id".to_owned()),
                ],
                "{sql}"
            );
        }

        // Inside INSERT's column list, only the target's columns.
        let res = suggest(
            "INSERT INTO analytics.orders (",
            30,
            Dialect::Postgres,
            &catalog,
        );
        assert_eq!(
            labels(&res),
            [
                "analytics.orders.order_id",
                "analytics.orders.total_cents",
                "analytics.orders.user_id",
            ]
        );

        // An opening subquery parenthesis offers SELECT first.
        assert_eq!(first("SELECT * FROM users WHERE id IN ("), "SELECT");
        // MariaDB USE wants a database.
        let res = suggest("USE ", 4, Dialect::MariaDb, &catalog);
        assert_eq!(labels(&res), ["analytics", "public"]);
    }

    #[test]
    fn an_alias_after_as_gets_no_suggestions_until_it_is_finished() {
        let catalog = sample_catalog();
        let at_end = |sql: &str| suggest(sql, sql.len(), Dialect::Postgres, &catalog);

        // The word after AS names something new: nothing fits while it is typed.
        for sql in [
            "SELECT email AS ",
            "SELECT email AS e",
            "SELECT u.email as mail",
            "SELECT count(*) AS n",
            "SELECT * FROM public.users AS ",
            "SELECT * FROM public.users AS u",
            "SELECT * FROM users u JOIN analytics.orders AS o",
            "SELECT * FROM users WHERE id IN (SELECT id AS i",
            "UPDATE public.users AS u",
            "DELETE FROM public.users RETURNING id AS i",
        ] {
            assert_eq!(labels(&at_end(sql)), Vec::<&str>::new(), "{sql}");
        }

        // Once the alias is done, what can follow it comes back.
        assert_eq!(labels(&at_end("SELECT email AS e "))[0], "FROM");
        assert!(labels(&at_end("SELECT email AS e, ")).contains(&"public.users.bio"));
        assert_eq!(
            labels(&at_end("SELECT * FROM public.users AS u "))[0],
            "WHERE"
        );

        // Where AS leads to a keyword, keywords stay.
        for (sql, keyword) in [
            ("WITH recent AS ", "MATERIALIZED"),
            ("SELECT CAST(email AS ", "JSONB"),
            ("CREATE VIEW v AS ", "SELECT"),
            ("CREATE TABLE t AS ", "SELECT"),
        ] {
            assert!(labels(&at_end(sql)).contains(&keyword), "{sql}");
        }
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
                kind: TableKind::Table,
            })
        }
        async fn referenced_by(&self, _: &TableRef) -> Result<Vec<ReferencingKey>, SqlError> {
            unimplemented!()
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
        async fn apply_ddl(&self, _: &[String]) -> Result<(), SqlError> {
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
    async fn focus_schema_moves_focused_schema_and_tables_first() {
        let driver = MockDriver {
            schemas: vec!["alpha".into(), "beta".into(), "gamma".into()],
            tables_per_schema: 2,
        };
        let mut catalog = SchemaCatalog::load_filtered(&driver, None, Some("alpha"))
            .await
            .unwrap();
        assert_eq!(catalog.schemas, ["alpha", "beta", "gamma"]);
        assert_eq!(catalog.focused_schema.as_deref(), Some("alpha"));
        catalog.focus_schema("gamma");
        assert_eq!(catalog.focused_schema.as_deref(), Some("gamma"));
        assert_eq!(catalog.schemas, ["gamma", "alpha", "beta"]);
        assert!(catalog.tables[..2].iter().all(|t| t.schema == "gamma"));
        assert!(catalog.tables[2..4].iter().all(|t| t.schema == "alpha"));
        assert!(catalog.tables[4..6].iter().all(|t| t.schema == "beta"));
    }
}
