//! Undo and redo by snapshot: each step holds the state it started from.

/// The most steps kept. The oldest goes first.
const MAX_STEPS: usize = 200;

/// The steps the user can take back, and the ones taken back since.
#[derive(Clone, Debug)]
pub struct History<T> {
    undo: Vec<Step<T>>,
    redo: Vec<Step<T>>,
}

#[derive(Clone, Debug)]
struct Step<T> {
    /// What the step did, to follow "Undo" or "Redo": `delete row`.
    label: String,
    /// The state on the other side of the step.
    state: T,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }
}

impl<T> History<T> {
    /// Records a step that began at `before`. A new step drops the ones
    /// that wait for redo.
    pub fn record(&mut self, label: impl Into<String>, before: T) {
        self.redo.clear();
        if self.undo.len() == MAX_STEPS {
            self.undo.remove(0);
        }
        self.undo.push(Step {
            label: label.into(),
            state: before,
        });
    }

    /// Takes `state` back over the last step. Returns `false` when there is
    /// none.
    pub fn undo(&mut self, state: &mut T) -> bool {
        Self::cross(&mut self.undo, &mut self.redo, state)
    }

    /// Takes `state` forward over the last step taken back. Returns `false`
    /// when there is none.
    pub fn redo(&mut self, state: &mut T) -> bool {
        Self::cross(&mut self.redo, &mut self.undo, state)
    }

    fn cross(from: &mut Vec<Step<T>>, to: &mut Vec<Step<T>>, state: &mut T) -> bool {
        let Some(mut step) = from.pop() else {
            return false;
        };
        std::mem::swap(&mut step.state, state);
        to.push(step);
        true
    }

    /// What undo would take back.
    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|step| step.label.as_str())
    }

    /// What redo would do again.
    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|step| step.label.as_str())
    }

    pub fn is_empty(&self) -> bool {
        self.undo.is_empty() && self.redo.is_empty()
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_go_back_and_forward_in_order() {
        let mut history = History::default();
        let mut state = 1;
        for (label, next) in [("two", 2), ("three", 3)] {
            history.record(label, state);
            state = next;
        }
        assert_eq!(history.undo_label(), Some("three"));
        assert!(history.undo(&mut state));
        assert_eq!((state, history.undo_label()), (2, Some("two")));
        assert_eq!(history.redo_label(), Some("three"));
        assert!(history.undo(&mut state));
        assert!(!history.undo(&mut state));
        assert_eq!(state, 1);
        assert!(history.redo(&mut state) && history.redo(&mut state));
        assert!(!history.redo(&mut state));
        assert_eq!(state, 3);
    }

    #[test]
    fn a_new_step_drops_the_redo_steps() {
        let mut history = History::default();
        history.record("two", 1);
        let mut state = 2;
        history.undo(&mut state);
        history.record("nine", state);
        assert_eq!(history.redo_label(), None);
        assert_eq!(history.undo_label(), Some("nine"));
    }

    #[test]
    fn the_oldest_step_goes_past_the_limit() {
        let mut history = History::default();
        for n in 0..MAX_STEPS + 5 {
            history.record("step", n);
        }
        let mut state = MAX_STEPS + 5;
        while history.undo(&mut state) {}
        assert_eq!(state, 5);
    }
}
