//! Snippets: the dialog, saving, deleting, inserting, and the sidebar panel. What
//! `/name` offers in the editor comes from the knowledge pool, filled here.

use super::*;
use crate::snippet_form::SnippetForm;
use crate::ui::{dialog_form, enter_saves, hover_actions};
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

    /// Asks for name, description and SQL and saves the snippet (updating
    /// `existing` if set).
    pub(super) fn open_snippet_dialog(
        &mut self,
        existing: Option<String>,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = existing.and_then(|id| self.data.local.snippet(&id));
        let title = if existing.is_some() {
            "Edit snippet"
        } else {
            "Save as snippet"
        };
        let db_id = self.active_db.clone();
        let form = cx.new(|cx| SnippetForm::new(existing.as_ref(), sql, db_id, window, cx));
        let workspace = cx.entity().downgrade();
        window.open_dialog(cx, {
            let form = form.clone();
            move |dialog, _, _| {
                let save = {
                    let (form, workspace) = (form.clone(), workspace.clone());
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        let Some(snippet) = form.update(cx, |f, cx| f.submit(cx)) else {
                            return;
                        };
                        let saved = workspace
                            .update(cx, |ws, cx| ws.save_snippet(snippet, window, cx))
                            .unwrap_or(Ok(()));
                        match saved {
                            Ok(()) => window.close_dialog(cx),
                            Err(e) => form.update(cx, |f, cx| f.set_error(e, cx)),
                        }
                    }
                };
                dialog
                    .on_ok(enter_saves(save.clone()))
                    .title(title)
                    .w(px(520.))
                    .child(dialog_form(form.clone()))
                    .footer(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .justify_end()
                            .child(
                                Button::new("cancel")
                                    .label("Cancel")
                                    .ghost()
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                Button::new("save-snippet")
                                    .label("Save")
                                    .primary()
                                    .on_click(save),
                            ),
                    )
            }
        });
        window.defer(cx, move |window, cx| {
            let name = form.read(cx).name_field(cx);
            window.focus(&name, cx);
        });
    }

    /// Saves `snippet`, unless another one has its name in the same place (then
    /// why, for the form).
    pub(super) fn save_snippet(
        &mut self,
        mut snippet: Snippet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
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
        snippet.sql = tangul_assist::redact::redact(&snippet.sql).into_owned();
        if let Err(e) = local.upsert_snippet(&snippet) {
            window.push_notification(
                Notification::error(format!("Could not save snippet: {e:#}")),
                cx,
            );
        }
        self.reload_snippets();
        cx.notify();
        Ok(())
    }

    pub(super) fn delete_snippet(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.data.local.delete_snippet(id) {
            window.push_notification(
                Notification::error(format!("Could not delete snippet: {e:#}")),
                cx,
            );
        }
        self.reload_snippets();
        cx.notify();
    }

    /// Puts the snippet in at the cursor of the active query tab, or in a new tab.
    pub(super) fn insert_snippet(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snippet) = self.data.local.snippet(id) else {
            return;
        };
        let tab = match self.tabs.active_query().cloned() {
            Some(tab) => tab,
            None => self.add_tab("", window, cx),
        };
        tab.update(cx, |t, cx| t.insert_snippet(&snippet, window, cx));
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
        let snippets: Vec<Snippet> = all
            .into_iter()
            .filter(|s| {
                search.is_empty()
                    || s.name.contains(&search)
                    || s.description.to_lowercase().contains(&search)
                    || s.sql.to_lowercase().contains(&search)
            })
            .collect();
        let count = snippets.len();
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
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("SNIPPETS")
                    .child(
                        Button::new("new-snippet")
                            .icon(IconName::Plus)
                            .ghost()
                            .xsmall()
                            .tooltip("New snippet")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_snippet_dialog(None, String::new(), window, cx)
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
                    count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|ix| this.render_snippet_row(ix, &snippets[ix], cx))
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
        let detail = if snippet.description.is_empty() {
            tangul_assist::snippets::preview(&snippet.sql).to_string()
        } else {
            snippet.description.clone()
        };
        let global = snippet.database_id.is_none();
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
                        this.open_snippet_dialog(Some(edit_id.clone()), String::new(), window, cx)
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
            .h(px(BOOKMARK_ROW_HEIGHT))
            .px_2()
            .gap_1p5()
            .items_center()
            .rounded(theme.radius)
            .hover(|s| s.bg(theme.sidebar_accent))
            .cursor_pointer()
            .child(
                Icon::new(Lucide::SquareSlash)
                    .xsmall()
                    .text_color(theme.muted_foreground),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_1()
                            .text_sm()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(format!("/{}", snippet.name)),
                            )
                            .when(global, |this| {
                                this.child(
                                    Icon::new(IconName::Globe)
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                )
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(detail),
                    ),
            )
            .child(actions)
            .on_click(
                cx.listener(move |this, _, window, cx| this.insert_snippet(&insert_id, window, cx)),
            )
            .into_any_element()
    }
}
