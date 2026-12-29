//! Bridges `tangul_assist::complete` into the editor's completion menu, and
//! `tangul_assist::complete::continuation` into its ghost text (Tab takes it).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::Result;
use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt as _};
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    InlineCompletionContext, InlineCompletionItem, InlineCompletionResponse, TextEdit,
};
use tangul_assist::complete::{SuggestionKind, complete, continuation};
use tangul_assist::hints::ValueHints;
use tangul_assist::snippets::{expand, matching, slash_at, summary};
use tangul_assist::usage::column_key;
use tangul_core::snippet::{Snippet, is_name_char};
use tangul_service::knowledge::Knowledge;

use crate::query_tab::QueryTab;
use crate::workspace::LookRequest;

/// What the editor and its completion menu share. Items of the last menu whose
/// cursor goes inside them (`''`, a snippet's `$0`): the inserted text and where
/// in it the cursor goes; the editor moves the cursor there after such an insert,
/// which the menu itself can't. And the `/` just typed that the menu offers
/// snippets for (`assist::snippets`): only one typed, never one the cursor came
/// back to; a space, Esc or leaving it drops it for good.
#[derive(Clone, Default)]
pub struct MenuState {
    items: Arc<Mutex<Vec<(String, usize)>>>,
    slash: Arc<Mutex<Option<usize>>>,
}

impl MenuState {
    pub(crate) fn set(&self, items: Vec<(String, usize)>) {
        *self.items.lock().unwrap_or_else(PoisonError::into_inner) = items;
    }

    /// Where the cursor goes when `before` (the text before it) ends with one of
    /// the items: just inserted. Forgets them.
    pub fn cursor_after(&self, before: &str) -> Option<usize> {
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        let at = items
            .iter()
            .find(|(insert, _)| before.ends_with(insert.as_str()))
            .map(|(insert, at)| before.len() - insert.len() + at);
        if at.is_some() {
            items.clear();
        }
        at
    }

    fn slash(&self) -> MutexGuard<'_, Option<usize>> {
        self.slash.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where the `/` the menu offers snippets for is, if any.
    pub fn armed(&self) -> Option<usize> {
        *self.slash()
    }

    fn arm(&self, at: usize) {
        *self.slash() = Some(at);
    }

    /// The `/` gets no snippets anymore.
    pub fn disarm(&self) {
        *self.slash() = None;
    }

    /// The cursor moved to `cursor` in `text`: still right after the armed `/` and
    /// the name typed after it, or the `/` is dropped.
    pub fn cursor_moved(&self, text: &str, cursor: usize) {
        let mut slash = self.slash();
        let Some(at) = *slash else { return };
        let still = cursor > at
            && text.get(at..cursor).is_some_and(|t| {
                t.starts_with('/') && t[1..].chars().all(|c| is_name_char(c.to_ascii_lowercase()))
            });
        if !still {
            *slash = None;
        }
    }
}

pub struct SqlCompletion {
    /// Schema, usage and most run queries of the tab's connection, from the one pool.
    pub knowledge: Knowledge,
    pub tab: WeakEntity<QueryTab>,
    pub menu: MenuState,
    /// Where to ask for a quick look at a column's values (the workspace).
    pub looks: async_channel::Sender<LookRequest>,
}

impl CompletionProvider for SqlCompletion {
    fn completions(
        &self,
        rope: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let empty = || Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        let Some(conn) = self.tab.upgrade().and_then(|t| t.read(cx).conn_id(cx)) else {
            return empty();
        };
        let Some((schema, usage)) = self.knowledge.for_conn(conn) else {
            return empty();
        };
        let rope = rope.clone();
        if let Some(at) = self.menu.armed() {
            let text = rope.to_string();
            let slash = slash_at(&text, offset, schema.dialect().lexing());
            match slash.filter(|s| s.at() == at) {
                Some(slash) => {
                    let snippets = self.knowledge.snippets_for_conn(conn);
                    let items = snippet_items(&text, &rope, &slash, &snippets, &self.menu);
                    return Task::ready(Ok(CompletionResponse::Array(items)));
                }
                None => self.menu.disarm(),
            }
        }
        let history = self.knowledge.history_for_conn(conn);
        let looked_at = self.knowledge.quick_values_for_conn(conn);
        let (menu, looks) = (self.menu.clone(), self.looks.clone());
        cx.background_spawn(async move {
            let text = rope.to_string();
            // Values for columns: compared with before, frequent in the data.
            let mut hints = ValueHints::from_history(&history, &schema);
            for ((s, t, c), values) in looked_at {
                hints.add_data(column_key(&s, &t, &c), &values, schema.dialect());
            }
            let completion = complete(&text, offset, &schema, &usage, &hints);
            // Shown from the next keystroke on.
            if let Some(column) = completion.sample.clone() {
                let _ = looks.try_send((conn, column));
            }
            // Without a word being typed (after a space, `(`, `'`) only where what
            // follows is clear: a table, a unit, a value for the column, ….
            let typing = text
                .get(..offset)
                .and_then(|b| b.chars().next_back())
                .is_some_and(is_word_char);
            if !typing && !completion.eager {
                return Ok(CompletionResponse::Array(Vec::new()));
            }
            menu.set(
                completion
                    .items
                    .iter()
                    .filter_map(|s| Some((s.insert.clone(), s.cursor?)))
                    .collect(),
            );
            let range = lsp_types::Range {
                start: rope.offset_to_position(completion.replace.start),
                end: rope.offset_to_position(completion.replace.end),
            };
            let typed = text[completion.replace.clone()].to_string();
            let items = completion
                .items
                .into_iter()
                .map(|s| CompletionItem {
                    label: s.label,
                    kind: Some(match s.kind {
                        SuggestionKind::Keyword => CompletionItemKind::KEYWORD,
                        SuggestionKind::Function => CompletionItemKind::FUNCTION,
                        SuggestionKind::Table => CompletionItemKind::CLASS,
                        SuggestionKind::View => CompletionItemKind::INTERFACE,
                        SuggestionKind::Column => CompletionItemKind::FIELD,
                        SuggestionKind::Join => CompletionItemKind::SNIPPET,
                        SuggestionKind::Value => CompletionItemKind::VALUE,
                    }),
                    detail: Some(s.detail),
                    filter_text: Some(typed.clone()),
                    text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                        range,
                        new_text: s.insert,
                    })),
                    ..Default::default()
                })
                .collect();
            Ok(CompletionResponse::Array(items))
        })
    }

    /// The rest of the statement as it was run most often before, in ghost text.
    fn inline_completion(
        &self,
        rope: &Rope,
        offset: usize,
        _: InlineCompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<InlineCompletionResponse>> {
        let Some(conn) = self.tab.upgrade().and_then(|t| t.read(cx).conn_id(cx)) else {
            return Task::ready(Ok(InlineCompletionResponse::Array(Vec::new())));
        };
        let history = self.knowledge.history_for_conn(conn);
        let rope = rope.clone();
        cx.background_spawn(async move {
            let items = continuation(&rope.to_string(), offset, &history)
                .map(|rest| InlineCompletionItem {
                    insert_text: rest,
                    filter_text: None,
                    range: None,
                    command: None,
                    insert_text_format: None,
                })
                .into_iter()
                .collect();
            Ok(InlineCompletionResponse::Array(items))
        })
    }

    /// Word characters and `.` always ask; a space, `(`, `'` and `:` ask too, and
    /// `completions` then answers only where what follows is clear. A typed `/`
    /// asks for snippets, and so does what follows it while it is a name; anything
    /// else drops that `/`. (The editor is mid-update here, so its text cannot be
    /// read.)
    fn is_completion_trigger(&self, offset: usize, new_text: &str, _: &mut App) -> bool {
        if new_text == "/" {
            self.menu.arm(offset);
            return true;
        }
        let naming = !new_text.is_empty()
            && new_text
                .chars()
                .all(|c| is_name_char(c.to_ascii_lowercase()));
        if naming && self.menu.armed().is_some() {
            return true;
        }
        self.menu.disarm();
        matches!(new_text, " " | "(" | "'" | ":")
            || new_text.chars().any(|c| is_word_char(c) || c == '.')
    }
}

/// The menu for `/name`: the snippets it matches, each replacing it with its SQL
/// (`assist::snippets::expand`); those with a `$0` put the cursor there.
fn snippet_items(
    text: &str,
    rope: &Rope,
    slash: &tangul_assist::snippets::Slash,
    snippets: &[Snippet],
    menu: &MenuState,
) -> Vec<CompletionItem> {
    let range = lsp_types::Range {
        start: rope.offset_to_position(slash.range.start),
        end: rope.offset_to_position(slash.range.end),
    };
    let typed = text[slash.range.clone()].to_string();
    let mut cursors = Vec::new();
    let items = matching(snippets, &slash.typed)
        .into_iter()
        .map(|s| {
            let (insert, cursor) = expand(text, slash.at(), s);
            if cursor < insert.len() {
                cursors.push((insert.clone(), cursor));
            }
            CompletionItem {
                label: format!("/{}", s.name),
                kind: Some(CompletionItemKind::SNIPPET),
                detail: Some(summary(s)),
                // All of a longer description, next to the menu.
                documentation: s
                    .description
                    .contains('\n')
                    .then(|| lsp_types::Documentation::String(s.description.clone())),
                filter_text: Some(typed.clone()),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range,
                    new_text: insert,
                })),
                ..Default::default()
            }
        })
        .collect();
    menu.set(cursors);
    items
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '.'
}

#[cfg(test)]
mod tests {
    use super::MenuState;

    #[test]
    fn the_slash_stays_while_the_cursor_is_on_its_name() {
        let menu = MenuState::default();
        menu.arm(7);
        let text = "select /my-f x";
        for cursor in 8..=12 {
            menu.cursor_moved(text, cursor);
            assert_eq!(menu.armed(), Some(7), "{cursor}");
        }
        // Past the name, before the `/`, or at it: dropped for good.
        for cursor in [13, 7, 3] {
            menu.arm(7);
            menu.cursor_moved(text, cursor);
            assert_eq!(menu.armed(), None, "{cursor}");
        }
        menu.arm(7);
        menu.disarm();
        menu.cursor_moved(text, 9);
        assert_eq!(menu.armed(), None);
    }

    #[test]
    fn cursor_items_are_used_once() {
        let menu = MenuState::default();
        menu.set(vec![("''".into(), 1)]);
        assert_eq!(menu.cursor_after("x = ''"), Some(5));
        assert_eq!(menu.cursor_after("x = ''"), None);
    }
}
