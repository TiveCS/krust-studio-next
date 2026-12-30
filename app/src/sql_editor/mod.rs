//! SQL editor tab: Tree-sitter highlighted `Editor` with schema-backed
//! completions, statement/selection/script execution, multi-statement result
//! tabs, query cancellation, and per-connection query history.

pub mod completion;
pub mod results;

use std::{
    cell::Cell,
    collections::BTreeSet,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use gpui_kit::{
    base::input::{Copy as InputCopy, Cut as InputCut, Diagnostic, DiagnosticSeverity},
    component::{
        ActiveTheme as _, Disableable as _, FocusableExt as _, IndexPath, Selectable as _,
        Sizable as _,
        button::{Button, ButtonCustomVariant, ButtonVariants as _},
        h_flex,
        input::{
            Editor, EditorState, Enter as InputEnter, Escape as InputEscape, IndentInline, Input,
            InputEditsEvent, InputEvent, InputState, Position, ShowCompletions, highlight_contains,
        },
        label::Label,
        resizable::{resizable_panel, v_resizable},
        searchable_list::SearchableListItem,
        select::{SearchableVec, Select, SelectEvent, SelectState},
        table::{DataTable, TableDelegate as _, TableEvent, TableSelection, TableState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use krust_core::{
    connections::{Connected, QuerySession, Session},
    model::{Cell as ResultCell, ColumnKind, ConnectionConfig, SqlConfig},
    preferences::Preferences,
    sql::{
        Dialect, Outcome, SqlDriver, SqlError,
        query::{
            HistoryStatus, QueryError, QueryHistory, SchemaCatalog, SourceLocation, copy_lines,
            delete_lines, find_all_occurrences, keyword_to_uppercase, line_text_at, locate_error,
            move_lines, next_occurrence, parse_goto_line, select_line, split_statements,
            statement_at, statements_in_range, toggle_line_comment, word_range_at,
        },
    },
};

use self::{
    completion::SqlCompletionProvider,
    results::{ResultGrid, StatementOutcome, StatementResult},
};
use crate::{
    shell::{production_tag, tree::ObjectTree},
    table_browser::{Owner, thousands},
    theme::{Palette, lucide},
    value_editor::{Access, OpenInEditor, OpenValue, ValueEditor},
};

actions!(
    sql_editor,
    [
        RunQuery,
        RunScript,
        CancelQuery,
        CopyCell,
        ToggleLineComment,
        SelectNextOccurrence,
        SelectAllOccurrences,
        SelectLine,
        DeleteLine,
        MoveLineUp,
        MoveLineDown,
        CopyLineUp,
        CopyLineDown,
        GoToLine,
    ]
);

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
        KeyBinding::new("cmd-/", ToggleLineComment, Some("SqlEditor > Input")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-/", ToggleLineComment, Some("SqlEditor > Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-d", SelectNextOccurrence, Some("SqlEditor > Input")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-d", SelectNextOccurrence, Some("SqlEditor > Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "cmd-shift-l",
            SelectAllOccurrences,
            Some("SqlEditor > Input"),
        ),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new(
            "ctrl-shift-l",
            SelectAllOccurrences,
            Some("SqlEditor > Input"),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-l", SelectLine, Some("SqlEditor > Input")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-l", SelectLine, Some("SqlEditor > Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-k", DeleteLine, Some("SqlEditor > Input")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-k", DeleteLine, Some("SqlEditor > Input")),
        KeyBinding::new("alt-up", MoveLineUp, Some("SqlEditor > Input")),
        KeyBinding::new("alt-down", MoveLineDown, Some("SqlEditor > Input")),
        KeyBinding::new("shift-alt-up", CopyLineUp, Some("SqlEditor > Input")),
        KeyBinding::new("shift-alt-down", CopyLineDown, Some("SqlEditor > Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-g", GoToLine, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-g", GoToLine, Some("SqlEditor > Input")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-g", GoToLine, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-g", GoToLine, Some("SqlEditor > Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", CopyCell, Some("SqlEditor > DataTable")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-c", CopyCell, Some("SqlEditor > DataTable")),
        KeyBinding::new("shift-enter", OpenInEditor, Some("SqlEditor > DataTable")),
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

/// What the editor knows about its session's connection to the server.
enum Link {
    Ok,
    /// The connection dropped and krust opened a new one, which lost what
    /// the old session held.
    Reset,
    /// A statement failed on the connection and opening it again did not
    /// help.
    Lost,
    Reconnecting,
    ReconnectFailed(SharedString),
}

/// What a run executes: the statement at the cursor (or the selection), or
/// the whole script.
#[derive(Clone, Copy)]
pub enum RunMode {
    CurrentOrSelection,
    Script,
}

enum FocusScope {
    MariaDb {
        databases: Vec<String>,
        selected: Option<String>,
        switching: bool,
    },
    Postgres {
        databases: Vec<String>,
        selected_database: Option<String>,
        schemas: Vec<String>,
        selected_schema: Option<String>,
        switching: bool,
    },
}

impl FocusScope {
    fn empty(dialect: Dialect) -> Self {
        match dialect {
            Dialect::MariaDb => Self::MariaDb {
                databases: Vec::new(),
                selected: None,
                switching: false,
            },
            Dialect::Postgres => Self::Postgres {
                databases: Vec::new(),
                selected_database: None,
                schemas: Vec::new(),
                selected_schema: None,
                switching: false,
            },
        }
    }

    fn is_switching(&self) -> bool {
        match self {
            Self::MariaDb { switching, .. } | Self::Postgres { switching, .. } => *switching,
        }
    }

    fn set_switching(&mut self, value: bool) {
        match self {
            Self::MariaDb { switching, .. } | Self::Postgres { switching, .. } => {
                *switching = value;
            }
        }
    }
}

fn sql_config(config: &ConnectionConfig) -> Option<&SqlConfig> {
    match config {
        ConnectionConfig::Postgres(sql) | ConnectionConfig::MariaDb(sql) => Some(sql),
        _ => None,
    }
}

async fn load_sql_context(
    driver: &Arc<dyn SqlDriver>,
    allowed: Option<&BTreeSet<String>>,
    default_db: Option<&str>,
) -> (FocusScope, Option<String>, Option<SchemaCatalog>) {
    match driver.dialect() {
        Dialect::MariaDb => {
            let all_dbs = driver.databases().await.unwrap_or_default();
            let mut visible_dbs = all_dbs.clone();
            if let Some(allowed) = allowed {
                visible_dbs.retain(|db| allowed.contains(db));
            }
            let current = driver.current_database().await.ok().flatten();
            let selected = if let Some(current) = current {
                Some(current)
            } else if let Some(db) = default_db.filter(|db| !db.is_empty())
                && all_dbs.iter().any(|candidate| candidate == db)
                && driver.use_schema(db).await.is_ok()
            {
                Some(db.to_owned())
            } else if visible_dbs.len() == 1 && driver.use_schema(&visible_dbs[0]).await.is_ok() {
                Some(visible_dbs[0].clone())
            } else {
                None
            };
            let catalog =
                SchemaCatalog::load_filtered(driver.as_ref(), allowed, selected.as_deref())
                    .await
                    .ok();
            (
                FocusScope::MariaDb {
                    databases: visible_dbs,
                    selected,
                    switching: false,
                },
                None,
                catalog,
            )
        }
        Dialect::Postgres => {
            let databases = driver.databases().await.unwrap_or_default();
            let current_db = driver
                .current_database()
                .await
                .ok()
                .flatten()
                .or_else(|| default_db.filter(|db| !db.is_empty()).map(str::to_owned));
            let mut schemas = driver.schemas().await.unwrap_or_default();
            if let Some(allowed) = allowed {
                schemas.retain(|schema| allowed.contains(schema));
            }
            let selected_schema = if schemas.iter().any(|schema| schema == "public") {
                Some("public".to_owned())
            } else {
                schemas.first().cloned()
            };
            if let Some(schema) = &selected_schema
                && schema != "public"
            {
                let _ = driver.use_schema(schema).await;
            }
            let catalog =
                SchemaCatalog::load_filtered(driver.as_ref(), allowed, selected_schema.as_deref())
                    .await
                    .ok();
            (
                FocusScope::Postgres {
                    databases,
                    selected_database: current_db.clone(),
                    schemas,
                    selected_schema,
                    switching: false,
                },
                current_db,
                catalog,
            )
        }
    }
}

/// Tells the shell that the SQL changed, typed or loaded from history, so
/// it saves the connection's workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqlEditorEvent {
    SqlChanged,
}

struct OccurrenceSearch {
    needle: String,
    whole_word: bool,
    last: std::ops::Range<usize>,
}

struct GoToLineBar {
    input: Entity<InputState>,
    _subscription: Subscription,
}

/// One database or schema item in the SQL editor's context selector.
#[derive(Clone, PartialEq, Eq)]
struct ScopeOption {
    prefix: &'static str,
    name: String,
}

impl SearchableListItem for ScopeOption {
    type Value = String;

    fn title(&self) -> SharedString {
        self.name.clone().into()
    }

    fn value(&self) -> &String {
        &self.name
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .id(SharedString::from(format!("{}:{}", self.prefix, self.name)))
            .test_support()
            .aria_label(self.name.clone())
            .child(self.name.clone())
    }
}

/// Orders `items` so the active selection comes first while preserving relative order.
fn ordered_with_current_first(items: &[String], selected: Option<&str>) -> Vec<String> {
    let mut ordered = Vec::with_capacity(items.len());
    if let Some(current) = selected
        && items.iter().any(|item| item == current)
    {
        ordered.push(current.to_owned());
    }
    for item in items {
        if selected != Some(item.as_str()) {
            ordered.push(item.clone());
        }
    }
    ordered
}

pub struct SqlEditor {
    owner: Owner,
    connected: Connected,
    dialect: Dialect,
    editor: Entity<EditorState>,
    /// Active Ctrl+D occurrence search, keeping whether it started from a whole word.
    occurrence: Option<OccurrenceSearch>,
    /// Inline Go to line (`Ctrl+G`) bar when open.
    goto_bar: Option<GoToLineBar>,
    /// Set while the editor rewrites its own text, so the rewrite does not
    /// open the completion menu.
    completion_muted: Rc<Cell<bool>>,
    /// Read when a keyword could be upper-cased.
    preferences: Entity<Preferences>,
    catalog: Arc<RwLock<SchemaCatalog>>,
    scope: FocusScope,
    db_select: Entity<SelectState<SearchableVec<ScopeOption>>>,
    schema_select: Entity<SelectState<SearchableVec<ScopeOption>>>,
    synced_db: (Vec<String>, Option<String>, u64),
    synced_schema: (Vec<String>, Option<String>, u64),
    sync_nonce: u64,
    last_show_all: bool,
    initial_database: Option<String>,
    context_generation: u64,
    context_error: Option<SharedString>,
    link: Link,
    /// The session's reconnect count that `link` already reflects.
    seen_reconnects: u64,
    _tree_changes: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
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
        owner: Owner,
        preferences: Entity<Preferences>,
        sql_tree: Option<Entity<ObjectTree>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Session::Sql(catalog_driver) = connected.session.clone() else {
            unreachable!("SQL editor requires a SQL session");
        };
        let dialect = catalog_driver.dialect();
        let catalog = Arc::new(RwLock::new(SchemaCatalog::default()));
        let completion_muted = Rc::new(Cell::new(false));
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("sql")
                .placeholder("Write SQL…");
            state.lsp_mut().completion_provider = Some(Rc::new(
                SqlCompletionProvider::new(dialect, catalog.clone())
                    .with_mute(completion_muted.clone()),
            ));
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

        let init_show_all = sql_tree
            .as_ref()
            .is_some_and(|tree| tree.read(cx).show_all());
        let db_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::<ScopeOption>::new(Vec::new()),
                None,
                window,
                cx,
            )
            .searchable(true)
        });
        let schema_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::<ScopeOption>::new(Vec::new()),
                None,
                window,
                cx,
            )
            .searchable(true)
        });
        let subscriptions = vec![
            cx.subscribe_in(&editor, window, Self::on_editor_edits),
            cx.subscribe(&db_select, |this, _, event, cx| {
                if let SelectEvent::Confirm(Some(picked)) = event {
                    match this.dialect {
                        Dialect::MariaDb => this.switch_mariadb_database(picked.clone(), cx),
                        Dialect::Postgres => this.switch_postgres_database(picked.clone(), cx),
                    }
                }
            }),
            cx.subscribe(&schema_select, |this, _, event, cx| {
                if let SelectEvent::Confirm(Some(picked)) = event {
                    this.switch_postgres_schema(picked.clone(), cx);
                }
            }),
        ];
        let tree_changes = sql_tree
            .as_ref()
            .map(|tree| cx.observe(tree, Self::on_tree_changed));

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

        let task_connected = connected.clone();
        let session = match connect_inputs {
            Ok((config, password)) => {
                let shown_schemas = sql_config(&config).and_then(|sql| sql.shown_schemas.clone());
                let default_db = sql_config(&config).and_then(|sql| sql.database.clone());
                let allowed = (!init_show_all).then_some(shown_schemas).flatten();
                let opening = krust_core::spawn(async move {
                    let qs = task_connected
                        .open_sql_driver(&config, password.as_ref())
                        .await
                        .map_err(|error| error.to_string())?;
                    let driver = qs.driver();
                    let (scope, initial_database, loaded_catalog) =
                        load_sql_context(&driver, allowed.as_ref(), default_db.as_deref()).await;
                    Ok::<_, String>((qs, scope, initial_database, loaded_catalog))
                });
                cx.spawn(async move |this, cx| {
                    let result = opening.await;
                    this.update(cx, |this, cx| {
                        match result {
                            Ok(Ok((qs, scope, initial_database, loaded_catalog))) => {
                                this.session = EditorSession::Ready(qs);
                                this.scope = scope;
                                this.initial_database = initial_database;
                                if let Some(loaded) = loaded_catalog
                                    && let Ok(mut guard) = this.catalog.write()
                                {
                                    *guard = loaded;
                                }
                                if this.last_show_all != init_show_all {
                                    this.refresh_context_for_show_all(cx);
                                }
                            }
                            Ok(Err(error)) => {
                                this.session = EditorSession::Failed(error.into());
                            }
                            Err(error) => {
                                this.session = EditorSession::Failed(
                                    format!("session task stopped: {error}").into(),
                                );
                            }
                        }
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
            connected,
            dialect,
            editor,
            occurrence: None,
            goto_bar: None,
            completion_muted,
            preferences,
            catalog,
            scope: FocusScope::empty(dialect),
            db_select,
            schema_select,
            synced_db: (Vec::new(), None, 0),
            synced_schema: (Vec::new(), None, 0),
            sync_nonce: 0,
            last_show_all: init_show_all,
            initial_database: None,
            context_generation: 0,
            context_error: None,
            link: Link::Ok,
            seen_reconnects: 0,
            _tree_changes: tree_changes,
            _subscriptions: subscriptions,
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

    /// How many times this tab's session was replaced since it opened.
    pub fn reconnects(&self) -> u64 {
        match &self.session {
            EditorSession::Ready(qs) => qs.reconnects(),
            _ => 0,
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

    fn is_switching(&self) -> bool {
        self.scope.is_switching()
    }

    /// Whether a run would start now: the session is ready, nothing runs,
    /// and it is not switching database or reconnecting.
    pub fn can_run(&self) -> bool {
        matches!(self.session, EditorSession::Ready(_))
            && matches!(self.run, RunState::Idle)
            && !self.is_switching()
            && !matches!(self.link, Link::Reconnecting)
    }

    /// Notes a reconnect that happened since the last look, on any call the
    /// session made: a run, a catalog load or a switch.
    fn notice_reconnects(&mut self) {
        let EditorSession::Ready(qs) = &self.session else {
            return;
        };
        // A manual Reconnect reports its own result, and until then the
        // status stays "Reconnecting…" and Run waits.
        if matches!(self.link, Link::Reconnecting) {
            return;
        }
        let count = qs.reconnects();
        if count > self.seen_reconnects {
            self.link = Link::Reset;
        }
        // A switch opens a new session, whose count starts at 0.
        self.seen_reconnects = count;
    }

    /// Opens the session's connection again, after automatic reconnecting
    /// failed.
    fn reconnect(&mut self, cx: &mut Context<Self>) {
        let EditorSession::Ready(qs) = &self.session else {
            return;
        };
        if !matches!(self.run, RunState::Idle) || matches!(self.link, Link::Reconnecting) {
            return;
        }
        let qs = qs.clone();
        self.link = Link::Reconnecting;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = krust_core::spawn(async move { qs.reconnect().await }).await;
            let _ = this.update(cx, |this, cx| {
                this.link = match result {
                    Ok(Ok(())) => Link::Reset,
                    Ok(Err(error)) => Link::ReconnectFailed(error.to_string().into()),
                    Err(error) => Link::ReconnectFailed(error.to_string().into()),
                };
                if let EditorSession::Ready(qs) = &this.session {
                    this.seen_reconnects = qs.reconnects();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn can_switch_context(&self) -> bool {
        self.can_run()
    }

    fn allowed_schemas(&self, target_pg_db: Option<&str>, cx: &App) -> Option<BTreeSet<String>> {
        if self.last_show_all {
            return None;
        }
        if self.dialect == Dialect::Postgres && target_pg_db != self.initial_database.as_deref() {
            return None;
        }
        self.owner
            .connections
            .read(cx)
            .get(&self.owner.id)
            .and_then(|connection| sql_config(&connection.config))
            .and_then(|sql| sql.shown_schemas.clone())
    }

    /// Follows `tree`, the object tree of the window the tab moved to.
    pub fn set_tree(&mut self, tree: Option<Entity<ObjectTree>>, cx: &mut Context<Self>) {
        self._tree_changes = tree
            .as_ref()
            .map(|tree| cx.observe(tree, Self::on_tree_changed));
    }

    fn on_tree_changed(&mut self, tree: Entity<ObjectTree>, cx: &mut Context<Self>) {
        let show_all = tree.read(cx).show_all();
        if show_all == self.last_show_all {
            return;
        }
        self.last_show_all = show_all;
        self.refresh_context_for_show_all(cx);
    }

    fn refresh_context_for_show_all(&mut self, cx: &mut Context<Self>) {
        let EditorSession::Ready(qs) = &self.session else {
            return;
        };
        if !matches!(self.run, RunState::Idle) || self.is_switching() {
            return;
        }
        let target_pg_db = match &self.scope {
            FocusScope::Postgres {
                selected_database, ..
            } => selected_database.as_deref(),
            FocusScope::MariaDb { .. } => None,
        };
        let allowed = self.allowed_schemas(target_pg_db, cx);
        let preferred = match &self.scope {
            FocusScope::MariaDb { selected, .. } => selected.clone(),
            FocusScope::Postgres {
                selected_schema, ..
            } => selected_schema.clone(),
        };
        let dialect = self.dialect;
        let driver = qs.driver();
        let generation = self.context_generation;

        let task = krust_core::spawn(async move {
            let list = match dialect {
                Dialect::MariaDb => driver.databases().await.map(|mut dbs| {
                    if let Some(allowed) = &allowed {
                        dbs.retain(|d| allowed.contains(d));
                    }
                    dbs
                }),
                Dialect::Postgres => driver.schemas().await.map(|mut schemas| {
                    if let Some(allowed) = &allowed {
                        schemas.retain(|s| allowed.contains(s));
                    }
                    schemas
                }),
            };
            let catalog = SchemaCatalog::load_filtered(
                driver.as_ref(),
                allowed.as_ref(),
                preferred.as_deref(),
            )
            .await
            .ok();
            (list, catalog)
        });
        cx.spawn(async move |this, cx| {
            let Ok((list, loaded_catalog)) = task.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.context_generation != generation {
                    return;
                }
                if let Ok(items) = list {
                    match &mut this.scope {
                        FocusScope::MariaDb { databases, .. } => *databases = items,
                        FocusScope::Postgres { schemas, .. } => *schemas = items,
                    }
                }
                if let Some(loaded) = loaded_catalog
                    && let Ok(mut guard) = this.catalog.write()
                {
                    *guard = loaded;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn switch_mariadb_database(&mut self, database: String, cx: &mut Context<Self>) {
        if !self.can_switch_context() {
            return;
        }
        let FocusScope::MariaDb {
            selected,
            switching,
            ..
        } = &mut self.scope
        else {
            return;
        };
        if selected.as_deref() == Some(database.as_str()) {
            return;
        }
        let EditorSession::Ready(qs) = &self.session else {
            return;
        };
        let driver = qs.driver();
        *switching = true;
        self.context_error = None;
        self.context_generation = self.context_generation.wrapping_add(1);
        let generation = self.context_generation;
        cx.notify();

        let task =
            krust_core::spawn(async move { driver.use_schema(&database).await.map(|()| database) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if this.context_generation != generation {
                    return;
                }
                this.scope.set_switching(false);
                match result {
                    Ok(Ok(db)) => {
                        if let FocusScope::MariaDb { selected, .. } = &mut this.scope {
                            *selected = Some(db.clone());
                        }
                        if let Ok(mut guard) = this.catalog.write() {
                            guard.focus_schema(&db);
                        }
                    }
                    Ok(Err(error)) => {
                        this.context_error = Some(error.to_string().into());
                        this.sync_nonce = this.sync_nonce.wrapping_add(1);
                    }
                    Err(error) => {
                        this.context_error = Some(format!("switch task stopped: {error}").into());
                        this.sync_nonce = this.sync_nonce.wrapping_add(1);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn switch_postgres_schema(&mut self, schema: String, cx: &mut Context<Self>) {
        if !self.can_switch_context() {
            return;
        }
        let FocusScope::Postgres {
            selected_schema,
            switching,
            ..
        } = &mut self.scope
        else {
            return;
        };
        if selected_schema.as_deref() == Some(schema.as_str()) {
            return;
        }
        let EditorSession::Ready(qs) = &self.session else {
            return;
        };
        let driver = qs.driver();
        *switching = true;
        self.context_error = None;
        self.context_generation = self.context_generation.wrapping_add(1);
        let generation = self.context_generation;
        cx.notify();

        let task =
            krust_core::spawn(async move { driver.use_schema(&schema).await.map(|()| schema) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if this.context_generation != generation {
                    return;
                }
                this.scope.set_switching(false);
                match result {
                    Ok(Ok(schema)) => {
                        if let FocusScope::Postgres {
                            selected_schema, ..
                        } = &mut this.scope
                        {
                            *selected_schema = Some(schema.clone());
                        }
                        if let Ok(mut guard) = this.catalog.write() {
                            guard.focus_schema(&schema);
                        }
                    }
                    Ok(Err(error)) => {
                        this.context_error = Some(error.to_string().into());
                        this.sync_nonce = this.sync_nonce.wrapping_add(1);
                    }
                    Err(error) => {
                        this.context_error = Some(format!("switch task stopped: {error}").into());
                        this.sync_nonce = this.sync_nonce.wrapping_add(1);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn switch_postgres_database(&mut self, database: String, cx: &mut Context<Self>) {
        if !self.can_switch_context() {
            return;
        }
        let FocusScope::Postgres {
            selected_database, ..
        } = &self.scope
        else {
            return;
        };
        if selected_database.as_deref() == Some(database.as_str()) {
            return;
        }
        let connect_inputs = {
            let connections = self.owner.connections.read(cx);
            match connections.get(&self.owner.id).cloned() {
                Some(connection) => match connections.password(&self.owner.id) {
                    Ok(password) => Ok((connection.config, password)),
                    Err(error) => Err(error.to_string()),
                },
                None => Err("connection no longer exists".to_owned()),
            }
        };
        let (config, password) = match connect_inputs {
            Ok(inputs) => inputs,
            Err(message) => {
                self.context_error = Some(message.into());
                self.sync_nonce = self.sync_nonce.wrapping_add(1);
                cx.notify();
                return;
            }
        };
        let allowed = self.allowed_schemas(Some(&database), cx);
        let connected = self.connected.clone();
        self.scope.set_switching(true);
        self.context_error = None;
        self.context_generation = self.context_generation.wrapping_add(1);
        let generation = self.context_generation;
        cx.notify();

        let task = krust_core::spawn(async move {
            let qs = connected
                .open_sql_driver_in_database(&config, password.as_ref(), Some(&database))
                .await
                .map_err(|error| error.to_string())?;
            let driver = qs.driver();
            let (scope, _, catalog) =
                load_sql_context(&driver, allowed.as_ref(), Some(&database)).await;
            Ok::<_, String>((qs, scope, catalog))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if this.context_generation != generation {
                    return;
                }
                match result {
                    Ok(Ok((qs, scope, loaded_catalog))) => {
                        this.session = EditorSession::Ready(qs);
                        this.scope = scope;
                        if let Some(loaded) = loaded_catalog
                            && let Ok(mut guard) = this.catalog.write()
                        {
                            *guard = loaded;
                        }
                        this.context_error = None;
                    }
                    Ok(Err(error)) => {
                        // Keep the current session intact if opening the target DB fails.
                        this.scope.set_switching(false);
                        this.context_error = Some(error.into());
                        this.sync_nonce = this.sync_nonce.wrapping_add(1);
                    }
                    Err(error) => {
                        this.scope.set_switching(false);
                        this.context_error = Some(format!("switch task stopped: {error}").into());
                        this.sync_nonce = this.sync_nonce.wrapping_add(1);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Tab confirms the selected completion while the menu is open, like
    /// Enter; otherwise it indents as usual.
    fn tab_accepts_completion(
        &mut self,
        _: &IndentInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.accept_completion(window, cx) {
            cx.stop_propagation();
        }
    }

    /// Enter confirms the selected completion while the menu is open. The
    /// editor does this itself too; handling it here, before the editor sees
    /// the key, keeps it working whatever else routes Enter.
    fn enter_accepts_completion(
        &mut self,
        action: &InputEnter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !action.secondary && self.accept_completion(window, cx) {
            cx.stop_propagation();
        }
    }

    fn accept_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.editor.update(cx, |state, cx| {
            if !state.completion_menu_state().open {
                return false;
            }
            let confirm = InputEnter {
                secondary: false,
                shift: false,
            };
            state.route_overlay_action(Box::new(confirm), window, cx)
        })
    }

    fn toggle_line_comment(
        &mut self,
        _: &ToggleLineComment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (text, selection) = {
            let state = self.editor.read(cx);
            (state.text().to_string(), state.selected_range())
        };
        let edit = toggle_line_comment(&text, selection);
        self.rewrite(
            edit.range,
            edit.replacement,
            Some(edit.selection),
            window,
            cx,
        );
    }

    fn select_next_occurrence(
        &mut self,
        _: &SelectNextOccurrence,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (text, primary, selections) = {
            let state = self.editor.read(cx);
            let sels: Vec<std::ops::Range<usize>> =
                state.selections().into_iter().map(|(r, _)| r).collect();
            (state.text().to_string(), state.selected_range(), sels)
        };
        if primary.is_empty() {
            let Some(word) = word_range_at(&text, primary.start) else {
                self.occurrence = None;
                return;
            };
            let needle = text[word.clone()].to_string();
            self.occurrence = Some(OccurrenceSearch {
                needle,
                whole_word: true,
                last: word.clone(),
            });
            self.editor
                .update(cx, |state, cx| state.set_selected_range(word, cx));
            return;
        }
        let selected_text = text.get(primary.clone()).unwrap_or("");
        if selected_text.is_empty() {
            return;
        }
        let (needle, whole_word, after) = match &self.occurrence {
            Some(prev)
                if prev.needle == selected_text && selections.iter().any(|r| r == &prev.last) =>
            {
                (prev.needle.clone(), prev.whole_word, prev.last.end)
            }
            _ => (selected_text.to_string(), false, primary.end),
        };
        let Some(next) = next_occurrence(&text, &needle, whole_word, &selections, after) else {
            return;
        };
        self.occurrence = Some(OccurrenceSearch {
            needle,
            whole_word,
            last: next.clone(),
        });
        self.editor
            .update(cx, |state, cx| state.add_selection(next, cx));
    }

    fn select_all_occurrences(
        &mut self,
        _: &SelectAllOccurrences,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (text, primary) = {
            let state = self.editor.read(cx);
            (state.text().to_string(), state.selected_range())
        };
        let (needle, whole_word) = if primary.is_empty() {
            let Some(word) = word_range_at(&text, primary.start) else {
                return;
            };
            (text[word].to_string(), true)
        } else {
            let selected = text.get(primary).unwrap_or("");
            if selected.is_empty() {
                return;
            }
            let whole = self
                .occurrence
                .as_ref()
                .is_some_and(|prev| prev.needle == selected && prev.whole_word);
            (selected.to_string(), whole)
        };
        let matches = find_all_occurrences(&text, &needle, whole_word);
        if matches.is_empty() {
            return;
        }
        let last = matches.last().cloned().unwrap();
        self.occurrence = Some(OccurrenceSearch {
            needle,
            whole_word,
            last,
        });
        let sels = matches.into_iter().map(|r| (r, false)).collect();
        self.editor
            .update(cx, |state, cx| state.set_selections(sels, cx));
    }

    fn select_line_action(&mut self, _: &SelectLine, _: &mut Window, cx: &mut Context<Self>) {
        self.occurrence = None;
        let (text, selection) = {
            let state = self.editor.read(cx);
            (state.text().to_string(), state.selected_range())
        };
        let next = select_line(&text, selection);
        self.editor
            .update(cx, |state, cx| state.set_selected_range(next, cx));
    }

    fn delete_line_action(&mut self, _: &DeleteLine, window: &mut Window, cx: &mut Context<Self>) {
        self.occurrence = None;
        let (text, selection) = {
            let state = self.editor.read(cx);
            (state.text().to_string(), state.selected_range())
        };
        let edit = delete_lines(&text, selection);
        self.rewrite(
            edit.range,
            edit.replacement,
            Some(edit.selection),
            window,
            cx,
        );
    }

    fn move_line_up(&mut self, _: &MoveLineUp, window: &mut Window, cx: &mut Context<Self>) {
        self.move_lines_dir(true, window, cx);
    }

    fn move_line_down(&mut self, _: &MoveLineDown, window: &mut Window, cx: &mut Context<Self>) {
        self.move_lines_dir(false, window, cx);
    }

    fn move_lines_dir(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.occurrence = None;
        let (text, selection) = {
            let state = self.editor.read(cx);
            (state.text().to_string(), state.selected_range())
        };
        if let Some(edit) = move_lines(&text, selection, up) {
            self.rewrite(
                edit.range,
                edit.replacement,
                Some(edit.selection),
                window,
                cx,
            );
        }
    }

    fn copy_line_up(&mut self, _: &CopyLineUp, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_lines_dir(true, window, cx);
    }

    fn copy_line_down(&mut self, _: &CopyLineDown, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_lines_dir(false, window, cx);
    }

    fn copy_lines_dir(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.occurrence = None;
        let (text, selection) = {
            let state = self.editor.read(cx);
            (state.text().to_string(), state.selected_range())
        };
        let edit = copy_lines(&text, selection, up);
        self.rewrite(
            edit.range,
            edit.replacement,
            Some(edit.selection),
            window,
            cx,
        );
    }

    fn copy_empty_line(&mut self, _: &InputCopy, window: &mut Window, cx: &mut Context<Self>) {
        let Some((text, cursor)) = self.empty_editor_cursor(window, cx) else {
            return;
        };
        let line = line_text_at(&text, cursor);
        cx.write_to_clipboard(ClipboardItem::new_string(line));
        cx.stop_propagation();
    }

    fn cut_empty_line(&mut self, _: &InputCut, window: &mut Window, cx: &mut Context<Self>) {
        let Some((text, cursor)) = self.empty_editor_cursor(window, cx) else {
            return;
        };
        let line = line_text_at(&text, cursor);
        cx.write_to_clipboard(ClipboardItem::new_string(line));
        let edit = delete_lines(&text, cursor..cursor);
        self.rewrite(
            edit.range,
            edit.replacement,
            Some(edit.selection),
            window,
            cx,
        );
        cx.stop_propagation();
    }

    fn empty_editor_cursor(&self, window: &Window, cx: &App) -> Option<(String, usize)> {
        let state = self.editor.read(cx);
        if !state.focus_handle(cx).is_focused(window) {
            return None;
        }
        let selections = state.selections();
        if selections.iter().all(|(r, _)| r.is_empty()) {
            Some((state.text().to_string(), state.cursor()))
        } else {
            None
        }
    }

    fn open_goto_line(&mut self, _: &GoToLine, window: &mut Window, cx: &mut Context<Self>) {
        let max_line = self
            .editor
            .read(cx)
            .text()
            .to_string()
            .lines()
            .count()
            .max(1);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(format!("Go to line (1–{max_line}), or line:column"))
        });
        let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_goto_line(window, cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.goto_bar = Some(GoToLineBar {
            input,
            _subscription: sub,
        });
        cx.notify();
    }

    fn submit_goto_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bar) = self.goto_bar.as_ref() else {
            return;
        };
        let raw = bar.input.read(cx).value().to_string();
        let max_line = self
            .editor
            .read(cx)
            .text()
            .to_string()
            .lines()
            .count()
            .max(1);
        let target = parse_goto_line(&raw, max_line);
        self.goto_bar = None;
        if let Some((line, col)) = target {
            self.editor.update(cx, |state, cx| {
                state.set_cursor_position(Position::new(line, col), window, cx);
                state.focus(window, cx);
            });
        } else {
            self.editor.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    fn close_goto_line(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.goto_bar.take().is_some() {
            self.editor.update(cx, |state, cx| state.focus(window, cx));
            cx.notify();
            return true;
        }
        false
    }

    /// Reports the change, then upper-cases a keyword once the space,
    /// newline or punctuation after it is typed, unless Settings turned
    /// that off.
    fn on_editor_edits(
        &mut self,
        editor: &Entity<EditorState>,
        event: &InputEditsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.emit(SqlEditorEvent::SqlChanged);
        if !self.preferences.read(cx).uppercase_keywords {
            return;
        }
        let [(edit, after)] = event.edits() else {
            return;
        };
        if edit.old_end_byte != edit.start_byte || edit.new_end_byte <= edit.start_byte {
            return;
        }
        let text = after.to_string();
        let Some(inserted) = text.get(edit.start_byte..edit.new_end_byte) else {
            return;
        };
        let typed_delimiter = inserted
            .chars()
            .next()
            .is_some_and(|ch| ch.is_whitespace() || matches!(ch, '(' | ')' | ',' | ';'))
            && !inserted
                .chars()
                .any(|ch| ch.is_alphanumeric() || ch == '_' || ch == '\'' || ch == '"');
        if !typed_delimiter {
            return;
        }
        let Some((range, upper)) = keyword_to_uppercase(&text, edit.start_byte, self.dialect)
        else {
            return;
        };
        // Act only if the text still matches: the edit may be stale.
        let current = editor.read(cx).text().to_string();
        if current.get(range.clone()) != text.get(range.clone()) {
            return;
        }
        self.rewrite(range, upper, None, window, cx);
    }

    /// Replaces `range` with `replacement` without opening the completion
    /// menu, then selects `selection`, or restores the selection when the
    /// text before it kept its length.
    fn rewrite(
        &mut self,
        range: std::ops::Range<usize>,
        replacement: String,
        selection: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.completion_muted.set(true);
        self.editor.update(cx, |state, cx| {
            let restore = selection.unwrap_or_else(|| state.selected_range());
            state.set_selected_range(range, cx);
            state.replace(replacement, window, cx);
            state.set_selected_range(restore, cx);
        });
        self.completion_muted.set(false);
    }

    fn run_query(&mut self, _: &RunQuery, window: &mut Window, cx: &mut Context<Self>) {
        self.execute(RunMode::CurrentOrSelection, window, cx);
    }

    fn run_script(&mut self, _: &RunScript, window: &mut Window, cx: &mut Context<Self>) {
        self.execute(RunMode::Script, window, cx);
    }

    fn cancel_action(&mut self, _: &CancelQuery, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_goto_line(window, cx) {
            return;
        }
        self.cancel(cx);
    }

    fn cancel_on_input_escape(
        &mut self,
        _: &InputEscape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.close_goto_line(window, cx) {
            return;
        }
        self.cancel(cx);
    }

    pub fn execute(&mut self, mode: RunMode, window: &mut Window, cx: &mut Context<Self>) {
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

        self.context_error = None;
        self.link = Link::Ok;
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
                                                |this, table, event: &TableEvent, window, cx| {
                                                    this.on_result_event(table, event, window, cx)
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
                            if matches!(error, SqlError::Connection(_)) {
                                // Replaced by `Reset` on the next render when
                                // krust did reconnect.
                                this.link = Link::Lost;
                            }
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
                this.history = QueryHistory::load(this.history_path.clone());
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

    fn on_result_event(
        &mut self,
        table: &Entity<TableState<ResultGrid>>,
        event: &TableEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TableEvent::ColumnWidthsChanged(widths) => {
                let widths = widths.clone();
                table.update(cx, |table, _| table.delegate_mut().set_widths(widths));
            }
            TableEvent::DoubleClickedCell(..) => {
                self.open_result_cell(&OpenInEditor, window, cx);
            }
            _ => {}
        }
    }

    /// Shift+Enter or a double-click: shows the selected result cell in the
    /// value editor. A query result has no row to write back to.
    fn open_result_cell(&mut self, _: &OpenInEditor, window: &mut Window, cx: &mut Context<Self>) {
        let Some(StatementResult {
            outcome: StatementOutcome::Rows { table, .. },
            index,
            ..
        }) = self.results.get(self.active_result)
        else {
            return;
        };
        let state = table.read(cx);
        let TableSelection::Cell(row, col) = state.selection() else {
            return;
        };
        let Some((column, cell)) = state.delegate().cell(row, col) else {
            return;
        };
        let (connection, production) = self.owner.name_and_production(cx);
        let (text, placeholder) = match cell {
            ResultCell::Null => (String::new(), "NULL"),
            ResultCell::Text(_) | ResultCell::Bytes { .. } => {
                (state.delegate().cell_text(row, col, cx), "")
            }
        };
        let value = OpenValue {
            title: format!("{} · row {}", column.name, row + 1).into(),
            subtitle: [
                &format!("Result {}", index + 1),
                &column.db_type,
                connection.as_ref(),
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
            .into(),
            production,
            text,
            typed: None,
            placeholder,
            json: column.kind == ColumnKind::Json,
            access: Access::ReadOnly(match cell {
                ResultCell::Bytes { len, preview } if (preview.len() as u64) < *len => format!(
                    "Binary value, first {} of {} bytes",
                    preview.len(),
                    thousands(*len)
                )
                .into(),
                _ => "Query results are read only".into(),
            }),
        };
        ValueEditor::open(value, window, cx);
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
        cx.emit(SqlEditorEvent::SqlChanged);
        cx.notify();
    }

    fn clear_history(&mut self, cx: &mut Context<Self>) {
        let _ = self.history.clear();
        cx.notify();
    }
}

impl EventEmitter<SqlEditorEvent> for SqlEditor {}

impl Focusable for SqlEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SqlEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.notice_reconnects();
        self.sync_context_selects(window, cx);
        let palette = Palette::of(cx);
        let editor_pane = v_flex()
            .size_full()
            .bg(palette.background)
            .child(self.render_toolbar(&palette, cx))
            .when_some(self.goto_bar.as_ref(), |pane, bar| {
                pane.child(
                    h_flex()
                        .id("sql-goto-line-bar")
                        .test_support()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .bg(palette.panel)
                        .border_b_1()
                        .border_color(palette.border)
                        .child(
                            div()
                                .w(px(260.))
                                .child(Input::new(&bar.input).id("sql-goto-line-input").small()),
                        )
                        .child(
                            Button::new("sql-goto-line-go")
                                .label("Go")
                                .small()
                                .primary()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_goto_line(window, cx)
                                })),
                        )
                        .child(
                            Button::new("sql-goto-line-close")
                                .ghost()
                                .xsmall()
                                .icon(lucide("x"))
                                .accessibility_label("Close go to line")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_goto_line(window, cx);
                                })),
                        ),
                )
            })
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
            .on_action(cx.listener(Self::open_result_cell))
            .on_action(cx.listener(Self::toggle_line_comment))
            .on_action(cx.listener(Self::select_next_occurrence))
            .on_action(cx.listener(Self::select_all_occurrences))
            .on_action(cx.listener(Self::select_line_action))
            .on_action(cx.listener(Self::delete_line_action))
            .on_action(cx.listener(Self::move_line_up))
            .on_action(cx.listener(Self::move_line_down))
            .on_action(cx.listener(Self::copy_line_up))
            .on_action(cx.listener(Self::copy_line_down))
            .on_action(cx.listener(Self::open_goto_line))
            .capture_action(cx.listener(Self::copy_empty_line))
            .capture_action(cx.listener(Self::cut_empty_line))
            .capture_action(cx.listener(Self::tab_accepts_completion))
            .capture_action(cx.listener(Self::enter_accepts_completion))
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
    fn sync_context_selects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (db_items, db_selected, schema_items, schema_selected) = match &self.scope {
            FocusScope::MariaDb {
                databases,
                selected,
                ..
            } => (
                ordered_with_current_first(databases, selected.as_deref()),
                selected.clone(),
                Vec::new(),
                None,
            ),
            FocusScope::Postgres {
                databases,
                selected_database,
                schemas,
                selected_schema,
                ..
            } => (
                ordered_with_current_first(databases, selected_database.as_deref()),
                selected_database.clone(),
                ordered_with_current_first(schemas, selected_schema.as_deref()),
                selected_schema.clone(),
            ),
        };
        let next_db = (db_items, db_selected, self.sync_nonce);
        if self.synced_db != next_db {
            let options: Vec<ScopeOption> = next_db
                .0
                .iter()
                .cloned()
                .map(|name| ScopeOption {
                    prefix: "sql-db-option",
                    name,
                })
                .collect();
            let selected_index = next_db.1.as_deref().and_then(|sel| {
                next_db
                    .0
                    .iter()
                    .position(|item| item == sel)
                    .map(|row| IndexPath::default().row(row))
            });
            self.db_select.update(cx, |select, cx| {
                select.set_items(SearchableVec::new(options), window, cx);
                select.set_selected_index(selected_index, window, cx);
            });
            self.synced_db = next_db;
        }
        let next_schema = (schema_items, schema_selected, self.sync_nonce);
        if self.synced_schema != next_schema {
            let options: Vec<ScopeOption> = next_schema
                .0
                .iter()
                .cloned()
                .map(|name| ScopeOption {
                    prefix: "sql-schema-option",
                    name,
                })
                .collect();
            let selected_index = next_schema.1.as_deref().and_then(|sel| {
                next_schema
                    .0
                    .iter()
                    .position(|item| item == sel)
                    .map(|row| IndexPath::default().row(row))
            });
            self.schema_select.update(cx, |select, cx| {
                select.set_items(SearchableVec::new(options), window, cx);
                select.set_selected_index(selected_index, window, cx);
            });
            self.synced_schema = next_schema;
        }
    }

    fn render_toolbar(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let can_run = self.can_run();
        let can_switch = self.can_switch_context();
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
                (EditorSession::Ready(_), _) if self.is_switching() => {
                    ("Switching…".into(), palette.warning, None)
                }
                (EditorSession::Ready(_), RunState::Idle) => {
                    match (&self.context_error, &self.link) {
                        (_, Link::Reconnecting) => ("Reconnecting…".into(), palette.warning, None),
                        (Some(error), _) => (
                            format!("Context error: {error}").into(),
                            palette.danger,
                            None,
                        ),
                        (None, Link::Ok) => ("Ready".into(), palette.muted, None),
                        (None, Link::Reset) => (RECONNECTED_NOTICE.into(), palette.warning, None),
                        (None, Link::Lost) => ("Connection lost".into(), palette.danger, None),
                        (None, Link::ReconnectFailed(error)) => (
                            format!("Reconnect failed: {error}").into(),
                            palette.danger,
                            None,
                        ),
                    }
                }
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
            .children(self.render_context_controls(can_switch))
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
            .when(
                matches!(
                    self.link,
                    Link::Lost | Link::Reconnecting | Link::ReconnectFailed(_)
                ),
                |bar| {
                    bar.child(
                        Button::new("sql-reconnect")
                            .xsmall()
                            .icon(lucide("refresh-cw"))
                            .label("Reconnect")
                            .tooltip("Open this tab's connection to the server again")
                            .disabled(
                                matches!(self.link, Link::Reconnecting)
                                    || !matches!(self.run, RunState::Idle),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.reconnect(cx))),
                    )
                },
            )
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

    fn render_context_controls(&self, enabled: bool) -> Vec<AnyElement> {
        match &self.scope {
            FocusScope::MariaDb {
                databases,
                switching,
                ..
            } => {
                let active = enabled && !*switching && !databases.is_empty();
                vec![
                    div()
                        .w(px(170.))
                        .child(
                            Select::new(&self.db_select)
                                .id("sql-db-select")
                                .xsmall()
                                .icon(lucide("database"))
                                .placeholder("No database")
                                .accessibility_label("Focused database")
                                .search_placeholder("Search databases")
                                .menu_width(px(260.))
                                .menu_max_h(px(360.))
                                .disabled(!active),
                        )
                        .into_any_element(),
                ]
            }
            FocusScope::Postgres {
                databases,
                schemas,
                switching,
                ..
            } => {
                let active = enabled && !*switching;
                vec![
                    div()
                        .w(px(170.))
                        .child(
                            Select::new(&self.db_select)
                                .id("sql-db-select")
                                .xsmall()
                                .icon(lucide("database"))
                                .placeholder("Database")
                                .accessibility_label("Focused database")
                                .search_placeholder("Search databases")
                                .menu_width(px(260.))
                                .menu_max_h(px(360.))
                                .disabled(!active || databases.is_empty()),
                        )
                        .into_any_element(),
                    div()
                        .w(px(150.))
                        .child(
                            Select::new(&self.schema_select)
                                .id("sql-schema-select")
                                .xsmall()
                                .icon(lucide("folder"))
                                .placeholder("Schema")
                                .accessibility_label("Focused schema")
                                .search_placeholder("Search schemas")
                                .menu_width(px(260.))
                                .menu_max_h(px(360.))
                                .disabled(!active || schemas.is_empty()),
                        )
                        .into_any_element(),
                ]
            }
        }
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
                .px_4()
                .child(Label::new(text).text_center().text_color(palette.muted))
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
                                    .focus_ring(false)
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

fn build_diagnostic(full_sql: &str, location: SourceLocation, error: &QueryError) -> Diagnostic {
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

/// The status after krust opened a dropped connection again.
pub const RECONNECTED_NOTICE: &str =
    "Reconnected: session settings, temporary tables and any open transaction were reset";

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
