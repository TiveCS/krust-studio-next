use std::{sync::Arc, time::Instant};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::redis::RedisDriver;

use crate::{
    shell::production_tag,
    table_browser::Owner,
    theme::{Palette, lucide},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConsoleEvent {
    DatabaseChanged(u16),
}

struct ConsoleEntry {
    database: u16,
    command: String,
    output: String,
    is_error: bool,
    elapsed_ms: u128,
}

pub struct RedisConsole {
    driver: Arc<RedisDriver>,
    owner: Owner,
    input: Entity<InputState>,
    entries: Vec<ConsoleEntry>,
    running: bool,
    _input_events: Subscription,
}

impl EventEmitter<ConsoleEvent> for RedisConsole {}

impl RedisConsole {
    pub fn new(
        driver: Arc<RedisDriver>,
        owner: Owner,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Enter a Redis command (e.g. PING, GET my:key)")
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        let input_events = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.run_command(window, cx);
            }
        });
        Self {
            driver,
            owner,
            input,
            entries: Vec::new(),
            running: false,
            _input_events: input_events,
        }
    }

    /// Gives the keyboard to the command field.
    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn run_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let command = self.input.read(cx).value().trim().to_owned();
        if command.is_empty() {
            return;
        }
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.running = true;
        cx.notify();

        let driver = self.driver.clone();
        let db_before = driver.current_db();
        let cmd_text = command.clone();
        let started = Instant::now();
        let running = krust_core::spawn(async move { driver.run_command(&cmd_text).await });

        cx.spawn(async move |this, cx| {
            let result = running.await;
            let elapsed_ms = started.elapsed().as_millis();
            this.update(cx, |this, cx| {
                this.running = false;
                let (output, is_error) = match result {
                    Ok(Ok(reply)) => (reply.text, reply.is_error),
                    Ok(Err(error)) => (error.to_string(), true),
                    Err(error) => (format!("command task stopped: {error}"), true),
                };
                this.entries.push(ConsoleEntry {
                    database: db_before,
                    command,
                    output,
                    is_error,
                    elapsed_ms,
                });
                let db_after = this.driver.current_db();
                if db_after != db_before {
                    cx.emit(ConsoleEvent::DatabaseChanged(db_after));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn transcript_text(&self) -> String {
        self.entries
            .iter()
            .map(|entry| format!("> {}\n{}", entry.command, entry.output))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Render for RedisConsole {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let mono = cx.theme().mono_font_family.clone();
        let (connection_name, production) = self.owner.name_and_production(cx);
        let db = self.driver.current_db();
        let transcript = self.transcript_text();

        v_flex()
            .id("redis-console-view")
            .size_full()
            .min_w_0()
            .bg(palette.background)
            .text_size(px(13.))
            .child(
                h_flex()
                    .h(px(40.))
                    .flex_none()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .bg(palette.panel)
                    .border_b_1()
                    .border_color(palette.border)
                    .child(lucide("terminal").size(px(14.)).text_color(palette.muted))
                    .child(
                        Label::new("Command console")
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text),
                    )
                    .child(
                        div()
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(palette.elevated)
                            .border_1()
                            .border_color(palette.border)
                            .font_family(mono.clone())
                            .child(
                                Label::new(format!("DB {db}"))
                                    .text_size(px(11.))
                                    .text_color(palette.muted),
                            ),
                    )
                    .child(
                        Label::new(connection_name)
                            .text_size(px(12.))
                            .text_color(palette.muted),
                    )
                    .when(production, |bar| bar.child(production_tag(&palette)))
                    .child(div().flex_1())
                    .child(
                        Button::new("redis-console-clear")
                            .ghost()
                            .xsmall()
                            .label("Clear")
                            .disabled(self.entries.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.entries.clear();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                v_flex()
                    .id("redis-console-output")
                    .test_support()
                    .aria_label(transcript)
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_3()
                    .font_family(mono.clone())
                    .when(self.entries.is_empty(), |list| {
                        list.child(
                            Label::new(
                                "Run a Redis command below. Output appears here in redis-cli format.",
                            )
                            .text_size(px(12.))
                            .text_color(palette.muted),
                        )
                    })
                    .children(self.entries.iter().enumerate().map(|(idx, entry)| {
                        let color = if entry.is_error {
                            palette.danger
                        } else {
                            palette.text
                        };
                        v_flex()
                            .id(("redis-console-entry", idx))
                            .p_2()
                            .gap_1()
                            .rounded(px(6.))
                            .bg(palette.panel)
                            .border_1()
                            .border_color(palette.border)
                            .min_w_0()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Label::new(format!("db{}>", entry.database))
                                            .text_size(px(12.))
                                            .text_color(palette.accent),
                                    )
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Label::new(entry.command.clone())
                                                .text_size(px(12.))
                                                .text_color(palette.text),
                                        ),
                                    )
                                    .child(
                                        Label::new(format!("{} ms", entry.elapsed_ms))
                                            .text_size(px(11.))
                                            .text_color(palette.muted),
                                    ),
                            )
                            .child(
                                v_flex().min_w_0().children(entry.output.lines().enumerate().map(|(n, line)| {
                                    Label::new(line.to_owned())
                                        .id(("redis-console-line", n))
                                        .text_size(px(12.))
                                        .text_color(color)
                                })),
                            )
                    })),
            )
            .child(
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .bg(palette.panel)
                    .border_t_1()
                    .border_color(palette.border)
                    .child(
                        div().font_family(mono).child(
                            Label::new(format!("db{db}>"))
                                .text_size(px(12.))
                                .text_color(palette.muted),
                        ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.input)
                                .id("redis-console-input")
                                .small(),
                        ),
                    )
                    .child(
                        Button::new("redis-console-run")
                            .primary()
                            .small()
                            .icon(lucide("play"))
                            .label(if self.running { "Running…" } else { "Run" })
                            .disabled(self.running)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.run_command(window, cx)),
                            ),
                    ),
            )
    }
}
