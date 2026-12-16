//! The conditions of the filter builder, and the filter they compile to.

use krust_core::{
    model::{ColumnKind, Filter},
    sql::browse::OpKind,
};

/// One applied condition, shown as a chip in the toolbar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Condition {
    pub column: String,
    pub op: OpKind,
    pub value: String,
}

impl Condition {
    pub fn filter(&self) -> Filter {
        Filter::Cond {
            column: self.column.clone(),
            op: self.op.with_value(&self.value),
        }
    }

    /// The chip text, such as `status is one of paid, pending`.
    pub fn chip(&self) -> String {
        if self.op.takes_value() {
            format!("{} {} {}", self.column, self.op.label(), self.value)
        } else {
            format!("{} {}", self.column, self.op.label())
        }
    }
}

/// The operator a condition takes when its column changes from `from` to
/// `to`. An operator the user chose stays when the new column takes it, but
/// the old column's usual one gives way to the new column's, so moving from
/// `id` (`=`) to a text column starts on "contains".
pub fn op_for_new_column(op: OpKind, from: ColumnKind, to: ColumnKind) -> OpKind {
    let usual = OpKind::for_kind(to);
    if op == OpKind::for_kind(from)[0] || !usual.contains(&op) {
        usual[0]
    } else {
        op
    }
}

/// How the conditions combine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Match {
    #[default]
    All,
    Any,
}

/// The rows the grid shows: those that pass the conditions and the quick
/// search.
pub fn combine(conditions: &[Condition], how: Match, search: Option<Filter>) -> Option<Filter> {
    let mut filters: Vec<Filter> = conditions.iter().map(Condition::filter).collect();
    let conditions = match (filters.len(), how) {
        (0, _) => None,
        (1, _) => filters.pop(),
        (_, Match::All) => Some(Filter::And(filters)),
        (_, Match::Any) => Some(Filter::Or(filters)),
    };
    match (conditions, search) {
        (Some(conditions), Some(search)) => Some(Filter::And(vec![conditions, search])),
        (conditions, search) => conditions.or(search),
    }
}

#[cfg(test)]
mod tests {
    use krust_core::model::Op;

    use super::*;

    fn condition(column: &str, op: OpKind, value: &str) -> Condition {
        Condition {
            column: column.into(),
            op,
            value: value.into(),
        }
    }

    fn cond(column: &str, op: Op) -> Filter {
        Filter::Cond {
            column: column.into(),
            op,
        }
    }

    #[test]
    fn a_text_column_starts_on_contains_and_a_number_column_on_equals() {
        use ColumnKind::{Integer, Text};
        // The usual operator follows the column.
        assert_eq!(
            op_for_new_column(OpKind::Eq, Integer, Text),
            OpKind::Contains
        );
        assert_eq!(
            op_for_new_column(OpKind::Contains, Text, Integer),
            OpKind::Eq
        );
        // A chosen operator stays while the new column takes it.
        assert_eq!(op_for_new_column(OpKind::Eq, Text, Text), OpKind::Eq);
        assert_eq!(op_for_new_column(OpKind::Gt, Integer, Integer), OpKind::Gt);
        assert_eq!(
            op_for_new_column(OpKind::IsNull, Integer, Text),
            OpKind::IsNull
        );
        // One the new column lacks gives way to its usual one.
        assert_eq!(
            op_for_new_column(OpKind::StartsWith, Text, Integer),
            OpKind::Eq
        );
    }

    #[test]
    fn chips_name_the_column_the_operator_and_the_value() {
        assert_eq!(
            condition("status", OpKind::In, "paid, pending").chip(),
            "status is one of paid, pending"
        );
        assert_eq!(
            condition("note", OpKind::IsNull, "x").chip(),
            "note is NULL"
        );
    }

    #[test]
    fn conditions_and_search_combine_into_one_filter() {
        let paid = condition("status", OpKind::Eq, "paid");
        let big = condition("total", OpKind::Gt, "100");
        let search = Filter::Or(vec![cond("note", Op::Contains("x".into()))]);
        assert_eq!(combine(&[], Match::All, None), None);
        assert_eq!(
            combine(std::slice::from_ref(&paid), Match::Any, None),
            Some(cond("status", Op::Eq("paid".into())))
        );
        assert_eq!(
            combine(&[paid.clone(), big.clone()], Match::Any, None),
            Some(Filter::Or(vec![
                cond("status", Op::Eq("paid".into())),
                cond("total", Op::Gt("100".into())),
            ]))
        );
        assert_eq!(
            combine(&[paid.clone(), big], Match::All, Some(search.clone())),
            Some(Filter::And(vec![
                Filter::And(vec![
                    cond("status", Op::Eq("paid".into())),
                    cond("total", Op::Gt("100".into())),
                ]),
                search.clone(),
            ]))
        );
        assert_eq!(combine(&[], Match::All, Some(search.clone())), Some(search));
    }
}
