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
    InsertChar, LineBreak, MoveBackward, MoveForward, MoveToEndOfLine, MoveToFirst,
    MoveToStartOfLine, MoveWordBackward, MoveWordForward, RemoveChar, SwitchMode,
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
    last: Rc<RefCell<String>>,
    use_system: bool,
}

impl SharedClipboard {
    fn system() -> Self {
        Self {
            last: Rc::new(RefCell::new(String::new())),
            use_system: true,
        }
    }

    #[cfg(test)]
    fn internal() -> Self {
        Self {
            last: Rc::new(RefCell::new(String::new())),
            use_system: false,
        }
    }

    fn last_text(&self) -> String {
        self.last.borrow().clone()
    }
}

impl ClipboardTrait for SharedClipboard {
    fn set_text(&mut self, text: String) {
        *self.last.borrow_mut() = text.clone();
        if self.use_system {
            super::query::copy_to_clipboard(&text);
        }
    }

    fn get_text(&mut self) -> String {
        if self.use_system
            && let Some(text) = super::query::paste_from_clipboard()
        {
            return text;
        }
        self.last.borrow().clone()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindKind {
    FindForward,
    FindBackward,
    TillForward,
    TillBackward,
}

impl FindKind {
    fn reverse(self) -> Self {
        match self {
            Self::FindForward => Self::FindBackward,
            Self::FindBackward => Self::FindForward,
            Self::TillForward => Self::TillBackward,
            Self::TillBackward => Self::TillForward,
        }
    }
}

#[derive(Clone)]
struct QueryEditorInner {
    state: EditorState,
    handler: EditorEventHandler,
    clipboard: SharedClipboard,
    last_editor_area: Option<Rect>,
    scroll_y: usize,
    follow_cursor: bool,
    cursor_screen_pos: Option<Position>,
    synced_text: String,
    synced_cursor: usize,
    pending_keys: Vec<KeyInput>,
    pending_replace: bool,
    count_buf: Option<usize>,
    insert_sel_anchor: Option<Index2>,
    last_find: Option<(FindKind, char)>,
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
                scroll_y: 0,
                follow_cursor: true,
                cursor_screen_pos: None,
                synced_text: String::new(),
                synced_cursor: 0,
                pending_keys: Vec::new(),
                pending_replace: false,
                count_buf: None,
                insert_sel_anchor: None,
                last_find: None,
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
        inner.scroll_y = 0;
        inner.follow_cursor = true;
        if let Some(area) = inner.last_editor_area {
            let mut scratch = Buffer::empty(area);
            render_inner_to_buffer(&mut inner, area, &mut scratch, true);
        }
        inner.handler = EditorEventHandler::new(build_key_handler());
        inner.synced_text = text.to_string();
        inner.synced_cursor = index2_to_byte_offset(text, inner.state.cursor);
        inner.pending_keys.clear();
        inner.pending_replace = false;
        inner.count_buf = None;
        inner.insert_sel_anchor = None;
        inner.last_find = None;
    }

    /// Re-enters `Insert` mode on the current query buffer without discarding
    /// `edtui` undo/redo history when the text is unchanged.
    pub fn enter_insert_session(&self, text: &str, cursor_byte: usize) {
        let mut inner = self.inner.borrow_mut();
        inner.state.mode = EditorMode::Insert;
        inner.state.selection = None;
        inner.insert_sel_anchor = None;
        inner.pending_keys.clear();
        inner.pending_replace = false;
        inner.count_buf = None;
        inner.handler = EditorEventHandler::new(build_key_handler());

        inner.follow_cursor = true;
        if text != inner.synced_text {
            apply_buffer_to_inner(&mut inner, text, cursor_byte);
        } else {
            let target = byte_offset_to_index2(text, cursor_byte);
            if inner.state.cursor != target {
                inner.state.cursor = target;
                if let Some(area) = inner.last_editor_area {
                    let mut scratch = Buffer::empty(area);
                    render_inner_to_buffer(&mut inner, area, &mut scratch, true);
                }
            }
            inner.synced_cursor = index2_to_byte_offset(text, inner.state.cursor);
        }
    }

    /// Leaves active editing (resetting to clean `Insert` mode with no
    /// selection or pending operators) while preserving `edtui` undo/redo history.
    pub fn exit_insert_session(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.state.mode = EditorMode::Insert;
        inner.state.selection = None;
        inner.insert_sel_anchor = None;
        inner.pending_keys.clear();
        inner.pending_replace = false;
        inner.count_buf = None;
        inner.handler = EditorEventHandler::new(build_key_handler());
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
        inner.follow_cursor = true;
        refresh_sync_after_edit(&mut inner, true);
        sync_scroll_to_cursor(&mut inner);
    }

    pub fn cursor_screen_position(&self) -> Option<Position> {
        self.inner.borrow().cursor_screen_pos
    }

    /// Scrolls the query bar viewport vertically by `delta` visual (wrapped) lines
    /// without moving the cursor. Negative values scroll up; positive values scroll down.
    pub fn scroll_lines(&self, delta: isize) {
        let mut inner = self.inner.borrow_mut();
        let area = inner
            .last_editor_area
            .unwrap_or_else(|| Rect::new(0, 0, 80, 3));
        scroll_lines_inner(&mut inner, delta, area);
    }

    /// Returns `(top_visual_row, total_visual_rows)` using the last rendered editor width.
    pub fn scroll_info(&self) -> (usize, usize) {
        let inner = self.inner.borrow();
        let wrap_w = inner
            .last_editor_area
            .map(|a| a.width.max(1) as usize)
            .unwrap_or(80);
        let layout = compute_visual_layout(&inner.state.lines, wrap_w);
        let top = inner.scroll_y.min(layout.total_rows.saturating_sub(1));
        (top, layout.total_rows)
    }

    /// Renders the SQL editor into `area` (excluding borders and `" SQL > "` prompt).
    pub fn render(&self, area: Rect, buf: &mut Buffer, is_editing: bool) {
        let mut inner = self.inner.borrow_mut();
        inner.last_editor_area = Some(area);
        render_inner_to_buffer(&mut inner, area, buf, is_editing);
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
                        inner.follow_cursor = true;
                        refresh_sync_after_edit(&mut inner, true);
                        sync_scroll_to_cursor(&mut inner);
                    }
                    return outcome;
                }
                _ => {}
            }
        }

        if code == KeyCode::Esc {
            let esc_outcome = handle_esc(&mut inner);
            if !esc_outcome.exit {
                inner.follow_cursor = true;
                sync_scroll_to_cursor(&mut inner);
            }
            return esc_outcome;
        }

        if inner.state.mode == EditorMode::Insert {
            handle_insert_key(&mut inner, key, editor_width);
            inner.follow_cursor = true;
            refresh_sync_after_edit(&mut inner, true);
            sync_scroll_to_cursor(&mut inner);
            return outcome;
        }

        handle_normal_visual_key(&mut inner, key, editor_width, &mut outcome);
        inner.follow_cursor = true;
        refresh_sync_after_edit(&mut inner, true);
        sync_scroll_to_cursor(&mut inner);
        outcome
    }

    pub fn handle_mouse(&self, mouse: MouseEvent, editor_area: Rect) {
        if editor_area.width == 0 || editor_area.height == 0 {
            return;
        }
        let mut inner = self.inner.borrow_mut();
        inner.last_editor_area = Some(editor_area);
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                scroll_lines_inner(&mut inner, -1, editor_area);
                return;
            }
            MouseEventKind::ScrollDown => {
                scroll_lines_inner(&mut inner, 1, editor_area);
                return;
            }
            _ => {}
        }

        let max_x = editor_area
            .x
            .saturating_add(editor_area.width.saturating_sub(1));
        let max_y = editor_area
            .y
            .saturating_add(editor_area.height.saturating_sub(1));
        let col_px = mouse.column.clamp(editor_area.x, max_x);
        let row_px = mouse.row.clamp(editor_area.y, max_y);

        let pos = screen_pos_to_index2(
            &inner.state.lines,
            editor_area,
            inner.scroll_y,
            col_px,
            row_px,
            inner.state.mode,
        );

        match mouse.kind {
            MouseEventKind::Down(_) => {
                inner.state.selection = None;
                inner.insert_sel_anchor = None;
                if inner.state.mode == EditorMode::Visual {
                    inner.state.mode = EditorMode::Normal;
                }
                inner.state.cursor = pos;
                inner.follow_cursor = true;
            }
            MouseEventKind::Drag(_) => {
                if inner.state.mode != EditorMode::Visual {
                    SwitchMode(EditorMode::Visual).execute(&mut inner.state);
                }
                inner.state.cursor = pos;
                update_visual_selection(&mut inner.state);
                inner.follow_cursor = true;
            }
            MouseEventKind::Up(_) => {
                inner.state.cursor = pos;
                if inner.state.mode == EditorMode::Visual {
                    update_visual_selection(&mut inner.state);
                }
                inner.follow_cursor = true;
            }
            _ => {}
        }
        refresh_sync_after_edit(&mut inner, false);
        sync_scroll_to_cursor(&mut inner);
    }
}

struct VisualLayout {
    row_starts: Vec<usize>,
    total_rows: usize,
}

fn compute_visual_layout(lines: &Lines, wrap_width: usize) -> VisualLayout {
    let w = wrap_width.max(1);
    if lines.is_empty() {
        return VisualLayout {
            row_starts: vec![0],
            total_rows: 1,
        };
    }
    let mut row_starts = Vec::with_capacity(lines.len());
    let mut total = 0usize;
    for row in lines.iter_row() {
        row_starts.push(total);
        let sub_count = wrap_row_ranges(row, w, 2).len().max(1);
        total += sub_count;
    }
    VisualLayout {
        row_starts,
        total_rows: total.max(1),
    }
}

fn cursor_visual_position(
    lines: &Lines,
    layout: &VisualLayout,
    cursor: Index2,
    mode: EditorMode,
    wrap_width: usize,
) -> (usize, usize) {
    if lines.is_empty() {
        return (0, 0);
    }
    let w = wrap_width.max(1);
    let row = cursor.row.min(lines.len().saturating_sub(1));
    let row_chars = lines
        .get(RowIndex::new(row))
        .map(|v| v.as_slice())
        .unwrap_or(&[]);
    let max_col = if mode == EditorMode::Insert {
        row_chars.len()
    } else {
        row_chars.len().saturating_sub(1)
    };
    let col = cursor.col.min(max_col);
    let ranges = wrap_row_ranges(row_chars, w, 2);
    let sub_idx = ranges
        .iter()
        .enumerate()
        .position(|(i, &(s, e))| col >= s && (col < e || i + 1 == ranges.len()))
        .unwrap_or(ranges.len().saturating_sub(1));
    let (sub_s, _) = ranges[sub_idx];
    let vis_col: usize = row_chars[sub_s..col.min(row_chars.len())]
        .iter()
        .map(|c| char_display_width(*c, 2))
        .sum();
    let vis_row = layout.row_starts.get(row).copied().unwrap_or(0) + sub_idx;
    (vis_row, vis_col)
}

fn adjust_scroll_for_cursor(
    scroll_y: &mut usize,
    cursor_vis_row: usize,
    total_rows: usize,
    area_height: usize,
) {
    let h = area_height.max(1);
    let max_scroll = total_rows.saturating_sub(h);
    *scroll_y = (*scroll_y).min(max_scroll);
    if cursor_vis_row < *scroll_y {
        *scroll_y = cursor_vis_row;
    } else if cursor_vis_row >= *scroll_y + h {
        *scroll_y = cursor_vis_row + 1 - h;
    }
}

fn update_cursor_screen_pos(inner: &mut QueryEditorInner, area: Rect) {
    if area.width == 0 || area.height == 0 {
        inner.cursor_screen_pos = None;
        return;
    }
    let wrap_w = area.width as usize;
    let layout = compute_visual_layout(&inner.state.lines, wrap_w);
    let (cursor_vis_row, cursor_vis_col) = cursor_visual_position(
        &inner.state.lines,
        &layout,
        inner.state.cursor,
        inner.state.mode,
        wrap_w,
    );
    if cursor_vis_row >= inner.scroll_y && cursor_vis_row < inner.scroll_y + area.height as usize {
        let sx = area.x + (cursor_vis_col as u16).min(area.width.saturating_sub(1));
        let sy = area.y + (cursor_vis_row - inner.scroll_y) as u16;
        inner.cursor_screen_pos = Some(Position::new(sx, sy));
    } else {
        inner.cursor_screen_pos = None;
    }
}

fn sync_scroll_to_cursor(inner: &mut QueryEditorInner) {
    let Some(area) = inner.last_editor_area else {
        return;
    };
    if area.width == 0 || area.height == 0 {
        return;
    }
    let wrap_w = area.width as usize;
    let layout = compute_visual_layout(&inner.state.lines, wrap_w);
    let (cursor_vis_row, _) = cursor_visual_position(
        &inner.state.lines,
        &layout,
        inner.state.cursor,
        inner.state.mode,
        wrap_w,
    );
    adjust_scroll_for_cursor(
        &mut inner.scroll_y,
        cursor_vis_row,
        layout.total_rows,
        area.height as usize,
    );
    inner.follow_cursor = false;
    update_cursor_screen_pos(inner, area);
}

fn scroll_lines_inner(inner: &mut QueryEditorInner, delta: isize, area: Rect) {
    let wrap_w = area.width.max(1) as usize;
    let h = area.height.max(1) as usize;
    let layout = compute_visual_layout(&inner.state.lines, wrap_w);
    let max_scroll = layout.total_rows.saturating_sub(h);
    inner.scroll_y = if delta < 0 {
        inner.scroll_y.saturating_sub(delta.unsigned_abs())
    } else {
        inner
            .scroll_y
            .saturating_add(delta as usize)
            .min(max_scroll)
    };
    inner.follow_cursor = false;
    update_cursor_screen_pos(inner, area);
}

fn screen_pos_to_index2(
    lines: &Lines,
    area: Rect,
    scroll_y: usize,
    col_px: u16,
    row_px: u16,
    mode: EditorMode,
) -> Index2 {
    if lines.is_empty() {
        return Index2::new(0, 0);
    }
    let wrap_w = area.width.max(1) as usize;
    let target_vis_row = scroll_y + row_px.saturating_sub(area.y) as usize;
    let target_vis_col = col_px.saturating_sub(area.x) as usize;

    let mut cur_vis_row = 0usize;
    for (row_idx, row_chars) in lines.iter_row().enumerate() {
        let ranges = wrap_row_ranges(row_chars, wrap_w, 2);
        let next_vis_row = cur_vis_row + ranges.len();
        if target_vis_row < next_vis_row || row_idx + 1 == lines.len() {
            let sub_idx = target_vis_row
                .saturating_sub(cur_vis_row)
                .min(ranges.len().saturating_sub(1));
            let (sub_s, sub_e) = ranges[sub_idx];
            let is_last_sub = sub_idx + 1 == ranges.len();
            let mut acc_w = 0usize;
            let mut col = sub_s;
            while col < sub_e {
                let cw = char_display_width(row_chars[col], 2);
                if acc_w + cw > target_vis_col {
                    break;
                }
                acc_w += cw;
                col += 1;
            }
            if mode == EditorMode::Insert {
                if !is_last_sub && col >= sub_e {
                    col = sub_e.saturating_sub(1).max(sub_s);
                }
                return Index2::new(row_idx, col.min(row_chars.len()));
            }
            let max_col = if is_last_sub {
                row_chars.len().saturating_sub(1)
            } else {
                sub_e.saturating_sub(1).max(sub_s)
            };
            return Index2::new(row_idx, col.min(max_col));
        }
        cur_vis_row = next_vis_row;
    }
    Index2::new(0, 0)
}

fn render_inner_to_buffer(
    inner: &mut QueryEditorInner,
    area: Rect,
    buf: &mut Buffer,
    is_editing: bool,
) {
    if area.width == 0 || area.height == 0 {
        inner.cursor_screen_pos = None;
        return;
    }

    let wrap_w = area.width as usize;
    let layout = compute_visual_layout(&inner.state.lines, wrap_w);
    let (cursor_vis_row, cursor_vis_col) = cursor_visual_position(
        &inner.state.lines,
        &layout,
        inner.state.cursor,
        inner.state.mode,
        wrap_w,
    );

    if inner.follow_cursor {
        adjust_scroll_for_cursor(
            &mut inner.scroll_y,
            cursor_vis_row,
            layout.total_rows,
            area.height as usize,
        );
        inner.follow_cursor = false;
    } else {
        let max_scroll = layout.total_rows.saturating_sub(area.height as usize);
        inner.scroll_y = inner.scroll_y.min(max_scroll);
    }

    let start_row = layout
        .row_starts
        .partition_point(|&s| s <= inner.scroll_y)
        .saturating_sub(1)
        .min(layout.row_starts.len().saturating_sub(1));
    let sub_offset = inner.scroll_y.saturating_sub(layout.row_starts[start_row]);

    let theme = EditorTheme::default()
        .base(theme::text_style())
        .selection_style(theme::query_selection_style())
        .cursor_style(Style::default())
        .hide_status_line();

    let saved_mode = inner.state.mode;
    let saved_sel = inner.state.selection.clone();
    let saved_cursor = inner.state.cursor;
    if !is_editing {
        inner.state.selection = None;
    }
    inner.state.set_viewport_offset(0, start_row);
    inner.state.cursor = Index2::new(start_row, 0);

    let scratch_h = (sub_offset as u16).saturating_add(area.height);
    let scratch_area = Rect::new(0, 0, area.width, scratch_h);
    let mut scratch = Buffer::empty(scratch_area);
    EditorView::new(&mut inner.state)
        .wrap(true)
        .theme(theme)
        .render(scratch_area, &mut scratch);

    inner.state.cursor = saved_cursor;
    if !is_editing {
        inner.state.selection = saved_sel;
        inner.state.mode = saved_mode;
    }

    for dy in 0..area.height {
        let src_y = (sub_offset as u16).saturating_add(dy);
        for dx in 0..area.width {
            if let Some(src) = scratch.cell((dx, src_y))
                && let Some(dst) = buf.cell_mut((area.x + dx, area.y + dy))
            {
                *dst = src.clone();
            }
        }
    }

    if cursor_vis_row >= inner.scroll_y && cursor_vis_row < inner.scroll_y + area.height as usize {
        let sx = area.x + (cursor_vis_col as u16).min(area.width.saturating_sub(1));
        let sy = area.y + (cursor_vis_row - inner.scroll_y) as u16;
        inner.cursor_screen_pos = Some(Position::new(sx, sy));
    } else {
        inner.cursor_screen_pos = None;
    }
}

fn apply_buffer_to_inner(inner: &mut QueryEditorInner, text: &str, cursor_byte: usize) {
    inner.follow_cursor = true;
    if text == inner.synced_text {
        inner.state.cursor = byte_offset_to_index2(text, cursor_byte);
        if let Some(area) = inner.last_editor_area {
            let mut scratch = Buffer::empty(area);
            render_inner_to_buffer(inner, area, &mut scratch, true);
        }
        inner.synced_cursor = index2_to_byte_offset(text, inner.state.cursor);
        inner.insert_sel_anchor = None;
        return;
    }

    let prev_mode = inner.state.mode;
    let mut state = EditorState::new(Lines::from(text));
    state.set_clipboard(inner.clipboard.clone());
    state.mode = prev_mode;
    state.cursor = byte_offset_to_index2(text, cursor_byte);
    state.set_highlights(sql_highlight::highlights(text));

    inner.state = state;
    inner.scroll_y = 0;
    if let Some(area) = inner.last_editor_area {
        let mut scratch = Buffer::empty(area);
        render_inner_to_buffer(inner, area, &mut scratch, true);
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
            if !inner.pending_keys.is_empty() || inner.pending_replace || inner.count_buf.is_some()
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

    // Shift+Enter, Alt+Enter, and Ctrl+J insert a newline in Insert mode.
    if (code == KeyCode::Enter && !ctrl_mod && !super_mod)
        || (ctrl_mod && !alt_mod && !super_mod && matches!(code, KeyCode::Char('j' | 'J')))
    {
        delete_active_insert_selection(inner);
        inner.state.capture();
        LineBreak(1).execute(&mut inner.state);
        return;
    }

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
        KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown
    ) || (alt_mod && matches!(code, KeyCode::Char('b' | 'B' | 'f' | 'F')));

    if is_nav {
        let wrap_w = effective_wrap_width(inner.last_editor_area, editor_width);
        let page_h = inner
            .last_editor_area
            .map(|a| a.height as usize)
            .unwrap_or(5)
            .max(1) as isize;
        move_insert_with_selection(inner, selecting, |s| match code {
            KeyCode::Left if alt_mod || ctrl_mod => MoveWordBackward(1).execute(s),
            KeyCode::Right if alt_mod || ctrl_mod => MoveWordForward(1).execute(s),
            KeyCode::Char('b' | 'B') if alt_mod => MoveWordBackward(1).execute(s),
            KeyCode::Char('f' | 'F') if alt_mod => MoveWordForward(1).execute(s),
            KeyCode::Left => MoveBackward(1).execute(s),
            KeyCode::Right => MoveForward(1).execute(s),
            KeyCode::Up => move_visual_row(s, -1, wrap_w),
            KeyCode::Down => move_visual_row(s, 1, wrap_w),
            KeyCode::PageUp => move_visual_row(s, -page_h, wrap_w),
            KeyCode::PageDown => move_visual_row(s, page_h, wrap_w),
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
        inner.count_buf.take();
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

    // Numeric counts (when not waiting for a target char like `f`/`F`/`t`/`T` or text object).
    let awaiting_char =
        is_awaiting_find_char(&inner.pending_keys) || is_awaiting_text_obj(&inner.pending_keys);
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
        if is_awaiting_find_char(&inner.pending_keys) {
            if let KeyCode::Char(ch) = code
                && !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
            {
                let count = inner.count_buf.take().unwrap_or(1);
                let keys = std::mem::take(&mut inner.pending_keys);
                let (op, find_ch) = match keys.as_slice() {
                    [f] => (None, key_input_char(*f)),
                    [op_k, f] => (key_input_char(*op_k), key_input_char(*f)),
                    _ => (None, None),
                };
                if let Some(kind) = find_ch.and_then(char_to_find_kind) {
                    execute_find_char(inner, op, kind, ch, count, outcome);
                }
            } else {
                inner.pending_keys.clear();
                inner.count_buf = None;
            }
            return;
        }

        if is_awaiting_text_obj(&inner.pending_keys) {
            if let KeyCode::Char(obj) = code
                && !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
            {
                let _count = inner.count_buf.take().unwrap_or(1);
                let keys = std::mem::take(&mut inner.pending_keys);
                let (op, around) = match keys.as_slice() {
                    [ia] => (None, key_input_char(*ia) == Some('a')),
                    [op_k, ia] => (key_input_char(*op_k), key_input_char(*ia) == Some('a')),
                    _ => (None, false),
                };
                execute_text_object(inner, op, around, obj, outcome);
            } else {
                inner.pending_keys.clear();
                inner.count_buf = None;
            }
            return;
        }

        // `[op, 'g']` + `'g'` (e.g. `dgg`, `cgg`, `ygg`).
        if inner.pending_keys.len() == 2
            && inner.pending_keys[1] == KeyInput::new('g')
            && let Some(op) = key_input_char(inner.pending_keys[0])
        {
            inner.pending_keys.clear();
            let count = inner.count_buf.take().unwrap_or(1);
            if input == KeyInput::new('g') {
                execute_operator_gg(inner, op, count, outcome);
            }
            return;
        }

        // `['g']` + `'g'` (or count + `gg`).
        if inner.pending_keys.len() == 1 && inner.pending_keys[0] == KeyInput::new('g') {
            inner.pending_keys.clear();
            let count = inner.count_buf.take().unwrap_or(1);
            inner.handler.on_key_event(input, &mut inner.state);
            if count > 1 && input == KeyInput::new('g') {
                let target_row = (count - 1).min(inner.state.lines.len().saturating_sub(1));
                inner.state.cursor.row = target_row;
                clamp_cursor_col(&mut inner.state);
                update_visual_selection(&mut inner.state);
            }
            return;
        }

        // Single operator pending: `d`, `c`, `y`.
        if inner.pending_keys.len() == 1
            && let Some(op @ ('d' | 'c' | 'y')) = key_input_char(inner.pending_keys[0])
        {
            // Sub-prefixes: `i`/`a` (text objects), `f`/`F`/`t`/`T` (find), `g` (`gg`).
            if input == KeyInput::new('i')
                || input == KeyInput::new('a')
                || input == KeyInput::new('f')
                || input == KeyInput::shift('F')
                || input == KeyInput::new('t')
                || input == KeyInput::shift('T')
                || input == KeyInput::new('g')
            {
                inner.pending_keys.push(input);
                return;
            }

            inner.pending_keys.clear();
            let count = inner.count_buf.take().unwrap_or(1);

            // Doubled operator: `dd`, `cc`, `yy`.
            if input == KeyInput::new(op) {
                execute_doubled_operator(inner, op, count, outcome);
                return;
            }

            // `;` / `,` after operator.
            if input == KeyInput::new(';') || input == KeyInput::new(',') {
                if let Some((kind, ch)) = inner.last_find {
                    let eff_kind = if input == KeyInput::new(',') {
                        kind.reverse()
                    } else {
                        kind
                    };
                    execute_find_char(inner, Some(op), eff_kind, ch, count, outcome);
                }
                return;
            }

            // `cw` / `cW` with count: change `count` words (ending at the end of the count-th word,
            // without consuming its trailing space) and enter Insert mode at `start`.
            if op == 'c' && (input == KeyInput::new('w') || input == KeyInput::shift('W')) {
                execute_change_word(inner, input == KeyInput::shift('W'), count, outcome);
                return;
            }

            execute_operator_motion(
                inner,
                op,
                input,
                count,
                effective_wrap_width(inner.last_editor_area, editor_width),
                outcome,
            );
            return;
        }

        // Fallback for any other pending sequence.
        let count = inner.count_buf.take().unwrap_or(1);
        let seq = std::mem::take(&mut inner.pending_keys);
        for _ in 0..count {
            for &k in &seq {
                inner.handler.on_key_event(k, &mut inner.state);
            }
            inner.handler.on_key_event(input, &mut inner.state);
            if inner.state.mode == EditorMode::Insert {
                break;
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
        && (input == KeyInput::new('d')
            || input == KeyInput::new('c')
            || input == KeyInput::new('y')
            || input == KeyInput::new('g')
            || input == KeyInput::new('f')
            || input == KeyInput::shift('F')
            || input == KeyInput::new('t')
            || input == KeyInput::shift('T'));
    let is_visual_prefix = inner.state.mode == EditorMode::Visual
        && (input == KeyInput::new('g')
            || input == KeyInput::new('f')
            || input == KeyInput::shift('F')
            || input == KeyInput::new('t')
            || input == KeyInput::shift('T')
            || input == KeyInput::new('i')
            || input == KeyInput::new('a'));

    if is_normal_prefix || is_visual_prefix {
        inner.pending_keys.push(input);
        if input == KeyInput::new('g') {
            inner.handler.on_key_event(input, &mut inner.state);
        }
        return;
    }

    let count = inner.count_buf.take().unwrap_or(1);

    // `;` and `,` repeat last `f`/`F`/`t`/`T` in Normal and Visual modes.
    if input == KeyInput::new(';') || input == KeyInput::new(',') {
        if let Some((kind, ch)) = inner.last_find {
            let eff_kind = if input == KeyInput::new(',') {
                kind.reverse()
            } else {
                kind
            };
            execute_find_char(inner, None, eff_kind, ch, count, outcome);
        }
        return;
    }

    // `~` toggles case in Normal and Visual modes.
    if input == KeyInput::new('~') || input == KeyInput::shift('~') {
        toggle_case(inner, count);
        return;
    }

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
        && matches!(code, KeyCode::Char('X' | 'D' | 'S' | 'C' | 'Y'))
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

    // Wrapped-row navigation for Up/Down/j/k/PageUp/PageDown/Ctrl+U/Ctrl+D.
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
    let page_h = inner
        .last_editor_area
        .map(|a| a.height as usize)
        .unwrap_or(5)
        .max(1);
    if input == KeyInput::new(KeyCode::PageUp) {
        move_visual_row(
            &mut inner.state,
            -((page_h * count) as isize),
            effective_wrap_width(inner.last_editor_area, editor_width),
        );
        return;
    }
    if input == KeyInput::new(KeyCode::PageDown) {
        move_visual_row(
            &mut inner.state,
            (page_h * count) as isize,
            effective_wrap_width(inner.last_editor_area, editor_width),
        );
        return;
    }
    if input == KeyInput::ctrl('u') {
        let half = (page_h / 2).max(1);
        move_visual_row(
            &mut inner.state,
            -((half * count) as isize),
            effective_wrap_width(inner.last_editor_area, editor_width),
        );
        return;
    }
    if input == KeyInput::ctrl('d') {
        let half = (page_h / 2).max(1);
        move_visual_row(
            &mut inner.state,
            (half * count) as isize,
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

fn key_input_char(input: KeyInput) -> Option<char> {
    for c in ['d', 'c', 'y', 'f', 'F', 't', 'T', 'i', 'a'] {
        let expected = if c.is_ascii_uppercase() {
            KeyInput::shift(c)
        } else {
            KeyInput::new(c)
        };
        if input == expected {
            return Some(c);
        }
    }
    None
}

fn clamp_cursor_col(state: &mut EditorState) {
    let len = state.lines.len_col(state.cursor.row).unwrap_or(0);
    let max_col = if state.mode == EditorMode::Normal {
        len.saturating_sub(1)
    } else {
        len
    };
    state.cursor.col = state.cursor.col.min(max_col);
}

fn char_to_find_kind(c: char) -> Option<FindKind> {
    match c {
        'f' => Some(FindKind::FindForward),
        'F' => Some(FindKind::FindBackward),
        't' => Some(FindKind::TillForward),
        'T' => Some(FindKind::TillBackward),
        _ => None,
    }
}

fn is_awaiting_find_char(pending: &[KeyInput]) -> bool {
    matches!(
        pending,
        [k] if key_input_char(*k).and_then(char_to_find_kind).is_some()
    ) || matches!(
        pending,
        [op, k]
            if matches!(key_input_char(*op), Some('d' | 'c' | 'y'))
                && key_input_char(*k).and_then(char_to_find_kind).is_some()
    )
}

fn is_awaiting_text_obj(pending: &[KeyInput]) -> bool {
    matches!(
        pending,
        [k] if *k == KeyInput::new('i') || *k == KeyInput::new('a')
    ) || matches!(
        pending,
        [op, k]
            if matches!(key_input_char(*op), Some('d' | 'c' | 'y'))
                && (*k == KeyInput::new('i') || *k == KeyInput::new('a'))
    )
}

fn find_char_col(
    chars: &[char],
    col: usize,
    kind: FindKind,
    target: char,
    count: usize,
) -> Option<usize> {
    if chars.is_empty() || count == 0 {
        return None;
    }
    let mut remaining = count;
    match kind {
        FindKind::FindForward => {
            for (idx, &ch) in chars.iter().enumerate().skip(col + 1) {
                if ch == target {
                    remaining -= 1;
                    if remaining == 0 {
                        return Some(idx);
                    }
                }
            }
        }
        FindKind::TillForward => {
            for (idx, &ch) in chars.iter().enumerate().skip(col + 1) {
                if ch == target {
                    remaining -= 1;
                    if remaining == 0 {
                        return (idx > col + 1).then_some(idx - 1);
                    }
                }
            }
        }
        FindKind::FindBackward => {
            for idx in (0..col.min(chars.len())).rev() {
                if chars[idx] == target {
                    remaining -= 1;
                    if remaining == 0 {
                        return Some(idx);
                    }
                }
            }
        }
        FindKind::TillBackward => {
            for idx in (0..col.min(chars.len())).rev() {
                if chars[idx] == target {
                    remaining -= 1;
                    if remaining == 0 {
                        return (idx + 1 < col).then_some(idx + 1);
                    }
                }
            }
        }
    }
    None
}

fn execute_find_char(
    inner: &mut QueryEditorInner,
    op: Option<char>,
    kind: FindKind,
    ch: char,
    count: usize,
    outcome: &mut KeyOutcome,
) {
    inner.last_find = Some((kind, ch));
    let row = inner.state.cursor.row;
    let cur_col = inner.state.cursor.col;
    let target_col = inner
        .state
        .lines
        .get(RowIndex::new(row))
        .and_then(|v| find_char_col(v.as_slice(), cur_col, kind, ch, count));

    let Some(tc) = target_col else {
        return;
    };

    let Some(op_ch) = op else {
        inner.state.cursor.col = tc;
        update_visual_selection(&mut inner.state);
        return;
    };

    let (lo, hi) = if cur_col <= tc {
        (cur_col, tc)
    } else {
        (tc, cur_col)
    };
    apply_op_to_range(
        inner,
        op_ch,
        Index2::new(row, lo),
        Index2::new(row, hi),
        false,
        outcome,
    );
}

fn toggle_case_char(ch: char) -> char {
    if ch.is_lowercase() {
        ch.to_uppercase().next().unwrap_or(ch)
    } else if ch.is_uppercase() {
        ch.to_lowercase().next().unwrap_or(ch)
    } else {
        ch
    }
}

fn toggle_case(inner: &mut QueryEditorInner, count: usize) {
    if inner.state.mode == EditorMode::Visual {
        if let Some(sel) = inner.state.selection.take() {
            let (st, en) = (sel.start(), sel.end());
            inner.state.capture();
            for r in st.row..=en.row {
                if let Some(row_chars) = inner.state.lines.get_mut(RowIndex::new(r)) {
                    let c0 = if sel.line_mode || r > st.row {
                        0
                    } else {
                        st.col
                    };
                    let c1 = if sel.line_mode || r < en.row {
                        row_chars.len().saturating_sub(1)
                    } else {
                        en.col.min(row_chars.len().saturating_sub(1))
                    };
                    for col in c0..=c1 {
                        if let Some(slot) = row_chars.get_mut(col) {
                            *slot = toggle_case_char(*slot);
                        }
                    }
                }
            }
            inner.state.cursor = st;
            inner.state.mode = EditorMode::Normal;
        }
        return;
    }

    let row = inner.state.cursor.row;
    let col = inner.state.cursor.col;
    let line_len = inner.state.lines.len_col(row).unwrap_or(0);
    if col >= line_len {
        return;
    }
    inner.state.capture();
    let end = (col + count).min(line_len);
    if let Some(row_chars) = inner.state.lines.get_mut(RowIndex::new(row)) {
        for slot in &mut row_chars[col..end] {
            *slot = toggle_case_char(*slot);
        }
    }
    inner.state.cursor.col = end.min(line_len.saturating_sub(1));
}

fn word_class(c: char, big: bool) -> u8 {
    if c.is_whitespace() {
        0
    } else if big || c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

fn step_forward_one(lines: &Lines, pos: Index2) -> Option<Index2> {
    let len = lines.len_col(pos.row).unwrap_or(0);
    if pos.col + 1 < len {
        return Some(Index2::new(pos.row, pos.col + 1));
    }
    if pos.row + 1 < lines.len() {
        return Some(Index2::new(pos.row + 1, 0));
    }
    None
}

fn find_text_object_range(
    lines: &Lines,
    cursor: Index2,
    around: bool,
    obj: char,
) -> Option<(Index2, Index2, bool)> {
    let row = cursor.row;
    let line = lines.get(RowIndex::new(row)).map(|v| v.as_slice())?;

    if matches!(obj, 'w' | 'W') {
        if line.is_empty() {
            return None;
        }
        let big = obj == 'W';
        let col = cursor.col.min(line.len() - 1);
        let cls = word_class(line[col], big);
        let mut s = col;
        while s > 0 && word_class(line[s - 1], big) == cls {
            s -= 1;
        }
        let mut e = col;
        while e + 1 < line.len() && word_class(line[e + 1], big) == cls {
            e += 1;
        }
        if around {
            if cls != 0 {
                let mut e2 = e;
                while e2 + 1 < line.len() && line[e2 + 1].is_whitespace() {
                    e2 += 1;
                }
                if e2 > e {
                    e = e2;
                } else {
                    while s > 0 && line[s - 1].is_whitespace() {
                        s -= 1;
                    }
                }
            } else if e + 1 < line.len() {
                let next_cls = word_class(line[e + 1], big);
                e += 1;
                while e + 1 < line.len() && word_class(line[e + 1], big) == next_cls {
                    e += 1;
                }
            }
        }
        return Some((Index2::new(row, s), Index2::new(row, e), false));
    }

    if matches!(obj, '"' | '\'' | '`') {
        let positions: Vec<usize> = line
            .iter()
            .enumerate()
            .filter_map(|(i, &c)| (c == obj).then_some(i))
            .collect();
        for &[open, close] in positions.as_chunks::<2>().0 {
            if (cursor.col >= open && cursor.col <= close) || open >= cursor.col {
                if around {
                    return Some((Index2::new(row, open), Index2::new(row, close), false));
                }
                if open + 1 >= close {
                    return Some((Index2::new(row, open + 1), Index2::new(row, open + 1), true));
                }
                return Some((
                    Index2::new(row, open + 1),
                    Index2::new(row, close - 1),
                    false,
                ));
            }
        }
        return None;
    }

    let (open_ch, close_ch) = match obj {
        '(' | ')' | 'b' => ('(', ')'),
        '[' | ']' => ('[', ']'),
        '{' | '}' | 'B' => ('{', '}'),
        '<' | '>' => ('<', '>'),
        _ => return None,
    };

    // Find enclosing balanced bracket pair across lines.
    let mut stack: Vec<Index2> = Vec::new();
    let mut best: Option<(Index2, Index2)> = None;
    for r in 0..lines.len() {
        let Some(rc) = lines.get(RowIndex::new(r)).map(|v| v.as_slice()) else {
            continue;
        };
        for (c, &ch) in rc.iter().enumerate() {
            let pos = Index2::new(r, c);
            if ch == open_ch {
                stack.push(pos);
            } else if ch == close_ch
                && let Some(open_pos) = stack.pop()
                && cursor >= open_pos
                && cursor <= pos
            {
                best = Some((open_pos, pos));
                break;
            }
        }
        if best.is_some() {
            break;
        }
    }

    let (open_pos, close_pos) = best?;
    if around {
        return Some((open_pos, close_pos, false));
    }
    let inner_start = step_forward_one(lines, open_pos)?;
    let inner_end = step_back_one_char(lines, close_pos)?;
    if inner_start > inner_end {
        Some((inner_start, inner_start, true))
    } else {
        Some((inner_start, inner_end, false))
    }
}

fn execute_text_object(
    inner: &mut QueryEditorInner,
    op: Option<char>,
    around: bool,
    obj: char,
    outcome: &mut KeyOutcome,
) {
    let Some((start, end_incl, is_empty_inner)) =
        find_text_object_range(&inner.state.lines, inner.state.cursor, around, obj)
    else {
        return;
    };

    let Some(op_ch) = op else {
        if !is_empty_inner {
            set_selection_range(&mut inner.state, start, end_incl);
            inner.state.cursor = end_incl;
            inner.state.mode = EditorMode::Visual;
        }
        return;
    };

    apply_op_to_range(inner, op_ch, start, end_incl, is_empty_inner, outcome);
}

fn apply_op_to_range(
    inner: &mut QueryEditorInner,
    op: char,
    start: Index2,
    end_incl: Index2,
    is_empty_inner: bool,
    outcome: &mut KeyOutcome,
) {
    if is_empty_inner {
        if op == 'c' {
            inner.state.cursor = start;
            inner.state.mode = EditorMode::Insert;
        }
        return;
    }

    set_selection_range(&mut inner.state, start, end_incl);
    let yanked = inner
        .state
        .selection
        .as_ref()
        .map(|s| s.copy_from(&inner.state.lines).to_string())
        .unwrap_or_default();

    match op {
        'y' => {
            inner.state.selection = None;
            inner.state.cursor = start;
            if !yanked.is_empty() {
                inner.clipboard.set_text(yanked.clone());
                outcome.copied = Some(yanked);
            }
        }
        'd' => {
            inner.state.capture();
            DeleteSelection.execute(&mut inner.state);
            inner.state.mode = EditorMode::Normal;
            inner.state.cursor = start;
            clamp_cursor_col(&mut inner.state);
        }
        'c' => {
            inner.state.capture();
            DeleteSelection.execute(&mut inner.state);
            inner.state.mode = EditorMode::Insert;
            inner.state.cursor = start;
        }
        _ => {
            inner.state.selection = None;
        }
    }
}

fn execute_doubled_operator(
    inner: &mut QueryEditorInner,
    op: char,
    count: usize,
    outcome: &mut KeyOutcome,
) {
    match op {
        'c' => {
            inner.state.capture();
            if count > 1 {
                let start_row = inner.state.cursor.row;
                let end_row =
                    (start_row + count - 1).min(inner.state.lines.len().saturating_sub(1));
                for _ in start_row..end_row {
                    if start_row + 1 < inner.state.lines.len() {
                        inner.state.lines.remove(RowIndex::new(start_row + 1));
                    }
                }
            }
            MoveToStartOfLine()
                .chain(SwitchMode(EditorMode::Insert))
                .chain(DeleteToEndOfLine)
                .execute(&mut inner.state);
        }
        'd' => {
            for _ in 0..count {
                inner
                    .handler
                    .on_key_event(KeyInput::new('d'), &mut inner.state);
                inner
                    .handler
                    .on_key_event(KeyInput::new('d'), &mut inner.state);
            }
        }
        'y' => {
            let start_row = inner.state.cursor.row;
            let end_row = (start_row + count - 1).min(inner.state.lines.len().saturating_sub(1));
            let mut lines_out = Vec::new();
            for r in start_row..=end_row {
                if let Some(rc) = inner.state.lines.get(RowIndex::new(r)) {
                    lines_out.push(rc.iter().collect::<String>());
                }
            }
            let joined = lines_out.join("\n");
            if count == 1 {
                CopyLine.execute(&mut inner.state);
                let yanked = inner.clipboard.last_text();
                let trimmed = yanked.trim_start_matches('\n').to_string();
                if !trimmed.is_empty() {
                    outcome.copied = Some(trimmed);
                }
            } else if !joined.is_empty() {
                inner.clipboard.set_text(joined.clone());
                outcome.copied = Some(joined);
            }
        }
        _ => {}
    }
}

fn execute_operator_gg(
    inner: &mut QueryEditorInner,
    op: char,
    count: usize,
    outcome: &mut KeyOutcome,
) {
    let cur_row = inner.state.cursor.row;
    let target_row = (count.saturating_sub(1)).min(inner.state.lines.len().saturating_sub(1));
    let (lo_row, hi_row) = if cur_row <= target_row {
        (cur_row, target_row)
    } else {
        (target_row, cur_row)
    };
    let end_col = inner
        .state
        .lines
        .len_col(hi_row)
        .unwrap_or(0)
        .saturating_sub(1);
    apply_op_to_range(
        inner,
        op,
        Index2::new(lo_row, 0),
        Index2::new(hi_row, end_col),
        false,
        outcome,
    );
}

fn execute_change_word(
    inner: &mut QueryEditorInner,
    big: bool,
    count: usize,
    outcome: &mut KeyOutcome,
) {
    let start = inner.state.cursor;
    let Some(line) = inner
        .state
        .lines
        .get(RowIndex::new(start.row))
        .map(|v| v.as_slice())
    else {
        inner.state.mode = EditorMode::Insert;
        return;
    };
    if start.col >= line.len() {
        inner.state.mode = EditorMode::Insert;
        return;
    }

    let mut pos = start.col;
    for i in 0..count {
        if pos >= line.len() {
            break;
        }
        if i > 0 {
            while pos < line.len() && line[pos].is_whitespace() {
                pos += 1;
            }
            if pos >= line.len() {
                break;
            }
        }
        let cls = word_class(line[pos], big);
        while pos + 1 < line.len() && word_class(line[pos + 1], big) == cls {
            pos += 1;
        }
        if i + 1 < count && pos + 1 < line.len() {
            pos += 1;
        }
    }
    let end_col = pos.min(line.len().saturating_sub(1));
    apply_op_to_range(
        inner,
        'c',
        start,
        Index2::new(start.row, end_col),
        false,
        outcome,
    );
}

fn execute_operator_motion(
    inner: &mut QueryEditorInner,
    op: char,
    motion: KeyInput,
    count: usize,
    wrap_width: usize,
    outcome: &mut KeyOutcome,
) {
    let start = inner.state.cursor;

    // Run the motion `count` times in Normal mode to discover the endpoint.
    let linewise = motion == KeyInput::new('j')
        || motion == KeyInput::new('k')
        || motion == KeyInput::new(KeyCode::Down)
        || motion == KeyInput::new(KeyCode::Up)
        || motion == KeyInput::shift('G');
    let inclusive = motion == KeyInput::new('e')
        || motion == KeyInput::shift('E')
        || motion == KeyInput::new('$')
        || motion == KeyInput::new(KeyCode::End)
        || motion == KeyInput::new('%');

    if motion == KeyInput::new('j') || motion == KeyInput::new(KeyCode::Down) {
        let last = inner.state.lines.len().saturating_sub(1);
        inner.state.cursor.row = (start.row + count).min(last);
    } else if motion == KeyInput::new('k') || motion == KeyInput::new(KeyCode::Up) {
        inner.state.cursor.row = start.row.saturating_sub(count);
    } else if motion == KeyInput::shift('G') {
        inner.state.cursor.row = inner.state.lines.len().saturating_sub(1);
    } else {
        let _ = wrap_width;
        for _ in 0..count {
            inner.handler.on_key_event(motion, &mut inner.state);
        }
    }
    let end = inner.state.cursor;
    inner.state.cursor = start;

    if linewise {
        let (lo_r, hi_r) = if start.row <= end.row {
            (start.row, end.row)
        } else {
            (end.row, start.row)
        };
        let end_col = inner
            .state
            .lines
            .len_col(hi_r)
            .unwrap_or(0)
            .saturating_sub(1);
        apply_op_to_range(
            inner,
            op,
            Index2::new(lo_r, 0),
            Index2::new(hi_r, end_col),
            false,
            outcome,
        );
        return;
    }

    if end == start {
        if inclusive && op != 'y' {
            // Single char under cursor for e.g. `d$` on 1-char line.
            let len = inner.state.lines.len_col(start.row).unwrap_or(0);
            if start.col < len {
                apply_op_to_range(inner, op, start, start, false, outcome);
            }
        } else if op == 'c' {
            inner.state.mode = EditorMode::Insert;
        }
        return;
    }

    let (lo, hi) = if start < end {
        let hi_pos = if inclusive {
            end
        } else {
            match step_back_one_char(&inner.state.lines, end) {
                Some(p) if p >= start => p,
                _ => start,
            }
        };
        (start, hi_pos)
    } else {
        let hi_pos = match step_back_one_char(&inner.state.lines, start) {
            Some(p) if p >= end => p,
            _ => end,
        };
        (end, hi_pos)
    };

    apply_op_to_range(inner, op, lo, hi, false, outcome);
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

fn effective_wrap_width(last_area: Option<Rect>, editor_width: usize) -> usize {
    if editor_width > 0 {
        editor_width
    } else {
        last_area.map(|a| a.width as usize).unwrap_or(1).max(1)
    }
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

    #[test]
    fn enter_and_exit_insert_session_preserve_undo_redo_and_mode() {
        let ed = editor("SELECT");
        feed_chars(&ed, " 1");
        assert_eq!(ed.text_and_cursor().0, "SELECT 1");

        // Exit and re-enter with same text -> undo/redo still works.
        ed.exit_insert_session();
        assert_eq!(ed.mode(), VimMode::Insert);
        ed.enter_insert_session("SELECT 1", 8);
        assert_eq!(ed.mode(), VimMode::Insert);

        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        feed_chars(&ed, "u");
        assert_eq!(ed.text_and_cursor().0, "SELECT");
        key(&ed, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(ed.text_and_cursor().0, "SELECT 1");

        // sync_from_buffer with unchanged text only updates cursor, keeping undo.
        ed.sync_from_buffer("SELECT 1", 2);
        assert_eq!(ed.text_and_cursor().1, 2);
        feed_chars(&ed, "u");
        assert_eq!(ed.text_and_cursor().0, "SELECT");
    }

    #[test]
    fn insert_mode_newlines_with_shift_alt_enter_and_ctrl_j() {
        let ed = editor("SELECT 1");
        key(&ed, KeyCode::Enter, KeyModifiers::SHIFT);
        feed_chars(&ed, "FROM a");
        key(&ed, KeyCode::Enter, KeyModifiers::ALT);
        feed_chars(&ed, "WHERE b");
        key(&ed, KeyCode::Char('j'), KeyModifiers::CONTROL);
        feed_chars(&ed, "LIMIT 1");
        assert_eq!(ed.text_and_cursor().0, "SELECT 1\nFROM a\nWHERE b\nLIMIT 1");
    }

    #[test]
    fn find_till_forward_backward_repeat_and_operators() {
        let ed = editor("alpha beta gamma");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        feed_chars(&ed, "0fa");
        assert_eq!(ed.text_and_cursor().1, 4); // 'a' at end of "alpha"
        feed_chars(&ed, ";");
        assert_eq!(ed.text_and_cursor().1, 9); // 'a' at end of "beta"
        feed_chars(&ed, ",");
        assert_eq!(ed.text_and_cursor().1, 4); // back to 4
        feed_chars(&ed, "$Fa");
        assert_eq!(ed.text_and_cursor().1, 12); // 'a' in "gamma" (from last 'a')
        feed_chars(&ed, "0ta");
        assert_eq!(ed.text_and_cursor().1, 3); // 'h' before 'a'

        // `yf`, `df`, `cT`
        feed_chars(&ed, "0");
        let out = {
            feed_chars(&ed, "yf");
            key(&ed, KeyCode::Char('p'), KeyModifiers::NONE)
        };
        assert_eq!(out.copied.as_deref(), Some("alp"));

        feed_chars(&ed, "0df ");
        assert_eq!(ed.text_and_cursor().0, "beta gamma");

        feed_chars(&ed, "$cTb");
        assert_eq!(ed.mode(), VimMode::Insert);
        feed_chars(&ed, "X");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(ed.text_and_cursor().0, "bX");
    }

    #[test]
    fn toggle_case_in_normal_and_visual_modes() {
        let ed = editor("Select");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        feed_chars(&ed, "02~");
        assert_eq!(ed.text_and_cursor().0, "sElect");

        feed_chars(&ed, "0ve~");
        assert_eq!(ed.mode(), VimMode::Normal);
        assert_eq!(ed.text_and_cursor().0, "SeLECT");
    }

    #[test]
    fn around_and_inner_text_objects_and_yanks() {
        let ed = editor("SELECT (foo, bar) FROM \"orders\"");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);

        // `yiw` on SELECT
        feed_chars(&ed, "0y");
        let out = {
            feed_chars(&ed, "i");
            key(&ed, KeyCode::Char('w'), KeyModifiers::NONE)
        };
        assert_eq!(out.copied.as_deref(), Some("SELECT"));

        // `yaw` on SELECT includes trailing space
        feed_chars(&ed, "0y");
        let out = {
            feed_chars(&ed, "a");
            key(&ed, KeyCode::Char('w'), KeyModifiers::NONE)
        };
        assert_eq!(out.copied.as_deref(), Some("SELECT "));

        // `daw` on "FROM"
        feed_chars(&ed, "fFdaw");
        assert_eq!(ed.text_and_cursor().0, "SELECT (foo, bar) \"orders\"");

        // `ca"` replaces including quotes
        feed_chars(&ed, "f\"ca\"tbl");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(ed.text_and_cursor().0, "SELECT (foo, bar) tbl");

        // `da(` removes parentheses too
        feed_chars(&ed, "0f(da(");
        assert_eq!(ed.text_and_cursor().0, "SELECT  tbl");
    }

    #[test]
    fn counted_change_and_normal_yank_motions() {
        let ed = editor("one two three four");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        feed_chars(&ed, "0c2wONE_TWO");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(ed.text_and_cursor().0, "ONE_TWO three four");

        // `2cw`
        feed_chars(&ed, "ft2cwTHREE_FOUR");
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(ed.text_and_cursor().0, "ONE_TWO THREE_FOUR");

        // `yw` and `y$` report `copied`
        feed_chars(&ed, "0y");
        let out = key(&ed, KeyCode::Char('w'), KeyModifiers::NONE);
        assert_eq!(out.copied.as_deref(), Some("ONE_TWO "));

        feed_chars(&ed, "2fTy");
        let out = key(&ed, KeyCode::Char('$'), KeyModifiers::NONE);
        assert_eq!(out.copied.as_deref(), Some("THREE_FOUR"));
    }

    #[test]
    fn wrap_navigation_uses_current_editor_width_over_stale_area() {
        let ed = editor("12345678901234567890");
        // Render once at width 40 (single visual row).
        let area = Rect::new(0, 0, 40, 2);
        let mut buf = Buffer::empty(area);
        ed.render(area, &mut buf, true);

        // Now handle Up at editor_width = 10 (2 visual rows).
        let end_cursor = ed.text_and_cursor().1;
        ed.handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            10,
            &mut || None,
        );
        assert!(ed.text_and_cursor().1 < end_cursor);
    }

    #[test]
    fn multiline_mouse_click_on_later_row_places_cursor_at_clicked_column() {
        let ed = editor("SELECT *\nFROM orders");
        let area = Rect::new(10, 1, 40, 4);
        // Click row 2 (logical row 1: "FROM orders"), col 12 (offset 2 -> 'O').
        ed.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: 12,
                row: 2,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        ed.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Up(crossterm::event::MouseButton::Left),
                column: 12,
                row: 2,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        // Byte offset of "SELECT *\nFR" is 9 + 2 = 11 (not end of line 20).
        assert_eq!(ed.text_and_cursor().1, 11);

        // Clicking past line end on logical row 1 still places cursor at end of line 1.
        ed.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: 35,
                row: 2,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        ed.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Up(crossterm::event::MouseButton::Left),
                column: 35,
                row: 2,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        assert_eq!(ed.text_and_cursor().1, 20);
    }

    fn render_lines(ed: &QueryEditor, area: Rect, is_editing: bool) -> Vec<String> {
        let mut buf = Buffer::empty(area);
        ed.render(area, &mut buf, is_editing);
        (area.y..area.y + area.height)
            .map(|y| {
                (area.x..area.x + area.width)
                    .map(|x| buf.cell((x, y)).unwrap().symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn multiline_buffer_scrolls_on_typing_enter_and_navigation() {
        let lines: Vec<String> = (1..=12).map(|i| format!("line_{i:02}")).collect();
        let ed = editor(&lines.join("\n"));
        let area = Rect::new(0, 0, 30, 3);

        // `editor()` places cursor at the end (`line_12`), so initial render must
        // scroll to show the bottom 3 lines (`line_10`, `line_11`, `line_12`).
        let rendered = render_lines(&ed, area, true);
        assert_eq!(rendered, vec!["line_10", "line_11", "line_12"]);
        let pos = ed.cursor_screen_position().expect("cursor visible");
        assert!(area.contains(pos));
        assert_eq!(pos.y, 2);

        // `Esc` -> `gg` jumps to top; rendered buffer must show `line_01..line_03`.
        key(&ed, KeyCode::Esc, KeyModifiers::NONE);
        feed_chars(&ed, "gg");
        let rendered = render_lines(&ed, area, true);
        assert_eq!(rendered, vec!["line_01", "line_02", "line_03"]);
        assert_eq!(ed.cursor_screen_position().unwrap().y, 0);

        // `PageDown` in Normal mode moves down by area height (3) and scrolls.
        ed.handle_key(
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            30,
            &mut || None,
        );
        let rendered = render_lines(&ed, area, true);
        assert_eq!(rendered, vec!["line_02", "line_03", "line_04"]);
        assert!(area.contains(ed.cursor_screen_position().unwrap()));

        // `G` jumps to bottom (`line_12`).
        key(&ed, KeyCode::Char('G'), KeyModifiers::SHIFT);
        let rendered = render_lines(&ed, area, true);
        assert_eq!(rendered, vec!["line_10", "line_11", "line_12"]);

        // `i` + `Ctrl+J` inserts a new line below `line_12` and scrolls it into view.
        key(&ed, KeyCode::Char('i'), KeyModifiers::NONE);
        key(&ed, KeyCode::End, KeyModifiers::NONE);
        key(&ed, KeyCode::Char('j'), KeyModifiers::CONTROL);
        feed_chars(&ed, "line_13");
        let rendered = render_lines(&ed, area, true);
        assert_eq!(rendered, vec!["line_11", "line_12", "line_13"]);
        assert!(area.contains(ed.cursor_screen_position().unwrap()));
    }

    #[test]
    fn single_long_wrapped_line_scrolls_into_view_and_navigates() {
        // 400-char single line without `\n`, rendered in 30x3 (14 visual rows).
        let mut text = String::new();
        for i in 0..40 {
            text.push_str(&format!("{i:02}________"));
        }
        assert_eq!(text.len(), 400);

        let ed = editor(&text);
        let area = Rect::new(0, 0, 30, 3);

        // Cursor starts at end (char 400, visual row 13). Buffer must show the
        // tail of the wrapped line, not the first 3 rows!
        let rendered = render_lines(&ed, area, true);
        assert!(
            rendered.iter().any(|r| r.contains("39________")),
            "expected tail of wrapped line in viewport, got: {rendered:?}"
        );
        let pos = ed.cursor_screen_position().expect("cursor visible");
        assert!(area.contains(pos));

        // Jump to start (`Home` in Insert mode) -> shows `00________...`.
        key(&ed, KeyCode::Home, KeyModifiers::NONE);
        let rendered = render_lines(&ed, area, true);
        assert!(rendered[0].starts_with("00________"));
        assert_eq!(ed.cursor_screen_position().unwrap().y, 0);

        // Move down 5 visual rows with `Down` -> viewport scrolls to include row 5.
        for _ in 0..5 {
            ed.handle_key(
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
                30,
                &mut || None,
            );
        }
        let rendered = render_lines(&ed, area, true);
        assert!(
            !rendered[0].starts_with("00________"),
            "expected wrapped line to scroll past row 0, got: {rendered:?}"
        );
        assert!(area.contains(ed.cursor_screen_position().unwrap()));
    }

    #[test]
    fn mouse_wheel_and_scroll_lines_scroll_without_snapping_back() {
        let lines: Vec<String> = (1..=10).map(|i| format!("row_{i:02}")).collect();
        let text = lines.join("\n");
        let ed = editor(&text);
        let area = Rect::new(0, 0, 30, 3);

        // Initial render at bottom (`row_08..row_10`).
        assert_eq!(
            render_lines(&ed, area, true),
            vec!["row_08", "row_09", "row_10"]
        );

        // Scroll up via `scroll_lines(-3)` -> `row_05..row_07`.
        ed.scroll_lines(-3);
        // Simulate `render_query_bar` calling `sync_from_buffer` before `render`
        // (both when `!is_editing` and `is_editing`).
        let (cur_text, cur_pos) = ed.text_and_cursor();
        ed.sync_from_buffer(&cur_text, cur_pos);
        assert_eq!(
            render_lines(&ed, area, false),
            vec!["row_05", "row_06", "row_07"]
        );
        // Cursor is off-screen (`row_10`), so `cursor_screen_position()` is `None`.
        assert!(ed.cursor_screen_position().is_none());

        // Mouse wheel down scrolls back down by 1 visual line (`row_06..row_08`).
        ed.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 5,
                row: 1,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        assert_eq!(
            render_lines(&ed, area, true),
            vec!["row_06", "row_07", "row_08"]
        );

        let (top, total) = ed.scroll_info();
        assert_eq!(top, 5);
        assert_eq!(total, 10);
    }
}
