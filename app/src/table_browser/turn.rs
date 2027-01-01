//! A table tab runs one apply at a time. See [`Turn`].

use std::rc::{Rc, Weak};

use gpui_kit::SharedString;

/// What an apply changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    Rows,
    Structure,
}

impl Work {
    /// Why another apply did not start.
    pub fn refusal(self) -> SharedString {
        match self {
            Self::Rows => {
                "Nothing was changed: an apply of changes to rows still ran on this table."
            }
            Self::Structure => {
                "Nothing was changed: an apply of structure changes still ran on this table."
            }
        }
        .into()
    }
}

/// The turn to apply in a table tab, which one apply has from the click until
/// the tab has taken its result in. The SQL of a second one could name a
/// column that the first one renames, and write to the column that took the
/// name. The draft of the structure does not change under an apply of it.
#[derive(Default)]
pub struct Turn(Weak<Work>);

impl Turn {
    /// The apply that runs.
    pub fn now(&self) -> Option<Work> {
        self.0.upgrade().map(|work| *work)
    }

    /// Gives the turn to `work` for as long as the result is held, or says
    /// which apply has it.
    pub fn take(&mut self, work: Work) -> Result<Rc<Work>, Work> {
        if let Some(running) = self.now() {
            return Err(running);
        }
        let held = Rc::new(work);
        self.0 = Rc::downgrade(&held);
        Ok(held)
    }
}
