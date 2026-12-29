//! A snippet in a tab: name (what follows `/`) and description (never inserted) on
//! top, its SQL (what is) below. Knows nothing about the workspace: it saves
//! through the [`Saver`] it is handed.

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use tangul_core::TabId;
use tangul_core::snippet::{MAX_NAME, Snippet, valid_name};
use tangul_data::profiles::new_id;

use crate::SaveFile;
use crate::ui::{Severity, alert_card, form_note, form_row};

/// Stores a snippet and hands back what was stored (passwords masked), or says why
/// it can't be (its name is taken).
pub type Saver = Rc<dyn Fn(Snippet, &mut Window, &mut App) -> Result<Snippet, String>>;

pub struct SnippetTab {
    pub id: TabId,
    /// The fields as last saved; without an id: not yet.
    saved: Snippet,
    /// The database it is for unless it is offered for all.
    database_id: Option<String>,
    all_databases: bool,
    name: Entity<InputState>,
    description: Entity<TextareaState>,
    sql: Entity<EditorState>,
    error: Option<SharedString>,
    saver: Saver,
    _changes: [Subscription; 3],
}

impl SnippetTab {
    /// Filled from `snippet`; one without an id is a new one, unsaved.
    pub fn new(
        id: TabId,
        snippet: Snippet,
        saver: Saver,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("name-to-type-after-slash")
                .default_value(snippet.name.clone())
        });
        let description = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("What it is for")
                .default_value(snippet.description.clone())
        });
        let sql = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .placeholder("SELECT ...")
                .default_value(snippet.sql.clone())
        });
        let changed = |this: &mut Self, ev: &InputEvent, cx: &mut Context<Self>| {
            if matches!(ev, InputEvent::Change) {
                this.error = None;
                cx.notify();
            }
        };
        let changes = [
            cx.subscribe(&name, move |this, _, ev, cx| changed(this, ev, cx)),
            cx.subscribe(&description, move |this, _, ev, cx| changed(this, ev, cx)),
            cx.subscribe(&sql, move |this, _, ev, cx| changed(this, ev, cx)),
        ];
        Self {
            id,
            all_databases: snippet.database_id.is_none(),
            database_id: snippet.database_id.clone(),
            saved: if snippet.id.is_empty() {
                Snippet {
                    database_id: snippet.database_id,
                    ..Snippet::default()
                }
            } else {
                snippet
            },
            name,
            description,
            sql,
            error: None,
            saver,
            _changes: changes,
        }
    }

    pub fn title(&self) -> SharedString {
        if self.saved.id.is_empty() {
            "New snippet".into()
        } else {
            format!("/{}", self.saved.name).into()
        }
    }

    /// The saved snippet's id.
    pub fn snippet_id(&self) -> Option<&str> {
        Some(self.saved.id.as_str()).filter(|id| !id.is_empty())
    }

    /// The database it is for, if not for all of them.
    pub fn database_id(&self) -> Option<&str> {
        self.database_id.as_deref().filter(|_| !self.all_databases)
    }

    /// The fields as they are now.
    fn draft(&self, cx: &App) -> Snippet {
        Snippet {
            id: self.saved.id.clone(),
            name: self.name.read(cx).value().to_string(),
            description: self.description.read(cx).value().to_string(),
            sql: self.sql.read(cx).value().to_string(),
            database_id: self.database_id().map(Into::into),
        }
    }

    pub fn has_unsaved_changes(&self, cx: &App) -> bool {
        self.draft(cx) != self.saved
    }

    /// The name while there is none yet, else the SQL.
    pub fn focus(tab: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let t = tab.read(cx);
        if t.name.read(cx).value().is_empty() {
            let name = t.name.clone();
            name.update(cx, |n, cx| n.focus(window, cx));
        } else {
            let sql = t.sql.clone();
            sql.update(cx, |e, cx| e.focus(window, cx));
        }
    }

    /// Saves it; `false` (and why, above the SQL) if it doesn't fit.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let result = checked(self.draft(cx)).and_then(|s| (self.saver)(s, window, cx));
        cx.notify();
        match result {
            Ok(stored) => {
                self.show(&stored, window, cx);
                self.saved = stored;
                self.error = None;
                true
            }
            Err(e) => {
                self.error = Some(e.into());
                false
            }
        }
    }

    /// Puts what was stored into the fields where it differs (trimmed, masked).
    fn show(&mut self, stored: &Snippet, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.draft(cx);
        if now.name != stored.name {
            let name = stored.name.clone();
            self.name.update(cx, |n, cx| n.set_value(name, window, cx));
        }
        if now.description != stored.description {
            let text = stored.description.clone();
            self.description
                .update(cx, |d, cx| d.set_value(text, window, cx));
        }
        if now.sql != stored.sql {
            let sql = stored.sql.clone();
            self.sql.update(cx, |e, cx| e.set_value(sql, window, cx));
        }
    }

    fn save_action(&mut self, _: &SaveFile, window: &mut Window, cx: &mut Context<Self>) {
        self.save(window, cx);
    }
}

/// `draft` ready to be stored (trimmed, with an id), or what is wrong with it.
fn checked(draft: Snippet) -> Result<Snippet, String> {
    let name = draft.name.trim().to_string();
    if name.is_empty() {
        return Err("Name is required".into());
    }
    if !valid_name(&name) {
        return Err(format!(
            "Name: lowercase letters, digits, - and _ only, at most {MAX_NAME}"
        ));
    }
    if draft.sql.trim().is_empty() {
        return Err("SQL is required".into());
    }
    Ok(Snippet {
        id: if draft.id.is_empty() {
            new_id()
        } else {
            draft.id
        },
        name,
        description: draft.description.trim().to_string(),
        sql: draft.sql.trim_end().to_string(),
        database_id: draft.database_id,
    })
}

impl Render for SnippetTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let unsaved = self.has_unsaved_changes(cx);
        let save = Button::new("save-snippet")
            .label("Save")
            .small()
            .when(unsaved, |b| b.primary())
            .when(!unsaved, |b| b.ghost())
            .tooltip("Save (⌘S)")
            .on_click(cx.listener(|this, _, window, cx| {
                this.save(window, cx);
            }));
        v_flex()
            .size_full()
            // ⌘S, as in the other editors.
            .key_context("QueryEditor")
            .on_action(cx.listener(Self::save_action))
            .child(
                v_flex()
                    .flex_shrink_0()
                    .p_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(form_row(
                        "Name",
                        None,
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(Input::new(&self.name)))
                            .child(save),
                        cx,
                    ))
                    .child(form_note(
                        "Type / and the name in the editor to insert the SQL",
                        cx,
                    ))
                    .child(form_row(
                        "Description",
                        None,
                        Textarea::new(&self.description),
                        cx,
                    ))
                    .child(form_note(
                        "Shown in lists, never inserted. $0 in the SQL marks where the cursor lands",
                        cx,
                    ))
                    .when(self.database_id.is_some(), |this| {
                        this.child(
                            Checkbox::new("snippet-all-databases")
                                .label("Offer for all databases")
                                .checked(self.all_databases)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.all_databases = *checked;
                                    this.error = None;
                                    cx.notify();
                                })),
                        )
                    })
                    .children(
                        self.error
                            .clone()
                            .map(|e| alert_card(Severity::Error, e, cx)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(Editor::new(&self.sql).h_full().bordered(false)),
            )
    }
}
