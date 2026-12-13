//! SQL editor tab: Tree-sitter highlighted `Editor` with schema-backed
//! completions, statement/selection/script execution, multi-statement result
//! tabs, query cancellation, and per-connection query history.

pub mod completion;
pub mod results;

use std::{
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use gpui_kit::{
    base::input::{Diagnostic, DiagnosticSeverity},
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonCustomVariant, ButtonVariants as _},
        h_flex,
        input::{
            Editor, EditorState, Escape as InputEscape, Position, ShowCompletions,
            highlight_contains,
        },
        label::Label,
        resizable::{resizable_panel, v_resizable},
        table::{DataTable, TableDelegate as _, TableEvent, TableSelection, TableState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use krust_core::{
    connections::{Connected, QuerySession},
    sql::{
        Dialect, Outcome, SqlDriver, SqlError,
        query::{
            HistoryStatus, QueryError, QueryHistory, SchemaCatalog, SourceLocation, locate_error,
            split_statements, statement_at, statements_in_range,
        },
    },
};

use self::{
    completion::SqlCompletionProvider,
    results::{ResultGrid, StatementOutcome, StatementResult},
};
use crate::{
    shell::production_tag,
    table_browser::Owner,
    theme::{Palette, lucide},
};

actions!(sql_editor, [RunQuery, RunScript, CancelQuery, CopyCell]);

const CONTEXT: &str = "SqlEditor";

/// Registers keybindings for the SQL editor and its result grid.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-enter", RunQuery, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-enter", RunQuery, Some("SqlEditor > Input")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-enter", RunQuery, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-enter", RunQuery, Some("SqlEditor > Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-enter", RunScript, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-enter", RunScript, Some("SqlEditor > Input")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-enter", RunScript, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-enter", RunScript, Some("SqlEditor > Input")),
        KeyBinding::new("escape", CancelQuery, Some(CONTEXT)),
        KeyBinding::new(
            "ctrl-space",
            ShowCompletions,
            Some("Input && mode == editor"),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", CopyCell, Some("SqlEditor > DataTable")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-c", CopyCell, Some("SqlEditor > DataTable")),
    ]);
}

enum EditorSession {
    Connecting,
    Ready(QuerySession),
    Failed(SharedString),
}

enum RunState {
    Idle,
    Running {
        run_id: u64,
        started: Instant,
        total: usize,
        completed: usize,
        canceling: bool,
        stop: Arc<AtomicBool>,
    },
}

#[derive(Clone, Copy)]
enum RunMode {
    CurrentOrSelection,
    Script,
}

pub struct SqlEditor {
    owner: Owner,
    dialect: Dialect,
    editor: Entity<EditorState>,
    session: EditorSession,
    run: RunState,
    next_run_id: u64,
    results: Vec<StatementResult>,
    active_result: usize,
    result_subscriptions: Vec<Subscription>,
    history_path: PathBuf,
    history: QueryHistory,
    history_open: bool,
    focus_handle: FocusHandle,
}

impl SqlEditor {
    pub fn new(
        connected: Connected,
        catalog_driver: Arc<dyn SqlDriver>,
        owner: Owner,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let dialect = catalog_driver.dialect();
        let catalog = Arc::new(RwLock::new(SchemaCatalog::default()));
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("sql")
                .placeholder("Write SQL…");
            state.lsp_mut().completion_provider = Some(Rc::new(SqlCompletionProvider::new(
                dialect,
                catalog.clone(),
            )));
            state.lsp_mut().completion_menu.max_width = px(520.);
            state
                .lsp_mut()
                .set_completion_highlighter(Rc::new(highlight_contains));
            state
        });
        editor.update(cx, |state, cx| state.focus(window, cx));

        let history_path = owner
            .connections
            .read(cx)
            .path()
            .and_then(|path| path.parent())
            .map(|dir| QueryHistory::path_for(dir, &owner.id))
            .unwrap_or_else(|| {
                QueryHistory::path_for(&std::env::temp_dir().join("krust"), &owner.id)
            });
        let history = QueryHistory::load(history_path.clone());

        // Load schema metadata on the shared catalog driver so completions stay
        // responsive even while a long query executes on the tab's own session.
        let loading_catalog =
            krust_core::spawn(async move { SchemaCatalog::load(catalog_driver.as_ref()).await });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(loaded)) = loading_catalog.await {
                if let Ok(mut guard) = catalog.write() {
                    *guard = loaded;
                }
                this.update(cx, |_, cx| cx.notify()).ok();
            }
        })
        .detach();

        let connect_inputs = {
            let connections = owner.connections.read(cx);
            match connections.get(&owner.id).cloned() {
                Some(connection) => match connections.password(&owner.id) {
                    Ok(password) => Ok((connection.config, password)),
                    Err(error) => Err(error.to_string()),
                },
                None => Err("connection no longer exists".to_owned()),
            }
        };

        let session = match connect_inputs {
            Ok((config, password)) => {
                let opening = krust_core::spawn(async move {
                    connected.open_sql_driver(&config, password.as_ref()).await
                });
                cx.spawn(async move |this, cx| {
                    let result = opening.await;
                    this.update(cx, |this, cx| {
                        this.session = match result {
                            Ok(Ok(qs)) => EditorSession::Ready(qs),
                            Ok(Err(error)) => EditorSession::Failed(error.to_string().into()),
                            Err(error) => EditorSession::Failed(
                                format!("session task stopped: {error}").into(),
                            ),
                        };
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
                EditorSession::Connecting
            }
            Err(message) => EditorSession::Failed(message.into()),
        };

        Self {
            owner,
            dialect,
            editor,
            session,
            run: RunState::Idle,
            next_run_id: 0,
            results: Vec::new(),
            active_result: 0,
            result_subscriptions: Vec::new(),
            history_path,
            history,
            history_open: false,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn editor(&self) -> &Entity<EditorState> {
        &self.editor
    }

    /// Cancels an active query run, if any. Idempotent if already canceling or idle.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        let RunState::Running {
            canceling, stop, ..
        } = &mut self.run
        else {
            return;
        };
        stop.store(true, Ordering::Relaxed);
        if *canceling {
            return;
        }
        *canceling = true;
        if let EditorSession::Ready(qs) = &self.session {
            let driver = qs.driver();
            krust_core::spawn(async move {
                let _ = driver.cancel().await;
            });
        }
        cx.notify();
    }

    fn is_production(&self, cx: &App) -> bool {
        self.owner
            .connections
            .read(cx)
            .get(&self.owner.id)
            .is_some_and(|connection| connection.production)
    }

    fn can_run(&self) -> bool {
        matches!(self.session, EditorSession::Ready(_)) && matches!(self.run, RunState::Idle)
    }

    fn run_query(&mut self, _: &RunQuery, window: &mut Window, cx: &mut Context<Self>) {
        self.execute(RunMode::CurrentOrSelection, window, cx);
    }

    fn run_script(&mut self, _: &RunScript, window: &mut Window, cx: &mut Context<Self>) {
        self.execute(RunMode::Script, window, cx);
    }

    fn cancel_action(&mut self, _: &CancelQuery, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel(cx);
    }

    fn cancel_on_input_escape(&mut self, _: &InputEscape, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel(cx);
    }

    fn execute(&mut self, mode: RunMode, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_run() {
            return;
        }
        let EditorSession::Ready(qs) = &self.session else {
            return;
        };
        let driver = qs.driver();

        let (full_sql, selection, cursor) = {
            let state = self.editor.read(cx);
            (
                state.text().to_string(),
                state.selected_range(),
                state.cursor(),
            )
        };

        let spans = match mode {
            RunMode::CurrentOrSelection => {
                if selection.start < selection.end {
                    statements_in_range(&full_sql, selection, self.dialect)
                } else {
                    statement_at(&full_sql, cursor, self.dialect)
                        .into_iter()
                        .collect()
                }
            }
            RunMode::Script => split_statements(&full_sql, self.dialect),
        };
        if spans.is_empty() {
            return;
        }

        let executed_sql = if spans.len() == 1 {
            spans[0].sql.to_owned()
        } else {
            let first = spans.first().unwrap().range.start;
            let last = spans.last().unwrap().range.end;
            full_sql[first..last].to_owned()
        };
        let owned_spans: Vec<(String, usize)> = spans
            .into_iter()
            .map(|span| (span.sql.to_owned(), span.range.start))
            .collect();

        self.results.clear();
        self.result_subscriptions.clear();
        self.active_result = 0;
        self.editor.update(cx, |editor, cx| {
            if let Some(diagnostics) = editor.diagnostics_mut() {
                diagnostics.clear();
            }
            cx.notify();
        });

        self.next_run_id = self.next_run_id.saturating_add(1);
        let run_id = self.next_run_id;
        let stop = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        self.run = RunState::Running {
            run_id,
            started,
            total: owned_spans.len(),
            completed: 0,
            canceling: false,
            stop: stop.clone(),
        };
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let mut final_status = HistoryStatus::Ok;
            let mut halted_on_error_or_cancel = false;

            for (stmt_sql, span_start) in owned_spans {
                if stop.load(Ordering::Relaxed) {
                    final_status = HistoryStatus::Canceled;
                    halted_on_error_or_cancel = true;
                    let _ = this.update_in(cx, |this, _, cx| {
                        if !matches!(this.run, RunState::Running { run_id: cur, .. } if cur == run_id)
                        {
                            return;
                        }
                        let index = this.results.len();
                        this.results.push(StatementResult {
                            index,
                            sql: stmt_sql,
                            span_start,
                            elapsed: started.elapsed(),
                            outcome: StatementOutcome::Canceled,
                        });
                        this.active_result = index;
                        cx.notify();
                    });
                    break;
                }

                let stmt_started = Instant::now();
                let exec = krust_core::spawn({
                    let driver = driver.clone();
                    let sql = stmt_sql.clone();
                    async move { driver.execute(&sql).await }
                });
                let raw = exec.await;
                let stmt_elapsed = stmt_started.elapsed();

                let step_result = this.update_in(cx, |this, window, cx| {
                    let RunState::Running {
                        run_id: cur,
                        completed,
                        ..
                    } = &mut this.run
                    else {
                        return (false, None);
                    };
                    if *cur != run_id {
                        return (false, None);
                    }
                    *completed += 1;

                    let outcome = match raw {
                        Ok(result) => result,
                        Err(join_err) => {
                            Err(SqlError::Connection(format!("query task stopped: {join_err}")))
                        }
                    };

                    match outcome {
                        Ok(outcomes) => {
                            if outcomes.is_empty() {
                                let index = this.results.len();
                                this.results.push(StatementResult {
                                    index,
                                    sql: stmt_sql,
                                    span_start,
                                    elapsed: stmt_elapsed,
                                    outcome: StatementOutcome::Affected(0),
                                });
                            } else {
                                for item in outcomes {
                                    let index = this.results.len();
                                    let stmt_outcome = match item {
                                        Outcome::Rows(rs) => {
                                            let row_count = rs.len();
                                            let table = cx.new(|cx| {
                                                TableState::new(ResultGrid::new(rs), window, cx)
                                                    .cell_selectable(true)
                                                    .row_header(false)
                                                    .col_selectable(false)
                                                    .col_movable(false)
                                            });
                                            let sub = cx.subscribe_in(
                                                &table,
                                                window,
                                                |_, table, event: &TableEvent, _, cx| {
                                                    if let TableEvent::ColumnWidthsChanged(widths) =
                                                        event
                                                    {
                                                        let widths = widths.clone();
                                                        table.update(cx, |table, _| {
                                                            table.delegate_mut().set_widths(widths)
                                                        });
                                                    }
                                                },
                                            );
                                            this.result_subscriptions.push(sub);
                                            StatementOutcome::Rows { row_count, table }
                                        }
                                        Outcome::Affected(count) => {
                                            StatementOutcome::Affected(count)
                                        }
                                    };
                                    this.results.push(StatementResult {
                                        index,
                                        sql: stmt_sql.clone(),
                                        span_start,
                                        elapsed: stmt_elapsed,
                                        outcome: stmt_outcome,
                                    });
                                }
                            }
                            cx.notify();
                            (true, None)
                        }
                        Err(SqlError::Canceled) => {
                            let index = this.results.len();
                            this.results.push(StatementResult {
                                index,
                                sql: stmt_sql,
                                span_start,
                                elapsed: stmt_elapsed,
                                outcome: StatementOutcome::Canceled,
                            });
                            this.active_result = index;
                            cx.notify();
                            (false, Some(HistoryStatus::Canceled))
                        }
                        Err(error) => {
                            let query_err = locate_error(&full_sql, span_start, &stmt_sql, &error);
                            if let Some(location) = query_err.location {
                                let diagnostic = build_diagnostic(&full_sql, location, &query_err);
                                this.editor.update(cx, |editor, cx| {
                                    if let Some(diagnostics) = editor.diagnostics_mut() {
                                        diagnostics.push(diagnostic);
                                    }
                                    cx.notify();
                                });
                            }
                            let status = HistoryStatus::Error(query_err.message.clone());
                            let index = this.results.len();
                            this.results.push(StatementResult {
                                index,
                                sql: stmt_sql,
                                span_start,
                                elapsed: stmt_elapsed,
                                outcome: StatementOutcome::Error(query_err),
                            });
                            this.active_result = index;
                            cx.notify();
                            (false, Some(status))
                        }
                    }
                });

                match step_result {
                    Ok((true, _)) => {}
                    Ok((false, Some(status))) => {
                        final_status = status;
                        halted_on_error_or_cancel = true;
                        break;
                    }
                    Ok((false, None)) | Err(_) => return,
                }
            }

            let _ = this.update_in(cx, |this, _, cx| {
                let RunState::Running {
                    run_id: cur,
                    started,
                    ..
                } = &this.run
                else {
                    return;
                };
                if *cur != run_id {
                    return;
                }
                let total_ms = started.elapsed().as_millis() as u64;
                let _ = this.history.record(&executed_sql, total_ms, final_status);
                this.run = RunState::Idle;
                if !halted_on_error_or_cancel {
                    this.active_result = 0;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_result_cell(&mut self, _: &CopyCell, _: &mut Window, cx: &mut Context<Self>) {
        let Some(StatementResult {
            outcome: StatementOutcome::Rows { table, .. },
            ..
        }) = self.results.get(self.active_result)
        else {
            return;
        };
        let state = table.read(cx);
        let grid = state.delegate();
        let text = match state.selection() {
            TableSelection::Cell(row, col) => grid.cell_text(row, col, cx),
            TableSelection::Row(row) => (1..grid.columns_count(cx))
                .map(|col| grid.cell_text(row, col, cx))
                .collect::<Vec<_>>()
                .join("\t"),
            TableSelection::Column(_) | TableSelection::None => return,
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn goto_location(
        &mut self,
        location: SourceLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = Position::new(
            location.line.saturating_sub(1) as u32,
            location.column.saturating_sub(1) as u32,
        );
        self.editor.update(cx, |editor, cx| {
            editor.set_cursor_position(position, window, cx);
        });
    }

    fn toggle_history(&mut self, cx: &mut Context<Self>) {
        self.history_open = !self.history_open;
        if self.history_open {
            self.history = QueryHistory::load(self.history_path.clone());
        }
        cx.notify();
    }

    fn load_history_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sql) = self
            .history
            .entries()
            .get(index)
            .map(|entry| entry.sql.clone())
        else {
            return;
        };
        self.editor.update(cx, |editor, cx| {
            editor.set_value(sql, window, cx);
            editor.focus(window, cx);
        });
        cx.notify();
    }

    fn clear_history(&mut self, cx: &mut Context<Self>) {
        let _ = self.history.clear();
        cx.notify();
    }
}

impl Focusable for SqlEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SqlEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let editor_pane = v_flex()
            .size_full()
            .bg(palette.background)
            .child(self.render_toolbar(&palette, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(&self.editor).h_full().bordered(false)),
            );

        let split = v_resizable("sql-editor-split")
            .child(resizable_panel().child(editor_pane))
            .child(
                resizable_panel()
                    .size(px(260.))
                    .size_range(px(120.)..px(600.))
                    .child(self.render_results(&palette, cx)),
            );

        h_flex()
            .id("sql-editor")
            .test_support()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::run_query))
            .on_action(cx.listener(Self::run_script))
            .on_action(cx.listener(Self::cancel_action))
            .on_action(cx.listener(Self::cancel_on_input_escape))
            .on_action(cx.listener(Self::copy_result_cell))
            .size_full()
            .bg(palette.background)
            .text_size(px(13.))
            .child(div().flex_1().min_w_0().h_full().child(split))
            .when(self.history_open, |root| {
                root.child(self.render_history(&palette, cx))
            })
    }
}

impl SqlEditor {
    fn render_toolbar(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let can_run = self.can_run();
        let can_cancel = matches!(
            self.run,
            RunState::Running {
                canceling: false,
                ..
            }
        );
        let production = self.is_production(cx);

        let (status_text, status_color, progress): (SharedString, Hsla, Option<SharedString>) =
            match (&self.session, &self.run) {
                (EditorSession::Connecting, _) => ("Connecting…".into(), palette.warning, None),
                (EditorSession::Failed(error), _) => (
                    format!("Connection failed: {error}").into(),
                    palette.danger,
                    None,
                ),
                (EditorSession::Ready(_), RunState::Idle) => ("Ready".into(), palette.muted, None),
                (
                    EditorSession::Ready(_),
                    RunState::Running {
                        canceling: true, ..
                    },
                ) => ("Canceling…".into(), palette.warning, None),
                (
                    EditorSession::Ready(_),
                    RunState::Running {
                        canceling: false,
                        total,
                        completed,
                        ..
                    },
                ) => {
                    let progress = (*total > 1)
                        .then(|| format!("{}/{total}", (*completed + 1).min(*total)).into());
                    ("Running…".into(), palette.accent, progress)
                }
            };

        let quiet_danger = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(palette.muted)
            .hover(palette.hover)
            .hover_foreground(palette.danger)
            .active(palette.elevated);

        #[cfg(target_os = "macos")]
        let (run_tip, script_tip) = (
            "Run current statement or selection (Cmd+Enter)",
            "Run all statements in the editor (Cmd+Shift+Enter)",
        );
        #[cfg(not(target_os = "macos"))]
        let (run_tip, script_tip) = (
            "Run current statement or selection (Ctrl+Enter)",
            "Run all statements in the editor (Ctrl+Shift+Enter)",
        );

        h_flex()
            .id("sql-toolbar")
            .h(px(36.))
            .flex_none()
            .px_2()
            .gap_2()
            .bg(palette.panel)
            .border_b_1()
            .border_color(palette.border)
            .child(
                Button::new("sql-run")
                    .primary()
                    .xsmall()
                    .icon(lucide("play"))
                    .label("Run")
                    .tooltip(run_tip)
                    .disabled(!can_run)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.execute(RunMode::CurrentOrSelection, window, cx)
                    })),
            )
            .child(
                Button::new("sql-run-script")
                    .ghost()
                    .xsmall()
                    .icon(lucide("fast-forward"))
                    .label("Run script")
                    .tooltip(script_tip)
                    .disabled(!can_run)
                    .on_click(
                        cx.listener(|this, _, window, cx| {
                            this.execute(RunMode::Script, window, cx)
                        }),
                    ),
            )
            .child(
                Button::new("sql-cancel")
                    .xsmall()
                    .custom(quiet_danger)
                    .icon(lucide("square"))
                    .label("Cancel")
                    .tooltip("Cancel running query (Escape)")
                    .disabled(!can_cancel)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(palette.border))
            .child(
                Button::new("sql-history")
                    .ghost()
                    .xsmall()
                    .icon(lucide("clock"))
                    .label("History")
                    .selected(self.history_open)
                    .tooltip("Show query history for this connection")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_history(cx))),
            )
            .child(div().flex_1())
            .when(production, |bar| bar.child(production_tag(palette)))
            .when_some(progress, |bar, step| {
                bar.child(
                    Label::new(step)
                        .text_size(px(11.))
                        .text_color(palette.muted),
                )
            })
            .child(
                div()
                    .id("sql-status")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(status_text.clone())
                    .child(
                        Label::new(status_text)
                            .text_size(px(12.))
                            .text_color(status_color),
                    ),
            )
    }

    fn render_results(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let base = v_flex()
            .id("sql-results")
            .size_full()
            .bg(palette.background)
            .border_t_1()
            .border_color(palette.border);

        if self.results.is_empty() {
            #[cfg(target_os = "macos")]
            let hint =
                "Run a statement with Cmd+Enter, or run the full script with Cmd+Shift+Enter.";
            #[cfg(not(target_os = "macos"))]
            let hint =
                "Run a statement with Ctrl+Enter, or run the full script with Ctrl+Shift+Enter.";
            let text = match &self.run {
                RunState::Running {
                    canceling: true, ..
                } => "Canceling query…",
                RunState::Running { .. } => "Running query…",
                RunState::Idle => hint,
            };
            return base
                .items_center()
                .justify_center()
                .child(Label::new(text).text_color(palette.muted))
                .into_any_element();
        }

        let active = self.active_result.min(self.results.len() - 1);
        let tab_strip = h_flex()
            .id("sql-result-tabs")
            .h(px(30.))
            .flex_none()
            .bg(palette.panel)
            .border_b_1()
            .border_color(palette.border)
            .overflow_x_scroll()
            .children(self.results.iter().enumerate().map(|(index, result)| {
                let selected = index == active;
                let label = result.tab_label();
                let color = match &result.outcome {
                    StatementOutcome::Error(_) => palette.danger,
                    StatementOutcome::Canceled => palette.warning,
                    StatementOutcome::Rows { .. } | StatementOutcome::Affected(_) => {
                        if selected {
                            palette.text
                        } else {
                            palette.muted
                        }
                    }
                };
                h_flex()
                    .id(SharedString::from(format!("sql-result-tab:{index}")))
                    .test_support()
                    .role(Role::Tab)
                    .aria_label(label.clone())
                    .aria_selected(selected)
                    .h_full()
                    .px_3()
                    .flex_none()
                    .cursor_pointer()
                    .border_r_1()
                    .border_color(palette.border)
                    .relative()
                    .when(selected, |tab| {
                        tab.bg(palette.background).child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_0()
                                .right_0()
                                .h(px(2.))
                                .bg(palette.accent),
                        )
                    })
                    .child(Label::new(label).text_size(px(12.)).text_color(color))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_result = index;
                        cx.notify();
                    }))
            }));

        let current = &self.results[active];
        let body = match &current.outcome {
            StatementOutcome::Rows { row_count, table } => {
                let footer = format!(
                    "{row_count} {} · {} ms",
                    if *row_count == 1 { "row" } else { "rows" },
                    current.elapsed.as_millis()
                );
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div().flex_1().min_h_0().relative().child(
                            div().absolute().inset_0().child(
                                DataTable::new(table)
                                    .with_size(px(28.))
                                    .bordered(false)
                                    .accessibility_label(current.tab_label()),
                            ),
                        ),
                    )
                    .child(
                        h_flex()
                            .h(px(24.))
                            .flex_none()
                            .px_3()
                            .border_t_1()
                            .border_color(palette.border)
                            .bg(palette.panel)
                            .child(
                                Label::new(footer)
                                    .text_size(px(11.))
                                    .text_color(palette.muted),
                            ),
                    )
                    .into_any_element()
            }
            StatementOutcome::Affected(count) => {
                let text = format!(
                    "{count} {} affected · {} ms",
                    if *count == 1 { "row" } else { "rows" },
                    current.elapsed.as_millis()
                );
                h_flex()
                    .id("sql-affected")
                    .test_support()
                    .aria_label(text.clone())
                    .p_4()
                    .gap_2()
                    .items_center()
                    .child(
                        lucide("circle-check")
                            .size(px(15.))
                            .text_color(palette.success),
                    )
                    .child(Label::new(text).text_color(palette.text))
                    .into_any_element()
            }
            StatementOutcome::Error(err) => {
                let summary: SharedString = match err.location {
                    Some(loc) => {
                        format!("Line {}, column {}: {}", loc.line, loc.column, err.message).into()
                    }
                    None => err.message.clone().into(),
                };
                let mono = cx.theme().mono_font_family.clone();
                v_flex()
                    .id("sql-error")
                    .test_support()
                    .aria_label(summary)
                    .p_4()
                    .gap_2()
                    .overflow_y_scroll()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                lucide("circle-alert")
                                    .size(px(15.))
                                    .text_color(palette.danger),
                            )
                            .child(
                                Label::new(err.message.clone())
                                    .text_color(palette.danger)
                                    .font_weight(FontWeight::MEDIUM),
                            )
                            .when_some(err.code.clone(), |row, code| {
                                row.child(
                                    div()
                                        .px_1()
                                        .rounded(px(3.))
                                        .bg(palette.elevated)
                                        .font_family(mono)
                                        .child(
                                            Label::new(code)
                                                .text_size(px(11.))
                                                .text_color(palette.muted),
                                        ),
                                )
                            }),
                    )
                    .when_some(err.detail.clone(), |panel, detail| {
                        panel.child(
                            Label::new(format!("Detail: {detail}"))
                                .text_size(px(12.))
                                .text_color(palette.muted),
                        )
                    })
                    .when_some(err.hint.clone(), |panel, hint| {
                        panel.child(
                            Label::new(format!("Hint: {hint}"))
                                .text_size(px(12.))
                                .text_color(palette.muted),
                        )
                    })
                    .when_some(err.location, |panel, loc| {
                        panel.child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Label::new(format!("Line {}, column {}", loc.line, loc.column))
                                        .text_size(px(12.))
                                        .text_color(palette.muted),
                                )
                                .child(
                                    Button::new("sql-error-goto")
                                        .ghost()
                                        .xsmall()
                                        .icon(lucide("corner-down-right"))
                                        .label(format!("Go to line {}", loc.line))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.goto_location(loc, window, cx)
                                        })),
                                ),
                        )
                    })
                    .into_any_element()
            }
            StatementOutcome::Canceled => {
                let text = format!("Query canceled · {} ms", current.elapsed.as_millis());
                h_flex()
                    .id("sql-canceled")
                    .test_support()
                    .aria_label("Query canceled")
                    .p_4()
                    .gap_2()
                    .items_center()
                    .child(lucide("ban").size(px(15.)).text_color(palette.warning))
                    .child(Label::new(text).text_color(palette.warning))
                    .into_any_element()
            }
        };

        base.child(tab_strip).child(body).into_any_element()
    }

    fn render_history(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.history.entries();
        let mono = cx.theme().mono_font_family.clone();
        v_flex()
            .id("sql-history-panel")
            .w(px(300.))
            .h_full()
            .flex_none()
            .bg(palette.panel)
            .border_l_1()
            .border_color(palette.border)
            .child(
                h_flex()
                    .h(px(36.))
                    .flex_none()
                    .px_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        Label::new("History")
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text),
                    )
                    .child(
                        Label::new(format!("{}", entries.len()))
                            .text_size(px(11.))
                            .text_color(palette.muted),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("sql-history-clear")
                            .ghost()
                            .xsmall()
                            .icon(lucide("trash"))
                            .tooltip("Clear history")
                            .accessibility_label("Clear history")
                            .disabled(entries.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.clear_history(cx))),
                    )
                    .child(
                        Button::new("sql-history-close")
                            .ghost()
                            .xsmall()
                            .icon(lucide("x"))
                            .tooltip("Close history")
                            .accessibility_label("Close history")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_history(cx))),
                    ),
            )
            .child(
                v_flex()
                    .id("sql-history-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(entries.is_empty(), |list| {
                        list.p_4()
                            .child(Label::new("No queries run yet.").text_color(palette.muted))
                    })
                    .children(entries.iter().enumerate().map(|(index, entry)| {
                        let preview = one_line_preview(&entry.sql);
                        let (badge, badge_color) = match &entry.status {
                            HistoryStatus::Ok => ("OK", palette.success),
                            HistoryStatus::Error(_) => ("Error", palette.danger),
                            HistoryStatus::Canceled => ("Canceled", palette.warning),
                        };
                        let elapsed = format!("{} ms", entry.elapsed_ms);
                        v_flex()
                            .id(SharedString::from(format!("sql-history-item:{index}")))
                            .test_support()
                            .role(Role::Button)
                            .aria_label(entry.sql.clone())
                            .px_3()
                            .py_2()
                            .gap_1()
                            .cursor_pointer()
                            .border_b_1()
                            .border_color(palette.border)
                            .hover(|item| item.bg(palette.hover))
                            .child(
                                div().font_family(mono.clone()).child(
                                    Label::new(preview)
                                        .text_size(px(12.))
                                        .text_color(palette.text)
                                        .truncate(),
                                ),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Label::new(badge)
                                            .text_size(px(11.))
                                            .text_color(badge_color),
                                    )
                                    .child(
                                        Label::new(elapsed)
                                            .text_size(px(11.))
                                            .text_color(palette.muted),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.load_history_entry(index, window, cx)
                            }))
                    })),
            )
    }
}

/// Builds an editor error diagnostic highlighting the offending token on `location.line`.
pub(crate) fn build_diagnostic(
    full_sql: &str,
    location: SourceLocation,
    error: &QueryError,
) -> Diagnostic {
    let line = location.line.saturating_sub(1) as u32;
    let col_start = location.column.saturating_sub(1) as u32;

    let mut byte_start = location.byte_offset.min(full_sql.len());
    while byte_start > 0 && !full_sql.is_char_boundary(byte_start) {
        byte_start -= 1;
    }

    let rest = &full_sql[byte_start..];
    let line_rest = rest.split('\n').next().unwrap_or("");
    let line_rest = line_rest.strip_suffix('\r').unwrap_or(line_rest);

    let token_chars = if let Some(first) = line_rest.chars().next() {
        if first.is_alphanumeric() || first == '_' || first == '$' {
            line_rest
                .chars()
                .take_while(|ch| ch.is_alphanumeric() || *ch == '_' || *ch == '$')
                .count()
        } else if first.is_whitespace() {
            line_rest.chars().count().max(1)
        } else {
            line_rest
                .chars()
                .take_while(|ch| !ch.is_whitespace())
                .count()
        }
    } else {
        1
    };

    let col_end = col_start.saturating_add(token_chars.max(1) as u32);
    let mut diagnostic = Diagnostic::new(
        Position::new(line, col_start)..Position::new(line, col_end),
        error.message.clone(),
    )
    .with_severity(DiagnosticSeverity::Error);
    if let Some(code) = &error.code {
        diagnostic = diagnostic.with_code(code.clone());
    }
    diagnostic
}

fn one_line_preview(sql: &str) -> SharedString {
    const MAX_LEN: usize = 96;
    let collapsed: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_LEN {
        return collapsed.into();
    }
    let mut trimmed: String = collapsed.chars().take(MAX_LEN).collect();
    trimmed.push('…');
    trimmed.into()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{base::input::DiagnosticSeverity, component::input::Position};
    use krust_core::sql::query::{QueryError, SourceLocation};

    use super::{build_diagnostic, one_line_preview};

    #[test]
    fn build_diagnostic_uses_zero_based_line_and_token_span() {
        let sql = "SELECT 1;\nSELECT * FROM nonexistent_table";
        let offset = sql.find("nonexistent_table").unwrap();
        let error = QueryError {
            message: "relation \"nonexistent_table\" does not exist".into(),
            code: Some("42P01".into()),
            detail: None,
            hint: None,
            location: Some(SourceLocation {
                line: 2,
                column: 15,
                byte_offset: offset,
            }),
        };

        let diagnostic = build_diagnostic(sql, error.location.unwrap(), &error);
        assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
        assert_eq!(diagnostic.code.as_deref(), Some("42P01"));
        assert_eq!(diagnostic.range.start, Position::new(1, 14));
        assert_eq!(
            diagnostic.range.end,
            Position::new(1, 14 + "nonexistent_table".len() as u32)
        );
    }

    #[test]
    fn one_line_preview_collapses_whitespace_and_truncates() {
        assert_eq!(
            one_line_preview("SELECT\n  1,\n  2\nFROM t"),
            "SELECT 1, 2 FROM t"
        );
        let long = "a".repeat(120);
        let preview = one_line_preview(&long);
        assert!(preview.ends_with('…'));
        assert_eq!(preview.chars().count(), 97);
    }
}
