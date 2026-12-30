/// One pending edit to a table. A dialect compiles a list of changes into
/// statements, and the driver applies them in one transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowChange {
    /// Columns left out of `values` get their default.
    Insert {
        values: Vec<(String, Value)>,
    },
    /// An update with no `changes` compiles to no statement.
    Update {
        key: RowKey,
        changes: Vec<(String, Value)>,
    },
    Delete {
        key: RowKey,
    },
}

/// The value an edit writes: `NULL`, or text that the database casts to the
/// column type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Null,
    Text(String),
}

/// The primary key of one row: each key column with its value as text.
///
/// A key always has at least one column, so an update or a delete can never
/// lose its `WHERE` clause and hit every row.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RowKey(Vec<(String, String)>);

impl RowKey {
    /// Returns `None` when `columns` is empty: a table without a primary key
    /// is read-only.
    pub fn new(columns: Vec<(String, String)>) -> Option<Self> {
        (!columns.is_empty()).then_some(Self(columns))
    }

    pub fn columns(&self) -> &[(String, String)] {
        &self.0
    }
}
