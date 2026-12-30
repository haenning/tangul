mod ai_settings;
mod assets;
mod assistant;
mod board;
mod bookmark_form;
mod chart;
mod completion;
mod connection;
mod connection_form;
mod file_tab;
mod menu;
mod monitor;
mod notes;
mod palette;
mod perf;
mod picture;
mod query_router;
mod query_tab;
mod result_view;
mod settings;
mod snippet_tab;
mod syntax;
mod tabs;
mod theme;
mod ui;
mod workspace;

use gpui_kit::component::{Root, Theme, ThemeMode, TitleBar};
use gpui_kit::*;

actions!(
    tangul,
    [
        RunQuery,
        RunAll,
        FormatQuery,
        InspectValue,
        CloseValueViewer,
        CopyMark,
        MarkAll,
        ExtendMarkUp,
        ExtendMarkDown,
        ExtendMarkLeft,
        ExtendMarkRight,
        ClearMark,
        ToggleRightSidebar,
        BookmarkQuery,
        SaveSnippet,
        SaveFile,
        NewTab,
        CloseTab,
        ToggleSidebar,
        OpenPalette,
        OpenSettings,
        NextSidebarPanel,
        PrevSidebarPanel,
        NewDatabase,
        OpenSqliteFile,
        HideApp,
        HideOthers,
        ShowAll,
        Quit
    ]
);

/// A new id for a tab or a query, unique while the app runs.
pub(crate) fn next_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn main() {
    // Settings files written by an older version get this version's layout first
    // (the old text stays next to each as `.bak`), before anything reads them.
    if let Some(dir) = tangul_data::config::config_dir() {
        for problem in tangul_data::upgrade::upgrade_all(&dir) {
            eprintln!("could not upgrade {problem}");
        }
    }
    #[cfg(feature = "demo")]
    if let Some(out) = std::env::var_os("TANGUL_DEMO") {
        workspace::demo::record(std::path::Path::new(&out));
        return;
    }
    // The engine owns its own tokio runtime thread; the UI only exchanges messages.
    let (engine, events) = tangul_engine::start();

    let app = application().with_assets(assets::AppAssets);
    // macOS keeps the app running when its window closes; clicking the Dock icon
    // then asks for a window again.
    {
        let (engine, events) = (engine.clone(), events.clone());
        app.on_reopen(move |cx| {
            // The value viewer's own window isn't the main one.
            let main_open = cx.windows().iter().any(|w| {
                w.downcast::<Root>()
                    .and_then(|root| root.read(cx).ok())
                    .is_some_and(|root| {
                        root.view()
                            .clone()
                            .downcast::<workspace::Workspace>()
                            .is_ok()
                    })
            });
            if !main_open {
                open_main_window(engine.clone(), events.clone(), cx);
            }
        });
    }
    app.run(move |cx| {
        init(cx);
        syntax::init();
        Theme::change(ThemeMode::Dark, None, cx);
        settings::init(cx);

        bind_keys(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &HideApp, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
        cx.set_menus(menu::menus());

        open_main_window(engine, events, cx);
        cx.activate(true);
    });
}

/// The app's key bindings (also used by the UI tests).
fn bind_keys(cx: &mut App) {
    let bindings = [
        // Must win over the editor's own `secondary-enter` (newline), hence the
        // same depth ("Input") and registration after gpui_kit::init.
        key("secondary-enter", RunQuery, Some("QueryEditor > Input"), cx),
        key(
            "secondary-shift-enter",
            RunAll,
            Some("QueryEditor > Input"),
            cx,
        ),
        key(
            "secondary-d",
            BookmarkQuery,
            Some("QueryEditor > Input"),
            cx,
        ),
        // DataGrip's "Reformat code".
        key(
            "alt-secondary-l",
            FormatQuery,
            Some("QueryEditor > Input"),
            cx,
        ),
        key("secondary-s", SaveFile, Some("QueryEditor > Input"), cx),
        key("secondary-t", NewTab, Some("Workspace"), cx),
        key("secondary-w", CloseTab, Some("Workspace"), cx),
        key("secondary-b", ToggleSidebar, Some("Workspace"), cx),
        key("alt-secondary-b", ToggleRightSidebar, Some("Workspace"), cx),
        // On a result: open the value viewer on the selected cell, or close it (like
        // Quick Look).
        key("space", InspectValue, Some("DataTable"), cx),
        // In a text field Space is text, before the grid's binding above and a
        // popover's (gpui-kit confirms with Space): a column filter's value.
        key("space", NoAction, Some("Input"), cx),
        // The result grid's mark. Esc: registered before the viewer's, so it is tried
        // after it (the viewer propagates when closed), then the table's own Esc.
        key("secondary-c", CopyMark, Some("DataTable"), cx),
        key("secondary-a", MarkAll, Some("DataTable"), cx),
        key("shift-up", ExtendMarkUp, Some("DataTable"), cx),
        key("shift-down", ExtendMarkDown, Some("DataTable"), cx),
        key("shift-left", ExtendMarkLeft, Some("DataTable"), cx),
        key("shift-right", ExtendMarkRight, Some("DataTable"), cx),
        key("escape", ClearMark, Some("DataTable"), cx),
        // Before the table's own Esc (clears the selection), which runs when the
        // viewer is closed. Popovers, inputs and dialogs inside are deeper and
        // close first.
        key("escape", CloseValueViewer, Some("DataTable"), cx),
        key("escape", CloseValueViewer, Some("ValueViewer"), cx),
        key("secondary-shift-p", OpenPalette, Some("Workspace"), cx),
        key("secondary-,", OpenSettings, Some("Workspace"), cx),
        // In the command palette: switch the sidebar panel.
        key("tab", NextSidebarPanel, Some("Palette"), cx),
        key("shift-tab", PrevSidebarPanel, Some("Palette"), cx),
        key("secondary-q", Quit, None, cx),
        key("secondary-o", OpenSqliteFile, Some("Workspace"), cx),
    ];
    cx.bind_keys(bindings);
    // The macOS app menu's usual keys (elsewhere ctrl-h is no shortcut).
    #[cfg(target_os = "macos")]
    {
        let bindings = [
            key("cmd-h", HideApp, None, cx),
            key("alt-cmd-h", HideOthers, None, cx),
        ];
        cx.bind_keys(bindings);
    }
}

/// A key binding; `secondary-` is cmd on macOS and ctrl elsewhere.
fn key<A: Action>(keys: &str, action: A, context: Option<&str>, cx: &App) -> KeyBinding {
    let context = context
        .map(|c| std::rc::Rc::new(KeyBindingContextPredicate::parse(c).expect("a key context")));
    KeyBinding::load(keys, Box::new(action), context, false, None, cx).expect("a key binding")
}

/// Opens the workspace window. Only one exists at a time: the engine's event stream
/// goes to the workspace that is alive.
fn open_main_window(
    engine: tangul_engine::EngineHandle,
    events: async_channel::Receiver<tangul_engine::Event>,
    cx: &mut App,
) {
    let options = WindowOptions {
        // The title is not drawn (custom title bar) but names the window in the
        // Dock's and the Window menu's window list.
        titlebar: Some(TitlebarOptions {
            title: Some("tangul".into()),
            ..TitleBar::title_bar_options()
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1280.), px(800.)),
            cx,
        ))),
        ..Default::default()
    };
    cx.spawn(async move |cx| {
        cx.open_window(options, |window, cx| {
            let view = cx.new(|cx| {
                workspace::Workspace::new(engine, events, tangul_data::Data::open(), window, cx)
            });
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("failed to open window");
    })
    .detach();
}
