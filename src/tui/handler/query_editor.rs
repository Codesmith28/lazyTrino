// Copyright 2026 Sarthak Siddhpura
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! `edtui` adapter for the SQL query bar.
//!
//! Wraps `edtui::EditorState` + `edtui::EditorEventHandler` behind interior
//! mutability so the immutable `draw::ui(&App)` pass can render `EditorView`
//! while keeping `ResultsState::query_buffer` and `query_cursor` synchronized.

use std::cell::RefCell;
use std::rc::Rc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use edtui::actions::delete::{DeleteCharForward, DeleteToEndOfLine, ReplaceChar};
use edtui::actions::motion::{MoveToFirstRow, MoveToLastRow};
use edtui::actions::{
    Chainable, CopyLine, DeleteSelection, DeleteWordBackward, DeleteWordForward, Execute,
    InsertChar, MoveBackward, MoveForward, MoveToEndOfLine, MoveToFirst, MoveToStartOfLine,
    MoveWordBackward, MoveWordForward, RemoveChar, SwitchMode,
};
use edtui::clipboard::ClipboardTrait;
use edtui::events::{KeyEventHandler, KeyEventRegister, KeyInput};
use edtui::{
    EditorEventHandler, EditorMode, EditorState, EditorTheme, EditorView, Index2, Lines, RowIndex,
};
use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::Style,
    widgets::Widget,
};
use unicode_width::UnicodeWidthChar;

use crate::app::VimMode;
use crate::tui::{draw::sql_highlight, theme};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct KeyOutcome {
    /// Text explicitly copied (`Ctrl+C`/`Super+C`, `y`, `yy`, `Y`) for toast + clipboard.
    pub copied: Option<String>,
    /// `Esc` in clean Normal mode: leave `Mode::QueryInput`.
    pub exit: bool,
}

#[derive(Clone)]
pub struct QueryEditor {
    inner: RefCell<QueryEditorInner>,
}

#[derive(Clone)]
struct SharedClipboard {
    inner: Rc<RefCell<ClipboardBackend>>,
}

struct ClipboardBackend {
    last: String,
    system: Option<arboard::Clipboard>,
}

impl SharedClipboard {
    fn system() -> Self {
        Self {
            inner: Rc::new(RefCell::new(ClipboardBackend {
                last: String::new(),
                system: arboard::Clipboard::new().ok(),
            })),
        }
    }

    #[cfg(test)]
    fn internal() -> Self {
        Self {
            inner: Rc::new(RefCell::new(ClipboardBackend {
                last: String::new(),
                system: None,
            })),
        }
    }

    fn last_text(&self) -> String {
        self.inner.borrow().last.clone()
    }
}

impl ClipboardTrait for SharedClipboard {
    fn set_text(&mut self, text: String) {
        let mut backend = self.inner.borrow_mut();
        backend.last = text.clone();
        if let Some(ref mut board) = backend.system {
            let _ = board.set_text(text);
        }
    }

    fn get_text(&mut self) -> String {
        let mut backend = self.inner.borrow_mut();
        if let Some(ref mut board) = backend.system
            && let Ok(text) = board.get_text()
        {
            return text;
        }
        backend.last.clone()
    }
}

#[derive(Clone)]
struct QueryEditorInner {
    state: EditorState,
    handler: EditorEventHandler,
    clipboard: SharedClipboard,
    last_editor_area: Option<Rect>,
    synced_text: String,
    synced_cursor: usize,
    pending_keys: Vec<KeyInput>,
    pending_replace: bool,
    count_buf: Option<usize>,
    insert_sel_anchor: Option<Index2>,
}

impl Default for QueryEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for QueryEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.inner.borrow();
        f.debug_struct("QueryEditor")
            .field("mode", &inner.state.mode)
            .field("cursor", &inner.state.cursor)
            .field("text", &inner.synced_text)
            .finish()
    }
}

fn build_key_handler() -> KeyEventHandler {
    let mut kh = KeyEventHandler::vim_mode();

    // Remove edtui's built-in `/` search mode so the query bar stays within
    // Insert / Normal / Visual and Enter always runs the SQL query.
    kh.remove(&KeyEventRegister::n(vec![KeyInput::new('/')]));
    // Remove Ctrl+a in Insert mode; query.rs binds Ctrl+A to Select All.
    kh.remove(&KeyEventRegister::i(vec![KeyInput::ctrl('a')]));

    // Cross-platform word deletions in Insert mode (match lazyTrino text_edit.rs).
    kh.insert(
        KeyEventRegister::i(vec![KeyInput::ctrl('h')]),
        DeleteWordBackward(1),
    );
    kh.insert(
        KeyEventRegister::i(vec![KeyInput::alt(KeyCode::Backspace)]),
        DeleteWordBackward(1),
    );
    kh.insert(
        KeyEventRegister::i(vec![KeyInput::ctrl(KeyCode::Backspace)]),
        DeleteWordBackward(1),
    );
    kh.insert(
        KeyEventRegister::i(vec![KeyInput::alt('d')]),
        DeleteWordForward(1),
    );

    // Word jumps across Insert, Normal, and Visual modes.
    for mode in [EditorMode::Insert, EditorMode::Normal, EditorMode::Visual] {
        kh.insert(
            KeyEventRegister::new(vec![KeyInput::alt(KeyCode::Left)], mode),
            MoveWordBackward(1),
        );
        kh.insert(
            KeyEventRegister::new(vec![KeyInput::alt(KeyCode::Right)], mode),
            MoveWordForward(1),
        );
        kh.insert(
            KeyEventRegister::new(vec![KeyInput::ctrl(KeyCode::Left)], mode),
            MoveWordBackward(1),
        );
        kh.insert(
            KeyEventRegister::new(vec![KeyInput::ctrl(KeyCode::Right)], mode),
            MoveWordForward(1),
        );
        kh.insert(
            KeyEventRegister::new(vec![KeyInput::alt('b')], mode),
            MoveWordBackward(1),
        );
        kh.insert(
            KeyEventRegister::new(vec![KeyInput::alt('f')], mode),
            MoveWordForward(1),
        );
    }

    // Standard Vim `^` motion in Normal and Visual modes.
    kh.insert(KeyEventRegister::n(vec![KeyInput::new('^')]), MoveToFirst());
    kh.insert(KeyEventRegister::v(vec![KeyInput::new('^')]), MoveToFirst());

    kh
}

impl QueryEditor {
    #[must_use]
    pub fn new() -> Self {
        let clipboard = SharedClipboard::system();
        let mut state = EditorState::default();
        state.mode = EditorMode::Insert;
        state.set_clipboard(clipboard.clone());
        Self {
            inner: RefCell::new(QueryEditorInner {
                state,
                handler: EditorEventHandler::new(build_key_handler()),
                clipboard,
                last_editor_area: None,
                synced_text: String::new(),
                synced_cursor: 0,
                pending_keys: Vec::new(),
                pending_replace: false,
                count_buf: None,
                insert_sel_anchor: None,
            }),
        }
    }

    /// Uses an in-memory clipboard (used in unit tests to avoid touching the
    /// system clipboard across concurrent tests).
    #[cfg(test)]
    pub fn set_internal_clipboard(&self) {
        let mut inner = self.inner.borrow_mut();
        let clipboard = SharedClipboard::internal();
        inner.clipboard = clipboard.clone();
        inner.state.set_clipboard(clipboard);
    }

    pub fn mode(&self) -> VimMode {
        match self.inner.borrow().state.mode {
            EditorMode::Insert => VimMode::Insert,
            EditorMode::Visual => VimMode::Visual,
            EditorMode::Normal | EditorMode::Search => VimMode::Normal,
        }
    }

    /// Synchronizes `edtui`'s `EditorState` when external code modified
    /// `query_buffer` or `query_cursor`.
    pub fn sync_from_buffer(&self, text: &str, cursor_byte: usize) {
        let mut inner = self.inner.borrow_mut();
        if inner.synced_text == text && inner.synced_cursor == cursor_byte {
            return;
        }
        apply_buffer_to_inner(&mut inner, text, cursor_byte);
    }

    /// Opens a fresh `Insert` session (clearing prior undo/redo/selection/pending).
    pub fn reset_insert_session(&self, text: &str, cursor_byte: usize) {
        let mut inner = self.inner.borrow_mut();
        let mut state = EditorState::new(Lines::from(text));
        state.set_clipboard(inner.clipboard.clone());
        state.mode = EditorMode::Insert;
        state.cursor = byte_offset_to_index2(text, cursor_byte);
        state.set_highlights(sql_highlight::highlights(text));
        state.capture();

        inner.state = state;
        if let Some(area) = inner.last_editor_area {
            let mut scratch = Buffer::empty(area);
            render_state_to_buffer(&mut inner.state, area, &mut scratch, true);
        }
        inner.handler = EditorEventHandler::new(build_key_handler());
        inner.synced_text = text.to_string();
        inner.synced_cursor = index2_to_byte_offset(text, inner.state.cursor);
        inner.pending_keys.clear();
        inner.pending_replace = false;
        inner.count_buf = None;
        inner.insert_sel_anchor = None;
    }

    /// Returns the current editor text and byte cursor offset.
    pub fn text_and_cursor(&self) -> (String, usize) {
        let inner = self.inner.borrow();
        let text = inner.state.lines.to_string();
        let cursor = index2_to_byte_offset(&text, inner.state.cursor);
        (text, cursor)
    }

    pub fn has_selection(&self) -> bool {
        self.inner.borrow().state.selection.is_some()
    }

    pub fn clear_selection(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.state.selection = None;
        inner.insert_sel_anchor = None;
        if inner.state.mode == EditorMode::Visual {
            inner.state.mode = EditorMode::Normal;
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        let inner = self.inner.borrow();
        let sel = inner.state.selection.as_ref()?;
        let text = sel.copy_from(&inner.state.lines).to_string();
        let cleaned = if sel.line_mode {
            text.strip_prefix('\n').unwrap_or(&text).to_string()
        } else {
            text
        };
        (!cleaned.is_empty()).then_some(cleaned)
    }

    pub fn select_all(&self) {
        let mut inner = self.inner.borrow_mut();
        select_all_in_state(&mut inner.state);
        inner.insert_sel_anchor = Some(Index2::new(0, 0));
    }

    pub fn paste(&self, raw: &str) {
        let mut inner = self.inner.borrow_mut();
        paste_text(&mut inner, raw);
        refresh_sync_after_edit(&mut inner, true);
    }

    pub fn cursor_screen_position(&self) -> Option<Position> {
        self.inner.borrow().state.cursor_screen_position()
    }

    /// Renders the SQL editor into `area` (excluding borders and `" SQL > "` prompt).
    pub fn render(&self, area: Rect, buf: &mut Buffer, is_editing: bool) {
        let mut inner = self.inner.borrow_mut();
        inner.last_editor_area = Some(area);
        render_state_to_buffer(&mut inner.state, area, buf, is_editing);
    }

    pub fn handle_key(
        &self,
        key: KeyEvent,
        editor_width: usize,
        paste: &mut dyn FnMut() -> Option<String>,
    ) -> KeyOutcome {
        let mut inner = self.inner.borrow_mut();
        let mut outcome = KeyOutcome::default();
        let code = key.code;
        let mods = key.modifiers;
        let cmd_mod = mods.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);

        // Clipboard / Select-All chords work across all modes.
        if cmd_mod {
            match code {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    select_all_in_state(&mut inner.state);
                    inner.insert_sel_anchor = Some(Index2::new(0, 0));
                    refresh_sync_after_edit(&mut inner, false);
                    return outcome;
                }
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    if let Some(sel) = inner.state.selection.as_ref() {
                        let text = sel.copy_from(&inner.state.lines).to_string();
                        let text = if sel.line_mode {
                            text.strip_prefix('\n').unwrap_or(&text).to_string()
                        } else {
                            text
                        };
                        if !text.is_empty() {
                            outcome.copied = Some(text);
                        }
                    }
                    return outcome;
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    if let Some(text) = paste() {
                        paste_text(&mut inner, &text);
                        refresh_sync_after_edit(&mut inner, true);
                    }
                    return outcome;
                }
                _ => {}
            }
        }

        if code == KeyCode::Esc {
            return handle_esc(&mut inner);
        }

        if inner.state.mode == EditorMode::Insert {
            handle_insert_key(&mut inner, key, editor_width);
            refresh_sync_after_edit(&mut inner, true);
            return outcome;
        }

        handle_normal_visual_key(&mut inner, key, editor_width, &mut outcome);
        refresh_sync_after_edit(&mut inner, true);
        outcome
    }

    pub fn handle_mouse(&self, mouse: MouseEvent, editor_area: Rect) {
        if editor_area.width == 0 || editor_area.height == 0 {
            return;
        }
        let mut inner = self.inner.borrow_mut();
        if inner.last_editor_area != Some(editor_area) {
            let mut scratch = Buffer::empty(editor_area);
            render_state_to_buffer(&mut inner.state, editor_area, &mut scratch, true);
            inner.last_editor_area = Some(editor_area);
        }
        let max_x = editor_area
            .x
            .saturating_add(editor_area.width.saturating_sub(1));
        let max_y = editor_area
            .y
            .saturating_add(editor_area.height.saturating_sub(1));
        let clamped = MouseEvent {
            kind: mouse.kind,
            column: mouse.column.clamp(editor_area.x, max_x),
            row: mouse.row.clamp(editor_area.y, max_y),
            modifiers: mouse.modifiers,
        };
        let inner = &mut *inner;
        let was_insert = inner.state.mode == EditorMode::Insert;
        inner.handler.on_mouse_event(clamped, &mut inner.state);

        // In Insert mode, clicking past the end of a line places the cursor
        // after the last character so typing appends at the end.
        if matches!(mouse.kind, MouseEventKind::Down(_) | MouseEventKind::Up(_)) && was_insert {
            inner.state.mode = EditorMode::Insert;
            inner.insert_sel_anchor = None;
            let row = inner.state.cursor.row;
            if let Some(line_len) = inner.state.lines.len_col(row) {
                let rel_x = clamped.column.saturating_sub(editor_area.x) as usize;
                let rel_y = clamped.row.saturating_sub(editor_area.y) as usize;
                let line_chars = inner
                    .state
                    .lines
                    .get(RowIndex::new(row))
                    .map(|v| v.as_slice())
                    .unwrap_or(&[]);
                let sub_rows = wrap_row_ranges(line_chars, editor_area.width.max(1) as usize, 2);
                if rel_y >= sub_rows.len()
                    || (rel_y + 1 == sub_rows.len() && {
                        let (s, e) = sub_rows[rel_y];
                        let sub_w: usize = line_chars[s..e]
                            .iter()
                            .map(|c| char_display_width(*c, 2))
                            .sum();
                        rel_x >= sub_w
                    })
                {
                    inner.state.cursor.col = line_len;
                }
            }
        }
        refresh_sync_after_edit(inner, false);
    }
}

fn render_state_to_buffer(state: &mut EditorState, area: Rect, buf: &mut Buffer, is_editing: bool) {
    let theme = EditorTheme::default()
        .base(theme::text_style())
        .selection_style(theme::query_selection_style())
        .cursor_style(Style::default())
        .hide_status_line();

    let saved_mode = state.mode;
    let saved_sel = state.selection.clone();
    if !is_editing {
        state.selection = None;
    }

    EditorView::new(state)
        .wrap(true)
        .theme(theme)
        .render(area, buf);

    if !is_editing {
        state.selection = saved_sel;
        state.mode = saved_mode;
    }
}

fn apply_buffer_to_inner(inner: &mut QueryEditorInner, text: &str, cursor_byte: usize) {
    let prev_mode = inner.state.mode;
    let mut state = EditorState::new(Lines::from(text));
    state.set_clipboard(inner.clipboard.clone());
    state.mode = prev_mode;
    state.cursor = byte_offset_to_index2(text, cursor_byte);
    state.set_highlights(sql_highlight::highlights(text));

    inner.state = state;
    if let Some(area) = inner.last_editor_area {
        let mut scratch = Buffer::empty(area);
        render_state_to_buffer(&mut inner.state, area, &mut scratch, true);
    }
    inner.synced_text = text.to_string();
    inner.synced_cursor = index2_to_byte_offset(text, inner.state.cursor);
    inner.insert_sel_anchor = None;
}

fn refresh_sync_after_edit(inner: &mut QueryEditorInner, rehighlight: bool) {
    let text = inner.state.lines.to_string();
    if rehighlight && text != inner.synced_text {
        inner.state.set_highlights(sql_highlight::highlights(&text));
    }
    inner.synced_cursor = index2_to_byte_offset(&text, inner.state.cursor);
    inner.synced_text = text;
}

fn select_all_in_state(state: &mut EditorState) {
    if state.lines.is_empty() || state.lines.to_string().is_empty() {
        state.selection = None;
        return;
    }
    let last_row = state.lines.len().saturating_sub(1);
    let end_line_len = state.lines.len_col(last_row).unwrap_or(0);
    let mut end_row = last_row;
    let mut end_col = end_line_len.saturating_sub(1);
    if end_line_len == 0 && end_row > 0 {
        end_row -= 1;
        end_col = state.lines.len_col(end_row).unwrap_or(0).saturating_sub(1);
    }
    set_selection_range(state, Index2::new(0, 0), Index2::new(end_row, end_col));
    if state.mode == EditorMode::Insert {
        state.cursor = Index2::new(last_row, end_line_len);
    } else {
        state.cursor = Index2::new(end_row, end_col);
    }
}

fn paste_text(inner: &mut QueryEditorInner, raw: &str) {
    let text = raw.replace("\r\n", "\n").replace('\r', "\n");
    if text.is_empty() {
        return;
    }
    inner.state.capture();
    if inner.state.selection.is_some() {
        let was_insert = inner.state.mode == EditorMode::Insert;
        DeleteSelection.execute(&mut inner.state);
        if was_insert || inner.state.mode == EditorMode::Visual {
            inner.state.mode = EditorMode::Insert;
        }
    } else if inner.state.mode == EditorMode::Normal {
        inner.state.mode = EditorMode::Insert;
    }
    inner.insert_sel_anchor = None;
    for ch in text.chars() {
        InsertChar(ch).execute(&mut inner.state);
    }
}

fn handle_esc(inner: &mut QueryEditorInner) -> KeyOutcome {
    let mut outcome = KeyOutcome::default();
    match inner.state.mode {
        EditorMode::Insert | EditorMode::Visual | EditorMode::Search => {
            inner.insert_sel_anchor = None;
            inner.pending_keys.clear();
            inner.pending_replace = false;
            inner.count_buf = None;
            inner
                .handler
                .on_key_event(KeyInput::new(KeyCode::Esc), &mut inner.state);
            refresh_sync_after_edit(inner, false);
        }
        EditorMode::Normal => {
            if inner.state.selection.take().is_some() {
                inner.insert_sel_anchor = None;
                return outcome;
            }
            if !inner.pending_keys.is_empty()
                || inner.pending_replace
                || inner.count_buf.is_some()
            {
                inner.pending_keys.clear();
                inner.pending_replace = false;
                inner.count_buf = None;
                inner
                    .handler
                    .on_key_event(KeyInput::new(KeyCode::Esc), &mut inner.state);
                return outcome;
            }
            outcome.exit = true;
        }
    }
    outcome
}

fn handle_insert_key(inner: &mut QueryEditorInner, key: KeyEvent, editor_width: usize) {
    let code = key.code;
    let mods = key.modifiers;
    let selecting = mods.contains(KeyModifiers::SHIFT);
    let super_mod = mods.contains(KeyModifiers::SUPER);
    let alt_mod = mods.contains(KeyModifiers::ALT);
    let ctrl_mod = mods.contains(KeyModifiers::CONTROL);

    // Line-start / line-end / word jumps with Super/Alt/Ctrl/Home/End/Arrows.
    if super_mod {
        match code {
            KeyCode::Left => {
                move_insert_with_selection(inner, selecting, |s| MoveToStartOfLine().execute(s));
                return;
            }
            KeyCode::Right => {
                move_insert_with_selection(inner, selecting, |s| MoveToEndOfLine().execute(s));
                return;
            }
            KeyCode::Up => {
                move_insert_with_selection(inner, selecting, |s| {
                    MoveToFirstRow().execute(s);
                    MoveToStartOfLine().execute(s);
                });
                return;
            }
            KeyCode::Down => {
                move_insert_with_selection(inner, selecting, |s| {
                    MoveToLastRow().execute(s);
                    MoveToEndOfLine().execute(s);
                });
                return;
            }
            KeyCode::Backspace => {
                delete_to_line_start(inner);
                return;
            }
            _ => {}
        }
    }

    // Ctrl+U deletes to the very start of the current line (col 0).
    if ctrl_mod && matches!(code, KeyCode::Char('u') | KeyCode::Char('U')) {
        delete_to_line_start(inner);
        return;
    }

    // Navigation keys with optional Shift selection.
    let is_nav = matches!(
        code,
        KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End
    ) || (alt_mod && matches!(code, KeyCode::Char('b' | 'B' | 'f' | 'F')));

    if is_nav {
        move_insert_with_selection(inner, selecting, |s| match code {
            KeyCode::Left if alt_mod || ctrl_mod => MoveWordBackward(1).execute(s),
            KeyCode::Right if alt_mod || ctrl_mod => MoveWordForward(1).execute(s),
            KeyCode::Char('b' | 'B') if alt_mod => MoveWordBackward(1).execute(s),
            KeyCode::Char('f' | 'F') if alt_mod => MoveWordForward(1).execute(s),
            KeyCode::Left => MoveBackward(1).execute(s),
            KeyCode::Right => MoveForward(1).execute(s),
            KeyCode::Up => move_visual_row(s, -1, editor_width),
            KeyCode::Down => move_visual_row(s, 1, editor_width),
            KeyCode::Home => MoveToStartOfLine().execute(s),
            KeyCode::End => MoveToEndOfLine().execute(s),
            _ => {}
        });
        return;
    }

    // Deletions or typed chars replace an active selection first.
    let is_delete_chord = matches!(
        crate::tui::handler::text_edit::deletion(&key),
        Some(
            crate::tui::handler::text_edit::Deletion::Char
                | crate::tui::handler::text_edit::Deletion::Word
                | crate::tui::handler::text_edit::Deletion::Line
        )
    ) || code == KeyCode::Delete
        || (alt_mod && matches!(code, KeyCode::Char('d' | 'D')));

    if is_delete_chord && delete_active_insert_selection(inner) {
        return;
    }

    if let KeyCode::Char(c) = code
        && !ctrl_mod
        && !alt_mod
        && !super_mod
        && !c.is_ascii_control()
    {
        delete_active_insert_selection(inner);
        InsertChar(c).execute(&mut inner.state);
        return;
    }

    if let Some(input) = to_edtui_key_input(key) {
        inner.handler.on_key_event(input, &mut inner.state);
    }
}

fn delete_active_insert_selection(inner: &mut QueryEditorInner) -> bool {
    if inner.state.selection.is_some() {
        inner.state.capture();
        DeleteSelection.execute(&mut inner.state);
        inner.state.mode = EditorMode::Insert;
        inner.insert_sel_anchor = None;
        return true;
    }
    false
}

fn delete_to_line_start(inner: &mut QueryEditorInner) {
    if delete_active_insert_selection(inner) {
        return;
    }
    let row = inner.state.cursor.row;
    let col = inner.state.cursor.col;
    if col == 0 {
        return;
    }
    inner.state.capture();
    if let Some(line) = inner.state.lines.get_mut(RowIndex::new(row)) {
        let end = col.min(line.len());
        line.drain(0..end);
    }
    inner.state.cursor.col = 0;
}

fn move_insert_with_selection(
    inner: &mut QueryEditorInner,
    selecting: bool,
    mover: impl FnOnce(&mut EditorState),
) {
    let old_cursor = inner.state.cursor;
    mover(&mut inner.state);
    let new_cursor = inner.state.cursor;

    if !selecting {
        inner.state.selection = None;
        inner.insert_sel_anchor = None;
        return;
    }

    let anchor = inner.insert_sel_anchor.get_or_insert(old_cursor);
    if *anchor == new_cursor {
        inner.state.selection = None;
        inner.insert_sel_anchor = None;
        return;
    }
    let (lo, hi) = if *anchor < new_cursor {
        (*anchor, new_cursor)
    } else {
        (new_cursor, *anchor)
    };
    if let Some(end_incl) = step_back_one_char(&inner.state.lines, hi) {
        set_selection_range(&mut inner.state, lo, end_incl);
    } else {
        inner.state.selection = None;
    }
}

fn step_back_one_char(lines: &Lines, pos: Index2) -> Option<Index2> {
    if pos.col > 0 {
        return Some(Index2::new(pos.row, pos.col - 1));
    }
    if pos.row > 0 {
        let prev_row = pos.row - 1;
        let len = lines.len_col(prev_row).unwrap_or(0);
        return Some(Index2::new(prev_row, len.saturating_sub(1)));
    }
    None
}

fn set_selection_range(state: &mut EditorState, start: Index2, end_incl: Index2) {
    let saved_mode = state.mode;
    let saved_cursor = state.cursor;
    state.cursor = start;
    SwitchMode(EditorMode::Visual).execute(state);
    if let Some(ref mut sel) = state.selection {
        sel.start = start;
        sel.end = end_incl;
    }
    state.mode = saved_mode;
    state.cursor = saved_cursor;
}

fn handle_normal_visual_key(
    inner: &mut QueryEditorInner,
    key: KeyEvent,
    editor_width: usize,
    outcome: &mut KeyOutcome,
) {
    let code = key.code;
    let mods = key.modifiers;

    // Pending `r<char>` replace command.
    if inner.pending_replace {
        inner.pending_replace = false;
        let count = inner.count_buf.take().unwrap_or(1);
        if let KeyCode::Char(ch) = code
            && !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            if inner.state.mode == EditorMode::Visual {
                if let Some(sel) = inner.state.selection.take() {
                    let (st, en) = (sel.start(), sel.end());
                    inner.state.capture();
                    for r in st.row..=en.row {
                        if let Some(row_chars) = inner.state.lines.get_mut(RowIndex::new(r)) {
                            let c0 = if r == st.row { st.col } else { 0 };
                            let c1 = if r == en.row {
                                en.col.min(row_chars.len().saturating_sub(1))
                            } else {
                                row_chars.len().saturating_sub(1)
                            };
                            for col in c0..=c1 {
                                if let Some(slot) = row_chars.get_mut(col) {
                                    *slot = ch;
                                }
                            }
                        }
                    }
                    inner.state.cursor = st;
                    inner.state.mode = EditorMode::Normal;
                }
            } else {
                let row = inner.state.cursor.row;
                let col = inner.state.cursor.col;
                let line_len = inner.state.lines.len_col(row).unwrap_or(0);
                if col + count <= line_len {
                    inner.state.capture();
                    for offset in 0..count {
                        inner.state.cursor.col = col + offset;
                        ReplaceChar(ch).execute(&mut inner.state);
                    }
                }
            }
        }
        return;
    }

    // Super+arrows jump to line/buffer ends in Normal and Visual modes too.
    if mods.contains(KeyModifiers::SUPER) {
        let count_clear = inner.count_buf.take();
        let _ = count_clear;
        match code {
            KeyCode::Left => MoveToStartOfLine().execute(&mut inner.state),
            KeyCode::Right => MoveToEndOfLine().execute(&mut inner.state),
            KeyCode::Up => {
                MoveToFirstRow().execute(&mut inner.state);
                MoveToStartOfLine().execute(&mut inner.state);
            }
            KeyCode::Down => {
                MoveToLastRow().execute(&mut inner.state);
                MoveToEndOfLine().execute(&mut inner.state);
            }
            _ => {}
        }
        update_visual_selection(&mut inner.state);
        return;
    }

    // Numeric counts (when not waiting for a target char like `f`/`t`).
    let awaiting_char = matches!(
        inner.pending_keys.as_slice(),
        [k] if *k == KeyInput::new('f') || *k == KeyInput::new('t')
    ) || matches!(
        inner.pending_keys.as_slice(),
        [_, k] if *k == KeyInput::new('f') || *k == KeyInput::new('t')
    );
    if !awaiting_char
        && mods == KeyModifiers::NONE
        && let KeyCode::Char(d @ '0'..='9') = code
        && (d != '0' || inner.count_buf.is_some())
    {
        let digit = d.to_digit(10).unwrap_or(0) as usize;
        let next = inner
            .count_buf
            .unwrap_or(0)
            .saturating_mul(10)
            .saturating_add(digit)
            .min(1000);
        inner.count_buf = Some(next);
        return;
    }

    let Some(input) = to_edtui_key_input(key) else {
        return;
    };

    // Handle multi-key sequences if already in progress.
    if !inner.pending_keys.is_empty() {
        // `cc` changes the whole line (edtui doesn't register `cc` by default).
        if inner.pending_keys.len() == 1
            && inner.pending_keys[0] == KeyInput::new('c')
            && input == KeyInput::new('c')
        {
            inner.pending_keys.clear();
            inner.count_buf = None;
            inner
                .handler
                .on_key_event(KeyInput::new(KeyCode::Esc), &mut inner.state);
            MoveToStartOfLine()
                .chain(SwitchMode(EditorMode::Insert))
                .chain(DeleteToEndOfLine)
                .execute(&mut inner.state);
            return;
        }

        // `yy` yanks the line and reports `copied` for the toast.
        let is_yy = inner.pending_keys.len() == 1
            && inner.pending_keys[0] == KeyInput::new('y')
            && input == KeyInput::new('y');

        // `di` / `ci` / `vi` wait for one more character.
        let starts_inner_obj = inner.pending_keys.len() == 1
            && (inner.pending_keys[0] == KeyInput::new('d')
                || inner.pending_keys[0] == KeyInput::new('c')
                || inner.pending_keys[0] == KeyInput::new('v'))
            && input == KeyInput::new('i');
        let starts_find_after_op = inner.pending_keys.len() == 1
            && (inner.pending_keys[0] == KeyInput::new('d')
                || inner.pending_keys[0] == KeyInput::new('c'))
            && (input == KeyInput::new('f') || input == KeyInput::new('t'));

        if starts_inner_obj || starts_find_after_op {
            inner.pending_keys.push(input);
            inner.handler.on_key_event(input, &mut inner.state);
            return;
        }

        let count = inner.count_buf.take().unwrap_or(1);
        let mut seq = std::mem::take(&mut inner.pending_keys);
        seq.push(input);

        inner.handler.on_key_event(input, &mut inner.state);
        for _ in 1..count {
            if inner.state.mode == EditorMode::Insert {
                break;
            }
            for &k in &seq {
                inner.handler.on_key_event(k, &mut inner.state);
            }
        }
        if is_yy {
            let yanked = inner.clipboard.last_text();
            let trimmed = yanked.trim_start_matches('\n').to_string();
            if !trimmed.is_empty() {
                outcome.copied = Some(trimmed);
            }
        }
        return;
    }

    // Starting a new prefix in Normal or Visual mode.
    if inner.state.mode == EditorMode::Normal && input == KeyInput::new('r') {
        inner.pending_replace = true;
        return;
    }

    let is_normal_prefix = inner.state.mode == EditorMode::Normal
        && matches!(
            input,
            k if k == KeyInput::new('d')
                || k == KeyInput::new('c')
                || k == KeyInput::new('y')
                || k == KeyInput::new('g')
                || k == KeyInput::new('f')
                || k == KeyInput::new('t')
        );
    let is_visual_prefix = inner.state.mode == EditorMode::Visual
        && matches!(
            input,
            k if k == KeyInput::new('g')
                || k == KeyInput::new('f')
                || k == KeyInput::new('t')
                || k == KeyInput::new('i')
        );

    if is_normal_prefix || is_visual_prefix {
        inner.pending_keys.push(input);
        inner.handler.on_key_event(input, &mut inner.state);
        return;
    }

    let count = inner.count_buf.take().unwrap_or(1);

    // Visual `y` reports yanked text for the toast.
    if inner.state.mode == EditorMode::Visual && input == KeyInput::new('y') {
        let preview = inner
            .state
            .selection
            .as_ref()
            .map(|s| s.copy_from(&inner.state.lines).to_string())
            .unwrap_or_default();
        inner.handler.on_key_event(input, &mut inner.state);
        let cleaned = preview.strip_prefix('\n').unwrap_or(&preview).to_string();
        if !cleaned.is_empty() {
            outcome.copied = Some(cleaned);
        }
        return;
    }

    // Visual `d`/`x`/`c`/`p` already work in edtui; also handle `Y` / `D` / `C` / `s` / `S`.
    if inner.state.mode == EditorMode::Visual
        && matches!(
            code,
            KeyCode::Char('X' | 'D' | 'S' | 'C' | 'Y')
        )
        && mods.intersects(KeyModifiers::SHIFT | KeyModifiers::NONE)
    {
        let mapped = match code {
            KeyCode::Char('X' | 'D') => KeyInput::new('d'),
            KeyCode::Char('Y') => {
                let preview = inner
                    .state
                    .selection
                    .as_ref()
                    .map(|s| s.copy_from(&inner.state.lines).to_string())
                    .unwrap_or_default();
                inner
                    .handler
                    .on_key_event(KeyInput::new('y'), &mut inner.state);
                let cleaned = preview.strip_prefix('\n').unwrap_or(&preview).to_string();
                if !cleaned.is_empty() {
                    outcome.copied = Some(cleaned);
                }
                return;
            }
            _ => KeyInput::new('c'),
        };
        inner.handler.on_key_event(mapped, &mut inner.state);
        return;
    }

    // Wrapped-row navigation for Up/Down/j/k.
    if input == KeyInput::new(KeyCode::Up) || input == KeyInput::new('k') {
        move_visual_row(
            &mut inner.state,
            -(count as isize),
            effective_wrap_width(inner.last_editor_area, editor_width),
        );
        return;
    }
    if input == KeyInput::new(KeyCode::Down) || input == KeyInput::new('j') {
        move_visual_row(
            &mut inner.state,
            count as isize,
            effective_wrap_width(inner.last_editor_area, editor_width),
        );
        return;
    }

    // Normal-mode additions matching lazyTrino's Vim cheatsheet (`X`, `s`, `S`, `C`, `Y`).
    if inner.state.mode == EditorMode::Normal {
        match input {
            k if k == KeyInput::shift('X') => {
                for _ in 0..count {
                    if inner.state.cursor.col > 0 {
                        MoveBackward(1).execute(&mut inner.state);
                        RemoveChar(1).execute(&mut inner.state);
                    }
                }
                return;
            }
            k if k == KeyInput::new('s') => {
                inner.state.capture();
                SwitchMode(EditorMode::Insert).execute(&mut inner.state);
                DeleteCharForward(count).execute(&mut inner.state);
                return;
            }
            k if k == KeyInput::shift('S') => {
                MoveToStartOfLine()
                    .chain(SwitchMode(EditorMode::Insert))
                    .chain(DeleteToEndOfLine)
                    .execute(&mut inner.state);
                return;
            }
            k if k == KeyInput::shift('C') => {
                SwitchMode(EditorMode::Insert)
                    .chain(DeleteToEndOfLine)
                    .execute(&mut inner.state);
                return;
            }
            k if k == KeyInput::shift('Y') => {
                CopyLine.execute(&mut inner.state);
                let yanked = inner.clipboard.last_text();
                let trimmed = yanked.trim_start_matches('\n').to_string();
                if !trimmed.is_empty() {
                    outcome.copied = Some(trimmed);
                }
                return;
            }
            _ => {}
        }
    }

    // Standard edtui Normal/Visual action, repeated `count` times if > 1.
    for _ in 0..count {
        inner.handler.on_key_event(input, &mut inner.state);
        if inner.state.mode == EditorMode::Insert {
            break;
        }
    }
}

fn update_visual_selection(state: &mut EditorState) {
    if state.mode == EditorMode::Visual
        && let Some(ref mut sel) = state.selection
    {
        sel.end = state.cursor;
    }
}

fn to_edtui_key_input(key: KeyEvent) -> Option<KeyInput> {
    if !matches!(
        key.code,
        KeyCode::Char(_)
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Enter
            | KeyCode::Esc
            | KeyCode::Backspace
            | KeyCode::Delete
            | KeyCode::Tab
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown
    ) {
        return None;
    }

    let mut mods = key.modifiers;
    if let KeyCode::Char(c) = key.code
        && c.is_ascii_uppercase()
        && !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        mods |= KeyModifiers::SHIFT;
    }
    Some(KeyEvent::new(key.code, mods).into())
}

fn effective_wrap_width(last_area: Option<Rect>, fallback: usize) -> usize {
    last_area
        .map(|a| a.width as usize)
        .filter(|&w| w > 0)
        .unwrap_or(fallback)
        .max(1)
}

fn char_display_width(ch: char, tab_width: usize) -> usize {
    if ch == '\t' {
        tab_width
    } else {
        ch.width().unwrap_or(0)
    }
}

fn wrap_row_ranges(chars: &[char], wrap_width: usize, tab_width: usize) -> Vec<(usize, usize)> {
    let max_w = wrap_width.max(1);
    if chars.is_empty() {
        return vec![(0, 0)];
    }
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut width = 0;
    for (idx, &ch) in chars.iter().enumerate() {
        let w = char_display_width(ch, tab_width);
        if width + w > max_w && idx > start {
            ranges.push((start, idx));
            start = idx;
            width = 0;
        }
        width += w;
    }
    ranges.push((start, chars.len()));
    ranges
}

/// Moves the cursor across wrapped visual sub-rows (and logical rows at boundaries).
fn move_visual_row(state: &mut EditorState, delta: isize, wrap_width: usize) {
    if state.lines.is_empty() {
        return;
    }
    let tab_width = 2;
    let w = wrap_width.max(1);

    let mut row = state.cursor.row.min(state.lines.len().saturating_sub(1));
    let row_chars = state
        .lines
        .get(RowIndex::new(row))
        .map(|v| v.as_slice())
        .unwrap_or(&[]);
    let ranges = wrap_row_ranges(row_chars, w, tab_width);

    let mut sub_idx = ranges
        .iter()
        .enumerate()
        .position(|(i, &(s, e))| {
            state.cursor.col >= s && (state.cursor.col < e || i + 1 == ranges.len())
        })
        .unwrap_or(ranges.len() - 1);

    let (cur_s, _) = ranges[sub_idx];
    let target_vis_col: usize = row_chars[cur_s..state.cursor.col.min(row_chars.len())]
        .iter()
        .map(|c| char_display_width(*c, tab_width))
        .sum();

    let steps = delta.unsigned_abs();
    let mut cur_ranges = ranges;
    for _ in 0..steps {
        if delta < 0 {
            if sub_idx > 0 {
                sub_idx -= 1;
            } else if row > 0 {
                row -= 1;
                let rc = state
                    .lines
                    .get(RowIndex::new(row))
                    .map(|v| v.as_slice())
                    .unwrap_or(&[]);
                cur_ranges = wrap_row_ranges(rc, w, tab_width);
                sub_idx = cur_ranges.len() - 1;
            }
        } else if sub_idx + 1 < cur_ranges.len() {
            sub_idx += 1;
        } else if row + 1 < state.lines.len() {
            row += 1;
            let rc = state
                .lines
                .get(RowIndex::new(row))
                .map(|v| v.as_slice())
                .unwrap_or(&[]);
            cur_ranges = wrap_row_ranges(rc, w, tab_width);
            sub_idx = 0;
        }
    }

    let rc = state
        .lines
        .get(RowIndex::new(row))
        .map(|v| v.as_slice())
        .unwrap_or(&[]);
    let (sub_s, sub_e) = cur_ranges[sub_idx];
    let is_last_sub = sub_idx + 1 == cur_ranges.len();
    let max_col = if is_last_sub && state.mode == EditorMode::Insert {
        sub_e
    } else {
        sub_e.saturating_sub(1).max(sub_s)
    };

    let mut col = sub_s;
    let mut acc_w = 0;
    while col < max_col {
        let cw = char_display_width(rc[col], tab_width);
        if acc_w + cw > target_vis_col {
            break;
        }
        acc_w += cw;
        col += 1;
    }

    state.cursor = Index2::new(row, col);
    let len_col = state.lines.len_col(row).unwrap_or(0);
    let max_mode_col = if state.mode == EditorMode::Normal {
        len_col.saturating_sub(1)
    } else {
        len_col
    };
    state.cursor.col = state.cursor.col.min(max_mode_col);
    update_visual_selection(state);
}

pub fn byte_offset_to_index2(text: &str, byte_offset: usize) -> Index2 {
    let mut clamped = byte_offset.min(text.len());
    while clamped > 0 && !text.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let mut row = 0;
    let mut col = 0;
    for ch in text[..clamped].chars() {
        if ch == '\n' {
            row += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    Index2::new(row, col)
}

pub fn index2_to_byte_offset(text: &str, pos: Index2) -> usize {
    let mut row = 0;
    let mut col = 0;
    for (byte_idx, ch) in text.char_indices() {
        if row == pos.row && col == pos.col {
            return byte_idx;
        }
        if ch == '\n' {
            if row == pos.row {
                return byte_idx;
            }
            row += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(text: &str) -> QueryEditor {
        let ed = QueryEditor::new();
        ed.set_internal_clipboard();
        ed.reset_insert_session(text, text.len());
        ed
    }

    fn key(ed: &QueryEditor, code: KeyCode, mods: KeyModifiers) -> KeyOutcome {
        let mut paste_buf = Some("PASTE".to_string());
        ed.handle_key(KeyEvent::new(code, mods), 40, &mut || paste_buf.take())
    }

    fn feed_chars(ed: &QueryEditor, chars: &str) {
        for c in chars.chars() {
            key(ed, KeyCode::Char(c), KeyModifiers::NONE);
        }
    }

    #[test]
    fn byte_and_index2_round_trip_with_multibyte_and_multiline() {
        let sql = "SELECT 'héllo'\nFROM orders";
        for (byte_idx, _) in sql.char_indices() {
            let idx = byte_offset_to_index2(sql, byte_idx);
            assert_eq!(index2_to_byte_offset(sql, idx), byte_idx);
        }
        let end = byte_offset_to_index2(sql, sql.len());
        assert_eq!(end, Index2::new(1, 11));
        assert_eq!(index2_to_byte_offset(sql, end), sql.len());
    }

    #[test]
    fn vim_motions_operators_text_objects_and_undo_redo() {
        let ed = editor("SELECT 'abc' FROM (orders)");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(ed.mode(), VimMode::Normal);

        // `0` -> start, `f'` -> first quote, `l` -> inside, `ci'` -> replace
        feed_chars(&ed, "0f'lci'");
        assert_eq!(ed.mode(), VimMode::Insert);
        feed_chars(&ed, "xyz");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(ed.text_and_cursor().0, "SELECT 'xyz' FROM (orders)");

        // `f(ldi(` deletes inside parentheses
        feed_chars(&ed, "f(ldi(");
        assert_eq!(ed.text_and_cursor().0, "SELECT 'xyz' FROM ()");

        // `u` undoes `di(`, `Ctrl+r` redoes it
        feed_chars(&ed, "u");
        assert_eq!(ed.text_and_cursor().0, "SELECT 'xyz' FROM (orders)");
        key(&ed, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(ed.text_and_cursor().0, "SELECT 'xyz' FROM ()");

        // `dd` clears line, `u` restores it
        feed_chars(&ed, "dd");
        assert_eq!(ed.text_and_cursor().0, "");
        feed_chars(&ed, "u");
        assert_eq!(ed.text_and_cursor().0, "SELECT 'xyz' FROM ()");
    }

    #[test]
    fn visual_mode_yank_delete_and_esc_pending_behavior() {
        let ed = editor("SELECT * FROM orders");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        feed_chars(&ed, "0v");
        assert_eq!(ed.mode(), VimMode::Visual);
        feed_chars(&ed, "e");
        let out = key(&ed, KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(out.copied.as_deref(), Some("SELECT"));
        assert_eq!(ed.mode(), VimMode::Normal);

        // Pending operator (`d`) + Esc cancels pending without exiting Normal mode.
        feed_chars(&ed, "d");
        let out = key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert!(!out.exit);
        assert_eq!(ed.text_and_cursor().0, "SELECT * FROM orders");

        // Pending count (`2`) + Esc cancels count without exiting.
        feed_chars(&ed, "2");
        let out = key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert!(!out.exit);

        // Clean Esc exits.
        let out = key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert!(out.exit);
    }

    #[test]
    fn counts_work_for_motions_and_operators() {
        let ed = editor("one two three four");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        feed_chars(&ed, "0d2w");
        assert_eq!(ed.text_and_cursor().0, "three four");

        feed_chars(&ed, "3x");
        assert_eq!(ed.text_and_cursor().0, "ee four");
    }

    #[test]
    fn ctrl_a_c_v_and_shift_selection_work_in_insert_mode() {
        let ed = editor("SELECT * FROM orders");
        key(&ed, KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert!(ed.has_selection());
        let out = key(&ed, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(out.copied.as_deref(), Some("SELECT * FROM orders"));

        // Typing replaces selection
        feed_chars(&ed, "WITH");
        assert_eq!(ed.text_and_cursor().0, "WITH");
        assert!(!ed.has_selection());

        // Ctrl+V pastes
        key(&ed, KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert_eq!(ed.text_and_cursor().0, "WITHPASTE");
    }

    #[test]
    fn wrapped_up_down_moves_between_visual_rows() {
        let query = "SELECT a, b, c, d, e FROM my_table WHERE x = 1";
        let ed = editor(query);
        // Editor width 20 wraps this onto 3 visual rows.
        let end_cursor = ed.text_and_cursor().1;
        key(&ed, KeyCode::Up, KeyModifiers::NONE);
        let up_cursor = ed.text_and_cursor().1;
        assert!(up_cursor < end_cursor);
        assert!(up_cursor <= 25);

        key(&ed, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(ed.text_and_cursor().1, end_cursor);
    }

    #[test]
    fn mouse_click_and_drag_places_cursor_and_selects() {
        let ed = editor("SELECT * FROM orders");
        let area = Rect::new(10, 1, 40, 2);
        ed.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: 10,
                row: 1,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        assert_eq!(ed.text_and_cursor().1, 0);

        ed.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Drag(crossterm::event::MouseButton::Left),
                column: 15,
                row: 1,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        ed.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Up(crossterm::event::MouseButton::Left),
                column: 15,
                row: 1,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        assert_eq!(ed.mode(), VimMode::Visual);
        assert_eq!(ed.selected_text().as_deref(), Some("SELECT"));
    }

    #[test]
    fn mouse_bare_click_past_line_end_in_insert_mode_places_cursor_at_end() {
        let ed = editor("SELECT 1");
        let area = Rect::new(10, 1, 40, 2);
        ed.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: 35,
                row: 1,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        ed.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Up(crossterm::event::MouseButton::Left),
                column: 35,
                row: 1,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        assert_eq!(ed.mode(), VimMode::Insert);
        assert_eq!(ed.text_and_cursor().1, 8);
    }

    #[test]
    fn shift_arrow_selection_and_backspace_replace_in_insert_mode() {
        let ed = editor("SELECT orders");
        key(&ed, KeyCode::Left, KeyModifiers::SHIFT);
        key(&ed, KeyCode::Left, KeyModifiers::SHIFT);
        assert!(ed.has_selection());
        assert_eq!(ed.selected_text().as_deref(), Some("rs"));

        key(&ed, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(ed.text_and_cursor().0, "SELECT orde");
        assert!(!ed.has_selection());
        assert_eq!(ed.mode(), VimMode::Insert);
    }

    #[test]
    fn alt_d_and_normal_mode_quick_edits_work() {
        let ed = editor("SELECT id FROM t");
        key(&ed, KeyCode::Left, KeyModifiers::SUPER);
        key(&ed, KeyCode::Char('d'), KeyModifiers::ALT);
        assert_eq!(ed.text_and_cursor().0, "id FROM t");

        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(ed.mode(), VimMode::Normal);
        // `r` replaces under cursor
        feed_chars(&ed, "0rX");
        assert_eq!(ed.text_and_cursor().0, "Xd FROM t");
        // `X` deletes before cursor
        feed_chars(&ed, "lX");
        assert_eq!(ed.text_and_cursor().0, "d FROM t");
        // `Y` yanks current line
        let out = key(&ed, KeyCode::Char('Y'), KeyModifiers::SHIFT);
        assert_eq!(out.copied.as_deref(), Some("d FROM t"));
        // `s` substitutes char under cursor and enters insert
        feed_chars(&ed, "0sAB");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(ed.text_and_cursor().0, "AB FROM t");
        // `C` changes to end of line (cursor is on 'B', `l` moves to ' ')
        feed_chars(&ed, "lC123");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(ed.text_and_cursor().0, "AB123");
        // `cc` clears line and enters insert
        feed_chars(&ed, "ccSELECT 1");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(ed.text_and_cursor().0, "SELECT 1");
    }

    #[test]
    fn multiline_paste_and_o_open_line_work() {
        let ed = editor("SELECT *");
        let mut multi = Some("FROM\norders".to_string());
        ed.handle_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
            40,
            &mut || None,
        );
        ed.handle_key(
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL),
            40,
            &mut || multi.take(),
        );
        assert_eq!(ed.text_and_cursor().0, "SELECT * FROM\norders");

        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        feed_chars(&ed, "oWHERE 1=1");
        assert_eq!(ed.text_and_cursor().0, "SELECT * FROM\norders\nWHERE 1=1");
    }
}
