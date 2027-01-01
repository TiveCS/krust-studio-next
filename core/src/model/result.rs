/// How many leading bytes of a binary value the grid holds.
pub const BYTES_PREVIEW_LEN: usize = 64;

/// Rows that a statement returned. Every row has one cell per column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultSet {
    columns: Vec<Column>,
    /// Row-major cells, `columns.len()` per row.
    cells: Vec<Cell>,
    rows: usize,
}

impl ResultSet {
    pub fn new(columns: Vec<Column>) -> Self {
        Self {
            columns,
            cells: Vec::new(),
            rows: 0,
        }
    }

    /// Appends a row.
    ///
    /// # Panics
    ///
    /// When the row does not have exactly one cell per column.
    pub fn push_row(&mut self, row: impl IntoIterator<Item = Cell>) {
        let start = self.cells.len();
        self.cells.extend(row);
        assert_eq!(
            self.cells.len() - start,
            self.columns.len(),
            "a row needs one cell per column"
        );
        self.rows += 1;
    }

    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    pub fn len(&self) -> usize {
        self.rows
    }

    pub fn is_empty(&self) -> bool {
        self.rows == 0
    }

    /// The cells of row `index`, one per column.
    ///
    /// # Panics
    ///
    /// When `index` is out of range.
    pub fn row(&self, index: usize) -> &[Cell] {
        assert!(index < self.rows, "row {index} of {}", self.rows);
        let width = self.columns.len();
        &self.cells[index * width..(index + 1) * width]
    }

    /// The cell at `column` of row `index`.
    ///
    /// # Panics
    ///
    /// When either is out of range.
    pub fn cell_mut(&mut self, index: usize, column: usize) -> &mut Cell {
        let width = self.columns.len();
        assert!(column < width, "column {column} of {width}");
        &mut self.cells[index * width + column]
    }

    pub fn rows(&self) -> impl ExactSizeIterator<Item = &[Cell]> {
        (0..self.rows).map(|index| self.row(index))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    /// The database's name for the type, such as `character varying(64)`.
    /// Empty when the driver could not learn the type.
    pub db_type: String,
    pub kind: ColumnKind,
}

/// The family of a column type. Views pick alignment, fonts, and filter
/// operators from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColumnKind {
    Bool,
    Integer,
    Decimal,
    Float,
    Text,
    Json,
    /// Dates, times, timestamps, and intervals.
    Temporal,
    Uuid,
    Binary,
    Array,
    Other,
}

/// One value, as the database prints it.
///
/// Text keeps `bigint` and `numeric` values exact, and an edit sends the text
/// back for the database to cast to the column type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cell {
    Null,
    Text(String),
    /// A binary value: its full length and its first bytes, usually up to
    /// [`BYTES_PREVIEW_LEN`].
    Bytes {
        len: u64,
        preview: Vec<u8>,
    },
}

impl Cell {
    /// Whether the cell holds only the first bytes of a binary value.
    pub fn is_cut(&self) -> bool {
        matches!(self, Self::Bytes { len, preview } if (preview.len() as u64) < *len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str) -> Column {
        Column {
            name: name.into(),
            db_type: "text".into(),
            kind: ColumnKind::Text,
        }
    }

    #[test]
    fn rows_come_back_in_order_with_one_cell_per_column() {
        let mut set = ResultSet::new(vec![column("a"), column("b")]);
        set.push_row([Cell::Text("1".into()), Cell::Null]);
        set.push_row([Cell::Null, Cell::Text("2".into())]);
        assert_eq!(set.len(), 2);
        assert_eq!(set.row(1), &[Cell::Null, Cell::Text("2".into())]);
        let firsts: Vec<_> = set.rows().map(|row| row[0].clone()).collect();
        assert_eq!(firsts, [Cell::Text("1".into()), Cell::Null]);
    }

    #[test]
    fn a_result_with_no_columns_still_counts_rows() {
        let mut set = ResultSet::new(Vec::new());
        set.push_row([]);
        assert_eq!(set.len(), 1);
        assert!(set.row(0).is_empty());
    }

    #[test]
    #[should_panic(expected = "one cell per column")]
    fn a_short_row_is_rejected() {
        let mut set = ResultSet::new(vec![column("a"), column("b")]);
        set.push_row([Cell::Null]);
    }
}
