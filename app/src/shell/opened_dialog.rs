//! Names an open dialog for a call that may end after the user closed it,
//! opened another one, or moved its tab to another window.

use gpui_kit::component::{WindowExt as _, dialog::DialogId};
use gpui_kit::*;

/// A dialog and the window it is in: each window counts its own.
pub(crate) struct OpenedDialog {
    window: AnyWindowHandle,
    id: DialogId,
}

impl OpenedDialog {
    pub fn new(id: DialogId, window: &Window) -> Self {
        Self {
            window: window.window_handle(),
            id,
        }
    }

    /// Closes this dialog and no other one.
    pub fn close(&self, window: &mut Window, cx: &mut App) {
        if window.window_handle() == self.window {
            window.close_dialog_by_id(self.id, cx);
        }
    }
}
