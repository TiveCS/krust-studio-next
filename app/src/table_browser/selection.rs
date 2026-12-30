//! What is selected in the grid: a block of cells, or whole rows. Pure: the
//! grid turns clicks and keys into these calls, and paints from the answers.
//!
//! Rows are positions in the grid, so a selection holds only while the rows
//! stay where they are. The grid clears it when they move.

use std::ops::Range;

/// A cell, by table row and data column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct At {
    pub row: usize,
    pub column: usize,
}

/// What a press lands on, and what the keyboard acts from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Cell(At),
    /// A row's number.
    Row(usize),
}

impl Spot {
    /// From a cell of the table, whose column 0 is the row number.
    pub fn from_table((row, col): (usize, usize)) -> Self {
        match col.checked_sub(1) {
            Some(column) => Self::Cell(At { row, column }),
            None => Self::Row(row),
        }
    }

    pub fn to_table(self) -> (usize, usize) {
        match self {
            Self::Cell(at) => (at.row, at.column + 1),
            Self::Row(row) => (row, 0),
        }
    }

    pub fn row(self) -> usize {
        match self {
            Self::Cell(at) => at.row,
            Self::Row(row) => row,
        }
    }
}

/// A move of the head with Shift held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Up,
    Down,
    Left,
    Right,
    /// To the first column.
    Home,
    /// To the last column.
    End,
    PageUp,
    PageDown,
}

/// The size of the grid, and how many rows it shows at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub rows: usize,
    pub columns: usize,
    pub page: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Selection {
    #[default]
    Nothing,
    /// The cells between two corners. One cell when they are the same.
    Block {
        /// The corner that stays when Shift extends the block.
        anchor: At,
        /// The corner that moves.
        head: At,
    },
    Rows(RowSet),
}

/// Whole rows. The head is always among them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowSet {
    /// The rows picked before the range from `anchor` to `head`: in order,
    /// apart, and none empty. "All rows" ends at `usize::MAX`, so it takes
    /// in the rows that the count does not know of yet.
    kept: Vec<Range<usize>>,
    anchor: usize,
    head: usize,
}

impl RowSet {
    fn active(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head) + 1
    }

    fn contains(&self, row: usize) -> bool {
        self.active().contains(&row) || within(&self.kept, row)
    }

    fn ranges(&self) -> Vec<Range<usize>> {
        let mut ranges = self.kept.clone();
        ranges.push(self.active());
        ranges.sort_by_key(|range| range.start);
        let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
        for range in ranges {
            match merged.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => merged.push(range),
            }
        }
        merged
    }
}

/// Whether `ranges`, in order and apart, hold `row`.
fn within(ranges: &[Range<usize>], row: usize) -> bool {
    let after = ranges.partition_point(|range| range.start <= row);
    after > 0 && row < ranges[after - 1].end
}

impl Selection {
    /// A click.
    pub fn at(spot: Spot) -> Self {
        match spot {
            Spot::Cell(at) => Self::Block {
                anchor: at,
                head: at,
            },
            Spot::Row(row) => Self::Rows(RowSet {
                kept: Vec::new(),
                anchor: row,
                head: row,
            }),
        }
    }

    /// `rows` whole rows from `first`.
    pub fn rows_from(first: usize, rows: usize) -> Self {
        Self::at(Spot::Row(first)).extend(Spot::Row(first + rows.max(1) - 1))
    }

    /// Every row, also those that the grid does not know of yet. The head
    /// stays in its row.
    #[allow(clippy::single_range_in_vec_init)] // One range, not every number in it.
    pub fn all(&self) -> Self {
        let row = self.head().map_or(0, Spot::row);
        Self::Rows(RowSet {
            kept: vec![0..usize::MAX],
            anchor: row,
            head: row,
        })
    }

    /// A Shift click or a drag: moves the head to `to`. Rows picked before
    /// the last range stay picked. A row number turns a block into rows.
    pub fn extend(&self, to: Spot) -> Self {
        match (self, to) {
            (Self::Nothing, to) => Self::at(to),
            (&Self::Block { anchor, .. }, Spot::Cell(head)) => Self::Block { anchor, head },
            (&Self::Block { anchor, .. }, Spot::Row(head)) => Self::Rows(RowSet {
                kept: Vec::new(),
                anchor: anchor.row,
                head,
            }),
            (Self::Rows(rows), to) => Self::Rows(RowSet {
                head: to.row(),
                ..rows.clone()
            }),
        }
    }

    /// A Ctrl click on a row number: adds the row, or takes it out. `rows`
    /// is how many the grid has. Taking a row out leaves the head on the
    /// nearest row that is still picked.
    pub fn toggle_row(&self, row: usize, rows: usize) -> Self {
        let Self::Rows(set) = self else {
            return Self::at(Spot::Row(row));
        };
        let mut kept = set.ranges();
        if !set.contains(row) {
            return Self::Rows(RowSet {
                kept,
                anchor: row,
                head: row,
            });
        }
        let index = kept.partition_point(|range| range.end <= row);
        let around = kept.remove(index);
        let parts = [around.start..row, row + 1..around.end];
        kept.splice(
            index..index,
            parts.into_iter().filter(|part| !part.is_empty()),
        );
        let before = kept[..].iter().rev().find(|range| range.end <= row);
        let after = kept
            .iter()
            .find(|range| range.start > row && range.start < rows);
        let before = before.map(|range| range.end - 1);
        let after = after.map(|range| range.start);
        let nearest = match (before, after) {
            (Some(before), Some(after)) if after - row < row - before => after,
            (Some(near), _) | (None, Some(near)) => near,
            (None, None) => return Self::Nothing,
        };
        Self::Rows(RowSet {
            kept,
            anchor: nearest,
            head: nearest,
        })
    }

    /// Shift with an arrow, Home, End or a page key.
    pub fn step(&self, step: Step, grid: Extent) -> Self {
        if grid.rows == 0 || grid.columns == 0 {
            return self.clone();
        }
        let last_row = grid.rows - 1;
        let Some(head) = self.head() else {
            return Self::at(Spot::Cell(At { row: 0, column: 0 }));
        };
        let row = head.row();
        let row = match step {
            Step::Up => row.saturating_sub(1),
            Step::Down => row + 1,
            Step::PageUp => row.saturating_sub(grid.page),
            Step::PageDown => row + grid.page,
            Step::Left | Step::Right | Step::Home | Step::End => row,
        }
        .min(last_row);
        self.extend(match head {
            Spot::Row(_) => Spot::Row(row),
            Spot::Cell(At { column, .. }) => Spot::Cell(At {
                row,
                column: match step {
                    Step::Left => column.saturating_sub(1),
                    Step::Right => (column + 1).min(grid.columns - 1),
                    Step::Home => 0,
                    Step::End => grid.columns - 1,
                    Step::Up | Step::Down | Step::PageUp | Step::PageDown => column,
                },
            }),
        })
    }

    /// Where the keyboard acts from. The table's own selected cell follows
    /// it.
    pub fn head(&self) -> Option<Spot> {
        match self {
            Self::Nothing => None,
            Self::Block { head, .. } => Some(Spot::Cell(*head)),
            Self::Rows(rows) => Some(Spot::Row(rows.head)),
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::Nothing
    }

    /// The one cell that is selected.
    pub fn single_cell(&self) -> Option<At> {
        match self {
            Self::Block { anchor, head } if anchor == head => Some(*head),
            _ => None,
        }
    }

    /// Whether whole rows are selected.
    pub fn is_rows(&self) -> bool {
        matches!(self, Self::Rows(_))
    }

    /// Whether the selection runs to the end of the table, wherever that is.
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Rows(rows) if rows.kept.last().is_some_and(|last| last.end == usize::MAX))
    }

    pub fn contains_row(&self, row: usize) -> bool {
        match self {
            Self::Nothing => false,
            Self::Block { anchor, head } => between(anchor.row, head.row).contains(&row),
            Self::Rows(rows) => rows.contains(row),
        }
    }

    /// Whether a column has selected cells, in a selection that is not whole
    /// rows.
    pub fn in_block_column(&self, column: usize) -> bool {
        matches!(self, Self::Block { anchor, head }
            if between(anchor.column, head.column).contains(&column))
    }

    pub fn contains(&self, spot: Spot) -> bool {
        match (self, spot) {
            (Self::Rows(rows), spot) => rows.contains(spot.row()),
            (Self::Block { .. }, Spot::Cell(at)) => {
                self.contains_row(at.row) && self.in_block_column(at.column)
            }
            (Self::Block { .. }, Spot::Row(_)) | (Self::Nothing, _) => false,
        }
    }

    /// The selected rows, in order and apart.
    pub fn rows(&self) -> Vec<Range<usize>> {
        match self {
            Self::Nothing => Vec::new(),
            Self::Block { anchor, head } => vec![between(anchor.row, head.row)],
            Self::Rows(rows) => rows.ranges(),
        }
    }

    /// How many rows are selected in a grid of `rows` rows.
    pub fn row_count(&self, rows: usize) -> usize {
        self.rows()
            .iter()
            .map(|range| range.end.min(rows).saturating_sub(range.start))
            .sum()
    }

    /// The selected data columns of `columns`.
    pub fn columns(&self, columns: usize) -> Range<usize> {
        match self {
            Self::Nothing => 0..0,
            Self::Block { anchor, head } => between(anchor.column, head.column),
            Self::Rows(_) => 0..columns,
        }
    }

    /// The top-left selected cell, where a paste starts.
    pub fn top_left(&self) -> Option<At> {
        let row = self.rows().first()?.start;
        let column = self.columns(1).start;
        Some(At { row, column })
    }

    /// The sides of a selected spot that the outline runs along, in a grid
    /// of `rows` rows and `columns` data columns.
    pub fn outline(&self, spot: Spot, rows: usize, columns: usize) -> Outline {
        let row = spot.row();
        let span = self.columns(columns);
        let (left, right) = match (self, spot) {
            // The outline of whole rows takes in their numbers.
            (Self::Rows(_), Spot::Row(_)) => (true, columns == 0),
            (Self::Rows(_), Spot::Cell(at)) => (false, at.column + 1 == columns),
            (_, Spot::Cell(at)) => (at.column == span.start, at.column + 1 == span.end),
            (_, Spot::Row(_)) => (false, false),
        };
        Outline {
            top: row == 0 || !self.contains_row(row - 1),
            bottom: row + 1 >= rows || !self.contains_row(row + 1),
            left,
            right,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outline {
    pub top: bool,
    pub right: bool,
    pub bottom: bool,
    pub left: bool,
}

fn between(a: usize, b: usize) -> Range<usize> {
    a.min(b)..a.max(b) + 1
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)] // One range is what most of these ask for.
mod tests {
    use super::*;

    const GRID: Extent = Extent {
        rows: 100,
        columns: 4,
        page: 10,
    };

    fn cell(row: usize, column: usize) -> Spot {
        Spot::Cell(At { row, column })
    }

    fn click(spot: Spot) -> Selection {
        Selection::at(spot)
    }

    /// The selected rows, 1-based as the grid shows them, such as `9-11, 14`.
    fn shown(selection: &Selection) -> String {
        let ranges = selection
            .rows()
            .into_iter()
            .map(|range| match range.end - range.start {
                1 => format!("{}", range.start + 1),
                _ => format!("{}-{}", range.start + 1, range.end),
            });
        ranges.collect::<Vec<_>>().join(", ")
    }

    #[test]
    fn shift_makes_a_block_between_the_first_click_and_the_last() {
        let block = click(cell(5, 2)).extend(cell(2, 1));
        assert_eq!(block.rows(), [2..6]);
        assert_eq!(block.columns(4), 1..3);
        assert_eq!(block.row_count(100), 4);
        assert_eq!(block.top_left(), Some(At { row: 2, column: 1 }));
        // The next Shift click starts from the same corner.
        let other = block.extend(cell(7, 3));
        assert_eq!((other.rows(), other.columns(4)), (vec![5..8], 2..4));
        assert_eq!(other.head(), Some(cell(7, 3)));
    }

    #[test]
    fn rows_are_picked_one_by_one_and_in_ranges() {
        // The picture `grid-actions-1`: rows 9 to 11, 14, 17 and 18.
        let rows = click(Spot::Row(8))
            .extend(Spot::Row(10))
            .toggle_row(13, 100)
            .toggle_row(16, 100)
            .extend(Spot::Row(17));
        assert_eq!(shown(&rows), "9-11, 14, 17-18");
        assert_eq!(rows.row_count(100), 6);
        assert_eq!(rows.columns(4), 0..4);

        // A plain click starts over, and so does a click on a cell.
        assert_eq!(shown(&click(Spot::Row(3))), "4");
        // Shift back over the anchor turns the last range around.
        assert_eq!(shown(&rows.extend(Spot::Row(11))), "9-17");
    }

    #[test]
    fn ctrl_click_takes_a_picked_row_out_and_the_head_stays_on_a_picked_row() {
        let rows = click(Spot::Row(8)).extend(Spot::Row(10));
        let split = rows.toggle_row(9, 100);
        assert_eq!(shown(&split), "9, 11");
        assert!(split.contains(split.head().unwrap()));
        let split = split.toggle_row(8, 100);
        assert_eq!(shown(&split), "11");
        assert_eq!(split.head(), Some(Spot::Row(10)));
        assert!(split.toggle_row(10, 100).is_empty());
    }

    #[test]
    fn all_rows_take_in_rows_the_count_does_not_know() {
        let all = click(cell(3, 1)).all();
        assert!(all.is_open());
        assert_eq!(all.head(), Some(Spot::Row(3)));
        assert_eq!((all.row_count(100), all.row_count(250)), (100, 250));
        assert!(all.contains(cell(1_000_000, 0)));
        let but_one = all.toggle_row(99, 100);
        assert_eq!(but_one.row_count(100), 99);
        assert!(but_one.is_open(), "rows after it are still picked");
        // The only row of a table, taken out, leaves nothing.
        assert!(click(Spot::Row(0)).all().toggle_row(0, 1).is_empty());
        assert!(!click(Spot::Row(0)).is_open());
    }

    #[test]
    fn shift_with_an_arrow_moves_the_head_and_stops_at_the_edges() {
        let start = click(cell(1, 1));
        let steps = |steps: &[Step]| {
            steps
                .iter()
                .fold(start.clone(), |selection, step| selection.step(*step, GRID))
        };
        let block = steps(&[Step::Down, Step::Down, Step::Right]);
        assert_eq!((block.rows(), block.columns(4)), (vec![1..4], 1..3));
        assert_eq!(steps(&[Step::Up, Step::Up, Step::Up]).rows(), [0..2]);
        assert_eq!(steps(&[Step::Left, Step::Left]).columns(4), 0..2);
        assert_eq!(steps(&[Step::End, Step::Right]).columns(4), 1..4);
        assert_eq!(steps(&[Step::Home]).columns(4), 0..2);
        assert_eq!(steps(&[Step::PageDown]).rows(), [1..12]);
        assert_eq!(steps(&[Step::PageDown; 20]).rows(), [1..100]);

        // Rows only go up and down.
        let rows = click(Spot::Row(5)).step(Step::Right, GRID);
        assert_eq!(rows.step(Step::Down, GRID).rows(), [5..7]);
        assert_eq!(Selection::Nothing.step(Step::Down, GRID), click(cell(0, 0)));
    }

    #[test]
    fn a_row_number_turns_a_block_into_rows_but_a_cell_keeps_rows() {
        let rows = click(cell(2, 1)).extend(Spot::Row(4));
        assert!(rows.is_rows());
        assert_eq!(rows.rows(), [2..5]);
        assert_eq!(rows.extend(cell(6, 3)).rows(), [2..7]);
        assert!(rows.extend(cell(6, 3)).is_rows());
    }

    #[test]
    fn a_right_click_inside_the_selection_is_inside() {
        let block = click(cell(1, 1)).extend(cell(3, 2));
        assert!(block.contains(cell(2, 2)));
        assert!(!block.contains(cell(2, 3)));
        assert!(!block.contains(Spot::Row(2)), "the row is not picked whole");
        let rows = click(Spot::Row(4)).toggle_row(8, 100);
        assert!(rows.contains(cell(4, 3)) && rows.contains(Spot::Row(8)));
        assert!(!rows.contains(cell(6, 0)));
    }

    #[test]
    fn the_outline_runs_around_each_group_of_rows_and_around_a_block() {
        let sides = |selection: &Selection, spot| {
            let outline = selection.outline(spot, 100, 4);
            [
                (outline.top, 't'),
                (outline.right, 'r'),
                (outline.bottom, 'b'),
                (outline.left, 'l'),
            ]
            .into_iter()
            .filter_map(|(on, side)| on.then_some(side))
            .collect::<String>()
        };
        let block = click(cell(1, 1)).extend(cell(3, 2));
        assert_eq!(sides(&block, cell(1, 1)), "tl");
        assert_eq!(sides(&block, cell(2, 1)), "l");
        assert_eq!(sides(&block, cell(3, 2)), "rb");
        assert_eq!(sides(&click(cell(0, 0)), cell(0, 0)), "trbl");

        let rows = click(Spot::Row(8)).extend(Spot::Row(9)).toggle_row(99, 100);
        assert_eq!(sides(&rows, Spot::Row(8)), "tl");
        assert_eq!(sides(&rows, cell(9, 3)), "rb");
        assert_eq!(sides(&rows, cell(9, 1)), "b");
        assert_eq!(sides(&rows, cell(99, 0)), "tb");
    }

    #[test]
    fn every_answer_agrees_with_a_plain_set_of_rows() {
        // Clicks from a fixed pseudo-random walk, checked against a set.
        let mut selection = Selection::at(Spot::Row(0));
        let mut seed = 7_u64;
        for _ in 0..2_000 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let row = (seed >> 33) as usize % 20;
            let before: Vec<bool> = (0..20).map(|row| selection.contains_row(row)).collect();
            if seed >> 63 == 0 && !selection.is_empty() {
                let anchor = match &selection {
                    Selection::Rows(rows) => rows.anchor,
                    _ => unreachable!("only rows are clicked"),
                };
                selection = selection.extend(Spot::Row(row));
                assert!(between(anchor, row).all(|row| selection.contains_row(row)));
            } else {
                let was_empty = selection.is_empty();
                selection = selection.toggle_row(row, 20);
                for (other, was) in before.iter().enumerate() {
                    let want = if other == row {
                        !was
                    } else {
                        *was && !was_empty
                    };
                    assert_eq!(selection.contains_row(other), want);
                }
            }
            let listed: Vec<usize> = selection.rows().into_iter().flatten().collect();
            let held: Vec<usize> = (0..20).filter(|row| selection.contains_row(*row)).collect();
            assert_eq!(listed, held);
            assert_eq!(selection.row_count(20), held.len());
            if let Some(head) = selection.head() {
                assert!(selection.contains(head));
            }
        }
    }
}
