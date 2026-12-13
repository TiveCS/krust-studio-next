//! S0 spike: GPUI + gpui-kit against a 1,000,000-row Postgres table.
//! Left: tree of tables. Center: virtual DataTable paged 500 rows per query,
//! `note` column editable (double-click, Enter writes to Postgres).
//! Bottom: SQL editor with a table-name CompletionProvider.
//! KRUST_AUTO=1 runs the scroll check + frame benchmark and prints results.

use std::{
    collections::{HashMap, HashSet},
    ops::Range as StdRange,
    rc::Rc,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, Theme, ThemeMode,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{CompletionProvider, Editor, EditorState, Input, InputEvent, InputState, Rope},
    list::ListItem,
    resizable::{h_resizable, resizable_panel, v_resizable},
    table::{Column, DataTable, TableDelegate, TableEvent, TableState},
    tree::{Tree, TreeItem, TreeState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse,
    CompletionTextEdit, Position, Range, TextEdit,
};
use tokio_postgres::{Client, NoTls};

const CONN: &str = "host=127.0.0.1 port=55432 user=postgres password=krust dbname=shop";
const PAGE: usize = 500;
const TOTAL_ROWS: usize = 1_000_000;
const NOTE_COL: usize = 6;
const COLS: [(&str, f32); 7] = [
    ("id", 90.),
    ("customer", 160.),
    ("email", 220.),
    ("status", 90.),
    ("total", 90.),
    ("created_at", 230.),
    ("note", 260.),
];

static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime")
});

type Row = [SharedString; 7];

struct NoteEdit {
    row: usize,
    input: Entity<InputState>,
    _events: Subscription,
}

struct BigTable {
    db: Arc<Client>,
    pages: HashMap<usize, Vec<Row>>,
    pending: HashSet<usize>,
    editing: Option<NoteEdit>,
    status: SharedString,
    pages_loaded: usize,
}

impl BigTable {
    fn row(&self, row: usize) -> Option<&Row> {
        self.pages.get(&(row / PAGE))?.get(row % PAGE)
    }

    fn ensure_pages(&mut self, rows: StdRange<usize>, cx: &mut Context<TableState<Self>>) {
        let rows = rows.start.saturating_sub(PAGE / 2)..(rows.end + PAGE / 2).min(TOTAL_ROWS);
        let first = rows.start / PAGE;
        let last = rows.end.saturating_sub(1) / PAGE;
        for page in first..=last {
            let this = &mut *self;
            if this.pages.contains_key(&page) || !this.pending.insert(page) {
                continue;
            }
            let db = this.db.clone();
            cx.spawn(async move |table, cx| {
                let started = Instant::now();
                let lo = (page * PAGE + 1) as i64;
                let hi = ((page + 1) * PAGE) as i64;
                let result = RT
                    .spawn(async move {
                        db.query(
                            "SELECT id, customer, email, status, total::text, created_at::text, note \
                             FROM big_table WHERE id BETWEEN $1 AND $2 ORDER BY id",
                            &[&lo, &hi],
                        )
                        .await
                    })
                    .await;
                let elapsed = started.elapsed();
                table
                    .update(cx, |table, cx| {
                        let this = table.delegate_mut();
                        this.pending.remove(&page);
                        match result {
                            Ok(Ok(rows)) => {
                                let rows: Vec<Row> = rows
                                    .iter()
                                    .map(|r| {
                                        let id: i64 = r.get(0);
                                        let note: Option<String> = r.get(6);
                                        [
                                            id.to_string().into(),
                                            r.get::<_, String>(1).into(),
                                            r.get::<_, String>(2).into(),
                                            r.get::<_, String>(3).into(),
                                            r.get::<_, String>(4).into(),
                                            r.get::<_, String>(5).into(),
                                            note.map(Into::into).unwrap_or_else(|| "NULL".into()),
                                        ]
                                    })
                                    .collect();
                                this.pages.insert(page, rows);
                                this.pages_loaded += 1;
                                this.status =
                                    format!("page {page} loaded in {} ms", elapsed.as_millis())
                                        .into();
                            }
                            Ok(Err(e)) => this.status = format!("query failed: {e}").into(),
                            Err(e) => this.status = format!("task failed: {e}").into(),
                        }
                        cx.notify();
                    })
                    .ok();
            })
            .detach();
        }
    }

    fn begin_edit(
        table: &mut TableState<Self>,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if col != NOTE_COL {
            return;
        }
        let Some(current) = table.delegate().row(row).map(|r| r[NOTE_COL].clone()) else {
            return;
        };
        let value = if current == "NULL" { "".into() } else { current };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
        let events = cx.subscribe_in(&input, window, move |table, input, event, window, cx| {
            match event {
                InputEvent::PressEnter { .. } => {
                    let value = input.read(cx).value().to_string();
                    Self::save_note(table, row, value, cx);
                    table.delegate_mut().editing = None;
                    table.focus_handle(cx).focus(window, cx);
                    cx.notify();
                }
                InputEvent::Blur => {
                    table.delegate_mut().editing = None;
                    cx.notify();
                }
                _ => {}
            }
        });
        table.delegate_mut().editing = Some(NoteEdit {
            row,
            input: input.clone(),
            _events: events,
        });
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    fn save_note(
        table: &mut TableState<Self>,
        row: usize,
        value: String,
        cx: &mut Context<TableState<Self>>,
    ) {
        let this = table.delegate_mut();
        let Some(id) = this.row(row).and_then(|r| r[0].parse::<i64>().ok()) else {
            return;
        };
        let db = this.db.clone();
        this.status = format!("saving id {id}…").into();
        cx.spawn(async move |table, cx| {
            let started = Instant::now();
            let v = value.clone();
            let result = RT
                .spawn(async move {
                    db.execute("UPDATE big_table SET note = $1 WHERE id = $2", &[&v, &id])
                        .await
                })
                .await;
            table
                .update(cx, |table, cx| {
                    let this = table.delegate_mut();
                    match result {
                        Ok(Ok(n)) => {
                            if let Some(r) = this
                                .pages
                                .get_mut(&(row / PAGE))
                                .and_then(|p| p.get_mut(row % PAGE))
                            {
                                r[NOTE_COL] = value.clone().into();
                            }
                            this.status = format!(
                                "UPDATE id {id}: {n} row in {} ms",
                                started.elapsed().as_millis()
                            )
                            .into();
                            println!("[edit] id={id} note={value:?} rows={n}");
                        }
                        Ok(Err(e)) => this.status = format!("update failed: {e}").into(),
                        Err(e) => this.status = format!("task failed: {e}").into(),
                    }
                    cx.notify();
                })
                .ok();
        })
        .detach();
    }
}

impl TableDelegate for BigTable {
    fn columns_count(&self, _: &App) -> usize {
        COLS.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        TOTAL_ROWS
    }

    fn column(&self, col: usize, _: &App) -> Column {
        let (name, w) = COLS[col];
        Column::new(name, name).width(px(w))
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        if col == NOTE_COL {
            if let Some(edit) = self.editing.as_ref().filter(|e| e.row == row) {
                return div()
                    .w_full()
                    .child(Input::new(&edit.input).xsmall().bordered(false))
                    .into_any_element();
            }
        }
        match self.row(row) {
            Some(r) => {
                let text = r[col].clone();
                let null = col == NOTE_COL && text == "NULL";
                div()
                    .when(null, |d| d.text_color(cx.theme().muted_foreground))
                    .child(text)
                    .into_any_element()
            }
            None => div()
                .text_color(cx.theme().muted_foreground)
                .child("…")
                .into_any_element(),
        }
    }

    fn visible_rows_changed(
        &mut self,
        rows: StdRange<usize>,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        self.ensure_pages(rows, cx);
    }
}

struct SqlTables(Vec<String>);

impl CompletionProvider for SqlTables {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let text = text.to_string();
        let before = &text[..offset.min(text.len())];
        let start = before
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map(|i| i + 1)
            .unwrap_or(0);
        let prefix = before[start..].to_lowercase();
        let line = before.matches('\n').count() as u32;
        let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
        let col_start = before[line_start..start].chars().count() as u32;
        let col_end = before[line_start..].chars().count() as u32;
        let items = self
            .0
            .iter()
            .filter(|t| !prefix.is_empty() && t.starts_with(&prefix))
            .map(|t| CompletionItem {
                label: t.clone(),
                kind: Some(CompletionItemKind::CLASS),
                detail: Some("table".into()),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: Range::new(Position::new(line, col_start), Position::new(line, col_end)),
                    new_text: t.clone(),
                })),
                ..Default::default()
            })
            .collect();
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        new_text
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    }
}

struct Bench {
    frame: usize,
    last: Instant,
    samples: Vec<f64>,
}

struct Studio {
    table: Entity<TableState<BigTable>>,
    tree: Entity<TreeState>,
    editor: Entity<EditorState>,
    bench: Option<Bench>,
    bench_result: SharedString,
    _subs: Vec<Subscription>,
}

impl Studio {
    fn new(db: Arc<Client>, tables: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let delegate = BigTable {
            db,
            pages: HashMap::new(),
            pending: HashSet::new(),
            editing: None,
            status: "ready".into(),
            pages_loaded: 0,
        };
        let table = cx.new(|cx| TableState::new(delegate, window, cx).cell_selectable(true));
        let tree = cx.new(|cx| {
            TreeState::new(cx).items(vec![
                TreeItem::new("shop", "shop · public")
                    .expanded(true)
                    .children(tables.iter().map(|t| TreeItem::new(t.clone(), t.clone()))),
            ])
        });
        let editor = cx.new(|cx| {
            let mut s = EditorState::new(window, cx)
                .language("sql")
                .default_value("-- type: SELECT * FROM b\n");
            s.lsp_mut().completion_provider = Some(Rc::new(SqlTables(tables.clone())));
            s
        });
        let sub = cx.subscribe_in(&table, window, |_, table, event, window, cx| {
            if let TableEvent::DoubleClickedCell(row, col) = *event {
                table.update(cx, |t, cx| BigTable::begin_edit(t, row, col, window, cx));
            }
        });
        let observe = cx.observe(&table, |_, _, cx| cx.notify());
        if std::env::var("KRUST_AUTO").is_ok() {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                this.update_in(cx, |this, window, cx| this.goto(window, cx)).ok();
                cx.background_executor().timer(Duration::from_secs(3)).await;
                this.update_in(cx, |this, _, cx| {
                    let t = this.table.read(cx);
                    let range = t.visible_range().rows().clone();
                    let ids: Vec<_> = range
                        .clone()
                        .take(3)
                        .map(|r| t.delegate().row(r).map(|x| x[0].to_string()))
                        .collect();
                    println!("[goto] visible rows {range:?} first ids {ids:?}");
                    this.table.update(cx, |t, cx| {
                        BigTable::save_note(t, 899_999, "s0 auto edit".into(), cx)
                    });
                })
                .ok();
                this.update_in(cx, |this, window, cx| this.start_bench(window, cx)).ok();
            })
            .detach();
        }
        Self {
            table,
            tree,
            editor,
            bench: None,
            bench_result: "".into(),
            _subs: vec![sub, observe],
        }
    }

    fn goto(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.table.update(cx, |t, cx| t.scroll_to_row(899_999, cx));
        cx.notify();
    }

    fn start_bench(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bench = Some(Bench { frame: 0, last: Instant::now(), samples: Vec::new() });
        self.bench_result = "benchmarking…".into();
        println!("[bench] start");
        cx.on_next_frame(window, |this, window, cx| this.bench_step(window, cx));
        cx.notify();
    }

    fn bench_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = self.bench.as_mut() else { return };
        let now = Instant::now();
        if b.frame > 0 {
            b.samples.push(now.duration_since(b.last).as_secs_f64() * 1000.0);
        }
        b.last = now;
        b.frame += 1;
        if b.frame > 600 {
            let mut s = std::mem::take(&mut b.samples);
            s.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let pct = |p: f64| s[((s.len() as f64 - 1.0) * p) as usize];
            self.bench_result = format!(
                "600 frames: p50 {:.1} ms, p95 {:.1} ms, p99 {:.1} ms, max {:.1} ms",
                pct(0.5),
                pct(0.95),
                pct(0.99),
                s[s.len() - 1]
            )
            .into();
            println!("[bench] {}", self.bench_result);
            self.bench = None;
            cx.notify();
            return;
        }
        // Scroll 40 rows per frame from row 0 upward: crosses a page every ~12 frames.
        let row = b.frame * 40;
        self.table.update(cx, |t, cx| t.scroll_to_row(row, cx));
        if b.frame % 100 == 0 {
            println!("[bench] frame {}", b.frame);
        }
        cx.notify();
        cx.on_next_frame(window, |this, window, cx| this.bench_step(window, cx));
    }
}

impl Render for Studio {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.bench.is_some() {
            window.request_animation_frame();
        }
        let range = self.table.read(cx).visible_range().rows().clone();
        let t = self.table.read(cx);
        let d = t.delegate();
        let status = format!(
            "rows {}–{} of 1,000,000 · pages cached {} · {}",
            range.start + 1,
            range.end,
            d.pages_loaded,
            d.status
        );
        let theme = cx.theme();

        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_sm()
            .child(
                h_flex()
                    .gap_2()
                    .p_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("krust · S0"))
                    .child(
                        Button::new("goto")
                            .small()
                            .label("Go to row 900,000")
                            .on_click(cx.listener(|this, _, window, cx| this.goto(window, cx))),
                    )
                    .child(
                        Button::new("bench")
                            .small()
                            .ghost()
                            .label("Scroll benchmark")
                            .on_click(cx.listener(|this, _, window, cx| this.start_bench(window, cx))),
                    )
                    .child(div().text_color(theme.muted_foreground).child(self.bench_result.clone())),
            )
            .child(
                h_resizable("main")
                    .child(
                        resizable_panel().size(px(220.)).child(
                            v_flex().size_full().p_1().child(Tree::new(&self.tree, |ix, entry, _, _, _| {
                                ListItem::new(("t", ix))
                                    .pl(px(8. + entry.depth() as f32 * 14.))
                                    .child(entry.item().label.clone())
                            })),
                        ),
                    )
                    .child(
                        resizable_panel().child(
                            v_resizable("center")
                                .child(
                                    resizable_panel()
                                        .child(DataTable::new(&self.table).stripe(true).xsmall()),
                                )
                                .child(
                                    resizable_panel()
                                        .size(px(200.))
                                        .child(Editor::new(&self.editor).h_full()),
                                ),
                        ),
                    ),
            )
            .child(
                div()
                    .px_2()
                    .py_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(status),
            )
    }
}

fn main() {
    let t0 = Instant::now();
    let (db, tables) = RT.block_on(async {
        let (client, conn) = tokio_postgres::connect(CONN, NoTls).await.expect("connect");
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                eprintln!("connection error: {e}");
            }
        });
        let rows = client
            .query(
                "SELECT table_name::text FROM information_schema.tables \
                 WHERE table_schema = 'public' ORDER BY 1",
                &[],
            )
            .await
            .expect("list tables");
        let tables: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
        (Arc::new(client), tables)
    });
    println!("[start] connected + {} tables in {} ms", tables.len(), t0.elapsed().as_millis());

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("krust S0 spike".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
                move |window, cx| cx.new(|cx| Studio::new(db, tables, window, cx)),
            )
            .detach_and_log_err(cx);
        });
}
