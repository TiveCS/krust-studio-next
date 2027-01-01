//! Asks before a close drops edits that wait for Review & apply.

use std::rc::Rc;

use gpui_kit::component::{
    Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    label::Label,
    v_flex,
};
use gpui_kit::*;

use crate::theme::Palette;

/// What the dialog says.
pub struct Discard {
    pub title: SharedString,
    pub detail: SharedString,
    /// The danger button, such as "Discard and close".
    pub action: &'static str,
}

/// Opens the dialog. The danger button closes it and runs `discard`;
/// Cancel and Escape only close it.
pub fn confirm(
    text: Discard,
    window: &mut Window,
    cx: &mut App,
    discard: impl Fn(&mut Window, &mut App) + 'static,
) {
    let discard = Rc::new(discard);
    window.open_dialog(cx, move |surface, _, cx| {
        let palette = Palette::of(cx);
        let discard = discard.clone();
        surface.w(px(440.)).p_0().close_button(false).child(
            v_flex()
                .id("discard-dialog")
                .test_support()
                .aria_label(text.title.clone())
                .w_full()
                .text_size(px(13.))
                .child(
                    v_flex()
                        .px_5()
                        .pt_5()
                        .pb_4()
                        .gap_2()
                        .child(
                            Label::new(text.title.clone())
                                .text_size(px(14.))
                                .font_weight(FontWeight::MEDIUM),
                        )
                        .child(
                            div()
                                .id("discard-detail")
                                .test_support()
                                .aria_label(text.detail.clone())
                                .child(Label::new(text.detail.clone()).text_color(palette.muted)),
                        ),
                )
                .child(
                    h_flex()
                        .px_5()
                        .h(px(56.))
                        .gap_2()
                        .justify_end()
                        .border_t_1()
                        .border_color(palette.border)
                        .child(
                            Button::new("discard-cancel")
                                .label("Cancel")
                                .small()
                                .ghost()
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("discard-confirm")
                                .label(text.action)
                                .small()
                                .danger()
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    discard(window, cx);
                                }),
                        ),
                ),
        )
    });
}
