//! The conditions of the filter bar, how they group, and the filter they
//! compile to.

use krust_core::{
    model::{ColumnKind, Filter},
    sql::browse::OpKind,
};

/// One condition, shown as a chip.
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

    /// The chip text, such as `status IN paid, pending`.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Joiner {
    And,
    Or,
}

impl Joiner {
    pub fn label(self) -> &'static str {
        match self {
            Self::And => "AND",
            Self::Or => "OR",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::And => Self::Or,
            Self::Or => Self::And,
        }
    }
}

/// One or more items with a joiner between neighbours.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chain<T> {
    first: T,
    rest: Vec<(Joiner, T)>,
}

/// Neighbours in a [`Chain`] that `AND` joins. `OR` stands between runs, as
/// in SQL, where `AND` binds first.
pub struct Run<'a, T> {
    pub items: Vec<&'a T>,
    /// Whether the user needs to see what `AND` binds here: it joins items
    /// beside an `OR`.
    pub outlined: bool,
}

impl<T> Chain<T> {
    fn one(first: T) -> Self {
        Self {
            first,
            rest: Vec::new(),
        }
    }

    fn items(&self) -> impl Iterator<Item = &T> {
        std::iter::once(&self.first).chain(self.rest.iter().map(|(_, item)| item))
    }

    fn item_mut(&mut self, at: usize) -> &mut T {
        match at.checked_sub(1) {
            None => &mut self.first,
            Some(at) => &mut self.rest[at].1,
        }
    }

    /// The runs in order. The bar draws them and [`Chain::filter`] compiles
    /// them, so the picture is what runs.
    pub fn runs(&self) -> Vec<Run<'_, T>> {
        let mut runs = vec![vec![&self.first]];
        for (joiner, item) in &self.rest {
            match (joiner, runs.last_mut()) {
                (Joiner::And, Some(run)) => run.push(item),
                _ => runs.push(vec![item]),
            }
        }
        let mixed = runs.len() > 1;
        runs.into_iter()
            .map(|items| Run {
                outlined: mixed && items.len() > 1,
                items,
            })
            .collect()
    }

    fn filter(&self, of: impl Fn(&T) -> Filter) -> Filter {
        let runs = self.runs().into_iter().map(|run| {
            let items = run.items.into_iter().map(&of).collect();
            all_of(items, Filter::And)
        });
        all_of(runs.collect(), Filter::Or)
    }

    /// The chain without the item at `at`. Its neighbours stay in separate
    /// runs if they were in separate ones.
    fn without(mut self, at: usize) -> Option<Self> {
        let Some(before) = at.checked_sub(1) else {
            if self.rest.is_empty() {
                return None;
            }
            self.first = self.rest.remove(0).1;
            return Some(self);
        };
        let (joiner, _) = self.rest.remove(before);
        if joiner == Joiner::Or
            && let Some((after, _)) = self.rest.get_mut(before)
        {
            *after = Joiner::Or;
        }
        Some(self)
    }
}

/// `filters` in `wrap`, or a single one as it is.
fn all_of(mut filters: Vec<Filter>, wrap: fn(Vec<Filter>) -> Filter) -> Filter {
    if filters.len() == 1 {
        filters.remove(0)
    } else {
        wrap(filters)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Term {
    One(Condition),
    /// Two or more conditions that bind before the terms around them.
    Group(Chain<Condition>),
}

impl Term {
    fn of(chain: Chain<Condition>) -> Self {
        if chain.rest.is_empty() {
            Self::One(chain.first)
        } else {
            Self::Group(chain)
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Group(group) => group.items().count(),
        }
    }

    fn filter(&self) -> Filter {
        match self {
            Self::One(condition) => condition.filter(),
            Self::Group(group) => group.filter(Condition::filter),
        }
    }
}

/// The conditions of the filter bar. Every `chip` below counts the
/// conditions from the start of the bar, through groups.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conditions(Option<Chain<Term>>);

/// Where a chip is: its term, and its place in that term's group.
#[derive(Clone, Copy)]
struct Place {
    term: usize,
    inner: Option<usize>,
}

impl Conditions {
    pub fn terms(&self) -> Option<&Chain<Term>> {
        self.0.as_ref()
    }

    pub fn len(&self) -> usize {
        self.0
            .iter()
            .flat_map(Chain::items)
            .map(Term::len)
            .sum::<usize>()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    fn place(&self, chip: usize) -> Option<Place> {
        let mut inner = chip;
        for (term, item) in self.0.as_ref()?.items().enumerate() {
            if inner < item.len() {
                return Some(Place {
                    term,
                    inner: matches!(item, Term::Group(_)).then_some(inner),
                });
            }
            inner -= item.len();
        }
        None
    }

    fn condition_mut(&mut self, chip: usize) -> Option<&mut Condition> {
        let place = self.place(chip)?;
        match (self.0.as_mut()?.item_mut(place.term), place.inner) {
            (Term::One(condition), _) => Some(condition),
            (Term::Group(group), inner) => Some(group.item_mut(inner?)),
        }
    }

    pub fn get(&self, chip: usize) -> Option<&Condition> {
        self.0
            .iter()
            .flat_map(Chain::items)
            .flat_map(|term| match term {
                Term::One(condition) => vec![condition],
                Term::Group(group) => group.items().collect(),
            })
            .nth(chip)
    }

    /// Adds a condition at the end, joined as the last two terms are.
    pub fn add(&mut self, condition: Condition) {
        let term = Term::One(condition);
        match &mut self.0 {
            None => self.0 = Some(Chain::one(term)),
            Some(chain) => {
                let joiner = chain.rest.last().map_or(Joiner::And, |(joiner, _)| *joiner);
                chain.rest.push((joiner, term));
            }
        }
    }

    pub fn change(&mut self, chip: usize, condition: Condition) {
        if let Some(old) = self.condition_mut(chip) {
            *old = condition;
        }
    }

    pub fn remove(&mut self, chip: usize) {
        let Some(place) = self.place(chip) else {
            return;
        };
        let Some(mut chain) = self.0.take() else {
            return;
        };
        let term = chain.item_mut(place.term);
        let left = match (&*term, place.inner) {
            (Term::Group(group), Some(inner)) => group.clone().without(inner),
            _ => None,
        };
        self.0 = match left {
            Some(group) => {
                *term = Term::of(group);
                Some(chain)
            }
            None => chain.without(place.term),
        };
    }

    /// Switches the joiner in front of `chip`. In front of a group's first
    /// condition that is the one that joins the group.
    pub fn switch(&mut self, chip: usize) {
        let Some(place) = self.place(chip) else {
            return;
        };
        let Some(chain) = &mut self.0 else {
            return;
        };
        let joiner = match (chain.item_mut(place.term), place.inner) {
            (Term::Group(group), Some(inner)) if inner > 0 => Some(&mut group.rest[inner - 1].0),
            _ => place.term.checked_sub(1).map(|at| &mut chain.rest[at].0),
        };
        if let Some(joiner) = joiner {
            *joiner = joiner.other();
        }
    }

    /// Adds a copy after `chip`, joined by `AND`: until the user changes
    /// it, the same rows pass.
    pub fn duplicate(&mut self, chip: usize) {
        let (Some(place), Some(copy)) = (self.place(chip), self.get(chip).cloned()) else {
            return;
        };
        let Some(chain) = &mut self.0 else {
            return;
        };
        match (chain.item_mut(place.term), place.inner) {
            (Term::Group(group), Some(inner)) => group.rest.insert(inner, (Joiner::And, copy)),
            _ => chain
                .rest
                .insert(place.term, (Joiner::And, Term::One(copy))),
        }
    }

    /// Whether `chip` stands outside a group and has a term after it.
    pub fn can_group(&self, chip: usize) -> bool {
        self.place(chip).is_some_and(|place| {
            place.inner.is_none()
                && self
                    .0
                    .as_ref()
                    .is_some_and(|chain| place.term < chain.rest.len())
        })
    }

    pub fn in_group(&self, chip: usize) -> bool {
        self.place(chip).is_some_and(|place| place.inner.is_some())
    }

    /// Puts `chip` and the term after it in one group. A group that follows
    /// takes the chip in.
    pub fn group_with_next(&mut self, chip: usize) {
        if !self.can_group(chip) {
            return;
        }
        let (Some(place), Some(first)) = (self.place(chip), self.get(chip).cloned()) else {
            return;
        };
        let Some(chain) = &mut self.0 else {
            return;
        };
        let (joiner, next) = chain.rest.remove(place.term);
        let rest = match next {
            Term::One(condition) => vec![(joiner, condition)],
            Term::Group(group) => {
                let mut rest = group.rest;
                rest.insert(0, (joiner, group.first));
                rest
            }
        };
        *chain.item_mut(place.term) = Term::Group(Chain { first, rest });
    }

    /// Takes the outline off the group around `chip`.
    pub fn ungroup(&mut self, chip: usize) {
        let Some(place) = self.place(chip) else {
            return;
        };
        let Some(chain) = &mut self.0 else {
            return;
        };
        let Term::Group(group) = chain.item_mut(place.term).clone() else {
            return;
        };
        *chain.item_mut(place.term) = Term::One(group.first);
        let rest = group.rest.into_iter();
        chain.rest.splice(
            place.term..place.term,
            rest.map(|(joiner, condition)| (joiner, Term::One(condition))),
        );
    }

    /// The rows the grid shows: those that pass the conditions and the quick
    /// search.
    pub fn filter(&self, search: Option<Filter>) -> Option<Filter> {
        let conditions = self.0.as_ref().map(|chain| chain.filter(Term::filter));
        match (conditions, search) {
            (Some(conditions), Some(search)) => Some(Filter::And(vec![conditions, search])),
            (conditions, search) => conditions.or(search),
        }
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

    /// Conditions from words such as `a AND b OR c`, each `<column> = 1`.
    fn bar(words: &str) -> Conditions {
        let mut bar = Conditions::default();
        for (at, word) in words.split(' ').enumerate() {
            match word {
                "AND" | "OR" => {}
                column => {
                    bar.add(condition(column, OpKind::Eq, "1"));
                    let joiner = at.checked_sub(1).and_then(|at| words.split(' ').nth(at));
                    let last = bar.0.as_mut().and_then(|chain| chain.rest.last_mut());
                    if let (Some(joiner), Some((last, _))) = (joiner, last) {
                        *last = if joiner == "OR" {
                            Joiner::Or
                        } else {
                            Joiner::And
                        };
                    }
                }
            }
        }
        bar
    }

    /// The bar as drawn: `( )` around a group, `[ ]` around an outlined run.
    fn drawn(bar: &Conditions) -> String {
        fn level<T>(chain: &Chain<T>, item: impl Fn(&T) -> String) -> String {
            let runs = chain.runs().into_iter().map(|run| {
                let items: Vec<String> = run.items.into_iter().map(&item).collect();
                let items = items.join(" AND ");
                if run.outlined {
                    format!("[{items}]")
                } else {
                    items
                }
            });
            runs.collect::<Vec<_>>().join(" OR ")
        }
        bar.terms().map_or(String::new(), |chain| {
            level(chain, |term| match term {
                Term::One(condition) => condition.column.clone(),
                Term::Group(group) => format!("({})", level(group, |c| c.column.clone())),
            })
        })
    }

    /// Whether a row passes: `row` names the columns that hold 1.
    fn passes(filter: &Filter, row: &str) -> bool {
        match filter {
            Filter::And(all) => all.iter().all(|filter| passes(filter, row)),
            Filter::Or(any) => any.iter().any(|filter| passes(filter, row)),
            Filter::Cond { column, .. } => row.contains(column.as_str()),
        }
    }

    /// Every way to set the columns `a` to `d`.
    fn rows() -> impl Iterator<Item = String> {
        (0..16).map(|bits: usize| {
            let named = "abcd".chars().enumerate();
            named
                .filter(|(at, _)| bits & (1 << at) != 0)
                .map(|(_, name)| name)
                .collect()
        })
    }

    /// Checks the rows of `bar` against Rust's own `&&` and `||`.
    #[track_caller]
    fn selects(bar: &Conditions, expected: fn(bool, bool, bool, bool) -> bool) {
        let filter = bar.filter(None).unwrap();
        for row in rows() {
            let has = |column: char| row.contains(column);
            assert_eq!(
                passes(&filter, &row),
                expected(has('a'), has('b'), has('c'), has('d')),
                "row {row:?} of {}",
                drawn(bar)
            );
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
            "status IN paid, pending"
        );
        assert_eq!(
            condition("note", OpKind::IsNull, "x").chip(),
            "note IS NULL"
        );
    }

    #[test]
    fn and_binds_before_or_and_the_outline_shows_it() {
        let mixed = bar("a AND b OR c");
        assert_eq!(drawn(&mixed), "[a AND b] OR c");
        selects(&mixed, |a, b, c, _| a && b || c);

        let mixed = bar("a OR b AND c OR d");
        assert_eq!(drawn(&mixed), "a OR [b AND c] OR d");
        selects(&mixed, |a, b, c, d| a || b && c || d);

        // One joiner throughout needs no outline.
        let all = bar("a AND b AND c");
        assert_eq!(drawn(&all), "a AND b AND c");
        selects(&all, |a, b, c, _| a && b && c);
        let any = bar("a OR b OR c");
        assert_eq!(drawn(&any), "a OR b OR c");
        selects(&any, |a, b, c, _| a || b || c);
    }

    #[test]
    fn a_group_binds_before_the_terms_around_it() {
        let mut grouped = bar("a AND b OR c");
        grouped.group_with_next(1);
        assert_eq!(drawn(&grouped), "a AND (b OR c)");
        selects(&grouped, |a, b, c, _| a && (b || c));

        let mut two = bar("a OR b AND c OR d");
        two.group_with_next(0);
        two.group_with_next(2);
        assert_eq!(drawn(&two), "(a OR b) AND (c OR d)");
        selects(&two, |a, b, c, d| (a || b) && (c || d));
    }

    #[test]
    fn a_chip_joins_the_group_that_follows_it() {
        let mut bar = bar("a AND b OR c OR d");
        bar.group_with_next(1);
        assert_eq!(drawn(&bar), "[a AND (b OR c)] OR d");
        bar.group_with_next(0);
        assert_eq!(drawn(&bar), "([a AND b] OR c) OR d");
        selects(&bar, |a, b, c, d| (a && b || c) || d);
    }

    #[test]
    fn group_with_next_needs_a_term_after_the_chip_and_no_group_around_it() {
        let mut bar = bar("a AND b OR c");
        bar.group_with_next(0);
        assert_eq!(drawn(&bar), "(a AND b) OR c");
        let offered: Vec<bool> = (0..4).map(|chip| bar.can_group(chip)).collect();
        assert_eq!(offered, [false, false, false, false]);
        let grouped: Vec<bool> = (0..4).map(|chip| bar.in_group(chip)).collect();
        assert_eq!(grouped, [true, true, false, false]);
        let before = bar.clone();
        for chip in 0..4 {
            bar.group_with_next(chip);
        }
        assert_eq!(bar, before);
    }

    #[test]
    fn ungroup_puts_the_conditions_back_in_their_order() {
        let flat = bar("a AND b OR c AND d");
        let mut bar = flat.clone();
        bar.group_with_next(1);
        assert_eq!(drawn(&bar), "a AND (b OR c) AND d");
        bar.ungroup(2);
        assert_eq!(bar, flat);
        bar.ungroup(0);
        assert_eq!(bar, flat, "a chip outside a group has none to undo");
    }

    #[test]
    fn switching_a_joiner_changes_only_that_one() {
        let mut bar = bar("a AND b OR c");
        bar.switch(2);
        assert_eq!(drawn(&bar), "a AND b AND c");
        bar.switch(1);
        assert_eq!(drawn(&bar), "a OR [b AND c]");
        // Nothing stands in front of the first chip.
        let before = bar.clone();
        bar.switch(0);
        assert_eq!(bar, before);

        // In front of a group, and inside it.
        bar.group_with_next(1);
        bar.switch(1);
        assert_eq!(drawn(&bar), "a AND (b AND c)");
        bar.switch(2);
        assert_eq!(drawn(&bar), "a AND (b OR c)");
    }

    #[test]
    fn removing_a_condition_leaves_the_other_runs_as_they_were() {
        let removed = |words: &str, chip: usize| {
            let mut bar = bar(words);
            bar.remove(chip);
            drawn(&bar)
        };
        assert_eq!(removed("a AND b OR c", 0), "b OR c");
        assert_eq!(removed("a AND b OR c", 1), "a OR c");
        assert_eq!(removed("a AND b OR c", 2), "a AND b");
        assert_eq!(removed("a OR b AND c", 1), "a OR c");
        assert_eq!(removed("a", 0), "");
        assert_eq!(removed("a", 1), "a");
    }

    #[test]
    fn a_group_left_with_one_condition_becomes_a_plain_one() {
        let mut bar = bar("a AND b OR c OR d");
        bar.group_with_next(1);
        let grouped = bar.clone();
        bar.remove(2);
        assert_eq!(drawn(&bar), "[a AND b] OR d");
        assert!(!bar.in_group(1));

        let mut bar = grouped;
        bar.remove(0);
        assert_eq!(drawn(&bar), "(b OR c) OR d");
        bar.remove(0);
        bar.remove(0);
        bar.remove(0);
        assert!(bar.is_empty());
        assert_eq!(bar.filter(None), None);
    }

    #[test]
    fn a_duplicate_passes_the_same_rows_until_it_changes() {
        let flat = bar("a OR b AND c OR d");
        let grouped = |chip: usize| {
            let mut bar = flat.clone();
            bar.group_with_next(chip);
            bar
        };
        for original in [flat.clone(), grouped(0), grouped(1)] {
            for chip in 0..original.len() {
                let mut copied = original.clone();
                copied.duplicate(chip);
                assert_eq!(copied.len(), original.len() + 1);
                assert_eq!(copied.get(chip + 1), original.get(chip));
                assert_eq!(copied.in_group(chip + 1), original.in_group(chip));
                let (before, after) = (original.filter(None), copied.filter(None));
                for row in rows() {
                    assert_eq!(
                        passes(before.as_ref().unwrap(), &row),
                        passes(after.as_ref().unwrap(), &row),
                        "row {row:?} of {}",
                        drawn(&copied)
                    );
                }
            }
        }
    }

    #[test]
    fn a_new_condition_joins_as_the_last_two_terms_do() {
        let mut one = bar("a");
        one.add(condition("b", OpKind::Eq, "1"));
        assert_eq!(drawn(&one), "a AND b");
        let mut any = bar("a OR b");
        any.add(condition("c", OpKind::Eq, "1"));
        assert_eq!(drawn(&any), "a OR b OR c");
        // The joiner inside a group is not the last one of the bar.
        let mut grouped = bar("a AND b OR c");
        grouped.group_with_next(1);
        grouped.add(condition("d", OpKind::Eq, "1"));
        assert_eq!(drawn(&grouped), "a AND (b OR c) AND d");
    }

    #[test]
    fn a_change_replaces_one_condition_also_in_a_group() {
        let mut bar = bar("a AND b OR c");
        bar.group_with_next(1);
        bar.change(2, condition("d", OpKind::Gt, "5"));
        assert_eq!(drawn(&bar), "a AND (b OR d)");
        assert_eq!(bar.get(2), Some(&condition("d", OpKind::Gt, "5")));
        bar.change(0, condition("c", OpKind::Eq, "1"));
        assert_eq!(drawn(&bar), "c AND (b OR d)");
    }

    #[test]
    fn conditions_and_search_combine_into_one_filter() {
        let eq = |column: &str| cond(column, Op::Eq("1".into()));
        let search = Filter::Or(vec![cond("note", Op::Contains("x".into()))]);
        assert_eq!(Conditions::default().filter(None), None);
        assert_eq!(
            Conditions::default().filter(Some(search.clone())),
            Some(search.clone())
        );
        assert_eq!(bar("a").filter(None), Some(eq("a")));
        // The search narrows a mixed filter as a whole.
        assert_eq!(
            bar("a AND b OR c").filter(Some(search.clone())),
            Some(Filter::And(vec![
                Filter::Or(vec![Filter::And(vec![eq("a"), eq("b")]), eq("c")]),
                search,
            ]))
        );
    }
}
