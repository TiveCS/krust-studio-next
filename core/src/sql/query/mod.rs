//! Pure domain logic for the SQL editor: statement splitting, error source
//! location mapping, schema-backed SQL completions, and per-connection query
//! history.

pub mod complete;
pub mod editing;
pub mod error;
pub mod history;
pub mod split;

pub use complete::{
    CandidateKind, CatalogKey, CatalogTable, CompletionCandidate, CompletionResult, SchemaCatalog,
    suggest,
};
pub use editing::{
    TextEdit, copy_lines, delete_lines, find_all_occurrences, keyword_to_uppercase, line_text_at,
    move_lines, next_occurrence, parse_goto_line, select_line, toggle_line_comment, word_range_at,
};
pub use error::{QueryError, SourceLocation, byte_to_line_col, locate_error};
pub use history::{HistoryEntry, HistoryStatus, QueryHistory};
pub use split::{StatementSpan, split_statements, statement_at, statements_in_range};
