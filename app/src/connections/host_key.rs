use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    label::Label,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::ssh::HostKey;

use crate::theme::{Palette, lucide};

pub fn confirm(
    key: HostKey,
    known_hosts_path: PathBuf,
    window: &mut Window,
    cx: &mut App,
    on_trust: impl Fn(&mut Window, &mut App) + 'static,
    on_cancel: impl Fn(&mut Window, &mut App) + 'static,
) {
    let on_trust = Rc::new(on_trust);
    let on_cancel = Rc::new(on_cancel);
    window.open_dialog(cx, move |surface, _, cx| {
        let palette = Palette::of(cx);
        let mono = cx.theme().mono_font_family.clone();
        let on_trust = Rc::clone(&on_trust);
        let on_cancel = Rc::clone(&on_cancel);
        let detail = format!(
            "First time connecting to {}:{}. Check that this fingerprint matches your server before trusting it.",
            key.host, key.port
        );
        let note = format!("Trusting saves this key to {}.", known_hosts_path.display());

        surface.w(px(500.)).p_0().close_button(false).child(
            v_flex()
                .id("host-key-dialog")
                .test_support()
                .aria_label("Trust SSH host key?")
                .w_full()
                .text_color(palette.text)
                .text_size(px(13.))
                .child(
                    v_flex()
                        .px_5()
                        .pt_5()
                        .pb_4()
                        .gap_3()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    lucide("shield-alert")
                                        .size(px(18.))
                                        .text_color(palette.warning),
                                )
                                .child(
                                    Label::new("Trust SSH host key?")
                                        .text_size(px(14.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text),
                                ),
                        )
                        .child(Label::new(detail).text_color(palette.muted))
                        .child(
                            v_flex()
                                .p_3()
                                .gap_1()
                                .rounded(px(6.))
                                .bg(palette.elevated)
                                .border_1()
                                .border_color(palette.border)
                                .font_family(mono)
                                .text_size(px(12.))
                                .child(
                                    div()
                                        .id("host-key-algorithm")
                                        .test_support()
                                        .aria_label(key.algorithm.clone())
                                        .text_color(palette.muted)
                                        .child(key.algorithm.clone()),
                                )
                                .child(
                                    div()
                                        .id("host-key-fingerprint")
                                        .test_support()
                                        .aria_label(key.fingerprint.clone())
                                        .text_color(palette.text)
                                        .child(key.fingerprint.clone()),
                                ),
                        )
                        .child(
                            Label::new(note)
                                .text_size(px(12.))
                                .text_color(palette.muted),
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
                            Button::new("host-key-cancel")
                                .label("Cancel")
                                .small()
                                .ghost()
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    on_cancel(window, cx);
                                }),
                        )
                        .child(
                            Button::new("host-key-trust")
                                .label("Trust and connect")
                                .small()
                                .primary()
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    on_trust(window, cx);
                                }),
                        ),
                ),
        )
    });
}

pub fn render_inline_prompt(
    key: &HostKey,
    known_hosts_path: Option<&Path>,
    palette: &Palette,
    mono: SharedString,
    on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_trust: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let heading = format!("Unknown SSH host key for {}:{}", key.host, key.port);
    let path_note =
        known_hosts_path.map(|path| format!("Trusting saves this key to {}.", path.display()));

    v_flex()
        .id("host-key-prompt")
        .test_support()
        .aria_label(heading.clone())
        .mx_5()
        .mb_3()
        .p_3()
        .gap_2()
        .rounded(px(6.))
        .bg(palette.warning.opacity(0.08))
        .border_1()
        .border_color(palette.warning.opacity(0.4))
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    lucide("shield-alert")
                        .size(px(15.))
                        .text_color(palette.warning),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        Label::new(heading)
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.warning),
                    ),
                )
                .child(
                    Button::new("host-key-cancel")
                        .label("Cancel")
                        .small()
                        .ghost()
                        .on_click(on_cancel),
                )
                .child(
                    Button::new("host-key-trust")
                        .label("Trust and test")
                        .small()
                        .primary()
                        .on_click(on_trust),
                ),
        )
        .child(
            h_flex()
                .px_2()
                .py(px(5.))
                .gap_2()
                .rounded(px(4.))
                .bg(palette.elevated)
                .border_1()
                .border_color(palette.border)
                .font_family(mono)
                .text_size(px(12.))
                .child(
                    div()
                        .id("host-key-algorithm")
                        .test_support()
                        .aria_label(key.algorithm.clone())
                        .text_color(palette.muted)
                        .child(key.algorithm.clone()),
                )
                .child(
                    div()
                        .id("host-key-fingerprint")
                        .test_support()
                        .aria_label(key.fingerprint.clone())
                        .text_color(palette.text)
                        .child(key.fingerprint.clone()),
                ),
        )
        .when_some(path_note, |prompt, note| {
            prompt.child(
                Label::new(note)
                    .text_size(px(11.))
                    .text_color(palette.muted),
            )
        })
}
