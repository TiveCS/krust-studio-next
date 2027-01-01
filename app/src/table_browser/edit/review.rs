//! Review & apply: lists each pending change with Undo, shows the SQL that
//! will run, and applies the change set. See "Table browser and Review &
//! apply" and "Production connections" in the UI spec.

use std::{collections::HashSet, sync::Arc};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    label::Label,
    table::TableState,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{
    model::{Cell, ColumnKind, Value},
    sql::{
        ColumnInfo, Param, SqlDriver, SqlError, Statement, TableRef,
        edit::{Entry, Target},
    },
};

use super::super::{
    grid::{Grid, hex},
    new_sql_preview_editor, review_dialog_max_height, review_dialog_width, review_sql_height,
    turn::Work,
};
use super::ApplyReview;
use crate::{
    shell::{opened_dialog::OpenedDialog, production_tag},
    theme::{Palette, lucide},
};

/// Whether the SQL preview is open. It keeps the user's last choice for
/// every Review & apply until the app quits.
#[derive(Default)]
struct SqlPreviewOpen(bool);

impl Global for SqlPreviewOpen {}

enum State {
    Idle,
    /// Holds the apply while it runs.
    Applying {
        _task: Task<()>,
    },
    Failed {
        message: SharedString,
        /// The change whose row is gone, when that stopped the apply.
        missing: Option<Target>,
    },
}

pub struct Review {
    this: WeakEntity<Self>,
    grid: Entity<TableState<Grid>>,
    connection: SharedString,
    production: bool,
    one_transaction: bool,
    /// The number of deletes the user ticked "Yes, delete" for. On a
    /// Production connection Apply needs it to match the deletes pending
    /// now, so a changed count asks again.
    confirmed: Option<usize>,
    focus_handle: FocusHandle,
    search: Entity<InputState>,
    sql_editor: Entity<EditorState>,
    prepared: Prepared,
    /// Draws a long list of changes: only the ones on screen.
    long_list: ListState,
    state: State,
    dialog: Option<OpenedDialog>,
    _subscriptions: Vec<Subscription>,
}

/// More changes than this show in a list that draws only the ones on screen.
/// A shorter list draws all of them, and the dialog is as high as they are.
const LONG_LIST: usize = 200;

/// What the dialog shows, made again only when the changes, the names in
/// their SQL or the search do: a bulk action can leave thousands of changes.
#[derive(Default)]
struct Prepared {
    entries: Vec<Arc<Entry>>,
    /// The table and its columns: an entry has the place of a column only.
    names: Option<(TableRef, Vec<String>)>,
    one_transaction: bool,
    query: SharedString,
    /// The changes that match the search, by place in `entries`.
    shown: Vec<usize>,
    sql: SharedString,
    lines: usize,
}

/// Opens Review & apply for the pending edits of `grid`, on the connection
/// named `connection`.
pub fn open_review(
    grid: Entity<TableState<Grid>>,
    connection: SharedString,
    production: bool,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Review> {
    let review = cx.new(|cx: &mut Context<Review>| {
        let focus_handle = cx.focus_handle();
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Filter changes")
                .clean_on_escape()
        });
        let sql_editor = cx.new(|cx| new_sql_preview_editor(window, cx));
        let subscriptions = vec![
            cx.observe(&grid, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        Review {
            this: cx.entity().downgrade(),
            grid,
            connection,
            production,
            one_transaction: true,
            confirmed: None,
            focus_handle,
            search,
            sql_editor,
            prepared: Prepared::default(),
            long_list: ListState::new(0, ListAlignment::Top, px(400.)),
            state: State::Idle,
            dialog: None,
            _subscriptions: subscriptions,
        }
    });
    Review::show(&review, window, cx);
    review
}

/// What an apply did: the changes it applied, and why it stopped.
struct Applied {
    targets: Vec<Target>,
    stop: Option<Stop>,
    one_transaction: bool,
}

/// Why an apply stopped.
enum Stop {
    /// The change to this target matched no row: the row is gone, or its key
    /// changed after the grid read it.
    NoRow(Target),
    Error(String),
}

impl Stop {
    /// `error` from applying `targets`, the statements' targets in order.
    fn new(error: SqlError, targets: &[Target]) -> Self {
        match error {
            SqlError::NoRow { statement } if statement < targets.len() => {
                Self::NoRow(targets[statement].clone())
            }
            error => Self::Error(error_text(&error)),
        }
    }

    fn text(&self) -> String {
        match self {
            Self::NoRow(Target::Row(key)) => format!(
                "Row {} no longer exists or was changed.",
                key_text(key.columns())
            ),
            Self::NoRow(Target::Draft(_)) => "A new row was not inserted.".into(),
            Self::Error(error) => error.clone(),
        }
    }
}

impl Review {
    pub(crate) fn sql_editor(&self) -> Entity<EditorState> {
        self.sql_editor.clone()
    }

    /// Opens the dialog of `review`.
    pub(crate) fn show(review: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let content = review.clone();
        let first_build = std::cell::Cell::new(true);
        let id = window.open_dialog(cx, move |surface, window, cx| {
            if first_build.replace(false) {
                let focus = content.read(cx).focus_handle.clone();
                window.focus(&focus, cx);
            }
            surface
                .w(review_dialog_width(window.viewport_size()))
                .p_0()
                .close_button(false)
                .child(content.clone())
        });
        let dialog = OpenedDialog::new(id, window);
        review.update(cx, |review, _| review.dialog = Some(dialog));
    }

    pub(crate) fn applying(&self) -> bool {
        matches!(self.state, State::Applying { .. })
    }

    /// Whether Apply is on: changes are pending, nothing runs, and on a
    /// Production connection the deletes are ticked.
    fn can_apply(&self, cx: &App) -> bool {
        let Some(edits) = self.grid.read(cx).delegate().edits() else {
            return false;
        };
        let deletes = edits.deletes();
        !edits.is_empty()
            && !self.applying()
            && (!self.production || deletes == 0 || self.confirmed == Some(deletes))
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_apply(cx) {
            return;
        }
        let tab = self.grid.read(cx).delegate().parent.clone();
        // A tab that closed has no other apply.
        let turn = tab.update(cx, |tab, cx| tab.begin(Work::Rows, window, cx));
        let turn = match turn.ok().flatten().transpose() {
            Ok(turn) => turn,
            Err(work) => {
                self.state = State::Failed {
                    message: work.refusal(),
                    missing: None,
                };
                return cx.notify();
            }
        };
        let grid = self.grid.read(cx).delegate();
        let Some(edits) = grid.edits() else {
            return;
        };
        let statements = edits.statements(grid.dialect(), grid.table());
        let total = statements.len();
        let sent = edits.entries().to_vec();
        let driver = grid.driver();
        let one_transaction = self.one_transaction;
        let running = krust_core::spawn(run(driver, statements, one_transaction));
        self.state = State::Applying {
            _task: cx.spawn_in(window, async move |this, cx| {
                let applied = running.await.unwrap_or_else(|error| Applied {
                    targets: Vec::new(),
                    stop: Some(Stop::Error(format!("the call stopped: {error}"))),
                    one_transaction,
                });
                this.update_in(cx, |this, window, cx| {
                    this.finish(applied, sent, total, window, cx)
                })
                .ok();
                drop(turn);
            }),
        };
        cx.notify();
    }

    /// Drops the changes of `sent` that were applied, reloads the rows, and closes the dialog,
    /// or shows why the apply stopped.
    fn finish(
        &mut self,
        applied: Applied,
        sent: Vec<Arc<Entry>>,
        total: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let done = applied.targets.len();
        let targets: HashSet<&Target> = applied.targets.iter().collect();
        let ran = sent.into_iter();
        let ran: Vec<_> = ran
            .filter(|entry| targets.contains(&entry.target()))
            .collect();
        self.grid.update(cx, |table, cx| {
            Grid::applied(table, &ran, window, cx);
            if done > 0 {
                Grid::reload(table, cx);
            }
        });
        match applied.stop {
            None => {
                self.state = State::Idle;
                if let Some(dialog) = self.dialog.take() {
                    dialog.close(window, cx);
                }
            }
            Some(stop) => {
                let error = stop.text();
                self.state = State::Failed {
                    message: if applied.one_transaction {
                        format!("Nothing was changed: the transaction rolled back. {error}")
                    } else {
                        format!(
                            "Applied {done} of {total} {}, then stopped. {error}",
                            changes(total)
                        )
                    }
                    .into(),
                    missing: match stop {
                        Stop::NoRow(target) => Some(target),
                        Stop::Error(_) => None,
                    },
                };
            }
        }
        cx.notify();
    }

    fn undo(&mut self, target: &Target, cx: &mut Context<Self>) {
        // The error may name the change that goes.
        if matches!(self.state, State::Failed { .. }) {
            self.state = State::Idle;
        }
        self.grid
            .update(cx, |table, cx| Grid::undo(table, target, cx));
    }
}

/// Runs the statements on tokio: all in one transaction, or one at a time
/// until one fails.
async fn run(
    driver: Arc<dyn SqlDriver>,
    statements: Vec<(Target, Statement)>,
    one_transaction: bool,
) -> Applied {
    if one_transaction {
        let (targets, statements): (Vec<_>, Vec<_>) = statements.into_iter().unzip();
        return match driver.apply(&statements).await {
            Ok(_) => Applied {
                targets,
                stop: None,
                one_transaction,
            },
            Err(error) => Applied {
                stop: Some(Stop::new(error, &targets)),
                targets: Vec::new(),
                one_transaction,
            },
        };
    }
    let mut targets = Vec::new();
    for (target, statement) in statements {
        if let Err(error) = driver.apply(std::slice::from_ref(&statement)).await {
            return Applied {
                targets,
                stop: Some(Stop::new(error, std::slice::from_ref(&target))),
                one_transaction,
            };
        }
        targets.push(target);
    }
    Applied {
        targets,
        stop: None,
        one_transaction,
    }
}

/// The server's message with its code, detail and hint.
fn error_text(error: &SqlError) -> String {
    let SqlError::Server(server) = error else {
        return error.to_string();
    };
    let mut text = format!("{} ({})", server.message, server.code);
    for extra in [&server.detail, &server.hint].into_iter().flatten() {
        text.push_str(". ");
        text.push_str(extra);
    }
    text
}

impl Render for Review {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.prepare(cx);
        let palette = Palette::of(cx);
        let grid = self.grid.read(cx).delegate();
        let Some(edits) = grid.edits() else {
            return div().into_any_element();
        };
        let total = edits.len();
        let deletes = edits.deletes();
        let table_name = format!("{}.{}", grid.table().schema, grid.table().name);
        let error = match &self.state {
            State::Failed { message, .. } => Some(message.clone()),
            State::Idle | State::Applying { .. } => None,
        };
        let filtering = !self.prepared.query.trim().is_empty();
        let shown = self.prepared.shown.len();
        let long = shown > LONG_LIST;
        let cards: Vec<AnyElement> = if long {
            let review = cx.entity().downgrade();
            let card = move |place: usize, _: &mut Window, cx: &mut App| {
                let card = review.upgrade().and_then(|review| {
                    let review = review.read(cx);
                    let index = *review.prepared.shown.get(place)?;
                    Some(review.render_card(index, cx))
                });
                div().pb_3().children(card).into_any_element()
            };
            vec![
                list(self.long_list.clone(), card)
                    .size_full()
                    .into_any_element(),
            ]
        } else {
            let shown = self.prepared.shown.iter();
            shown.map(|&index| self.render_card(index, cx)).collect()
        };
        let title = if filtering {
            format!("Review {shown} of {total} {}", changes(total))
        } else {
            format!("Review {total} {}", changes(total))
        };
        let can_apply = self.can_apply(cx);
        let applying = self.applying();
        let sql_open = cx.try_global::<SqlPreviewOpen>().is_some_and(|open| open.0);
        let (sql, lines) = (self.prepared.sql.clone(), self.prepared.lines);
        if sql_open && self.sql_editor.read(cx).value().as_ref() != sql.as_ref() {
            self.sql_editor
                .update(cx, |state, cx| state.set_value(sql.clone(), window, cx));
        }
        let viewport = window.viewport_size();
        let max_h = review_dialog_max_height(viewport);
        let sql_height = review_sql_height(&sql, viewport);

        v_flex()
            .id("review-dialog")
            .test_support()
            .key_context("ReviewDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(move |this, _: &ApplyReview, window, cx| {
                if can_apply {
                    this.apply(window, cx);
                }
            }))
            .w_full()
            .max_h(max_h)
            .when(long, |dialog| dialog.h(max_h))
            .text_color(palette.text)
            .text_size(px(13.))
            .child(
                h_flex()
                    .flex_none()
                    .px_5()
                    .h(px(56.))
                    .gap_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Label::new(title)
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .text_size(px(12.))
                                    .child(
                                        Label::new(format!("{table_name}  ·  {}", self.connection))
                                            .text_color(palette.muted),
                                    )
                                    .when(self.production, |row| {
                                        row.child(production_tag(&palette))
                                    }),
                            ),
                    )
                    .child(div().text_xs().text_color(palette.muted).child("Esc"))
                    .child(
                        Button::new("review-close")
                            .ghost()
                            .xsmall()
                            .icon(lucide("x"))
                            .tooltip("Close")
                            .accessibility_label("Close")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
            .child(
                v_flex()
                    .flex_auto()
                    .min_h_0()
                    .px_5()
                    .py_4()
                    .gap_3()
                    .child(
                        div().flex_none().child(
                            Input::new(&self.search)
                                .id("review-search")
                                .small()
                                .cleanable(true)
                                .prefix(lucide("search").size(px(13.)).text_color(palette.muted))
                                .when(filtering, |input| {
                                    let count = SharedString::from(format!("{shown} of {total}"));
                                    input.suffix(
                                        div()
                                            .id("review-search-count")
                                            .test_support()
                                            .aria_label(count.clone())
                                            .text_size(px(11.))
                                            .text_color(palette.muted)
                                            .child(count),
                                    )
                                }),
                        ),
                    )
                    // Only the changes scroll: the search bar, the SQL, the
                    // transaction switch and the Production tick stay in view.
                    .child(
                        v_flex()
                            .id("review-changes")
                            .test_support()
                            .flex_auto()
                            .min_h_0()
                            .when(!long, |list| list.overflow_y_scroll().gap_3())
                            .when(cards.is_empty(), |list| {
                                list.child(
                                    Label::new(if total == 0 {
                                        "Every change was undone."
                                    } else {
                                        "No matching changes."
                                    })
                                    .text_color(palette.muted),
                                )
                            })
                            .children(cards),
                    )
                    .child(self.render_sql(&sql, lines, sql_open, sql_height, &palette, cx))
                    .child(self.render_transaction(&palette, cx))
                    .when(self.production && deletes > 0, |body| {
                        body.child(self.render_confirm(deletes, &palette, cx))
                    })
                    .when_some(error, |body, error| {
                        body.child(
                            h_flex()
                                .id("review-error")
                                .test_support()
                                .flex_none()
                                .aria_label(error.clone())
                                .items_start()
                                .gap_2()
                                .p_3()
                                .rounded(px(6.))
                                .bg(palette.danger.opacity(0.09))
                                .border_1()
                                .border_color(palette.danger.opacity(0.4))
                                .text_size(px(12.))
                                .text_color(palette.danger)
                                .child(lucide("circle-alert").size(px(14.)).flex_none())
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Label::new(error).text_color(palette.danger)),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .px_5()
                    .h(px(56.))
                    .gap_2()
                    .border_t_1()
                    .border_color(palette.border)
                    .child(
                        div().flex_1().text_size(px(12.)).child(
                            Label::new("Rows are matched by their primary key.")
                                .text_color(palette.muted),
                        ),
                    )
                    .child(
                        Button::new("review-cancel")
                            .label("Cancel")
                            .small()
                            .ghost()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("review-apply")
                            .label(if applying {
                                "Applying…".to_string()
                            } else {
                                format!("Apply {total} {}", changes(total))
                            })
                            .small()
                            .primary()
                            .disabled(!can_apply)
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    ),
            )
            .into_any_element()
    }
}

impl Review {
    /// Brings `prepared` up to the changes, the search and the switch.
    fn prepare(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value();
        let grid = self.grid.read(cx).delegate();
        let Some(edits) = grid.edits() else {
            return;
        };
        let prepared = &mut self.prepared;
        let names = prepared.names.as_ref();
        let renamed = names.is_none_or(|(table, columns)| {
            table != grid.table() || columns.as_slice() != edits.columns()
        });
        if renamed {
            prepared.names = Some((grid.table().clone(), edits.columns().to_vec()));
        }
        let changed = renamed || prepared.entries != edits.entries();
        if changed || prepared.one_transaction != self.one_transaction {
            let statements = edits.statements(grid.dialect(), grid.table());
            let statements = statements.iter().map(|(_, statement)| statement);
            prepared.one_transaction = self.one_transaction;
            prepared.sql = sql_preview(statements, self.one_transaction).into();
            prepared.lines = prepared.sql.lines().count();
        }
        if changed || prepared.query != query {
            let (columns, primary_key) = (grid.columns(), grid.primary_key());
            let entries = edits.entries().iter().enumerate();
            prepared.shown = entries
                .filter(|(_, entry)| entry_matches(entry, columns, primary_key, query.as_ref()))
                .map(|(index, _)| index)
                .collect();
            prepared.entries = edits.entries().to_vec();
            // An Undo keeps the place in the list; a new search starts at
            // its top.
            let top = self.long_list.logical_scroll_top();
            self.long_list.reset(prepared.shown.len());
            if prepared.query == query {
                self.long_list.scroll_to(top);
            }
            prepared.query = query;
        }
    }

    fn render_card(&self, index: usize, cx: &App) -> AnyElement {
        let grid = self.grid.read(cx).delegate();
        let palette = Palette::of(cx);
        let card = Card {
            review: self.this.clone(),
            columns: grid.columns(),
            primary_key: grid.primary_key(),
            can_undo: !self.applying(),
            missing: match &self.state {
                State::Failed { missing, .. } => missing.as_ref(),
                State::Idle | State::Applying { .. } => None,
            },
            palette: &palette,
            mono: cx.theme().mono_font_family.clone(),
        };
        card.render(index, &self.prepared.entries[index])
    }

    fn render_sql(
        &self,
        sql: &SharedString,
        lines: usize,
        open: bool,
        sql_height: Pixels,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let copied = sql.clone();
        v_flex()
            .flex_none()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .id("review-sql-toggle")
                            .test_support()
                            .role(Role::Button)
                            .aria_label(SharedString::from(format!(
                                "SQL that will run · {lines} lines"
                            )))
                            .aria_expanded(open)
                            .flex_1()
                            .h(px(30.))
                            .gap_2()
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(palette.muted)
                            .hover(|row| row.text_color(palette.text))
                            .child(
                                lucide(if open {
                                    "chevron-down"
                                } else {
                                    "chevron-right"
                                })
                                .size(px(14.)),
                            )
                            // Plain text, so the row's hover color reaches it.
                            .child(SharedString::from(format!(
                                "SQL that will run · {lines} lines"
                            )))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.set_global(SqlPreviewOpen(!open));
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("review-sql-copy")
                            .ghost()
                            .xsmall()
                            .icon(lucide("copy"))
                            .label("Copy SQL")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()))
                            }),
                    ),
            )
            .when(open, |preview| {
                preview.child(
                    div()
                        .id("review-sql")
                        .test_support()
                        .aria_label(sql.clone())
                        .h(sql_height)
                        .overflow_hidden()
                        .rounded(px(6.))
                        .bg(palette.background)
                        .border_1()
                        .border_color(palette.border)
                        .child(
                            Editor::new(&self.sql_editor)
                                .readonly(true)
                                .bordered(false)
                                .h_full(),
                        ),
                )
            })
    }

    fn render_transaction(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        h_flex()
            .flex_none()
            .items_start()
            .gap_2()
            .child(
                Checkbox::new("review-transaction")
                    .checked(self.one_transaction)
                    .disabled(self.applying())
                    .label("Run as one transaction")
                    .on_click(move |checked, _, cx| {
                        let checked = *checked;
                        this.update(cx, |this, cx| {
                            this.one_transaction = checked;
                            cx.notify();
                        })
                        .ok();
                    }),
            )
            .child(
                Label::new(if self.one_transaction {
                    "If any statement fails, nothing is changed."
                } else {
                    "Each change applies on its own. A failure stops there; the changes before it stay."
                })
                .text_size(px(12.))
                .text_color(palette.muted),
            )
    }

    fn render_confirm(
        &self,
        deletes: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let rows = if deletes == 1 { "row" } else { "rows" };
        v_flex()
            .id("review-confirm")
            .test_support()
            .flex_none()
            .gap_1()
            .p_3()
            .rounded(px(6.))
            .bg(palette.danger.opacity(0.09))
            .border_1()
            .border_color(palette.danger.opacity(0.4))
            .child(
                Checkbox::new("review-confirm-delete")
                    .checked(self.confirmed == Some(deletes))
                    .disabled(self.applying())
                    .label(format!(
                        "Yes, delete {deletes} {rows} on {}",
                        self.connection
                    ))
                    .on_click(move |checked, _, cx| {
                        let checked = *checked;
                        this.update(cx, |this, cx| {
                            this.confirmed = checked.then_some(deletes);
                            cx.notify();
                        })
                        .ok();
                    }),
            )
            .child(
                div().pl_6().child(
                    Label::new(
                        "This is a Production connection. Apply stays off until you tick this.",
                    )
                    .text_size(px(12.))
                    .text_color(palette.muted),
                ),
            )
    }
}

/// What every change in the list needs to draw itself.
struct Card<'a> {
    review: WeakEntity<Review>,
    columns: &'a [ColumnInfo],
    primary_key: &'a [String],
    can_undo: bool,
    /// The change whose row is gone, after an apply stopped on it.
    missing: Option<&'a Target>,
    palette: &'a Palette,
    mono: SharedString,
}

impl Card<'_> {
    /// One change: its tag, the row's key, Undo, and what changes.
    fn render(&self, index: usize, entry: &Entry) -> AnyElement {
        let (columns, primary_key, palette, can_undo) =
            (self.columns, self.primary_key, self.palette, self.can_undo);
        let mono = self.mono.clone();
        let (tag, color, key, details): (&str, Hsla, String, Vec<AnyElement>) = match entry {
            Entry::Row(edit) if edit.deleted => (
                "Delete",
                palette.danger,
                key_text(edit.key.columns()),
                vec![
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(palette.muted)
                        .child(row_summary(&edit.before))
                        .into_any_element(),
                ],
            ),
            Entry::Row(edit) => (
                "Edit",
                palette.accent,
                key_text(edit.key.columns()),
                edit.after
                    .iter()
                    .map(|(column, value)| {
                        h_flex()
                            .gap_2()
                            .text_size(px(12.))
                            .child(
                                div()
                                    .w(px(140.))
                                    .flex_none()
                                    .truncate()
                                    .text_color(palette.muted)
                                    .child(columns[*column].column.name.clone()),
                            )
                            .child(shown_cell(&edit.before[*column], palette, mono.clone()))
                            .child(div().text_color(palette.muted).child("→"))
                            .child(shown_value(value, palette, mono.clone()))
                            .into_any_element()
                    })
                    .collect(),
            ),
            Entry::Draft(draft) => {
                let set: Vec<AnyElement> = draft
                    .values
                    .iter()
                    .enumerate()
                    .filter_map(|(column, value)| {
                        let value = value.as_ref()?;
                        Some(
                            h_flex()
                                .gap_2()
                                .text_size(px(12.))
                                .child(
                                    div()
                                        .w(px(140.))
                                        .flex_none()
                                        .truncate()
                                        .text_color(palette.muted)
                                        .child(columns[column].column.name.clone()),
                                )
                                .child(shown_value(value, palette, mono.clone()))
                                .into_any_element(),
                        )
                    })
                    .collect();
                let defaults = draft.values.iter().filter(|value| value.is_none()).count();
                let mut details = set;
                if defaults > 0 {
                    details.push(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.muted)
                            .child(if defaults == draft.values.len() {
                                "Every column gets its default.".to_string()
                            } else {
                                format!(
                                    "{defaults} other {} {} their default.",
                                    if defaults == 1 { "column" } else { "columns" },
                                    if defaults == 1 { "gets" } else { "get" },
                                )
                            })
                            .into_any_element(),
                    );
                }
                ("Insert", palette.success, "new row".to_string(), details)
            }
        };
        let name = match entry {
            Entry::Row(edit) => row_name(&edit.before, columns, primary_key),
            Entry::Draft(_) => None,
        };
        let target = entry.target();
        let missing = self.missing == Some(&target);
        let label = SharedString::from(format!("{tag} {key}"));
        v_flex()
            .id(("review-change", index))
            .test_support()
            .flex_none()
            .aria_label(label)
            .gap_1()
            .p_3()
            .rounded(px(6.))
            .border_1()
            .border_color(if missing {
                palette.danger.opacity(0.6)
            } else {
                palette.border
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .px_1()
                            .rounded(px(3.))
                            .bg(color.opacity(if color == palette.danger { 0.09 } else { 0.12 }))
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color)
                            .child(tag),
                    )
                    .child(div().font_family(mono.clone()).child(key))
                    .when_some(name, |head, name| {
                        head.child(div().truncate().text_color(palette.muted).child(name))
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new(("review-undo", index))
                            .ghost()
                            .xsmall()
                            .icon(lucide("undo-2"))
                            .label("Undo")
                            .disabled(!can_undo)
                            .on_click({
                                let review = self.review.clone();
                                move |_, _, cx| {
                                    review.update(cx, |this, cx| this.undo(&target, cx)).ok();
                                }
                            }),
                    ),
            )
            .when(missing, |card| {
                card.child(
                    h_flex()
                        .id("review-missing")
                        .test_support()
                        .gap_1()
                        .text_size(px(12.))
                        .text_color(palette.danger)
                        .child(lucide("circle-alert").size(px(13.)))
                        .child(
                            Label::new("No row matched: it no longer exists or was changed.")
                                .text_color(palette.danger),
                        ),
                )
            })
            .children(details)
            .into_any_element()
    }
}

/// Whether `entry` matches the review filter `query`, case-insensitively across
/// change kind, primary key text, row name, edited column names, and cell values.
fn entry_matches(
    entry: &Entry,
    columns: &[ColumnInfo],
    primary_key: &[String],
    query: &str,
) -> bool {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    let contains = |text: &str| text.to_lowercase().contains(&needle);
    let cell_matches = |cell: &Cell| match cell {
        Cell::Null => contains("null"),
        Cell::Text(text) => contains(text),
        Cell::Bytes { len, .. } => contains(&format!("{len} bytes")),
    };
    let value_matches = |value: &Value| match value {
        Value::Null => contains("null"),
        Value::Text(text) => contains(text),
        Value::Bytes(bytes) => contains(&format!("{} bytes", bytes.len())),
    };
    match entry {
        Entry::Row(edit) if edit.deleted => {
            contains("delete")
                || edit
                    .key
                    .columns()
                    .iter()
                    .any(|(col, val)| contains(col) || contains(val))
                || contains(&key_text(edit.key.columns()))
                || row_name(&edit.before, columns, primary_key).is_some_and(|name| contains(&name))
                || edit.before.iter().any(cell_matches)
        }
        Entry::Row(edit) => {
            contains("update")
                || contains("edit")
                || edit
                    .key
                    .columns()
                    .iter()
                    .any(|(col, val)| contains(col) || contains(val))
                || contains(&key_text(edit.key.columns()))
                || row_name(&edit.before, columns, primary_key).is_some_and(|name| contains(&name))
                || edit.before.iter().any(cell_matches)
                || edit.after.iter().any(|(col, value)| {
                    columns
                        .get(*col)
                        .is_some_and(|info| contains(&info.column.name))
                        || edit.before.get(*col).is_some_and(cell_matches)
                        || value_matches(value)
                })
        }
        Entry::Draft(draft) => {
            contains("insert")
                || contains("new row")
                || draft.values.iter().enumerate().any(|(col, value)| {
                    value.as_ref().is_some_and(|val| {
                        columns
                            .get(col)
                            .is_some_and(|info| contains(&info.column.name))
                            || value_matches(val)
                    })
                })
        }
    }
}

/// `id = 7`, or `order_id = 1, line = 2` for a key of two columns.
fn key_text(key: &[(String, String)]) -> String {
    key.iter()
        .map(|(column, value)| format!("{column} = {value}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A name for the row, such as a customer's name: the first text column
/// outside the key that holds text.
fn row_name(row: &[Cell], columns: &[ColumnInfo], primary_key: &[String]) -> Option<String> {
    columns.iter().zip(row).find_map(|(info, cell)| match cell {
        Cell::Text(text)
            if info.column.kind == ColumnKind::Text
                && !text.trim().is_empty()
                && !primary_key.contains(&info.column.name) =>
        {
            Some(short(text, 40))
        }
        _ => None,
    })
}

/// The row a delete removes, as its values joined with `·`.
fn row_summary(row: &[Cell]) -> String {
    row.iter()
        .filter_map(|cell| match cell {
            Cell::Text(text) if !text.is_empty() => Some(short(text, 40)),
            Cell::Text(_) | Cell::Null | Cell::Bytes { .. } => None,
        })
        .take(8)
        .collect::<Vec<_>>()
        .join("  ·  ")
}

fn shown_cell(cell: &Cell, palette: &Palette, mono: SharedString) -> AnyElement {
    match cell {
        Cell::Null => token("NULL", palette, mono),
        Cell::Text(text) if text.is_empty() => token("''", palette, mono),
        Cell::Text(text) => div()
            .truncate()
            .text_color(palette.muted)
            .child(short(text, 120))
            .into_any_element(),
        Cell::Bytes { len, .. } => token(&format!("{len} bytes"), palette, mono),
    }
}

fn shown_value(value: &Value, palette: &Palette, mono: SharedString) -> AnyElement {
    match value {
        Value::Null => token("NULL", palette, mono),
        Value::Text(text) if text.is_empty() => token("''", palette, mono),
        Value::Text(text) => div().truncate().child(short(text, 120)).into_any_element(),
        Value::Bytes(bytes) => token(&format!("{} bytes", bytes.len()), palette, mono),
    }
}

/// A muted mono word, so `NULL` and the empty string do not read as text.
fn token(word: &str, palette: &Palette, mono: SharedString) -> AnyElement {
    div()
        .font_family(mono)
        .text_size(px(11.))
        .text_color(palette.muted)
        .child(word.to_string())
        .into_any_element()
}

/// The SQL that an apply runs, one statement per line, with its values as a
/// comment. The values travel apart from the SQL; the comment only shows
/// them.
fn sql_preview<'a>(
    statements: impl IntoIterator<Item = &'a Statement>,
    one_transaction: bool,
) -> String {
    let mut lines = Vec::new();
    if one_transaction {
        lines.push("BEGIN;".to_string());
    }
    for statement in statements {
        let mut line = format!("{};", statement.sql);
        if !statement.params.is_empty() {
            let values: Vec<String> = statement
                .params
                .iter()
                .map(|param| match param {
                    Param::Text(text) => literal(text),
                    Param::Bytes(bytes) => {
                        literal(&hex(&bytes[..bytes.len().min(32)], bytes.len() as u64))
                    }
                })
                .collect();
            line.push_str("  -- values: ");
            line.push_str(&values.join(", "));
        }
        lines.push(line);
    }
    if one_transaction {
        lines.push("COMMIT;".to_string());
    }
    lines.join("\n")
}

/// A value as a quoted literal for the preview, on one line and cut short.
fn literal(value: &str) -> String {
    let mut quoted = String::from("'");
    for ch in short(value, 60).chars() {
        match ch {
            '\'' => quoted.push_str("''"),
            '\n' => quoted.push('↵'),
            '\r' => {}
            ch => quoted.push(ch),
        }
    }
    quoted.push('\'');
    quoted
}

/// `text` cut to `max` characters, with `…` when cut.
fn short(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let mut cut: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        cut.push('…');
    }
    cut
}

fn changes(n: usize) -> &'static str {
    if n == 1 { "change" } else { "changes" }
}

#[cfg(test)]
mod tests {
    use krust_core::{
        model::{Cell, Column, ColumnKind, Value},
        sql::{ColumnInfo, Param, edit::Edits},
    };

    // Not a glob import: `gpui_kit::*` would shadow `#[test]`.
    use super::{Statement, entry_matches, literal, sql_preview};

    fn statement(sql: &str, params: &[&str]) -> Statement {
        Statement {
            sql: sql.into(),
            params: params.iter().map(|param| Param::from(*param)).collect(),
        }
    }

    fn column_info(name: &str, kind: ColumnKind) -> ColumnInfo {
        ColumnInfo {
            column: Column {
                name: name.into(),
                db_type: "text".into(),
                kind,
            },
            nullable: true,
            default: None,
            comment: None,
            collation: None,
            on_update: None,
            attributes: Vec::new(),
            check: None,
            generated: false,
        }
    }

    #[test]
    fn the_preview_has_one_line_per_statement_inside_the_transaction() {
        let statements = [
            statement(r#"UPDATE "t" SET "a" = $1 WHERE "id" = $2"#, &["it's", "1"]),
            statement(r#"DELETE FROM "t" WHERE "id" = $1"#, &["2"]),
            statement(r#"INSERT INTO "t" DEFAULT VALUES"#, &[]),
        ];
        assert_eq!(
            sql_preview(&statements, true),
            "BEGIN;\n\
             UPDATE \"t\" SET \"a\" = $1 WHERE \"id\" = $2;  -- values: 'it''s', '1'\n\
             DELETE FROM \"t\" WHERE \"id\" = $1;  -- values: '2'\n\
             INSERT INTO \"t\" DEFAULT VALUES;\n\
             COMMIT;"
        );
        assert_eq!(sql_preview(&statements, false).lines().count(), 3);
    }

    #[test]
    fn long_and_multi_line_values_show_on_one_line() {
        assert_eq!(literal("a\r\nb"), "'a↵b'");
        let long = "x".repeat(100);
        assert_eq!(literal(&long), format!("'{}…'", "x".repeat(60)));
    }

    #[test]
    fn entry_matches_checks_kind_key_columns_and_values() {
        let columns = vec![
            column_info("id", ColumnKind::Integer),
            column_info("name", ColumnKind::Text),
            column_info("note", ColumnKind::Text),
        ];
        let pk = vec!["id".to_string()];
        let mut edits = Edits::new(
            vec!["id".into(), "name".into(), "note".into()],
            &["id".into()],
        )
        .unwrap();

        let row1 = vec![
            Cell::Text("17".into()),
            Cell::Text("Alpha".into()),
            Cell::Null,
        ];
        let row2 = vec![
            Cell::Text("24".into()),
            Cell::Text("Beta".into()),
            Cell::Text("to remove".into()),
        ];
        edits.set(&row1, 2, Value::Text("updated note".into()));
        edits.set_deleted(&row2, true);
        let draft = edits.add_draft();
        edits.set_draft(draft, 1, Some(Value::Text("Gamma".into())));
        edits.set_draft(draft, 2, Some(Value::Null));

        let entries = edits.entries();
        let (update, delete, insert) = (&entries[0], &entries[1], &entries[2]);

        // Blank query matches everything.
        assert!(entry_matches(update, &columns, &pk, "   "));
        assert!(entry_matches(delete, &columns, &pk, ""));
        assert!(entry_matches(insert, &columns, &pk, ""));

        // Change kinds match case-insensitively.
        assert!(entry_matches(update, &columns, &pk, "UPDATE"));
        assert!(entry_matches(update, &columns, &pk, "edit"));
        assert!(!entry_matches(update, &columns, &pk, "delete"));
        assert!(entry_matches(delete, &columns, &pk, "DELETE"));
        assert!(!entry_matches(delete, &columns, &pk, "insert"));
        assert!(entry_matches(insert, &columns, &pk, "INSERT"));
        assert!(entry_matches(insert, &columns, &pk, "new"));

        // Keys, row names, column names, before/after text, and NULL.
        assert!(entry_matches(update, &columns, &pk, "id = 17"));
        assert!(entry_matches(update, &columns, &pk, "alpha"));
        assert!(entry_matches(update, &columns, &pk, "NOTE"));
        assert!(entry_matches(update, &columns, &pk, "updated"));
        assert!(entry_matches(update, &columns, &pk, "NULL"));
        assert!(!entry_matches(update, &columns, &pk, "24"));

        assert!(entry_matches(delete, &columns, &pk, "24"));
        assert!(entry_matches(delete, &columns, &pk, "to remove"));
        assert!(!entry_matches(delete, &columns, &pk, "NULL"));
        assert!(!entry_matches(delete, &columns, &pk, "note"));

        assert!(entry_matches(insert, &columns, &pk, "gamma"));
        assert!(entry_matches(insert, &columns, &pk, "NULL"));
        assert!(entry_matches(insert, &columns, &pk, "name"));
        assert!(!entry_matches(insert, &columns, &pk, "24"));
    }
}
