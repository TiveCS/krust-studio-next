/// A row filter as a tree. A dialect compiles it into a `WHERE` clause with
/// bound parameters, so user values never reach the SQL text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filter {
    /// Every child matches. An empty `And` matches every row.
    And(Vec<Filter>),
    /// Any child matches. An empty `Or` matches no row.
    Or(Vec<Filter>),
    Cond {
        column: String,
        op: Op,
    },
}

/// A test on one column. Values are text, and the database casts each one to
/// the column type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    IsNull,
    IsNotNull,
    Eq(String),
    Ne(String),
    Lt(String),
    Le(String),
    Gt(String),
    Ge(String),
    /// Equals one of the values. An empty list matches no row.
    In(Vec<String>),
    /// The column's text contains the value, ignoring case.
    Contains(String),
    /// The column's text starts with the value, ignoring case.
    StartsWith(String),
    /// The column's text ends with the value, ignoring case.
    EndsWith(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sort {
    pub column: String,
    pub direction: Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Asc,
    Desc,
}
