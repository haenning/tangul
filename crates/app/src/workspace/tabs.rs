//! Tabs: opening, closing, pinning, running their SQL, and the tab bar.

use super::*;
use gpui_kit::base::InteractiveElementExt as _;
use tangul_assist::vector;
use tangul_core::snippet::Snippet;

/// The tab strip's scrolling, and the tab it last scrolled into view.
#[derive(Default)]
pub(super) struct TabStrip {
    pub(super) scroll: ScrollHandle,
    pub(super) revealed: std::cell::Cell<Option<TabId>>,
}

/// A tab's title edited where it is shown: Enter or a click elsewhere keeps it,
/// Esc drops it.
pub(super) struct Renaming {
    tab: TabId,
    pub(super) input: Entity<InputState>,
    _events: Subscription,
}

impl Workspace {
    pub(super) fn add_tab(
        &mut self,
        sql: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QueryTab> {
        let id = TabId(self.next_id());
        let conn = self.active_user.as_deref().and_then(|p| self.tab_conn(p));
        let engine = self.engine.clone();
        let tab = cx.new(|cx| QueryTab::new(id, conn, sql, engine, window, cx));
        let menu = MenuState::default();
        let provider = Rc::new(SqlCompletion {
            knowledge: self.knowledge.clone(),
            tab: tab.downgrade(),
            menu: menu.clone(),
            looks: self.quick_looks.requests(),
        });
        tab.update(cx, |t, cx| t.set_completion(provider, menu, cx));
        let check = self.question_check();
        tab.update(cx, |t, _| t.set_question_check(check));
        let events = cx.subscribe_in(&tab, window, Self::on_tab_event);
        self.tabs.push(TabItem::Query(tab.clone()), Some(events));
        QueryTab::focus_editor(&tab, window, cx);
        cx.notify();
        tab
    }

    /// Edits `settings.json` in a tab (the one already open, if any).
    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = settings::ensure_file(cx) else {
            window.push_notification(
                Notification::error("Could not create the settings file"),
                cx,
            );
            return;
        };
        self.open_file(path, FileKind::Settings, None, window, cx);
    }

    /// Opens database `id`'s own settings file (written with the defaults first).
    pub(super) fn open_database_settings(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file = self
            .data
            .profiles
            .dir()
            .map(|dir| tangul_data::database_settings::create_if_missing(dir, id));
        match file {
            Some(Ok(path)) => {
                let namespace = self
                    .data
                    .profiles
                    .database(id)
                    .map_or(Namespace::Schema, |db| dialect_for(db.driver).namespace());
                let database = crate::file_tab::DatabaseFile {
                    id: id.to_string(),
                    knowledge: self.knowledge.clone(),
                    namespace,
                };
                self.open_file(path, FileKind::Database, Some(database), window, cx)
            }
            _ => window.push_notification(
                Notification::error("Could not create the database's settings file"),
                cx,
            ),
        }
    }

    /// Opens `path` in a file tab (or shows the one it is open in).
    pub(super) fn open_file(
        &mut self,
        path: std::path::PathBuf,
        kind: FileKind,
        database: Option<crate::file_tab::DatabaseFile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self
            .tabs
            .items()
            .position(|t| t.file().is_some_and(|f| f.read(cx).path() == path));
        match open {
            Some(ix) => self.tabs.set_active(ix),
            None => {
                let id = TabId(self.next_id());
                let tab = cx.new(|cx| FileTab::new(id, path, kind, database, window, cx));
                self.tabs.push(TabItem::File(tab), None);
            }
        }
        if let Some(tab) = self.tabs.active().cloned() {
            tab.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.add_tab("", window, cx);
    }

    pub(super) fn close_active_tab(
        &mut self,
        _: &CloseTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_tab(self.tabs.active_index(), window, cx);
    }

    pub(super) fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix).cloned() else {
            return;
        };
        if tab.has_unsaved_changes(cx) {
            self.ask_to_save(tab, window, cx);
            return;
        }
        self.remove_tab(ix, window, cx);
    }

    /// Closing a tab with unsaved changes: save, discard or keep the tab.
    pub(super) fn ask_to_save(
        &mut self,
        tab: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.entity().downgrade();
        let (name, id) = (tab.title(cx), tab.id(cx));
        // Closes the tab (if it is still there) once the dialog is answered.
        let close = move |save: bool| {
            let (workspace, tab) = (workspace.clone(), tab.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                if save && !tab.save(window, cx) {
                    // The tab says why.
                    let _ = workspace.update(cx, |ws, cx| {
                        if let Some(ix) = ws.tab_index(id, cx) {
                            ws.tabs.set_active(ix);
                            cx.notify();
                        }
                    });
                    return;
                }
                let _ = workspace.update(cx, |ws, cx| {
                    if let Some(ix) = ws.tab_index(id, cx) {
                        ws.remove_tab(ix, window, cx);
                    }
                });
            }
        };
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title(format!("Save changes to {name}?"))
                .w(px(420.))
                .child(
                    div()
                        .text_sm()
                        .child("Your changes are lost if you don't save them."),
                )
                .footer(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("cancel-close")
                                .label("Cancel")
                                .ghost()
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("discard-close")
                                .label("Don't save")
                                .danger()
                                .on_click(close(false)),
                        )
                        .child(
                            Button::new("save-close")
                                .label("Save")
                                .primary()
                                .on_click(close(true)),
                        ),
                )
        });
    }

    /// Closes a tab without asking.
    pub(super) fn remove_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let pinned = self.tabs.is_pinned(ix);
        let Some(tab) = self.tabs.remove(ix) else {
            return;
        };
        if pinned {
            self.save_pinned_tabs(cx);
        }
        if let Some(board) = tab.board() {
            board.update(cx, |b, _| b.cancel());
        }
        if let Some(tab) = tab.query() {
            // Its value viewer goes with it (also out of the pop-out).
            let id = tab.read(cx).id;
            self.values.remove(&id);
            if let Some(popped) = self.value_window.as_mut().filter(|v| v.tab == Some(id)) {
                popped.tab = None;
            }
        }
        if let Some(tab) = tab.query().map(|t| t.read(cx))
            && let Some(conn) = tab.conn_id(cx)
        {
            // Drops a pinned session (open transaction is rolled back by the server).
            self.engine.send(Command::ReleaseTab { tab: tab.id, conn });
        }
        match self.tabs.active().cloned() {
            Some(active) => active.focus(window, cx),
            // The empty state takes over.
            None => window.focus(&self.focus_handle, cx),
        }
        cx.notify();
    }

    pub(super) fn tab_index(&self, id: TabId, cx: &App) -> Option<usize> {
        self.tabs.index_of(id, cx)
    }

    pub(super) fn close_tab_by_id(
        &mut self,
        id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ix) = self.tab_index(id, cx) {
            self.close_tab(ix, window, cx);
        }
    }

    pub(super) fn toggle_tab_pin(&mut self, id: TabId, cx: &mut Context<Self>) {
        let from_tile = self
            .query_tab(id, cx)
            .is_some_and(|t| t.read(cx).board_tile.is_some());
        if let Some(ix) = self.tab_index(id, cx).filter(|_| !from_tile) {
            self.tabs.toggle_pin(ix);
            // It may have moved the selected tab out of view.
            self.tab_strip.revealed.set(None);
            self.save_pinned_tabs(cx);
            cx.notify();
        }
    }

    /// Edits a query tab's title in the tab bar (not a board tile's: it shows the
    /// tile's title).
    pub(super) fn rename_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self
            .query_tab(id, cx)
            .filter(|t| t.read(cx).board_tile.is_none())
        else {
            return;
        };
        let title = tab.read(cx).title.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        // After the click: the tab bar focuses the tab's editor on it.
        let field = input.clone();
        cx.defer_in(window, move |_, window, cx| {
            field.update(cx, |i, cx| {
                i.focus(window, cx);
                i.select_all(window, cx);
            });
        });
        let events = cx.subscribe_in(&input, window, |this, _, e: &InputEvent, window, cx| {
            if matches!(e, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.finish_rename(true, window, cx);
            }
        });
        self.renaming = Some(Renaming {
            tab: id,
            input,
            _events: events,
        });
        cx.notify();
    }

    /// Ends editing a tab's title, keeping the new one (unless it is empty) or not.
    /// A bookmarked tab's title is its bookmark's name: that is renamed too.
    fn finish_rename(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else {
            return;
        };
        let name = renaming.input.read(cx).value().trim().to_string();
        let tab = self.query_tab(renaming.tab, cx);
        if let Some(tab) = tab.as_ref().filter(|_| keep && !name.is_empty()) {
            let bookmark = tab
                .read(cx)
                .bookmark_id
                .as_deref()
                .and_then(|id| self.data.local.bookmark(id));
            match bookmark {
                Some(mut bookmark) => {
                    bookmark.name = name;
                    self.save_bookmark(bookmark, window, cx);
                }
                None => tab.update(cx, |t, _| t.title = name.into()),
            }
            self.save_pinned_tabs(cx);
        }
        if let Some(tab) = tab {
            QueryTab::focus_editor(&tab, window, cx);
        }
        cx.notify();
    }

    /// Removes the tab's bookmark, or asks for a name and bookmarks its query.
    pub(super) fn toggle_tab_bookmark(
        &mut self,
        id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self
            .tab_index(id, cx)
            .and_then(|ix| self.tabs.get(ix)?.query().cloned())
        else {
            return;
        };
        if let Some(bookmark) = tab.read(cx).bookmark_id.clone() {
            self.delete_bookmark(&bookmark, window, cx);
        } else {
            let sql = tab.read(cx).sql(cx);
            if !sql.trim().is_empty() {
                self.open_bookmark_dialog(None, sql, Some(tab), window, cx);
            }
        }
    }

    pub(super) fn on_tab_event(
        &mut self,
        tab: &Entity<QueryTab>,
        event: &TabEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // A pinned tab's text is kept between runs.
            TabEvent::Edited => {
                // The tab bar's unsaved mark of a board tile's tab.
                if tab.read(cx).board_tile.is_some() {
                    cx.notify();
                }
                let id = tab.read(cx).id;
                if self
                    .tab_index(id, cx)
                    .is_some_and(|ix| self.tabs.is_pinned(ix))
                {
                    self.save_pinned_tabs_soon(cx);
                }
            }
            TabEvent::Validate {
                generation,
                statements,
            } => {
                // The text settled: when each statement last ran, too.
                self.refresh_last_runs(tab, cx);
                let Some(conn) = tab.read(cx).conn_id(cx) else {
                    return;
                };
                // What the schema tells without the server: vector distances their
                // index can't serve.
                if let Some((schema, _)) = self.knowledge.for_conn(conn) {
                    let warnings = statements
                        .iter()
                        .flat_map(|(offset, sql)| {
                            vector::index_warnings(sql, &schema)
                                .into_iter()
                                .map(move |(r, why)| (offset + r.start..offset + r.end, why))
                        })
                        .collect();
                    let generation = *generation;
                    tab.update(cx, |t, cx| t.set_warnings(generation, warnings, cx));
                }
                let request = self.next_id();
                self.router.checking(request, tab.downgrade(), *generation);
                self.engine.send(Command::Validate {
                    request,
                    conn,
                    statements: statements.clone(),
                });
            }
            TabEvent::OpenRelated { title, sql } => {
                // Same connection as the tab the rows came from.
                let conn = tab.read(cx).conn.clone();
                let new = self.add_tab(sql, window, cx);
                new.update(cx, |t, cx| {
                    t.title = title.clone().into();
                    if let Some(conn) = conn {
                        t.set_conn(conn, cx);
                        cx.emit(TabEvent::Run(sql.clone()));
                    }
                });
            }
            TabEvent::Inspect { cell, open } => {
                let picked = self.picked(tab, cell, cx);
                let id = picked.tab;
                let old = self.pick_value(id, picked, false, window, cx);
                self.clear_value_mark(old, false, cx);
                if *open {
                    self.open_value_viewer(id, window, cx);
                }
            }
            TabEvent::ToggleViewer => {
                let id = tab.read(cx).id;
                if self.value_window.is_some() {
                    // Popped out: Space picks the selected cell there, else raises it.
                    if !tab.update(cx, |t, cx| t.inspect_selected(cx)) {
                        self.raise_value_window(cx);
                    }
                } else if self.values.get(&id).is_some_and(|v| v.open) {
                    self.close_value_viewer(&CloseValueViewer, window, cx);
                } else if !tab.update(cx, |t, cx| t.inspect_selected(cx)) {
                    self.open_value_viewer(id, window, cx);
                }
            }
            TabEvent::Ask(question) => self.ask_assistant(question.clone(), true, window, cx),
            TabEvent::Compare(cell) => {
                let picked = self.picked(tab, cell, cx);
                let id = picked.tab;
                let old = self.pick_value(id, picked, true, window, cx);
                self.clear_value_mark(old, true, cx);
                self.open_value_viewer(id, window, cx);
            }
            TabEvent::OpenSql { title, sql } => {
                let conn = tab.read(cx).conn.clone();
                let new = self.add_tab(sql, window, cx);
                new.update(cx, |t, cx| {
                    t.title = title.clone().into();
                    if let Some(conn) = conn {
                        t.set_conn(conn, cx);
                    }
                });
            }
            TabEvent::SaveToBoard => {
                let id = tab.read(cx).id;
                self.save_tab_to_board(id, window, cx);
            }
            TabEvent::Bookmark(sql) => {
                let existing = tab.read(cx).bookmark_id.clone();
                self.open_bookmark_dialog(existing, sql.clone(), Some(tab.clone()), window, cx);
            }
            TabEvent::SaveSnippet { description, sql } => {
                let draft = Snippet {
                    description: description.clone(),
                    sql: sql.clone(),
                    database_id: self.active_db.clone(),
                    ..Snippet::default()
                };
                self.open_snippet(draft, window, cx)
            }
            TabEvent::Refine { sql, append } => self.execute_derived(tab, sql, *append, cx),
            TabEvent::OpenTable { schema, table } => {
                // On the tab's connection, like related rows.
                let Some(conn) = tab.read(cx).conn.clone() else {
                    return;
                };
                let Some((known, _)) = self.knowledge.for_conn(conn.read(cx).id) else {
                    return;
                };
                let Some(ix) = known.resolve(Some(schema), table) else {
                    return;
                };
                let event = TabEvent::OpenRelated {
                    title: table.clone(),
                    sql: select_rows(known.dialect(), &known.sql_name(ix), OPEN_ROWS),
                };
                self.on_tab_event(tab, &event, window, cx);
            }
            TabEvent::Run(sql) => {
                let Some(conn) = tab.read(cx).conn_id(cx) else {
                    return;
                };
                // `-- ai view`: run as AI tools run it, shown as they get it.
                if tangul_assist::ai_view::is_marked(sql) {
                    self.run_as_ai(tab, sql, window, cx);
                    return;
                }
                if let Some(link) = tab.read(cx).board_tile.clone() {
                    self.tile_run(&link, window, cx);
                }
                match self.decide_for_tab(conn, sql, cx) {
                    Decision::Run(_) => self.execute(tab, sql, Approval::None, cx),
                    Decision::Confirm { guard, .. } => {
                        self.hold_back(tab.clone(), sql.clone(), guard, window, cx)
                    }
                    Decision::Refuse(reason) => {
                        window.push_notification(Notification::error(reason), cx)
                    }
                    // Only for the assistant; tabs run as the user.
                    Decision::Propose(_) => {}
                }
            }
        }
    }

    /// Sends `sql` to the engine on the tab's connection, as the user; `approval` is
    /// the dialog's go-ahead, if one was needed.
    pub(super) fn execute(
        &mut self,
        tab: &Entity<QueryTab>,
        sql: &str,
        approval: Approval,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = tab.read(cx).conn_id(cx) else {
            return;
        };
        let query = QueryId(self.next_id());
        let user_id = self
            .connections
            .tab_user(conn)
            .unwrap_or_default()
            .to_string();
        // Running a bookmarked query: the tab shows the bookmark's name, and its
        // bookmark button edits that bookmark. Only when the whole editor ran, since
        // the button saves the whole editor.
        let whole_editor = bare_sql(&tab.read(cx).sql(cx)) == bare_sql(sql);
        let bookmark = self
            .find_user(&user_id)
            .filter(|_| whole_editor)
            .and_then(|(db, _)| self.data.local.bookmark_for_sql(&db.id, sql));
        if let Some(bookmark) = bookmark
            && tab.read(cx).bookmark_id.as_deref() != Some(bookmark.id.as_str())
        {
            tab.update(cx, |t, _| {
                t.title = bookmark.name.into();
                t.bookmark_id = Some(bookmark.id);
            });
        }
        self.router.started(
            query,
            RunningQuery {
                tab: tab.downgrade(),
                sql: sql.to_string(),
                user_id,
                started_at: now_ms(),
                derived: false,
            },
        );
        // The server refuses writes, too, so read-only mode can't be sidestepped.
        let user = self.conn_user_name(conn);
        // A write while read-only mode is lifted restarts the wait until it is back.
        if let Some(user) = user.filter(|u| self.relock.contains_key(u))
            && guard::check(sql).iter().any(|c| c.writes)
        {
            self.schedule_relock(&user, cx);
        }
        self.engine.send(Command::Execute {
            query,
            tab: tab.read(cx).id,
            conn,
            sql: sql.to_string(),
            // The engine's gate decides read-only mode and the time limit.
            approval,
        });
        tab.update(cx, |t, cx| t.started(query, sql, cx));
    }

    /// Runs a query derived from the tab's last result (filtered, sorted, next
    /// page). It only reads, so it skips the safety checks of a user run.
    pub(super) fn execute_derived(
        &mut self,
        tab: &Entity<QueryTab>,
        sql: &str,
        append: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = tab.read(cx).conn_id(cx) else {
            return;
        };
        let query = QueryId(self.next_id());
        self.router.started(
            query,
            RunningQuery {
                tab: tab.downgrade(),
                sql: sql.to_string(),
                user_id: self
                    .connections
                    .tab_user(conn)
                    .unwrap_or_default()
                    .to_string(),
                started_at: now_ms(),
                derived: true,
            },
        );
        self.engine.send(Command::Execute {
            query,
            tab: tab.read(cx).id,
            conn,
            sql: sql.to_string(),
            approval: Approval::None,
        });
        tab.update(cx, |t, cx| t.started_derived(query, append, cx));
    }

    /// Opens `sql` in a new tab without running it.
    pub(super) fn open_sql(
        &mut self,
        title: &str,
        sql: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.add_tab(sql, window, cx);
        tab.update(cx, |t, _| t.title = title.to_string().into());
    }

    /// The tab bar: our own strip (like Zed's), so tabs can be told apart by a line
    /// in the border color on the side away from the selected tab; the selected
    /// tab is open to the content below.
    pub(super) fn render_tabs(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let active = self.tabs.active_index();
        let count = self.tabs.items().count();
        // The selected tab shows its whole title; the others at most this wide.
        let max_inactive = window.viewport_size().width * 0.15;
        let theme = cx.theme();
        let (border, tab_active, fg, active_fg, muted, fresh) = (
            theme.border,
            theme.tokens.tab_active,
            theme.tab_foreground,
            theme.tab_active_foreground,
            theme.muted_foreground,
            theme.success,
        );
        let group_colors = crate::theme::group_colors(cx);
        let group_color = |color: usize| group_colors[color % group_colors.len()];
        // The strip's children: tabs, and before a group's first tab its chip.
        let mut strip: Vec<AnyElement> = Vec::new();
        let mut active_child = 0;
        for (ix, tab) in self.tabs.items().enumerate() {
            let group = self.tabs.group_of(ix).cloned();
            let selected = ix == active;
            if let Some(g) = &group
                && (ix == 0 || self.tabs.group_of(ix - 1).map(|p| p.id) != Some(g.id))
            {
                strip.push(self.render_group_chip(g, group_color(g.color), cx));
            }
            // A collapsed group shows only its selected tab.
            if group.as_ref().is_some_and(|g| g.collapsed) && !selected {
                continue;
            }
            if selected {
                active_child = strip.len();
            }
            // A group's other tabs show only their icon; the title on hover.
            let minified = group.is_some() && !selected;
            let (id, pinned, title) = (tab.id(cx), self.tabs.is_pinned(ix), tab.title(cx));
            // A file tab (settings) holds no query to bookmark.
            let query = tab.query().map(|t| t.read(cx));
            let bookmarked = query.is_some_and(|t| t.bookmark_id.is_some());
            let has_sql = query.is_some_and(|t| !t.sql(cx).trim().is_empty());
            let from_tile = query.is_some_and(|t| t.board_tile.is_some());
            // A query tab's icon says who opened it; a spinner while it runs, green
            // with a result not looked at yet.
            let status = query.filter(|_| !from_tile).map(|t| -> AnyElement {
                if selected {
                    t.mark_seen(cx);
                }
                if t.is_running(cx) {
                    return Spinner::new().xsmall().color(muted).into_any_element();
                }
                let icon = match t.origin {
                    TabOrigin::User => Icon::new(IconName::Search),
                    TabOrigin::Mcp => Icon::new(Lucide::Plug),
                    TabOrigin::Assistant => Icon::new(Lucide::Bot),
                };
                let color = if t.has_unseen_result(cx) {
                    fresh
                } else if selected {
                    active_fg
                } else {
                    muted
                };
                icon.xsmall().text_color(color).into_any_element()
            });
            let dirty = tab.is_dirty(cx);
            // Settings files and snippets carry an icon instead: muted while saved,
            // in the text color with unsaved changes.
            let own_icon = match tab {
                TabItem::File(f) if f.read(cx).kind() != FileKind::Theme => {
                    Some(Icon::new(IconName::Settings))
                }
                TabItem::Snippet(_) => Some(Icon::new(Lucide::SquareSlash)),
                _ => None,
            };
            let label: SharedString = if dirty && own_icon.is_none() {
                format!("{title} •").into()
            } else {
                title
            };
            let renaming = self
                .renaming
                .as_ref()
                .filter(|r| r.tab == id)
                .map(|r| r.input.clone());
            // The context menu can't wrap the `Tab` itself, so it sits on the content.
            let content = h_flex()
                .id(("tab-menu", id.0 as usize))
                .test_support()
                .gap_1()
                .items_center()
                .min_w_0()
                .children(status)
                .when(pinned, |this| this.child(Icon::new(Lucide::Pin).xsmall()))
                .children(own_icon.map(|icon| {
                    icon.xsmall()
                        .text_color(if dirty { active_fg } else { muted })
                }))
                // A board tile's own tab.
                .when(from_tile, |this| {
                    this.child(Icon::new(Lucide::LayoutDashboard).xsmall())
                })
                .map(|this| match renaming {
                    // The title is edited where it is shown.
                    Some(input) => this.child(
                        div()
                            .id("tab-rename")
                            .test_support()
                            .w(px(160.))
                            // Esc in the field: the input lets it through as this action.
                            .on_action(cx.listener(
                                |this, _: &component::input::Escape, window, cx| {
                                    this.finish_rename(false, window, cx)
                                },
                            ))
                            .child(Input::new(&input).appearance(false)),
                    ),
                    None if minified => this,
                    // A double click on the title edits it.
                    None => this
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(label.clone()),
                        )
                        .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                            if e.click_count() == 2 {
                                this.rename_tab(id, window, cx);
                            }
                        })),
                })
                .context_menu({
                    let weak = weak.clone();
                    move |menu, _, _| {
                        tab_menu(menu, id, pinned, bookmarked, has_sql, from_tile, &weak)
                    }
                });
            let hover_title = label.clone();
            let element = base::Tab::new(("tab", id.0 as usize))
                .selected(selected)
                .accessibility_label(label)
                .set_position(ix + 1, count)
                .h_full()
                .flex()
                .flex_shrink_0()
                .overflow_hidden()
                .when(!selected, |this| this.max_w(max_inactive))
                .items_center()
                .gap_1()
                .map(|this| match (minified, pinned) {
                    (true, _) => this.px_2(),
                    (false, true) => this.pl_3().pr_3(),
                    (false, false) => this.pl_3().pr_1(),
                })
                .when(minified, |this| {
                    this.tooltip(move |window, cx| {
                        Tooltip::new(hover_title.clone()).build(window, cx)
                    })
                })
                .text_sm()
                .border_color(border)
                // One line between two tabs, on the side away from the selected one;
                // a pixel of padding instead keeps the widths equal.
                .map(|this| match ix.cmp(&active) {
                    std::cmp::Ordering::Equal if ix == 0 => this.border_r_1(),
                    std::cmp::Ordering::Equal => this.border_l_1().border_r_1(),
                    std::cmp::Ordering::Less if ix == 0 => this.mr(px(1.)),
                    std::cmp::Ordering::Less => this.border_l_1().mr(px(1.)),
                    std::cmp::Ordering::Greater => this.border_r_1().ml(px(1.)),
                })
                .map(|this| {
                    if selected {
                        // In a group, tinted like the rest of it.
                        match &group {
                            Some(g) => this.bg(group_tint(group_color(g.color), tab_active.into())),
                            None => this.bg(tab_active),
                        }
                        .text_color(active_fg)
                    } else {
                        this.text_color(fg).hover(|s| s.text_color(active_fg))
                    }
                })
                .child(content)
                // Pinned tabs have no close button; the shortcut and menu still close them.
                .when(!pinned && !minified, |this| {
                    this.child(
                        Button::new(("close-tab", ix))
                            .icon(IconName::Close)
                            .ghost()
                            .xsmall()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab(ix, window, cx)
                            })),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.tabs.set_active(ix);
                    if let Some(tab) = this.tabs.active().cloned() {
                        tab.focus(window, cx);
                    }
                    cx.notify();
                }))
                // Like browsers: closes when released on the tab it was pressed on.
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, _, _| this.tabs.middle_pressed(id)),
                )
                .on_mouse_up(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| {
                        if this.tabs.middle_released(id) && !pinned {
                            this.close_tab_by_id(id, window, cx);
                        }
                    }),
                );
            strip.push(match &group {
                Some(g) => group_part(group_color(g.color), cx)
                    .child(element)
                    .child(group_line(group_color(g.color)))
                    .into_any_element(),
                None => element.into_any_element(),
            });
        }
        // The selected tab scrolls into view once each time another one is selected,
        // so the wheel can still move the strip.
        let active_id = self.tabs.active().map(|t| t.id(cx));
        if self.tab_strip.revealed.get() != active_id {
            self.tab_strip.revealed.set(active_id);
            self.tab_strip.scroll.scroll_to_item(active_child);
        }
        let scroll = &self.tab_strip.scroll;
        h_flex()
            .id("tabs")
            .relative()
            .h(px(32.))
            .flex_shrink_0()
            .bg(cx.theme().tokens.tab_bar)
            // The bar's bottom line, under the tabs: the selected tab covers it.
            .child(
                div()
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .size_full()
                    .border_b_1()
                    .border_color(border),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_x_hidden()
                    .child(
                        h_flex()
                            .id("tabs-inner")
                            .h_full()
                            .overflow_x_scroll()
                            .lock_scroll_axis()
                            .track_scroll(scroll)
                            .children(strip),
                    )
                    // Outside the tracked children so tab indices stay unchanged.
                    .child(base::ScrollableMask::vertical_wheel(scroll)),
            )
            .child(
                div().px_1().child(
                    Button::new("new-tab")
                        .icon(IconName::Plus)
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_tab("", window, cx);
                        })),
                ),
            )
    }

    /// A group's name before its tabs, on the group's background, and what its tabs are
    /// doing (a spinner while one runs, a dot with a result not looked at yet).
    /// A click collapses or expands it; its menu ungroups or closes the tabs.
    fn render_group_chip(
        &self,
        group: &TabGroup,
        color: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = group.id;
        let tabs = self.tabs.group_tabs(id);
        let queries: Vec<_> = tabs
            .iter()
            .filter_map(|&ix| self.tabs.get(ix).and_then(TabItem::query))
            .map(|t| t.read(cx))
            .collect();
        let running = queries.iter().any(|t| t.is_running(cx));
        let fresh = queries.iter().any(|t| t.has_unseen_result(cx));
        let theme = cx.theme();
        let (fg, muted, success) = (theme.tab_foreground, theme.muted_foreground, theme.success);
        let weak = cx.entity().downgrade();
        group_part(color, cx)
            .id(("tab-group", id as usize))
            .test_support()
            .items_center()
            .px_3()
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .text_sm()
                    .text_color(fg)
                    .child(group.name.clone())
                    .when(group.collapsed, |this| {
                        this.child(format!("· {}", tabs.len()))
                    })
                    .when(running, |this| {
                        this.child(Spinner::new().xsmall().color(muted))
                    })
                    .when(!running && fresh, |this| {
                        this.child(div().size(px(6.)).rounded_full().bg(success))
                    }),
            )
            .child(group_line(color))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.tabs.toggle_collapsed(id);
                cx.notify();
            }))
            .context_menu(move |menu, _, _| {
                let (ungroup, close) = (weak.clone(), weak.clone());
                menu.item(PopupMenuItem::new("Ungroup").on_click(move |_, _, cx| {
                    let _ = ungroup.update(cx, |ws, cx| {
                        ws.tabs.ungroup(id);
                        cx.notify();
                    });
                }))
                .item(
                    PopupMenuItem::new("Close group").on_click(move |_, window, cx| {
                        let _ = close.update(cx, |ws, cx| ws.close_group(id, window, cx));
                    }),
                )
            })
            .into_any_element()
    }

    /// Closes all of group `id`'s tabs.
    pub(super) fn close_group(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<TabId> = self
            .tabs
            .group_tabs(id)
            .into_iter()
            .filter_map(|ix| self.tabs.get(ix).map(|t| t.id(cx)))
            .collect();
        for tab in ids {
            self.close_tab_by_id(tab, window, cx);
        }
    }
}

/// A piece of the strip that belongs to a group (its name, a tab), on the group's
/// light background: side by side they make one area.
fn group_part(color: Hsla, cx: &App) -> Div {
    h_flex()
        .relative()
        .flex_shrink_0()
        .h_full()
        .bg(group_tint(color, cx.theme().tokens.tab_bar.into()))
}

/// `on` with a little of a group's color.
fn group_tint(color: Hsla, on: Hsla) -> Hsla {
    crate::theme::tint(color, on, 0.15)
}

/// The line in a group's color under its name and tabs.
fn group_line(color: Hsla) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(2.))
        .bg(color)
}

/// Right-click menu of a tab.
pub(super) fn tab_menu(
    menu: PopupMenu,
    tab: TabId,
    pinned: bool,
    bookmarked: bool,
    has_sql: bool,
    from_tile: bool,
    workspace: &WeakEntity<Workspace>,
) -> PopupMenu {
    let item = |label: &str, f: fn(&mut Workspace, TabId, &mut Window, &mut Context<Workspace>)| {
        let ws = workspace.clone();
        PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| {
            let _ = ws.update(cx, |ws, cx| f(ws, tab, window, cx));
        })
    };
    let menu = menu.item(item("Close", Workspace::close_tab_by_id));
    // A board tile's tab is never pinned (nor kept between runs).
    let menu = if from_tile {
        menu
    } else {
        menu.item(item(
            if pinned { "Unpin" } else { "Pin" },
            |ws, tab, _, cx| ws.toggle_tab_pin(tab, cx),
        ))
    };
    let menu = if bookmarked {
        menu.item(item("Remove bookmark", Workspace::toggle_tab_bookmark))
    } else if has_sql {
        menu.item(item("Bookmark query…", Workspace::toggle_tab_bookmark))
    } else {
        menu
    };
    if has_sql && !from_tile {
        menu.item(item("Add to board…", Workspace::add_tab_to_board))
    } else {
        menu
    }
}

/// The value viewer's side: cells from the tabs, and what it asks of them.
impl Workspace {
    /// A cell of `tab` for the value viewer.
    fn picked(&self, tab: &Entity<QueryTab>, cell: &CellValue, cx: &App) -> Picked {
        let t = tab.read(cx);
        Picked {
            tab: t.id,
            source: format!("{} · {} · row {}", t.title, cell.column, cell.row).into(),
            cell: cell.clone(),
        }
    }

    pub(super) fn query_tab(&self, id: TabId, cx: &App) -> Option<Entity<QueryTab>> {
        self.tabs.queries().find(|t| t.read(cx).id == id).cloned()
    }

    /// The value viewer shows A (or B, `compared`) from elsewhere now: the tab
    /// `old` drops its mark.
    fn clear_value_mark(&mut self, old: Option<TabId>, compared: bool, cx: &mut Context<Self>) {
        if let Some(tab) = old.and_then(|id| self.query_tab(id, cx)) {
            tab.update(cx, |t, cx| t.clear_value_mark(compared, cx));
        }
    }

    pub(super) fn on_value_event(
        &mut self,
        _: &Entity<ValuePanel>,
        event: &ValueEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ValueEvent::ClearCompared(id) => self.clear_value_mark(Some(*id), true, cx),
            ValueEvent::OpenRows { tab, title, sql } => match self.query_tab(*tab, cx) {
                Some(tab) => {
                    let open = TabEvent::OpenRelated {
                        title: title.clone(),
                        sql: sql.clone(),
                    };
                    self.on_tab_event(&tab, &open, window, cx);
                }
                None => window.push_notification(
                    Notification::info("The tab this value is from is closed"),
                    cx,
                ),
            },
        }
    }
}
