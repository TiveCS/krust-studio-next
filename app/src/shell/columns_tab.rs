//! A stand-in body for a table tab: the table's columns from `describe`.
//! `P4` replaces it with the table browser.

use std::sync::Arc;

use gpui_kit::component::{ActiveTheme as _, h_flex, label::Label, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::sql::{ColumnInfo, SqlDriver, TableDetails, TableRef};

use super::tree::Load;
use crate::theme::Palette;

pub struct ColumnsTab {
    table: TableRef,
    details: Load<TableDetails>,
}

impl ColumnsTab {
    pub fn new(driver: Arc<dyn SqlDriver>, table: TableRef, cx: &mut Context<Self>) -> Self {
        let describing = {
            let table = table.clone();
            krust_core::spawn(async move { driver.describe(&table).await })
        };
        cx.spawn(async move |this, cx| {
            let result = describing.await;
            this.update(cx, |this, cx| {
                this.details = match result {
                    Ok(Ok(details)) => Load::Ready(details),
                    Ok(Err(error)) => Load::Failed(error.to_string().into()),
                    Err(error) => Load::Failed(error.to_string().into()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
        Self {
            table,
            details: Load::Loading,
        }
    }
}

impl Render for ColumnsTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let mono = cx.theme().mono_font_family.clone();
        let heading = format!("{}.{}", self.table.schema, self.table.name);
        let body = match &self.details {
            Load::Loading => note("Reading columns…", palette.muted),
            Load::Failed(error) => note(error.clone(), palette.danger),
            Load::Ready(details) => {
                let summary = summary(details);
                v_flex()
                    .child(
                        div()
                            .id("columns-summary")
                            .test_support()
                            .aria_label(summary.clone())
                            .px_4()
                            .pb_3()
                            .text_size(px(12.))
                            .text_color(palette.muted)
                            .child(Label::new(summary).text_color(palette.muted)),
                    )
                    .child(header_row(&palette))
                    .children(details.columns.iter().enumerate().map(|(index, column)| {
                        column_row(index, column, &details.primary_key, &mono, &palette)
                    }))
                    .into_any_element()
            }
        };
        v_flex()
            .id("columns-tab")
            .size_full()
            .overflow_y_scroll()
            .bg(palette.background)
            .child(
                h_flex().px_4().pt_4().pb_1().gap_2().child(
                    Label::new(heading)
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM),
                ),
            )
            .child(body)
            .child(
                div()
                    .px_4()
                    .py_3()
                    .text_size(px(11.))
                    .text_color(palette.muted)
                    .child(
                        "Column list only. Browsing and editing rows comes in the next version.",
                    ),
            )
    }
}

fn summary(details: &TableDetails) -> SharedString {
    let mut parts = vec![format!(
        "{} column{}",
        details.columns.len(),
        if details.columns.len() == 1 { "" } else { "s" }
    )];
    if let Some(rows) = details.estimated_rows {
        parts.push(format!("about {rows} rows"));
    }
    if details.primary_key.is_empty() {
        parts.push("no primary key: read-only".into());
    } else {
        parts.push(format!("primary key ({})", details.primary_key.join(", ")));
    }
    parts.join(" · ").into()
}

fn note(text: impl Into<SharedString>, color: Hsla) -> AnyElement {
    div()
        .px_4()
        .py_2()
        .text_size(px(12.))
        .text_color(color)
        .child(text.into())
        .into_any_element()
}

const NAME_WIDTH: f32 = 220.;
const TYPE_WIDTH: f32 = 220.;
const NULL_WIDTH: f32 = 80.;

fn header_row(palette: &Palette) -> impl IntoElement {
    h_flex()
        .h(px(28.))
        .px_4()
        .border_y_1()
        .border_color(palette.border)
        .bg(palette.panel)
        .text_size(px(11.))
        .text_color(palette.muted)
        .child(div().w(px(NAME_WIDTH)).child("column"))
        .child(div().w(px(TYPE_WIDTH)).child("type"))
        .child(div().w(px(NULL_WIDTH)).child("null"))
        .child(div().flex_1().child("default"))
}

fn column_row(
    index: usize,
    column: &ColumnInfo,
    primary_key: &[String],
    mono: &SharedString,
    palette: &Palette,
) -> impl IntoElement {
    let key = primary_key.contains(&column.column.name);
    h_flex()
        .id(("column", index))
        .h(px(28.))
        .px_4()
        .border_b_1()
        .border_color(palette.border)
        .text_size(px(13.))
        .child(
            h_flex()
                .w(px(NAME_WIDTH))
                .gap_2()
                .child(column.column.name.clone())
                .when(key, |name| {
                    name.child(
                        div()
                            .text_size(px(10.))
                            .text_color(palette.warning)
                            .child("PK"),
                    )
                }),
        )
        .child(
            div()
                .w(px(TYPE_WIDTH))
                .font_family(mono.clone())
                .text_size(px(12.))
                .text_color(palette.muted)
                .child(column.column.db_type.clone()),
        )
        .child(
            div()
                .w(px(NULL_WIDTH))
                .text_color(palette.muted)
                .child(if column.nullable { "yes" } else { "no" }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .font_family(mono.clone())
                .text_size(px(12.))
                .text_color(palette.muted)
                .child(column.default.clone().unwrap_or_default()),
        )
}
