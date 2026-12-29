//! Root view: title bar (database + user switchers, like Zed's project/branch),
//! schema sidebar of the active connection, query tabs, status bar.
//! Routes engine events to the tab that started the query.
//!
//! This file holds the state and the layout; each topic adds its own
//! `impl Workspace` in a submodule (connections, tabs, safety, bookmarks, …).

mod ai;
mod ai_settings;
mod assist;
mod assistant;
mod bars;
mod boards;
mod bookmarks;
mod command_palette;
mod connections;
mod database_tabs;
#[cfg(feature = "demo")]
pub mod demo;
mod empty_state;
mod history;
mod mcp;
mod perf_boards;
mod quick_values;
mod remove_database;
pub use quick_values::LookRequest;
mod safety;
mod scheduled;
mod schema;
mod sidebar;
mod snippets;
mod tab_values;
mod tabs;
#[cfg(test)]
mod ui_tests;
mod update;
mod value_panel;
mod value_window;

use crate::assets::style_icon;
use sidebar::{HistoryList, Panel, Panels, SchemaTree, Side, Sidebar, SidebarRow};
use value_panel::{Picked, ValueEvent, ValuePanel};

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::MouseButton;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Root, Selectable as _, Sizable as _,
    TitleBar, WindowExt as _,
    button::{Button, ButtonVariants as _},
    command::{Command as PaletteList, CommandGroup, CommandItem, CommandState},
    h_flex,
    hover_card::HoverCard,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    notification::Notification,
    resizable::{ResizableState, h_resizable, resizable_panel},
    spinner::Spinner,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tangul_assist::{
    chart::{ChartData, ChartStyle, ChartView},
    columns::column_facts,
    dialect::{Namespace, dialect_for, quote_ident, select_rows},
    edit::row_edit,
    gist::{Gist, gist},
    guard,
    lexer::{Lexing, fingerprint},
    links::result_extensions,
    related::{rank_links, related_links},
    schema::SchemaIndex,
    suggest::{QuerySuggestion, one_line, suggest_for_table},
    usage::{Usage, learn},
};
use tangul_core::{
    AiAccess, ColumnMeta, ConnId, Database, DbUser, DriverKind, QueryId, SchemaInfo, TabId,
    TableInfo, TableKind, ValueAccess,
};
use tangul_data::Data;
use tangul_data::local::{Bookmark, HistoryEntry, Local, NewHistory, Source, bare_sql};
use tangul_data::metrics;
use tangul_engine::{
    Approval, Caller, Command, Decision, EngineHandle, Event, Guard, PoolStats, QueryOptions,
    QueryOutput,
};
use tangul_service::connections::{Connections, Purpose};
use tangul_service::knowledge::Knowledge;
use tangul_service::schedule;

use crate::{
    CloseTab, CloseValueViewer, FormatQuery, NewDatabase, NewTab, NextSidebarPanel, OpenPalette,
    OpenSettings, OpenSqliteFile, PrevSidebarPanel, RunAll, ToggleRightSidebar, ToggleSidebar,
    assets::Lucide,
    bookmark_form::BookmarkForm,
    completion::{MenuState, SqlCompletion},
    connection::{ConnStatus, Connection},
    connection_form::{ConnectionForm, FormMode, FormOutput, file_database},
    file_tab::{FileKind, FileTab},
    monitor::{self, Monitor},
    palette::{self, PaletteAction, PaletteKind},
    picture,
    query_router::{QueryRouter, RunningQuery},
    query_tab::{QueryTab, TabEvent, TabOrigin},
    result_view::CellValue,
    settings,
    tabs::{TabGroup, TabItem, Tabs},
    ui::{TEXT_WIDTH, TextCard},
};

const SIDEBAR_WIDTH: f32 = 260.;
const SIDEBAR_MIN_WIDTH: f32 = 180.;
const SIDEBAR_MAX_WIDTH: f32 = 600.;
const ROW_HEIGHT: f32 = 26.;
/// Sidebar tree geometry: left padding, indent per level, icon width.
const TREE_PAD: f32 = 10.;
const TREE_INDENT: f32 = 18.;
const TREE_ICON: f32 = 14.;
/// Rows of a list with a picture (bookmarks, boards).
const PICTURE_ROW_HEIGHT: f32 = 46.;
/// Rows and headings of a list with a line each (history, snippets).
const LINE_ROW_HEIGHT: f32 = 28.;
/// Characters of a query shown when hovering its row.
const TOOLTIP_SQL: usize = 400;
const HISTORY_LIMIT: usize = 300;
/// Rows shown when a table is opened.
const OPEN_ROWS: usize = 100;
/// Successful runs after which the toolbar suggests bookmarking a query.
const BOOKMARK_HINT_RUNS: u32 = 3;
/// local.db setting: the user id connected last, reopened at startup.
const SIDEBAR_WIDTH_SETTING: &str = "sidebar_width";
const RIGHT_SIDEBAR_WIDTH_SETTING: &str = "right_sidebar_width";

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub struct Workspace {
    engine: EngineHandle,
    /// Saved databases, local.db and metrics.db.
    data: Data,
    /// What is known about the databases (schema per user, usage per database):
    /// the one pool completion, the schema tree, results and the assistant read.
    knowledge: Knowledge,
    /// The sidebars left and right of the content, and their panels' state.
    left: Sidebar,
    right: Sidebar,
    panels: Panels,
    /// Sidebar/content splits: the left sidebar is the first panel of `left_split`,
    /// the right one the last of `right_split` (inside it).
    left_split: Entity<ResizableState>,
    right_split: Entity<ResizableState>,
    /// Each query tab's value viewer (made when first needed).
    values: HashMap<TabId, tab_values::TabValues>,
    /// The viewer's width, the same in every tab.
    value_split: tab_values::ValueSplit,
    /// The viewer popped out into its own window, if it is.
    value_window: Option<value_window::ValueWindow>,
    /// The tabs' connections by user id; tabs point to the same entities.
    conns: HashMap<String, Entity<Connection>>,
    /// Every open connection and what it is for (tabs, scheduled runs, files).
    connections: Connections,
    /// Selected database and user; the sidebar shows this connection.
    active_db: Option<String>,
    active_user: Option<String>,
    /// The main area's tabs.
    tabs: Tabs,
    /// Where the engine's answers to queries and checks go.
    router: QueryRouter,
    /// Pending returns to read-only mode (`safety.relock_after`) by database user
    /// name; replaced to restart the wait, dropped to cancel it.
    relock: HashMap<String, Task<()>>,
    /// Scheduled bookmark runs on hidden connections.
    monitor: Monitor,
    /// The check of what the AI's database user may do (see `check_ai_user`), and a
    /// counter that restarts the title bar's warning pulse for each new result.
    ai_check: Task<()>,
    ai_warning_pulse: u64,
    /// Why the AI has no connection to a database, by database id: shown in the
    /// title bar until it connects (it never connects as anyone else instead).
    ai_problems: HashMap<String, String>,
    /// The databases offered to AI tools (the assistant, MCP clients).
    ai: ai::Ai,
    /// The providers with an API key in the Keychain; `None` until read.
    ai_keys: Option<std::collections::HashSet<tangul_ai::llm::ProviderKind>>,
    /// The MCP server, while `mcp.enabled` is set.
    mcp: mcp::Mcp,
    /// A newer release of tangul, while `updates.check` is set.
    updates: update::Updates,
    /// The assistant's chat: where its tool calls go.
    assistant: assistant::Assistant,
    /// The board the assistant was last asked for a tile from, and the question:
    /// "Add to board" on its answer goes there.
    board_asked: Option<(String, String)>,
    /// The tab drawn last, to tell a board tab when it is shown again.
    shown_tab: Option<EntityId>,
    /// The editor's quick looks at column values.
    quick_looks: quick_values::QuickLooks,
    /// What each database's server has for the performance boards.
    perf_checks: perf_boards::PerfChecks,
    /// The other databases' tabs, and saving the pinned ones.
    db_tabs: database_tabs::DatabaseTabs,
    /// A tab's title being edited in the tab bar.
    renaming: Option<tabs::Renaming>,
    tab_strip: tabs::TabStrip,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
    _pump: Task<()>,
}

impl Workspace {
    pub fn new(
        engine: EngineHandle,
        events: async_channel::Receiver<Event>,
        data: Data,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Engine → UI: drain everything that is queued per wake-up so a stream of row
        // batches results in one re-render, not one per batch.
        let pump = cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = events.recv().await {
                let mut batch = vec![first];
                while let Ok(ev) = events.try_recv() {
                    batch.push(ev);
                }
                let alive = this.update_in(cx, |this, window, cx| {
                    for ev in batch {
                        this.on_engine_event(ev, window, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        if let Err(e) = data.local.fill_missing_fingerprints(fingerprint) {
            eprintln!("could not fingerprint bookmarks: {e:#}");
        }
        data.metrics
            .prune(&settings::current(cx).monitoring, now_ms());
        let monitor_tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(monitor::TICK).await;
                if this.update(cx, |ws, cx| ws.monitor_tick(cx)).is_err() {
                    break;
                }
            }
        });
        let history_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search history"));
        let search_sub = cx.subscribe(
            &history_search,
            |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.refresh_history(cx);
                }
            },
        );
        let bookmark_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search bookmarks"));
        let schema_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let redraw = |this: &mut Self, _, ev: &InputEvent, cx: &mut Context<Self>| {
            if matches!(ev, InputEvent::Change) {
                this.panels.schema.revealed = None;
                cx.notify();
            }
        };
        let snippet_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search snippets"));
        let bookmark_sub = cx.subscribe(&bookmark_search, redraw);
        let snippet_sub = cx.subscribe(&snippet_search, redraw);
        let schema_sub = cx.subscribe(&schema_search, redraw);
        let left = Sidebar::new(Panel::LEFT, true, SIDEBAR_WIDTH_SETTING, &data.local);
        let right = Sidebar::new(
            Panel::RIGHT,
            false,
            RIGHT_SIDEBAR_WIDTH_SETTING,
            &data.local,
        );
        let settings_sub = cx.observe_global::<settings::Current>(|this: &mut Self, cx| {
            this.sync_ai_access(cx);
            this.sync_mcp(cx);
            this.sync_assistant(cx);
            this.sync_updates(cx);
        });
        // "auto": the theme follows the system's appearance as it changes.
        let appearance_sub = cx.observe_window_appearance(window, |_, window, cx| {
            crate::theme::apply(Some(window), cx)
        });
        // Entering or leaving fullscreen resizes the window: the title bar's inset for
        // the traffic lights changes with it.
        let bounds_sub = cx.observe_window_bounds(window, |_, _, cx| cx.notify());
        let assistant = cx.new(|cx| crate::assistant::ChatPanel::new(window, cx));
        let assistant_sub = cx.subscribe_in(&assistant, window, Self::on_chat_event);
        // The popped-out viewer goes with the workspace.
        let release_sub = cx.on_release(|this: &mut Self, cx| {
            if let Some(popped) = this.value_window.take() {
                let _ = popped
                    .handle
                    .update(cx, |_, window, _| window.remove_window());
            }
        });
        let value_split = tab_values::ValueSplit::new(&data.local, cx);
        let mut this = Self {
            engine,
            data,
            knowledge: Knowledge::default(),
            left,
            right,
            panels: Panels {
                assistant,
                schema: SchemaTree::new(schema_search),
                bookmark_search,
                snippet_search,
                history: HistoryList {
                    search: history_search,
                    sources: Vec::new(),
                    entries: Vec::new(),
                },
                boards_archived: false,
            },
            left_split: cx.new(|_| ResizableState::default()),
            right_split: cx.new(|_| ResizableState::default()),
            values: HashMap::new(),
            value_split,
            value_window: None,
            conns: HashMap::new(),
            connections: Connections::default(),
            active_db: None,
            active_user: None,
            tabs: Tabs::default(),
            router: QueryRouter::default(),
            relock: HashMap::new(),
            monitor: Monitor::new(monitor_tick),
            ai_check: Task::ready(()),
            ai_warning_pulse: 0,
            ai_problems: HashMap::new(),
            ai: ai::Ai::default(),
            ai_keys: None,
            mcp: mcp::Mcp::default(),
            updates: update::Updates::default(),
            assistant: assistant::Assistant::default(),
            board_asked: None,
            shown_tab: None,
            quick_looks: quick_values::QuickLooks::start(cx),
            perf_checks: perf_boards::PerfChecks::default(),
            db_tabs: database_tabs::DatabaseTabs::default(),
            renaming: None,
            tab_strip: tabs::TabStrip::default(),
            focus_handle: cx.focus_handle(),
            _subscriptions: vec![
                search_sub,
                bookmark_sub,
                snippet_sub,
                schema_sub,
                settings_sub,
                appearance_sub,
                bounds_sub,
                assistant_sub,
                release_sub,
            ],
            _pump: pump,
        };
        this.reload_snippets();
        // Reopen the connection used last (else the first one) right away.
        let last = this.data.local.setting(tangul_data::local::LAST_USER);
        let start = last
            .as_deref()
            .and_then(|id| this.find_user(id))
            .map(|(db, u)| (db.id.clone(), Some(u.id.clone())))
            .or_else(|| {
                let db = this.data.profiles.databases.first()?;
                Some((db.id.clone(), db.users.first().map(|u| u.id.clone())))
            });
        if let Some((db_id, user_id)) = start {
            this.active_db = Some(db_id);
            if let Some(user_id) = user_id {
                this.connect(&user_id, cx);
                this.active_user = Some(user_id);
            }
            this.database_shown(None, window, cx);
            this.refresh_history(cx);
            this.check_ai_user(cx);
        }
        // Pinned tabs as they are when the app quits (edits are saved after a pause).
        let quit = cx.on_app_quit(|ws: &mut Self, cx| {
            ws.save_pinned_tabs(cx);
            async {}
        });
        this._subscriptions.push(quit);
        this.sync_ai_access(cx);
        this.sync_mcp(cx);
        this.sync_assistant(cx);
        Self::tidy_after_update(cx);
        this.sync_updates(cx);
        // Starts on the empty state; keys like ⌘T need a focused element.
        window.focus(&this.focus_handle, cx);
        this
    }

    /// Ids are unique for the whole app run, not per window, so a reopened window
    /// never collides with sessions or queries of a closed one.
    fn next_id(&mut self) -> u64 {
        crate::next_id()
    }

    /// How the active database reads SQL.
    fn active_lexing(&self) -> Lexing {
        self.active_database()
            .map(|db| dialect_for(db.driver).lexing())
            .unwrap_or_default()
    }

    fn active_database(&self) -> Option<&Database> {
        self.data.profiles.database(self.active_db.as_deref()?)
    }

    /// What the active database calls the level above tables.
    fn namespace(&self) -> Namespace {
        self.active_database()
            .map_or(Namespace::Schema, |db| dialect_for(db.driver).namespace())
    }

    fn active_conn<'a>(&self, cx: &'a App) -> Option<&'a Connection> {
        Some(self.conns.get(self.active_user.as_deref()?)?.read(cx))
    }

    fn find_user(&self, user_id: &str) -> Option<(&Database, &DbUser)> {
        self.data.profiles.user(user_id)
    }

    /// The connection of a user, if it is connected (or connecting).
    fn tab_conn(&self, user_id: &str) -> Option<Entity<Connection>> {
        self.conns.get(user_id).cloned()
    }
}

impl Drop for Workspace {
    /// The window closed: close its connections (the app itself keeps running).
    fn drop(&mut self) {
        for user_id in self.conns.keys() {
            if let Some(conn) = self.connections.get(Purpose::Tab, user_id) {
                self.engine.send(Command::Disconnect { conn });
            }
        }
    }
}

impl Workspace {
    /// `content` with the open sidebars beside it, each resizable. The right split
    /// sits inside the left one, so each keeps its width when the other opens or closes.
    fn render_sidebars(&mut self, content: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let sidebar = |this: &mut Self, side: Side, cx: &mut Context<Self>| {
            resizable_panel()
                .size(px(this.sidebar(side).width))
                .size_range(px(SIDEBAR_MIN_WIDTH)..px(SIDEBAR_MAX_WIDTH))
                .flex_none()
                .child(this.render_sidebar(side, cx))
        };
        let on_resize = |side: Side, cx: &mut Context<Self>| {
            let this = cx.entity().downgrade();
            move |state: &Entity<ResizableState>, _: &mut Window, cx: &mut App| {
                let sizes = state.read(cx).sizes();
                let width = match side {
                    Side::Left => sizes.first(),
                    Side::Right => sizes.last(),
                };
                if let Some(width) = width.copied() {
                    let _ = this.update(cx, |ws, _| ws.save_sidebar_width(side, width.as_f32()));
                }
            }
        };
        let inner = if self.right.open {
            h_resizable("right-split")
                .with_state(&self.right_split)
                .on_resize(on_resize(Side::Right, cx))
                .child(resizable_panel().child(content))
                .child(sidebar(self, Side::Right, cx))
                .into_any_element()
        } else {
            content
        };
        if self.left.open {
            h_resizable("layout")
                .with_state(&self.left_split)
                .on_resize(on_resize(Side::Left, cx))
                .child(sidebar(self, Side::Left, cx))
                .child(resizable_panel().child(inner))
                .into_any_element()
        } else {
            inner
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.tabs.active().map(TabItem::view);
        let shown = active.as_ref().map(AnyView::entity_id);
        // The popped-out viewer shows the active tab's.
        let active_query = self.tabs.active_query().map(|t| t.read(cx).id);
        if self
            .value_window
            .as_ref()
            .is_some_and(|v| v.tab != active_query)
        {
            cx.defer_in(window, |this, window, cx| {
                this.follow_active_tab(window, cx)
            });
        }
        if shown != self.shown_tab {
            self.shown_tab = shown;
            if let Some(board) = self.tabs.active().and_then(TabItem::board).cloned() {
                cx.defer(move |cx| board.update(cx, |b, cx| b.shown(cx)));
            }
        }
        v_flex()
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            // Counts the frames drawn (`crate::perf`, while recording).
            .child(
                canvas(|_, _, _| crate::perf::frame(), |_, _, _, _| {})
                    .absolute()
                    .size_0(),
            )
            // Any input postpones scheduled bookmark runs until it's quiet again.
            .capture_key_down(cx.listener(|this, _, _, _| this.monitor.touch()))
            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.monitor.touch()))
            .on_mouse_move(cx.listener(|this, _, _, _| this.monitor.touch()))
            .on_scroll(cx.listener(|this, _, _, _| this.monitor.touch()))
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(|this, _: &NewDatabase, window, cx| {
                this.open_form(FormMode::NewDatabase, None, None, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &OpenSqliteFile, window, cx| this.choose_file(window, cx)),
            )
            .on_action(cx.listener(Self::close_active_tab))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::toggle_right_sidebar))
            .on_action(cx.listener(Self::close_value_viewer))
            .on_action(cx.listener(Self::open_palette))
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.open_dropped(paths, window, cx)
            }))
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                TitleBar::new()
                    // macOS hides the traffic lights in fullscreen: no inset for them.
                    .when(cfg!(target_os = "macos") && window.is_fullscreen(), |bar| {
                        bar.pl_0()
                    })
                    .child(self.render_title_bar(cx)),
            )
            .child({
                let content = v_flex()
                    .size_full()
                    .min_w_0()
                    // No tab bar without tabs: the empty state fills the area.
                    .when(!self.tabs.is_empty(), |this| {
                        this.child(self.render_tabs(window, cx))
                    })
                    .child(match active {
                        Some(tab) => {
                            let tab = self.render_tab_with_values(tab.into_any_element(), cx);
                            div().flex_1().min_h_0().child(tab).into_any_element()
                        }
                        None => self.render_empty_state(cx),
                    });
                let body = self.render_sidebars(content.into_any_element(), cx);
                div().flex_1().min_h_0().child(body)
            })
            .child(self.render_status_bar(cx))
    }
}
