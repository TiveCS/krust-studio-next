//! Pure domain logic for the SQL editor: statement splitting, error source
//! location mapping, schema-backed SQL completions, and per-connection query
//! history.

pub mod complete;
pub mod error;
pub mod history;
pub mod split;

pub use complete::{
    CandidateKind, CatalogTable, CompletionCandidate, CompletionResult, SchemaCatalog, suggest,
};
pub use error::{QueryError, SourceLocation, byte_to_line_col, locate_error};
pub use history::{HistoryEntry, HistoryStatus, QueryHistory};
pub use split::{StatementSpan, split_statements, statement_at, statements_in_range};
