//! The SQL editor: what a run takes (the selection, the statement under the cursor or
//! everything), the server's check of the statements while typing, error underlines,
//! and comments as the database reads them.

use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::input::{
    Diagnostic, DiagnosticSeverity, GutterDecoration, GutterDecorationCollection,
    HighlightStyleResolver as _, TextDecoration, TextDecorationCollection,
};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{CompletionProvider, EditorState, InputEvent, RopeExt as _};
use gpui_kit::*;
use tangul_assist::analyze::statements;
use tangul_assist::dialect::Dialect;
use tangul_assist::format::{FormatRules, format_sql, map_offset};
use tangul_assist::lexer::{Lexing, TokenKind, tokenize, tokenize_with};
use tangul_assist::statement::{Statement, split_with, statement_at, statement_at_with};
use tangul_engine::Problem;

use super::hints::Hint;
use crate::completion::MenuState;
use tangul_assist::snippets::expand;
use tangul_core::snippet::Snippet;

/// Pause in typing after which the SQL is checked on the server.
const VALIDATE_AFTER: Duration = Duration::from_secs(1);
/// The gutter bars of the statements ⌘↵ doesn't take, against the current one's.
const OTHER_STATEMENTS: f32 = 0.4;
/// Limits per check; larger scripts are only checked in part.
const MAX_VALIDATE_STATEMENTS: usize = 50;
const MAX_VALIDATE_BYTES: usize = 100_000;
/// How long the statement that ran flashes before it settles to a light background.
const FLASH: Duration = Duration::from_millis(600);
const FLASH_STEPS: u32 = 12;

/// What a run takes from the editor.
pub enum RunTake {
    Sql(String),
    /// No selection, and the cursor is between statements.
    NoStatement,
    /// Nothing to run.
    Empty,
}

pub enum EditorEvent {
    /// The text changed.
    Edited,
    /// Check these statements (byte offset in the editor, text) on the server
    /// without running them; the answer goes to [`SqlEditor::apply_validation`].
    Validate {
        generation: u64,
        statements: Vec<(usize, String)>,
    },
}

pub struct SqlEditor {
    pub(super) state: Entity<EditorState>,
    /// Where the SQL of the next / current run starts in the editor (errors are
    /// reported relative to the executed text), and that text.
    pending_origin: Option<usize>,
    run_origin: Option<(usize, String)>,
    /// What the next run takes (the statement under the cursor or the selection),
    /// marked once it starts; `None` when it takes the whole editor.
    pending_mark: Option<Range<usize>>,
    /// Marks the text the current result came from, until the next run.
    ran: Option<TextDecorationCollection>,
    /// How the connection's database reads comments.
    lexing: Lexing,
    /// How its SQL is formatted.
    format: FormatRules,
    /// Comments in the comment color, also those the highlighter's grammar doesn't
    /// know (`#` on MySQL, nested and unclosed `/* */`).
    comments: TextDecorationCollection,
    _flash: Task<()>,
    /// Bumped on every edit; check results for older text are dropped.
    edit_generation: u64,
    /// The statements sent for the current generation's check.
    validating: Vec<(usize, String)>,
    /// Underlined: the server's errors, and warnings from the schema (byte
    /// ranges in the editor text).
    errors: Vec<(Range<usize>, String)>,
    pub(super) warnings: Vec<(Range<usize>, String)>,
    _validation: Task<()>,
    /// Shared with the completion menu: items whose cursor goes inside them, the
    /// `/` that gets snippets; and the text's length before the last edit (to tell
    /// an inserted item from typing).
    pub(super) menu: MenuState,
    text_len: usize,
    /// What an empty editor tells about the app; none under a board tile's own
    /// placeholder.
    hints: Vec<&'static Hint>,
    /// A bar in the gutter along each statement, stronger on the one ⌘↵ takes;
    /// only with several statements.
    statement_marks: GutterDecorationCollection,
    /// What the marks show now (statement, whether it is the current one).
    marked: Vec<(Range<usize>, bool)>,
    /// The text version and cursor the marks are for: the editor notifies often
    /// (the cursor blinks), the statements only change with these.
    marked_for: Option<(u64, usize)>,
    /// Bumped on every edit.
    text_version: u64,
    statement_count: usize,
    /// (end of a statement, when it last ran and what it got); set from the
    /// history. An edit keeps those of the statements it left as they were.
    last_runs: Rc<Vec<(usize, SharedString)>>,
    /// The text of the statement each of `last_runs` is for.
    last_run_texts: Vec<String>,
    _changes: Subscription,
    _cursor: Subscription,
}

impl EventEmitter<EditorEvent> for SqlEditor {}

impl SqlEditor {
    pub fn new(text: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .default_value(text.to_string())
                .placeholder("SELECT ...   (⌘↵ to run)")
        });
        let changes = cx.subscribe(&state, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.place_item_cursor(cx);
                cx.emit(EditorEvent::Edited);
                this.color_comments(cx);
                this.text_version += 1;
                this.keep_last_runs(cx);
                this.mark_statements(cx);
                this.revalidate(cx);
            }
        });
        // The cursor moves without a change: the current statement may be another,
        // and a `/` it left gets no snippets anymore.
        let cursor = cx.observe(&state, |this: &mut Self, state, cx| {
            if this.menu.armed().is_some() {
                let e = state.read(cx);
                this.menu.cursor_moved(&e.value(), e.cursor());
            }
            this.mark_statements(cx);
        });
        let comments = state.update(cx, |e, cx| e.create_decorations_collection(Vec::new(), cx));
        let statement_marks = state.update(cx, |e, cx| {
            e.create_gutter_decorations_collection(Vec::new(), cx)
        });
        let mut editor = Self {
            state,
            pending_origin: None,
            run_origin: None,
            pending_mark: None,
            ran: None,
            lexing: Lexing::default(),
            format: FormatRules::default(),
            comments,
            _flash: Task::ready(()),
            edit_generation: 0,
            validating: Vec::new(),
            errors: Vec::new(),
            warnings: Vec::new(),
            _validation: Task::ready(()),
            menu: MenuState::default(),
            text_len: text.len(),
            hints: super::hints::for_new_tab(),
            statement_marks,
            marked: Vec::new(),
            marked_for: None,
            text_version: 0,
            statement_count: 0,
            last_runs: Rc::default(),
            last_run_texts: Vec::new(),
            _changes: changes,
            _cursor: cursor,
        };
        editor.color_comments(cx);
        editor.mark_statements(cx);
        editor
    }

    /// The connection's database changed: its comments may be spelled differently,
    /// and its SQL formatted differently.
    /// What the empty editor shows.
    pub fn set_placeholder(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.hints.clear();
        self.state
            .update(cx, |s, cx| s.set_placeholder(text, window, cx));
    }

    /// The hints to show now: only while the editor is empty.
    pub fn hints(&self, cx: &App) -> &[&'static Hint] {
        if self.state.read(cx).value().is_empty() {
            &self.hints
        } else {
            &[]
        }
    }

    pub fn set_dialect(&mut self, dialect: &dyn Dialect, cx: &mut Context<Self>) {
        self.format = FormatRules::of(dialect);
        let lexing = dialect.lexing();
        if self.lexing != lexing {
            self.lexing = lexing;
            self.text_version += 1;
            self.color_comments(cx);
            self.mark_statements(cx);
        }
    }

    /// The ranges shown as comments (tests).
    #[cfg(test)]
    pub fn comments(&self, cx: &App) -> Vec<Range<usize>> {
        self.comments.get_ranges(cx)
    }

    fn color_comments(&mut self, cx: &mut Context<Self>) {
        let style = cx
            .theme()
            .highlight_theme
            .style("comment")
            .unwrap_or_else(|| HighlightStyle {
                color: Some(cx.theme().muted_foreground),
                ..Default::default()
            });
        let decorations = comment_ranges(&self.text(cx), self.lexing)
            .into_iter()
            .map(|range| TextDecoration::new(range, style))
            .collect();
        self.comments.set(decorations, cx);
    }

    /// How the connection's database reads the SQL.
    pub fn lexing(&self) -> Lexing {
        self.lexing
    }

    /// The statements, as ⌘↵ takes them.
    pub fn statements(&self, cx: &App) -> Vec<Statement> {
        split_with(&self.text(cx), self.lexing)
    }

    /// How many statements there are (kept up to date with the text).
    pub fn statement_count(&self) -> usize {
        self.statement_count
    }

    /// The notes after statements (when each last ran).
    pub fn last_runs(&self) -> Rc<Vec<(usize, SharedString)>> {
        self.last_runs.clone()
    }

    /// When each statement last ran: (end of the statement, the note), for the
    /// text as it is now.
    pub fn set_last_runs(&mut self, notes: Vec<(usize, SharedString)>, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let statements = split_with(&text, self.lexing);
        let (notes, texts) = notes
            .into_iter()
            .filter_map(|(end, note)| {
                let statement = statements.iter().find(|s| s.body.end == end)?;
                Some(((end, note), statement.text(&text).to_string()))
            })
            .unzip();
        self.last_runs = Rc::new(notes);
        self.last_run_texts = texts;
        cx.notify();
    }

    /// After an edit: the notes of the statements still as they were, moved to
    /// where they end now; the edited one's goes (the history is asked again
    /// once typing pauses).
    fn keep_last_runs(&mut self, cx: &mut Context<Self>) {
        if self.last_runs.is_empty() {
            return;
        }
        let text = self.text(cx);
        let statements = split_with(&text, self.lexing);
        // In order, so a repeated statement keeps its own note.
        let mut from = 0;
        let (notes, texts) = self
            .last_runs
            .iter()
            .zip(std::mem::take(&mut self.last_run_texts))
            .filter_map(|((_, note), was)| {
                let found = statements[from..]
                    .iter()
                    .position(|s| s.text(&text) == was)?;
                let now = &statements[from + found];
                from += found + 1;
                Some(((now.body.end, note.clone()), was))
            })
            .collect::<(Vec<_>, Vec<_>)>();
        self.last_runs = Rc::new(notes);
        self.last_run_texts = texts;
    }

    /// A gutter bar along each statement, in rainbow colors in turn (red, orange,
    /// …), stronger on the one under the cursor; none with a single statement. Only set when they change (setting them
    /// notifies the editor, which calls this again).
    fn mark_statements(&mut self, cx: &mut Context<Self>) {
        let (text, cursor) = {
            let e = self.state.read(cx);
            (e.value().to_string(), e.cursor())
        };
        if self.marked_for == Some((self.text_version, cursor)) {
            return;
        }
        self.marked_for = Some((self.text_version, cursor));
        let statements = split_with(&text, self.lexing);
        self.statement_count = statements.len();
        let marked: Vec<(Range<usize>, bool)> = if statements.len() < 2 {
            Vec::new()
        } else {
            let current = statement_at_with(&text, cursor, self.lexing).map(|s| s.body);
            statements
                .into_iter()
                .map(|s| {
                    let here = current.as_ref() == Some(&s.body);
                    (s.body, here)
                })
                .collect()
        };
        if marked == self.marked {
            return;
        }
        let colors = crate::theme::statement_colors(cx);
        let decorations = marked
            .iter()
            .zip(colors.iter().cycle())
            .map(|((range, here), &color)| {
                let color = if *here {
                    color
                } else {
                    color.opacity(OTHER_STATEMENTS)
                };
                GutterDecoration::new(range.clone()).with_color(color)
            })
            .collect();
        self.marked = marked;
        self.statement_marks.set(decorations, cx);
    }

    /// The gutter marks: (statement, whether it is the current one) (tests).
    #[cfg(test)]
    pub fn statement_marks(&self) -> &[(Range<usize>, bool)] {
        &self.marked
    }

    pub fn state(&self) -> &Entity<EditorState> {
        &self.state
    }

    pub fn text(&self, cx: &App) -> String {
        self.state.read(cx).value().to_string()
    }

    pub fn focus(editor: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let state = editor.read(cx).state.clone();
        state.update(cx, |e, cx| e.focus(window, cx));
    }

    pub fn set_completion(
        editor: &Entity<Self>,
        provider: Rc<dyn CompletionProvider>,
        menu: MenuState,
        cx: &mut App,
    ) {
        let state = editor.update(cx, |e, _| {
            e.menu = menu;
            e.state.clone()
        });
        state.update(cx, |e, _| e.lsp_mut().completion_provider = Some(provider));
    }

    /// Esc: the `/` being typed gets no snippets anymore.
    pub fn drop_slash(&self) {
        self.menu.disarm();
    }

    /// After a menu item like `''` went in, the cursor goes inside it. Only for
    /// edits that added more than one character (an item, not typing).
    fn place_item_cursor(&mut self, cx: &mut Context<Self>) {
        let (len, before) = {
            let e = self.state.read(cx);
            let value = e.value();
            let cursor = e.cursor().min(value.len());
            (value.len(), value[..cursor].to_string())
        };
        let grew = len > self.text_len + 1;
        self.text_len = len;
        if !grew {
            return;
        }
        if let Some(at) = self.menu.cursor_after(&before) {
            self.state
                .update(cx, |e, cx| e.set_selected_range(at..at, cx));
        }
    }

    /// Puts `text` at the cursor, on a line of its own, and focuses the editor.
    pub fn insert(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |e, cx| {
            let value = e.value();
            let before = &value[..e.cursor().min(value.len())];
            let lead = if before.is_empty() || before.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            e.insert(format!("{lead}{text}\n"), window, cx);
            e.focus(window, cx);
        });
    }

    /// Puts `snippet` in at the cursor (indented like its line), the cursor where
    /// its `$0` is, and focuses the editor.
    pub fn insert_snippet(
        &mut self,
        snippet: &Snippet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu.disarm();
        self.state.update(cx, |e, cx| {
            let value = e.value();
            let at = e.cursor().min(value.len());
            let (text, cursor) = expand(&value, at, snippet);
            e.set_selected_range(at..at, cx);
            e.insert(text, window, cx);
            e.set_selected_range(at + cursor..at + cursor, cx);
            e.focus(window, cx);
        });
    }

    /// What ⌘↵ would take, as typed (not formatted): the selection, else the
    /// statement under the cursor.
    pub fn run_text(&self, dialect: &dyn Dialect, cx: &App) -> Option<String> {
        let editor = self.state.read(cx);
        let selected = editor.selected_value();
        if !selected.trim().is_empty() {
            return Some(selected.to_string());
        }
        let text = editor.value().to_string();
        let statement = statement_at(&text, editor.cursor(), dialect)?;
        Some(statement.text(&text).to_string())
    }

    /// What ⌘↵ takes: the selection if there is one, otherwise the statement under
    /// the cursor (see [`statement_at`]). Formatted in place first (see
    /// [`Self::format_for_run`]).
    pub fn take_run(
        &mut self,
        dialect: &dyn Dialect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> RunTake {
        let editor = self.state.read(cx);
        if !editor.selected_value().trim().is_empty() {
            return self.take_run_all(window, cx);
        }
        let text = editor.value().to_string();
        if text.trim().is_empty() {
            return RunTake::Empty;
        }
        let Some(statement) = statement_at(&text, editor.cursor(), dialect) else {
            return RunTake::NoStatement;
        };
        let body = statement.body.clone();
        let sql = self.format_for_run(body.clone(), statement.text(&text), false, window, cx);
        self.pending_origin = Some(body.start);
        // The terminator moved with the end of the body.
        let end = statement.range.end + sql.len() - body.len();
        self.pending_mark = Some(statement.range.start..end);
        RunTake::Sql(sql)
    }

    /// What "Run all" takes: the selection if there is one, otherwise everything.
    /// Formatted in place first.
    pub fn take_run_all(&mut self, window: &mut Window, cx: &mut Context<Self>) -> RunTake {
        let editor = self.state.read(cx);
        let selected = editor.selected_value().to_string();
        let (sql, range, mark) = if selected.trim().is_empty() {
            let all = editor.value().to_string();
            let range = 0..all.len();
            (all, range, false)
        } else {
            (selected, editor.selected_range(), true)
        };
        if sql.trim().is_empty() {
            return RunTake::Empty;
        }
        let start = range.start;
        let sql = self.format_for_run(range, &sql, mark, window, cx);
        self.pending_origin = Some(start);
        self.pending_mark = mark.then(|| start..start + sql.len());
        RunTake::Sql(sql)
    }

    /// ⌥⌘L: formats the selection, or everything, without running it. The cursor
    /// stays on its character.
    pub fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.state.read(cx);
        let range = if editor.selected_value().trim().is_empty() {
            0..editor.value().len()
        } else {
            editor.selected_range()
        };
        let cursor = editor.cursor();
        let text = editor.value().to_string();
        let Some(formatted) = format_sql(&text[range.clone()], self.format) else {
            return;
        };
        let selected = range != (0..text.len());
        let start = range.start;
        self.state.update(cx, |e, cx| {
            e.set_selected_range(range.clone(), cx);
            e.replace(formatted.clone(), window, cx);
            if selected {
                e.set_selected_range(start..start + formatted.len(), cx);
            } else {
                let at = map_offset(&text, &formatted, cursor);
                e.set_selected_range(at..at, cx);
            }
        });
    }

    /// Formats `range` (holding `sql`) in place before it runs, as one undo step;
    /// `select`: keep it selected, so the next run takes it again. What runs: the
    /// formatted SQL, or `sql` when formatting would change more than whitespace
    /// (see `tangul_assist::format`).
    fn format_for_run(
        &mut self,
        range: Range<usize>,
        sql: &str,
        select: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let Some(formatted) = format_sql(sql, self.format) else {
            return sql.to_string();
        };
        let start = range.start;
        self.state.update(cx, |e, cx| {
            e.set_selected_range(range, cx);
            e.replace(formatted.clone(), window, cx);
            if select {
                e.set_selected_range(start..start + formatted.len(), cx);
            }
        });
        formatted
    }

    /// `sql` was sent: locates it in the editor (to put error underlines in place),
    /// clears the last run's underline and marks what ran.
    pub fn started(&mut self, sql: &str, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let origin = self
            .pending_origin
            .take()
            .filter(|&o| text.get(o..).is_some_and(|t| t.starts_with(sql)))
            .or_else(|| text.find(sql));
        self.run_origin = origin.map(|o| (o, sql.to_string()));
        self.set_markers(Vec::new(), cx);
        let mark = self.pending_mark.take();
        self.mark_ran(mark, cx);
    }

    /// Marks `range` (what ran, terminator included) as the source of the result: it
    /// flashes, then keeps a light background until the next run. The mark follows
    /// edits. `None` clears the mark (a run of the whole editor needs none).
    fn mark_ran(&mut self, range: Option<Range<usize>>, cx: &mut Context<Self>) {
        let collection = match &self.ran {
            Some(c) => c.clone(),
            None => {
                let c = self
                    .state
                    .update(cx, |e, cx| e.create_decorations_collection(Vec::new(), cx));
                self.ran = Some(c.clone());
                c
            }
        };
        let Some(range) = range else {
            self._flash = Task::ready(());
            collection.clear(cx);
            return;
        };
        let (flash, rest) = (cx.theme().selection, cx.theme().muted);
        self._flash = cx.spawn(async move |_, cx| {
            for step in 0..=FLASH_STEPS {
                let fade = 1. - step as f32 / FLASH_STEPS as f32;
                let style = HighlightStyle {
                    background_color: Some(rest.blend(flash.opacity(fade))),
                    ..Default::default()
                };
                let decoration = TextDecoration::new(range.clone(), style);
                // A no-op once the editor is gone.
                cx.update(|cx| collection.set(vec![decoration], cx));
                if step < FLASH_STEPS {
                    cx.background_executor().timer(FLASH / FLASH_STEPS).await;
                }
            }
        });
    }

    /// Underlines the token at `position` (byte offset in the run's SQL) with the
    /// error as hover text. Editing clears it (the editor resets diagnostics on every
    /// change).
    pub fn mark_error(&mut self, position: usize, message: String, cx: &mut Context<Self>) {
        let marker = self.run_origin.as_ref().and_then(|(origin, sql)| {
            let span = error_span(sql, position)?;
            Some((origin + span.start..origin + span.end, message))
        });
        self.set_markers(marker.into_iter().collect(), cx);
    }

    /// Checks the SQL once typing paused for [`VALIDATE_AFTER`].
    pub fn revalidate(&mut self, cx: &mut Context<Self>) {
        self.edit_generation += 1;
        let generation = self.edit_generation;
        self._validation = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(VALIDATE_AFTER).await;
            let _ = this.update(cx, |editor, cx| editor.request_validation(generation, cx));
        });
    }

    fn request_validation(&mut self, generation: u64, cx: &mut Context<Self>) {
        if generation != self.edit_generation {
            return;
        }
        let text = self.text(cx);
        self.validating = statements(&text)
            .into_iter()
            .filter(|&(s, e)| !text[s..e].trim().is_empty() && e - s <= MAX_VALIDATE_BYTES)
            .take(MAX_VALIDATE_STATEMENTS)
            .map(|(s, e)| (s, text[s..e].to_string()))
            .collect();
        self.warnings.clear();
        if self.validating.is_empty() {
            self.set_markers(Vec::new(), cx);
            return;
        }
        cx.emit(EditorEvent::Validate {
            generation,
            statements: self.validating.clone(),
        });
    }

    /// Marks the problems the server found, unless the text changed meanwhile.
    /// Errors that only say the statement is unfinished are left out: that is the
    /// normal state while typing.
    pub fn apply_validation(
        &mut self,
        generation: u64,
        problems: Vec<Problem>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.edit_generation {
            return;
        }
        let markers = problems
            .into_iter()
            .filter_map(|p| {
                let (offset, sql) = self.validating.get(p.statement)?;
                if is_incomplete(sql, &p) {
                    return None;
                }
                let span = error_span(sql, p.position.unwrap_or(0))?;
                Some((offset + span.start..offset + span.end, p.message))
            })
            .collect();
        self.set_markers(markers, cx);
    }

    /// Warnings for the text of `generation` (byte ranges in it), shown with the
    /// server's errors; dropped when the text changed meanwhile.
    pub fn set_warnings(
        &mut self,
        generation: u64,
        warnings: Vec<(Range<usize>, String)>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.edit_generation {
            return;
        }
        self.warnings = warnings;
        self.show_markers(cx);
    }

    /// Replaces the error underlines (byte ranges in the editor text).
    fn set_markers(&mut self, markers: Vec<(Range<usize>, String)>, cx: &mut Context<Self>) {
        self.errors = markers;
        self.show_markers(cx);
    }

    fn show_markers(&mut self, cx: &mut Context<Self>) {
        let errors = self.errors.iter().map(|m| (m, DiagnosticSeverity::Error));
        let warnings = self
            .warnings
            .iter()
            .map(|m| (m, DiagnosticSeverity::Warning));
        let markers: Vec<_> = errors
            .chain(warnings)
            .map(|((r, m), s)| (r.clone(), m.clone(), s))
            .collect();
        self.state.update(cx, |editor, cx| {
            let text = editor.text().clone();
            let Some(diagnostics) = editor.diagnostics_mut() else {
                return;
            };
            diagnostics.reset(&text);
            for (range, message, severity) in markers {
                if range.end > text.len() {
                    continue;
                }
                diagnostics.push(Diagnostic {
                    range: text.offset_to_position(range.start)..text.offset_to_position(range.end),
                    severity,
                    message: message.into(),
                    ..Default::default()
                });
            }
            cx.notify();
        });
    }
}

/// Whether an error just means the statement isn't finished yet (the normal state
/// while typing): errors at its very end, or about unterminated quotes.
fn is_incomplete(sql: &str, problem: &Problem) -> bool {
    let end = sql.trim_end().trim_end_matches(';').trim_end().len();
    let message = problem.message.to_lowercase();
    problem.position.is_some_and(|p| p >= end)
        || message.contains("at end of input")
        || message.contains("near '' at line")
        || message.contains("unterminated")
}

/// Byte ranges of the comments in `sql`.
fn comment_ranges(sql: &str, lexing: Lexing) -> Vec<Range<usize>> {
    tokenize_with(sql, lexing)
        .into_iter()
        .filter(|t| t.kind == TokenKind::Comment)
        .map(|t| t.start..t.end)
        .collect()
}

/// The token an error position points at (or the last token if the error is at the
/// end, e.g. an unfinished statement).
fn error_span(sql: &str, position: usize) -> Option<Range<usize>> {
    let tokens: Vec<_> = tokenize(sql)
        .into_iter()
        .filter(|t| !t.is_trivia())
        .collect();
    tokens
        .iter()
        .find(|t| t.end > position)
        .or(tokens.last())
        .map(|t| t.start..t.end)
}

#[cfg(test)]
mod tests {
    use super::{Problem, comment_ranges, error_span, is_incomplete};
    use tangul_assist::lexer::Lexing;

    #[test]
    fn incomplete_statements_are_not_errors() {
        let p = |position, message: &str| Problem {
            statement: 0,
            position,
            message: message.into(),
        };
        let sql = "select * from ";
        assert!(is_incomplete(
            sql,
            &p(Some(14), "syntax error at end of input")
        ));
        // Position at the end, without the "end of input" wording.
        assert!(is_incomplete(
            "select * from users where;",
            &p(Some(25), "syntax error")
        ));
        assert!(is_incomplete(
            "select 'abc",
            &p(Some(7), "unterminated quoted string")
        ));
        assert!(!is_incomplete(
            "select * form users",
            &p(Some(9), "syntax error at or near \"form\"")
        ));
        assert!(!is_incomplete(
            "select nme from users",
            &p(None, "Unknown column 'nme'")
        ));
    }

    #[test]
    fn spans() {
        let sql = "select * form users";
        assert_eq!(error_span(sql, 9), Some(9..13));
        // Position in whitespace: the next token.
        assert_eq!(error_span(sql, 8), Some(9..13));
        // At the end: the last token.
        assert_eq!(error_span("select * from", 13), Some(9..13));
        assert_eq!(error_span("", 0), None);
    }

    #[test]
    fn comments_as_the_database_reads_them() {
        let mysql = Lexing {
            hash_comments: true,
            dollar_quotes: false,
            ..Lexing::default()
        };
        let postgres = Lexing {
            nested_comments: true,
            ..Lexing::default()
        };
        let texts = |sql: &str, lexing| -> Vec<String> {
            comment_ranges(sql, lexing)
                .into_iter()
                .map(|r| sql[r].to_string())
                .collect()
        };
        assert_eq!(
            texts("select 1 -- a\n/* b */ from t", Lexing::default()),
            ["-- a", "/* b */"]
        );
        assert_eq!(
            texts("# select * from t\nselect 1", mysql),
            ["# select * from t"]
        );
        assert_eq!(
            texts("# select 1", postgres),
            Vec::<String>::new(),
            "no # comments on Postgres"
        );
        assert_eq!(
            texts("/* a /* b */ select 1 */ select 2", postgres),
            ["/* a /* b */ select 1 */"]
        );
        // Unclosed: the rest is a comment.
        assert_eq!(
            texts("select 1 /* where a", Lexing::default()),
            ["/* where a"]
        );
        // Not in strings.
        assert_eq!(
            texts("select '-- a', '/* b */'", Lexing::default()),
            Vec::<String>::new()
        );
    }
}
