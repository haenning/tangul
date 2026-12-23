//! UI tests: the real workspace in a headless window, driven by clicks and keys
//! through gpui-kit's test harness (`test-support`). No databases and nothing on
//! disk (`Data::in_memory`).
//!
//! Imports are listed one by one: `use gpui_kit::*` would bring GPUI's `test`
//! attribute along and shadow the built-in `#[test]`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::{Root, Theme, ThemeMode};
use gpui_kit::test::{TestAppContextExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, Entity, Modifiers, MouseButton,
    MouseDownEvent, MouseUpEvent, TestAppContext, Window, WindowHandle, px, size,
};
use tangul_core::{ColumnInfo, QueryId, RowBatch};
use tangul_data::Data;
use tangul_engine::{ExecEvent, QueryEvent};

use super::{Panel, ValuePanel, Workspace};
use crate::query_tab::QueryTab;

/// Opens the workspace with the app's theme and key bindings.
fn open(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<Workspace>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        // Animations run on the real clock, not the test's: a dialog sliding in
        // moves its buttons between the frames of one click, which then misses on
        // a slow machine (CI). Without motion every animation shows its end.
        cx.set_reduce_motion(true);
        crate::syntax::init();
        Theme::change(ThemeMode::Dark, None, cx);
        crate::settings::init_defaults(cx);
        crate::bind_keys(cx);
    });
    let (engine, events) = tangul_engine::detached();
    let workspace = Rc::new(RefCell::new(None));
    let handle = cx.open_window(size(px(1280.), px(800.)), {
        let workspace = workspace.clone();
        move |window, cx| {
            let view = cx.new(|cx| Workspace::new(engine, events, Data::in_memory(), window, cx));
            *workspace.borrow_mut() = Some(view.clone());
            Root::new(view, window, cx)
        }
    });
    let workspace = workspace.borrow_mut().take().expect("workspace opened");
    (handle, workspace)
}

/// Whether the sidebars show `panel`. (Buttons don't report their selected state to
/// the harness, so this asks the workspace.)
fn shows(workspace: &Entity<Workspace>, panel: Panel, cx: &App) -> bool {
    let ws = workspace.read(cx);
    ws.left.shows(panel) || ws.right.shows(panel)
}

/// The status bar button of `panel`.
fn button(panel: Panel) -> (&'static str, usize) {
    ("panel", panel as usize)
}

const LEFT: (&str, usize) = ("sidebar", 0);
const RIGHT: (&str, usize) = ("sidebar", 1);

#[gpui_kit::test]
fn starts_with_the_schema_panel_on_the_left(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(LEFT).visible());
        assert!(shows(&workspace, Panel::Schema, cx));
        assert!(!shows(&workspace, Panel::History, cx));
        // Nothing lives on the right yet: no sidebar, no buttons.
        assert!(window.try_find(RIGHT).is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn panel_buttons_switch_and_hide_the_sidebar(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(button(Panel::History), cx);
        assert!(shows(&workspace, Panel::History, cx));
        assert!(!shows(&workspace, Panel::Schema, cx));
        assert!(window.find(LEFT).visible());

        // The shown panel's button hides the sidebar …
        window.click(button(Panel::History), cx);
        assert!(window.try_find(LEFT).is_none());
        assert!(!shows(&workspace, Panel::History, cx));

        // … and another one brings it back on that panel.
        window.click(button(Panel::Bookmarks), cx);
        assert!(window.find(LEFT).visible());
        assert!(shows(&workspace, Panel::Bookmarks, cx));
    })
    .unwrap();
}

#[gpui_kit::test]
fn cmd_b_toggles_the_left_sidebar_and_keeps_its_panel(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(button(Panel::Bookmarks), cx);
        window.press("secondary-b", cx);
        assert!(window.try_find(LEFT).is_none());
        window.press("secondary-b", cx);
        assert!(window.find(LEFT).visible());
        assert!(shows(&workspace, Panel::Bookmarks, cx));
    })
    .unwrap();
}

/// Opens a query tab showing a finished result with columns `id` and `doc`.
fn tab_with_rows(
    handle: WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    rows: &[[Option<&str>; 2]],
    cx: &mut TestAppContext,
) -> Entity<QueryTab> {
    tab_with_result(handle, workspace, rows, false, cx)
}

/// Like [`tab_with_rows`]; `truncated`: the engine stopped at its row limit.
fn tab_with_result(
    handle: WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    rows: &[[Option<&str>; 2]],
    truncated: bool,
    cx: &mut TestAppContext,
) -> Entity<QueryTab> {
    cx.update_window(handle.into(), |_, window, cx| {
        let tab = workspace.update(cx, |ws, cx| ws.add_tab("select id, doc from t", window, cx));
        tab.update(cx, |t, cx| {
            t.started(QueryId(1), "select id, doc from t", cx);
            let col = |n: &str| ColumnInfo { name: n.into() };
            t.on_query_event(
                QueryEvent::Exec(ExecEvent::ResultStart(vec![col("id"), col("doc")])),
                cx,
            );
            let mut batch = RowBatch::with_capacity(rows.len() * 2);
            for row in rows {
                for cell in row {
                    batch.push_cell(*cell);
                }
                batch.finish_row();
            }
            t.on_query_event(QueryEvent::Exec(ExecEvent::Rows(batch)), cx);
            if truncated {
                t.on_query_event(QueryEvent::Exec(ExecEvent::Truncated), cx);
            }
            t.on_query_event(
                QueryEvent::Finished {
                    elapsed: Default::default(),
                    error: None,
                    error_position: None,
                    in_transaction: false,
                    cancelled: false,
                },
                cx,
            );
        });
        window.render_frame(cx);
        tab
    })
    .unwrap()
}

/// A click on cell `col` of row `row` (from 0), with `modifiers` held.
fn click_cell(window: &mut Window, row: usize, col: usize, modifiers: Modifiers, cx: &mut App) {
    window.render_frame(cx);
    let position = window
        .within(("row", row))
        .find(("cell", col))
        .bounds()
        .center();
    window.dispatch_event(
        gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        gpui_kit::PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
    window.render_frame(cx);
}

/// The active tab's value viewer.
fn values<'a>(workspace: &Entity<Workspace>, cx: &'a App) -> Option<&'a ValuePanel> {
    let values = workspace.read(cx).active_values(cx)?;
    Some(values.panel.read(cx))
}

fn value_a(workspace: &Entity<Workspace>, cx: &App) -> Option<Option<String>> {
    values(workspace, cx)?.a().map(|p| p.cell.value.clone())
}

fn changes(workspace: &Entity<Workspace>, cx: &App) -> usize {
    values(workspace, cx).map_or(0, ValuePanel::changes)
}

fn value_b(workspace: &Entity<Workspace>, cx: &App) -> Option<Option<String>> {
    values(workspace, cx)?.b().map(|p| p.cell.value.clone())
}

/// The active tab's viewer has the focus.
fn viewer_focused(workspace: &Entity<Workspace>, window: &Window, cx: &App) -> bool {
    let values = workspace.read(cx).active_values(cx);
    values.is_some_and(|v| v.focus.contains_focused(window, cx))
}

#[gpui_kit::test]
fn the_value_viewer_button_opens_the_tabs_empty_viewer(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    // Without a query tab there is nothing to show.
    step(handle, cx, |window, cx| {
        window.click("value-viewer-button", cx)
    });
    step(handle, cx, |window, _| {
        assert!(window.try_find(VIEWER).is_none())
    });
    let tab = step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.add_tab("", window, cx))
    });
    let id = cx.update(|cx| tab.read(cx).id.0 as usize);
    step(handle, cx, |window, cx| {
        window.click("value-viewer-button", cx)
    });
    step(handle, cx, |window, cx| {
        assert!(window.find(VIEWER).visible());
        assert!(window.find("value-empty").visible());
        // Below the tab bar, beside the tab: no sidebar opens for it.
        let title = window.find(("tab-menu", id)).bounds();
        assert!(window.find(VIEWER).bounds().top() >= title.bottom());
        assert!(window.try_find(RIGHT).is_none());
        assert!(viewer_open(&workspace, cx));
        // The button hides it again.
        window.click("value-viewer-button", cx);
    });
    step(handle, cx, |window, _| {
        assert!(window.try_find(VIEWER).is_none());
        assert!(window.find(LEFT).visible());
    });
}

#[gpui_kit::test]
fn each_tab_keeps_its_own_value_viewer(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let rows = [[Some("1"), Some("one")], [Some("2"), Some("two")]];
    let a = tab_with_rows(handle, &workspace, &rows, cx);
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    // Tab A compares two values.
    step(handle, cx, |window, cx| double_click_cell(window, 0, 1, cx));
    step(handle, cx, |window, cx| click_cell(window, 1, 1, alt, cx));
    step(handle, cx, |window, _| {
        assert!(window.find(VIEWER).visible())
    });
    // A new tab B shows no viewer …
    let b = step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.add_tab("", window, cx))
    });
    step(handle, cx, |window, cx| {
        assert!(window.try_find(VIEWER).is_none());
        assert!(!viewer_open(&workspace, cx));
        assert_eq!(value_a(&workspace, cx), None);
        // … and A is back with tab A, exactly as it was.
        let ix = workspace.read(cx).tab_index(a.read(cx).id, cx).unwrap();
        workspace.update(cx, |ws, _| ws.tabs.set_active(ix));
    });
    step(handle, cx, |window, cx| {
        assert!(window.find(VIEWER).visible());
        assert_eq!(value_a(&workspace, cx), Some(Some("one".into())));
        assert_eq!(value_b(&workspace, cx), Some(Some("two".into())));
    });
    // Closing a tab drops its viewer.
    step(handle, cx, |window, cx| {
        let id = a.read(cx).id;
        workspace.update(cx, |ws, cx| ws.close_tab_by_id(id, window, cx));
        assert!(!workspace.read(cx).values.contains_key(&id));
        let _ = b;
    });
}

/// Runs `step` in the window, then lets the effects it queued (events between
/// entities, deferred updates) run before the next step.
fn step<R>(
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
    step: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    let out = cx
        .update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            step(window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    out
}

/// Double-clicks cell `col` of row `row` (from 0).
fn double_click_cell(window: &mut Window, row: usize, col: usize, cx: &mut App) {
    window.render_frame(cx);
    window.within(("row", row)).double_click(("cell", col), cx);
    window.render_frame(cx);
}

fn viewer_open(workspace: &Entity<Workspace>, cx: &App) -> bool {
    workspace.read(cx).value_viewer_open(cx)
}

/// The value viewer, below the tab bar.
const VIEWER: &str = "value-viewer";

#[gpui_kit::test]
fn a_click_selects_and_a_double_click_inspects(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let rows = [
        [Some("1"), Some("one")],
        [Some("2"), Some("two")],
        [Some("3"), Some("three")],
    ];
    tab_with_rows(handle, &workspace, &rows, cx);
    step(handle, cx, |window, cx| double_click_cell(window, 0, 1, cx));
    step(handle, cx, |window, cx| {
        // A double click opens the viewer on the cell …
        assert!(viewer_open(&workspace, cx));
        assert_eq!(value_a(&workspace, cx), Some(Some("one".into())));
        click_cell(window, 1, 1, Modifiers::default(), cx);
    });
    step(handle, cx, |window, cx| {
        // … a click only selects …
        assert_eq!(value_a(&workspace, cx), Some(Some("one".into())));
        // … and so do the arrow keys.
        window.press("down", cx);
    });
    step(handle, cx, |window, cx| {
        assert_eq!(value_a(&workspace, cx), Some(Some("one".into())));
        // Space closes the open viewer, whatever is selected …
        window.press("space", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(!viewer_open(&workspace, cx));
        assert_eq!(value_a(&workspace, cx), Some(Some("one".into())));
        // … and opens it on the selected cell.
        window.press("space", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(viewer_open(&workspace, cx));
        assert_eq!(value_a(&workspace, cx), Some(Some("three".into())));
        double_click_cell(window, 1, 1, cx);
    });
    step(handle, cx, |_, cx| {
        assert_eq!(value_a(&workspace, cx), Some(Some("two".into())))
    });
}

#[gpui_kit::test]
fn space_opens_and_closes_the_viewer(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let doc = r#"{"b": 1, "a": [1, 2]}"#;
    tab_with_rows(
        handle,
        &workspace,
        &[[Some("1"), Some(doc)], [Some("2"), None]],
        cx,
    );
    step(handle, cx, |window, cx| {
        click_cell(window, 0, 1, Modifiers::default(), cx)
    });
    step(handle, cx, |window, cx| {
        // A click neither picks A nor opens the viewer …
        assert_eq!(value_a(&workspace, cx), None);
        assert!(window.try_find(VIEWER).is_none());
        // … Space does both.
        window.press("space", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(window.find(VIEWER).visible());
        // In the tab, not a sidebar.
        assert!(window.try_find(RIGHT).is_none());
        assert!(window.find("value-panel").visible());
        assert!(window.find("value-viewer-header").visible());
        assert_eq!(value_a(&workspace, cx), Some(Some(doc.to_string())));
        // With only A, the B row says how to pick one.
        assert!(window.find("value-b-hint").visible());
        // Space again closes it (like Quick Look), and opens it again.
        window.press("space", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(!viewer_open(&workspace, cx));
        window.press("space", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(viewer_open(&workspace, cx));
        // In the viewer's text too, where the editor would take Space as text.
        window.click("value-panel", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(viewer_focused(&workspace, window, cx));
        window.press("space", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(!viewer_open(&workspace, cx));
        // The focus is back in the grid.
        window.press("space", cx);
    });
    step(handle, cx, |_, cx| assert!(viewer_open(&workspace, cx)));
}

#[gpui_kit::test]
fn the_x_and_esc_close_the_viewer(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    tab_with_rows(handle, &workspace, &[[Some("1"), Some("one")]], cx);
    step(handle, cx, |window, cx| double_click_cell(window, 0, 1, cx));
    step(handle, cx, |window, cx| {
        assert!(viewer_open(&workspace, cx));
        window.click("close-value-viewer", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(!viewer_open(&workspace, cx));
        // Esc in the grid.
        double_click_cell(window, 0, 1, cx);
    });
    step(handle, cx, |window, cx| {
        assert!(viewer_open(&workspace, cx));
        window.press("escape", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(!viewer_open(&workspace, cx));
        // Esc in the viewer.
        window.press("space", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(viewer_open(&workspace, cx));
        window.click("value-viewer-header", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(viewer_focused(&workspace, window, cx));
        window.press("escape", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(!viewer_open(&workspace, cx));
        // The focus is back in the grid: Space opens the viewer again.
        window.press("space", cx);
    });
    step(handle, cx, |_, cx| assert!(viewer_open(&workspace, cx)));
}

#[gpui_kit::test]
fn esc_closes_a_filter_popover_before_the_viewer(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    tab_with_rows(handle, &workspace, &[[Some("1"), Some("one")]], cx);
    step(handle, cx, |window, cx| double_click_cell(window, 0, 1, cx));
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 1usize), cx)
    });
    step(handle, cx, |window, cx| {
        window.click(("col-filter-button", 1usize), cx)
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("filter-apply").visible());
        window.press("escape", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(window.try_find("filter-apply").is_none());
        assert!(viewer_open(&workspace, cx));
    });
}

/// The system the tests run on, for parsing keys typed at run time.
fn os() -> gpui_kit::OperatingSystem {
    if cfg!(target_os = "macos") {
        gpui_kit::OperatingSystem::Mac
    } else if cfg!(target_os = "windows") {
        gpui_kit::OperatingSystem::Windows
    } else {
        gpui_kit::OperatingSystem::Linux
    }
}

/// Types `text` as the keyboard sends it: a space is the key `space` with its text,
/// so key bindings for Space see it.
fn type_keys(window: &mut Window, text: &str, cx: &mut App) {
    for c in text.chars() {
        let text = c.to_string();
        let mut key =
            gpui_kit::Keystroke::parse_with_os(if c == ' ' { "space" } else { &text }, os())
                .expect("a key");
        key.key_char = Some(text);
        window.dispatch_keystroke(key, cx);
        window.refresh();
    }
}

#[gpui_kit::test]
fn space_in_a_column_filter_is_text(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &[[Some("1"), Some("one")]], cx);
    let inputs = |cx: &mut App| tab.read(cx).results().read(cx).filter_inputs(cx);
    step(handle, cx, |window, cx| double_click_cell(window, 0, 1, cx));
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 1usize), cx)
    });
    step(handle, cx, |window, cx| {
        window.click(("col-filter-button", 1usize), cx)
    });
    // The value field has focus.
    step(handle, cx, |window, cx| type_keys(window, "a b", cx));
    step(handle, cx, |_, cx| {
        assert_eq!(inputs(cx).0, "a b");
        assert!(viewer_open(&workspace, cx), "the viewer stays open");
    });
    // The upper end of a range (the id column holds numbers).
    step(handle, cx, |window, cx| window.press("escape", cx));
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 0usize), cx)
    });
    step(handle, cx, |window, cx| {
        window.click(("col-filter-button", 0usize), cx)
    });
    step(handle, cx, |window, cx| window.click("op-Between", cx));
    step(handle, cx, |window, cx| window.click("filter-to", cx));
    step(handle, cx, |window, cx| type_keys(window, "a b", cx));
    step(handle, cx, |_, cx| {
        assert_eq!(inputs(cx).1, "a b");
        assert!(viewer_open(&workspace, cx), "the viewer stays open");
    });
    // The editor of a new tab, too.
    let editor = step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.add_tab("", window, cx))
    });
    step(handle, cx, |window, cx| type_keys(window, "a b", cx));
    step(handle, cx, |_, cx| {
        assert_eq!(editor.read(cx).sql(cx), "a b")
    });
}

/// The popped-out viewer's window, and what it shows: A and B.
type Shown = (Option<Option<String>>, Option<Option<String>>);

fn popped(workspace: &Entity<Workspace>, cx: &App) -> Option<(AnyWindowHandle, Shown)> {
    let popped = workspace.read(cx).value_window.as_ref()?;
    let panel = popped.panel.read(cx);
    let value = |p: Option<&super::Picked>| p.map(|p| p.cell.value.clone());
    Some((popped.handle.into(), (value(panel.a()), value(panel.b()))))
}

#[gpui_kit::test]
fn the_value_viewer_pops_out_follows_the_tabs_and_comes_back(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let rows = [[Some("1"), Some("one")], [Some("2"), Some("two")]];
    let a = tab_with_rows(handle, &workspace, &rows, cx);
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    let some = |v: &str| Some(Some(v.to_string()));
    step(handle, cx, |window, cx| double_click_cell(window, 0, 1, cx));
    step(handle, cx, |window, cx| {
        window.click("pop-out-value-viewer", cx)
    });
    let window_of = |cx: &mut TestAppContext| cx.update(|cx| popped(&workspace, cx).unwrap().0);
    let shown = |cx: &mut TestAppContext| cx.update(|cx| popped(&workspace, cx).unwrap().1);
    // A moved into the window; no tab shows the viewer inline meanwhile.
    assert_eq!(shown(cx), (some("one"), None));
    step(handle, cx, |window, _| {
        assert!(window.try_find(VIEWER).is_none())
    });
    let popout = window_of(cx);
    cx.update_window(popout, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("value-window-header").visible());
        assert!(window.find("minify-value-window").visible());
    })
    .unwrap();
    // It follows the grid: B lands in the window.
    step(handle, cx, |window, cx| click_cell(window, 1, 1, alt, cx));
    assert_eq!(shown(cx), (some("one"), some("two")));
    // And the tabs: a new tab has nothing to show, tab A has its values back.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.add_tab("", window, cx));
    });
    step(handle, cx, |_, _| {});
    assert_eq!(shown(cx), (None, None));
    step(handle, cx, |_, cx| {
        let ix = workspace.read(cx).tab_index(a.read(cx).id, cx).unwrap();
        workspace.update(cx, |ws, _| ws.tabs.set_active(ix));
    });
    step(handle, cx, |_, _| {});
    assert_eq!(shown(cx), (some("one"), some("two")));
    // The status bar button raises the window: no viewer opens in the tab.
    step(handle, cx, |window, cx| {
        window.click("value-viewer-button", cx)
    });
    step(handle, cx, |window, cx| {
        assert!(window.try_find(VIEWER).is_none());
        assert!(popped(&workspace, cx).is_some());
    });
    // Minify closes the window and hands the viewer back to the tab, as it was.
    cx.update_window(popout, |_, window, cx| {
        window.render_frame(cx);
        window.click("minify-value-window", cx);
    })
    .unwrap();
    cx.run_until_parked();
    step(handle, cx, |window, cx| {
        assert!(popped(&workspace, cx).is_none());
        assert!(window.find(VIEWER).visible());
        assert_eq!(value_a(&workspace, cx), some("one"));
        assert_eq!(value_b(&workspace, cx), some("two"));
    });
}

#[gpui_kit::test]
fn a_and_b_keep_their_fill_inside_the_mark(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let rows = [[Some("1"), Some("one")], [Some("2"), None]];
    tab_with_rows(handle, &workspace, &rows, cx);
    let (alt, shift) = (
        Modifiers {
            alt: true,
            ..Default::default()
        },
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    step(handle, cx, |window, cx| double_click_cell(window, 0, 1, cx));
    step(handle, cx, |window, cx| click_cell(window, 1, 1, alt, cx));
    // Both inside one mark.
    step(handle, cx, |window, cx| {
        click_cell(window, 0, 1, Modifiers::default(), cx)
    });
    step(handle, cx, |window, cx| click_cell(window, 1, 1, shift, cx));
    step(handle, cx, |window, cx| {
        let row = |r: usize, window: &mut Window| {
            let row = window.within(("row", r));
            (
                row.try_find(("mark-fill", 1usize)).is_some(),
                row.try_find(("inspected-fill", 1usize)).is_some(),
                row.try_find(("compared-fill", 1usize)).is_some(),
            )
        };
        assert_eq!(row(0, window), (true, true, false));
        // B is a NULL: filled too.
        assert_eq!(row(1, window), (true, false, true));
        assert_eq!(value_b(&workspace, cx), Some(None));
    });
}

#[gpui_kit::test]
fn alt_click_compares_and_the_x_stops_it(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let rows = [
        [Some("1"), Some(r#"{"a": 1, "b": 2}"#)],
        [Some("2"), Some(r#"{"b": 2, "a": 1}"#)],
    ];
    tab_with_rows(handle, &workspace, &rows, cx);
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    step(handle, cx, |window, cx| double_click_cell(window, 0, 1, cx));
    step(handle, cx, |window, cx| click_cell(window, 1, 1, alt, cx));
    step(handle, cx, |window, cx| {
        assert_eq!(
            value_b(&workspace, cx),
            Some(rows[1][1].map(str::to_string))
        );
        // ⌥-click keeps A and opens the viewer on the comparison.
        assert_eq!(
            value_a(&workspace, cx),
            Some(rows[0][1].map(str::to_string))
        );
        assert!(window.find(VIEWER).visible());
        assert!(window.find("compare-changes").visible());
        assert!(window.try_find("compare-columns-warning").is_none());
        assert!(window.try_find("value-b-hint").is_none());
        // Same JSON in another key order: identical while key order is ignored …
        assert_eq!(changes(&workspace, cx), 0);
        window.click("compare-normalize", cx);
    });
    step(handle, cx, |window, cx| {
        // … and not when it counts.
        assert!(changes(&workspace, cx) > 0);
        window.click("clear-compared", cx);
    });
    step(handle, cx, |window, cx| {
        assert_eq!(value_b(&workspace, cx), None);
        assert!(window.try_find("compare-changes").is_none());
    });
}

#[gpui_kit::test]
async fn a_long_hover_shows_the_value(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    tab_with_rows(
        handle,
        &workspace,
        &[[Some("1"), None], [Some(""), None]],
        cx,
    );
    // NULL and an empty string have nothing more to show: no card, however long
    // the hover.
    for (row, col) in [(0usize, 1usize), (1, 0)] {
        step(handle, cx, |window, cx| {
            window.within(("row", row)).hover(("cell", col), cx)
        });
        cx.executor().advance_clock(Duration::from_secs(3));
        step(handle, cx, |window, _| {
            assert!(window.try_find("peek-text").is_none())
        });
    }
    // Any value shows its card after the delay.
    step(handle, cx, |window, cx| {
        window.within(("row", 0usize)).hover(("cell", 0usize), cx)
    });
    cx.wait_for(handle.into(), Duration::from_secs(3), |window, _| {
        window.try_find("peek-text").is_some()
    })
    .await;
}

#[gpui_kit::test]
fn comparing_different_columns_warns(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    tab_with_rows(handle, &workspace, &[[Some("1"), Some("one")]], cx);
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    step(handle, cx, |window, cx| double_click_cell(window, 0, 1, cx));
    step(handle, cx, |window, cx| click_cell(window, 0, 0, alt, cx));
    step(handle, cx, |window, _| {
        // Still compared: the user decides.
        assert!(window.find("compare-changes").visible());
        assert!(window.find("compare-columns-warning").visible());
    });
}

// Not tested here: the row menu on right click (the table in cell mode stops the
// click; see `render_td`). gpui-component's context menu keeps each opened menu
// alive through its own subscription, which GPUI's leak check at the end of a
// test reports. Checked once by hand-running such a test: the menu opens with the
// fix and not without it.

#[gpui_kit::test]
fn the_palette_opens_only_once(cx: &mut TestAppContext) {
    let (handle, _) = open(cx);
    step(handle, cx, |window, cx| {
        window.press("secondary-shift-p", cx)
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("palette").visible());
        window.press("secondary-shift-p", cx);
    });
    // `find` fails on two elements with the same id.
    step(handle, cx, |window, _| {
        assert!(window.find("palette").visible())
    });
}

#[gpui_kit::test]
fn the_title_bar_shows_the_ai_user_before_yours(cx: &mut TestAppContext) {
    use tangul_core::{Database, DbUser, DriverKind, TlsMode};
    let (handle, workspace) = open(cx);
    let user = |id: &str| DbUser {
        id: id.into(),
        user: id.into(),
    };
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            ws.data.profiles.databases.push(Database {
                id: "db".into(),
                name: "shop".into(),
                driver: DriverKind::Postgres,
                host: "localhost".into(),
                port: 5432,
                database: "shop".into(),
                tls: TlsMode::Disable,
                users: vec![user("app"), user("reader")],
                ssh: None,
                assistant_user: None,
                ai_values: Default::default(),
                ai_access: Default::default(),
                ai_tools: true,
                editor_values: true,
            });
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            cx.notify();
        })
    });
    step(handle, cx, |window, cx| {
        let ai = window.find("ai-user-switcher").bounds();
        let yours = window.find("user-switcher").bounds();
        assert!(ai.origin.x < yours.origin.x, "the AI's user comes first");
        workspace.update(cx, |ws, cx| {
            ws.set_assistant_user("db", Some("reader".into()), window, cx);
            ws.set_ai_values("db", tangul_core::ValueAccess::Statistics, window, cx);
        });
    });
    step(handle, cx, |_, cx| {
        let db = workspace
            .read(cx)
            .data
            .profiles
            .database("db")
            .cloned()
            .unwrap();
        assert_eq!(db.assistant_user.as_deref(), Some("reader"));
        assert_eq!(db.ai_values, tangul_core::ValueAccess::Statistics);
        // The users stay as they were.
        assert_eq!(db.users.len(), 2);
    });
}

#[gpui_kit::test]
fn an_ai_user_that_may_write_turns_the_robot_red(cx: &mut TestAppContext) {
    use tangul_core::{Database, DbUser, DriverKind, TlsMode};
    let (handle, workspace) = open(cx);
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            ws.data.profiles.databases.push(Database {
                id: "db".into(),
                name: "shop".into(),
                driver: DriverKind::Postgres,
                host: "localhost".into(),
                port: 5432,
                database: "shop".into(),
                tls: TlsMode::Disable,
                users: vec![DbUser {
                    id: "app".into(),
                    user: "app".into(),
                }],
                ssh: None,
                assistant_user: None,
                ai_values: Default::default(),
                ai_access: Default::default(),
                ai_tools: true,
                editor_values: true,
            });
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            cx.notify();
        })
    });
    // Not checked yet: no warning, the note on your own user instead.
    step(handle, cx, |window, cx| {
        assert!(window.try_find("ai-user-warning").is_none());
        assert!(window.find("ai-user-note").visible());
        workspace.update(cx, |ws, cx| ws.set_ai_writable("db", 3, cx));
    });
    // One piece of advice: the red one replaces the note.
    step(handle, cx, |window, _| {
        assert!(window.find("ai-user-warning").visible());
        assert!(window.try_find("ai-user-note").is_none());
    });
    // The menu: the warning as a card on top, sections with an (i).
    step(handle, cx, |window, cx| {
        window.click("ai-user-switcher", cx)
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("menu-alert").visible());
        assert!(window.try_find("info-AI connects as").is_some());
        assert!(window.try_find("info-Column values for the AI").is_some());
        window.press("escape", cx);
    });
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| ws.set_ai_writable("db", 0, cx));
    });
    // Read-only on the server: no advice.
    step(handle, cx, |window, _| {
        assert!(window.try_find("ai-user-warning").is_none());
        assert!(window.try_find("ai-user-note").is_none());
    });
}

/// A database `shop` with the users `app` (yours) and `reader`, the AI's as given.
fn shop_with_ai_user(workspace: &Entity<Workspace>, ai: Option<&str>, cx: &mut App) {
    use tangul_core::{Database, DbUser, DriverKind, TlsMode};
    let user = |id: &str| DbUser {
        id: id.into(),
        user: id.into(),
    };
    workspace.update(cx, |ws, cx| {
        ws.data.profiles.databases.push(Database {
            id: "db".into(),
            name: "shop".into(),
            driver: DriverKind::Postgres,
            host: "localhost".into(),
            port: 5432,
            database: "shop".into(),
            tls: TlsMode::Disable,
            users: vec![user("app"), user("reader")],
            ssh: None,
            assistant_user: ai.map(Into::into),
            ai_values: Default::default(),
            ai_access: Default::default(),
            ai_tools: true,
            editor_values: true,
        });
        ws.active_db = Some("db".into());
        ws.active_user = Some("app".into());
        cx.notify();
    });
}

#[gpui_kit::test]
fn the_ai_on_your_own_user_is_allowed_with_a_note(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    step(handle, cx, |_, cx| shop_with_ai_user(&workspace, None, cx));
    step(handle, cx, |window, cx| {
        assert!(window.find("ai-user-note").visible());
        assert!(window.try_find("ai-user-warning").is_none());
        workspace.update(cx, |ws, cx| {
            ws.set_assistant_user("db", Some("reader".into()), window, cx)
        });
    });
    step(handle, cx, |window, _| {
        assert!(window.try_find("ai-user-note").is_none());
    });
}

#[gpui_kit::test]
fn a_missing_ai_user_is_shown_never_replaced_by_yours(cx: &mut TestAppContext) {
    use tangul_service::connections::Purpose;
    let (handle, workspace) = open(cx);
    step(handle, cx, |_, cx| {
        shop_with_ai_user(&workspace, Some("gone"), cx)
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("ai-user-warning").visible());
        workspace.update(cx, |ws, _| {
            let ws = &mut *ws;
            let connected =
                ws.connections
                    .connect_assistant(&ws.engine, &mut ws.data.profiles, "app");
            assert!(connected.is_err());
            assert_eq!(ws.connections.get(Purpose::Assistant, "app"), None);
        });
    });
}

#[gpui_kit::test]
fn a_failed_ai_connection_is_shown_never_switched(cx: &mut TestAppContext) {
    use tangul_service::connections::Purpose;
    let (handle, workspace) = open(cx);
    step(handle, cx, |_, cx| {
        shop_with_ai_user(&workspace, Some("reader"), cx)
    });
    step(handle, cx, |window, cx| {
        assert!(window.try_find("ai-user-warning").is_none());
        workspace.update(cx, |ws, cx| {
            let conn = ws
                .connections
                .connect_assistant(&ws.engine, &mut ws.data.profiles, "app")
                .unwrap();
            ws.ai_connect_failed(conn, "password authentication failed", window, cx);
            assert_eq!(
                ws.ai_problems.get("db").map(String::as_str),
                Some("The AI could not connect as reader: password authentication failed")
            );
            // Forgotten, and not connected as your user instead.
            assert_eq!(ws.connections.get(Purpose::Assistant, "reader"), None);
            assert_eq!(ws.connections.get(Purpose::Assistant, "app"), None);
        });
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("ai-user-warning").visible());
        // Connected as the AI's user again: nothing to report.
        workspace.update(cx, |ws, cx| {
            let conn = ws
                .connections
                .connect_assistant(&ws.engine, &mut ws.data.profiles, "app")
                .unwrap();
            ws.ai_connected(conn, cx);
        });
    });
    step(handle, cx, |window, _| {
        assert!(window.try_find("ai-user-warning").is_none());
    });
}

#[gpui_kit::test]
fn long_comments_show_three_lines_until_asked(cx: &mut TestAppContext) {
    use crate::ui::TextCard;
    cx.update(|cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
    });
    let card = |cx: &mut TestAppContext, text: String| {
        cx.open_window(size(px(400.), px(300.)), move |window, cx| {
            let view = TextCard::builder(text)(window, cx);
            Root::new(view, window, cx)
        })
    };
    let long = card(cx, "A comment someone wrote a lot into. ".repeat(12));
    step(long, cx, |window, cx| {
        assert!(window.find("text-card").visible());
        window.click("show-all", cx);
    });
    step(long, cx, |window, _| {
        assert!(window.try_find("show-all").is_none())
    });
    let short = card(cx, "Registered customers".into());
    step(short, cx, |window, _| {
        assert!(window.try_find("show-all").is_none())
    });
}

#[gpui_kit::test]
fn the_mcp_server_offers_the_connected_databases(cx: &mut TestAppContext) {
    use tangul_core::{Database, DbUser, DriverKind, TlsMode};
    let (handle, workspace) = open(cx);
    let mcp = |on: bool| {
        let mut s = crate::settings::Settings::default();
        s.mcp.enabled = on;
        // Any free port.
        s.mcp.port = 0;
        s
    };
    step(handle, cx, |window, cx| {
        assert!(window.find("mcp").visible());
        workspace.update(cx, |ws, cx| {
            ws.data.profiles.databases.push(Database {
                id: "db".into(),
                name: "shop".into(),
                driver: DriverKind::Postgres,
                host: "localhost".into(),
                port: 5432,
                database: "shop".into(),
                tls: TlsMode::Disable,
                users: vec![DbUser {
                    id: "app".into(),
                    user: "app".into(),
                }],
                ssh: None,
                assistant_user: None,
                ai_values: Default::default(),
                ai_access: Default::default(),
                ai_tools: true,
                editor_values: true,
            });
            ws.connect("app", cx);
            assert_eq!(ws.mcp_url(), None);
        });
        crate::settings::set_for_test(mcp(true), cx);
    });
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, _| {
            let url = ws.mcp_url().expect("running");
            assert!(url.starts_with("http://127.0.0.1:") && url.ends_with("/mcp"));
            // For Claude Code in every project, and for Claude Desktop.
            let command = ws.mcp_command().unwrap();
            assert!(
                command.starts_with(&format!(
                    "claude mcp add --scope user --transport http tangul {url} --header \"Authorization: Bearer "
                ))
            );
            let desktop: serde_json::Value =
                serde_json::from_str(&ws.mcp_desktop_config().unwrap()).unwrap();
            assert_eq!(desktop["tangul"]["command"], "npx");
            assert_eq!(desktop["tangul"]["args"][2], url.as_str());
            assert!(
                desktop["tangul"]["env"]["TANGUL_AUTH"]
                    .as_str()
                    .unwrap()
                    .starts_with("Bearer ")
            );
            assert_eq!(ws.ai_offered(), ["shop"]);
        });
    });
    // Bookmarks are offered as they are saved and deleted, passwords redacted.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            let bookmarks = |ws: &Workspace| ws.ai_offered_bookmarks();
            assert!(bookmarks(ws).is_empty());
            ws.save_bookmark(
                tangul_data::local::Bookmark {
                    id: "b1".into(),
                    name: "Reader".into(),
                    sql: "CREATE ROLE r LOGIN PASSWORD 'hunter2'".into(),
                    database_id: Some("db".into()),
                    ..Default::default()
                },
                window,
                cx,
            );
            assert_eq!(
                bookmarks(ws),
                [tangul_ai::SharedBookmark {
                    name: "Reader".into(),
                    sql: "CREATE ROLE r LOGIN PASSWORD '***'".into(),
                }]
            );
            ws.delete_bookmark("b1", window, cx);
            assert!(bookmarks(ws).is_empty());
        });
    });
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, _| {
            // Turned off for AI tools: no longer offered.
            ws.data.profiles.databases[0].ai_tools = false;
            ws.expose_to_ai();
            assert!(ws.ai_offered().is_empty());
        });
        crate::settings::set_for_test(mcp(false), cx);
    });
    step(handle, cx, |_, cx| {
        assert_eq!(workspace.read(cx).mcp_url(), None);
    });
}

#[gpui_kit::test]
fn the_ai_settings_open_on_mcp_from_the_status_bar(cx: &mut TestAppContext) {
    use crate::ai_settings::Page;
    let (handle, workspace) = open(cx);
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
        });
        let mut s = crate::settings::Settings::default();
        s.mcp.enabled = true;
        s.mcp.port = 0;
        crate::settings::set_for_test(s, cx);
    });
    let settings_tab = |ws: &Workspace| ws.tabs.active().and_then(|t| t.ai_settings()).cloned();
    // The plug opens the MCP page.
    step(handle, cx, |window, cx| window.click("mcp", cx));
    step(handle, cx, |window, cx| {
        let tab = settings_tab(workspace.read(cx)).expect("the settings tab");
        assert_eq!(tab.read(cx).page(), Page::Mcp);
        assert!(window.find("mcp-enabled").visible());
        window.click("mcp-copy-command", cx);
    });
    step(handle, cx, |_, cx| {
        let copied = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        assert!(copied.starts_with("claude mcp add"), "{copied}");
    });
    // The database's AI settings are here too.
    step(handle, cx, |_, cx| {
        assert_eq!(workspace.read(cx).ai_offered(), ["shop"]);
    });
    step(handle, cx, |window, cx| {
        // Below the server's sections.
        let down = gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-2000.)));
        window.scroll("ai-settings-body", down, cx);
    });
    step(handle, cx, |window, cx| {
        window.click(("ai-tools", 0usize), cx)
    });
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        assert!(!ws.data.profiles.databases[0].ai_tools);
        assert!(ws.ai_offered().is_empty());
    });
    // The title bar's AI menu shows the same tab, on the assistant's page.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.open_ai_settings(Page::Assistant, window, cx)
        })
    });
    step(handle, cx, |window, cx| {
        let ws = workspace.read(cx);
        let tabs = ws
            .tabs
            .items()
            .filter(|t| t.ai_settings().is_some())
            .count();
        assert_eq!(tabs, 1);
        assert_eq!(settings_tab(ws).unwrap().read(cx).page(), Page::Assistant);
        assert!(window.find("ai-provider-anthropic").visible());
    });
}

#[gpui_kit::test]
fn a_read_only_ai_user_is_set_up_from_the_database_form(cx: &mut TestAppContext) {
    use tangul_core::{Database, DbUser, DriverKind, TlsMode};
    let (handle, workspace) = open(cx);
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.data.profiles.databases.push(Database {
                id: "db".into(),
                name: "shop".into(),
                driver: DriverKind::Postgres,
                host: "localhost".into(),
                port: 5432,
                database: "shop".into(),
                tls: TlsMode::Disable,
                users: vec![DbUser {
                    id: "app".into(),
                    user: "app".into(),
                }],
                ssh: None,
                assistant_user: None,
                ai_values: Default::default(),
                ai_access: Default::default(),
                ai_tools: true,
                editor_values: true,
            });
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            ws.open_form(
                crate::connection_form::FormMode::EditDatabase,
                Some("db".into()),
                None,
                window,
                cx,
            );
        })
    });
    step(handle, cx, |window, cx| {
        window.click("set-up-ai-account", cx)
    });
    step(handle, cx, |window, cx| window.click("save", cx));
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        let db = ws.data.profiles.database("db").unwrap().clone();
        let ai = db
            .users
            .iter()
            .find(|u| u.user == "tangul_ai")
            .expect("added");
        assert_eq!(db.assistant_user.as_deref(), Some(ai.id.as_str()));
        let tab = ws.tabs.active_query().expect("statements opened").clone();
        let t = tab.read(cx);
        assert_eq!(t.title.as_ref(), "Read-only AI user");
        let sql = t.sql(cx);
        assert!(
            sql.contains("CREATE ROLE tangul_ai LOGIN PASSWORD '"),
            "{sql}"
        );
        assert!(sql.contains("GRANT SELECT ON ALL TABLES IN SCHEMA public TO tangul_ai"));
        // Not run: nothing went to the engine for it.
        assert!(!t.is_running(cx));
    });
    // Its password is kept (in the session cache for in-memory profiles).
    workspace.update(cx, |ws, _| {
        let ai = ws.data.profiles.databases[0].users[1].id.clone();
        assert_eq!(ws.data.profiles.password(&ai).map(|p| p.len()), Some(24));
    });
}

#[gpui_kit::test]
fn the_database_form_offers_every_database_and_saves_the_choices(cx: &mut TestAppContext) {
    use crate::connection_form::{FormMode, OFFERED};
    use tangul_core::{AiAccess, DriverKind};
    let (handle, workspace) = open(cx);
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.open_form(FormMode::NewDatabase, None, None, window, cx)
        })
    });
    step(handle, cx, |window, _| {
        for ix in 0..OFFERED.len() {
            assert!(window.find(("driver", ix)).visible());
        }
        // Off until turned on.
        assert!(window.try_find(("ssh-auth", 0usize)).is_none());
    });
    let mysql = OFFERED
        .iter()
        .position(|d| *d == DriverKind::Mysql)
        .unwrap();
    step(handle, cx, |window, cx| window.click(("driver", mysql), cx));
    step(handle, cx, |window, cx| window.click("use-ssh", cx));
    step(handle, cx, |window, _| {
        assert!(window.find(("ssh-auth", 0usize)).visible())
    });
    step(handle, cx, |window, cx| window.click("use-ssh", cx));
    let schema = AiAccess::ALL
        .iter()
        .position(|a| *a == AiAccess::Schema)
        .unwrap();
    step(handle, cx, |window, cx| {
        window.click(("ai-access", schema), cx)
    });
    step(handle, cx, |window, _| {
        // Column values only matter where the AI reads data.
        assert!(window.try_find(("ai-values", 0usize)).is_none())
    });
    step(handle, cx, |window, cx| window.click("form-user", cx));
    step(handle, cx, |window, cx| window.input("app", cx));
    step(handle, cx, |window, cx| window.click("save", cx));
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        let db = ws.data.profiles.databases.last().expect("saved");
        assert_eq!(db.driver, DriverKind::Mysql);
        // The port follows the database while it is the default.
        assert_eq!(db.port, 3306);
        assert_eq!(db.ai_access, AiAccess::Schema);
        assert!(db.ssh.is_none());
        assert_eq!(db.users[0].user, "app");
    });
}

#[gpui_kit::test]
fn a_file_is_added_with_its_path_and_nothing_to_sign_in(cx: &mut TestAppContext) {
    use crate::connection_form::{FormMode, OFFERED};
    use tangul_core::DriverKind;
    let (handle, workspace) = open(cx);
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.open_form(FormMode::NewDatabase, None, None, window, cx)
        })
    });
    let file = OFFERED.iter().position(|d| d.is_file()).unwrap();
    step(handle, cx, |window, cx| window.click(("driver", file), cx));
    step(handle, cx, |window, _| {
        // No host, user or tunnel for a file.
        assert!(window.try_find("form-user").is_none());
        assert!(window.try_find("use-ssh").is_none());
        assert!(window.find("choose-file").visible());
    });
    step(handle, cx, |window, cx| window.click("save", cx));
    step(handle, cx, |window, cx| {
        // The path is required: the form stays open.
        assert!(workspace.read(cx).data.profiles.databases.is_empty());
        assert!(window.find("form-path").visible());
    });
    step(handle, cx, |window, cx| window.click("form-path", cx));
    step(handle, cx, |window, cx| window.input("/data/shop.db", cx));
    step(handle, cx, |window, cx| window.click("save", cx));
    step(handle, cx, |window, cx| {
        let ws = workspace.read(cx);
        let db = ws.data.profiles.databases.last().expect("saved");
        assert_eq!(db.driver, DriverKind::Sqlite);
        assert_eq!(db.database, "/data/shop.db");
        assert_eq!(db.display_name(), "shop.db");
        assert!(db.host.is_empty() && db.ssh.is_none() && db.assistant_user.is_none());
        // Its one user, without a name or password.
        assert_eq!(db.users.len(), 1);
        assert_eq!(db.users[0].user, "");
        assert_eq!(ws.active_user.as_deref(), Some(db.users[0].id.as_str()));
        // Always read-only, for you and the AI: no user or mode to choose.
        assert!(window.try_find("user-switcher").is_none());
        assert!(window.try_find("read-only").is_none());
        assert!(window.find("ai-user-switcher").visible());
    });
}

#[gpui_kit::test]
fn a_dropped_file_opens_as_a_database_once(cx: &mut TestAppContext) {
    use gpui_kit::ExternalPaths;
    let (handle, workspace) = open(cx);
    let dropped = || ExternalPaths(vec!["/data/shop.db".into(), "/data/other.db".into()].into());
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.open_dropped(&dropped(), window, cx))
    });
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            // Shown in between: dropping it again comes back to it.
            ws.active_db = None;
            ws.open_dropped(&dropped(), window, cx)
        })
    });
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        // Only the first file; the second drop selected the saved one.
        assert_eq!(ws.data.profiles.databases.len(), 1);
        let db = &ws.data.profiles.databases[0];
        assert_eq!(db.database, "/data/shop.db");
        assert_eq!(ws.active_db.as_deref(), Some(db.id.as_str()));
    });
}

#[gpui_kit::test]
fn the_file_menu_opens_a_sqlite_file_and_the_database_form(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    // Open SQLite File… (⌘O): the system's dialog, then the file as a database.
    step(handle, cx, |window, cx| window.press("secondary-o", cx));
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories && !options.multiple);
        Some(vec!["/data/shop.db".into()])
    });
    cx.run_until_parked();
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.data.profiles.databases.len(), 1);
        assert_eq!(ws.data.profiles.databases[0].database, "/data/shop.db");
    });
    // Cancelled: nothing changes.
    step(handle, cx, |window, cx| window.press("secondary-o", cx));
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    step(handle, cx, |_, cx| {
        assert_eq!(workspace.read(cx).data.profiles.databases.len(), 1)
    });
    // New Database…: the form.
    step(handle, cx, |window, cx| {
        assert!(window.try_find("connection-form").is_none());
        window.dispatch_action(Box::new(crate::NewDatabase), cx);
    });
    step(handle, cx, |window, _| {
        assert!(window.find("connection-form").visible())
    });
}

#[gpui_kit::test]
fn comments_are_shown_as_the_tabs_database_reads_them(cx: &mut TestAppContext) {
    use tangul_core::{Database, DbUser, DriverKind, TlsMode};
    let (handle, workspace) = open(cx);
    let sql = "# select * from t\nselect 1 /* b /* c */";
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.data.profiles.databases.push(Database {
                id: "db".into(),
                name: "shop".into(),
                driver: DriverKind::Mysql,
                host: "localhost".into(),
                port: 3306,
                database: "shop".into(),
                tls: TlsMode::Disable,
                users: vec![DbUser {
                    id: "app".into(),
                    user: "app".into(),
                }],
                ssh: None,
                assistant_user: None,
                ai_values: Default::default(),
                ai_access: Default::default(),
                ai_tools: true,
                editor_values: true,
            });
            ws.connect("app", cx);
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            ws.open_sql("Comments", sql, window, cx);
        })
    });
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        let tab = ws.tabs.active_query().expect("opened").read(cx);
        // MySQL: `#` starts a comment, `/* */` doesn't nest.
        let comments: Vec<_> = tab.comments(cx).into_iter().map(|r| &sql[r]).collect();
        assert_eq!(comments, ["# select * from t", "/* b /* c */"]);
    });
}

/// A connected Postgres database `shop` with user `app`, offered to the assistant.
fn shop_for_the_assistant(ws: &mut Workspace, cx: &mut gpui_kit::Context<Workspace>) {
    use tangul_core::{Database, DbUser, DriverKind, TlsMode};
    ws.data.profiles.databases.push(Database {
        id: "db".into(),
        name: "shop".into(),
        driver: DriverKind::Postgres,
        host: "localhost".into(),
        port: 5432,
        database: "shop".into(),
        tls: TlsMode::Disable,
        users: vec![DbUser {
            id: "app".into(),
            user: "app".into(),
        }],
        ssh: None,
        assistant_user: None,
        ai_values: Default::default(),
        ai_access: Default::default(),
        ai_tools: true,
        editor_values: true,
    });
    ws.connect("app", cx);
}

#[gpui_kit::test]
fn a_failed_connection_is_connected_again_once_a_query_works(cx: &mut TestAppContext) {
    use crate::connection::ConnStatus;
    use crate::query_router::RunningQuery;
    use tangul_engine::Event;
    let (handle, workspace) = open(cx);
    let failed = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let conn = workspace.read(cx).tab_conn("app").unwrap();
            matches!(conn.read(cx).status, ConnStatus::Failed(_))
        })
    };
    let finish = |error: Option<&str>, cx: &mut TestAppContext| {
        step(handle, cx, |window, cx| {
            workspace.update(cx, |ws, cx| {
                let tab = ws.tabs.active_query().unwrap().downgrade();
                let query = QueryId(ws.next_id());
                ws.router.started(
                    query,
                    RunningQuery {
                        tab,
                        sql: "select 1".into(),
                        user_id: "app".into(),
                        started_at: 0,
                        derived: true,
                    },
                );
                let event = QueryEvent::Finished {
                    elapsed: Duration::ZERO,
                    error: error.map(String::from),
                    error_position: None,
                    in_transaction: false,
                    cancelled: false,
                };
                ws.on_engine_event(Event::Query { query, event }, window, cx);
            })
        })
    };
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.open_sql("Q", "select 1", window, cx);
            let conn = ws.tab_conn("app").unwrap();
            conn.update(cx, |c, _| c.status = ConnStatus::Failed("offline".into()));
        })
    });
    // Still offline: a failing query changes nothing.
    finish(Some("could not connect"), cx);
    assert!(failed(cx));
    finish(None, cx);
    assert!(!failed(cx));
}

#[gpui_kit::test]
fn the_empty_state_offers_a_new_board_once_connected(cx: &mut TestAppContext) {
    use crate::connection::ConnStatus;
    use gpui_kit::component::WindowExt as _;
    let (handle, workspace) = open(cx);
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
        })
    });
    step(handle, cx, |window, _| {
        assert!(
            window.try_find("empty-new-board").is_none(),
            "not connected yet"
        );
        assert!(window.try_find("empty-version").is_some());
    });
    step(handle, cx, |_, cx| {
        let conn = workspace.read(cx).tab_conn("app").unwrap();
        conn.update(cx, |c, cx| {
            c.status = ConnStatus::Connected;
            cx.notify();
        });
        workspace.update(cx, |_, cx| cx.notify());
    });
    step(handle, cx, |window, cx| window.click("empty-new-board", cx));
    step(handle, cx, |window, cx| {
        assert!(window.has_active_dialog(cx))
    });
}

#[gpui_kit::test]
fn a_proposal_opens_unrun_on_your_connection(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let sql =
        "-- Proposed by the assistant: fix the total\nUPDATE orders SET total = 0 WHERE id = 1";
    let sink = step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.ai_proposals(cx)
        })
    });
    // As the MCP server does (from its thread in the app; the test scheduler wants
    // this one).
    sink(tangul_ai::SqlProposal {
        connection: "shop".into(),
        user: "app".into(),
        sql: sql.into(),
        title: None,
        chart: None,
        group: None,
    });
    cx.run_until_parked();
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        let tab = ws.tabs.active_query().expect("opened").read(cx);
        assert_eq!(tab.title.as_ref(), "Proposed · shop");
        assert_eq!(tab.sql(cx), sql);
        assert!(!tab.is_running(cx), "not run");
        assert_eq!(tab.row_count(cx), None, "no result");
        assert_eq!(tab.chart_view(cx), None);
        let conn = tab.conn.as_ref().expect("on a connection");
        assert_eq!(conn.entity_id(), ws.tab_conn("app").unwrap().entity_id());
    });
    // A query with a chart: unrun too, the chart waits for the user's run.
    let query = "-- Proposed by the assistant\nSELECT day, total FROM sales";
    sink(tangul_ai::SqlProposal {
        connection: "shop".into(),
        user: "app".into(),
        sql: query.into(),
        title: Some("Sales".into()),
        chart: Some(tangul_ai::ChartRequest {
            style: tangul_core::chart::ChartStyle::Bars,
        }),
        group: None,
    });
    cx.run_until_parked();
    step(handle, cx, |_, cx| {
        let tab = workspace.read(cx).tabs.active_query().unwrap().read(cx);
        assert_eq!(tab.title.as_ref(), "Sales");
        assert!(!tab.is_running(cx), "not run");
        assert_eq!(tab.row_count(cx), None, "no result");
        assert_eq!(
            tab.chart_view(cx).map(|v| v.style),
            Some(tangul_core::chart::ChartStyle::Bars)
        );
    });
}

#[gpui_kit::test]
fn proposals_of_one_group_stand_together_and_collapse(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let sink = step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.ai_proposals(cx)
        })
    });
    let proposal = |title: &str, group: Option<&str>| tangul_ai::SqlProposal {
        connection: "shop".into(),
        user: "app".into(),
        sql: "SELECT 1".into(),
        title: Some(title.into()),
        chart: None,
        group: group.map(Into::into),
    };
    // A later batch of the same name joins the open group, after its tabs.
    sink(proposal("A", Some("Clean up")));
    sink(proposal("B", Some("Clean up")));
    sink(proposal("C", None));
    sink(proposal("D", Some("Clean up")));
    cx.run_until_parked();
    let layout = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |ws, cx| {
            ws.tabs
                .items()
                .enumerate()
                .map(|(ix, t)| {
                    let group = ws.tabs.group_of(ix).map(|g| g.name.to_string());
                    (t.title(cx).to_string(), group)
                })
                .collect::<Vec<_>>()
        })
    };
    let group = || Some("Clean up".to_string());
    assert_eq!(
        layout(cx),
        [
            ("A".into(), group()),
            ("B".into(), group()),
            ("D".into(), group()),
            ("C".into(), None)
        ]
    );
    // The last one opened is selected, where it went.
    workspace.read_with(cx, |ws, _| assert_eq!(ws.tabs.active_index(), 2));

    // A click on the group's name collapses it, another expands it.
    step(handle, cx, |window, cx| {
        window.click(("tab-group", 0usize), cx)
    });
    workspace.read_with(cx, |ws, _| assert!(ws.tabs.group_of(0).unwrap().collapsed));
    step(handle, cx, |window, cx| {
        window.click(("tab-group", 0usize), cx)
    });
    workspace.read_with(cx, |ws, _| assert!(!ws.tabs.group_of(0).unwrap().collapsed));

    // Closing the group closes its tabs only.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.close_group(0, window, cx))
    });
    assert_eq!(layout(cx), [("C".into(), None)]);
    // A new batch of that name makes a new group.
    sink(proposal("E", Some("Clean up")));
    cx.run_until_parked();
    assert_eq!(layout(cx), [("C".into(), None), ("E".into(), group())]);
}

#[gpui_kit::test]
fn an_ai_sets_up_a_board_and_its_changes_show_in_the_open_tab(cx: &mut TestAppContext) {
    use tangul_ai::{BoardCall, BoardReply, BoardRequest};
    use tangul_core::board::AiCaller;
    use tangul_service::boards::{self, Edit};
    let (handle, workspace) = open(cx);
    let events = step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.ai.assistant_used = true;
            ws.expose_to_ai();
            ws.test_events(cx)
        })
    });
    // As a board tool does (from the MCP server's thread or the assistant's
    // runtime): the window answers.
    let ask = |request: BoardRequest, cx: &mut TestAppContext| {
        let (call, mut answer) = BoardCall::new(request);
        events
            .try_send(super::ai::AiEvent::Board(AiCaller::Mcp, call))
            .unwrap();
        cx.run_until_parked();
        answer.try_recv().expect("answered")
    };
    let created = ask(
        BoardRequest::Create {
            user: "app".into(),
            name: "Revenue".into(),
            description: String::new(),
            tiles: vec![boards::tile("Per month", "select 1", None)],
        },
        cx,
    );
    let Ok(BoardReply::Board(board)) = created else {
        panic!("{created:?}");
    };
    assert_eq!(board.database_id, "db");
    assert_eq!(board.tiles[0].sql, "-- Set up by MCP\nselect 1");
    // No database here: no plan, so it waits for the user.
    assert!(board.tiles[0].held().unwrap().starts_with("its plan"));
    let write = ask(
        BoardRequest::Create {
            user: "app".into(),
            name: "X".into(),
            description: String::new(),
            tiles: vec![boards::tile("Gone", "delete from orders", None)],
        },
        cx,
    );
    assert_eq!(write, Err("a tile only reads; this query is DELETE".into()));
    let not_offered = ask(
        BoardRequest::List {
            user: "nobody".into(),
        },
        cx,
    );
    assert_eq!(
        not_offered,
        Err("that database isn't offered to AI tools".into())
    );

    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.open_board(&board.id, window, cx))
    });
    let edit = BoardRequest::Edit {
        user: "app".into(),
        board: board.id.clone(),
        revision: board.revision.clone(),
        edits: vec![Edit::Rename("Money".into())],
    };
    assert!(ask(edit, cx).is_ok());
    cx.update(|cx| assert_eq!(board_tab(&workspace, cx).read(cx).board().name, "Money"));
}

#[gpui_kit::test]
fn a_shown_result_opens_with_its_chart_and_isnt_run_again(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let sink = step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.ai_shows(cx)
        })
    });
    let sql = "SELECT day, revenue FROM daily";
    let col = |n: &str| ColumnInfo { name: n.into() };
    let mut result = tangul_core::ResultSet::new(vec![col("day"), col("revenue")]);
    let mut batch = RowBatch::with_capacity(4);
    for row in [["2024-01-01", "10"], ["2024-01-02", "12"]] {
        for cell in row {
            batch.push_cell(Some(cell));
        }
        batch.finish_row();
    }
    result.append(batch);
    // A chart; and the grid, untitled.
    sink(tangul_ai::ShownResult {
        connection: "shop".into(),
        user: "app".into(),
        sql: sql.into(),
        title: Some("Revenue per day".into()),
        note: Some("last two days".into()),
        chart: Some(tangul_ai::ChartRequest {
            style: tangul_core::chart::ChartStyle::Bars,
        }),
        result,
        truncated: false,
        elapsed: Duration::from_millis(12),
    });
    sink(tangul_ai::ShownResult {
        connection: "shop".into(),
        user: "app".into(),
        sql: "SELECT 1 AS n".into(),
        title: None,
        note: None,
        chart: None,
        result: tangul_core::ResultSet::new(vec![col("n")]),
        truncated: false,
        elapsed: Duration::ZERO,
    });
    cx.run_until_parked();
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        let tab = ws.tabs.active_query().expect("opened").read(cx);
        assert_eq!(tab.title.as_ref(), "Shown · shop");
        assert_eq!(tab.sql(cx), "-- Shown by the assistant\nSELECT 1 AS n");
        assert_eq!(tab.chart_view(cx), None);
        assert_eq!(tab.row_count(cx), Some(0));
        assert_eq!(tab.origin, crate::query_tab::TabOrigin::Assistant);
        // Seen once drawn as the selected tab.
        assert!(!tab.has_unseen_result(cx));
    });
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, _| {
            let last = ws.tabs.active_index();
            ws.tabs.set_active(last - 1);
        })
    });
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        let tab = ws.tabs.active_query().expect("opened").read(cx);
        assert!(!tab.has_unseen_result(cx));
        assert_eq!(tab.title.as_ref(), "Revenue per day");
        assert_eq!(
            tab.sql(cx),
            format!("-- Shown by the assistant: last two days\n{sql}")
        );
        // The result is there, not running: nothing was sent to the database.
        assert!(!tab.is_running(cx));
        assert_eq!(tab.result_columns(cx), ["day", "revenue"]);
        assert_eq!(tab.row_count(cx), Some(2));
        assert_eq!(
            tab.chart_view(cx),
            Some(tangul_core::chart::ChartView::new(
                tangul_core::chart::ChartStyle::Bars
            ))
        );
        let conn = tab.conn.as_ref().expect("on a connection");
        assert_eq!(conn.entity_id(), ws.tab_conn("app").unwrap().entity_id());
    });
    // A result that comes in behind another tab is new until that tab is selected.
    let other = workspace.read_with(cx, |ws, _| {
        ws.tabs
            .get(ws.tabs.active_index() + 1)
            .unwrap()
            .query()
            .cloned()
            .unwrap()
    });
    step(handle, cx, |_, cx| {
        other.update(cx, |t, cx| {
            let result = tangul_core::ResultSet::new(vec![col("n")]);
            t.show_result(
                QueryId(999),
                "SELECT 1 AS n",
                result,
                false,
                Duration::ZERO,
                cx,
            )
        })
    });
    step(handle, cx, |_, cx| {
        assert!(other.read(cx).has_unseen_result(cx));
        workspace.update(cx, |ws, _| ws.tabs.set_active(ws.tabs.active_index() + 1));
    });
    step(handle, cx, |_, cx| {
        assert!(!other.read(cx).has_unseen_result(cx))
    });
}

#[gpui_kit::test]
fn history_shows_everyone_s_queries_with_who_ran_them(cx: &mut TestAppContext) {
    use tangul_core::{Database, DbUser, DriverKind, TlsMode};
    use tangul_data::local::{HistoryEntry, NewHistory, Source};
    let (handle, workspace) = open(cx);
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            ws.data.profiles.databases.push(Database {
                id: "db".into(),
                name: "shop".into(),
                driver: DriverKind::Postgres,
                host: "localhost".into(),
                port: 5432,
                database: "shop".into(),
                tls: TlsMode::Disable,
                users: vec![DbUser {
                    id: "app".into(),
                    user: "app".into(),
                }],
                ssh: None,
                assistant_user: None,
                ai_values: Default::default(),
                ai_access: Default::default(),
                ai_tools: true,
                editor_values: true,
            });
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            ws.connect("app", cx);
        });
        let mut s = crate::settings::Settings::default();
        s.mcp.enabled = true;
        s.mcp.port = 0;
        crate::settings::set_for_test(s, cx);
    });
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.data
                .local
                .add_history(&NewHistory {
                    database_id: "db",
                    user_id: "app",
                    sql: "SELECT 1",
                    fingerprint: "one",
                    entry: HistoryEntry {
                        sql: "SELECT 1".into(),
                        source: Source::App,
                        started_at: 1,
                        duration_ms: 1,
                        rows: Some(1),
                        error: None,
                    },
                })
                .unwrap();
            // What the server hands over after a client's run_readonly.
            ws.record_tool_call(
                tangul_ai::ToolCall {
                    at: 100,
                    caller: "mcp",
                    tool: "run_readonly".into(),
                    connection: Some("shop".into()),
                    input: String::new(),
                    sql: Some("SELECT count(*) FROM orders".into()),
                    rows: Some(1),
                    outcome: "ran",
                    error: None,
                    duration_ms: 7,
                },
                cx,
            );
        });
        window.click(button(Panel::History), cx);
    });
    let shown = |cx: &mut TestAppContext| -> Vec<(Source, String)> {
        workspace.read_with(cx, |ws, _| {
            ws.panels
                .history
                .entries
                .iter()
                .map(|e| (e.source, e.sql.clone()))
                .collect()
        })
    };
    // None chosen: everyone's, each with who ran it.
    assert_eq!(
        shown(cx),
        [
            (Source::Mcp, AI_QUERY.to_string()),
            (Source::App, "SELECT 1".into())
        ]
    );
    step(handle, cx, |window, cx| {
        assert!(window.find(("history-source-icon", 0usize)).visible());
        assert!(
            window.try_find(("history-source-icon", 1usize)).is_none(),
            "yours"
        );
        window.click(("history-source", Source::Mcp as usize), cx);
    });
    assert_eq!(shown(cx), [(Source::Mcp, AI_QUERY.to_string())]);
    step(handle, cx, |window, cx| {
        // Filtered, the row still says who ran it.
        assert!(window.find(("history-source-icon", 0usize)).visible());
        window.click(("history-source", Source::App as usize), cx);
    });
    assert_eq!(shown(cx).len(), 2, "app and mcp chosen");
    step(handle, cx, |window, cx| {
        window.click(("history-source", Source::Mcp as usize), cx);
        window.click(("history-source", Source::App as usize), cx);
    });
    assert_eq!(shown(cx).len(), 2, "none chosen again");
    step(handle, cx, |window, cx| {
        window.click(("history-source", Source::Ai as usize), cx)
    });
    assert!(shown(cx).is_empty(), "the assistant ran nothing yet");
}

#[gpui_kit::test]
fn hovering_a_number_column_shows_its_summary(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    tab_with_rows(
        handle,
        &workspace,
        &[[Some("1"), Some("a")], [Some("2"), None]],
        cx,
    );
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 0usize), cx)
    });
    step(handle, cx, |window, _| {
        assert!(window.find("column-stats").visible())
    });
}

#[gpui_kit::test]
fn the_summary_of_a_table_column_starts_with_schema_tags(cx: &mut TestAppContext) {
    use tangul_assist::columns::{ColumnFacts, Unique};
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(
        handle,
        &workspace,
        &[[Some("1"), Some("a")], [Some("2"), None]],
        cx,
    );
    let facts = ColumnFacts {
        table: "t".into(),
        column: "id".into(),
        data_type: "integer".into(),
        numeric: true,
        nullable: true,
        unique: Unique::Alone,
        ..Default::default()
    };
    cx.update(|cx| {
        tab.update(cx, |t, cx| {
            t.set_row_actions(vec![], None, vec![Some(facts)], cx)
        })
    });
    // An expression has no tags.
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 1usize), cx)
    });
    step(handle, cx, |window, _| {
        assert!(window.find("column-stats").visible());
        assert!(window.try_find("column-tags").is_none());
    });
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 0usize), cx)
    });
    step(handle, cx, |window, _| {
        assert!(window.find("column-stats").visible());
        assert!(window.find("column-tags").visible());
    });
}

#[gpui_kit::test]
fn a_search_hit_opens_its_table_and_keeps_the_search(cx: &mut TestAppContext) {
    use tangul_core::{ColumnMeta, ConnId, SchemaInfo, TableInfo, TableKind};
    let (handle, workspace) = open(cx);
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            let info = SchemaInfo {
                tables: vec![TableInfo {
                    schema: "public".into(),
                    name: "orders".into(),
                    kind: TableKind::Table,
                    comment: None,
                    row_estimate: None,
                    size_bytes: None,
                }],
                columns: vec![ColumnMeta {
                    schema: "public".into(),
                    table: "orders".into(),
                    name: "status".into(),
                    data_type: "text".into(),
                    nullable: true,
                    ..Default::default()
                }],
                ..Default::default()
            };
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            ws.set_schema("app", ConnId(1), info);
        })
    });
    // A table hit and a column hit: each the second row, under its heading.
    for search in ["ord", "status"] {
        step(handle, cx, |window, cx| {
            workspace.update(cx, |ws, cx| {
                let input = ws.panels.schema.search.clone();
                input.update(cx, |i, cx| i.set_value(search, window, cx));
                cx.notify();
            })
        });
        step(handle, cx, |window, cx| {
            window.click(("sidebar-row", 1usize), cx)
        });
        cx.update(|cx| {
            let ws = workspace.read(cx);
            let tab = ws.tabs.active_query().expect("opened").read(cx);
            assert_eq!(tab.title.as_ref(), "orders");
            assert!(tab.sql(cx).contains("orders"), "{}", tab.sql(cx));
            assert_eq!(ws.panels.schema.search.read(cx).value(), search);
        });
    }
}

#[gpui_kit::test]
fn the_summary_comes_back_after_the_filter_closes(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    tab_with_rows(
        handle,
        &workspace,
        &[[Some("1"), Some("a")], [Some("2"), None]],
        cx,
    );
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 0usize), cx)
    });
    step(handle, cx, |window, cx| {
        window.click(("col-filter-button", 0usize), cx)
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("filter-apply").visible());
        window.press("escape", cx);
    });
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 1usize), cx)
    });
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 0usize), cx)
    });
    step(handle, cx, |window, _| {
        assert!(window.try_find("filter-apply").is_none());
        assert!(window.find("column-stats").visible())
    });
}

#[gpui_kit::test]
fn a_text_column_shows_its_counts(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    tab_with_rows(
        handle,
        &workspace,
        &[[Some("1"), Some("a")], [Some("2"), None]],
        cx,
    );
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 1usize), cx)
    });
    step(handle, cx, |window, _| {
        assert!(window.find("column-stats").visible())
    });
}

#[gpui_kit::test]
fn a_large_result_gets_a_chart_that_says_it_is_cut(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    // More rows than bars used to allow.
    let labels: Vec<String> = (0..200).map(|i| format!("r{i}")).collect();
    let rows: Vec<[Option<&str>; 2]> = labels
        .iter()
        .map(|l| [Some(l.as_str()), Some("1")])
        .collect();
    let tab = tab_with_result(handle, &workspace, &rows, true, cx);
    step(handle, cx, |_, cx| {
        assert!(tab.read(cx).chart(cx).is_ok());
        tab.update(cx, |t, cx| {
            t.set_chart_view(
                Some(tangul_core::chart::ChartView::new(
                    tangul_core::chart::ChartStyle::Bars,
                )),
                cx,
            )
        });
    });
    step(handle, cx, |window, _| {
        assert!(window.find("chart-truncated").visible())
    });
}

#[gpui_kit::test]
fn running_formats_the_query_first(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.add_tab("select id, name from users where id = 1", window, cx)
        })
    });
    step(handle, cx, |window, cx| {
        tab.update(cx, |t, cx| t.run_all(&crate::RunAll, window, cx))
    });
    let formatted = "select\n  id,\n  name\nfrom\n  users\nwhere\n  id = 1";
    step(handle, cx, |window, cx| {
        assert_eq!(tab.read(cx).sql(cx), formatted);
        // Formatted already: a second run leaves the text as it is.
        tab.update(cx, |t, cx| t.run_all(&crate::RunAll, window, cx))
    });
    step(handle, cx, |_, cx| {
        assert_eq!(tab.read(cx).sql(cx), formatted)
    });
}

#[gpui_kit::test]
fn format_formats_without_running(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.add_tab("select a, b from t", window, cx))
    });
    step(handle, cx, |window, cx| {
        tab.update(cx, |t, cx| t.format(&crate::FormatQuery, window, cx))
    });
    step(handle, cx, |_, cx| {
        let t = tab.read(cx);
        assert_eq!(t.sql(cx), "select\n  a,\n  b\nfrom\n  t");
        assert!(!t.is_running(cx));
    });
}

#[gpui_kit::test]
fn a_chosen_quote_pair_puts_the_cursor_between_the_quotes(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let sql = "select * from users where email = ";
    let tab = step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.add_tab(sql, window, cx))
    });
    let items = vec![("''".to_string(), 1), ("'%%'".to_string(), 2)];
    step(handle, cx, |window, cx| {
        QueryTab::insert_item(&tab, "''", items.clone(), window, cx)
    });
    step(handle, cx, |_, cx| {
        assert_eq!(tab.read(cx).sql(cx), format!("{sql}''"));
        assert_eq!(tab.read(cx).cursor(cx), sql.len() + 1);
    });
    // Other inserts (and the same text once the menu is gone) leave the cursor at
    // their end.
    step(handle, cx, |window, cx| {
        QueryTab::insert_item(&tab, " and name = ''", Vec::new(), window, cx)
    });
    step(handle, cx, |_, cx| {
        let t = tab.read(cx);
        assert_eq!(t.cursor(cx), t.sql(cx).len());
    });
}

/// A model that answers every question with the same text.
struct Echo(String);

#[async_trait::async_trait]
impl tangul_ai::llm::Provider for Echo {
    async fn chat(
        &self,
        _: &tangul_ai::llm::Request,
        on: &mut (dyn FnMut(tangul_ai::llm::Delta) + Send),
    ) -> Result<tangul_ai::llm::Reply, tangul_ai::llm::Error> {
        on(tangul_ai::llm::Delta::Text(self.0.clone()));
        Ok(tangul_ai::llm::Reply {
            message: tangul_ai::llm::Message::assistant(vec![tangul_ai::llm::Part::Text {
                text: self.0.clone(),
            }]),
            ..Default::default()
        })
    }

    async fn models(&self) -> Result<Vec<String>, tangul_ai::llm::Error> {
        Ok(Vec::new())
    }
}

/// Runs the window until `done` holds: the assistant answers on its own runtime.
fn wait_for(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    for _ in 0..500 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("not in time");
}

#[gpui_kit::test]
fn the_assistant_answers_in_the_right_sidebar_and_keeps_the_chat(cx: &mut TestAppContext) {
    use tangul_ai::llm::ProviderKind;
    let (handle, workspace) = open(cx);
    // No provider yet: it says so, and the question stays.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.ask_assistant("which orders are open?".into(), true, window, cx)
        })
    });
    step(handle, cx, |window, cx| {
        assert!(shows(&workspace, Panel::Assistant, cx));
        assert!(window.find("assistant-problem").visible());
        assert!(window.find("assistant-set-up").visible());
        let panel = workspace.read(cx).panels.assistant.clone();
        assert!(panel.read(cx).messages().is_empty());
    });
    // With a model: the answer comes, its SQL opens in a tab.
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            ws.assistant.provider = Some(Arc::new(Echo(
                "Like this:\n```sql\nSELECT id FROM orders WHERE status = 'open'\n```\n".into(),
            )));
        });
        let mut s = crate::settings::Settings::default();
        s.ai.provider = Some(ProviderKind::Ollama);
        s.ai.providers.insert(
            ProviderKind::Ollama,
            crate::settings::ProviderSettings {
                model: Some("m".into()),
                base_url: None,
            },
        );
        crate::settings::set_for_test(s, cx);
    });
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.ask_assistant("which orders are open?".into(), false, window, cx)
        })
    });
    wait_for(cx, |cx| {
        workspace.read_with(cx, |ws, cx| {
            let panel = ws.panels.assistant.read(cx);
            !panel.is_running() && panel.messages().len() == 2
        })
    });
    step(handle, cx, |window, cx| {
        let ws = workspace.read(cx);
        // Kept in local.db, as the list shows it.
        let chats = ws.data.local.chats(10);
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].title, "which orders are open?");
        assert_eq!(chats[0].database_id.as_deref(), Some("db"));
        assert_eq!(ws.data.local.chat_messages(chats[0].id).len(), 2);
        assert!(window.try_find("assistant-problem").is_none());
        // The answer's text, then its SQL block (message 1, part 0, segment 1).
        window.click(("sql-open", 100_001usize), cx);
    });
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        let tab = ws.tabs.active_query().expect("opened").read(cx);
        assert_eq!(tab.sql(cx), "SELECT id FROM orders WHERE status = 'open'");
        assert!(!tab.is_running(cx), "not run");
    });
}

#[gpui_kit::test]
fn a_question_run_in_the_editor_goes_to_the_assistant_once_it_is_set_up(cx: &mut TestAppContext) {
    use tangul_ai::llm::ProviderKind;
    let (handle, workspace) = open(cx);
    let question = "-- asked by Ann\nwhich customers ordered twice last month?";
    let run = |text: &'static str, cx: &mut TestAppContext| {
        step(handle, cx, |window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.open_sql("Q", text, window, cx);
                let tab = ws.tabs.active_query().unwrap().clone();
                QueryTab::focus_editor(&tab, window, cx);
            });
        });
        step(handle, cx, |window, cx| {
            window.dispatch_action(Box::new(crate::RunQuery), cx)
        });
    };
    let running = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |ws, cx| {
            ws.tabs.active_query().unwrap().read(cx).is_running(cx)
        })
    };
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
        })
    });
    // No AI set up for the chat: everything runs as SQL, as before.
    run(question, cx);
    assert!(running(cx));
    step(handle, cx, |_, cx| {
        assert!(!shows(&workspace, Panel::Assistant, cx));
    });
    // Set up: a question goes to the assistant, not the database (its comment
    // doesn't count).
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, _| {
            ws.assistant.provider = Some(Arc::new(Echo("Here you go.".into())));
        });
        let mut s = crate::settings::Settings::default();
        s.ai.provider = Some(ProviderKind::Ollama);
        s.ai.providers.insert(
            ProviderKind::Ollama,
            crate::settings::ProviderSettings {
                model: Some("m".into()),
                base_url: None,
            },
        );
        crate::settings::set_for_test(s, cx);
    });
    run(question, cx);
    assert!(!running(cx));
    wait_for(cx, |cx| {
        workspace.read_with(cx, |ws, cx| {
            let panel = ws.panels.assistant.read(cx);
            !panel.is_running() && panel.messages().len() == 2
        })
    });
    step(handle, cx, |_, cx| {
        assert!(shows(&workspace, Panel::Assistant, cx));
        let ws = workspace.read(cx);
        let asked = ws.panels.assistant.read(cx).messages()[0].text();
        assert_eq!(asked, question);
    });
    // SQL runs as always.
    run("select id from orders", cx);
    assert!(running(cx));
}

#[gpui_kit::test]
fn tool_calls_show_a_few_then_pages_of_25(cx: &mut TestAppContext) {
    use crate::ai_settings::{CallsView, Page};
    use tangul_data::local::AuditEntry;
    let (handle, workspace) = open(cx);
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            for at in 0..32 {
                ws.data
                    .local
                    .add_audit(&AuditEntry {
                        at,
                        caller: "mcp".into(),
                        target: format!("tool:run_readonly shop {at}"),
                        sql: "{}".into(),
                        outcome: "ran".into(),
                        error: None,
                        duration_ms: Some(1),
                        rows: None,
                    })
                    .unwrap();
            }
            ws.open_ai_settings(Page::Mcp, window, cx);
        })
    });
    let shown = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |ws, cx| {
            let tab = ws
                .tabs
                .active()
                .and_then(|t| t.ai_settings())
                .unwrap()
                .read(cx);
            let calls = &tab.state().mcp_calls;
            (tab.calls_view("mcp"), calls.entries.len(), calls.total)
        })
    };
    assert_eq!(shown(cx), (CallsView::Collapsed, 5, 32));
    let down = || gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-5000.)));
    step(handle, cx, |window, cx| {
        window.scroll("ai-settings-body", down(), cx)
    });
    step(handle, cx, |window, cx| window.click("mcp-calls-more", cx));
    assert_eq!(shown(cx), (CallsView::Page(0), 25, 32));
    step(handle, cx, |window, cx| {
        window.scroll("ai-settings-body", down(), cx)
    });
    step(handle, cx, |window, cx| window.click("mcp-calls-next", cx));
    assert_eq!(shown(cx), (CallsView::Page(1), 7, 32));
    step(handle, cx, |window, cx| {
        window.scroll("ai-settings-body", down(), cx)
    });
    step(handle, cx, |window, cx| window.click("mcp-calls-less", cx));
    assert_eq!(shown(cx), (CallsView::Collapsed, 5, 32));
}

#[gpui_kit::test]
fn the_status_bar_ends_with_the_ai_then_the_value_viewer(cx: &mut TestAppContext) {
    let (handle, _) = open(cx);
    step(handle, cx, |window, _| {
        let x = |id: ElementId| window.find(id).bounds().origin.x;
        let assistant = x(button(Panel::Assistant).into());
        let mcp = x("mcp".into());
        let value = x("value-viewer-button".into());
        assert!(
            assistant < mcp && mcp < value,
            "{assistant:?} {mcp:?} {value:?}"
        );
        // The ACP placeholder is gone.
        assert!(window.try_find("ai-agent").is_none());
    });
}

#[gpui_kit::test]
fn the_theme_follows_the_appearance_setting(cx: &mut TestAppContext) {
    use crate::settings::{Appearance, Settings};
    use tangul_data::themes::{ThemeMode, default_for};
    let (handle, _) = open(cx);
    let set = |appearance: Appearance, light: &str, cx: &mut TestAppContext| {
        let mut s = Settings::default();
        s.theme.appearance = appearance;
        s.theme.dark = "Tangul Dark".into();
        s.theme.light = light.into();
        cx.update(|cx| crate::settings::set_for_test(s, cx));
    };
    let background = |cx: &mut TestAppContext| cx.update(|cx| Theme::global(cx).background);
    let named = |name: &str| {
        tangul_data::themes::built_in()
            .into_iter()
            .find(|t| t.name == name)
            .unwrap()
    };
    let dark = named("Tangul Dark");
    let light = default_for(ThemeMode::Light);
    set(Appearance::Dark, "Tangul Light", cx);
    assert_eq!(background(cx), crate::theme::color(dark.colors.background));
    set(Appearance::Light, "Tangul Light", cx);
    assert_eq!(background(cx), crate::theme::color(light.colors.background));
    assert_eq!(
        cx.update(|cx| crate::theme::current(cx).name.clone()),
        "Tangul Light"
    );
    // A theme of the user's, chosen for light.
    let mut mine = light.clone();
    mine.name = "Paper".into();
    mine.colors.background = tangul_data::settings::Rgb::parse("#f4f1ea").unwrap();
    mine.charts = vec![mine.colors.accent, mine.colors.info];
    cx.update(|cx| {
        cx.global_mut::<crate::theme::Themes>()
            .list
            .push(mine.clone())
    });
    set(Appearance::Light, "Paper", cx);
    assert_eq!(background(cx), crate::theme::color(mine.colors.background));
    // Several chart colors: one per series, in turn.
    let colors = cx.update(|cx| crate::theme::chart_colors(3, cx));
    assert_eq!(colors[2], crate::theme::color(mine.colors.accent));
    // A name that isn't a light theme: the built-in one, and why.
    set(Appearance::Light, "Tangul Dark", cx);
    assert_eq!(background(cx), crate::theme::color(light.colors.background));
    let problems = cx.update(|cx| cx.global::<crate::theme::Themes>().problems.clone());
    assert_eq!(problems, ["theme: Tangul Dark is not a light theme"]);
    // One chart color: shades of it, from full to faint.
    set(Appearance::Dark, "Tangul Light", cx);
    let colors = cx.update(|cx| crate::theme::chart_colors(4, cx));
    assert_eq!(colors[0], crate::theme::color(dark.charts[0]));
    assert!(colors.windows(2).all(|w| w[0] != w[1]));
    assert!(colors[3].l < colors[0].l, "fainter on a dark background");
    // A rainbow theme: seven colors, one per series.
    let mut s = Settings::default();
    s.theme.appearance = Appearance::Dark;
    s.theme.dark = "Tangul Dark Rainbow".into();
    cx.update(|cx| crate::settings::set_for_test(s, cx));
    let colors = cx.update(|cx| crate::theme::chart_colors(8, cx));
    let distinct: std::collections::HashSet<_> = colors.iter().map(|c| format!("{c:?}")).collect();
    assert_eq!(distinct.len(), 7);
    assert_eq!(colors[7], colors[0]);
    step(handle, cx, |window, _| {
        assert!(window.find(("panel", 0usize)).visible())
    });
}

#[gpui_kit::test]
fn schema_only_opens_no_ai_connection(cx: &mut TestAppContext) {
    use tangul_core::AiAccess;
    use tangul_service::connections::Purpose;
    let (handle, workspace) = open(cx);
    let offered = |ws: &Workspace| {
        let e = ws.ai_exposed().into_iter().next().expect("offered");
        (e.access, e.conn.is_some())
    };
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            ws.ai.assistant_used = true;
            ws.expose_to_ai();
            assert_eq!(offered(ws), (AiAccess::Data, true));
            assert!(ws.connections.get(Purpose::Assistant, "app").is_some());
        })
    });
    // Switched in the title bar's menu: applies at once, the AI connection closes.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.set_ai_access("db", AiAccess::Schema, window, cx);
            assert_eq!(offered(ws), (AiAccess::Schema, false));
            assert!(ws.connections.get(Purpose::Assistant, "app").is_none());
            let db = ws.data.profiles.database("db").unwrap();
            assert_eq!(db.ai_access, AiAccess::Schema);
            // No AI user, so nothing to warn about.
            assert_eq!(ws.knowledge.ai_writable("db"), Some(0));
        });
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("ai-user-switcher").visible());
        workspace.update(cx, |ws, cx| {
            ws.set_ai_access("db", AiAccess::Data, window, cx);
            assert_eq!(offered(ws), (AiAccess::Data, true));
        });
        // Schema only in the settings: for every AI tool alike.
        let mut s = crate::settings::Settings::default();
        s.ai.access = AiAccess::Schema;
        crate::settings::set_for_test(s, cx);
    });
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            ws.sync_ai_access(cx);
            let events = ws.test_events(cx);
            let calls = Arc::default();
            for caller in ["mcp", "assistant", "ai view"] {
                let ctx = ws.ai_ctx_source(caller, events.clone(), Arc::clone(&calls))();
                assert!(!ctx.reads_data(), "{caller}");
                assert_eq!(ctx.exposed()[0].conn, None, "{caller}");
            }
            assert_eq!(offered(ws), (AiAccess::Schema, false));
        });
    });
}

/// What history keeps of an AI's `SELECT count(*) FROM orders`.
const AI_QUERY: &str =
    "-- ai view\n-- remove the line above to see the full result\nSELECT count(*) FROM orders";

/// A board of `shop` with tiles `t1`…: `sqls` in order, `t1` and `t3` alike when
/// asked for; opened in its tab.
fn board_with_tiles(
    handle: WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    sqls: &[&str],
    cx: &mut TestAppContext,
) -> String {
    use tangul_service::boards::{self, Edit};
    cx.update(|cx| shop_with_ai_user(workspace, None, cx));
    let id = workspace.update(cx, |ws, _| {
        let board = boards::create(&mut ws.data.boards, "db", "Signups").unwrap();
        for (i, sql) in sqls.iter().enumerate() {
            let tile = boards::tile(&format!("Tile {}", i + 1), sql, None);
            boards::apply(&mut ws.data.boards, &board.id, Edit::AddTile(tile)).unwrap();
        }
        board.id
    });
    cx.update_window(handle.into(), |_, window, cx| {
        workspace.update(cx, |ws, cx| ws.open_board(&id, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    id
}

fn tile_ids(workspace: &Entity<Workspace>, board: &str, cx: &App) -> Vec<String> {
    let ws = workspace.read(cx);
    let board = ws.data.boards.get(board).unwrap();
    board.tiles.iter().map(|t| t.id.clone()).collect()
}

fn board_tab(workspace: &Entity<Workspace>, cx: &App) -> Entity<crate::board::BoardTab> {
    let ws = workspace.read(cx);
    ws.tabs
        .active()
        .and_then(|t| t.board())
        .cloned()
        .expect("a board tab")
}

#[gpui_kit::test]
fn the_boards_panel_lists_the_databases_boards_and_opens_them(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let id = board_with_tiles(handle, &workspace, &["select 1"], cx);
    // Closed, then opened from the panel.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.remove_tab(ws.tabs.active_index(), window, cx)
        })
    });
    step(handle, cx, |window, cx| {
        window.click(button(Panel::Boards), cx)
    });
    step(handle, cx, |window, cx| {
        window.click(("board-row", 0usize), cx)
    });
    cx.update(|cx| {
        assert!(shows(&workspace, Panel::Boards, cx));
        let tab = board_tab(&workspace, cx);
        assert_eq!(tab.read(cx).title.as_ref(), "Signups");
        assert_eq!(tab.read(cx).board().id, id);
    });
    // One tab per board: opening it again shows the same one.
    let open = cx.update(|cx| workspace.read(cx).tabs.items().count());
    step(handle, cx, |window, cx| {
        window.click(("board-row", 0usize), cx)
    });
    cx.update(|cx| assert_eq!(workspace.read(cx).tabs.items().count(), open));
}

#[gpui_kit::test]
fn a_row_uses_its_full_width_until_it_is_hovered(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    board_with_tiles(handle, &workspace, &["select 1"], cx);
    step(handle, cx, |window, cx| {
        window.click(button(Panel::Boards), cx)
    });
    step(handle, cx, |window, _| {
        let row = window.find(("board-row", 0usize)).bounds();
        let tiles = window.find(("board-tiles", 0usize)).bounds();
        // Only the row's padding is left over: the hover buttons reserve no room.
        assert!(
            row.right() - tiles.right() <= px(12.),
            "tiles {tiles:?} in row {row:?}"
        );
    });
}

#[gpui_kit::test]
fn board_edit_mode_resizes_moves_and_removes_tiles(cx: &mut TestAppContext) {
    use tangul_core::board::Width;
    let (handle, workspace) = open(cx);
    let id = board_with_tiles(
        handle,
        &workspace,
        &["select 1", "select 2", "select 3"],
        cx,
    );
    let width = |cx: &mut TestAppContext| {
        cx.update(|cx| workspace.read(cx).data.boards.get(&id).unwrap().tiles[0].width)
    };
    // Not in edit mode: no handles.
    step(handle, cx, |window, _| {
        assert!(window.try_find(("tile-grip", 0usize)).is_none())
    });
    step(handle, cx, |window, cx| window.click("board-edit", cx));

    step(handle, cx, |window, cx| {
        window.click(("tile-width", 0usize), cx)
    });
    assert_eq!(width(cx), Width::Half);
    step(handle, cx, |window, cx| {
        window.click(("tile-width", 0usize), cx)
    });
    assert_eq!(width(cx), Width::Full);

    // Dragged onto the first tile: it takes its place.
    step(handle, cx, |window, cx| {
        window.drag_to(("tile-grip", 1usize), "tile-t1", cx)
    });
    cx.update(|cx| assert_eq!(tile_ids(&workspace, &id, cx), ["t2", "t1", "t3"]));

    // Opening a tile in a tab works in edit mode too.
    step(handle, cx, |window, cx| {
        window.click(("tile-open", 0usize), cx)
    });
    cx.update(|cx| assert!(workspace.read(cx).tabs.active_query().is_some()));
    cx.update(|cx| {
        workspace.update(cx, |ws, _| {
            let board = ws.tabs.items().position(|t| t.board().is_some()).unwrap();
            ws.tabs.set_active(board);
        })
    });

    step(handle, cx, |window, cx| {
        window.click(("tile-remove", 1usize), cx)
    });
    cx.update(|cx| {
        assert_eq!(tile_ids(&workspace, &id, cx), ["t2", "t3"]);
        // The tab shows the board as saved.
        let tab = board_tab(&workspace, cx);
        assert_eq!(tab.read(cx).board().tiles.len(), 2);
    });
}

#[gpui_kit::test]
fn a_table_on_a_board_scrolls_only_once_clicked(cx: &mut TestAppContext) {
    use gpui_kit::{ScrollDelta, point};
    use tangul_core::ResultSet;
    use tangul_engine::QueryOutput;
    let (handle, workspace) = open(cx);
    // Eight tables of one statement: taller than the window.
    board_with_tiles(handle, &workspace, &["select a"; 8], cx);
    let mut result = ResultSet::new(vec![ColumnInfo { name: "x".into() }]);
    let mut batch = RowBatch::default();
    for i in 0..300 {
        batch.push_cell(Some(&i.to_string()));
        batch.finish_row();
    }
    result.append(batch);
    let output = QueryOutput {
        results: vec![result],
        rows: Some(300),
        ..QueryOutput::default()
    };
    let board = cx.update(|cx| board_tab(&workspace, cx));
    step(handle, cx, |_, cx| {
        board.update(cx, |b, cx| b.show_results(vec![Ok(output)], cx))
    });
    step(handle, cx, |_, _| {});
    let table_y = |tile: &str, cx: &mut TestAppContext| {
        cx.update(|cx| {
            let result = board.read(cx).tile_result(tile).unwrap();
            result.read(cx).table_scroll_y(cx)
        })
    };
    let tiles_y = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| {
            window.find("board-tiles").bounds();
            window.find(("tile-body", 0usize)).bounds().origin.y
        })
        .unwrap()
    };
    let down = ScrollDelta::Pixels(point(px(0.), px(-40.)));
    // Locked: scrolling over the first table scrolls the board, not the table.
    let before = tiles_y(cx);
    step(handle, cx, |window, cx| {
        window.scroll(("tile-body", 0usize), down, cx)
    });
    step(handle, cx, |_, _| {});
    assert_eq!(table_y("t1", cx), px(0.));
    assert!(tiles_y(cx) < before, "the board scrolled");
    // On hover it says how to scroll it.
    step(handle, cx, |window, _| {
        assert!(window.try_find("tile-scroll-hint").is_some())
    });
    // A click unlocks it: now it scrolls.
    step(handle, cx, |window, cx| {
        window.click(("tile-body", 0usize), cx)
    });
    assert_eq!(
        cx.update(|cx| board.read(cx).unlocked_table().map(String::from)),
        Some("t1".into())
    );
    step(handle, cx, |window, cx| {
        window.scroll(("tile-body", 0usize), down, cx)
    });
    step(handle, cx, |_, _| {});
    assert!(table_y("t1", cx) < px(0.), "the unlocked table scrolled");
    // Scrolling elsewhere locks it again.
    step(handle, cx, |window, cx| {
        window.scroll(("tile-body", 1usize), down, cx)
    });
    step(handle, cx, |_, _| {});
    assert_eq!(
        cx.update(|cx| board.read(cx).unlocked_table().map(String::from)),
        None
    );
    assert_eq!(table_y("t2", cx), px(0.), "the other table stayed locked");
    // So does Esc.
    step(handle, cx, |window, cx| {
        window.click(("tile-body", 0usize), cx)
    });
    step(handle, cx, |window, cx| window.press("escape", cx));
    assert_eq!(
        cx.update(|cx| board.read(cx).unlocked_table().map(String::from)),
        None
    );
}

#[gpui_kit::test]
fn board_tiles_show_their_results_and_share_a_statement(cx: &mut TestAppContext) {
    use tangul_core::ResultSet;
    use tangul_engine::{QueryError, QueryOutput};
    let (handle, workspace) = open(cx);
    board_with_tiles(
        handle,
        &workspace,
        &["select a", "select b", "select a"],
        cx,
    );
    let rows = |n: usize| {
        let mut result = ResultSet::new(vec![ColumnInfo { name: "x".into() }]);
        let mut batch = RowBatch::default();
        for i in 0..n {
            batch.push_cell(Some(&i.to_string()));
            batch.finish_row();
        }
        result.append(batch);
        QueryOutput {
            results: vec![result],
            rows: Some(n as u64),
            ..QueryOutput::default()
        }
    };
    // One result per different statement: `select a`, then `select b`.
    let failed = QueryError {
        message: "boom".into(),
        position: None,
        proposal: None,
    };
    let tab = cx.update(|cx| board_tab(&workspace, cx));
    step(handle, cx, |_, cx| {
        tab.update(cx, |t, cx| {
            t.show_results(vec![Ok(rows(2)), Err(failed)], cx)
        })
    });
    cx.update(|cx| {
        let result = |tile: &str| tab.read(cx).tile_result(tile).unwrap();
        assert_eq!(result("t1").read(cx).row_count(cx), Some(2));
        assert_eq!(result("t3").read(cx).row_count(cx), Some(2));
        assert_eq!(result("t2").read(cx).row_count(cx), None);
    });
}

/// A tile's options with only how it is shown set.
fn shown_as(view: Option<tangul_core::chart::ChartView>) -> crate::board::TileOptions {
    crate::board::TileOptions {
        view,
        ..Default::default()
    }
}

#[gpui_kit::test]
fn a_tile_is_shown_as_the_chart_chosen_in_edit_mode(cx: &mut TestAppContext) {
    use tangul_core::ResultSet;
    use tangul_core::chart::{ChartStyle, ChartView};
    use tangul_engine::QueryOutput;
    let (handle, workspace) = open(cx);
    let id = board_with_tiles(handle, &workspace, &["select day, signups"], cx);
    let output = |columns: &[&str], rows: &[&[&str]]| {
        let mut result = ResultSet::new(
            columns
                .iter()
                .map(|c| ColumnInfo {
                    name: c.to_string(),
                })
                .collect(),
        );
        let mut batch = RowBatch::default();
        for row in rows {
            for cell in *row {
                batch.push_cell(Some(cell));
            }
            batch.finish_row();
        }
        result.append(batch);
        QueryOutput {
            results: vec![result],
            rows: Some(rows.len() as u64),
            ..QueryOutput::default()
        }
    };
    step(handle, cx, |window, cx| window.click("board-edit", cx));
    // The options only in edit mode.
    step(handle, cx, |window, _| {
        assert!(window.try_find(("tile-options", 0usize)).is_some())
    });
    let tab = cx.update(|cx| board_tab(&workspace, cx));
    // Not the default (bars for categories), so the pick has to come through.
    let areas = Some(ChartView::new(ChartStyle::Area));
    step(handle, cx, |_, cx| {
        tab.update(cx, |t, cx| t.set_tile_options("t1", shown_as(areas), cx))
    });
    cx.update(|cx| {
        let board = workspace.read(cx).data.boards.get(&id).unwrap().clone();
        assert_eq!(board.tiles[0].view, areas, "saved with the board");
    });
    let fits = output(&["day", "signups"], &[&["mon", "3"], &["tue", "5"]]);
    step(handle, cx, |_, cx| {
        tab.update(cx, |t, cx| t.show_results(vec![Ok(fits)], cx))
    });
    // Picked before the result: "all columns" of one is that one.
    step(handle, cx, |window, cx| {
        let result = tab.read(cx).tile_result("t1").unwrap();
        let shown = result.read(cx).chart_shown();
        assert_eq!(shown, Some(ChartView::new(ChartStyle::Area)));
        assert!(window.try_find(("tile-unfit", 0usize)).is_none());
    });
    // Stacked bars of one column: bars.
    let stacked = Some(ChartView::new(ChartStyle::StackedBars));
    step(handle, cx, |_, cx| {
        tab.update(cx, |t, cx| t.set_tile_options("t1", shown_as(stacked), cx))
    });
    step(handle, cx, |_, cx| {
        let result = tab.read(cx).tile_result("t1").unwrap();
        let shown = result.read(cx).chart_shown().map(|v| v.style);
        assert_eq!(shown, Some(ChartStyle::Bars));
    });
    // A result that can't be a chart: the table, and why.
    let text = output(&["day", "signups"], &[&["mon", "a lot"], &["tue", "5"]]);
    step(handle, cx, |_, cx| {
        tab.update(cx, |t, cx| t.show_results(vec![Ok(text)], cx))
    });
    step(handle, cx, |window, cx| {
        let result = tab.read(cx).tile_result("t1").unwrap();
        assert_eq!(result.read(cx).chart_shown(), None);
        assert!(window.try_find(("tile-unfit", 0usize)).is_some());
    });
}

#[gpui_kit::test]
fn a_tiles_options_set_its_lines_and_keep_its_title(cx: &mut TestAppContext) {
    use tangul_core::ResultSet;
    use tangul_core::chart::{ChartStyle, ChartView};
    use tangul_engine::QueryOutput;
    let (handle, workspace) = open(cx);
    let id = board_with_tiles(handle, &workspace, &["select day, signups"], cx);
    let tab = cx.update(|cx| board_tab(&workspace, cx));
    let line = Some(ChartView::new(ChartStyle::Line));
    let options = crate::board::TileOptions {
        title: "Tile 1".into(),
        ..shown_as(line)
    };
    step(handle, cx, |_, cx| {
        tab.update(cx, |t, cx| t.set_tile_options("t1", options, cx))
    });
    let mut result = ResultSet::new(
        ["day", "signups"]
            .map(|name| ColumnInfo { name: name.into() })
            .into(),
    );
    let mut batch = RowBatch::default();
    for row in [["mon", "3"], ["tue", "5"], ["wed", "4"]] {
        for cell in row {
            batch.push_cell(Some(cell));
        }
        batch.finish_row();
    }
    result.append(batch);
    let output = QueryOutput {
        results: vec![result],
        rows: Some(3),
        ..QueryOutput::default()
    };
    step(handle, cx, |_, cx| {
        tab.update(cx, |t, cx| t.show_results(vec![Ok(output)], cx))
    });
    // A tile's lines are its options', not a switch under its chart.
    step(handle, cx, |window, _| {
        assert!(window.try_find("chart-area").is_some());
        assert!(window.try_find("smooth-lines").is_none());
    });
    step(handle, cx, |window, cx| window.click("board-edit", cx));
    step(handle, cx, |window, cx| {
        window.click(("tile-options", 0usize), cx)
    });
    // Straight / smooth only for lines and areas: this one is a line.
    step(handle, cx, |window, cx| {
        window.click(("tile-lines", 1usize), cx)
    });
    // Missing values listed as NULL, for charts only.
    step(handle, cx, |window, cx| {
        window.click(("tile-missing", 1usize), cx)
    });
    step(handle, cx, |window, cx| window.click("save", cx));
    cx.update(|cx| {
        let board = workspace.read(cx).data.boards.get(&id).unwrap().clone();
        let tile = &board.tiles[0];
        assert!(tile.smooth && tile.missing_as_null, "saved with the board");
        assert_eq!((tile.title.as_str(), tile.view), ("Tile 1", line));
        let result = tab.read(cx).tile_result("t1").unwrap();
        assert!(result.read(cx).smooth_lines(), "drawn so");
    });
    // The table: neither lines nor missing values to choose.
    step(handle, cx, |_, cx| {
        tab.update(cx, |t, cx| t.set_tile_options("t1", shown_as(None), cx))
    });
    step(handle, cx, |window, cx| {
        window.click(("tile-options", 0usize), cx)
    });
    step(handle, cx, |window, _| {
        assert!(window.try_find("add-title").is_some(), "the dialog is open");
        assert!(window.try_find(("tile-lines", 0usize)).is_none());
        assert!(window.try_find(("tile-missing", 0usize)).is_none());
    });
}

#[gpui_kit::test]
fn add_to_board_makes_a_new_board_and_a_tile_opens_in_a_tab(cx: &mut TestAppContext) {
    use crate::board::Target;
    use tangul_service::boards;
    let (handle, workspace) = open(cx);
    cx.update(|cx| shop_with_ai_user(&workspace, None, cx));
    step(handle, cx, |window, cx| {
        let tile = boards::Edit::AddTile(boards::tile("Per day", "select 1", None));
        workspace.update(cx, |ws, cx| {
            ws.add_to_board("db", Target::New("Growth".into()), Some(tile), window, cx)
        })
    });
    let board = cx.update(|cx| {
        let board = board_tab(&workspace, cx).read(cx).board().clone();
        assert_eq!(board.name, "Growth");
        assert_eq!(board.database_id, "db");
        assert_eq!(board.tiles[0].title, "Per day");
        assert_eq!(workspace.read(cx).data.boards.for_database("db").len(), 1);
        board
    });
    // A tile opens its query in a tab, linked back to the tile.
    step(handle, cx, |window, cx| {
        window.click(("tile-open", 0usize), cx)
    });
    cx.update(|cx| {
        let query = workspace.read(cx).tabs.active_query().cloned().unwrap();
        assert_eq!(query.read(cx).title.as_ref(), "Per day");
        let link = query.read(cx).board_tile.clone().unwrap();
        assert_eq!((link.board, link.tile), (board.id, Some("t1".to_string())));
    });
}

#[gpui_kit::test]
fn a_held_tile_waits_until_its_query_runs_in_a_tab(cx: &mut TestAppContext) {
    use crate::query_tab::TabEvent;
    use std::collections::HashMap;
    use tangul_assist::lexer::Lexing;
    use tangul_core::board::AiCaller;
    use tangul_service::boards::{self, ByAi, Edit};
    let (handle, workspace) = open(cx);
    cx.update(|cx| shop_with_ai_user(&workspace, None, cx));
    let (id, revision) = workspace.update(cx, |ws, cx| {
        ws.connect("app", cx);
        let mut tile = boards::tile("Per day", "select 1", None);
        tile.description = "Signups per day.".into();
        let board = boards::create(&mut ws.data.boards, "db", "Signups").unwrap();
        let board = boards::apply(&mut ws.data.boards, &board.id, Edit::AddTile(tile)).unwrap();
        let edit = Edit::SetQuery {
            tile: "t1".into(),
            sql: "select * from big".into(),
            view: None,
        };
        let held = HashMap::from([("select * from big".into(), "heavy".into())]);
        let ai = ByAi {
            by: AiCaller::Mcp,
            lexing: Lexing::default(),
            held: &held,
        };
        let board = boards::apply_by_ai(
            &mut ws.data.boards,
            &board.id,
            &board.revision,
            vec![edit],
            &ai,
        )
        .unwrap();
        (board.id, board.revision)
    });
    let held = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let ws = workspace.read(cx);
            let board = ws.data.boards.get(&id).unwrap();
            (board.tiles[0].held().is_some(), board.revision.clone())
        })
    };
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.open_board(&id, window, cx))
    });
    assert_eq!(held(cx), (true, revision.clone()));
    // Shown: its open button pulses; the description is behind an (i).
    step(handle, cx, |window, cx| {
        assert!(board_tab(&workspace, cx).read(cx).shown > 0);
        assert!(window.try_find(("tile-info", 0usize)).is_some());
    });
    // The mark opens the query in a tab, not run; running it there releases the
    // tile, without a new revision.
    step(handle, cx, |window, cx| {
        window.click(("tile-ai", 0usize), cx)
    });
    let query = cx.update(|cx| workspace.read(cx).tabs.active_query().cloned().unwrap());
    cx.update(|cx| {
        assert!(query.read(cx).board_tile.is_some());
        assert!(!query.read(cx).is_running(cx));
    });
    step(handle, cx, |_, cx| {
        query.update(cx, |_, cx| {
            cx.emit(TabEvent::Run("select * from big".into()))
        })
    });
    assert_eq!(held(cx), (false, revision));
}

#[gpui_kit::test]
fn a_tiles_tab_saves_to_the_tile_and_a_new_one_adds_a_tile(cx: &mut TestAppContext) {
    use crate::board::BoardEvent;
    use crate::query_tab::TabEvent;
    let (handle, workspace) = open(cx);
    let id = board_with_tiles(handle, &workspace, &["select 1"], cx);
    let board = cx.update(|cx| board_tab(&workspace, cx));
    let open_tile = |cx: &mut TestAppContext| {
        step(handle, cx, |_, cx| {
            board.update(cx, |_, cx| {
                cx.emit(BoardEvent::OpenTile {
                    tile: "t1".into(),
                    title: "Tile 1".into(),
                    sql: "select 1".into(),
                    view: None,
                })
            })
        })
    };
    open_tile(cx);
    let (query, tabs) = cx.update(|cx| {
        let ws = workspace.read(cx);
        (
            ws.tabs.active_query().cloned().unwrap(),
            ws.tabs.items().count(),
        )
    });
    // One tab per tile; titled as the tile, with nothing to save yet.
    open_tile(cx);
    cx.update(|cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.tabs.items().count(), tabs);
        assert_eq!(ws.tabs.active_query(), Some(&query));
        assert_eq!(query.read(cx).title.as_ref(), "Tile 1");
        assert!(!query.read(cx).tile_changed(cx));
    });
    let sql_of_tile = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            workspace.read(cx).data.boards.get(&id).unwrap().tiles[0]
                .sql
                .clone()
        })
    };
    let save = |cx: &mut TestAppContext| {
        step(handle, cx, |_, cx| {
            query.update(cx, |_, cx| cx.emit(TabEvent::SaveToBoard))
        })
    };
    // Changed: unsaved until saved, then the tile has it.
    step(handle, cx, |window, cx| {
        QueryTab::insert_item(&query, " + 1", Vec::new(), window, cx)
    });
    cx.update(|cx| assert!(query.read(cx).tile_changed(cx)));
    save(cx);
    let saved = sql_of_tile(cx);
    assert_eq!(saved, "select 1 + 1");
    cx.update(|cx| assert!(!query.read(cx).tile_changed(cx)));
    // A write never goes on the board.
    step(handle, cx, |window, cx| {
        QueryTab::insert_item(&query, "; delete from users", Vec::new(), window, cx)
    });
    save(cx);
    assert_eq!(sql_of_tile(cx), saved);
    // Never pinned.
    let tab_id = cx.update(|cx| query.read(cx).id);
    cx.update(|cx| workspace.update(cx, |ws, cx| ws.toggle_tab_pin(tab_id, cx)));
    cx.update(|cx| assert!(workspace.read(cx).tabs.pinned().next().is_none()));

    // A new tile: written in a tab, added on the first save, titled as the tab.
    step(handle, cx, |_, cx| {
        board.update(cx, |_, cx| {
            cx.emit(BoardEvent::NewTileTab {
                title: "Orders".into(),
                sql: String::new(),
            })
        })
    });
    let new = cx.update(|cx| {
        let new = workspace.read(cx).tabs.active_query().cloned().unwrap();
        assert_ne!(new, query);
        assert_eq!(new.read(cx).title.as_ref(), "Orders");
        assert_eq!(new.read(cx).board_tile.as_ref().unwrap().tile, None);
        new
    });
    step(handle, cx, |window, cx| {
        new.update(cx, |t, cx| t.insert_sql("select 2", window, cx))
    });
    step(handle, cx, |_, cx| {
        new.update(cx, |_, cx| cx.emit(TabEvent::SaveToBoard))
    });
    cx.update(|cx| {
        let board = workspace.read(cx).data.boards.get(&id).unwrap().clone();
        assert_eq!(board.tiles.len(), 2);
        assert_eq!(board.tiles[1].title, "Orders");
        assert_eq!(board.tiles[1].sql, "select 2");
        let link = new.read(cx).board_tile.clone().unwrap();
        assert_eq!(link.tile.as_deref(), Some(board.tiles[1].id.as_str()));
        assert!(!new.read(cx).tile_changed(cx));
    });
}

#[gpui_kit::test]
fn board_links_open_what_they_point_to_and_say_when_it_is_gone(cx: &mut TestAppContext) {
    use tangul_core::board::{Link, LinkTo};
    use tangul_core::chart::ChartView;
    use tangul_data::local::Bookmark;
    use tangul_service::boards::Edit;
    let (handle, workspace) = open(cx);
    let id = board_with_tiles(handle, &workspace, &[], cx);
    let bars = ChartView::from_key("bars");
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            let bookmark = Bookmark {
                id: "bm".into(),
                name: "Orders per day".into(),
                sql: "select 2".into(),
                database_id: Some("db".into()),
                ..Default::default()
            };
            ws.data.local.upsert_bookmark(&bookmark, "fp").unwrap();
            let link = |label: &str, to| Link {
                label: label.into(),
                to,
            };
            let links = vec![
                link("Orders", LinkTo::Bookmark("bm".into())),
                link(
                    "By plan",
                    LinkTo::Query {
                        sql: "select 3".into(),
                        view: bars,
                    },
                ),
                link("Old board", LinkTo::Board("gone".into())),
            ];
            ws.edit_board(&id, Edit::SetLinks(links), window, cx);
            ws.check_board_links(cx);
        })
    });
    let tabs = |cx: &mut TestAppContext| cx.update(|cx| workspace.read(cx).tabs.items().count());
    let before = tabs(cx);

    // A query opens in a new tab, shown as it was set.
    step(handle, cx, |window, cx| {
        window.click(("board-link", 1usize), cx)
    });
    cx.update(|cx| {
        let query = workspace.read(cx).tabs.active_query().cloned().unwrap();
        assert_eq!(query.read(cx).title.as_ref(), "By plan");
        assert_eq!(query.read(cx).sql(cx), "select 3");
        assert_eq!(query.read(cx).chart_view(cx), bars);
    });

    // A bookmark opens as the bookmark.
    let show_board = |cx: &mut TestAppContext| {
        step(handle, cx, |window, cx| {
            workspace.update(cx, |ws, cx| ws.open_board(&id, window, cx))
        })
    };
    show_board(cx);
    step(handle, cx, |window, cx| {
        window.click(("board-link", 0usize), cx)
    });
    cx.update(|cx| {
        let query = workspace.read(cx).tabs.active_query().cloned().unwrap();
        assert_eq!(query.read(cx).title.as_ref(), "Orders per day");
        assert_eq!(query.read(cx).bookmark_id.as_deref(), Some("bm"));
    });

    // A board that is gone: the link says so and opens nothing.
    show_board(cx);
    let opened = tabs(cx);
    assert_eq!(opened, before + 2);
    step(handle, cx, |window, cx| {
        window.click(("board-link", 2usize), cx)
    });
    cx.update(|cx| {
        assert_eq!(workspace.read(cx).tabs.items().count(), opened);
        assert!(board_tab(&workspace, cx).read(cx).is_broken(2));
        assert!(!board_tab(&workspace, cx).read(cx).is_broken(0));
    });
}

#[gpui_kit::test]
fn add_to_board_as_a_link(cx: &mut TestAppContext) {
    use crate::board::Target;
    use tangul_core::board::{Link, LinkTo};
    use tangul_service::boards::Edit;
    let (handle, workspace) = open(cx);
    cx.update(|cx| shop_with_ai_user(&workspace, None, cx));
    step(handle, cx, |window, cx| {
        let link = Edit::AddLink(Link {
            label: "Raw rows".into(),
            to: LinkTo::Query {
                sql: "select 1".into(),
                view: None,
            },
        });
        workspace.update(cx, |ws, cx| {
            ws.add_to_board("db", Target::New("Growth".into()), Some(link), window, cx)
        })
    });
    cx.update(|cx| {
        let board = board_tab(&workspace, cx).read(cx).board().clone();
        assert!(board.tiles.is_empty());
        assert_eq!(board.links[0].label, "Raw rows");
    });
}

#[gpui_kit::test]
fn board_details_keep_links_without_showing_where_they_point(cx: &mut TestAppContext) {
    use tangul_core::board::{Link, LinkTo};
    use tangul_service::boards::Edit;
    let (handle, workspace) = open(cx);
    let id = board_with_tiles(handle, &workspace, &[], cx);
    let links = vec![
        Link {
            label: "Epic".into(),
            to: LinkTo::Url("https://example.com/epic".into()),
        },
        Link {
            label: "Other".into(),
            to: LinkTo::Board("gone".into()),
        },
    ];
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.edit_board(&id, Edit::SetLinks(links.clone()), window, cx)
        })
    });
    step(handle, cx, |window, cx| window.click("board-edit", cx));
    step(handle, cx, |window, cx| window.click("board-details", cx));
    step(handle, cx, |window, _| {
        assert!(
            window.try_find("board-links").is_some(),
            "the dialog is open"
        );
    });
    step(handle, cx, |window, cx| window.click("save", cx));
    cx.update(|cx| {
        let board = workspace.read(cx).data.boards.get(&id).unwrap().clone();
        assert_eq!(board.links, links);
    });
}

#[gpui_kit::test]
fn add_tile_offers_bookmarks_and_recent_queries(cx: &mut TestAppContext) {
    use tangul_data::local::{Bookmark, HistoryEntry, NewHistory, Source};
    let (handle, workspace) = open(cx);
    let id = board_with_tiles(handle, &workspace, &[], cx);
    cx.update(|cx| {
        workspace.update(cx, |ws, _| {
            let bookmark = Bookmark {
                id: "bm".into(),
                name: "Orders per day".into(),
                sql: "select 2".into(),
                database_id: Some("db".into()),
                ..Default::default()
            };
            ws.data.local.upsert_bookmark(&bookmark, "fp").unwrap();
            for (at, sql) in [(1, "select 5"), (2, "select 6"), (3, "select 5")] {
                ws.data
                    .local
                    .add_history(&NewHistory {
                        database_id: "db",
                        user_id: "app",
                        sql,
                        fingerprint: sql,
                        entry: HistoryEntry {
                            sql: sql.into(),
                            source: Source::App,
                            started_at: at,
                            duration_ms: 1,
                            rows: Some(1),
                            error: None,
                        },
                    })
                    .unwrap();
            }
        })
    });
    cx.update(|cx| {
        let choices = board_tab(&workspace, cx).read(cx).choices(cx);
        assert_eq!(choices.bookmarks[0].sql, "select 2");
        // Newest first, each query once.
        assert_eq!(choices.history, ["select 5", "select 6"]);
        // No assistant set up: no "Ask AI".
        assert!(!choices.ai);
        assert!(choices.boards.iter().all(|(b, _)| *b != id));
    });
}

#[gpui_kit::test]
fn an_answer_to_ask_ai_goes_onto_the_board_it_was_asked_from(cx: &mut TestAppContext) {
    use crate::board::BoardEvent;
    let (handle, workspace) = open(cx);
    let id = board_with_tiles(handle, &workspace, &["select 1"], cx);
    let tab = cx.update(|cx| board_tab(&workspace, cx));
    step(handle, cx, |_, cx| {
        tab.update(cx, |_, cx| {
            cx.emit(BoardEvent::AskAi("Signups per day".into()))
        })
    });
    cx.update(|cx| assert!(shows(&workspace, Panel::Assistant, cx)));
    // "Add to board" on the answer's SQL: the dialog has that board chosen.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.add_answer_to_board("select 9", window, cx))
    });
    step(handle, cx, |window, cx| window.click("add", cx));
    cx.update(|cx| {
        let board = workspace.read(cx).data.boards.get(&id).unwrap().clone();
        assert_eq!(board.tiles.len(), 2);
        assert_eq!(board.tiles[1].title, "Signups per day");
        assert_eq!(board.tiles[1].sql, "select 9");
    });
}

#[gpui_kit::test]
fn enter_in_the_new_board_dialog_creates_the_board(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    cx.update(|cx| shop_with_ai_user(&workspace, None, cx));
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.new_board(window, cx))
    });
    step(handle, cx, |window, cx| window.click("new-board-name", cx));
    step(handle, cx, |window, cx| window.input("Growth", cx));
    step(handle, cx, |window, cx| window.press("enter", cx));
    step(handle, cx, |window, cx| {
        assert!(window.try_find("add").is_none(), "closed");
        let boards = workspace.read(cx).data.boards.for_database("db");
        assert_eq!(boards.len(), 1, "created");
        assert_eq!(boards[0].name, "Growth");
    });
    // Without a name: the dialog stays, with the reason.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.new_board(window, cx))
    });
    step(handle, cx, |window, cx| window.click("new-board-name", cx));
    step(handle, cx, |window, cx| window.press("enter", cx));
    step(handle, cx, |window, cx| {
        assert!(window.try_find("add").is_some(), "still open");
        assert_eq!(workspace.read(cx).data.boards.for_database("db").len(), 1);
    });
}

/// Databases `db1` (user `u1`) and `db2` (user `u2`), none shown yet.
fn two_databases(workspace: &Entity<Workspace>, cx: &mut App) {
    use tangul_core::{Database, DbUser, DriverKind, TlsMode};
    workspace.update(cx, |ws, _| {
        for n in [1, 2] {
            ws.data.profiles.databases.push(Database {
                id: format!("db{n}"),
                name: format!("shop{n}"),
                driver: DriverKind::Postgres,
                host: "localhost".into(),
                port: 5432,
                database: format!("shop{n}"),
                tls: TlsMode::Disable,
                users: vec![DbUser {
                    id: format!("u{n}"),
                    user: format!("u{n}"),
                }],
                ssh: None,
                assistant_user: None,
                ai_values: Default::default(),
                ai_access: Default::default(),
                ai_tools: true,
                editor_values: true,
            });
        }
    });
}

fn show_db(workspace: &Entity<Workspace>, n: u8, window: &mut Window, cx: &mut App) {
    workspace.update(cx, |ws, cx| {
        ws.select_user(format!("db{n}"), format!("u{n}"), window, cx)
    });
}

/// The shown tabs' titles, `*` marking the pinned ones.
fn tab_titles(workspace: &Entity<Workspace>, cx: &App) -> Vec<String> {
    let ws = workspace.read(cx);
    ws.tabs
        .items()
        .enumerate()
        .map(|(ix, t)| {
            let pin = if ws.tabs.is_pinned(ix) { "*" } else { "" };
            format!("{pin}{}", t.title(cx))
        })
        .collect()
}

fn titled_tab(
    workspace: &Entity<Workspace>,
    sql: &str,
    title: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<QueryTab> {
    let tab = workspace.update(cx, |ws, cx| ws.add_tab(sql, window, cx));
    tab.update(cx, |t, _| t.title = title.to_string().into());
    tab
}

#[gpui_kit::test]
fn each_database_has_its_own_tabs(cx: &mut TestAppContext) {
    use crate::ai_settings::Page;
    let (handle, workspace) = open(cx);
    cx.update(|cx| two_databases(&workspace, cx));
    step(handle, cx, |window, cx| {
        show_db(&workspace, 1, window, cx);
        titled_tab(&workspace, "select 1", "one", window, cx);
        titled_tab(&workspace, "select 2", "two", window, cx);
        workspace.update(cx, |ws, cx| {
            ws.open_ai_settings(Page::Assistant, window, cx)
        });
    });
    // The other database: none of the first one's tabs; the AI settings go along.
    step(handle, cx, |window, cx| show_db(&workspace, 2, window, cx));
    cx.update(|cx| assert_eq!(tab_titles(&workspace, cx), ["AI settings"]));
    step(handle, cx, |window, cx| {
        titled_tab(&workspace, "select 3", "three", window, cx);
    });
    // Back: the first database's tabs as they were, and only those.
    step(handle, cx, |window, cx| show_db(&workspace, 1, window, cx));
    cx.update(|cx| assert_eq!(tab_titles(&workspace, cx), ["one", "two", "AI settings"]));
    step(handle, cx, |window, cx| show_db(&workspace, 2, window, cx));
    cx.update(|cx| {
        assert_eq!(tab_titles(&workspace, cx), ["three", "AI settings"]);
        // Both databases' query tabs are still there (a bookmark rename reaches them).
        assert_eq!(workspace.read(cx).all_query_tabs().len(), 3);
    });
}

#[gpui_kit::test]
fn pinned_tabs_are_kept_per_database(cx: &mut TestAppContext) {
    use crate::ai_settings::Page;
    use tangul_core::chart::{ChartStyle, ChartView};
    use tangul_core::pinned::PinnedTab;
    use tangul_service::boards;
    let (handle, workspace) = open(cx);
    cx.update(|cx| two_databases(&workspace, cx));
    let board = cx.update(|cx| {
        workspace.update(cx, |ws, _| {
            boards::create(&mut ws.data.boards, "db1", "Growth")
                .unwrap()
                .id
        })
    });
    let bars = Some(ChartView::new(ChartStyle::Bars));
    let pin = |workspace: &Entity<Workspace>, cx: &mut App| {
        workspace.update(cx, |ws, cx| {
            let id = ws.tabs.active().unwrap().id(cx);
            ws.toggle_tab_pin(id, cx);
        })
    };
    let query = step(handle, cx, |window, cx| {
        show_db(&workspace, 1, window, cx);
        let query = titled_tab(&workspace, "select 1", "Signups", window, cx);
        query.update(cx, |t, cx| t.set_chart_view(bars, cx));
        pin(&workspace, cx);
        titled_tab(&workspace, "select 9", "scratch", window, cx);
        workspace.update(cx, |ws, cx| ws.open_board(&board, window, cx));
        pin(&workspace, cx);
        workspace.update(cx, |ws, cx| {
            ws.open_ai_settings(Page::Assistant, window, cx)
        });
        pin(&workspace, cx);
        query
    });
    let saved =
        |cx: &mut TestAppContext| cx.update(|cx| workspace.read(cx).data.local.pinned_tabs("db1"));
    let signups = |sql: &str| PinnedTab::Query {
        title: "Signups".into(),
        sql: sql.into(),
        user_id: Some("u1".into()),
        bookmark_id: None,
        view: bars,
    };
    // Only query and board tabs are kept, in order.
    assert_eq!(
        saved(cx),
        [
            signups("select 1"),
            PinnedTab::Board {
                board_id: board.clone()
            }
        ]
    );
    // An edit is saved after a pause; passwords never are.
    step(handle, cx, |window, cx| {
        QueryTab::insert_item(
            &query,
            "; create role x password 'secret'",
            Vec::new(),
            window,
            cx,
        )
    });
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    let PinnedTab::Query { sql, .. } = &saved(cx)[0] else {
        panic!("the query first");
    };
    assert!(
        sql.starts_with("select 1; create role x") && !sql.contains("secret"),
        "{sql}"
    );

    // What a previous run kept for db2 comes back the first time it is shown:
    // pinned, in order; a board that is gone is skipped.
    cx.update(|cx| {
        let ws = workspace.read(cx);
        ws.data.local.set_pinned_tabs(
            "db2",
            &[
                PinnedTab::Board {
                    board_id: "gone".into(),
                },
                PinnedTab::Query {
                    title: "Orders".into(),
                    sql: "select 2".into(),
                    user_id: Some("nobody".into()),
                    bookmark_id: Some("gone".into()),
                    view: bars,
                },
            ],
        );
    });
    step(handle, cx, |window, cx| show_db(&workspace, 2, window, cx));
    cx.update(|cx| {
        assert_eq!(tab_titles(&workspace, cx), ["*Orders", "*AI settings"]);
        let ws = workspace.read(cx);
        let tab = ws.tabs.get(0).and_then(|t| t.query()).unwrap().read(cx);
        assert_eq!(tab.sql(cx), "select 2");
        assert_eq!(tab.chart_view(cx), bars);
        assert_eq!(tab.bookmark_id, None);
    });
    // Unpinning takes it off the list; showing db2 again doesn't bring it back.
    cx.update(|cx| {
        workspace.update(cx, |ws, _| ws.tabs.set_active(0));
        pin(&workspace, cx);
    });
    cx.update(|cx| assert!(workspace.read(cx).data.local.pinned_tabs("db2").is_empty()));
    step(handle, cx, |window, cx| show_db(&workspace, 1, window, cx));
    cx.update(|cx| {
        assert_eq!(
            tab_titles(&workspace, cx),
            ["*Signups", "*Growth", "*AI settings", "scratch"]
        )
    });
    step(handle, cx, |window, cx| show_db(&workspace, 2, window, cx));
    cx.update(|cx| assert_eq!(tab_titles(&workspace, cx), ["*AI settings", "Orders"]));
}

#[gpui_kit::test]
fn an_empty_tab_shows_hints_until_something_is_typed(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = cx.update(|cx| {
        handle
            .update(cx, |_, window, cx| {
                workspace.update(cx, |ws, cx| ws.add_tab("", window, cx))
            })
            .unwrap()
    });
    cx.update(|cx| assert!(tab.read(cx).hints_shown(cx)));
    step(handle, cx, |window, cx| {
        tab.update(cx, |t, cx| t.insert_sql("select 1", window, cx))
    });
    cx.update(|cx| assert!(!tab.read(cx).hints_shown(cx)));
}

#[gpui_kit::test]
fn a_settings_file_is_upgraded_or_reverted_in_the_editor_unsaved(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let dir = std::env::temp_dir().join(format!("tangul-file-tab-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("db1.json");
    let old = r#"{"ai": {"content_blocking": {"redact": ["..company_id"]}}}"#;
    std::fs::write(&path, old).unwrap();
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.open_file(
                path.clone(),
                crate::file_tab::FileKind::Database,
                None,
                window,
                cx,
            )
        })
    });
    let tab = workspace.read_with(cx, |ws, _| {
        ws.tabs.active().and_then(|t| t.file()).cloned().unwrap()
    });
    // Named for what it is, not by its file name.
    assert_eq!(tab.read_with(cx, |t, _| t.title.clone()), "DB settings");
    let parsed = |cx: &mut TestAppContext| -> tangul_core::ai_view::DatabaseSettings {
        let text = tab.read_with(cx, |t, cx| t.text(cx));
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
    };

    step(handle, cx, |window, cx| window.click("upgrade-file", cx));
    assert_eq!(parsed(cx).ai.content_blocking.redact, ["..company_id"]);
    assert!(tab.read_with(cx, |t, cx| t.has_unsaved_changes(cx)));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        old,
        "not saved yet"
    );

    step(handle, cx, |window, cx| window.click("revert-file", cx));
    assert_eq!(parsed(cx), Default::default());
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui_kit::test]
fn a_database_file_marks_explains_and_hints_its_patterns(cx: &mut TestAppContext) {
    use tangul_assist::dialect::{Namespace, dialect_for};
    use tangul_assist::schema::SchemaIndex;
    use tangul_core::{ColumnMeta, ConnId, DriverKind, SchemaInfo, TableInfo};

    let (handle, workspace) = open(cx);
    let dir = std::env::temp_dir().join(format!("tangul-rules-tab-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("db1.json");
    let text = r#"{"ai": {"content_blocking": {"redact": ["users", "..nope"], "hide": []}}}"#;
    std::fs::write(&path, text).unwrap();
    let info = SchemaInfo {
        tables: vec![TableInfo {
            schema: "public".into(),
            name: "users".into(),
            ..Default::default()
        }],
        columns: vec![ColumnMeta {
            schema: "public".into(),
            table: "users".into(),
            name: "email".into(),
            data_type: "text".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            let schema = SchemaIndex::new(info, dialect_for(DriverKind::Postgres), None);
            ws.knowledge
                .set_schema("u1", "db1", ConnId(1), Arc::new(schema));
            let database = crate::file_tab::DatabaseFile {
                id: "db1".into(),
                knowledge: ws.knowledge.clone(),
                namespace: Namespace::Schema,
            };
            ws.open_file(
                path.clone(),
                crate::file_tab::FileKind::Database,
                Some(database),
                window,
                cx,
            )
        })
    });
    let tab = workspace.read_with(cx, |ws, _| {
        ws.tabs.active().and_then(|t| t.file()).cloned().unwrap()
    });
    let marked = tab.read_with(cx, |t, cx| t.marked(cx));
    assert_eq!(marked.len(), 2, "{marked:?}");
    assert!(marked[0].1.contains("has no dot"), "{marked:?}");
    assert!(marked[1].1.contains("matches no column"), "{marked:?}");

    // A quote in the empty list gets its pair, and the parts show as a hint that
    // Tab leaves alone.
    let inside = text.find("[]").unwrap() + 1;
    step(handle, cx, |window, cx| {
        tab.update(cx, |t, cx| t.place_cursor(inside, window, cx))
    });
    step(handle, cx, |window, cx| window.input("\"", cx));
    cx.run_until_parked();
    let typed = tab.read_with(cx, |t, cx| t.text(cx));
    assert!(typed.contains(r#""hide": [""]"#), "{typed}");
    assert!(tab.read_with(cx, |t, cx| t.hint_shown(cx)));
    step(handle, cx, |window, cx| window.press("tab", cx));
    assert_eq!(
        tab.read_with(cx, |t, cx| t.text(cx)),
        typed,
        "Tab inserts nothing"
    );
    // Typing the closing quote steps over it, and the hint stays in the pattern.
    step(handle, cx, |window, cx| window.input("\"", cx));
    cx.run_until_parked();
    assert_eq!(tab.read_with(cx, |t, cx| t.text(cx)), typed);
    assert!(!tab.read_with(cx, |t, cx| t.hint_shown(cx)));
    step(handle, cx, |window, cx| window.press("left", cx));

    // A letter: the database's names for the part.
    step(handle, cx, |window, cx| window.input("pub", cx));
    cx.run_until_parked();
    assert!(tab.read_with(cx, |t, cx| t.text(cx)).contains(r#"["pub"]"#));
    let _ = std::fs::remove_dir_all(&dir);
}

/// MySQL database `db` (`shop`, user `app`) kept in `dir`, connected, its tab open
/// on `sql`; `ai_tools`: offered to AI tools.
fn mysql_shop_tab(
    handle: WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    dir: &std::path::Path,
    ai_tools: bool,
    sql: &str,
    cx: &mut TestAppContext,
) -> Entity<QueryTab> {
    use tangul_core::{Database, DbUser, DriverKind, TlsMode};
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.data.profiles = tangul_data::profiles::Profiles::in_memory_at(
                dir,
                vec![Database {
                    id: "db".into(),
                    name: "shop".into(),
                    driver: DriverKind::Mysql,
                    host: "localhost".into(),
                    port: 3306,
                    database: "shop".into(),
                    tls: TlsMode::Disable,
                    users: vec![DbUser {
                        id: "app".into(),
                        user: "app".into(),
                    }],
                    ssh: None,
                    assistant_user: None,
                    ai_values: Default::default(),
                    ai_access: Default::default(),
                    ai_tools,
                    editor_values: true,
                }],
            );
            ws.connect("app", cx);
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            ws.open_sql("Items", sql, window, cx);
            ws.tabs.active_query().unwrap().clone()
        })
    })
}

#[gpui_kit::test]
fn a_query_marked_ai_view_runs_as_ai_tools_run_it_never_as_you(cx: &mut TestAppContext) {
    use crate::query_tab::TabEvent;
    let (handle, workspace) = open(cx);
    let dir = std::env::temp_dir().join(format!("tangul-ai-view-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sql = "-- ai view\nselect * from items";
    let error = |tab: &Entity<QueryTab>, cx: &mut TestAppContext| {
        cx.update(|cx| tab.read(cx).results().read(cx).error())
    };
    // Not offered to AI tools: what they would get is that refusal.
    let tab = mysql_shop_tab(handle, &workspace, &dir, false, sql, cx);
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.on_tab_event(&tab, &TabEvent::Run(sql.into()), window, cx);
            assert!(ws.router.is_idle(), "nothing ran as you");
        })
    });
    let e = error(&tab, cx).unwrap();
    assert!(
        e.starts_with("AI tools would get:") && e.contains("isn't offered"),
        "{e}"
    );

    // Offered: through the registry's run_readonly on the AI connection (the
    // engine here answers nothing, so the read fails), never on your session.
    let tab = mysql_shop_tab(handle, &workspace, &dir, true, sql, cx);
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.on_tab_event(&tab, &TabEvent::Run(sql.into()), window, cx);
            assert!(ws.router.is_idle(), "nothing ran as you");
        })
    });
    cx.run_until_parked();
    let e = error(&tab, cx).expect("an answer from the AI tools' path");
    assert!(e.starts_with("AI tools would get:"), "{e}");
    assert!(!e.contains("isn't offered"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui_kit::test]
fn what_ai_tools_got_is_shown_as_is_and_cant_be_refined(cx: &mut TestAppContext) {
    use tangul_ai::ToolOutput;
    use tangul_assist::ai_view::REDACTED;
    let (handle, workspace) = open(cx);
    let dir = std::env::temp_dir().join(format!("tangul-ai-got-{}", std::process::id()));
    let sql = "-- ai view\nselect * from items";
    let tab = mysql_shop_tab(handle, &workspace, &dir, true, sql, cx);
    // As run_readonly hands it to AI tools: `secret` hidden, `metadata` redacted.
    let output = ToolOutput {
        data: serde_json::json!({
            "columns": ["id", "metadata"],
            "rows": [["1", REDACTED], ["2", null]],
            "truncated": false,
        }),
        text: String::new(),
        rows: Some(2),
    };
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            let query = QueryId(ws.next_id());
            ws.show_ai_view(&tab, query, sql, Ok((output, Duration::ZERO)), window, cx);
        })
    });
    cx.update(|cx| {
        let results = tab.read(cx).results().read(cx);
        assert_eq!(results.columns(cx), ["id", "metadata"]);
        assert_eq!(results.cell(0, 1, cx).as_deref(), Some(REDACTED));
        assert_eq!(results.cell(1, 1, cx), None);
        assert!(!results.is_refinable(), "sorting would run as you");
    });
}

#[gpui_kit::test]
fn removing_a_database_asks_first_then_deletes_it_with_its_tabs_and_data(cx: &mut TestAppContext) {
    use tangul_service::boards;
    let (handle, workspace) = open(cx);
    cx.update(|cx| two_databases(&workspace, cx));
    let board = cx.update(|cx| {
        workspace.update(cx, |ws, _| {
            boards::create(&mut ws.data.boards, "db1", "Growth")
                .unwrap()
                .id
        })
    });
    step(handle, cx, |window, cx| {
        show_db(&workspace, 2, window, cx);
        titled_tab(&workspace, "select 2", "two", window, cx);
        show_db(&workspace, 1, window, cx);
        titled_tab(&workspace, "select 1", "one", window, cx);
        workspace.update(cx, |ws, cx| {
            let id = ws.tabs.active().unwrap().id(cx);
            ws.toggle_tab_pin(id, cx);
            ws.open_board(&board, window, cx);
        });
    });
    cx.update(|cx| {
        let local = &workspace.read(cx).data.local;
        local.set_favorite("db1", "public", "t", true).unwrap();
        assert!(!local.pinned_tabs("db1").is_empty());
    });
    // From the database's row in the switcher, asked first: cancelling keeps
    // everything, and the row's button doesn't show the database it is on.
    step(handle, cx, |window, cx| window.click("db-switcher", cx));
    step(handle, cx, |window, cx| {
        window.click(("remove-database", 1usize), cx)
    });
    cx.update(|cx| assert_eq!(workspace.read(cx).active_db.as_deref(), Some("db1")));
    step(handle, cx, |window, cx| {
        window.click("cancel-remove-database", cx)
    });
    cx.update(|cx| assert!(workspace.read(cx).data.profiles.database("db2").is_some()));
    step(handle, cx, |window, cx| window.click("db-switcher", cx));
    step(handle, cx, |window, cx| {
        window.click(("remove-database", 0usize), cx)
    });
    step(handle, cx, |window, cx| {
        window.click("confirm-remove-database", cx)
    });
    cx.update(|cx| {
        let ws = workspace.read(cx);
        assert!(ws.data.profiles.database("db1").is_none());
        // The other database is shown, with its own tabs.
        assert_eq!(ws.active_db.as_deref(), Some("db2"));
        assert_eq!(tab_titles(&workspace, cx), ["two"]);
        assert_eq!(ws.all_query_tabs().len(), 1);
        assert!(!ws.conns.contains_key("u1"));
        assert!(
            ws.connections
                .get(tangul_service::connections::Purpose::Tab, "u1")
                .is_none()
        );
        assert!(ws.data.boards.get(&board).is_none());
        assert!(ws.data.local.pinned_tabs("db1").is_empty());
        assert!(ws.data.local.favorites("db1").is_empty());
        assert!(ws.knowledge.user("u1").is_none());
    });
    // The last one: nothing is shown.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.remove_database("db2", window, cx))
    });
    cx.update(|cx| {
        let ws = workspace.read(cx);
        assert!(ws.data.profiles.databases.is_empty());
        assert_eq!(ws.active_db, None);
        assert!(ws.tabs.is_empty());
    });
}

#[gpui_kit::test]
fn a_double_click_renames_a_tab_where_its_title_is(cx: &mut TestAppContext) {
    use tangul_data::local::Bookmark;
    let (handle, workspace) = open(cx);
    let tab = step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.add_tab("select 1", window, cx))
    });
    let id = cx.update(|cx| tab.read(cx).id.0 as usize);
    let title = |cx: &mut TestAppContext| cx.update(|cx| tab.read(cx).title.to_string());
    let before = title(cx);
    // Esc keeps the title.
    step(handle, cx, |window, cx| {
        window.double_click(("tab-menu", id), cx)
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("tab-rename").visible());
        window.input("Nope", cx);
        window.press("escape", cx);
    });
    step(handle, cx, |window, _| {
        assert!(window.try_find("tab-rename").is_none())
    });
    assert_eq!(title(cx), before);
    // Enter keeps the new one (the old one is selected, so typing replaces it).
    step(handle, cx, |window, cx| {
        window.double_click(("tab-menu", id), cx)
    });
    step(handle, cx, |window, cx| {
        window.input("Sales", cx);
        window.press("enter", cx);
    });
    step(handle, cx, |window, _| {
        assert!(window.try_find("tab-rename").is_none())
    });
    assert_eq!(title(cx), "Sales");
    // An empty title isn't one.
    step(handle, cx, |window, cx| {
        window.double_click(("tab-menu", id), cx)
    });
    step(handle, cx, |window, cx| {
        window.press("backspace", cx);
        window.press("enter", cx);
    });
    assert_eq!(title(cx), "Sales");
    // A bookmarked tab's title is its bookmark's name: both change.
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            let bookmark = Bookmark {
                id: "bm".into(),
                name: "Sales".into(),
                sql: "select 1".into(),
                database_id: Some("db".into()),
                ..Default::default()
            };
            ws.data.local.upsert_bookmark(&bookmark, "fp").unwrap();
            tab.update(cx, |t, _| t.bookmark_id = Some("bm".into()));
        })
    });
    step(handle, cx, |window, cx| {
        window.double_click(("tab-menu", id), cx)
    });
    step(handle, cx, |window, cx| {
        window.input("Revenue", cx);
        window.press("enter", cx);
    });
    assert_eq!(title(cx), "Revenue");
    let name = cx.update(|cx| workspace.read(cx).data.local.bookmark("bm").unwrap().name);
    assert_eq!(name, "Revenue");
}

/// What the grid of `tab` has marked, as (rows, columns) of the loaded `n` rows.
fn marked(tab: &Entity<QueryTab>, n: usize, cx: &App) -> (Vec<usize>, Vec<usize>) {
    let mark = tab.read(cx).results().read(cx).mark(cx);
    (mark.rows(n), mark.cols())
}

fn grid_rows() -> [[Option<&'static str>; 2]; 4] {
    [
        [Some("1"), Some("one")],
        [Some("2"), Some("two")],
        [Some("3"), Some("three")],
        [Some("4"), None],
    ]
}

#[gpui_kit::test]
fn clicks_mark_cells_rectangles_and_toggle_rows(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &grid_rows(), cx);
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    step(handle, cx, |window, cx| {
        click_cell(window, 1, 0, Modifiers::default(), cx)
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![1], vec![0]));
        click_cell(window, 3, 1, shift, cx);
    });
    step(handle, cx, |window, cx| {
        // The rectangle between the cells.
        assert_eq!(marked(&tab, 4, cx), (vec![1, 2, 3], vec![0, 1]));
        click_cell(window, 2, 0, Modifiers::secondary_key(cx), cx);
    });
    step(handle, cx, |_, cx| {
        // ⌘-click takes the row out.
        assert_eq!(marked(&tab, 4, cx), (vec![1, 3], vec![0, 1]));
    });
}

#[gpui_kit::test]
fn paging_keeps_the_mark_and_a_submitted_sort_or_filter_clears_it(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_result(handle, &workspace, &grid_rows(), true, cx);
    step(handle, cx, |window, cx| {
        click_cell(window, 1, 1, Modifiers::default(), cx)
    });
    let results = tab.read_with(cx, |t, _| t.results().clone());
    step(handle, cx, |_, cx| {
        // The next page arrives.
        results.update(cx, |r, cx| {
            r.started_derived(QueryId(2), true, cx);
            let mut batch = RowBatch::default();
            batch.push_cell(Some("5"));
            batch.push_cell(Some("five"));
            batch.finish_row();
            r.on_query_event(QueryEvent::Exec(ExecEvent::Rows(batch)), cx);
        });
        assert_eq!(marked(&tab, 5, cx), (vec![1], vec![1]));
        // A sort or filter was sent: other rows come.
        results.update(cx, |r, cx| r.started_derived(QueryId(3), false, cx));
        assert_eq!(marked(&tab, 5, cx), (vec![], vec![]));
    });
}

/// A left click on the element `id` with `modifiers` held, at its center.
fn click_with(window: &mut Window, id: impl Into<ElementId>, modifiers: Modifiers, cx: &mut App) {
    window.render_frame(cx);
    let position = window.find(id).bounds().center();
    click_at(window, position, modifiers, cx);
}

/// A left click at `position` with `modifiers` held.
fn click_at(
    window: &mut Window,
    position: gpui_kit::Point<gpui_kit::Pixels>,
    modifiers: Modifiers,
    cx: &mut App,
) {
    window.dispatch_event(
        gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        gpui_kit::PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
    window.render_frame(cx);
}

fn shift_key() -> Modifiers {
    Modifiers {
        shift: true,
        ..Default::default()
    }
}

#[gpui_kit::test]
fn a_column_name_marks_the_column(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &grid_rows(), cx);
    step(handle, cx, |window, cx| {
        window.click(("th-name", 1usize), cx)
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![0, 1, 2, 3], vec![1]));
        assert!(window.try_find("filter-apply").is_none());
    });
}

#[gpui_kit::test]
fn shift_click_on_a_column_name_adds_it(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &grid_rows(), cx);
    // A column mark: the whole column joins.
    step(handle, cx, |window, cx| {
        window.click(("th-name", 0usize), cx)
    });
    step(handle, cx, |window, cx| {
        click_with(window, ("th-name", 1usize), shift_key(), cx)
    });
    step(handle, cx, |_, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![0, 1, 2, 3], vec![0, 1]));
    });
    // A cell rectangle: the column joins for its rows only.
    step(handle, cx, |window, cx| {
        click_cell(window, 1, 0, Modifiers::default(), cx);
        click_cell(window, 2, 0, shift_key(), cx);
    });
    step(handle, cx, |_, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![1, 2], vec![0]));
    });
    step(handle, cx, |window, cx| {
        click_with(window, ("th-name", 1usize), shift_key(), cx)
    });
    step(handle, cx, |_, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![1, 2], vec![0, 1]));
    });
}

#[gpui_kit::test]
fn secondary_click_toggles_a_column(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &grid_rows(), cx);
    step(handle, cx, |window, cx| {
        window.click(("th-name", 0usize), cx)
    });
    step(handle, cx, |window, cx| {
        click_with(window, ("th-name", 1usize), shift_key(), cx)
    });
    step(handle, cx, |_, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![0, 1, 2, 3], vec![0, 1]));
    });
    step(handle, cx, |window, cx| {
        click_with(
            window,
            ("th-name", 0usize),
            Modifiers::secondary_key(cx),
            cx,
        )
    });
    step(handle, cx, |_, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![0, 1, 2, 3], vec![1]));
    });
    step(handle, cx, |window, cx| {
        click_with(
            window,
            ("th-name", 1usize),
            Modifiers::secondary_key(cx),
            cx,
        )
    });
    step(handle, cx, |_, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![], vec![]));
    });
}

#[gpui_kit::test]
fn the_filter_zone_opens_and_closes_the_popover(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &grid_rows(), cx);
    step(handle, cx, |window, cx| {
        window.click(("col-filter-button", 1usize), cx)
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("filter-apply").visible());
        assert_eq!(marked(&tab, 4, cx), (vec![], vec![]));
        // The value field has focus.
        type_keys(window, "x", cx);
    });
    step(handle, cx, |_, cx| {
        let results = tab.read(cx).results().clone();
        assert_eq!(results.read(cx).filter_inputs(cx).0, "x");
    });
    step(handle, cx, |window, cx| {
        window.click(("col-filter-button", 1usize), cx)
    });
    step(handle, cx, |window, cx| {
        assert!(window.try_find("filter-apply").is_none());
        assert_eq!(marked(&tab, 4, cx), (vec![], vec![]));
    });
}

#[gpui_kit::test]
fn a_narrow_column_keeps_its_filter_zone(cx: &mut TestAppContext) {
    // Resizing a column isn't reachable from the tests: the default width only.
    let (handle, workspace) = open(cx);
    tab_with_rows(handle, &workspace, &grid_rows(), cx);
    step(handle, cx, |window, _| {
        let zone = window.find(("col-filter-button", 1usize)).bounds();
        assert!(zone.size.width >= px(28.), "{:?}", zone.size.width);
    });
}

#[gpui_kit::test]
fn a_long_column_name_uses_the_cell_until_hovered(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    cx.update_window(handle.into(), |_, window, cx| {
        let tab = workspace.update(cx, |ws, cx| ws.add_tab("select * from t", window, cx));
        tab.update(cx, |t, cx| {
            t.started(QueryId(1), "select * from t", cx);
            let cols = vec![ColumnInfo {
                name: "a_rather_long_column_name_wider_than_its_cell".into(),
            }];
            t.on_query_event(QueryEvent::Exec(ExecEvent::ResultStart(cols)), cx);
            let mut batch = RowBatch::default();
            batch.push_cell(Some("x"));
            batch.finish_row();
            t.on_query_event(QueryEvent::Exec(ExecEvent::Rows(batch)), cx);
            t.on_query_event(
                QueryEvent::Finished {
                    elapsed: Default::default(),
                    error: None,
                    error_position: None,
                    in_transaction: false,
                    cancelled: false,
                },
                cx,
            );
        });
        window.render_frame(cx);
    })
    .unwrap();
    step(handle, cx, |window, cx| {
        // No button drawn: nothing kept free for it.
        let zone = window.find(("col-filter-button", 0usize)).bounds();
        assert!(zone.size.width < px(28.), "{:?}", zone.size.width);
        window.hover(("col-header", 0usize), cx)
    });
    step(handle, cx, |window, _| {
        let zone = window.find(("col-filter-button", 0usize)).bounds();
        assert!(zone.size.width >= px(28.), "{:?}", zone.size.width);
    });
}

/// A tab with 20 columns (wider than the window) of 5 rows: `r{row}c{col}`.
fn tab_with_wide_rows(
    handle: WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> Entity<QueryTab> {
    cx.update_window(handle.into(), |_, window, cx| {
        let tab = workspace.update(cx, |ws, cx| ws.add_tab("select * from t", window, cx));
        tab.update(cx, |t, cx| {
            t.started(QueryId(1), "select * from t", cx);
            let cols = (0..20)
                .map(|i| ColumnInfo {
                    name: format!("c{i}"),
                })
                .collect();
            t.on_query_event(QueryEvent::Exec(ExecEvent::ResultStart(cols)), cx);
            let mut batch = RowBatch::default();
            for r in 0..5 {
                for c in 0..20 {
                    batch.push_cell(Some(&format!("r{r}c{c}")));
                }
                batch.finish_row();
            }
            t.on_query_event(QueryEvent::Exec(ExecEvent::Rows(batch)), cx);
            t.on_query_event(
                QueryEvent::Finished {
                    elapsed: Default::default(),
                    error: None,
                    error_position: None,
                    in_transaction: false,
                    cancelled: false,
                },
                cx,
            );
        });
        window.render_frame(cx);
        tab
    })
    .unwrap()
}

/// Mouse down at `from`, moves with the button held through `path`, up at the last.
fn drag_through(
    window: &mut Window,
    from: gpui_kit::Point<gpui_kit::Pixels>,
    path: &[gpui_kit::Point<gpui_kit::Pixels>],
    cx: &mut App,
) {
    window.dispatch_event(
        gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: from,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    for &position in path {
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                position,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            cx,
        );
        window.render_frame(cx);
    }
    window.dispatch_event(
        gpui_kit::PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: *path.last().unwrap_or(&from),
            modifiers: Modifiers::default(),
            click_count: 1,
        }),
        cx,
    );
    window.render_frame(cx);
}

fn cell_center(window: &mut Window, row: usize, col: usize) -> gpui_kit::Point<gpui_kit::Pixels> {
    window
        .within(("row", row))
        .find(("cell", col))
        .bounds()
        .center()
}

fn handle_center(window: &mut Window, row: usize) -> gpui_kit::Point<gpui_kit::Pixels> {
    window
        .within(("row", row))
        .find(("row-handle", row))
        .bounds()
        .center()
}

#[gpui_kit::test]
fn dragging_from_a_cell_marks_the_rectangle(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_wide_rows(handle, &workspace, cx);
    let to = step(handle, cx, |window, cx| {
        let from = cell_center(window, 0, 1);
        let to = cell_center(window, 3, 4);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: from,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        for position in [cell_center(window, 1, 2), to] {
            window.dispatch_event(
                gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                    position,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }),
                cx,
            );
            window.render_frame(cx);
        }
        to
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 5, cx), (vec![0, 1, 2, 3], vec![1, 2, 3, 4]));
        // While the button is held, what is marked shows at the pointer and the
        // rows stay where they are.
        assert!(window.find("mark-drag-chip").visible());
        assert!(window.try_find("mark-chip").is_none());
        assert_eq!(cell_center(window, 3, 4), to);
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: to,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
    });
    step(handle, cx, |window, cx| {
        // Released: the chip goes above the grid.
        assert!(window.try_find("mark-drag-chip").is_none());
        assert!(window.find("mark-chip").visible());
        assert_eq!(marked(&tab, 5, cx), (vec![0, 1, 2, 3], vec![1, 2, 3, 4]));
    });
}

#[gpui_kit::test]
fn the_row_handle_marks_whole_rows(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_wide_rows(handle, &workspace, cx);
    let all: Vec<usize> = (0..20).collect();
    step(handle, cx, |window, cx| {
        window
            .within(("row", 1usize))
            .hover(("row-handle", 1usize), cx);
    });
    step(handle, cx, |window, cx| {
        // Under the pointer it shows the row's number and its button.
        assert!(window.find(("row-handle-mark", 1usize)).visible());
        let at = handle_center(window, 1);
        click_at(window, at, Modifiers::default(), cx);
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 5, cx), (vec![1], all.clone()));
        let at = handle_center(window, 3);
        click_at(window, at, shift_key(), cx);
    });
    step(handle, cx, |window, cx| {
        // ⇧: the rows from the first.
        assert_eq!(marked(&tab, 5, cx), (vec![1, 2, 3], all.clone()));
        let at = handle_center(window, 2);
        click_at(window, at, Modifiers::secondary_key(cx), cx);
    });
    step(handle, cx, |window, cx| {
        // ⌘: takes the row out.
        assert_eq!(marked(&tab, 5, cx), (vec![1, 3], all.clone()));
        // Dragging along the handles.
        let from = handle_center(window, 0);
        let path = [handle_center(window, 1), handle_center(window, 2)];
        drag_through(window, from, &path, cx);
    });
    step(handle, cx, |_, cx| {
        assert_eq!(marked(&tab, 5, cx), (vec![0, 1, 2], all.clone()));
    });
}

#[gpui_kit::test]
fn the_row_handle_stays_left_and_leaves_the_cell_clickable(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_wide_rows(handle, &workspace, cx);
    step(handle, cx, |window, cx| {
        // Clear of the handle's strip, the first cell takes the click.
        let cell = window
            .within(("row", 1usize))
            .find(("cell", 0usize))
            .bounds();
        let at = gpui_kit::point(cell.origin.x + px(60.), cell.center().y);
        click_at(window, at, Modifiers::default(), cx);
    });
    let before = step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 5, cx), (vec![1], vec![0]));
        window
            .within(("row", 1usize))
            .find(("row-handle", 1usize))
            .bounds()
    });
    step(handle, cx, |_, cx| {
        let results = tab.read(cx).results().clone();
        results.update(cx, |r, cx| r.scroll_to_col(18, cx));
    });
    step(handle, cx, |window, cx| {
        window.render_frame(cx);
        let after = window
            .within(("row", 1usize))
            .find(("row-handle", 1usize))
            .bounds();
        assert_eq!(
            before.origin.x, after.origin.x,
            "the handle stays at the left edge"
        );
        assert!(
            window
                .within(("row", 1usize))
                .try_find(("cell", 0usize))
                .is_none()
        );
        click_at(window, after.center(), Modifiers::default(), cx);
    });
    step(handle, cx, |_, cx| {
        assert_eq!(marked(&tab, 5, cx).0, vec![1]);
        assert_eq!(marked(&tab, 5, cx).1.len(), 20);
    });
}

/// What the server said about `select * from nope`, caret line and all.
const NO_RELATION: &str =
    "ERROR: relation \"nope\" does not exist\nLINE 1: select * from nope\n                      ^";

/// Opens a query tab whose run failed with `error`.
fn tab_with_error(
    handle: WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    error: &str,
    cx: &mut TestAppContext,
) -> Entity<QueryTab> {
    step(handle, cx, |window, cx| {
        let tab = workspace.update(cx, |ws, cx| ws.add_tab("select * from nope", window, cx));
        tab.update(cx, |t, cx| {
            t.started(QueryId(1), "select * from nope", cx);
            t.on_query_event(
                QueryEvent::Finished {
                    elapsed: Default::default(),
                    error: Some(error.into()),
                    error_position: None,
                    in_transaction: false,
                    cancelled: false,
                },
                cx,
            );
        });
        tab
    })
}

#[gpui_kit::test]
fn a_click_on_an_error_copies_all_of_it(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    tab_with_error(handle, &workspace, NO_RELATION, cx);
    step(handle, cx, |window, cx| {
        assert!(window.find("error-message").visible());
        window.click("error-message", cx);
    });
    step(handle, cx, |_, cx| {
        // Exactly as the server sent it, the caret's indent included.
        assert_eq!(clipboard(cx).as_deref(), Some(NO_RELATION));
    });
    // The button too, and it says so.
    step(handle, cx, |window, cx| {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".into()));
        window.click("copy-error", cx);
    });
    step(handle, cx, |window, cx| {
        assert_eq!(clipboard(cx).as_deref(), Some(NO_RELATION));
        assert_eq!(window.find("copy-error").label(), Some("Copied"));
    });
}

#[gpui_kit::test]
fn part_of_an_error_is_selected_and_copied_by_itself(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_error(handle, &workspace, NO_RELATION, cx);
    step(handle, cx, |window, cx| {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".into()));
        let b = window.find("error-message").bounds();
        let y = b.origin.y + px(8.);
        window.drag(
            gpui_kit::point(b.origin.x + px(4.), y),
            gpui_kit::point(b.origin.x + px(120.), y),
            cx,
        );
    });
    let selected = step(handle, cx, |_, cx| {
        let results = tab.read(cx).results().read(cx);
        let selected = results.error_selection(cx);
        // A drag selects; it doesn't copy.
        assert_eq!(clipboard(cx).as_deref(), Some("before"));
        selected
    });
    assert!(
        !selected.is_empty() && NO_RELATION.starts_with(&selected),
        "{selected}"
    );
    step(handle, cx, |window, cx| window.press("secondary-c", cx));
    step(handle, cx, |_, cx| {
        assert_eq!(clipboard(cx), Some(selected.clone()));
    });
}

#[gpui_kit::test]
fn a_page_that_failed_to_load_shows_its_error_to_copy(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_result(handle, &workspace, &[[Some("1"), Some("a")]], true, cx);
    step(handle, cx, |_, cx| {
        tab.read(cx).results().clone().update(cx, |r, cx| {
            r.started_derived(QueryId(2), true, cx);
            r.on_query_event(
                QueryEvent::Finished {
                    elapsed: Default::default(),
                    error: Some("canceling statement due to statement timeout".into()),
                    error_position: None,
                    in_transaction: false,
                    cancelled: false,
                },
                cx,
            );
        });
    });
    step(handle, cx, |window, cx| {
        // The rows stay; the status bar points at the message below them.
        assert_eq!(tab.read(cx).results().read(cx).row_count(cx), Some(1));
        assert!(
            tab.read(cx)
                .status_text(cx)
                .ends_with("loading more failed")
        );
        window.click("error-message", cx);
    });
    step(handle, cx, |_, cx| {
        assert_eq!(
            clipboard(cx).as_deref(),
            Some("canceling statement due to statement timeout")
        );
    });
}

fn clipboard(cx: &App) -> Option<String> {
    cx.read_from_clipboard().and_then(|c| c.text())
}

fn selected(tab: &Entity<QueryTab>, cx: &App) -> Option<(usize, usize)> {
    tab.read(cx).results().read(cx).selected_cell(cx)
}

#[gpui_kit::test]
fn shift_arrows_extend_the_mark_and_copy_copies_it(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &grid_rows(), cx);
    step(handle, cx, |window, cx| {
        click_cell(window, 0, 0, Modifiers::default(), cx)
    });
    step(handle, cx, |window, cx| {
        window.press("shift-down", cx);
        window.press("shift-down", cx);
        window.press("shift-right", cx);
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![0, 1, 2], vec![0, 1]));
        window.press("secondary-c", cx);
    });
    step(handle, cx, |_, cx| {
        assert_eq!(clipboard(cx).as_deref(), Some("1\tone\n2\ttwo\n3\tthree"));
    });
    // Back up and left: shrinks towards the anchor.
    step(handle, cx, |window, cx| {
        window.press("shift-up", cx);
        window.press("shift-left", cx);
    });
    step(handle, cx, |_, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![0, 1], vec![0]));
    });
}

#[gpui_kit::test]
fn select_all_shows_a_chip_that_clears_the_mark(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &grid_rows(), cx);
    step(handle, cx, |window, cx| {
        click_cell(window, 1, 1, Modifiers::default(), cx)
    });
    // One marked cell: no chip.
    step(handle, cx, |window, _| {
        assert!(window.try_find("mark-chip").is_none());
    });
    step(handle, cx, |window, cx| window.press("secondary-a", cx));
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![0, 1, 2, 3], vec![0, 1]));
        assert!(window.find("mark-chip").visible());
        window.click("mark-chip-clear", cx);
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![], vec![]));
        assert!(window.try_find("mark-chip").is_none());
    });
}

#[gpui_kit::test]
fn escape_closes_the_viewer_then_clears_the_mark(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &grid_rows(), cx);
    step(handle, cx, |window, cx| double_click_cell(window, 0, 0, cx));
    step(handle, cx, |window, cx| {
        click_cell(window, 2, 1, shift_key(), cx)
    });
    step(handle, cx, |_, cx| {
        assert!(viewer_open(&workspace, cx));
        assert_eq!(marked(&tab, 4, cx).0, vec![0, 1, 2]);
    });
    step(handle, cx, |window, cx| window.press("escape", cx));
    step(handle, cx, |_, cx| {
        assert!(!viewer_open(&workspace, cx));
        assert_eq!(marked(&tab, 4, cx).0, vec![0, 1, 2]);
    });
    step(handle, cx, |window, cx| window.press("escape", cx));
    step(handle, cx, |_, cx| {
        // The mark goes, and the table's selected cell with it (never drawn).
        assert_eq!(marked(&tab, 4, cx), (vec![], vec![]));
        assert_eq!(selected(&tab, cx), None);
    });
}

#[gpui_kit::test]
fn arrow_keys_move_the_mark(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &grid_rows(), cx);
    step(handle, cx, |window, cx| {
        click_cell(window, 1, 0, Modifiers::default(), cx)
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![1], vec![0]));
        window.press("down", cx);
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![2], vec![0]));
        window.press("right", cx);
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![2], vec![1]));
        // A rectangle becomes one cell again on a plain arrow.
        window.press("shift-up", cx);
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![1, 2], vec![1]));
        window.press("left", cx);
    });
    step(handle, cx, |_, cx| {
        assert_eq!(marked(&tab, 4, cx).1.len(), 1);
        assert_eq!(marked(&tab, 4, cx).0.len(), 1);
    });
}

#[gpui_kit::test]
fn copy_without_a_mark_copies_the_selected_cell(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &grid_rows(), cx);
    step(handle, cx, |window, cx| {
        click_cell(window, 1, 1, Modifiers::default(), cx)
    });
    // ⌘-click takes the only row out: no mark, the cell stays selected.
    step(handle, cx, |window, cx| {
        click_cell(window, 1, 1, Modifiers::secondary_key(cx), cx)
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![], vec![]));
        window.press("secondary-c", cx);
    });
    step(handle, cx, |_, cx| {
        assert_eq!(clipboard(cx).as_deref(), Some("two"));
    });
}

#[gpui_kit::test]
fn the_summary_shows_the_marked_cells_of_a_marked_column(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(handle, &workspace, &grid_rows(), cx);
    step(handle, cx, |window, cx| {
        click_cell(window, 0, 0, Modifiers::default(), cx)
    });
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 0usize), cx)
    });
    step(handle, cx, |window, _| {
        assert!(window.find("column-stats").visible());
        assert!(window.try_find("column-stats-marked").is_none());
    });
    step(handle, cx, |window, cx| {
        click_cell(window, 2, 0, shift_key(), cx)
    });
    step(handle, cx, |window, cx| {
        assert_eq!(marked(&tab, 4, cx), (vec![0, 1, 2], vec![0]));
        window.hover(("col-header", 0usize), cx)
    });
    step(handle, cx, |window, _| {
        assert!(window.find("column-stats-marked").visible())
    });
    // A column that is not marked has no such section.
    step(handle, cx, |window, cx| {
        window.hover(("col-header", 1usize), cx)
    });
    step(handle, cx, |window, _| {
        assert!(window.try_find("column-stats-marked").is_none())
    });
}

#[gpui_kit::test]
fn the_mark_covers_its_cells_and_the_row_lines(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    tab_with_rows(handle, &workspace, &grid_rows(), cx);
    step(handle, cx, |window, cx| {
        click_cell(window, 1, 1, Modifiers::default(), cx);
        click_cell(window, 2, 1, shift_key(), cx);
    });
    step(handle, cx, |window, _| {
        let cell = window
            .within(("row", 1usize))
            .find(("cell", 1usize))
            .bounds();
        let fill = window
            .within(("row", 1usize))
            .find(("mark-fill", 1usize))
            .bounds();
        let below = window
            .within(("row", 2usize))
            .find(("mark-fill", 1usize))
            .bounds();
        // Over the cell's padding, and down over the row's line to the next fill.
        assert!(fill.left() < cell.left() && fill.right() > cell.right());
        assert!(fill.bottom() > cell.bottom());
        // No gap between marked rows: the line between them is covered.
        assert_eq!(fill.bottom(), below.top());
    });
}

#[gpui_kit::test]
fn shift_on_a_row_handle_keeps_the_marked_columns(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_with_wide_rows(handle, &workspace, cx);
    step(handle, cx, |window, cx| {
        click_cell(window, 0, 1, Modifiers::default(), cx)
    });
    step(handle, cx, |window, cx| {
        click_cell(window, 1, 3, shift_key(), cx)
    });
    step(handle, cx, |window, cx| {
        let at = handle_center(window, 3);
        click_at(window, at, shift_key(), cx);
    });
    step(handle, cx, |_, cx| {
        // More rows, the same columns: still a rectangle.
        assert_eq!(marked(&tab, 5, cx), (vec![0, 1, 2, 3], vec![1, 2, 3]));
    });
}

#[gpui_kit::test]
fn a_newer_release_is_offered_in_the_title_bar(cx: &mut TestAppContext) {
    use tangul_update::{Blocked, Download, Release, Version};
    let (handle, workspace) = open(cx);
    let release = Release {
        version: Version::parse("9.0.0").unwrap(),
        notes: String::new(),
        page: "https://github.com/haenning/tangul/releases/tag/v9.0.0".into(),
        dmg: Download {
            url: "https://example.invalid/tangul.dmg".into(),
            size: 1,
        },
        signature: None,
    };
    // Nothing known: no notice.
    step(handle, cx, |window, _| {
        assert!(window.try_find("update-notice").is_none());
    });
    // A build that can't install it itself (not signed for updates): the notice,
    // and its menu says why instead of offering the install.
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            ws.show_update(release.clone(), Err(Blocked::AdHoc), false, cx)
        })
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("update-notice").visible());
        window.click("update-notice", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("menu-alert").visible());
        window.press("escape", cx);
    });
    // While it installs: progress instead of the button.
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            ws.show_update(release.clone(), Err(Blocked::AdHoc), true, cx)
        })
    });
    step(handle, cx, |window, _| {
        assert!(window.try_find("update-notice").is_none());
        assert!(window.find("update-installing").visible());
    });
}

#[gpui_kit::test]
fn a_performance_board_is_created_from_what_the_server_has(cx: &mut TestAppContext) {
    use super::perf_boards::PerfMenu;
    use tangul_assist::perf::{Facts, Kind, Stats};
    let (handle, workspace) = open(cx);
    // No database: no performance boards.
    cx.update(|cx| assert!(workspace.read(cx).perf_menu().is_none()));
    step(handle, cx, |_, cx| shop_with_ai_user(&workspace, None, cx));
    // Not checked yet (not connected): the menu says it is checking.
    cx.update(|cx| {
        assert!(matches!(
            workspace.read(cx).perf_menu(),
            Some(PerfMenu::Checking)
        ))
    });
    // A server without pg_stat_statements: Queries says what it needs.
    let facts = Facts {
        version: (16, 4),
        mariadb: false,
        statements: Stats::Missing,
    };
    cx.update(|cx| workspace.update(cx, |ws, _| ws.set_perf_facts("db", facts)));
    let offers = cx.update(|cx| match workspace.read(cx).perf_menu() {
        Some(PerfMenu::Offers(offers)) => offers,
        _ => panic!("no offers"),
    });
    let available: Vec<(Kind, bool)> = (offers.iter())
        .map(|o| (o.board.kind, o.unavailable.is_none()))
        .collect();
    assert_eq!(
        available,
        [
            (Kind::Indexes, true),
            (Kind::Queries, false),
            (Kind::Storage, true)
        ]
    );
    // Created: an ordinary board of the database, opened, with the template's tiles.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.create_perf_board(Kind::Indexes, window, cx))
    });
    cx.update(|cx| {
        let board = board_tab(&workspace, cx).read(cx).board().clone();
        assert_eq!(board.name, "Performance: Indexes");
        assert_eq!(board.database_id, "db");
        assert_eq!(board.tiles.len(), offers[0].board.tiles.len());
        assert_eq!(board.tiles[0].title, offers[0].board.tiles[0].title);
    });
}

/// A tab showing `series` series over 2 x labels as `style`: series `s` is
/// `s + 1` at both, its label sorts in that order.
fn chart_tab(
    handle: WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    series: usize,
    style: tangul_core::chart::ChartStyle,
    cx: &mut TestAppContext,
) -> Entity<QueryTab> {
    let sql = "select x, s, n from t order by 1, 2";
    let tab = cx
        .update_window(handle.into(), |_, window, cx| {
            let tab = workspace.update(cx, |ws, cx| ws.add_tab(sql, window, cx));
            tab.update(cx, |t, cx| {
                t.started(QueryId(1), sql, cx);
                let cols = ["x", "s", "n"].map(|name| ColumnInfo { name: name.into() });
                t.on_query_event(QueryEvent::Exec(ExecEvent::ResultStart(cols.into())), cx);
                let mut batch = RowBatch::default();
                for x in ["a", "b"] {
                    for s in 0..series {
                        batch.push_cell(Some(x));
                        batch.push_cell(Some(&format!("s{s:02}")));
                        batch.push_cell(Some(&(s + 1).to_string()));
                        batch.finish_row();
                    }
                }
                t.on_query_event(QueryEvent::Exec(ExecEvent::Rows(batch)), cx);
                t.on_query_event(
                    QueryEvent::Finished {
                        elapsed: Default::default(),
                        error: None,
                        error_position: None,
                        in_transaction: false,
                        cancelled: false,
                    },
                    cx,
                );
                t.set_chart_view(Some(tangul_core::chart::ChartView::new(style)), cx);
            });
            tab
        })
        .unwrap();
    // Drawn once, so the chart knows its bounds.
    step(handle, cx, |_, _| {});
    tab
}

/// Moves the pointer onto `value` of `row` in the tab's chart, `dy` pixels lower.
fn point_chart_at(
    tab: &Entity<QueryTab>,
    row: usize,
    value: f64,
    dy: f32,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_kit::{MouseMoveEvent, PlatformInput, point};
    let (chart, bounds) = tab
        .read(cx)
        .results()
        .read(cx)
        .chart_for_test()
        .expect("a chart");
    let position = chart.point_of(bounds, row, value) + point(px(0.), px(dy));
    window.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers: Modifiers::default(),
        }),
        cx,
    );
    window.render_frame(cx);
    window.render_frame(cx);
}

/// The tooltip's lines (series) column by column, top to bottom, and the
/// highlighted one.
fn listed(window: &mut Window, scope: &'static str, series: usize) -> (Vec<usize>, Option<usize>) {
    let scoped = window.within(scope);
    let mut rows: Vec<(gpui_kit::Point<gpui_kit::Pixels>, usize, bool)> = (0..series)
        .filter_map(|s| {
            if let Some(e) = scoped.try_find(("chart-row-hovered", s)) {
                return Some((e.bounds().origin, s, true));
            }
            let e = scoped.try_find(("chart-row", s))?;
            Some((e.bounds().origin, s, false))
        })
        .collect();
    rows.sort_by(|a, b| {
        (a.0.x.as_f32().total_cmp(&b.0.x.as_f32())).then(a.0.y.as_f32().total_cmp(&b.0.y.as_f32()))
    });
    let hovered = rows.iter().find(|r| r.2).map(|r| r.1);
    (rows.into_iter().map(|r| r.1).collect(), hovered)
}

#[gpui_kit::test]
fn a_stacked_chart_lists_its_top_segment_first_and_the_one_under_the_pointer(
    cx: &mut TestAppContext,
) {
    use tangul_core::chart::ChartStyle;
    let (handle, workspace) = open(cx);
    // Row 0: s0 0..1, s1 1..3, s2 3..6.
    let tab = chart_tab(handle, &workspace, 3, ChartStyle::StackedBars, cx);
    step(handle, cx, |window, cx| {
        point_chart_at(&tab, 0, 2.0, 0., window, cx)
    });
    step(handle, cx, |window, _| {
        assert_eq!(listed(window, "chart-tip", 3), (vec![2, 1, 0], Some(1)));
    });
    // Above the stack (the plot keeps some room there): nothing under the pointer.
    step(handle, cx, |window, cx| {
        point_chart_at(&tab, 0, 6.0, -4., window, cx)
    });
    step(handle, cx, |window, _| {
        assert_eq!(listed(window, "chart-tip", 3), (vec![2, 1, 0], None));
    });
    // Grouped bars keep the series order.
    let tab = chart_tab(handle, &workspace, 3, ChartStyle::Bars, cx);
    step(handle, cx, |window, cx| {
        point_chart_at(&tab, 0, 0.5, 0., window, cx)
    });
    step(handle, cx, |window, _| {
        assert_eq!(listed(window, "chart-tip", 3).0, vec![0, 1, 2]);
    });
}

#[gpui_kit::test]
fn a_long_legend_keeps_to_one_line(cx: &mut TestAppContext) {
    use tangul_core::chart::ChartStyle;
    let (handle, workspace) = open(cx);
    let _tab = chart_tab(handle, &workspace, 12, ChartStyle::StackedBars, cx);
    // Too narrow for all 12.
    cx.simulate_window_resize(handle.into(), size(px(600.), px(700.)));
    // As many as fit on one line, the rest behind "+N more", listed on hover.
    step(handle, cx, |window, _| {
        let more = window.find("chart-legend-more");
        assert!(more.visible());
        let area = window.find("chart-area").bounds();
        assert!(more.bounds().right() <= area.right());
        assert!(more.bounds().bottom() <= area.top());
    });
    step(handle, cx, |window, cx| {
        window.hover("chart-legend-more", cx)
    });
    step(handle, cx, |window, _| {
        assert!(window.find("chart-legend-all").visible())
    });
}

#[gpui_kit::test]
fn every_value_of_many_series_is_reachable(cx: &mut TestAppContext) {
    use tangul_core::chart::ChartStyle;
    let (handle, workspace) = open(cx);
    let tab = chart_tab(handle, &workspace, 12, ChartStyle::StackedBars, cx);
    let top_down: Vec<usize> = (0..12).rev().collect();
    // The middle segment: s5 is 15..21.
    step(handle, cx, |window, cx| {
        point_chart_at(&tab, 0, 18.0, 0., window, cx)
    });
    step(handle, cx, |window, _| {
        let (order, hovered) = listed(window, "chart-tip", 12);
        assert_eq!(hovered, Some(5));
        assert_eq!(order, top_down, "all listed, in columns");
        assert!(window.try_find("chart-tip-more").is_none());
    });
    // The legend has room for all 12: no "+N more".
    step(handle, cx, |window, _| {
        assert!(!window.find("chart-legend-more").visible())
    });
    // A click pins the row: every value listed, s5 marked; Esc releases it.
    step(handle, cx, |window, cx| {
        point_chart_at(&tab, 0, 18.0, 0., window, cx)
    });
    step(handle, cx, |window, cx| {
        let (chart, bounds) = tab.read(cx).results().read(cx).chart_for_test().unwrap();
        let at = chart.point_of(bounds, 0, 18.0);
        let area = window.find("chart-area").bounds();
        window.click_at("chart-area", at - area.origin, cx);
    });
    step(handle, cx, |window, _| {
        assert_eq!(
            listed(window, "chart-pinned", 12),
            (top_down.clone(), Some(5))
        );
    });
    step(handle, cx, |window, cx| window.press("escape", cx));
    step(handle, cx, |window, _| {
        assert!(window.try_find("chart-pinned").is_none())
    });
}

#[gpui_kit::test]
fn a_rows_values_sit_beside_the_chart_and_move_once_pinned(cx: &mut TestAppContext) {
    use tangul_core::chart::ChartStyle;
    let (handle, workspace) = open(cx);
    let tab = chart_tab(handle, &workspace, 3, ChartStyle::StackedBars, cx);
    step(handle, cx, |window, cx| {
        point_chart_at(&tab, 0, 2.0, 0., window, cx)
    });
    // Not over the chart: below it, or above where the window has more room.
    step(handle, cx, |window, _| {
        let area = window.find("chart-area").bounds();
        let tip = window.find("chart-tip").bounds();
        assert!(!tip.intersects(&area), "{tip:?} over {area:?}");
        let (tip_x, area_x) = (tip.center().x.as_f32(), area.center().x.as_f32());
        assert!((tip_x - area_x).abs() < 1., "centered: {tip_x} vs {area_x}");
    });
    // Pinned: where the tooltip was.
    step(handle, cx, |window, cx| {
        let (chart, bounds) = tab.read(cx).results().read(cx).chart_for_test().unwrap();
        let at = chart.point_of(bounds, 0, 2.0);
        let area = window.find("chart-area").bounds();
        window.click_at("chart-area", at - area.origin, cx);
    });
    let before = step(handle, cx, |window, _| {
        let area = window.find("chart-area").bounds();
        let pinned = window.find("chart-pinned").bounds();
        assert!(!pinned.intersects(&area), "{pinned:?} over {area:?}");
        pinned
    });
    // Its header moves it, still pinned.
    let moved = gpui_kit::point(px(-120.), px(60.));
    step(handle, cx, |window, cx| {
        let from = window.find("chart-pinned-grip").bounds().center();
        let path = [
            from + gpui_kit::point(px(-10.), px(5.)),
            from + moved * 0.5,
            from + moved,
        ];
        drag_through(window, from, &path, cx);
    });
    step(handle, cx, |window, _| {
        let after = window.find("chart-pinned").bounds();
        assert_eq!(after.origin, before.origin + moved);
        assert_eq!(listed(window, "chart-pinned", 3), (vec![2, 1, 0], Some(1)));
    });
}

#[gpui_kit::test]
fn a_chart_from_the_old_layout_says_how_to_recreate_it(cx: &mut TestAppContext) {
    use tangul_core::chart::{ChartStyle, ChartView};
    let (handle, workspace) = open(cx);
    // Stored before charts took one value column, over such a result.
    let sql = "select day, revenue, cost from daily";
    let tab = cx
        .update_window(handle.into(), |_, window, cx| {
            let tab = workspace.update(cx, |ws, cx| ws.add_tab(sql, window, cx));
            tab.update(cx, |t, cx| {
                t.set_chart_view(ChartView::from_key("bars"), cx);
                t.started(QueryId(1), sql, cx);
                let cols = ["day", "revenue", "cost"].map(|name| ColumnInfo { name: name.into() });
                t.on_query_event(QueryEvent::Exec(ExecEvent::ResultStart(cols.into())), cx);
                let mut batch = RowBatch::default();
                for row in [["2024-01-01", "5", "7"], ["2024-01-02", "3", "2"]] {
                    for cell in row {
                        batch.push_cell(Some(cell));
                    }
                    batch.finish_row();
                }
                t.on_query_event(QueryEvent::Exec(ExecEvent::Rows(batch)), cx);
                t.on_query_event(
                    QueryEvent::Finished {
                        elapsed: Default::default(),
                        error: None,
                        error_position: None,
                        in_transaction: false,
                        cancelled: false,
                    },
                    cx,
                );
            });
            tab
        })
        .unwrap();
    // Not drawn (revenue would be read as series labels): the rules instead.
    step(handle, cx, |window, _| {
        assert!(window.find("chart-old-layout").visible());
        assert!(window.try_find("chart-area").is_none());
    });
    step(handle, cx, |window, cx| window.click("chart-old-copy", cx));
    step(handle, cx, |_, cx| {
        let copied = clipboard(cx).unwrap();
        assert!(
            copied.starts_with("tangul has changed how charts work"),
            "{copied}"
        );
        assert!(copied.contains(tangul_assist::chart::RULES));
        assert!(copied.ends_with(&format!("The query:\n{sql}")), "{copied}");
    });
    // A chart picked again is of the current layout: drawn as it reads now.
    step(handle, cx, |_, cx| {
        tab.update(cx, |t, cx| {
            t.set_chart_view(Some(ChartView::new(ChartStyle::Bars)), cx)
        })
    });
    step(handle, cx, |window, _| {
        assert!(window.try_find("chart-old-layout").is_none());
        assert!(window.find("chart-area").visible());
    });
}

#[gpui_kit::test]
fn beyond_the_cap_a_stack_adds_the_rest_up_as_other(cx: &mut TestAppContext) {
    use tangul_core::chart::ChartStyle;
    let (handle, workspace) = open(cx);
    // 14 series, 12 in color (the default): s00 and s01 (1 + 2) are "Other", on top.
    let tab = chart_tab(handle, &workspace, 14, ChartStyle::StackedBars, cx);
    // s02..s13 add up to 102; Other is 102..105.
    step(handle, cx, |window, cx| {
        point_chart_at(&tab, 0, 103.5, 0., window, cx)
    });
    step(handle, cx, |window, _| {
        let (order, hovered) = listed(window, "chart-tip", 13);
        assert_eq!(hovered, Some(12), "Other, under the pointer");
        assert_eq!(order[0], 12, "on top of the stack");
    });
}

/// A tab with `sql` on the shop's connection.
fn sql_tab(
    handle: WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    sql: &str,
    cx: &mut TestAppContext,
) -> Entity<QueryTab> {
    cx.update_window(handle.into(), |_, window, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            ws.add_tab(sql, window, cx)
        })
    })
    .unwrap()
}

#[gpui_kit::test]
fn several_statements_are_counted_and_marked(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let sql = "select 1;\nselect 2;";
    let tab = sql_tab(handle, &workspace, sql, cx);
    step(handle, cx, |window, cx| {
        assert!(window.find("statement-count").visible());
        // A bar along each; the one ⌘↵ takes (the cursor's) stands out.
        let marks = tab.read(cx).statement_marks(cx);
        let ranges: Vec<_> = marks.iter().map(|(r, _)| &sql[r.clone()]).collect();
        assert_eq!(ranges, ["select 1", "select 2"]);
        assert_eq!(marks.iter().filter(|(_, here)| *here).count(), 1);
    });
    // One statement: neither.
    let one = sql_tab(handle, &workspace, "select 1", cx);
    step(handle, cx, |window, cx| {
        assert!(window.try_find("statement-count").is_none());
        assert!(one.read(cx).statement_marks(cx).is_empty());
    });
}

#[gpui_kit::test]
fn a_statement_says_when_it_last_ran_until_it_is_edited(cx: &mut TestAppContext) {
    use tangul_data::local::{HistoryEntry, NewHistory, Source};
    let (handle, workspace) = open(cx);
    let sql = "select * from orders where id = 5;\nupdate orders set paid = true;";
    let tab = sql_tab(handle, &workspace, sql, cx);
    let ran = |sql: &str, rows, ws: &mut Workspace| {
        let fp = tangul_assist::lexer::fingerprint(sql);
        ws.data
            .local
            .add_history(&NewHistory {
                database_id: "db",
                user_id: "app",
                sql,
                fingerprint: &fp,
                entry: HistoryEntry {
                    sql: sql.into(),
                    source: Source::App,
                    started_at: super::now_ms() - 5 * 3_600_000,
                    duration_ms: 1,
                    rows: Some(rows),
                    error: None,
                },
            })
            .unwrap();
    };
    step(handle, cx, |_, cx| {
        workspace.update(cx, |ws, cx| {
            // The same query, spaced differently; another id isn't it.
            ran("SELECT *  FROM orders\nWHERE id = 5", 1, ws);
            ran("select * from orders where id = 6", 9, ws);
            ran("update orders set paid = true", 3, ws);
            ws.refresh_last_runs(&tab, cx);
        })
    });
    step(handle, cx, |window, cx| {
        let notes: Vec<_> = tab
            .read(cx)
            .last_runs(cx)
            .into_iter()
            .map(|(at, note)| (sql[..at].lines().count(), note.to_string()))
            .collect();
        assert_eq!(
            notes,
            [
                (1, "5 h ago · 1 row".to_string()),
                (2, "5 h ago · 3 rows changed".to_string())
            ]
        );
        assert!(window.find("editor-overlay").visible());
    });
    // Typing in one statement: its run is of other SQL; the other one keeps its
    // note, where it ends now, without waiting for the history.
    step(handle, cx, |window, cx| {
        QueryTab::focus_editor(&tab, window, cx)
    });
    step(handle, cx, |window, cx| type_keys(window, "x", cx));
    step(handle, cx, |_, cx| {
        let text = tab.read(cx).sql(cx);
        assert!(text.starts_with("xselect"));
        assert_eq!(
            tab.read(cx).last_runs(cx),
            [(text.len() - 1, "5 h ago · 3 rows changed".into())]
        );
    });
}

#[gpui_kit::test]
fn the_bottom_bar_counts_a_run_up_in_its_middle(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = sql_tab(handle, &workspace, "select 1", cx);
    step(handle, cx, |_, cx| {
        tab.update(cx, |t, cx| t.started(QueryId(1), "select 1", cx));
    });
    step(handle, cx, |window, cx| {
        // Running: only the time so far.
        let text = tab.read(cx).status_text(cx);
        assert!(text.ends_with(" ms") && !text.contains("row"), "{text}");
        // No chart button before there is a result.
        assert!(window.try_find("chart").is_none());
        // As far from the left as from the right.
        let middle = window.find("status-middle").bounds().center().x;
        let width = window.viewport_size().width;
        assert!(
            (middle - width / 2.).abs() < px(1.),
            "{middle:?} of {width:?}"
        );
    });
    step(handle, cx, |_, cx| {
        tab.update(cx, |t, cx| {
            t.on_query_event(
                QueryEvent::Finished {
                    elapsed: Duration::from_millis(12),
                    error: None,
                    error_position: None,
                    in_transaction: false,
                    cancelled: false,
                },
                cx,
            )
        });
    });
    step(handle, cx, |window, cx| {
        assert_eq!(tab.read(cx).status_text(cx).as_ref(), "12 ms");
        assert!(window.try_find("chart").is_some());
    });
}

/// Rows like those of a schema-free test query (`generate_series`): `days` days × `series` series.
fn wave_rows(days: usize, series: usize) -> RowBatch {
    let mut batch = RowBatch::default();
    for i in 0..days {
        for s in 1..=series {
            // A wave with some noise, the same on every run.
            let noise = ((i * 7919 + s * 104_729) % 1000) as f64 / 100. - 5.;
            let v = 50. + 40. * ((i as f64) / 20. + s as f64).sin() + noise;
            batch.push_cell(Some(&format!("d{i:04}")));
            batch.push_cell(Some(&format!("s{s:02}")));
            batch.push_cell(Some(&format!("{v:.1}")));
            batch.finish_row();
        }
    }
    batch
}

/// A board of six large stacked areas (999 days × 10 series, see
/// `wave_rows`) scrolled down and up twice: the time of each frame, what `crate::perf` counted and where the time went.
/// Prints it and appends a line per run to `perf/board_scroll.jsonl`, to
/// compare over time (on the same machine). Run
/// `cargo test --release -p tangul board_scroll_performance -- --ignored --nocapture`.
#[gpui_kit::test]
#[ignore]
fn board_scroll_performance(cx: &mut TestAppContext) {
    use gpui_kit::{ScrollDelta, point};
    use serde_json::json;
    use std::io::Write as _;
    use std::time::{Duration, Instant};
    use tangul_core::ResultSet;
    use tangul_core::chart::{ChartStyle, ChartView};
    use tangul_engine::QueryOutput;
    let (handle, workspace) = open(cx);
    let sql = "select day, series, value";
    board_with_tiles(handle, &workspace, &[sql; 6], cx);
    let board = cx.update(|cx| board_tab(&workspace, cx));
    for tile in 1..=6 {
        let view = Some(ChartView::new(ChartStyle::StackedArea));
        step(handle, cx, |_, cx| {
            board.update(cx, |b, cx| {
                b.set_tile_options(&format!("t{tile}"), shown_as(view), cx)
            })
        });
    }
    let ms = |d: Duration| (d.as_secs_f64() * 100_000.).round() / 100.;
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    };
    let commit = git(&["rev-parse", "--short", "HEAD"]);
    let dirty = !git(&["status", "--porcelain"]).is_empty();
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../perf/board_scroll.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .unwrap();
    {
        crate::perf::record(true);
        // The results arrive: the first frame builds every shape.
        let mut result = ResultSet::new(
            ["day", "series", "value"]
                .map(|name| ColumnInfo { name: name.into() })
                .to_vec(),
        );
        result.append(wave_rows(999, 10));
        let output = QueryOutput {
            results: vec![result],
            rows: Some(9990),
            ..QueryOutput::default()
        };
        cx.update(|cx| board.update(cx, |b, cx| b.show_results(vec![Ok(output)], cx)));
        cx.run_until_parked();
        let first = cx
            .update_window(handle.into(), |_, window, cx| {
                let start = Instant::now();
                window.render_frame(cx);
                start.elapsed()
            })
            .unwrap();
        crate::perf::take();
        // Down and back up, a frame per step, twice; the second time is
        // measured (the first draws charts coming into view for the first time).
        let mut frames = Vec::new();
        for pass in 0..2 {
            frames.clear();
            crate::perf::take();
            for dy in std::iter::repeat_n(-60., 30).chain(std::iter::repeat_n(60., 30)) {
                frames.push(
                    cx.update_window(handle.into(), |_, window, cx| {
                        let delta = ScrollDelta::Pixels(point(px(0.), px(dy)));
                        window.scroll("board-tiles", delta, cx);
                        let start = Instant::now();
                        window.render_frame(cx);
                        start.elapsed()
                    })
                    .unwrap(),
                );
            }
            let _ = pass;
        }
        let stats = crate::perf::take();
        assert!(
            stats.shapes_reused + stats.shapes_built > 0,
            "no chart painted"
        );
        let q = |p| ms(crate::perf::quantile(&frames, p).unwrap());
        // Per frame, as the harness draws several frames per scroll step.
        let per_frame = |d: Duration| ms(d / frames.len() as u32);
        let spans: serde_json::Map<String, serde_json::Value> = stats
            .spans
            .iter()
            .map(|(name, (_, total))| (name.to_string(), json!(per_frame(*total))))
            .collect();
        let line = json!({
            "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "commit": commit,
            "dirty": dirty,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "cpus": std::thread::available_parallelism().map_or(0, |n| n.get()),
            "release": !cfg!(debug_assertions),
            "scenario": "6 stacked areas, 999 x 10 noisy, scroll 60 steps",
            "first_frame_ms": ms(first),
            "frame_ms": { "p50": q(0.5), "p95": q(0.95), "max": q(1.) },
            "shapes": { "built": stats.shapes_built, "reused": stats.shapes_reused },
            "spans_ms_per_step": spans,
        });
        eprintln!("{line}");
        writeln!(log, "{line}").unwrap();
    }
    crate::perf::record(false);
    eprintln!("appended to {}", path.display());
}

#[gpui_kit::test]
fn cells_with_links_open_them_from_their_button(cx: &mut TestAppContext) {
    use tangul_assist::columns::ColumnFacts;
    use tangul_assist::links::result_extensions;
    let (handle, workspace) = open(cx);
    let tab = tab_with_rows(
        handle,
        &workspace,
        &[[Some("7"), Some("https://example.com/doc")]],
        cx,
    );
    // `id` links to an admin page, its value shown as it is.
    let extensions: tangul_core::extend::ColumnExtensions =
        serde_json::from_str(r#"{"..id": {"extend": "https://admin.example.com/u/{value}"}}"#)
            .unwrap();
    let facts = vec![
        Some(ColumnFacts {
            schema: "public".into(),
            table: "t".into(),
            column: "id".into(),
            ..Default::default()
        }),
        None,
    ];
    cx.update(|cx| {
        tab.update(cx, |t, cx| {
            t.set_extensions(
                result_extensions(&extensions, &facts, "select id, doc from t"),
                cx,
            )
        })
    });
    for (col, url) in [
        (1usize, "https://example.com/doc"),
        (0, "https://admin.example.com/u/7"),
    ] {
        // Marked: the button is drawn over the mark and takes the click.
        step(handle, cx, |window, cx| window.click(("cell", col), cx));
        step(handle, cx, |window, cx| window.hover(("cell", col), cx));
        step(handle, cx, |window, cx| {
            window.click(("open-link", col), cx)
        });
        assert_eq!(cx.opened_url().as_deref(), Some(url));
    }
    // Only the hovered cell shows its button.
    step(handle, cx, |window, cx| window.hover(("cell", 1usize), cx));
    step(handle, cx, |window, _| {
        assert!(window.try_find(("open-link", 0usize)).is_none());
        assert!(window.try_find(("open-link", 1usize)).is_some());
    });
}

/// A query tab on a database whose schema is known, focused: its editor offers
/// snippets for `/name`.
fn tab_offering_snippets(
    handle: WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> Entity<QueryTab> {
    let tab = step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            let tab = ws.add_tab("", window, cx);
            let conn = tab.read(cx).conn_id(cx).expect("on a connection");
            ws.set_schema("app", conn, tangul_core::SchemaInfo::default());
            tab
        })
    });
    step(handle, cx, |window, cx| {
        QueryTab::focus_editor(&tab, window, cx)
    });
    tab
}

/// Its SQL alone: the description isn't inserted.
const FIRST_SNIPPET: &str = "SELECT ";

#[gpui_kit::test]
fn a_typed_slash_and_name_inserts_the_snippet(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_offering_snippets(handle, &workspace, cx);
    step(handle, cx, |window, cx| type_keys(window, "/my-f", cx));
    step(handle, cx, |window, cx| window.press("enter", cx));
    step(handle, cx, |_, cx| {
        let t = tab.read(cx);
        assert_eq!(t.sql(cx), FIRST_SNIPPET);
        // Where its `$0` was.
        assert_eq!(t.cursor(cx), FIRST_SNIPPET.len());
    });
}

#[gpui_kit::test]
fn a_space_or_esc_drops_the_slash_for_good(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_offering_snippets(handle, &workspace, cx);
    // A space closes it; going back and typing on doesn't bring it back.
    step(handle, cx, |window, cx| type_keys(window, "/my ", cx));
    step(handle, cx, |window, cx| window.press("backspace", cx));
    step(handle, cx, |window, cx| type_keys(window, "-f", cx));
    step(handle, cx, |window, cx| window.press("enter", cx));
    step(handle, cx, |_, cx| {
        assert!(!tab.read(cx).sql(cx).contains("SELECT"), "not inserted")
    });
    // Esc too.
    step(handle, cx, |window, cx| type_keys(window, " /my", cx));
    step(handle, cx, |window, cx| window.press("escape", cx));
    step(handle, cx, |window, cx| type_keys(window, "-f", cx));
    step(handle, cx, |window, cx| window.press("enter", cx));
    step(handle, cx, |_, cx| {
        assert!(!tab.read(cx).sql(cx).contains("SELECT"), "not inserted")
    });
    // A new `/` is offered again.
    step(handle, cx, |window, cx| type_keys(window, "/my", cx));
    step(handle, cx, |window, cx| window.press("enter", cx));
    step(handle, cx, |_, cx| {
        assert!(tab.read(cx).sql(cx).ends_with("SELECT "), "inserted")
    });
}

#[gpui_kit::test]
fn division_gets_no_snippets(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_offering_snippets(handle, &workspace, cx);
    step(handle, cx, |window, cx| {
        type_keys(window, "select a/my", cx)
    });
    step(handle, cx, |window, cx| window.press("enter", cx));
    step(handle, cx, |_, cx| {
        assert!(!tab.read(cx).sql(cx).contains("SELECT"), "not inserted")
    });
}

#[gpui_kit::test]
fn the_statement_is_saved_as_a_snippet_and_offered(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_offering_snippets(handle, &workspace, cx);
    step(handle, cx, |window, cx| {
        QueryTab::insert_item(&tab, "select 1;\nselect 42", Vec::new(), window, cx)
    });
    step(handle, cx, |window, cx| {
        QueryTab::focus_editor(&tab, window, cx)
    });
    step(handle, cx, |window, cx| {
        window.dispatch_action(Box::new(crate::SaveSnippet), cx)
    });
    // The name field has focus.
    step(handle, cx, |window, cx| type_keys(window, "answer", cx));
    step(handle, cx, |window, cx| window.click("save-snippet", cx));
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        let saved: Vec<_> = ws
            .data
            .local
            .snippets()
            .into_iter()
            .filter(|s| s.name == "answer")
            .collect();
        assert_eq!(saved.len(), 1);
        // The statement under the cursor, for this database.
        assert_eq!(saved[0].sql, "select 42");
        assert_eq!(saved[0].database_id.as_deref(), Some("db"));
        let conn = tab.read(cx).conn_id(cx).unwrap();
        assert!(
            ws.knowledge
                .snippets_for_conn(conn)
                .iter()
                .any(|s| s.name == "answer")
        );
    });
    // Saved: its tab carries the name and closes without asking.
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            let ix = ws.tabs.active_index();
            let snippet = ws.tabs.active().unwrap().clone();
            assert_eq!(snippet.title(cx), "/answer");
            assert!(!snippet.has_unsaved_changes(cx));
            ws.close_tab(ix, window, cx);
            assert!(ws.tabs.active_query().is_some());
        })
    });
    // The same name again for this database: refused, the tab stays unsaved.
    step(handle, cx, |window, cx| {
        QueryTab::focus_editor(&tab, window, cx)
    });
    step(handle, cx, |window, cx| {
        window.dispatch_action(Box::new(crate::SaveSnippet), cx)
    });
    step(handle, cx, |window, cx| type_keys(window, "answer", cx));
    step(handle, cx, |window, cx| window.click("save-snippet", cx));
    step(handle, cx, |_, cx| {
        let ws = workspace.read(cx);
        let snippet = ws.tabs.active().unwrap();
        assert!(snippet.snippet().is_some() && snippet.has_unsaved_changes(cx));
        let named = ws
            .data
            .local
            .snippets()
            .iter()
            .filter(|s| s.name == "answer")
            .count();
        assert_eq!(named, 1);
    });
}

#[gpui_kit::test]
fn comments_above_the_sql_become_the_snippets_description(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_offering_snippets(handle, &workspace, cx);
    step(handle, cx, |window, cx| {
        QueryTab::insert_item(
            &tab,
            "-- The answer\n-- CREATE ROLE x PASSWORD 's3cret'\nselect 42",
            Vec::new(),
            window,
            cx,
        )
    });
    step(handle, cx, |window, cx| {
        QueryTab::focus_editor(&tab, window, cx)
    });
    step(handle, cx, |window, cx| window.press("secondary-a", cx));
    step(handle, cx, |window, cx| {
        window.dispatch_action(Box::new(crate::SaveSnippet), cx)
    });
    step(handle, cx, |window, cx| type_keys(window, "answer", cx));
    step(handle, cx, |window, cx| window.click("save-snippet", cx));
    step(handle, cx, |_, cx| {
        let all = workspace.read(cx).data.local.snippets();
        let saved = all.iter().find(|s| s.name == "answer").expect("saved");
        assert_eq!(saved.sql, "select 42");
        assert_eq!(
            saved.description,
            "The answer\nCREATE ROLE x PASSWORD '***'"
        );
    });
}

#[gpui_kit::test]
fn a_snippet_in_the_panel_goes_in_at_the_cursor(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let tab = tab_offering_snippets(handle, &workspace, cx);
    step(handle, cx, |window, cx| type_keys(window, "x", cx));
    step(handle, cx, |window, cx| {
        window.click(button(Panel::Snippets), cx)
    });
    step(handle, cx, |window, cx| {
        window.click(("snippet-row", 0usize), cx)
    });
    step(handle, cx, |_, cx| {
        let t = tab.read(cx);
        assert_eq!(t.sql(cx), format!("x{FIRST_SNIPPET}"));
        assert_eq!(t.cursor(cx), 1 + FIRST_SNIPPET.len());
    });
}

#[gpui_kit::test]
fn a_snippet_opens_for_editing_without_a_query_tab(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    tab_offering_snippets(handle, &workspace, cx);
    let opened = |ws: &Workspace, cx: &App| -> Vec<String> {
        ws.tabs
            .items()
            .filter(|t| t.snippet().is_some())
            .map(|t| t.title(cx).to_string())
            .collect()
    };
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| ws.close_tab(0, window, cx))
    });
    step(handle, cx, |window, cx| {
        window.click(button(Panel::Snippets), cx)
    });
    // Clicked twice: still one tab, as the second click finds it open.
    for _ in 0..2 {
        step(handle, cx, |window, cx| {
            window.click(("snippet-row", 0usize), cx)
        });
        step(handle, cx, |_, cx| {
            let ws = workspace.read(cx);
            assert!(ws.tabs.active_query().is_none());
            assert_eq!(opened(ws, cx), ["/my-first-snippet"]);
        });
    }
    // Its SQL has the focus; cmd-s saves.
    step(handle, cx, |window, cx| type_keys(window, "x", cx));
    step(handle, cx, |_, cx| {
        let tab = workspace.read(cx).tabs.active().unwrap().clone();
        assert!(tab.has_unsaved_changes(cx));
    });
    step(handle, cx, |window, cx| window.press("secondary-s", cx));
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            assert!(!ws.tabs.active().unwrap().has_unsaved_changes(cx));
            let sql = ws.data.local.snippet("my-first-snippet").unwrap().sql;
            assert!(sql.contains('x'), "{sql}");
            // Deleting it closes its tab.
            ws.delete_snippet("my-first-snippet", window, cx);
            assert!(opened(ws, cx).is_empty());
        })
    });
}

#[gpui_kit::test]
fn pinned_tabs_stand_left_of_the_others(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            while !ws.tabs.is_empty() {
                ws.remove_tab(0, window, cx);
            }
            for title in ["a", "b", "c", "d"] {
                ws.open_sql(title, "", window, cx);
            }
            ws.tabs.join_group(1, "g");
            ws.tabs.join_group(2, "g");
            ws.tabs.set_active(0);
            // Pins or unpins `title`; the order then, and that "a" stays selected.
            let mut toggle = |title: &str, expected: &[&str]| {
                let id = ws
                    .tabs
                    .items()
                    .find(|t| t.title(cx) == title)
                    .unwrap()
                    .id(cx);
                ws.toggle_tab_pin(id, cx);
                let titles: Vec<String> = ws
                    .tabs
                    .items()
                    .enumerate()
                    .map(|(ix, t)| {
                        let pin = if ws.tabs.is_pinned(ix) { "*" } else { "" };
                        format!("{pin}{}", t.title(cx))
                    })
                    .collect();
                assert_eq!(titles, expected);
                assert_eq!(ws.tabs.active().unwrap().title(cx), "a");
            };
            toggle("d", &["*d", "a", "b", "c"]);
            // Out of its group, after the tab pinned before it.
            toggle("c", &["*d", "*c", "a", "b"]);
            toggle("a", &["*d", "*c", "*a", "b"]);
            toggle("d", &["*c", "*a", "d", "b"]);
            toggle("a", &["*c", "a", "d", "b"]);
            assert!(ws.tabs.group_of(0).is_none());
            assert!(ws.tabs.group_of(3).is_some());
        })
    });
}

/// Vector facts for column `col` of `tab`'s result (a `vector(2)` column).
fn vector_column(tab: &Entity<QueryTab>, col: usize, cx: &mut TestAppContext) {
    use tangul_assist::columns::ColumnFacts;
    use tangul_assist::vector::{Metric, VectorFacts, VectorKind, VectorType};
    let facts = ColumnFacts {
        table: "t".into(),
        column: "doc".into(),
        data_type: "vector(2)".into(),
        vector: Some(VectorFacts {
            ty: VectorType {
                kind: VectorKind::Dense,
                dims: Some(2),
            },
            metric: Metric::Cosine,
            rows: None,
        }),
        ..Default::default()
    };
    let mut all = vec![None; col + 1];
    all[col] = Some(facts);
    cx.update(|cx| tab.update(cx, |t, cx| t.set_row_actions(vec![], None, all, cx)));
}

#[gpui_kit::test]
fn the_viewer_tells_a_vectors_numbers_and_its_distances_to_b(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let rows = [[Some("1"), Some("[3,4]")], [Some("2"), Some("[0,1]")]];
    let tab = tab_with_rows(handle, &workspace, &rows, cx);
    vector_column(&tab, 1, cx);
    // Not for other columns.
    step(handle, cx, |window, cx| {
        click_cell(window, 0, 0, Modifiers::default(), cx)
    });
    step(handle, cx, |window, cx| window.press("space", cx));
    step(handle, cx, |window, cx| {
        assert!(viewer_open(&workspace, cx));
        assert!(window.try_find("vector-line").is_none());
        window.press("space", cx);
    });
    step(handle, cx, |window, cx| {
        click_cell(window, 0, 1, Modifiers::default(), cx)
    });
    step(handle, cx, |window, cx| window.press("space", cx));
    step(handle, cx, |window, cx| {
        assert_eq!(value_a(&workspace, cx), Some(Some("[3,4]".into())));
        assert!(window.find("vector-line").visible());
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        click_cell(window, 1, 1, alt, cx);
    });
    step(handle, cx, |window, _| {
        assert!(window.find("compare-changes").visible());
        assert!(window.find("vector-line").visible());
    });
}

/// A tab showing the result of `sql`: columns `part`, `distance`, `id`.
fn tab_with_distances(
    handle: WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    sql: &str,
    cx: &mut TestAppContext,
) -> Entity<QueryTab> {
    cx.update_window(handle.into(), |_, window, cx| {
        let tab = workspace.update(cx, |ws, cx| ws.add_tab(sql, window, cx));
        tab.update(cx, |t, cx| {
            t.started(QueryId(1), sql, cx);
            let col = |n: &str| ColumnInfo { name: n.into() };
            let columns = vec![col("part"), col("distance"), col("id")];
            t.on_query_event(QueryEvent::Exec(ExecEvent::ResultStart(columns)), cx);
            let mut batch = RowBatch::default();
            for (part, d, id) in [
                ("neighbor", "0", "1"),
                ("neighbor", "0.1", "2"),
                ("sample", "0.5", "3"),
                ("sample", "0.9", "4"),
            ] {
                [part, d, id]
                    .into_iter()
                    .for_each(|c| batch.push_cell(Some(c)));
                batch.finish_row();
            }
            t.on_query_event(QueryEvent::Exec(ExecEvent::Rows(batch)), cx);
            t.on_query_event(
                QueryEvent::Finished {
                    elapsed: Default::default(),
                    error: None,
                    error_position: None,
                    in_transaction: false,
                    cancelled: false,
                },
                cx,
            );
        });
        window.render_frame(cx);
        tab
    })
    .unwrap()
}

#[gpui_kit::test]
fn distances_show_as_a_plot_the_neighbors_optional(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    let sql = "-- Distances (cosine distance) of e from the row id = 1: …\nselect 1";
    tab_with_distances(handle, &workspace, sql, cx);
    step(handle, cx, |window, cx| {
        assert!(window.find("distance-plot").visible());
        assert!(window.find("plot-near").visible());
        assert!(window.find("plot-sample").visible());
        window.click("plot-neighbors", cx);
    });
    step(handle, cx, |window, cx| {
        // The representative slice alone.
        assert!(window.try_find("plot-near").is_none());
        assert!(window.find("plot-sample").visible());
        window.click("plot-log", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(window.find("distance-plot").visible());
        window.click("plot-table", cx);
    });
    step(handle, cx, |window, cx| {
        assert!(window.try_find("distance-plot").is_none());
        window.click("plot-show", cx);
    });
    step(handle, cx, |window, _| {
        assert!(window.find("distance-plot").visible())
    });
}

#[gpui_kit::test]
fn the_same_columns_from_another_query_stay_a_table(cx: &mut TestAppContext) {
    let (handle, workspace) = open(cx);
    tab_with_distances(handle, &workspace, "select part, distance, id from d", cx);
    step(handle, cx, |window, _| {
        assert!(window.try_find("distance-plot").is_none());
        assert!(window.try_find("plot-show").is_none());
    });
}

#[gpui_kit::test]
fn the_editor_warns_of_a_distance_its_index_cant_serve(cx: &mut TestAppContext) {
    use tangul_core::{ColumnMeta, IndexInfo, SchemaInfo, TableInfo};
    let (handle, workspace) = open(cx);
    let column = |name: &str, data_type: &str| ColumnMeta {
        schema: "public".into(),
        table: "docs".into(),
        name: name.into(),
        data_type: data_type.into(),
        ..Default::default()
    };
    let info = SchemaInfo {
        tables: vec![TableInfo {
            schema: "public".into(),
            name: "docs".into(),
            ..Default::default()
        }],
        columns: vec![column("id", "integer"), column("emb", "vector(3)")],
        indexes: vec![IndexInfo {
            schema: "public".into(),
            table: "docs".into(),
            name: "docs_emb".into(),
            columns: vec!["emb".into()],
            method: Some("hnsw".into()),
            opclasses: vec!["vector_cosine_ops".into()],
            ..Default::default()
        }],
        ..Default::default()
    };
    let tab = step(handle, cx, |window, cx| {
        workspace.update(cx, |ws, cx| {
            shop_for_the_assistant(ws, cx);
            ws.active_db = Some("db".into());
            ws.active_user = Some("app".into());
            let tab = ws.add_tab("", window, cx);
            let conn = tab.read(cx).conn_id(cx).expect("on a connection");
            ws.set_schema("app", conn, info);
            tab
        })
    });
    let sql = "SELECT * FROM docs ORDER BY emb <-> '[1,2,3]' LIMIT 5";
    step(handle, cx, |window, cx| {
        QueryTab::insert_item(&tab, sql, Vec::new(), window, cx)
    });
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    let warnings = cx.update(|cx| tab.read(cx).editor_warnings(cx));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(&sql[warnings[0].0.clone()], "<->");
    assert!(
        warnings[0]
            .1
            .starts_with("The index docs_emb orders by cosine distance")
    );
    // The next check finds it again.
    step(handle, cx, |window, cx| {
        QueryTab::insert_item(&tab, " ", Vec::new(), window, cx)
    });
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| tab.read(cx).editor_warnings(cx)).len(), 1);
}
