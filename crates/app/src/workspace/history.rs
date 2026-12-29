//! Query history: recording runs (and learning from them) and the sidebar panel.

use super::*;
use crate::ui::{hover_actions, list_heading, panel_title, wrapped_tooltip};
use chrono::{DateTime, Datelike as _, Local as LocalTime, NaiveDate, NaiveDateTime};

impl Workspace {
    pub(super) fn refresh_history(&mut self, cx: &mut Context<Self>) {
        let search = self
            .panels
            .history
            .search
            .read(cx)
            .value()
            .trim()
            .to_string();
        let sources = &self.panels.history.sources;
        self.panels.history.entries = match &self.active_db {
            Some(db) => self.data.local.history(db, &search, sources, HISTORY_LIMIT),
            None => Vec::new(),
        };
        cx.notify();
    }

    /// After each statement of `tab`: when it last ran and what it got, from the
    /// user's own runs on its database (`editor.last_run`). Exactly the same SQL
    /// (comments and spacing aside); an edited statement has no note.
    pub(super) fn refresh_last_runs(&self, tab: &Entity<QueryTab>, cx: &mut App) {
        let notes = if settings::current(cx).editor.last_run {
            self.last_runs(tab, cx)
        } else {
            Vec::new()
        };
        tab.update(cx, |t, cx| t.set_last_runs(notes, cx));
    }

    fn last_runs(&self, tab: &Entity<QueryTab>, cx: &App) -> Vec<(usize, SharedString)> {
        use tangul_assist::last_run::{Run, key, note};
        let Some(db) = tab
            .read(cx)
            .conn_id(cx)
            .and_then(|conn| self.connections.tab_user(conn))
            .and_then(|user| self.find_user(user))
            .map(|(db, _)| db.id.clone())
        else {
            return Vec::new();
        };
        let (text, lexing, statements) = tab.read(cx).statements(cx);
        let now = now_ms();
        statements
            .iter()
            .filter_map(|statement| {
                let sql = statement.text(&text);
                // The history keeps SQL with its passwords taken out.
                let kept = tangul_assist::redact::redact(sql);
                let wanted = key(&kept, lexing);
                let run = self
                    .data
                    .local
                    .last_run(&db, &fingerprint(&kept), |h| key(h, lexing) == wanted)?;
                let run = Run {
                    ago: (now - run.started_at) / 1000,
                    rows: run.rows,
                    failed: run.error.is_some(),
                };
                Some((statement.body.end, note(sql, lexing, run).into()))
            })
            .collect()
    }

    /// Shows or hides `source`'s runs among the chosen ones.
    pub(super) fn toggle_history_source(&mut self, source: Source, cx: &mut Context<Self>) {
        let sources = &mut self.panels.history.sources;
        match sources.iter().position(|s| *s == source) {
            Some(ix) => {
                sources.remove(ix);
            }
            None => sources.push(source),
        }
        self.refresh_history(cx);
    }

    /// Records a finished query in history and, if it succeeded, learns from it.
    pub(super) fn record_run(
        &mut self,
        run: RunningQuery,
        error: Option<String>,
        elapsed_ms: i64,
        cx: &mut Context<Self>,
    ) {
        let Some(db_id) = self.find_user(&run.user_id).map(|(db, _)| db.id.clone()) else {
            return;
        };
        let tab = run.tab.upgrade();
        let rows = tab
            .as_ref()
            .and_then(|t| t.read(cx).row_count(cx))
            .map(|n| n as i64);
        // Passwords (`CREATE ROLE … PASSWORD '…'`) are never kept.
        let sql = tangul_assist::redact::redact(&run.sql);
        // It created or changed a user: maybe the AI's, whose rights are shown.
        let accounts_changed = matches!(sql, std::borrow::Cow::Owned(_));
        let fp = fingerprint(&sql);
        let succeeded = error.is_none();
        // A run of the tab's bookmark (the whole of it) counts for its metrics.
        let bookmark = tab
            .as_ref()
            .and_then(|t| t.read(cx).bookmark_id.clone())
            .and_then(|id| self.data.bookmark_run(&id, &run.sql));
        if let Some(b) = bookmark {
            let record = metrics::Run {
                bookmark_id: b.id,
                bookmark_name: b.name,
                started_at: run.started_at,
                duration_ms: elapsed_ms,
                rows,
                error: error.clone(),
                scheduled: false,
            };
            self.data
                .metrics
                .record(&record, &settings::current(cx).monitoring, now_ms());
        }
        let entry = NewHistory {
            database_id: &db_id,
            user_id: &run.user_id,
            sql: &sql,
            fingerprint: &fp,
            entry: HistoryEntry {
                sql: sql.to_string(),
                source: Source::App,
                started_at: run.started_at,
                duration_ms: elapsed_ms,
                rows,
                error,
            },
        };
        if let Err(e) = self.data.local.add_history(&entry) {
            eprintln!("could not record history: {e:#}");
        }
        if let Some(tab) = &tab {
            self.refresh_last_runs(tab, cx);
        }
        if succeeded && accounts_changed {
            self.check_ai_user(cx);
        }
        if succeeded {
            if self.conns.contains_key(&run.user_id) {
                let schema = self.schema_of(&run.user_id);
                let learned = learn(&run.sql, &schema);
                let now = now_ms() / 1000;
                if let Err(e) = self.data.local.record_usage(&db_id, &learned, now) {
                    eprintln!("could not record usage: {e:#}");
                }
                let usage = Arc::new(Usage::from_stats(now, self.data.local.usage(&db_id)));
                self.knowledge.set_usage(&db_id, usage.clone());
                self.load_history_patterns(&db_id);
                // Related rows (foreign keys, most used first) and UPDATE / DELETE
                // statements in the result's context menu.
                if let Some(tab) = &tab {
                    let columns = tab.read(cx).result_columns(cx);
                    let mut links = related_links(&run.sql, &columns, &schema);
                    if links.len() > 1 {
                        let bookmarked: Vec<_> = self
                            .data
                            .local
                            .bookmarks_for(Some(&db_id))
                            .iter()
                            .flat_map(|b| learn(&b.sql, &schema))
                            .collect();
                        rank_links(&mut links, &usage, &bookmarked);
                    }
                    let edit = row_edit(&run.sql, &columns, &schema);
                    let facts = column_facts(&run.sql, &columns, &schema);
                    // The database's column extensions, as its settings file says now.
                    let dir = self.data.profiles.dir();
                    let settings = tangul_data::database_settings::load(dir, &db_id).0;
                    let extensions = result_extensions(&settings.columns, &facts, &run.sql);
                    tab.update(cx, |t, cx| {
                        t.set_row_actions(links, edit, facts, cx);
                        t.set_extensions(extensions, cx);
                    });
                }
            }
            let runs = self.data.local.runs(&db_id, &fp);
            let hint = (runs >= BOOKMARK_HINT_RUNS && !self.data.local.is_bookmarked(&db_id, &fp))
                .then_some(runs);
            if let Some(tab) = tab {
                tab.update(cx, |t, cx| {
                    t.bookmark_hint = hint;
                    cx.notify();
                });
            }
        }
        if self.active_db.as_deref() == Some(db_id.as_str()) {
            self.refresh_history(cx);
        }
    }

    pub(super) fn render_history_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let sources = self.render_history_sources(cx);
        let theme = cx.theme();
        let entries = self.panels.history.entries.clone();
        let count = entries.len();
        let rows = history_rows(&entries, local_time(now_ms()).date(), local_time);
        let empty: Option<&str> = if self.active_db.is_none() {
            Some("Select a database to see its history.")
        } else if count == 0
            && self
                .panels
                .history
                .search
                .read(cx)
                .value()
                .trim()
                .is_empty()
        {
            Some("Queries run on this database show up here.")
        } else if count == 0 {
            Some("No matching queries.")
        } else {
            None
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .h_9()
                    .px_3()
                    .items_center()
                    .child(panel_title("History", cx)),
            )
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .child(Input::new(&self.panels.history.search).small()),
            )
            .child(sources)
            .children(empty.map(|text| {
                div()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(text)
            }))
            .child(
                uniform_list(
                    "history",
                    rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|row| match &rows[row] {
                                HistoryRow::Day(day) => {
                                    list_heading(day.clone(), LINE_ROW_HEIGHT, cx)
                                        .into_any_element()
                                }
                                HistoryRow::Runs { entry, count } => {
                                    this.render_history_row(*entry, &entries[*entry], *count, cx)
                                }
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .px_1()
                .flex_1(),
            )
    }

    /// Whose runs to show: you, the assistant (AI), MCP clients. None
    /// chosen shows everyone's.
    fn render_history_sources(&self, cx: &mut Context<Self>) -> AnyElement {
        let chosen = &self.panels.history.sources;
        h_flex()
            .px_2()
            .pb_2()
            .gap_1()
            .children(Source::ALL.map(|source| {
                let (label, tooltip) = match source {
                    Source::App => ("You", "Queries you ran"),
                    Source::Ai => ("AI", "Queries the assistant ran"),
                    Source::Mcp => ("MCP", "Queries MCP clients (Claude Code, …) ran"),
                };
                Button::new(("history-source", source as usize))
                    .icon(Icon::new(source_icon(source)))
                    .label(label)
                    .xsmall()
                    .ghost()
                    .selected(chosen.contains(&source))
                    .tooltip(tooltip)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.toggle_history_source(source, cx)),
                    )
            }))
            .into_any_element()
    }

    pub(super) fn render_history_row(
        &self,
        ix: usize,
        entry: &HistoryEntry,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let group: SharedString = format!("history-{ix}").into();
        let mut detail = format!("{} · {} ms", ago(entry.started_at), entry.duration_ms);
        if let (Some(rows), None) = (entry.rows, &entry.error) {
            detail.push_str(&format!(" · {rows} rows"));
        }
        if let Some(e) = &entry.error {
            detail.push_str(&format!("\n{}", one_line(e, 200)));
        }
        let tooltip = format!("{}\n{detail}", one_line(&entry.sql, TOOLTIP_SQL));
        // Its tables, then what it does with them; without tables, its SQL.
        let Gist { tables, rest } = gist(&entry.sql, self.active_lexing());
        let (title, rest) = if tables.is_empty() {
            (rest, String::new())
        } else {
            (tables.join(", "), rest)
        };
        let failed = entry.error.is_some();
        let who = match entry.source {
            Source::App => None,
            Source::Ai => Some("The assistant ran it"),
            Source::Mcp => Some("An MCP client ran it"),
        };
        let (open_sql, bookmark_sql) = (entry.sql.clone(), entry.sql.clone());
        h_flex()
            .id(("history-row", ix))
            .group(group.clone())
            .relative()
            .w_full()
            .h(px(LINE_ROW_HEIGHT))
            .px_2()
            .gap_2()
            .items_center()
            .rounded(theme.radius)
            .hover(|s| s.bg(theme.sidebar_accent))
            .cursor_pointer()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(
                div()
                    .flex_none()
                    .w(px(34.))
                    .child(local_time(entry.started_at).format("%H:%M").to_string()),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .child(
                        div()
                            .when(!rest.is_empty(), |this| this.flex_none().max_w_full())
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if failed {
                                theme.danger
                            } else {
                                theme.foreground
                            })
                            .child(one_line(&title, 200)),
                    )
                    .when(!rest.is_empty(), |this| {
                        this.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(one_line(&rest, 200)),
                        )
                    }),
            )
            // Who ran it, unless it was you.
            .when_some(who, |this, who| {
                this.child(
                    div()
                        .id(("history-source-icon", ix))
                        .test_support()
                        .flex_none()
                        .child(Icon::new(source_icon(entry.source)).xsmall())
                        .tooltip(move |window, cx| Tooltip::new(who).build(window, cx)),
                )
            })
            .when(count > 1, |this| {
                this.child(div().flex_none().child(format!("×{count}")))
            })
            .when(failed, |this| {
                this.child(div().flex_none().text_color(theme.danger).child("failed"))
            })
            .child(
                hover_actions(group, theme.sidebar_accent).child(
                    Button::new(("history-bookmark", ix))
                        .icon(Icon::new(Lucide::Bookmark))
                        .ghost()
                        .xsmall()
                        .tooltip("Bookmark")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.open_bookmark_dialog(None, bookmark_sql.clone(), None, window, cx)
                        })),
                ),
            )
            .tooltip(wrapped_tooltip(tooltip))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_sql("History", &open_sql, window, cx)
            }))
            .into_any_element()
    }
}

/// A line of the history panel.
#[derive(Debug, PartialEq, Eq)]
enum HistoryRow {
    /// The day the runs below are from.
    Day(SharedString),
    /// The run at `entry`, and how many times in a row it ran (it is the latest).
    Runs { entry: usize, count: usize },
}

/// `entries` (latest first) under their days, the same SQL run again and again as
/// one row: by the same caller, on the same day, and all failed or none.
fn history_rows(
    entries: &[HistoryEntry],
    today: NaiveDate,
    local: impl Fn(i64) -> NaiveDateTime,
) -> Vec<HistoryRow> {
    let mut rows = Vec::new();
    let mut last_day = None;
    for (ix, e) in entries.iter().enumerate() {
        let day = local(e.started_at).date();
        if last_day != Some(day) {
            rows.push(HistoryRow::Day(day_label(day, today).into()));
            last_day = Some(day);
        }
        if let Some(HistoryRow::Runs { entry, count }) = rows.last_mut() {
            let latest = &entries[*entry];
            if latest.sql == e.sql
                && latest.source == e.source
                && latest.error.is_some() == e.error.is_some()
            {
                *count += 1;
                continue;
            }
        }
        rows.push(HistoryRow::Runs {
            entry: ix,
            count: 1,
        });
    }
    rows
}

/// "Today", "Yesterday", the weekday within the last week, then the date.
fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => day.format("%A").to_string(),
        _ if day.year() == today.year() => day.format("%-d %B").to_string(),
        _ => day.format("%-d %B %Y").to_string(),
    }
}

/// A unix-millisecond timestamp as the user's clock showed it.
fn local_time(ms: i64) -> NaiveDateTime {
    DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .with_timezone(&LocalTime)
        .naive_local()
}

/// Who ran a query: a user (you), the robot (the assistant), the plug (MCP).
fn source_icon(source: Source) -> Lucide {
    match source {
        Source::App => Lucide::User,
        Source::Ai => Lucide::Bot,
        Source::Mcp => Lucide::Plug,
    }
}

/// "5 min ago"-style age of a unix-millisecond timestamp.
pub(super) fn ago(ms: i64) -> String {
    let secs = (now_ms() - ms).max(0) / 1000;
    match secs {
        0..60 => "just now".into(),
        60..3_600 => format!("{} min ago", secs / 60),
        3_600..86_400 => format!("{} h ago", secs / 3_600),
        _ => format!("{} d ago", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DateTime, HistoryEntry, HistoryRow, NaiveDate, NaiveDateTime, Source, day_label,
        history_rows,
    };

    const HOUR: i64 = 3_600_000;

    fn run(sql: &str, hours: i64, source: Source, failed: bool) -> HistoryEntry {
        HistoryEntry {
            sql: sql.into(),
            source,
            started_at: hours * HOUR,
            duration_ms: 1,
            rows: None,
            error: failed.then(|| "no".into()),
        }
    }

    fn utc(ms: i64) -> NaiveDateTime {
        DateTime::from_timestamp_millis(ms).unwrap().naive_utc()
    }

    #[test]
    fn repeated_runs_are_one_row_per_day() {
        let entries = [
            run("a", 30, Source::App, false),
            run("a", 29, Source::App, false),
            run("a", 28, Source::App, true),
            run("a", 27, Source::Mcp, true),
            run("b", 26, Source::Mcp, true),
            run("b", 20, Source::Mcp, true),
        ];
        let runs = |entry, count| HistoryRow::Runs { entry, count };
        assert_eq!(
            history_rows(&entries, utc(30 * HOUR).date(), utc),
            [
                HistoryRow::Day("Today".into()),
                runs(0, 2),
                runs(2, 1),
                runs(3, 1),
                runs(4, 1),
                HistoryRow::Day("Yesterday".into()),
                runs(5, 1),
            ]
        );
        assert_eq!(history_rows(&[], utc(0).date(), utc), []);
    }

    #[test]
    fn days_are_named_by_their_distance() {
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let today = day(2026, 12, 29);
        let label = |d| day_label(d, today);
        assert_eq!(label(today), "Today");
        assert_eq!(label(day(2026, 12, 28)), "Yesterday");
        assert_eq!(label(day(2026, 12, 23)), "Wednesday");
        assert_eq!(label(day(2026, 12, 22)), "22 December");
        assert_eq!(label(day(2025, 12, 22)), "22 December 2025");
        // The clock was set back: still a date.
        assert_eq!(label(day(2026, 12, 30)), "30 December");
    }
}
