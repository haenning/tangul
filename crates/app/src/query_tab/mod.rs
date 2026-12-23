//! One query tab: the SQL editor on top, the result below, on a connection. The
//! editor and the result are their own parts ([`SqlEditor`], [`ResultView`]); the tab
//! puts them together and passes what they ask for on to the workspace.

mod editor;
mod hints;

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{CompletionProvider, Editor},
    notification::Notification,
    resizable::{ResizableState, resizable_panel, v_resizable},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tangul_assist::chart::{ChartData, ChartStyle, ChartView};
use tangul_assist::columns::ColumnFacts;
use tangul_assist::dialect::Dialect;
use tangul_assist::{edit::RowEdit, related::RelatedLink};
use tangul_core::{ConnId, QueryId, ResultSet, TabId};
use tangul_engine::{Command, EngineHandle, Problem, QueryEvent, QueryOutput};

use crate::{
    BookmarkQuery, FormatQuery, RunAll, RunQuery, SaveFile, SaveSnippet,
    assets::Lucide,
    completion::MenuState,
    connection::{ConnStatus, Connection},
    notes::Overlay,
    result_view::{CellValue, ResultEvent, ResultView},
    settings,
};
use editor::{EditorEvent, RunTake, SqlEditor};

/// Editor height a new tab starts with.
const EDITOR_HEIGHT: f32 = 240.;
/// Where the hints of an empty editor start: two lines below the placeholder, at
/// the text after the line numbers.
const HINTS_TOP: f32 = 48.;
const HINTS_LEFT: f32 = 53.;
/// Dragging the editor below this height hides it completely.
const EDITOR_SNAP_HIDE: f32 = 60.;

#[derive(Clone)]
pub enum TabEvent {
    /// The user wants to run this SQL; the workspace assigns a QueryId.
    Run(String),
    /// The editor's text changed.
    Edited,
    /// Check these statements (byte offset in the editor, text) on the server
    /// without running them; the answer goes to `apply_validation(generation, …)`.
    Validate {
        generation: u64,
        statements: Vec<(usize, String)>,
    },
    /// The user wants to save the editor's SQL as a bookmark.
    Bookmark(String),
    /// The user wants to save this SQL (the selection or the statement under the
    /// cursor) as a snippet, described by the comments above it.
    SaveSnippet {
        description: String,
        sql: String,
    },
    /// Save the query and the chart shown to the tab's board tile.
    SaveToBoard,
    /// Open (and run) a query for rows related to the selected ones, on this tab's
    /// connection.
    OpenRelated {
        title: String,
        sql: String,
    },
    /// Open SQL for the selected rows in a new tab on this tab's connection, without
    /// running it (UPDATE / DELETE statements).
    OpenSql {
        title: String,
        sql: String,
    },
    /// Run a filtered / sorted version of the last result (`append: false`) or its
    /// next page (`append: true`). Not a run of its own.
    Refine {
        sql: String,
        append: bool,
    },
    /// Open a table (the target of a foreign key) in a new tab, like clicking it in
    /// the schema tree.
    OpenTable {
        schema: String,
        table: String,
    },
    /// The value viewer's cells: see [`ResultEvent::Inspect`] and
    /// [`ResultEvent::Compare`].
    Inspect {
        cell: CellValue,
        open: bool,
    },
    Compare(CellValue),
    /// See [`ResultEvent::ToggleViewer`].
    ToggleViewer,
    /// Run was pressed on a question, not SQL: for the assistant, not the
    /// database.
    Ask(String),
}

/// The board tile a tab writes: its query, and the chart shown, go there on save.
#[derive(Debug, Clone, PartialEq)]
pub struct BoardTile {
    pub board: String,
    pub board_name: String,
    /// `None`: a new tile, added to the board on the first save.
    pub tile: Option<String>,
    /// What the tile has now (SQL, view): anything else is unsaved.
    pub saved: Option<(String, Option<ChartView>)>,
}

/// Whether text about to run on a connection (its id and dialect) is surely a
/// question for the assistant.
pub type QuestionCheck = Rc<dyn Fn(&str, ConnId, &dyn Dialect, &App) -> bool>;

/// Who opened a query tab, shown by its icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TabOrigin {
    #[default]
    User,
    /// An MCP client (a proposal or a result it showed).
    Mcp,
    /// The in-app assistant.
    Assistant,
}

pub struct QueryTab {
    pub id: TabId,
    pub origin: TabOrigin,
    /// [`ResultView::runs_done`] when the tab was last selected: a run over since
    /// then is a result not looked at yet.
    seen_runs: std::cell::Cell<u64>,
    pub title: SharedString,
    /// The connection it runs against, shared with the workspace and other tabs.
    pub conn: Option<Entity<Connection>>,
    /// Re-renders the tab when its connection changes (status, name).
    _conn_changes: Option<Subscription>,
    /// The empty editor's hints are shown (to redraw only when that changes).
    hinting: bool,
    /// Bookmark this tab was opened from or saved as; bookmarking again updates it.
    pub bookmark_id: Option<String>,
    /// Times the last query was run successfully, when it is worth bookmarking.
    pub bookmark_hint: Option<u32>,
    /// The board tile it writes (save: ⌘S); such a tab is never pinned.
    pub board_tile: Option<BoardTile>,
    /// Editor/results split. The editor is the first panel; height 0 means hidden.
    split: Entity<ResizableState>,
    /// Editor height to come back to when it is shown again after being hidden.
    editor_restore: Pixels,
    engine: EngineHandle,
    editor: Entity<SqlEditor>,
    results: Entity<ResultView>,
    /// Session pinned to this tab because a transaction is open.
    in_transaction: bool,
    /// Tells questions from SQL on run; none: everything runs.
    questions: Option<QuestionCheck>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TabEvent> for QueryTab {}

impl QueryTab {
    pub fn new(
        id: TabId,
        conn: Option<Entity<Connection>>,
        sql: &str,
        engine: EngineHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| SqlEditor::new(sql, window, cx));
        let results = cx.new(|cx| ResultView::new(window, cx));
        if let Some(conn) = &conn {
            let dialect = conn.read(cx).dialect();
            results.update(cx, |r, _| r.set_dialect(dialect));
            editor.update(cx, |e, cx| e.set_dialect(dialect, cx));
        }
        let subscriptions = vec![
            cx.subscribe(&editor, |this, _, event: &EditorEvent, cx| match event {
                EditorEvent::Edited => {
                    // Redrawn only when the hints come or go, not on every key.
                    let hints = !this.editor.read(cx).hints(cx).is_empty();
                    if hints != this.hinting {
                        this.hinting = hints;
                        cx.notify();
                    }
                    cx.emit(TabEvent::Edited)
                }
                EditorEvent::Validate {
                    generation,
                    statements,
                } => cx.emit(TabEvent::Validate {
                    generation: *generation,
                    statements: statements.clone(),
                }),
            }),
            cx.subscribe(&results, Self::on_result_event),
        ];
        Self {
            id,
            origin: TabOrigin::default(),
            seen_runs: std::cell::Cell::new(0),
            title: format!("Query {}", id.0).into(),
            _conn_changes: conn.as_ref().map(|c| cx.observe(c, |_, _, cx| cx.notify())),
            hinting: sql.is_empty(),
            conn,
            bookmark_id: None,
            board_tile: None,
            bookmark_hint: None,
            split: cx.new(|_| ResizableState::default()),
            editor_restore: px(EDITOR_HEIGHT),
            engine,
            editor,
            results,
            in_transaction: false,
            questions: None,
            _subscriptions: subscriptions,
        }
    }

    fn on_result_event(
        &mut self,
        _: Entity<ResultView>,
        event: &ResultEvent,
        cx: &mut Context<Self>,
    ) {
        let event = match event.clone() {
            ResultEvent::Failed { message, position } => {
                self.editor
                    .update(cx, |e, cx| e.mark_error(position, message, cx));
                return;
            }
            ResultEvent::OpenRelated { title, sql } => TabEvent::OpenRelated { title, sql },
            ResultEvent::OpenSql { title, sql } => TabEvent::OpenSql { title, sql },
            ResultEvent::OpenTable { schema, table } => TabEvent::OpenTable { schema, table },
            ResultEvent::Refine { sql, append } => TabEvent::Refine { sql, append },
            ResultEvent::Inspect { cell, open } => TabEvent::Inspect { cell, open },
            ResultEvent::ToggleViewer => TabEvent::ToggleViewer,
            ResultEvent::Compare(cell) => TabEvent::Compare(cell),
        };
        cx.emit(event);
    }

    fn editor_hidden(&self, cx: &App) -> bool {
        self.split
            .read(cx)
            .sizes()
            .first()
            .is_some_and(|height| *height < px(1.))
    }

    /// Hides the editor so only the toolbar and the results remain, or brings it back.
    fn toggle_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hidden = self.editor_hidden(cx);
        let height = if hidden { self.editor_restore } else { px(0.) };
        self.split
            .update(cx, |split, cx| split.resize_panel(0, height, window, cx));
        if hidden {
            SqlEditor::focus(&self.editor, window, cx);
        }
        cx.notify();
    }

    /// After a drag on the divider: remembers the editor height, or hides the
    /// editor when it was dragged (almost) shut.
    fn split_resized(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(height) = self.split.read(cx).sizes().first().copied() else {
            return;
        };
        if height >= px(EDITOR_SNAP_HIDE) {
            self.editor_restore = height;
        } else if height > px(0.) {
            self.split
                .update(cx, |split, cx| split.resize_panel(0, px(0.), window, cx));
        }
        cx.notify();
    }

    pub fn focus_editor(tab: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let editor = tab.read(cx).editor.clone();
        SqlEditor::focus(&editor, window, cx);
    }

    pub fn set_completion(
        &self,
        provider: Rc<dyn CompletionProvider>,
        menu: MenuState,
        cx: &mut App,
    ) {
        SqlEditor::set_completion(&self.editor, provider, menu, cx);
    }

    pub fn set_question_check(&mut self, check: QuestionCheck) {
        self.questions = Some(check);
    }

    pub fn sql(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }

    /// Puts `sql` into the editor at the cursor.
    pub fn insert_sql(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.insert(sql, window, cx));
    }

    pub fn result_columns(&self, cx: &App) -> Vec<String> {
        self.results.read(cx).columns(cx)
    }

    /// See [`ResultView::set_row_actions`].
    pub fn set_row_actions(
        &mut self,
        links: Vec<RelatedLink>,
        edit: Option<RowEdit>,
        facts: Vec<Option<ColumnFacts>>,
        cx: &mut Context<Self>,
    ) {
        self.results
            .update(cx, |r, cx| r.set_row_actions(links, edit, facts, cx));
    }

    /// See [`ResultView::set_extensions`].
    pub fn set_extensions(
        &mut self,
        extensions: Vec<Option<tangul_assist::links::ColumnExtension>>,
        cx: &mut Context<Self>,
    ) {
        self.results
            .update(cx, |r, cx| r.set_extensions(extensions, cx));
    }

    /// Rows returned by the last result set, or affected by the last statement.
    pub fn row_count(&self, cx: &App) -> Option<u64> {
        self.results.read(cx).row_count(cx)
    }

    pub fn is_running(&self, cx: &App) -> bool {
        self.results.read(cx).running().is_some()
    }

    /// A run is over that the tab hasn't been selected since.
    pub fn has_unseen_result(&self, cx: &App) -> bool {
        let results = self.results.read(cx);
        results.running().is_none() && results.runs_done() > self.seen_runs.get()
    }

    /// The tab is selected: what it shows now has been seen.
    pub fn mark_seen(&self, cx: &App) {
        self.seen_runs.set(self.results.read(cx).runs_done());
    }

    /// A run is over and its result is shown ([`ResultView::finished`]).
    pub fn finished(&self, cx: &App) -> bool {
        self.results.read(cx).finished()
    }

    /// The engine's id of the tab's connection.
    pub fn conn_id(&self, cx: &App) -> Option<ConnId> {
        Some(self.conn.as_ref()?.read(cx).id)
    }

    pub fn in_transaction(&self) -> bool {
        self.in_transaction
    }

    /// Switching connection releases a pinned session (the engine rolls it back).
    /// The editor's statements, with its text and how the database reads it (for
    /// the notes on when each last ran).
    pub fn statements(
        &self,
        cx: &App,
    ) -> (
        String,
        tangul_assist::lexer::Lexing,
        Vec<tangul_assist::statement::Statement>,
    ) {
        let editor = self.editor.read(cx);
        (editor.text(cx), editor.lexing(), editor.statements(cx))
    }

    /// When each statement last ran: (end of the statement, the note).
    pub fn set_last_runs(&mut self, notes: Vec<(usize, SharedString)>, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.set_last_runs(notes, cx));
    }

    /// The notes after the statements (tests).
    #[cfg(test)]
    pub fn last_runs(&self, cx: &App) -> Vec<(usize, SharedString)> {
        self.editor.read(cx).last_runs().to_vec()
    }

    /// The gutter marks: (statement, whether ⌘↵ takes it) (tests).
    #[cfg(test)]
    pub fn statement_marks(&self, cx: &App) -> Vec<(std::ops::Range<usize>, bool)> {
        self.editor.read(cx).statement_marks().to_vec()
    }

    pub fn set_conn(&mut self, conn: Entity<Connection>, cx: &mut Context<Self>) {
        // The same SQL can be valid on one connection and not on another.
        self.editor.update(cx, |e, cx| e.revalidate(cx));
        if let Some(old) = &self.conn
            && *old != conn
            && self.in_transaction
        {
            self.engine.send(Command::ReleaseTab {
                tab: self.id,
                conn: old.read(cx).id,
            });
            self.in_transaction = false;
        }
        let dialect = conn.read(cx).dialect();
        self.results.update(cx, |r, _| r.set_dialect(dialect));
        self.editor.update(cx, |e, cx| e.set_dialect(dialect, cx));
        self._conn_changes = Some(cx.observe(&conn, |_, _, cx| cx.notify()));
        self.conn = Some(conn);
        cx.notify();
    }

    /// ⌘↵: the selection, or the statement under the cursor.
    fn run(&mut self, _: &RunQuery, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running(cx) {
            return;
        }
        // Without a connection nothing runs; the workspace says so.
        let dialect = self.conn.as_ref().map(|c| c.read(cx).dialect());
        // A question goes to the assistant, as typed, before anything is formatted
        // or sent to the database.
        let question = dialect
            .zip(self.conn_id(cx))
            .zip(self.questions.clone())
            .and_then(|((d, conn), check)| {
                let text = self.editor.read(cx).run_text(d, cx)?;
                check(&text, conn, d, cx).then_some(text)
            });
        if let Some(question) = question {
            cx.emit(TabEvent::Ask(question.trim().to_string()));
            return;
        }
        let take = self.editor.update(cx, |e, cx| match dialect {
            Some(d) => e.take_run(d, window, cx),
            None => e.take_run_all(window, cx),
        });
        self.emit_run(take, window, cx);
    }

    /// ⌘⇧↵: the selection, or everything in the editor.
    pub fn run_all(&mut self, _: &RunAll, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running(cx) {
            return;
        }
        let take = self.editor.update(cx, |e, cx| e.take_run_all(window, cx));
        self.emit_run(take, window, cx);
    }

    fn emit_run(&mut self, take: RunTake, window: &mut Window, cx: &mut Context<Self>) {
        match take {
            RunTake::Sql(sql) => cx.emit(TabEvent::Run(sql)),
            RunTake::NoStatement => window.push_notification(
                Notification::info(
                    "No statement at cursor. Put the cursor in one, select what to run, \
                     or run all (⌘⇧↵).",
                ),
                cx,
            ),
            RunTake::Empty => {}
        }
    }

    /// ⌥⌘L: formats the selection or the editor without running it.
    pub fn format(&mut self, _: &FormatQuery, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.format(window, cx));
    }

    fn bookmark(&mut self, _: &BookmarkQuery, _: &mut Window, cx: &mut Context<Self>) {
        let sql = self.sql(cx);
        if !sql.trim().is_empty() {
            cx.emit(TabEvent::Bookmark(sql));
        }
    }

    /// "Save as Snippet…": what ⌘↵ would take (the selection, else the statement
    /// under the cursor; without a connection the whole text).
    fn save_snippet(&mut self, _: &SaveSnippet, _: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let (sql, lexing) = match self.conn.as_ref().map(|c| c.read(cx).dialect()) {
            Some(dialect) => (editor.run_text(dialect, cx), dialect.lexing()),
            None => (Some(editor.text(cx)), Default::default()),
        };
        if let Some(sql) = sql.filter(|s| !s.trim().is_empty()) {
            let (description, sql) = tangul_assist::snippets::split_description(sql.trim(), lexing);
            cx.emit(TabEvent::SaveSnippet {
                description,
                sql: sql.to_string(),
            });
        }
    }

    /// Puts `snippet` in at the cursor, as `/name` would.
    pub fn insert_snippet(
        &mut self,
        snippet: &tangul_core::snippet::Snippet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor
            .update(cx, |e, cx| e.insert_snippet(snippet, window, cx));
    }

    /// Called by the workspace once the query was sent to the engine.
    pub fn started(&mut self, query: QueryId, sql: &str, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.started(sql, cx));
        self.results.update(cx, |r, cx| r.started(query, sql, cx));
        cx.notify();
    }

    /// Shows `result`, which `sql` returned elsewhere (an assistant's read), as if
    /// it ran here as `query`: nothing runs. Filtering, sorting and paging it later
    /// run in this tab.
    pub fn show_result(
        &mut self,
        query: QueryId,
        sql: &str,
        result: ResultSet,
        truncated: bool,
        elapsed: Duration,
        cx: &mut Context<Self>,
    ) {
        let output = QueryOutput {
            rows: Some(result.row_count() as u64),
            results: vec![result],
            truncated,
            elapsed,
        };
        self.show_output(query, sql, Ok(output), true, cx);
    }

    /// Shows `output` as the result of `sql`, run elsewhere; `refinable`: whether
    /// sorting, filtering and paging may run queries around it (as you).
    pub fn show_output(
        &mut self,
        query: QueryId,
        sql: &str,
        output: Result<QueryOutput, String>,
        refinable: bool,
        cx: &mut Context<Self>,
    ) {
        self.started(query, sql, cx);
        self.in_transaction = false;
        self.results.update(cx, |r, cx| {
            if !refinable {
                r.not_refinable(cx);
            }
            r.replay(output, cx)
        });
        cx.notify();
    }

    /// Called by the workspace once a derived query (filter, sort, next page) was
    /// sent.
    pub fn started_derived(&mut self, query: QueryId, append: bool, cx: &mut Context<Self>) {
        self.results
            .update(cx, |r, cx| r.started_derived(query, append, cx));
        cx.notify();
    }

    fn cancel(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(query) = self.results.read(cx).running() {
            self.engine.send(Command::Cancel { query });
        }
    }

    pub fn on_query_event(&mut self, event: QueryEvent, cx: &mut Context<Self>) {
        if let QueryEvent::Finished { in_transaction, .. } = &event {
            self.in_transaction = *in_transaction;
        }
        self.results.update(cx, |r, cx| r.on_query_event(event, cx));
        cx.notify();
    }

    /// See [`SqlEditor::apply_validation`].
    pub fn apply_validation(
        &mut self,
        generation: u64,
        problems: Vec<Problem>,
        cx: &mut Context<Self>,
    ) {
        self.editor
            .update(cx, |e, cx| e.apply_validation(generation, problems, cx));
    }

    /// The editor's warnings from the schema (tests).
    #[cfg(test)]
    pub fn editor_warnings(&self, cx: &App) -> Vec<(std::ops::Range<usize>, String)> {
        self.editor.read(cx).warnings.clone()
    }

    /// See [`SqlEditor::set_warnings`].
    pub fn set_warnings(
        &mut self,
        generation: u64,
        warnings: Vec<(std::ops::Range<usize>, String)>,
        cx: &mut Context<Self>,
    ) {
        self.editor
            .update(cx, |e, cx| e.set_warnings(generation, warnings, cx));
    }

    /// See [`ResultView::inspect_selected`].
    pub fn inspect_selected(&mut self, cx: &mut Context<Self>) -> bool {
        self.results.update(cx, |r, cx| r.inspect_selected(cx))
    }

    /// See [`ResultView::grid_focus`].
    /// Its result view (tests).
    #[cfg(test)]
    pub fn results(&self) -> &Entity<ResultView> {
        &self.results
    }

    pub fn results_focus(&self, cx: &App) -> FocusHandle {
        self.results.read(cx).grid_focus(cx)
    }

    /// See [`ResultView::clear_mark`].
    pub fn clear_value_mark(&mut self, compared: bool, cx: &mut Context<Self>) {
        self.results.update(cx, |r, cx| r.clear_mark(compared, cx));
    }

    /// The last result as chart data, or why it can't be charted.
    pub fn chart(&self, cx: &App) -> Result<Rc<ChartData>, SharedString> {
        self.results.read(cx).chart()
    }

    /// What the result is shown as, if it is shown as a chart.
    pub fn chart_shown(&self, cx: &App) -> Option<ChartView> {
        self.results.read(cx).chart_shown()
    }

    /// Whether its chart draws lines and areas as curves.
    pub fn smooth_lines(&self, cx: &App) -> bool {
        self.results.read(cx).smooth_lines()
    }

    /// The editor's ranges shown as comments (tests).
    #[cfg(test)]
    pub fn comments(&self, cx: &App) -> Vec<std::ops::Range<usize>> {
        self.editor.read(cx).comments(cx)
    }

    /// Inserts `text` at the cursor in one edit, as a chosen menu item does, with
    /// `menu` as the last menu's items (tests).
    #[cfg(test)]
    pub fn insert_item(
        tab: &Entity<Self>,
        text: &str,
        menu: Vec<(String, usize)>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let editor = tab.read(cx).editor.read(cx);
        let state = editor.state.clone();
        editor.menu.set(menu);
        state.update(cx, |e, cx| {
            let end = e.value().len();
            e.set_selected_range(end..end, cx);
            e.insert(text.to_string(), window, cx);
        });
    }

    /// Whether the editor shows feature hints now (tests).
    #[cfg(test)]
    pub fn hints_shown(&self, cx: &App) -> bool {
        !self.editor.read(cx).hints(cx).is_empty()
    }

    /// The cursor's byte offset in the editor (tests).
    #[cfg(test)]
    pub fn cursor(&self, cx: &App) -> usize {
        self.editor.read(cx).state.read(cx).cursor()
    }

    /// Makes this the tab of a board tile (see [`BoardTile`]).
    pub fn set_board_tile(&mut self, tile: BoardTile, window: &mut Window, cx: &mut Context<Self>) {
        let hint = format!(
            "The tile's query: write it here, run it (⌘↵) and pick a chart; \
             save (⌘S) puts both on “{}”",
            tile.board_name
        );
        self.editor
            .update(cx, |e, cx| e.set_placeholder(hint, window, cx));
        self.board_tile = Some(tile);
        cx.notify();
    }

    /// The view a save gives the tile: the one drawn once there is a result, the
    /// one set before.
    pub fn view_to_save(&self, cx: &App) -> Option<ChartView> {
        if self.row_count(cx).is_some() {
            self.chart_shown(cx)
        } else {
            self.chart_view(cx)
        }
    }

    /// The tab's board tile differs from what the tab has (or is new).
    pub fn tile_changed(&self, cx: &App) -> bool {
        let Some(tile) = &self.board_tile else {
            return false;
        };
        let Some((sql, view)) = &tile.saved else {
            return true;
        };
        // The saved view as the result draws it, like the view to save.
        let view = match self.chart(cx) {
            Ok(data) if self.row_count(cx).is_some() => view.map(|v| data.view_or_default(Some(v))),
            _ => *view,
        };
        sql.trim() != self.sql(cx).trim() || view != self.view_to_save(cx)
    }

    fn save_to_board(&mut self, _: &SaveFile, _: &mut Window, cx: &mut Context<Self>) {
        if self.board_tile.is_some() {
            cx.emit(TabEvent::SaveToBoard);
        }
    }

    /// The view the result is set to, even before a run.
    pub fn chart_view(&self, cx: &App) -> Option<ChartView> {
        self.results.read(cx).chart_view()
    }

    /// Shows the result as `view`, or as the grid (`None`).
    pub fn set_chart_view(&mut self, view: Option<ChartView>, cx: &mut Context<Self>) {
        self.results.update(cx, |r, cx| r.set_chart_view(view, cx));
    }

    /// See [`ResultView::request_chart`].
    pub fn request_chart(&mut self, style: ChartStyle, cx: &mut Context<Self>) {
        self.results.update(cx, |r, cx| r.request_chart(style, cx));
    }

    /// Timing and row count of the last run, shown in the workspace status bar.
    pub fn status_text(&self, cx: &App) -> SharedString {
        self.results.read(cx).status_text(cx)
    }

    /// Feature hints under the empty editor's placeholder, in the muted color;
    /// they let clicks through to the editor.
    fn render_hints(&self, cx: &App) -> Option<AnyElement> {
        let hints = self.editor.read(cx).hints(cx);
        if hints.is_empty() {
            return None;
        }
        let theme = cx.theme();
        Some(
            v_flex()
                .id("hints")
                .test_support()
                .absolute()
                .top(px(HINTS_TOP))
                .left(px(HINTS_LEFT))
                .right(px(16.))
                .gap_3()
                .text_xs()
                .text_color(theme.muted_foreground)
                .children(hints.iter().map(|hint| {
                    v_flex()
                        .child(div().font_weight(FontWeight::MEDIUM).child(hint.title))
                        .child(div().whitespace_normal().child(hint.text))
                }))
                .into_any_element(),
        )
    }

    /// When each statement last ran, over the editor, as the settings say.
    fn render_overlay(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let settings = &settings::current(cx).editor;
        let editor = self.editor.read(cx);
        let overlay = Overlay {
            notes: if settings.last_run {
                editor.last_runs()
            } else {
                Rc::default()
            },
            note_color: cx.theme().muted_foreground.opacity(0.6),
        };
        (!overlay.is_empty()).then(|| overlay.element(editor.state().clone()))
    }

    /// How many statements the editor has, top right in the muted color; only
    /// with several.
    fn render_statement_count(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let count = self.editor.read(cx).statement_count();
        (count > 1).then(|| {
            div()
                .id("statement-count")
                .test_support()
                .absolute()
                .top_1()
                .right_4()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("{count} statements"))
        })
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let run_or_cancel = if self.is_running(cx) {
            Button::new("cancel")
                .label("Cancel")
                .icon(IconName::CircleX)
                .small()
                .danger()
                .on_click(cx.listener(Self::cancel))
                .into_any_element()
        } else {
            Button::new("run")
                .label("Run")
                .icon(IconName::Play)
                .small()
                .primary()
                .disabled(self.conn.is_none())
                .tooltip("Run the selection or the statement at the cursor (⌘↵); run all: ⌘⇧↵")
                .on_click(cx.listener(|this, _, window, cx| this.run(&RunQuery, window, cx)))
                .into_any_element()
        };
        let conn_label: SharedString = match self.conn.as_ref().map(|c| c.read(cx)) {
            Some(c) => {
                let status = match &c.status {
                    ConnStatus::Connected => String::new(),
                    ConnStatus::Connecting => " · connecting…".into(),
                    ConnStatus::Failed(_) => " · not connected".into(),
                };
                format!("{} · {}{status}", c.name, c.driver.label()).into()
            }
            None => "No connection — pick one in the title bar".into(),
        };

        h_flex()
            .px_2()
            .py_1()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(run_or_cancel)
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(conn_label),
            )
            .when(self.in_transaction, |this| {
                this.child(
                    div()
                        .px_1p5()
                        .rounded(theme.radius)
                        .text_xs()
                        .bg(theme.warning)
                        .text_color(theme.warning_foreground)
                        .child("in transaction"),
                )
            })
            .child(div().flex_1())
            .children(self.board_tile.as_ref().map(|tile| {
                let changed = self.tile_changed(cx);
                let button = Button::new("save-to-board")
                    .icon(Icon::new(Lucide::LayoutDashboard))
                    .label(if tile.tile.is_some() {
                        "Update tile"
                    } else {
                        "Add to board"
                    })
                    .small()
                    .disabled(!changed || self.sql(cx).trim().is_empty())
                    .tooltip(format!(
                        "Save the query and the chart shown to “{}” (⌘S)",
                        tile.board_name
                    ))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(TabEvent::SaveToBoard)));
                if changed {
                    button.primary()
                } else {
                    button.ghost()
                }
            }))
            .child({
                let hidden = self.editor_hidden(cx);
                Button::new("toggle-editor")
                    .icon(if hidden {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronUp
                    })
                    .ghost()
                    .small()
                    .tooltip(if hidden { "Show editor" } else { "Hide editor" })
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_editor(window, cx)))
            })
            .child({
                let hint = self.bookmark_hint.filter(|_| self.bookmark_id.is_none());
                let button = Button::new("bookmark")
                    .icon(Icon::new(Lucide::Bookmark))
                    .label(match (&self.bookmark_id, hint) {
                        (Some(_), _) => "Update bookmark".to_string(),
                        (None, Some(n)) => format!("Bookmark · run {n}×"),
                        (None, None) => "Bookmark".to_string(),
                    })
                    .small()
                    .tooltip(if hint.is_some() {
                        "You run this query often — save it as a bookmark (⌘D)"
                    } else {
                        "Save query as bookmark (⌘D)"
                    });
                let button = if hint.is_some() {
                    button.outline()
                } else {
                    button.ghost()
                };
                button.on_click(
                    cx.listener(|this, _, window, cx| this.bookmark(&BookmarkQuery, window, cx)),
                )
            })
    }
}

impl Render for QueryTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let editor = self.editor.read(cx).state().clone();
        v_flex()
            .size_full()
            .on_action(cx.listener(Self::run))
            .on_action(cx.listener(Self::run_all))
            .on_action(cx.listener(Self::bookmark))
            .on_action(cx.listener(Self::save_snippet))
            .on_action(cx.listener(Self::format))
            .on_action(cx.listener(Self::save_to_board))
            .child(self.render_toolbar(cx))
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable(("split", self.id.0 as usize))
                        .with_state(&self.split)
                        .on_resize(move |_, window, cx| {
                            let _ = this.update(cx, |tab, cx| tab.split_resized(window, cx));
                        })
                        .child(
                            resizable_panel()
                                .size(px(EDITOR_HEIGHT))
                                .size_range(px(0.)..Pixels::MAX)
                                .flex_none()
                                .child(
                                    div()
                                        .key_context("QueryEditor")
                                        .capture_key_down(cx.listener(
                                            |tab, ev: &KeyDownEvent, _, cx| {
                                                if ev.keystroke.key == "escape" {
                                                    tab.editor.read(cx).drop_slash();
                                                }
                                            },
                                        ))
                                        .relative()
                                        .size_full()
                                        .overflow_hidden()
                                        .child(Editor::new(&editor).h_full().bordered(false))
                                        .children(self.render_overlay(cx))
                                        .children(self.render_statement_count(cx))
                                        .children(self.render_hints(cx)),
                                ),
                        )
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    .overflow_hidden()
                                    .child(self.results.clone()),
                            ),
                        ),
                ),
            )
    }
}

impl Focusable for QueryTab {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.read(cx).state().read(cx).focus_handle(cx)
    }
}
