use super::PAGE_ROWS;

/// How many rows the grid shows, and how sure that number is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowCount {
    /// Before the first estimate arrives.
    Unknown,
    /// The planner's guess. The grid may find more rows or fewer.
    Estimate(u64),
    /// From a count, or from a page that came back short.
    Exact(u64),
}

impl RowCount {
    /// The rows the grid shows.
    pub fn rows(self) -> u64 {
        match self {
            Self::Unknown => 0,
            Self::Estimate(rows) | Self::Exact(rows) => rows,
        }
    }

    /// Takes in a read of page `page` that returned `len` rows.
    ///
    /// A short page pins the last row. A full page at or past the end makes
    /// room for one more row, so the grid reads on. An empty page past the
    /// first means the table has fewer rows than the grid shows, and only a
    /// count can say how many: then this returns `true` and leaves the number
    /// as it is.
    #[must_use = "an empty page asks for a count"]
    pub fn page_read(&mut self, page: u64, len: u64) -> bool {
        let start = page * PAGE_ROWS;
        if len == 0 && page > 0 {
            return true;
        }
        if len < PAGE_ROWS {
            *self = Self::Exact(start + len);
            return false;
        }
        let seen = start + len;
        let more = match *self {
            Self::Unknown => true,
            Self::Estimate(rows) => seen >= rows,
            // A count can go stale while rows are added.
            Self::Exact(rows) => seen > rows,
        };
        if more {
            *self = Self::Estimate(seen + 1);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use RowCount::{Estimate, Exact, Unknown};

    /// The count after reading `page` with `len` rows, and whether it asked
    /// for a count.
    fn read(mut count: RowCount, page: u64, len: u64) -> (RowCount, bool) {
        let ask = count.page_read(page, len);
        (count, ask)
    }

    #[test]
    fn a_short_page_pins_the_last_row() {
        assert_eq!(read(Estimate(1_000_000), 0, 3), (Exact(3), false));
        assert_eq!(read(Estimate(40), 0, 0), (Exact(0), false));
        // Fewer rows than estimated: the end turns up mid-page.
        assert_eq!(read(Estimate(1_000_000), 800, 250), (Exact(400_250), false));
        // More rows than estimated.
        assert_eq!(read(Estimate(600), 1, 450), (Exact(950), false));
    }

    #[test]
    fn a_full_page_at_the_end_makes_room_to_read_on() {
        assert_eq!(read(Estimate(1_000), 1, 500), (Estimate(1_001), false));
        assert_eq!(read(Estimate(200), 0, 500), (Estimate(501), false));
        assert_eq!(read(Unknown, 0, 500), (Estimate(501), false));
        // A full page inside the estimate changes nothing.
        assert_eq!(
            read(Estimate(1_000_000), 0, 500),
            (Estimate(1_000_000), false)
        );
        // A count that ends on a page boundary stays exact.
        assert_eq!(read(Exact(1_000), 1, 500), (Exact(1_000), false));
        assert_eq!(read(Exact(1_000), 2, 500), (Estimate(1_501), false));
    }

    #[test]
    fn an_empty_page_past_the_first_asks_for_a_count() {
        assert_eq!(
            read(Estimate(1_000_000), 1_800, 0),
            (Estimate(1_000_000), true)
        );
        assert_eq!(read(Exact(1_000), 1, 0), (Exact(1_000), true));
    }

    #[test]
    fn rows_is_zero_until_an_estimate() {
        assert_eq!(Unknown.rows(), 0);
        assert_eq!(Estimate(7).rows(), 7);
        assert_eq!(Exact(9).rows(), 9);
    }
}
