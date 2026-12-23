//! Form for a snippet: name (what follows `/`), description, SQL, and whether it
//! is offered for every database. Rendered inside a dialog.

use gpui_kit::component::{
    ActiveTheme as _,
    checkbox::Checkbox,
    input::{Input, InputState, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use tangul_core::snippet::{MAX_NAME, Snippet, valid_name};
use tangul_data::profiles::new_id;

use crate::ui::{Severity, alert_card, form_note, form_row};

pub struct SnippetForm {
    id: Option<String>,
    database_id: Option<String>,
    all_databases: bool,
    name: Entity<InputState>,
    description: Entity<InputState>,
    sql: Entity<TextareaState>,
    error: Option<SharedString>,
}

impl SnippetForm {
    /// `existing` is updated in place (keeping its id); otherwise a new snippet
    /// with `sql` for `database_id` (every database without one).
    pub fn new(
        existing: Option<&Snippet>,
        sql: String,
        database_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (name, description, sql) = match existing {
            Some(s) => (s.name.clone(), s.description.clone(), s.sql.clone()),
            None => (String::new(), String::new(), sql),
        };
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("name-to-type-after-slash")
                .default_value(name)
        });
        let description = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("What it is for")
                .default_value(description)
        });
        let sql = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 12)
                .placeholder("select …")
                .default_value(sql)
        });
        Self {
            id: existing.map(|s| s.id.clone()),
            all_databases: existing.map_or(database_id.is_none(), |s| s.database_id.is_none()),
            database_id: existing.map_or(database_id, |s| s.database_id.clone()),
            name,
            description,
            sql,
            error: None,
        }
    }

    /// The snippet, or `None` (and why, in the form) if it doesn't fit. Whether
    /// its name is taken is for the caller to check ([`Self::set_error`]).
    pub fn submit(&mut self, cx: &mut Context<Self>) -> Option<Snippet> {
        let name = self.name.read(cx).value().trim().to_string();
        let sql = self.sql.read(cx).value().trim_end().to_string();
        let error = if name.is_empty() {
            Some("Name is required".to_string())
        } else if !valid_name(&name) {
            Some(format!(
                "Name: lowercase letters, digits, - and _ only, at most {MAX_NAME}"
            ))
        } else if sql.trim().is_empty() {
            Some("SQL is required".to_string())
        } else {
            None
        };
        if let Some(error) = error {
            self.set_error(error, cx);
            return None;
        }
        Some(Snippet {
            id: self.id.clone().unwrap_or_else(new_id),
            name,
            description: self.description.read(cx).value().trim().to_string(),
            sql,
            database_id: if self.all_databases {
                None
            } else {
                self.database_id.clone()
            },
        })
    }

    /// The name field, to focus once the dialog is there (it takes the focus when
    /// it opens).
    pub fn name_field(&self, cx: &App) -> FocusHandle {
        self.name.read(cx).focus_handle(cx)
    }

    pub fn set_error(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(error.into());
        cx.notify();
    }
}

impl Render for SnippetForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        v_flex()
            .gap_2()
            .child(form_row("Name", None, Input::new(&self.name), cx))
            .child(form_note(
                "Type / and the name in the editor to insert it",
                cx,
            ))
            .child(form_row(
                "Description",
                None,
                Input::new(&self.description),
                cx,
            ))
            .child(
                v_flex()
                    .pt_2()
                    .child(Textarea::new(&self.sql).font_family(mono)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("$0 marks where the cursor lands"),
            )
            .when(self.database_id.is_some(), |this| {
                this.child(
                    Checkbox::new("snippet-all-databases")
                        .label("Offer for all databases")
                        .checked(self.all_databases)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.all_databases = *checked;
                            cx.notify();
                        })),
                )
            })
            .children(
                self.error
                    .clone()
                    .map(|e| alert_card(Severity::Error, e, cx)),
            )
    }
}
