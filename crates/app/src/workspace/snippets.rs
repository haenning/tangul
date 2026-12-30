//! Snippets: their tabs, saving, deleting, inserting, and the sidebar panel. What
//! `/name` offers in the editor comes from the knowledge pool, filled here.

use super::*;
use crate::snippet_tab::{Saver, SnippetTab};
use crate::ui::{hover_actions, list_heading, panel_title, wrapped_tooltip};
use tangul_core::snippet::{Snippet, for_database};

impl Workspace {
    /// `local.db`'s snippets into the knowledge pool, for the editor's `/name`.
    pub(super) fn reload_snippets(&self) {
        self.knowledge.set_snippets(self.data.local.snippets());
    }

    /// The snippets of the active database, and the global ones.
    fn active_snippets(&self) -> Vec<Snippet> {
        for_database(&self.data.local.snippets(), self.active_db.as_deref())
    }

    /// Opens `snippet` in its own tab (or shows the one it is open in); one without
    /// an id is a new one, stored once it is saved there.
    pub(super) fn open_snippet(
        &mut self,
        snippet: Snippet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.snippet_tab(&snippet.id, cx) {
            Some(ix) => self.tabs.set_active(ix),
            None => {
                let id = TabId(self.next_id());
                let workspace = cx.entity().downgrade();
                let saver: Saver = Rc::new(move |snippet, _, cx| {
                    workspace
                        .update(cx, |ws, cx| ws.save_snippet(snippet, cx))
                        .unwrap_or_else(|e| Err(e.to_string()))
                });
                let tab = cx.new(|cx| SnippetTab::new(id, snippet, saver, window, cx));
                self.tabs.push(TabItem::Snippet(tab), None);
            }
        }
        if let Some(tab) = self.tabs.active().cloned() {
            tab.focus(window, cx);
        }
        cx.notify();
    }

    /// The tab the stored snippet `id` is open in.
    fn snippet_tab(&self, id: &str, cx: &App) -> Option<usize> {
        self.tabs.items().position(|t| {
            t.snippet()
                .is_some_and(|s| s.read(cx).snippet_id() == Some(id))
        })
    }

    /// Saves `snippet`, unless another one has its name in the same place (then
    /// why, for its tab). What was stored comes back.
    pub(super) fn save_snippet(
        &mut self,
        mut snippet: Snippet,
        cx: &mut Context<Self>,
    ) -> Result<Snippet, String> {
        let local = &self.data.local;
        if local
            .snippet_named(&snippet.name, snippet.database_id.as_deref(), &snippet.id)
            .is_some()
        {
            let place = if snippet.database_id.is_some() {
                "for this database"
            } else {
                "for all databases"
            };
            return Err(format!(
                "There is a snippet /{} {place} already",
                snippet.name
            ));
        }
        // Passwords (`CREATE ROLE … PASSWORD '…'`) are never kept.
        for text in [&mut snippet.sql, &mut snippet.description] {
            *text = tangul_assist::redact::redact(text).into_owned();
        }
        local
            .upsert_snippet(&snippet)
            .map_err(|e| format!("Could not save snippet: {e:#}"))?;
        self.reload_snippets();
        cx.notify();
        Ok(snippet)
    }

    pub(super) fn delete_snippet(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.data.local.delete_snippet(id) {
            window.push_notification(
                Notification::error(format!("Could not delete snippet: {e:#}")),
                cx,
            );
        } else if let Some(ix) = self.snippet_tab(id, cx) {
            self.remove_tab(ix, window, cx);
        }
        self.reload_snippets();
        cx.notify();
    }

    /// Puts the snippet in at the cursor of the active query tab; opens it for
    /// editing where there is none (a board, a settings tab, no tab).
    pub(super) fn insert_snippet(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snippet) = self.data.local.snippet(id) else {
            return;
        };
        match self.tabs.active_query().cloned() {
            Some(tab) => tab.update(cx, |t, cx| t.insert_snippet(&snippet, window, cx)),
            None => self.open_snippet(snippet, window, cx),
        }
    }

    pub(super) fn render_snippets_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let search = self
            .panels
            .snippet_search
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let all = self.active_snippets();
        let total = all.len();
        // The database's own first, each part under a heading (`Err`).
        let (global, own): (Vec<Snippet>, Vec<Snippet>) = all
            .into_iter()
            .filter(|s| {
                search.is_empty()
                    || s.name.contains(&search)
                    || s.description.to_lowercase().contains(&search)
                    || s.sql.to_lowercase().contains(&search)
            })
            .partition(|s| s.database_id.is_none());
        let mut rows: Vec<Result<(usize, Snippet), &str>> = Vec::new();
        let mut count = 0;
        for (heading, part) in [("This database", own), ("Every database", global)] {
            if !part.is_empty() {
                rows.push(Err(heading));
            }
            for snippet in part {
                rows.push(Ok((count, snippet)));
                count += 1;
            }
        }
        let empty = match (total, count) {
            (0, _) => Some("No snippets yet. Select SQL, then Edit → Save as Snippet…"),
            (_, 0) => Some("No matching snippets."),
            _ => None,
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .h_9()
                    .pl_3()
                    .pr_1()
                    .items_center()
                    .justify_between()
                    .child(panel_title("Snippets", cx))
                    .child(
                        Button::new("new-snippet")
                            .icon(IconName::Plus)
                            .ghost()
                            .xsmall()
                            .tooltip("New snippet")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let draft = Snippet {
                                    database_id: this.active_db.clone(),
                                    ..Snippet::default()
                                };
                                this.open_snippet(draft, window, cx)
                            })),
                    ),
            )
            .when(total > 0, |this| {
                this.child(
                    div().px_2().pb_2().child(
                        Input::new(&self.panels.snippet_search)
                            .small()
                            .cleanable(true),
                    ),
                )
            })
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
                    "snippets",
                    rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|row| match &rows[row] {
                                Ok((ix, snippet)) => this.render_snippet_row(*ix, snippet, cx),
                                Err(heading) => {
                                    list_heading(*heading, LINE_ROW_HEIGHT, cx).into_any_element()
                                }
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .px_1()
                .flex_1(),
            )
    }

    fn render_snippet_row(
        &self,
        ix: usize,
        snippet: &Snippet,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        // Without a description the hover shows the SQL.
        let description = one_line(&snippet.description, 200);
        let tooltip = if description.is_empty() {
            one_line(&snippet.sql, TOOLTIP_SQL)
        } else {
            snippet.description.clone()
        };
        let (insert_id, edit_id, delete_id) =
            (snippet.id.clone(), snippet.id.clone(), snippet.id.clone());
        let group: SharedString = format!("snippet-{ix}").into();
        let actions = hover_actions(group.clone(), theme.sidebar_accent)
            .child(
                Button::new(("snippet-edit", ix))
                    .icon(Icon::new(Lucide::Pencil))
                    .ghost()
                    .xsmall()
                    .tooltip("Edit")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        if let Some(snippet) = this.data.local.snippet(&edit_id) {
                            this.open_snippet(snippet, window, cx)
                        }
                    })),
            )
            .child(
                Button::new(("snippet-delete", ix))
                    .icon(IconName::Delete)
                    .ghost()
                    .xsmall()
                    .tooltip("Delete")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.delete_snippet(&delete_id, window, cx)
                    })),
            );
        h_flex()
            .id(("snippet-row", ix))
            .test_support()
            .group(group)
            .relative()
            .w_full()
            .h(px(LINE_ROW_HEIGHT))
            .px_2()
            .gap_1p5()
            .items_center()
            .rounded(theme.radius)
            .hover(|s| s.bg(theme.sidebar_accent))
            .cursor_pointer()
            .child(
                h_flex()
                    .flex_none()
                    .max_w_full()
                    .text_sm()
                    .font_family(theme.mono_font_family.clone())
                    .child(div().text_color(theme.muted_foreground).child("/"))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(snippet.name.clone()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(description),
            )
            .child(actions)
            .tooltip(wrapped_tooltip(tooltip))
            .on_click(
                cx.listener(move |this, _, window, cx| this.insert_snippet(&insert_id, window, cx)),
            )
            .into_any_element()
    }
}
