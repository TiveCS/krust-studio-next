//! Renames a saved connection from its right-click menu (`F4b`). Only the
//! name changes; the session, the tabs and the keychain entries stay.

use gpui_kit::component::{
    Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{connections::PasswordChange, model::ConnectionId};

use crate::{AppState, theme::Palette};

pub struct RenameDialog {
    state: AppState,
    id: ConnectionId,
    name: Entity<InputState>,
    error: Option<SharedString>,
    _events: Subscription,
}

impl RenameDialog {
    /// Opens the dialog for connection `id`, with its name selected.
    pub fn open(
        state: AppState,
        id: ConnectionId,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        let current = state.connections.read(cx).get(&id)?.name.clone();
        let dialog =
            cx.new(|cx| {
                let name = cx.new(|cx| InputState::new(window, cx).default_value(current));
                let events =
                    cx.subscribe_in(&name, window, |this: &mut Self, _, event, window, cx| {
                        match event {
                            InputEvent::PressEnter { .. } => this.save(window, cx),
                            InputEvent::Change if this.error.take().is_some() => cx.notify(),
                            _ => {}
                        }
                    });
                Self {
                    state,
                    id,
                    name,
                    error: None,
                    _events: events,
                }
            });
        let content = dialog.clone();
        let first_build = std::cell::Cell::new(true);
        window.open_dialog(cx, move |surface, window, cx| {
            if first_build.replace(false) {
                let name = content.read(cx).name.clone();
                name.update(cx, |name, cx| {
                    name.focus(window, cx);
                    name.select_all(window, cx);
                });
            }
            surface
                .w(px(400.))
                .p_0()
                .close_button(false)
                .child(content.clone())
        });
        Some(dialog)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.error = Some("Enter a name".into());
            cx.notify();
            return;
        }
        let Some(mut connection) = self.state.connections.read(cx).get(&self.id).cloned() else {
            window.close_dialog(cx);
            return;
        };
        connection.name = name;
        let saved = self.state.connections.update(cx, |connections, cx| {
            connections.save(connection, PasswordChange::Keep, PasswordChange::Keep, cx)
        });
        match saved {
            Ok(()) => window.close_dialog(cx),
            Err(error) => {
                self.error = Some(error.to_string().into());
                cx.notify();
            }
        }
    }
}

impl Render for RenameDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        v_flex()
            .id("rename-dialog")
            .test_support()
            .aria_label("Rename connection")
            .w_full()
            .text_size(px(13.))
            .child(
                v_flex()
                    .px_5()
                    .pt_5()
                    .pb_4()
                    .gap_2()
                    .child(
                        Label::new("Rename connection")
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(Input::new(&self.name).id("rename-name").small())
                    .when_some(self.error.clone(), |body, error| {
                        body.child(
                            div()
                                .id("rename-error")
                                .test_support()
                                .aria_label(error.clone())
                                .child(
                                    Label::new(error)
                                        .text_size(px(12.))
                                        .text_color(palette.danger),
                                ),
                        )
                    }),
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
                        Button::new("rename-cancel")
                            .label("Cancel")
                            .small()
                            .ghost()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("rename-save")
                            .label("Rename")
                            .small()
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
    }
}
