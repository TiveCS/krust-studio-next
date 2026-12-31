//! Bridges `krust_core::sql::query::suggest` onto gpui-kit's `CompletionProvider`.

use std::{
    cell::Cell,
    ops::Range,
    rc::Rc,
    sync::{Arc, RwLock},
};

use gpui_kit::{
    App, Result, Task, Window,
    component::input::{CompletionProvider, Rope, RopeExt as _},
};
use krust_core::sql::{
    Dialect,
    query::{CandidateKind, SchemaCatalog, suggest},
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    TextEdit,
};

/// Schema-backed SQL completion provider for the GPUI `Editor`.
pub struct SqlCompletionProvider {
    dialect: Dialect,
    catalog: Arc<RwLock<SchemaCatalog>>,
    muted: Rc<Cell<bool>>,
}

impl SqlCompletionProvider {
    pub fn new(dialect: Dialect, catalog: Arc<RwLock<SchemaCatalog>>) -> Self {
        Self {
            dialect,
            catalog,
            muted: Rc::default(),
        }
    }

    /// While `muted` is set, edits do not open the menu. The editor sets it
    /// around its own rewrites, such as upper-casing a keyword.
    pub fn with_mute(mut self, muted: Rc<Cell<bool>>) -> Self {
        self.muted = muted;
        self
    }
}

/// Converts a byte range in `text` into the 0-based line/character `lsp_types::Range`
/// that gpui-kit's `EditorState::insert_completion` expects.
pub fn byte_range_to_lsp_range(text: &Rope, range: Range<usize>) -> lsp_types::Range {
    lsp_types::Range {
        start: text.offset_to_position(range.start),
        end: text.offset_to_position(range.end),
    }
}

/// Pure adapter from `krust_core::sql::query::suggest` to `lsp_types::CompletionItem`s.
pub fn completion_items(
    text: &Rope,
    offset: usize,
    dialect: Dialect,
    catalog: &SchemaCatalog,
) -> Vec<CompletionItem> {
    let sql = text.to_string();
    let result = suggest(&sql, offset, dialect, catalog);
    let replace_range = byte_range_to_lsp_range(text, result.replace_range);

    result
        .items
        .into_iter()
        .enumerate()
        .map(|(idx, candidate)| {
            let kind = match candidate.kind {
                CandidateKind::Keyword => CompletionItemKind::KEYWORD,
                CandidateKind::Schema => CompletionItemKind::MODULE,
                CandidateKind::Table => CompletionItemKind::CLASS,
                CandidateKind::Column => CompletionItemKind::FIELD,
            };
            CompletionItem {
                label: candidate.label,
                kind: Some(kind),
                detail: Some(candidate.detail),
                filter_text: Some(candidate.filter_text),
                sort_text: Some(format!("{:02}_{:04}", candidate.sort_priority, idx)),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: replace_range,
                    new_text: candidate.insert_text,
                })),
                ..Default::default()
            }
        })
        .collect()
}

impl CompletionProvider for SqlCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let items = match self.catalog.read() {
            Ok(catalog) => completion_items(text, offset, self.dialect, &catalog),
            Err(poisoned) => completion_items(text, offset, self.dialect, &poisoned.into_inner()),
        };
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        !self.muted.get()
            && new_text
                .chars()
                .last()
                .is_some_and(|ch| ch.is_alphanumeric() || ch == '_' || ch == '.')
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::input::{Rope, RopeExt as _};
    use krust_core::{
        model::{Column, ColumnKind},
        sql::{
            ColumnInfo, Dialect, TableKind,
            query::{CatalogTable, SchemaCatalog},
        },
    };
    use lsp_types::{CompletionItemKind, CompletionTextEdit, Position};

    use super::{byte_range_to_lsp_range, completion_items};

    fn sample_catalog() -> SchemaCatalog {
        SchemaCatalog {
            schemas: vec!["public".into()],
            tables: vec![CatalogTable {
                schema: "public".into(),
                name: "orders".into(),
                kind: TableKind::Table,
                columns: vec![
                    ColumnInfo {
                        column: Column {
                            name: "id".into(),
                            db_type: "bigint".into(),
                            kind: ColumnKind::Integer,
                        },
                        nullable: false,
                        default: None,
                        comment: Some("primary order id".into()),
                        collation: None,
                        on_update: None,
                        attributes: Vec::new(),
                        check: None,
                        generated: false,
                    },
                    ColumnInfo {
                        column: Column {
                            name: "email".into(),
                            db_type: "text".into(),
                            kind: ColumnKind::Text,
                        },
                        nullable: true,
                        default: None,
                        comment: Some("buyer contact".into()),
                        collation: None,
                        on_update: None,
                        attributes: Vec::new(),
                        check: None,
                        generated: false,
                    },
                ],
                keys: Vec::new(),
            }],
            focused_schema: Some("public".into()),
        }
    }

    #[test]
    fn column_completions_carry_qualified_label_detail_and_text_edit() {
        let catalog = sample_catalog();
        let sql = "SELECT '🦀',\n  o.em FROM public.orders o";
        let rope = Rope::from(sql);
        let offset = sql.find(" FROM").unwrap();

        let items = completion_items(&rope, offset, Dialect::Postgres, &catalog);
        let email = items
            .iter()
            .find(|item| item.label == "public.orders.email")
            .expect("column completion present");

        assert_eq!(email.kind, Some(CompletionItemKind::FIELD));
        assert_eq!(
            email.detail.as_deref(),
            Some("text · nullable · buyer contact")
        );
        assert_eq!(email.filter_text.as_deref(), Some("email"));
        assert!(email.sort_text.as_deref().unwrap().starts_with("00_"));

        let Some(CompletionTextEdit::Edit(edit)) = &email.text_edit else {
            panic!("expected TextEdit");
        };
        assert_eq!(edit.new_text, "email");
        assert_eq!(edit.range.start, Position::new(1, 4));
        assert_eq!(edit.range.end, Position::new(1, 6));
        assert_eq!(
            rope.position_to_offset(&edit.range.start)..rope.position_to_offset(&edit.range.end),
            sql.find("em FROM").unwrap()..offset
        );
    }

    #[test]
    fn byte_range_to_lsp_range_round_trips_multibyte_lines() {
        let sql = "SELECT '🦀', id\nFROM public.ord";
        let rope = Rope::from(sql);
        let start = sql.find("ord").unwrap();
        let end = sql.len();

        let range = byte_range_to_lsp_range(&rope, start..end);
        assert_eq!(range.start, Position::new(1, 12));
        assert_eq!(range.end, Position::new(1, 15));
        assert_eq!(
            rope.position_to_offset(&range.start)..rope.position_to_offset(&range.end),
            start..end
        );

        let id_start = sql.find("id").unwrap();
        let id_end = id_start + 2;
        let id_range = byte_range_to_lsp_range(&rope, id_start..id_end);
        assert_eq!(id_range.start, Position::new(0, 12));
        assert_eq!(id_range.end, Position::new(0, 14));
        assert_eq!(
            rope.position_to_offset(&id_range.start)..rope.position_to_offset(&id_range.end),
            id_start..id_end
        );
    }

    #[test]
    fn not_null_column_and_table_candidates_map_kinds_and_details() {
        let catalog = sample_catalog();
        let sql = "SELECT * FROM ord";
        let rope = Rope::from(sql);
        let items = completion_items(&rope, sql.len(), Dialect::Postgres, &catalog);
        let orders = items
            .iter()
            .find(|item| item.label == "public.orders")
            .expect("table completion present");
        assert_eq!(orders.kind, Some(CompletionItemKind::CLASS));
        assert_eq!(orders.detail.as_deref(), Some("table"));

        let col_sql = "SELECT orders.i";
        let col_rope = Rope::from(col_sql);
        let col_items = completion_items(&col_rope, col_sql.len(), Dialect::Postgres, &catalog);
        let id = col_items
            .iter()
            .find(|item| item.label == "public.orders.id")
            .expect("id column completion present");
        assert_eq!(
            id.detail.as_deref(),
            Some("bigint · not null · primary order id")
        );
    }
}
