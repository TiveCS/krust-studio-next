use crate::model::{Column, ColumnKind, Filter, Op};

/// A filter operator before the user types its value: what the filter
/// builder offers for a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpKind {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
    StartsWith,
    EndsWith,
    In,
    IsNull,
    IsNotNull,
}

impl OpKind {
    /// The operators that suit a column of `kind`, the usual one first.
    pub fn for_kind(kind: ColumnKind) -> &'static [OpKind] {
        use OpKind::*;
        match kind {
            ColumnKind::Integer
            | ColumnKind::Decimal
            | ColumnKind::Float
            | ColumnKind::Temporal => &[Eq, Ne, Lt, Le, Gt, Ge, In, IsNull, IsNotNull],
            ColumnKind::Text => &[
                Contains, Eq, Ne, StartsWith, EndsWith, In, IsNull, IsNotNull,
            ],
            ColumnKind::Bool | ColumnKind::Binary => &[Eq, Ne, IsNull, IsNotNull],
            ColumnKind::Uuid => &[Eq, Ne, In, IsNull, IsNotNull],
            // `json` has no equality operator, so only its text is searched.
            ColumnKind::Json => &[Contains, IsNull, IsNotNull],
            ColumnKind::Array => &[Contains, Eq, IsNull, IsNotNull],
            ColumnKind::Other => &[Eq, Ne, Contains, IsNull, IsNotNull],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Ne => "≠",
            Self::Lt => "<",
            Self::Le => "≤",
            Self::Gt => ">",
            Self::Ge => "≥",
            Self::Contains => "contains",
            Self::StartsWith => "starts with",
            Self::EndsWith => "ends with",
            Self::In => "is one of",
            Self::IsNull => "is NULL",
            Self::IsNotNull => "is not NULL",
        }
    }

    pub fn takes_value(self) -> bool {
        !matches!(self, Self::IsNull | Self::IsNotNull)
    }

    /// The operator with its value. [`OpKind::In`] takes a comma-separated
    /// list; an operator without a value ignores `value`.
    pub fn with_value(self, value: &str) -> Op {
        let value = value.to_owned();
        match self {
            Self::Eq => Op::Eq(value),
            Self::Ne => Op::Ne(value),
            Self::Lt => Op::Lt(value),
            Self::Le => Op::Le(value),
            Self::Gt => Op::Gt(value),
            Self::Ge => Op::Ge(value),
            Self::Contains => Op::Contains(value),
            Self::StartsWith => Op::StartsWith(value),
            Self::EndsWith => Op::EndsWith(value),
            Self::In => Op::In(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned)
                    .collect(),
            ),
            Self::IsNull => Op::IsNull,
            Self::IsNotNull => Op::IsNotNull,
        }
    }
}

/// Quick search: the rows where any text column contains `text`, ignoring
/// case. `None` for blank text, or when the table has no text column.
pub fn search_filter(columns: &[Column], text: &str) -> Option<Filter> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let conditions: Vec<Filter> = columns
        .iter()
        .filter(|column| column.kind == ColumnKind::Text)
        .map(|column| Filter::Cond {
            column: column.name.clone(),
            op: Op::Contains(text.to_owned()),
        })
        .collect();
    (!conditions.is_empty()).then_some(Filter::Or(conditions))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [ColumnKind; 11] = [
        ColumnKind::Bool,
        ColumnKind::Integer,
        ColumnKind::Decimal,
        ColumnKind::Float,
        ColumnKind::Text,
        ColumnKind::Json,
        ColumnKind::Temporal,
        ColumnKind::Uuid,
        ColumnKind::Binary,
        ColumnKind::Array,
        ColumnKind::Other,
    ];

    #[test]
    fn every_kind_offers_null_tests_and_a_value_test() {
        for kind in KINDS {
            let ops = OpKind::for_kind(kind);
            assert!(ops.contains(&OpKind::IsNull), "{kind:?}");
            assert!(ops.contains(&OpKind::IsNotNull), "{kind:?}");
            assert!(ops[0].takes_value(), "{kind:?} starts with a value test");
        }
    }

    #[test]
    fn operators_follow_the_column_kind() {
        let ordered = OpKind::for_kind(ColumnKind::Integer);
        assert!(ordered.contains(&OpKind::Gt) && ordered.contains(&OpKind::In));
        assert!(!ordered.contains(&OpKind::Contains));
        assert_eq!(OpKind::for_kind(ColumnKind::Text)[0], OpKind::Contains);
        assert!(!OpKind::for_kind(ColumnKind::Text).contains(&OpKind::Lt));
        assert!(!OpKind::for_kind(ColumnKind::Bool).contains(&OpKind::Gt));
        assert!(!OpKind::for_kind(ColumnKind::Json).contains(&OpKind::Eq));
        assert_eq!(
            OpKind::for_kind(ColumnKind::Temporal),
            OpKind::for_kind(ColumnKind::Integer)
        );
    }

    #[test]
    fn values_become_the_operators_values() {
        assert_eq!(OpKind::Eq.with_value("42"), Op::Eq("42".into()));
        assert_eq!(OpKind::Eq.with_value(""), Op::Eq("".into()));
        assert_eq!(
            OpKind::Ge.with_value("2026-12-01"),
            Op::Ge("2026-12-01".into())
        );
        assert_eq!(
            OpKind::Contains.with_value("50%"),
            Op::Contains("50%".into())
        );
        assert_eq!(
            OpKind::In.with_value(" paid, pending ,,refunded "),
            Op::In(vec!["paid".into(), "pending".into(), "refunded".into()])
        );
        assert_eq!(OpKind::IsNull.with_value("ignored"), Op::IsNull);
        assert!(!OpKind::IsNotNull.takes_value());
    }

    #[test]
    fn search_looks_in_every_text_column() {
        let column = |name: &str, kind| Column {
            name: name.into(),
            db_type: String::new(),
            kind,
        };
        let columns = [
            column("id", ColumnKind::Integer),
            column("name", ColumnKind::Text),
            column("doc", ColumnKind::Json),
            column("email", ColumnKind::Text),
        ];
        let contains = |name: &str| Filter::Cond {
            column: name.into(),
            op: Op::Contains("Ann".into()),
        };
        assert_eq!(
            search_filter(&columns, "  Ann "),
            Some(Filter::Or(vec![contains("name"), contains("email")]))
        );
        assert_eq!(search_filter(&columns, "   "), None);
        assert_eq!(search_filter(&columns[..1], "Ann"), None);
    }
}
