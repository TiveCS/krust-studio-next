//! Review SQL: one card per structure change with Undo, the SQL that will
//! run, and Apply. Postgres can run the changes as one transaction; MariaDB
//! commits each DDL statement, so it runs one change at a time and says
//! which ran before a failure. On a Production connection a change that
//! deletes data waits for the table's typed name. See "P11: table
//! management" in `docs/plan.md`.

use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::sql::{
    ColumnDefault, Dialect, ForeignKey, ReferentialAction, SqlDriver, SqlError, TableDetails,
    TableRef,
    ddl::{ChangeSql, ColumnDef, DdlWarning, SchemaChange, draft::CardId, temporary_key_name},
    edit::Lost,
};

use super::{
    Check, Structure,
    words::{default_text, key_columns, key_target, rows, table_name, will_drop},
};
use crate::{
    shell::{
        discard::{self, Discard},
        opened_dialog::OpenedDialog,
        production_tag,
    },
    table_browser::{
        edit::ApplyReview, new_sql_preview_editor, review_dialog_max_height, review_dialog_width,
        review_sql_height, turn::Work,
    },
    theme::{Palette, lucide},
};

/// Whether the SQL preview is open. It keeps the user's last choice for
/// every Review SQL until the app quits.
#[derive(Default)]
struct SqlOpen(bool);

impl Global for SqlOpen {}

/// The apply that runs in the tab of the table, in whichever window that is.
pub type Running = Rc<dyn Fn(&App) -> Option<Work>>;

/// What the review applies.
pub enum Source {
    /// The drafts of a Structure view. Each card has Undo.
    Draft(Entity<Structure>),
    /// Renames the table to what the input holds.
    Rename(Entity<InputState>, Running),
    /// Deletes the table.
    Drop(Running),
}

/// What an apply did, for whoever opened the review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewEvent {
    /// These changes ran, in order.
    Applied(Vec<SchemaChange>),
}

enum State {
    Idle,
    /// Holds the apply while it runs, and what it changes.
    Applying {
        changes: Vec<(CardId, SchemaChange)>,
        _task: Task<()>,
    },
    Failed {
        message: SharedString,
        /// The change that failed.
        card: Option<CardId>,
    },
}

/// The type each column type change casts its values to, by the old and
/// the new type: `None` where the server converts them itself.
type Casts = HashMap<(String, String), Option<String>>;

pub struct ReviewSql {
    source: Source,
    driver: Arc<dyn SqlDriver>,
    table: TableRef,
    connection: SharedString,
    production: bool,
    one_transaction: bool,
    focus_handle: FocusHandle,
    /// The table's name, typed to apply a delete on Production.
    typed: Entity<InputState>,
    search: Entity<InputState>,
    sql_editor: Entity<EditorState>,
    state: State,
    dialog: Option<OpenedDialog>,
    /// `None` while the server is asked how the type changes convert.
    casts: Option<Casts>,
    /// The pending changes to rows that the user agreed to lose.
    dropped: Lost,
    _subscriptions: Vec<Subscription>,
    _asking: Option<Task<()>>,
}

impl EventEmitter<ReviewEvent> for ReviewSql {}

/// Opens Review SQL for `source`, changes to `table` on the connection
/// named `connection`.
pub fn open_review_sql(
    source: Source,
    driver: Arc<dyn SqlDriver>,
    table: TableRef,
    connection: SharedString,
    production: bool,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ReviewSql> {
    let review = cx.new(|cx| {
        let focus_handle = cx.focus_handle();
        let typed = cx.new(|cx| InputState::new(window, cx).placeholder(table.name.clone()));
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Filter changes")
                .clean_on_escape()
        });
        let sql_editor = cx.new(|cx| new_sql_preview_editor(window, cx));
        let mut subscriptions = vec![
            cx.observe(&typed, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        match &source {
            Source::Draft(structure) => {
                subscriptions.push(cx.observe(structure, |_, _, cx| cx.notify()))
            }
            Source::Rename(name, _) => subscriptions.push(cx.subscribe_in(
                name,
                window,
                |this: &mut ReviewSql, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.apply(window, cx),
                    _ => cx.notify(),
                },
            )),
            Source::Drop(_) => {}
        }
        let review = ReviewSql {
            source,
            driver,
            table,
            connection,
            production,
            one_transaction: true,
            focus_handle,
            typed,
            search,
            sql_editor,
            state: State::Idle,
            dialog: None,
            casts: None,
            dropped: Lost::default(),
            _subscriptions: subscriptions,
            _asking: None,
        };
        // The view that opens the review is busy until this returns.
        cx.defer_in(window, |review, _, cx| review.ask_casts(cx));
        review
    });
    ReviewSql::show(&review, window, cx);
    review
}

/// One change, compiled.
struct Card {
    id: CardId,
    change: SchemaChange,
    sql: Result<ChangeSql, String>,
}

/// What an apply did: the cards that ran, and why it stopped.
struct Ran {
    cards: Vec<CardId>,
    stop: Option<Stop>,
}

struct Stop {
    /// The change that failed.
    card: Option<CardId>,
    /// Whether the change did a part of what it does before it failed.
    halfway: bool,
    error: String,
}

impl Stop {
    fn before_any(error: String) -> Self {
        Self {
            card: None,
            halfway: false,
            error,
        }
    }
}

impl ReviewSql {
    pub(crate) fn sql_editor(&self) -> Entity<EditorState> {
        self.sql_editor.clone()
    }

    fn dialect(&self) -> Dialect {
        self.driver.dialect()
    }

    /// Whether Postgres runs every change in one transaction.
    fn together(&self) -> bool {
        self.dialect().transactional_ddl() && self.one_transaction
    }

    /// The type changes of the draft, by old and new type.
    fn type_changes(&self, cx: &App) -> Vec<(String, String)> {
        let Source::Draft(structure) = &self.source else {
            return Vec::new();
        };
        structure
            .read(cx)
            .draft()
            .changes()
            .into_iter()
            .filter_map(|(_, change)| match change {
                SchemaChange::AlterColumn { from, to, .. } if from.data_type != to.data_type => {
                    Some((from.data_type, to.data_type))
                }
                _ => None,
            })
            .collect()
    }

    /// Asks the server which type changes need their values cast. A type
    /// it cannot answer for runs without a cast, and the server's error
    /// shows on Apply.
    fn ask_casts(&mut self, cx: &mut Context<Self>) {
        let changes = self.type_changes(cx);
        if changes.is_empty() || !self.dialect().may_cast_on_type_change() {
            self.casts = Some(Casts::new());
            return;
        }
        let driver = self.driver.clone();
        let asking = krust_core::spawn(async move {
            let mut casts = Casts::new();
            for (from, to) in changes {
                let cast = driver.type_cast(&from, &to).await.ok().flatten();
                casts.insert((from, to), cast);
            }
            casts
        });
        self._asking = Some(cx.spawn(async move |this, cx| {
            let casts = asking.await.unwrap_or_default();
            this.update(cx, |this, cx| {
                this.casts = Some(casts);
                cx.notify();
            })
            .ok();
        }));
    }

    fn cards(&self, cx: &App) -> Vec<Card> {
        let changes = match &self.source {
            _ if let State::Applying { changes, .. } = &self.state => changes.clone(),
            Source::Draft(structure) => structure.read(cx).draft().changes(),
            Source::Rename(name, _) => {
                let to = name.read(cx).value().trim().to_string();
                if to.is_empty() || to == self.table.name {
                    Vec::new()
                } else {
                    vec![(CardId::CREATE_TABLE, SchemaChange::RenameTable { to })]
                }
            }
            Source::Drop(_) => vec![(CardId::CREATE_TABLE, SchemaChange::DropTable)],
        };
        let dialect = self.dialect();
        changes
            .into_iter()
            .map(|(id, mut change)| {
                if let SchemaChange::AlterColumn { from, to, cast } = &mut change {
                    *cast = self
                        .casts
                        .as_ref()
                        .and_then(|casts| {
                            casts.get(&(from.data_type.clone(), to.data_type.clone()))
                        })
                        .cloned()
                        .flatten();
                }
                Card {
                    id,
                    sql: dialect
                        .schema_change(&self.table, &change)
                        .map_err(|error| error.to_string()),
                    change,
                }
            })
            .collect()
    }

    /// Opens the dialog of `review`.
    pub(crate) fn show(review: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let content = review.clone();
        let first_build = std::cell::Cell::new(true);
        let id = window.open_dialog(cx, move |surface, window, cx| {
            if first_build.replace(false) {
                let rename = match &content.read(cx).source {
                    Source::Rename(name, _) => Some(name.clone()),
                    Source::Draft(_) | Source::Drop(_) => None,
                };
                if let Some(name) = rename {
                    name.update(cx, |name, cx| {
                        name.focus(window, cx);
                        name.select_all(window, cx);
                    });
                } else {
                    let focus = content.read(cx).focus_handle.clone();
                    window.focus(&focus, cx);
                }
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

    /// Whether a change deletes data on Production, so the table's name
    /// must be typed first.
    fn needs_name(&self, cards: &[Card]) -> bool {
        self.production && cards.iter().any(|card| card.change.deletes_data())
    }

    fn can_apply(&self, cards: &[Card], cx: &App) -> bool {
        !cards.is_empty()
            && !self.applying()
            && self.casts.is_some()
            && cards.iter().all(|card| card.sql.is_ok())
            && (!self.needs_name(cards) || self.typed.read(cx).value().trim() == self.table.name)
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cards = self.cards(cx);
        if !self.can_apply(&cards, cx) {
            return;
        }
        let turn = match &self.source {
            Source::Draft(structure) => structure
                .update(cx, |structure, cx| {
                    structure.begin(Work::Structure, window, cx)
                })
                .map(Some),
            Source::Rename(_, running) | Source::Drop(running) => match running(cx) {
                Some(work) => Err(work),
                None => Ok(None),
            },
        };
        let turn = match turn {
            Ok(turn) => turn,
            Err(work) => {
                self.state = State::Failed {
                    message: work.refusal(),
                    card: None,
                };
                return cx.notify();
            }
        };
        let batches: Vec<(CardId, Vec<String>)> = cards
            .iter()
            .filter_map(|card| Some((card.id, card.sql.as_ref().ok()?.statements.clone())))
            .collect();
        let changes: Vec<(CardId, SchemaChange)> = cards
            .into_iter()
            .map(|card| (card.id, card.change))
            .collect();
        let together = self.together();
        let driver = self.driver.clone();
        let reading = self.read_again(cx);
        self.state = State::Applying {
            changes: changes.clone(),
            _task: cx.spawn_in(window, async move |this, cx| {
                if let Some(reading) = reading {
                    let read = reading.await;
                    let goes_on = this.update_in(cx, |this, window, cx| {
                        this.check_shown(read, window, cx) && this.may_drop_rows(window, cx)
                    });
                    if !goes_on.unwrap_or(false) {
                        return;
                    }
                }
                let running = krust_core::spawn(run(driver, batches, together));
                let ran = running.await.unwrap_or_else(|error| Ran {
                    cards: Vec::new(),
                    stop: Some(Stop::before_any(format!("the call stopped: {error}"))),
                });
                let taking_in = this.update_in(cx, |this, window, cx| {
                    this.hand_over(&ran, &changes, window, cx)
                });
                if let Ok(Some(taking_in)) = taking_in {
                    taking_in.await;
                }
                this.update_in(cx, |this, window, cx| {
                    this.finish(ran, changes, together, window, cx)
                })
                .ok();
                drop(turn);
            }),
        };
        cx.notify();
    }

    /// Reads the table that the drafts change once more: MariaDB restates a
    /// whole column, and both stores a whole key, so SQL made from an older
    /// read would take back what someone else changed since. A new table and
    /// a rename or delete of a table restate nothing.
    fn read_again(
        &self,
        cx: &App,
    ) -> Option<impl Future<Output = Result<TableDetails, String>> + use<>> {
        let Source::Draft(structure) = &self.source else {
            return None;
        };
        if structure.read(cx).draft().is_new_table() {
            return None;
        }
        let (driver, table) = (self.driver.clone(), self.table.clone());
        let reading = krust_core::spawn(async move { driver.describe(&table).await });
        Some(async move {
            match reading.await {
                Ok(Ok(details)) if details.columns.is_empty() => {
                    Err("The table has no columns, or it no longer exists.".to_owned())
                }
                Ok(Ok(details)) => Ok(details),
                Ok(Err(error)) => Err(error_text(&error)),
                Err(error) => Err(format!("The call stopped: {error}")),
            }
        })
    }

    /// Whether the changes on screen still are what the drafts do to the
    /// table as `read` has it. If not, the apply stops before it runs
    /// anything, and the review shows the changes as they are now.
    fn check_shown(
        &mut self,
        read: Result<TableDetails, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Source::Draft(structure) = &self.source else {
            return true;
        };
        let why = match read {
            Ok(details) => {
                let same =
                    structure.update(cx, |structure, cx| structure.take_in(details, window, cx));
                if same {
                    return true;
                }
                "The table changed on the server after it was read. Review the changes and \
                 apply again."
                    .to_owned()
            }
            Err(why) => why,
        };
        self.state = State::Failed {
            message: format!("Nothing was changed. {why}").into(),
            card: None,
        };
        self.casts = None;
        self.ask_casts(cx);
        cx.notify();
        false
    }

    /// Whether the draft leaves a place in the table for every pending change
    /// to its rows, or the user agreed to lose the others. Asks when neither
    /// is so, and applies once they agree.
    fn may_drop_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Source::Draft(structure) = &self.source else {
            return true;
        };
        let lost = structure.read(cx).lost_rows(cx);
        if lost.changes.is_empty() || lost == self.dropped {
            return true;
        }
        self.state = State::Idle;
        cx.notify();
        let count = lost.changes.len();
        let text = Discard {
            title: format!(
                "Discard {} {} to {}?",
                count,
                changes_word(count),
                self.table.name
            )
            .into(),
            detail: format!("They wait for Review & apply. {}", will_drop(&lost)).into(),
            action: "Discard and apply",
        };
        let review = cx.entity().downgrade();
        discard::confirm(text, window, cx, move |window, cx| {
            let lost = lost.clone();
            review
                .update(cx, |review, cx| {
                    review.dropped = lost;
                    review.apply(window, cx);
                })
                .ok();
        });
        false
    }

    /// Hands the changes that ran to the view. Returns the read that brings
    /// them into the tab.
    fn hand_over(
        &mut self,
        ran: &Ran,
        changes: &[(CardId, SchemaChange)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<()>> {
        let Source::Draft(structure) = &self.source else {
            return None;
        };
        let halfway = ran.stop.as_ref().is_some_and(|stop| stop.halfway);
        if ran.cards.is_empty() && !halfway {
            return None;
        }
        let moved = changes
            .iter()
            .filter(|(id, _)| ran.cards.contains(id))
            .filter_map(|(_, change)| change.moved())
            .collect();
        let dropped = std::mem::take(&mut self.dropped);
        Some(structure.update(cx, |structure, cx| {
            structure.applied(&ran.cards, moved, dropped, window, cx)
        }))
    }

    /// Closes the dialog, or shows why the apply stopped.
    fn finish(
        &mut self,
        ran: Ran,
        changes: Vec<(CardId, SchemaChange)>,
        together: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let total = changes.len();
        let done = ran.cards.len();
        let halfway = ran.stop.as_ref().filter(|stop| stop.halfway);
        // MariaDB changes a key that keeps its name in two statements.
        let misnamed = halfway.and_then(|stop| {
            changes.iter().find_map(|(id, change)| match change {
                SchemaChange::ChangeForeignKey { from, to, .. } if stop.card == Some(*id) => {
                    Some(format!(
                        "Foreign key {} is changed, but its name is {} now. Apply again to \
                         rename it. ",
                        to.name,
                        temporary_key_name(&from.name)
                    ))
                }
                _ => None,
            })
        });
        let applied: Vec<SchemaChange> = changes
            .into_iter()
            .filter(|(id, _)| ran.cards.contains(id))
            .map(|(_, change)| change)
            .collect();
        if !applied.is_empty() {
            cx.emit(ReviewEvent::Applied(applied));
        }
        match ran.stop {
            None => {
                self.state = State::Idle;
                if let Some(dialog) = self.dialog.take() {
                    dialog.close(window, cx);
                }
            }
            Some(Stop { card, error, .. }) => {
                let message = if together {
                    format!("Nothing was changed: the transaction rolled back. {error}")
                } else {
                    let ran = match (&misnamed, done) {
                        (None, 0) => "Nothing was changed. ".to_owned(),
                        (Some(_), 0) => String::new(),
                        _ => format!(
                            "Applied {done} of {total} {}, then stopped. ",
                            changes_word(total)
                        ),
                    };
                    format!("{ran}{}{error}", misnamed.unwrap_or_default())
                };
                self.state = State::Failed {
                    message: message.into(),
                    card,
                };
            }
        }
        cx.notify();
    }

    fn undo(&mut self, id: CardId, cx: &mut Context<Self>) {
        if matches!(self.state, State::Failed { .. }) {
            self.state = State::Idle;
        }
        if let Source::Draft(structure) = &self.source {
            structure.update(cx, |structure, cx| structure.undo(id, cx));
        }
    }
}

/// Runs each change on tokio: all in one transaction, or one at a time
/// until one fails.
async fn run(
    driver: Arc<dyn SqlDriver>,
    batches: Vec<(CardId, Vec<String>)>,
    together: bool,
) -> Ran {
    if together {
        let statements: Vec<String> = batches.iter().flat_map(|(_, sql)| sql.clone()).collect();
        return match driver.apply_ddl(&statements).await {
            Ok(()) => Ran {
                cards: batches.into_iter().map(|(id, _)| id).collect(),
                stop: None,
            },
            Err(error) => Ran {
                cards: Vec::new(),
                stop: Some(Stop::before_any(error_text(&error))),
            },
        };
    }
    let transactional = driver.dialect().transactional_ddl();
    let mut cards = Vec::new();
    for (id, statements) in batches {
        // MariaDB commits each statement, so each is sent on its own to know
        // which one failed.
        let at_once = if transactional { statements.len() } else { 1 };
        for (at, statements) in statements.chunks(at_once.max(1)).enumerate() {
            if let Err(error) = driver.apply_ddl(statements).await {
                return Ran {
                    cards,
                    stop: Some(Stop {
                        card: Some(id),
                        halfway: at > 0,
                        error: error_text(&error),
                    }),
                };
            }
        }
        cards.push(id);
    }
    Ran { cards, stop: None }
}

/// The server's message with its code, detail and hint.
fn error_text(error: &SqlError) -> String {
    let SqlError::Server(server) = error else {
        return sentence(&error.to_string());
    };
    let mut text = format!("{} ({})", server.message, server.code);
    for extra in [&server.detail, &server.hint].into_iter().flatten() {
        text.push_str(". ");
        text.push_str(extra);
    }
    text
}

/// An error's own text, which starts in lower case, as a sentence.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let mut out: String = chars
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .collect();
    out.push_str(chars.as_str());
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

fn changes_word(count: usize) -> &'static str {
    if count == 1 { "change" } else { "changes" }
}

/// The SQL an apply runs, one statement per line.
fn sql_text(cards: &[Card], together: bool) -> String {
    let mut lines = Vec::new();
    if together {
        lines.push("BEGIN;".to_string());
    }
    for card in cards {
        if let Ok(sql) = &card.sql {
            lines.extend(
                sql.statements
                    .iter()
                    .map(|statement| format!("{statement};")),
            );
        }
    }
    if together {
        lines.push("COMMIT;".to_string());
    }
    lines.join("\n")
}

impl Render for ReviewSql {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cards = self.cards(cx);
        let total = cards.len();
        let together = self.together();
        let sql = sql_text(&cards, together);
        if self.sql_editor.read(cx).value().as_ref() != sql.as_str() {
            self.sql_editor
                .update(cx, |state, cx| state.set_value(sql.clone(), window, cx));
        }

        let viewport = window.viewport_size();
        let max_h = review_dialog_max_height(viewport);
        let sql_height = review_sql_height(&sql, viewport);
        let palette = Palette::of(cx);
        let lines = sql.lines().count();
        let can_apply = self.can_apply(&cards, cx);
        let applying = self.applying();
        let (error, failed) = match &self.state {
            State::Failed { message, card } => (Some(message.clone()), *card),
            State::Idle | State::Applying { .. } => (None, None),
        };
        let table_name = format!("{}.{}", self.table.schema, self.table.name);
        let is_draft = matches!(self.source, Source::Draft(_));
        let query = self.search.read(cx).value();
        let filtering = is_draft && !query.trim().is_empty();
        let undo = is_draft && !applying;
        let rendered: Vec<AnyElement> = cards
            .iter()
            .enumerate()
            .filter_map(|(index, card)| {
                let words = Words::of(&card.change, &self.table, self.driver.dialect(), &palette);
                if filtering
                    && !card_matches(
                        &words,
                        card.sql.as_ref().map_err(String::as_str),
                        query.as_ref(),
                    )
                {
                    return None;
                }
                Some(self.render_card(index, card, words, undo, failed, &palette, cx))
            })
            .collect();
        let shown = rendered.len();
        let title = match &self.source {
            Source::Rename(..) => "Rename table".to_string(),
            Source::Drop(_) => "Delete table".to_string(),
            Source::Draft(_) if filtering => {
                format!(
                    "Review {shown} of {total} structure {}",
                    changes_word(total)
                )
            }
            Source::Draft(_) => format!("Review {total} structure {}", changes_word(total)),
        };
        let needs_name = self.needs_name(&cards);
        let sql_open = cx.try_global::<SqlOpen>().is_some_and(|open| open.0);

        v_flex()
            .id("structure-review")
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
                        Button::new("structure-review-close")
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
                    .when_some(
                        match &self.source {
                            Source::Rename(name, _) => Some(name.clone()),
                            _ => None,
                        },
                        |body, name| {
                            body.child(
                                v_flex()
                                    .flex_none()
                                    .gap_1()
                                    .child(
                                        Label::new("New name")
                                            .text_size(px(12.))
                                            .text_color(palette.muted),
                                    )
                                    .child(Input::new(&name).id("structure-rename").small()),
                            )
                        },
                    )
                    .when(is_draft, |body| {
                        body.child(
                            div().flex_none().child(
                                Input::new(&self.search)
                                    .id("structure-review-search")
                                    .small()
                                    .cleanable(true)
                                    .prefix(
                                        lucide("search").size(px(13.)).text_color(palette.muted),
                                    )
                                    .when(filtering, |input| {
                                        let count =
                                            SharedString::from(format!("{shown} of {total}"));
                                        input.suffix(
                                            div()
                                                .id("structure-review-search-count")
                                                .test_support()
                                                .aria_label(count.clone())
                                                .text_size(px(11.))
                                                .text_color(palette.muted)
                                                .child(count),
                                        )
                                    }),
                            ),
                        )
                    })
                    .child(
                        v_flex()
                            .id("structure-review-changes")
                            .test_support()
                            .flex_auto()
                            .min_h_0()
                            .overflow_y_scroll()
                            .gap_3()
                            .when(rendered.is_empty(), |list| {
                                list.child(
                                    Label::new(match self.source {
                                        Source::Rename(..) => "Type the new name.",
                                        _ if total == 0 => "No changes left.",
                                        _ => "No matching changes.",
                                    })
                                    .text_color(palette.muted),
                                )
                            })
                            .children(rendered),
                    )
                    .child(self.render_sql(&sql, lines, sql_open, sql_height, &palette, cx))
                    .child(self.render_transaction(&palette, cx))
                    .when(needs_name, |body| body.child(self.render_typed(&palette)))
                    .when_some(error, |body, error| {
                        body.child(
                            h_flex()
                                .id("structure-review-error")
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
                                .child(
                                    lucide("circle-alert")
                                        .size(px(14.))
                                        .flex_none()
                                        .text_color(palette.danger),
                                )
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
                    .justify_end()
                    .border_t_1()
                    .border_color(palette.border)
                    .child(
                        Button::new("structure-review-cancel")
                            .label("Cancel")
                            .small()
                            .ghost()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("structure-review-apply")
                            .label(if applying {
                                "Applying…".to_string()
                            } else {
                                match &self.source {
                                    Source::Rename(..) => "Rename table".to_string(),
                                    Source::Drop(_) => "Delete table".to_string(),
                                    Source::Draft(_) => {
                                        format!("Apply {total} {}", changes_word(total))
                                    }
                                }
                            })
                            .small()
                            .primary()
                            .disabled(!can_apply)
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    ),
            )
    }
}

impl ReviewSql {
    #[allow(clippy::too_many_arguments)]
    fn render_card(
        &self,
        index: usize,
        card: &Card,
        words: Words,
        undo: bool,
        failed: Option<CardId>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let failed = failed == Some(card.id);
        let warnings: Vec<&'static str> = card
            .sql
            .as_ref()
            .map(|sql| {
                sql.warnings
                    .iter()
                    .map(|warning| match warning {
                        DdlWarning::MayRewriteTable => {
                            "Older MariaDB versions rebuild the table for this."
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let id = card.id;
        let undoable = undo && id != CardId::CREATE_TABLE;
        let label = SharedString::from(format!("{} {}", words.tag, words.subject));
        let asking = self.casts.is_none()
            && matches!(&card.change, SchemaChange::AlterColumn { from, to, .. }
                if from.data_type != to.data_type);
        let converts = match &card.change {
            SchemaChange::AlterColumn {
                to, cast: Some(_), ..
            } => Some(SharedString::from(format!(
                "Existing values are converted to {}",
                to.data_type
            ))),
            _ => None,
        };
        v_flex()
            .id(("structure-review-card", index))
            .test_support()
            .flex_none()
            .aria_label(label)
            .gap_1()
            .p_3()
            .rounded(px(6.))
            .border_1()
            .border_color(if failed {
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
                            .bg(words.color.opacity(0.12))
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(words.color)
                            .child(words.tag),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_middle()
                            .font_family(mono.clone())
                            .child(words.subject.clone()),
                    )
                    .child(div().flex_1())
                    .when(undoable, |head| {
                        head.child(
                            Button::new(("structure-review-undo", index))
                                .ghost()
                                .xsmall()
                                .icon(lucide("undo-2"))
                                .label("Undo")
                                .on_click(cx.listener(move |this, _, _, cx| this.undo(id, cx))),
                        )
                    }),
            )
            .children(words.details.into_iter().map(|line| {
                div()
                    .text_size(px(12.))
                    .text_color(palette.muted)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(line)
            }))
            .when(asking, |card| {
                card.child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.muted)
                        .child("Checking how values convert…"),
                )
            })
            .when_some(converts, |card, converts| {
                card.child(
                    div()
                        .id(("structure-review-converts", index))
                        .test_support()
                        .aria_label(converts.clone())
                        .text_size(px(12.))
                        .text_color(palette.muted)
                        .child(converts),
                )
            })
            .children(warnings.into_iter().map(|warning| {
                h_flex()
                    .gap_1()
                    .text_size(px(12.))
                    .text_color(palette.warning)
                    .child(lucide("triangle-alert").size(px(13.)))
                    .child(warning)
            }))
            .when_some(self.check_line(index, card, palette, cx), |card, line| {
                card.child(line)
            })
            .when_some(card.sql.as_ref().err(), |card, error| {
                card.child(
                    h_flex()
                        .gap_1()
                        .text_size(px(12.))
                        .text_color(palette.danger)
                        .child(lucide("circle-alert").size(px(13.)))
                        .child(error.clone()),
                )
            })
            .into_any_element()
    }

    /// What is known about the rows a new foreign key would refuse, with
    /// "Check data" while it is not checked.
    fn check_line(
        &self,
        index: usize,
        card: &Card,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (
            Source::Draft(structure),
            SchemaChange::AddForeignKey(key) | SchemaChange::ChangeForeignKey { to: key, .. },
        ) = (&self.source, &card.change)
        else {
            return None;
        };
        let check = structure.read(cx).check(card.id)?.clone();
        let their_table = table_name(&key.referenced_table, &self.table.schema);
        let not_checked = check == Check::NotChecked;
        let (text, color) = match check {
            Check::NothingToCheck | Check::Unmatched(0) => return None,
            Check::NotChecked => (
                "Not checked yet: Production rows are checked only when you ask.".to_owned(),
                palette.warning,
            ),
            Check::Checking => ("Checking…".to_owned(), palette.muted),
            Check::Unmatched(count) => (
                format!(
                    "{} {} no match in {their_table}",
                    rows(count),
                    if count == 1 { "has" } else { "have" }
                ),
                palette.warning,
            ),
            Check::Failed(error) => (error.to_string(), palette.danger),
        };
        let (structure, id) = (structure.clone(), card.id);
        Some(
            h_flex()
                .id(("structure-review-check-line", index))
                .test_support()
                .aria_label(SharedString::from(text.clone()))
                .gap_1()
                .text_size(px(12.))
                .text_color(color)
                .child(lucide("triangle-alert").size(px(13.)))
                .child(text)
                .when(not_checked, |line| {
                    line.child(
                        Button::new(("structure-review-check", index))
                            .ghost()
                            .xsmall()
                            .label("Check data")
                            .on_click(move |_, _, cx| {
                                structure.update(cx, |structure, cx| structure.check_key(id, cx))
                            }),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_sql(
        &self,
        sql: &str,
        lines: usize,
        open: bool,
        sql_height: Pixels,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let copied = sql.to_string();
        let title = SharedString::from(format!("SQL that will run · {lines} lines"));
        v_flex()
            .flex_none()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .id("structure-review-sql-toggle")
                            .test_support()
                            .role(Role::Button)
                            .aria_label(title.clone())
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
                            .child(title)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.set_global(SqlOpen(!open));
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("structure-review-copy")
                            .ghost()
                            .xsmall()
                            .icon(lucide("copy"))
                            .label("Copy SQL")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                            }),
                    ),
            )
            .when(open, |preview| {
                preview.child(
                    div()
                        .id("structure-review-sql")
                        .test_support()
                        .aria_label(SharedString::from(sql.to_string()))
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

    fn render_transaction(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if !self.dialect().transactional_ddl() {
            return div()
                .id("structure-review-one-at-a-time")
                .test_support()
                .flex_none()
                .text_size(px(12.))
                .child(
                    Label::new("MariaDB runs these changes one at a time.")
                        .text_color(palette.muted),
                )
                .into_any_element();
        }
        let this = cx.entity().downgrade();
        div()
            .flex_none()
            .child(
                Checkbox::new("structure-review-transaction")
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
            .into_any_element()
    }

    fn render_typed(&self, palette: &Palette) -> impl IntoElement {
        v_flex()
            .id("structure-review-confirm")
            .test_support()
            .flex_none()
            .gap_1()
            .p_3()
            .rounded(px(6.))
            .bg(palette.danger.opacity(0.09))
            .border_1()
            .border_color(palette.danger.opacity(0.4))
            .child(
                Label::new(format!(
                    "Type {} to delete on {}",
                    self.table.name, self.connection
                ))
                .text_size(px(12.))
                .text_color(palette.danger),
            )
            .child(Input::new(&self.typed).id("structure-review-typed").small())
    }
}

/// How a change reads on its card.
struct Words {
    tag: &'static str,
    color: Hsla,
    subject: SharedString,
    details: Vec<SharedString>,
}

impl Words {
    fn of(change: &SchemaChange, table: &TableRef, dialect: Dialect, palette: &Palette) -> Self {
        let schema = &table.schema;
        let (added, changed, deleted) = (palette.success, palette.accent, palette.danger);
        let words = |tag, color, subject: String, details: Vec<String>| Self {
            tag,
            color,
            subject: subject.into(),
            details: details.into_iter().map(Into::into).collect(),
        };
        match change {
            SchemaChange::CreateTable { columns, .. } => words(
                "Create table",
                added,
                table.name.clone(),
                columns
                    .iter()
                    .map(|column| {
                        format!("{}  ·  {}", column.name, column_summary(column, dialect))
                    })
                    .collect(),
            ),
            SchemaChange::DropTable => words("Delete table", deleted, table.name.clone(), vec![]),
            SchemaChange::RenameTable { to } => words(
                "Rename table",
                changed,
                format!("{}  →  {to}", table.name),
                vec![],
            ),
            SchemaChange::AddColumn(column) => words(
                "Add column",
                added,
                column.name.clone(),
                vec![column_summary(column, dialect)],
            ),
            SchemaChange::AlterColumn { from, to, .. } => words(
                "Change column",
                changed,
                from.name.clone(),
                alter_lines(from, to, dialect),
            ),
            SchemaChange::DropColumn { name } => {
                words("Delete column", deleted, name.clone(), vec![])
            }
            SchemaChange::MoveColumn { column, after } => words(
                "Move column",
                changed,
                column.name.clone(),
                vec![match after {
                    Some(after) => format!("After {after}"),
                    None => "First".to_string(),
                }],
            ),
            SchemaChange::AddIndex {
                name,
                columns,
                unique,
            } => words(
                "Add index",
                added,
                name.clone(),
                vec![if *unique {
                    format!("{}  ·  Unique", columns.join(", "))
                } else {
                    columns.join(", ")
                }],
            ),
            SchemaChange::DropIndex(index) => words(
                "Delete index",
                deleted,
                index.name.clone(),
                vec![index.columns.join(", ")],
            ),
            SchemaChange::AddForeignKey(key) => words(
                "Add foreign key",
                added,
                format!("{}  →  {}", key_columns(key), key_target(key, schema)),
                vec![format!(
                    "ON DELETE {}  ·  ON UPDATE {}",
                    key.on_delete.sql(),
                    key.on_update.sql()
                )],
            ),
            SchemaChange::ChangeForeignKey { from, to, .. } => words(
                "Change foreign key",
                changed,
                from.name.clone(),
                change_key_lines(from, to, schema),
            ),
            SchemaChange::DropForeignKey(key) => words(
                "Delete foreign key",
                deleted,
                key.name.clone(),
                vec![format!(
                    "{}  →  {}",
                    key_columns(key),
                    key_target(key, schema)
                )],
            ),
        }
    }
}

/// `text  ·  NULL  ·  default 'active'  ·  “Shown to support”`.
fn column_summary(column: &ColumnDef, dialect: Dialect) -> String {
    let mut parts = vec![
        column.data_type.clone(),
        if column.nullable {
            "NULL".to_string()
        } else {
            "NOT NULL".to_string()
        },
        match &column.default {
            None => "no default".to_string(),
            Some(own @ (ColumnDefault::AutoIncrement | ColumnDefault::Generated { .. })) => {
                default_text(Some(own), column.nullable, dialect)
            }
            Some(default) => format!(
                "default {}",
                default_text(Some(default), column.nullable, dialect)
            ),
        },
    ];
    if let Some(comment) = &column.comment {
        parts.push(format!("“{comment}”"));
    }
    parts.join("  ·  ")
}

/// A column's default as [`default_text`] writes it, or `none` in diff lines.
fn default_or_none(column: &ColumnDef, dialect: Dialect) -> String {
    match &column.default {
        None => "none".to_string(),
        Some(default) => default_text(Some(default), column.nullable, dialect),
    }
}

/// One line per part of a column that changes: `Default  'standard'  →  'gold'`.
fn alter_lines(from: &ColumnDef, to: &ColumnDef, dialect: Dialect) -> Vec<String> {
    let yes_no = |nullable: bool| if nullable { "Yes" } else { "No" }.to_string();
    let or_none = |text: &Option<String>| text.clone().unwrap_or_else(|| "none".into());
    diff_lines([
        ("Name", from.name.clone(), to.name.clone()),
        ("Type", from.data_type.clone(), to.data_type.clone()),
        ("Nullable", yes_no(from.nullable), yes_no(to.nullable)),
        (
            "Default",
            default_or_none(from, dialect),
            default_or_none(to, dialect),
        ),
        ("Comment", or_none(&from.comment), or_none(&to.comment)),
        ("CHECK", or_none(&from.check), or_none(&to.check)),
    ])
}

/// One line per part of a foreign key that changes: `ON DELETE   NO ACTION  →
/// CASCADE`.
fn change_key_lines(from: &ForeignKey, to: &ForeignKey, schema: &str) -> Vec<String> {
    let rule = |rule: ReferentialAction| rule.sql().to_owned();
    diff_lines([
        ("Name", from.name.clone(), to.name.clone()),
        ("Columns", key_columns(from), key_columns(to)),
        (
            "References",
            key_target(from, schema),
            key_target(to, schema),
        ),
        ("ON DELETE", rule(from.on_delete), rule(to.on_delete)),
        ("ON UPDATE", rule(from.on_update), rule(to.on_update)),
    ])
}

/// `part   before  →  after` for each part that differs.
fn diff_lines<const N: usize>(parts: [(&str, String, String); N]) -> Vec<String> {
    parts
        .into_iter()
        .filter(|(_, before, after)| before != after)
        .map(|(part, before, after)| format!("{part}   {before}  →  {after}"))
        .collect()
}

/// Whether a structure review card matches `query`, case-insensitively across
/// its tag, subject, detail lines, and compiled SQL (or compile error).
fn card_matches(words: &Words, sql: Result<&ChangeSql, &str>, query: &str) -> bool {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    let contains = |text: &str| text.to_lowercase().contains(&needle);
    contains(words.tag)
        || contains(&words.subject)
        || words.details.iter().any(|line| contains(line))
        || match sql {
            Ok(sql) => sql.statements.iter().any(|line| contains(line)),
            Err(error) => contains(error),
        }
}

#[cfg(test)]
mod tests {
    use gpui_kit::Hsla;
    use krust_core::sql::ddl::ChangeSql;

    // Not a glob import: `gpui_kit::*` would shadow `#[test]`.
    use super::{Words, card_matches};

    #[test]
    fn card_matches_checks_tag_subject_details_and_sql() {
        let words = Words {
            tag: "Change column",
            color: Hsla::default(),
            subject: "status".into(),
            details: vec!["Type   varchar(16)  →  text".into()],
        };
        let sql = ChangeSql {
            statements: vec![
                r#"ALTER TABLE "public"."orders" ALTER COLUMN "status" TYPE text"#.into(),
            ],
            warnings: vec![],
        };

        assert!(card_matches(&words, Ok(&sql), "  "));
        assert!(card_matches(&words, Ok(&sql), "CHANGE"));
        assert!(card_matches(&words, Ok(&sql), "STATUS"));
        assert!(card_matches(&words, Ok(&sql), "varchar(16)"));
        assert!(card_matches(&words, Ok(&sql), "ALTER TABLE"));
        assert!(!card_matches(&words, Ok(&sql), "drop index"));

        // Matches error text if SQL failed to compile.
        assert!(card_matches(&words, Err("invalid default"), "INVALID"));
        assert!(!card_matches(&words, Err("invalid default"), "ALTER TABLE"));
    }
}
