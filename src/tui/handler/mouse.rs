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

use std::cell::Cell;

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::app::*;

use super::{
    Command,
    navigation::{
        check_trigger_infinite_scroll, clipboard::format_csv_row,
        drilldown::drilldown_drill_into_selected, extract_list_labels, get_selected,
        list::select_current_item, mod_list_selected, trigger_action,
    },
    query::{
        active_query_state_mut, can_open_query_bar, copy_to_clipboard, query_bar_layout,
        sync_action_query_from_results,
    },
};

thread_local! {
    /// Tracks an active drag on the query bar's bottom border: `(start_row, start_extra_rows)`.
    static QUERY_BORDER_DRAG: Cell<Option<(u16, i16)>> = const { Cell::new(None) };
}

pub fn handle_mouse_sync(app: &mut App, mouse: MouseEvent) -> Option<Command> {
    let (term_width, term_height) = crossterm::terminal::size().unwrap_or((80, 24));
    if term_width == 0 || term_height == 0 {
        return None;
    }

    if app.export_modal.is_some() {
        // Keyboard-only modal: don't let clicks fall through to the view behind it.
        return None;
    }
    if app.filter_modal.is_some() {
        return handle_filter_modal_mouse(app, mouse, term_width, term_height);
    }
    if app.column_modal.is_some() {
        return handle_column_modal_mouse(app, mouse, term_width, term_height);
    }
    if app.help_modal.is_some() {
        return handle_help_modal_mouse(app, mouse, term_width, term_height);
    }
    if app.saved_views_modal.is_some() {
        return crate::tui::handler::saved_views_modal::handle_saved_views_modal_mouse(
            app,
            mouse,
            term_width,
            term_height,
        );
    }
    if app.save_view_prompt.is_some() {
        return crate::tui::handler::saved_views_modal::handle_save_view_prompt_mouse(
            app,
            mouse,
            term_width,
            term_height,
        );
    }
    if app.applied_filters_modal.is_some() {
        return crate::tui::handler::applied_filters_modal::handle_applied_filters_modal_mouse(
            app,
            mouse,
            term_width,
            term_height,
        );
    }

    // A finished selection stays painted only until the next mouse gesture;
    // clicking or scrolling moves content out from under it.
    if matches!(
        mouse.kind,
        MouseEventKind::Down(_)
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight
    ) {
        app.mouse_selection_committed = false;
    }

    // The help bar owns clicks and the wheel over it: no pane sees them.
    if super::footer::handle_mouse(app, mouse) {
        return None;
    }

    let bottom_panel_height = app.bottom_panel_height_clamped(term_height);
    let bottom_y = term_height.saturating_sub(bottom_panel_height);
    let is_in_table = matches!(app.screen, Screen::Actions(_));
    // Only the Actions screen has a pane divider; the Connect / Catalog /
    // Schema / Table screens are full width.
    let border_pct = if is_in_table {
        app.actions_panel_pct.clamp(10, 60)
    } else {
        100
    };
    let border_x = ((term_width as u32 * border_pct as u32) / 100) as u16;

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            QUERY_BORDER_DRAG.set(None);
            if let Some((query_x, query_y, query_width, query_height, _inner_w)) =
                query_bar_layout(app, term_width, term_height)
            {
                let query_bottom_row = query_y.saturating_add(query_height).saturating_sub(1);
                let on_query_bottom_border = query_height >= 2
                    && mouse.column > query_x
                    && mouse.column < query_x.saturating_add(query_width)
                    && mouse.row == query_bottom_row;

                if on_query_bottom_border {
                    QUERY_BORDER_DRAG.set(Some((mouse.row, app.query_bar_extra_rows)));
                    app.is_dragging_resizer = false;
                    app.is_dragging_bottom_resizer = false;
                    app.is_dragging_query_select = false;
                    app.is_selecting_text = false;
                    app.mouse_selection_anchor = None;
                    app.mouse_selection_current = None;
                    return None;
                }

                let inside_query_bar = mouse.column >= query_x
                    && mouse.column < query_x.saturating_add(query_width)
                    && mouse.row >= query_y
                    && mouse.row < query_y.saturating_add(query_height);

                if inside_query_bar {
                    if let Screen::Actions(ref s) = app.screen {
                        if !can_open_query_bar(s) {
                            return None;
                        }
                        super::query::begin_query_input(app);
                    }
                    app.set_active_panel(ActivePanel::MainViewer);
                    app.is_dragging_query_select = true;
                    app.is_selecting_text = false;
                    app.mouse_selection_anchor = None;
                    app.mouse_selection_current = None;
                    let editor_area =
                        query_editor_area(query_x, query_y, query_width, query_height);
                    if let Some(state) = active_query_state_mut(app) {
                        state
                            .query_editor
                            .sync_from_buffer(&state.query_buffer, state.query_cursor);
                        state.query_editor.handle_mouse(mouse, editor_area);
                        let (text, cursor) = state.query_editor.text_and_cursor();
                        state.query_buffer = text;
                        state.query_cursor = cursor;
                        state.invalid_query_error = None;
                    }
                    sync_action_query_from_results(app);
                    return None;
                }
            }

            // A new mouse gesture supersedes any keyboard row selection.
            app.line_selection = None;

            if mouse.row == bottom_y {
                app.is_dragging_bottom_resizer = true;
                app.is_dragging_resizer = false;
                app.is_dragging_query_select = false;
                app.is_selecting_text = false;
                app.mouse_selection_anchor = None;
                app.mouse_selection_current = None;
                return None;
            }
            app.is_dragging_bottom_resizer = false;

            app.mouse_selection_anchor = Some((mouse.column, mouse.row));
            app.mouse_selection_current = Some((mouse.column, mouse.row));
            app.is_selecting_text = false;

            let is_on_border = is_in_table
                && mouse.row < bottom_y
                && (mouse.column as i32 - border_x as i32).abs() <= 1;

            if is_on_border {
                app.is_dragging_resizer = true;
            } else {
                app.is_dragging_resizer = false;

                if mouse.column < border_x && mouse.row < bottom_y {
                    if is_in_table {
                        let clicked_row = mouse.row.saturating_sub(1) as usize;
                        let line_counts = crate::tui::screens::actions::item_line_counts(
                            border_x.saturating_sub(2),
                        );
                        let mut acc = 0;
                        let mut clicked_idx = None;
                        for (idx, count) in line_counts.iter().enumerate() {
                            if clicked_row >= acc && clicked_row < acc + count {
                                clicked_idx = Some(idx);
                                break;
                            }
                            acc += count;
                        }
                        if let Some(idx) = clicked_idx {
                            return trigger_action(app, idx);
                        } else {
                            app.set_active_panel(ActivePanel::MenuPane);
                        }
                    } else {
                        app.mode = Mode::Normal;
                        app.set_active_panel(ActivePanel::MainViewer);
                        if let Some(orig_idx) =
                            phase1_hit_test(app, term_width, term_height, mouse.column, mouse.row)
                        {
                            match &mut app.screen {
                                Screen::Catalog(s) => s.selected = orig_idx,
                                Screen::Schema(s) => s.selected = orig_idx,
                                Screen::Table(s) => s.selected = orig_idx,
                                _ => {}
                            }
                        }
                    }
                } else if mouse.column >= border_x && mouse.row < bottom_y {
                    app.mode = Mode::Normal;
                    app.set_active_panel(ActivePanel::MainViewer);

                    if let Some(inner) = results_table_inner_rect(app, term_width, term_height)
                        && let Screen::Actions(ref mut a) = app.screen
                        && let Some(ref mut res) = a.results
                    {
                        let has_h_scrollbar = res.visible_columns().len() > 1;
                        let is_on_h_scrollbar = has_h_scrollbar
                            && mouse.row >= inner.y + inner.height.saturating_sub(1)
                            && mouse.row <= inner.y + inner.height
                            && mouse.column >= inner.x
                            && mouse.column < inner.x + inner.width;

                        if is_on_h_scrollbar {
                            let avail_width = (inner.width as usize).saturating_sub(4).max(1);
                            let max_scroll_h = crate::tui::screens::results::compute_max_scroll_h(
                                res,
                                avail_width,
                            );

                            if mouse.column <= inner.x + 1 {
                                crate::tui::screens::results::scroll_table_horizontal_left(
                                    res,
                                    avail_width,
                                );
                            } else if mouse.column >= inner.x + inner.width.saturating_sub(2) {
                                crate::tui::screens::results::scroll_table_horizontal_right(
                                    res,
                                    avail_width,
                                );
                            } else {
                                let track_start = inner.x + 1;
                                let track_width = (inner.width as usize).saturating_sub(2).max(1);
                                let offset = (mouse.column.saturating_sub(track_start) as usize)
                                    .min(track_width.saturating_sub(1));
                                let target = (offset * (max_scroll_h + 1)) / track_width;
                                crate::tui::screens::results::scroll_table_horizontal_to(
                                    res,
                                    avail_width,
                                    target.min(max_scroll_h),
                                );
                            }
                            app.is_dragging_h_scrollbar = true;
                            app.is_selecting_text = false;
                            app.mouse_selection_anchor = None;
                            app.mouse_selection_current = None;
                        } else if let Some((row_idx, col_idx)) =
                            crate::tui::screens::results::hit_test_cell(
                                res,
                                inner,
                                mouse.column,
                                mouse.row,
                            )
                        {
                            let is_shift = mouse.modifiers.contains(KeyModifiers::SHIFT);
                            if is_shift {
                                if res.visual_mode == VisualMode::None {
                                    res.visual_mode = VisualMode::Block {
                                        anchor_row: res.selected_row,
                                        anchor_col: res.selected_col,
                                    };
                                }
                                res.selected_row = row_idx;
                                res.selected_col = col_idx;
                            } else {
                                res.exit_visual_mode();
                                res.selected_row = row_idx;
                                res.selected_col = col_idx;
                            }
                            res.last_selected_row.set(row_idx);
                            res.last_selected_col.set(col_idx);
                            app.clear_mouse_selection();
                        }
                    } else if let Screen::Actions(ref mut a) = app.screen
                        && let Some(ref mut dd) = a.drilldown
                        && a.results.is_none()
                        && let Some(idx) = drilldown_hit_test(
                            app.actions_panel_pct,
                            &a.query_buffer,
                            matches!(app.mode, Mode::QueryInput),
                            app.query_bar_extra_rows,
                            bottom_panel_height,
                            dd,
                            false,
                            term_width,
                            term_height,
                            mouse.column,
                            mouse.row,
                        )
                    {
                        dd.selected = idx;
                        dd.path_cursors.insert(dd.path.clone(), idx);
                        return crate::tui::handler::navigation::actions::maybe_fetch_selected_partition_count(a);
                    }
                }
            }
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            if app.is_dragging_h_scrollbar {
                if let Some(inner) = results_table_inner_rect(app, term_width, term_height)
                    && let Screen::Actions(ref mut a) = app.screen
                    && let Some(ref mut res) = a.results
                {
                    let all_vis = res.visible_columns();
                    if all_vis.len() > 1 {
                        let avail_width = (inner.width as usize).saturating_sub(4).max(1);
                        let max_scroll_h =
                            crate::tui::screens::results::compute_max_scroll_h(res, avail_width);
                        let track_start = inner.x + 1;
                        let track_width = (inner.width as usize).saturating_sub(2).max(1);
                        let offset = (mouse.column.saturating_sub(track_start) as usize)
                            .min(track_width.saturating_sub(1));
                        let target = (offset * (max_scroll_h + 1)) / track_width;
                        crate::tui::screens::results::scroll_table_horizontal_to(
                            res,
                            avail_width,
                            target.min(max_scroll_h),
                        );
                    }
                }
                return None;
            }
            if app.is_dragging_query_select {
                if let Some((query_x, query_y, query_width, query_height, _inner_w)) =
                    query_bar_layout(app, term_width, term_height)
                {
                    let editor_area =
                        query_editor_area(query_x, query_y, query_width, query_height);
                    if let Some(state) = active_query_state_mut(app) {
                        state.query_editor.handle_mouse(mouse, editor_area);
                        let (text, cursor) = state.query_editor.text_and_cursor();
                        state.query_buffer = text;
                        state.query_cursor = cursor;
                    }
                    sync_action_query_from_results(app);
                }
                return None;
            }
            if let Some(inner) = results_table_inner_rect(app, term_width, term_height)
                && let Screen::Actions(ref mut a) = app.screen
                && let Some(ref mut res) = a.results
                && !app.is_dragging_h_scrollbar
                && !app.is_dragging_resizer
                && !app.is_dragging_bottom_resizer
                && !app.is_dragging_query_select
                && let Some((row_idx, col_idx)) =
                    crate::tui::screens::results::hit_test_cell(res, inner, mouse.column, mouse.row)
            {
                if res.visual_mode == VisualMode::None {
                    res.visual_mode = VisualMode::Block {
                        anchor_row: res.selected_row,
                        anchor_col: res.selected_col,
                    };
                }
                res.selected_row = row_idx;
                res.selected_col = col_idx;
                res.last_selected_row.set(row_idx);
                res.last_selected_col.set(col_idx);
                app.clear_mouse_selection();
                return None;
            }
            if let Some((a_x, a_y)) = app.mouse_selection_anchor
                && (mouse.column != a_x || mouse.row != a_y)
            {
                app.is_selecting_text = true;
                app.mouse_selection_current = Some((mouse.column, mouse.row));
            }
            if let Some((start_row, start_extra)) = QUERY_BORDER_DRAG.get() {
                let delta = mouse.row as i16 - start_row as i16;
                app.set_query_bar_extra_rows(start_extra.saturating_add(delta));
                return None;
            }
            if app.is_dragging_bottom_resizer {
                app.bottom_panel_height = term_height.saturating_sub(mouse.row);
                app.bottom_panel_height = app.bottom_panel_height_clamped(term_height);
                return None;
            }
            if app.is_dragging_resizer {
                let pct = ((mouse.column as u32 * 100) / term_width as u32) as u16;
                if is_in_table {
                    app.actions_panel_pct = pct.clamp(10, 60);
                }
            }
        }
        MouseEventKind::Down(MouseButton::Right) => {
            if let Some(inner) = results_table_inner_rect(app, term_width, term_height)
                && let Screen::Actions(ref mut a) = app.screen
                && let Some(ref mut res) = a.results
                && let Some((row_idx, col_idx)) =
                    crate::tui::screens::results::hit_test_cell(res, inner, mouse.column, mouse.row)
            {
                if res.visual_mode == VisualMode::None {
                    res.selected_row = row_idx;
                    res.selected_col = col_idx;
                }
                crate::tui::handler::navigation::clipboard::copy_results_selection_or_cell(app);
                return None;
            }
        }
        MouseEventKind::Up(MouseButton::Left) => {
            if QUERY_BORDER_DRAG.take().is_some() {
                return None;
            }
            if app.is_dragging_bottom_resizer {
                app.is_dragging_bottom_resizer = false;
                return None;
            }
            let was_dragging_resizer = app.is_dragging_resizer;
            let was_dragging_h_scrollbar = app.is_dragging_h_scrollbar;
            let was_dragging_query = app.is_dragging_query_select;
            let was_selecting_text = app.is_selecting_text;

            app.is_dragging_resizer = false;
            app.is_dragging_h_scrollbar = false;
            if app.is_dragging_query_select {
                app.is_dragging_query_select = false;
                if let Some((query_x, query_y, query_width, query_height, _)) =
                    query_bar_layout(app, term_width, term_height)
                {
                    let editor_area =
                        query_editor_area(query_x, query_y, query_width, query_height);
                    if let Some(state) = active_query_state_mut(app) {
                        state.query_editor.handle_mouse(mouse, editor_area);
                        let (text, cursor) = state.query_editor.text_and_cursor();
                        state.query_buffer = text;
                        state.query_cursor = cursor;
                    }
                    sync_action_query_from_results(app);
                }
                return None;
            }
            if app.is_selecting_text {
                app.is_selecting_text = false;
                if let (Some(anchor), Some(current)) =
                    (app.mouse_selection_anchor, app.mouse_selection_current)
                    && anchor != current
                {
                    let text = extract_selected_text(app, anchor, current);
                    if !text.is_empty() {
                        copy_to_clipboard(&text);
                        // Keep the copied region highlighted after release.
                        app.mouse_selection_committed = true;
                        app.copied_toast =
                            Some((text.chars().take(30).collect(), std::time::Instant::now()));
                    }
                }
                return None;
            }

            if !was_dragging_resizer
                && !was_dragging_h_scrollbar
                && !was_dragging_query
                && !was_selecting_text
            {
                if phase1_hit_test(app, term_width, term_height, mouse.column, mouse.row).is_some()
                {
                    return select_current_item(app);
                }

                let safe_columns = match &app.screen {
                    Screen::Actions(a) => {
                        app.safe_columns_for_table(&a.catalog, &a.schema, &a.table)
                    }
                    _ => Vec::new(),
                };
                if let Screen::Actions(ref mut a) = app.screen
                    && let Some(ref dd) = a.drilldown
                    && a.results.is_none()
                    && drilldown_hit_test(
                        app.actions_panel_pct,
                        &a.query_buffer,
                        matches!(app.mode, Mode::QueryInput),
                        app.query_bar_extra_rows,
                        bottom_panel_height,
                        dd,
                        false,
                        term_width,
                        term_height,
                        mouse.column,
                        mouse.row,
                    )
                    .is_some()
                {
                    return drilldown_drill_into_selected(a, &safe_columns);
                }
            }
        }
        MouseEventKind::ScrollDown => {
            if crate::tui::screens::query_inspector::contains(app, mouse.column, mouse.row) {
                crate::tui::screens::query_inspector::scroll_by(app, 1);
                return None;
            }
            if app.help_modal.is_some() || matches!(app.screen, Screen::Help) {
                if let Some(ref mut m) = app.help_modal {
                    m.scroll = m.scroll.saturating_add(1);
                    app.help_scroll = m.scroll;
                } else {
                    app.help_scroll = app.help_scroll.saturating_add(1);
                }
                return None;
            }
            if handle_query_bar_wheel(app, mouse, term_width, term_height) {
                return None;
            }
            let shift = mouse.modifiers.contains(KeyModifiers::SHIFT);
            let table_rect = results_table_inner_rect(app, term_width, term_height);
            let avail_width = table_rect
                .map(|r| (r.width as usize).saturating_sub(4).max(1))
                .unwrap_or(80);

            let is_horizontal = shift;

            if is_in_table {
                let selected_idx = match &app.screen {
                    Screen::Actions(a) => a.selected,
                    _ => 0,
                };
                let action = ACTIONS.get(selected_idx).map(|(_, _, a)| a);
                if matches!(action, Some(Action::Partitions)) {
                    if is_horizontal {
                        app.partition_scroll_h = (app.partition_scroll_h
                            + crate::tui::handler::navigation::PARTITION_HSCROLL_STEP)
                            .min(app.partition_max_h.get());
                        return None;
                    }
                    let max_lines = app.partition_tree_lines.len().saturating_sub(1);
                    app.partition_scroll = (app.partition_scroll + 3).min(max_lines);
                } else if matches!(action, Some(Action::Schema)) {
                    let max_cols = app.vertical_schema_cols.len().saturating_sub(1);
                    app.schema_scroll = (app.schema_scroll + 3).min(max_cols);
                } else if let Screen::Actions(ref mut a) = app.screen
                    && let Some(ref mut dd) = a.drilldown
                    && a.results.is_none()
                {
                    let depth = dd.depth();
                    if let Some(items) = dd.levels_cache.get(depth)
                        && !items.is_empty()
                    {
                        dd.selected = (dd.selected + 3).min(items.len().saturating_sub(1));
                    }
                    return crate::tui::handler::navigation::actions::maybe_fetch_selected_partition_count(a);
                } else if let Screen::Actions(ref mut a) = app.screen
                    && let Some(ref mut res) = a.results
                {
                    if is_horizontal {
                        crate::tui::screens::results::scroll_table_horizontal_right(
                            res,
                            avail_width,
                        );
                    } else if res.scroll_within_row(3) {
                        return None;
                    } else if !res.rows.is_empty() {
                        let delta = 3;
                        let new_scroll_v =
                            (res.scroll_v.get() + delta).min(res.rows.len().saturating_sub(1));
                        res.scroll_v.set(new_scroll_v);
                        if res.selected_row < new_scroll_v {
                            res.selected_row = new_scroll_v;
                            res.last_selected_row.set(new_scroll_v);
                        }
                        return check_trigger_infinite_scroll(app);
                    }
                }
            } else if let Some(items) = extract_list_labels(app)
                && !items.is_empty()
                && let Some(s) = get_selected(&app.screen)
            {
                mod_list_selected(&mut app.screen, (s + 1).min(items.len().saturating_sub(1)));
            }
        }
        MouseEventKind::ScrollUp => {
            if crate::tui::screens::query_inspector::contains(app, mouse.column, mouse.row) {
                crate::tui::screens::query_inspector::scroll_by(app, -1);
                return None;
            }
            if app.help_modal.is_some() || matches!(app.screen, Screen::Help) {
                if let Some(ref mut m) = app.help_modal {
                    m.scroll = m.scroll.saturating_sub(1);
                    app.help_scroll = m.scroll;
                } else {
                    app.help_scroll = app.help_scroll.saturating_sub(1);
                }
                return None;
            }
            if handle_query_bar_wheel(app, mouse, term_width, term_height) {
                return None;
            }
            let shift = mouse.modifiers.contains(KeyModifiers::SHIFT);
            let table_rect = results_table_inner_rect(app, term_width, term_height);
            let view_rows = table_rect
                .map(|r| (r.height as usize).saturating_sub(3).max(1))
                .unwrap_or(15);
            let avail_width = table_rect
                .map(|r| (r.width as usize).saturating_sub(4).max(1))
                .unwrap_or(80);

            let is_horizontal = shift;

            if is_in_table {
                let selected_idx = match &app.screen {
                    Screen::Actions(a) => a.selected,
                    _ => 0,
                };
                let action = ACTIONS.get(selected_idx).map(|(_, _, a)| a);
                if matches!(action, Some(Action::Partitions)) {
                    if is_horizontal {
                        app.partition_scroll_h = app
                            .partition_scroll_h
                            .min(app.partition_max_h.get())
                            .saturating_sub(
                                crate::tui::handler::navigation::PARTITION_HSCROLL_STEP,
                            );
                        return None;
                    }
                    app.partition_scroll = app.partition_scroll.saturating_sub(3);
                } else if matches!(action, Some(Action::Schema)) {
                    app.schema_scroll = app.schema_scroll.saturating_sub(3);
                } else if let Screen::Actions(ref mut a) = app.screen
                    && let Some(ref mut dd) = a.drilldown
                    && a.results.is_none()
                {
                    dd.selected = dd.selected.saturating_sub(3);
                    return crate::tui::handler::navigation::actions::maybe_fetch_selected_partition_count(a);
                } else if let Screen::Actions(ref mut a) = app.screen
                    && let Some(ref mut res) = a.results
                {
                    if is_horizontal {
                        crate::tui::screens::results::scroll_table_horizontal_left(
                            res,
                            avail_width,
                        );
                    } else if res.scroll_within_row(-3) {
                        return None;
                    } else {
                        let delta = 3;
                        let new_scroll_v = res.scroll_v.get().saturating_sub(delta);
                        res.scroll_v.set(new_scroll_v);
                        let max_visible_row = new_scroll_v + view_rows.saturating_sub(1);
                        if res.selected_row > max_visible_row {
                            res.selected_row =
                                max_visible_row.min(res.rows.len().saturating_sub(1));
                            res.last_selected_row.set(res.selected_row);
                        }
                    }
                }
            } else if let Some(s) = get_selected(&app.screen) {
                mod_list_selected(&mut app.screen, s.saturating_sub(1));
            }
        }
        MouseEventKind::ScrollRight => {
            if let Screen::Actions(a) = &app.screen
                && matches!(
                    ACTIONS.get(a.selected).map(|(_, _, act)| act),
                    Some(Action::Partitions)
                )
            {
                app.partition_scroll_h = (app.partition_scroll_h
                    + crate::tui::handler::navigation::PARTITION_HSCROLL_STEP)
                    .min(app.partition_max_h.get());
                return None;
            }
            let avail_width = results_table_inner_rect(app, term_width, term_height)
                .map(|r| (r.width as usize).saturating_sub(4).max(1))
                .unwrap_or(80);
            if is_in_table
                && let Screen::Actions(ref mut a) = app.screen
                && let Some(ref mut res) = a.results
            {
                crate::tui::screens::results::scroll_table_horizontal_right(res, avail_width);
            }
        }
        MouseEventKind::ScrollLeft => {
            if let Screen::Actions(a) = &app.screen
                && matches!(
                    ACTIONS.get(a.selected).map(|(_, _, act)| act),
                    Some(Action::Partitions)
                )
            {
                app.partition_scroll_h = app
                    .partition_scroll_h
                    .min(app.partition_max_h.get())
                    .saturating_sub(crate::tui::handler::navigation::PARTITION_HSCROLL_STEP);
                return None;
            }
            let avail_width = results_table_inner_rect(app, term_width, term_height)
                .map(|r| (r.width as usize).saturating_sub(4).max(1))
                .unwrap_or(80);
            if is_in_table
                && let Screen::Actions(ref mut a) = app.screen
                && let Some(ref mut res) = a.results
            {
                crate::tui::screens::results::scroll_table_horizontal_left(res, avail_width);
            }
        }
        _ => {}
    }
    None
}

fn handle_query_bar_wheel(
    app: &mut App,
    mouse: MouseEvent,
    term_width: u16,
    term_height: u16,
) -> bool {
    let Some((query_x, query_y, query_width, query_height, _inner_w)) =
        query_bar_layout(app, term_width, term_height)
    else {
        return false;
    };
    let inside_query_bar = mouse.column >= query_x
        && mouse.column < query_x.saturating_add(query_width)
        && mouse.row >= query_y
        && mouse.row < query_y.saturating_add(query_height);
    if !inside_query_bar {
        return false;
    }
    if let Screen::Actions(ref mut s) = app.screen
        && can_open_query_bar(s)
        && let Some(ref mut res) = s.results
    {
        let editor_area = query_editor_area(query_x, query_y, query_width, query_height);
        res.query_editor
            .sync_from_buffer(&res.query_buffer, res.query_cursor);
        res.query_editor.handle_mouse(mouse, editor_area);
    }
    true
}

fn query_editor_area(query_x: u16, query_y: u16, query_width: u16, query_height: u16) -> Rect {
    let prompt_w = crate::tui::draw::QUERY_PROMPT_WIDTH as u16;
    Rect {
        x: query_x.saturating_add(1).saturating_add(prompt_w),
        y: query_y.saturating_add(1),
        width: query_width.saturating_sub(2 + prompt_w),
        height: query_height.saturating_sub(2),
    }
}

pub(crate) fn phase1_list_inner_rect(app: &App, term_width: u16, term_height: u16) -> Option<Rect> {
    let is_phase1 = matches!(
        app.screen,
        Screen::Catalog(_) | Screen::Schema(_) | Screen::Table(_)
    );
    if !is_phase1 {
        return None;
    }
    let bottom_panel_height = app.bottom_panel_height_clamped(term_height);
    let bottom_y = term_height.saturating_sub(bottom_panel_height);
    let list_width = term_width;
    let inner_w = list_width.saturating_sub(2).max(1) as usize;
    let search_active = matches!(app.mode, Mode::Search) && !matches!(app.screen, Screen::Help);
    let search_height =
        crate::tui::draw::search_bar_height(&app.search_query, inner_w, search_active);
    let list_y = search_height + 3;
    if bottom_y <= list_y + 2 {
        return None;
    }
    let list_h = bottom_y - list_y;
    Some(Rect {
        x: 1,
        y: list_y + 1,
        width: list_width.saturating_sub(2),
        height: list_h.saturating_sub(2),
    })
}

pub(crate) fn phase1_hit_test(
    app: &App,
    term_width: u16,
    term_height: u16,
    col: u16,
    row: u16,
) -> Option<usize> {
    let inner = phase1_list_inner_rect(app, term_width, term_height)?;
    if col < inner.x
        || col >= inner.x + inner.width
        || row < inner.y
        || row >= inner.y + inner.height
    {
        return None;
    }
    let (items, current_selected) = match &app.screen {
        Screen::Catalog(s) => (&s.items, s.selected),
        Screen::Schema(s) => (&s.items, s.selected),
        Screen::Table(s) => (&s.items, s.selected),
        _ => return None,
    };
    let filtered: Vec<(usize, &String)> = items
        .iter()
        .enumerate()
        .filter(|(_, name)| {
            app.search_query.is_empty()
                || name
                    .to_lowercase()
                    .contains(&app.search_query.to_lowercase())
        })
        .collect();
    if filtered.is_empty() {
        return None;
    }
    let clamped_selected = current_selected.min(filtered.len().saturating_sub(1));
    let offset = if clamped_selected >= inner.height as usize {
        clamped_selected + 1 - inner.height as usize
    } else {
        0
    };
    let display_idx = offset + (row - inner.y) as usize;
    if display_idx < filtered.len() {
        Some(filtered[display_idx].0)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn drilldown_list_inner_rect(
    actions_panel_pct: u16,
    query_buffer: &str,
    query_active: bool,
    query_bar_extra_rows: i16,
    bottom_panel_height: u16,
    dd: &DrillDownState,
    has_results: bool,
    term_width: u16,
    term_height: u16,
) -> Option<Rect> {
    if has_results {
        return None;
    }
    let bottom_y = term_height.saturating_sub(bottom_panel_height);
    let menu_pct = actions_panel_pct.clamp(10, 60);
    let menu_width = ((term_width as u32 * menu_pct as u32) / 100) as u16;
    let preview_x = menu_width;
    let preview_width = term_width.saturating_sub(menu_width);
    let inner_w = preview_width.saturating_sub(2).max(1) as usize;

    let query_height = crate::tui::draw::query_bar_height_with_extra(
        query_buffer,
        inner_w,
        query_active,
        query_bar_extra_rows,
    );

    let preview_pane_y = query_height + 3;
    if bottom_y <= preview_pane_y + 2 {
        return None;
    }
    let preview_pane_height = bottom_y - preview_pane_y;

    let inner_x = preview_x + 1;
    let inner_w_area = preview_width.saturating_sub(2);
    let inner_y = preview_pane_y + 1;
    let inner_h = preview_pane_height.saturating_sub(2);

    let (content_y, content_h) = if inner_h >= 4 {
        (inner_y + 1, inner_h.saturating_sub(1))
    } else {
        (inner_y, inner_h)
    };

    let (list_y, list_h) = if dd.truncated && content_h > 1 {
        (content_y + 1, content_h.saturating_sub(1))
    } else {
        (content_y, content_h)
    };

    Some(Rect {
        x: inner_x,
        y: list_y,
        width: inner_w_area,
        height: list_h,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn drilldown_hit_test(
    actions_panel_pct: u16,
    query_buffer: &str,
    query_active: bool,
    query_bar_extra_rows: i16,
    bottom_panel_height: u16,
    dd: &DrillDownState,
    has_results: bool,
    term_width: u16,
    term_height: u16,
    col: u16,
    row: u16,
) -> Option<usize> {
    let inner = drilldown_list_inner_rect(
        actions_panel_pct,
        query_buffer,
        query_active,
        query_bar_extra_rows,
        bottom_panel_height,
        dd,
        has_results,
        term_width,
        term_height,
    )?;
    if col < inner.x
        || col >= inner.x + inner.width
        || row < inner.y
        || row >= inner.y + inner.height
    {
        return None;
    }
    let depth = dd.depth();
    let values = dd.levels_cache.get(depth)?;
    if values.is_empty() {
        return None;
    }
    let clamped_selected = dd.selected.min(values.len().saturating_sub(1));
    let offset = if clamped_selected >= inner.height as usize {
        clamped_selected + 1 - inner.height as usize
    } else {
        0
    };
    let display_idx = offset + (row - inner.y) as usize;
    if display_idx < values.len() {
        Some(display_idx)
    } else {
        None
    }
}

pub fn results_table_inner_rect(app: &App, term_width: u16, term_height: u16) -> Option<Rect> {
    let bottom_panel_height = app.bottom_panel_height_clamped(term_height);
    let bottom_y = term_height.saturating_sub(bottom_panel_height);
    if bottom_y == 0 {
        return None;
    }
    let Screen::Actions(a) = &app.screen else {
        return None;
    };
    a.results.as_ref()?;

    let menu_pct = app.actions_panel_pct.clamp(10, 60);
    let border_x = ((term_width as u32 * menu_pct as u32) / 100) as u16;
    let preview_width = term_width.saturating_sub(border_x);
    let inner_w = preview_width.saturating_sub(2).max(1) as usize;

    let query_buf = a
        .results
        .as_ref()
        .map(|r| r.query_buffer.as_str())
        .unwrap_or(a.query_buffer.as_str());
    let query_height = crate::tui::draw::query_bar_height_with_extra(
        query_buf,
        inner_w,
        matches!(app.mode, Mode::QueryInput),
        app.query_bar_extra_rows,
    );

    let top_offset = query_height + 3;
    if top_offset >= bottom_y {
        return None;
    }

    let preview_height = bottom_y.saturating_sub(top_offset);
    if preview_width < 2 || preview_height < 2 {
        return None;
    }

    Some(Rect {
        x: border_x + 1,
        y: top_offset + 1,
        width: preview_width.saturating_sub(2),
        height: preview_height.saturating_sub(2),
    })
}

/// Text under a mouse selection. Views with a dedicated extractor (lists,
/// results grid, schema…) yield structured text such as proper CSV; for
/// everything else (partition counts, DDL, banners, modals) it falls back
/// to whatever is on screen in the selected rectangle.
pub fn extract_selected_text(app: &App, anchor: (u16, u16), current: (u16, u16)) -> String {
    let text = extract_structured_text(app, anchor, current);
    if text.is_empty() {
        crate::tui::handler::screen_text::extract(&app.last_frame, anchor, current)
    } else {
        text
    }
}

/// True when the selection has no dedicated extractor, i.e. its text comes
/// from the rendered screen and needs a frame-level highlight.
pub fn selection_uses_screen_text(app: &App, anchor: (u16, u16), current: (u16, u16)) -> bool {
    extract_structured_text(app, anchor, current).is_empty()
}

fn extract_structured_text(app: &App, anchor: (u16, u16), current: (u16, u16)) -> String {
    let (term_width, term_height) = crossterm::terminal::size().unwrap_or((80, 24));
    if term_width == 0 || term_height == 0 {
        return String::new();
    }

    let bottom_panel_height = app.bottom_panel_height_clamped(term_height);
    let bottom_y = term_height.saturating_sub(bottom_panel_height);

    let start_row = anchor.1.min(current.1);
    let end_row = anchor.1.max(current.1);
    let min_col = anchor.0.min(current.0);
    let max_col = anchor.0.max(current.0);

    // 1. Selection in Bottom Query Inspector Pane
    if anchor.1 >= bottom_y || current.1 >= bottom_y {
        let inner_y = bottom_y + 1;
        let last_row = term_height.saturating_sub(2);
        let from = start_row.max(inner_y);
        let to = end_row.min(last_row);
        if from > to {
            return String::new();
        }
        return crate::tui::screens::query_inspector::selected_text(
            app,
            crate::tui::screens::query_inspector::wrap_width(term_width.saturating_sub(2)),
            (from - inner_y) as usize,
            (to - inner_y) as usize,
        );
    }

    let is_in_table = matches!(app.screen, Screen::Actions(_));

    if !is_in_table {
        // Phase 1 screens: Catalog, Schema, Table
        let border_x = term_width;

        let inner_w = border_x.saturating_sub(2).max(1) as usize;
        let search_active = matches!(app.mode, Mode::Search) && !matches!(app.screen, Screen::Help);
        let search_height =
            crate::tui::draw::search_bar_height(&app.search_query, inner_w, search_active);

        if min_col < border_x {
            let inner_y = search_height + 3 + 1;
            match &app.screen {
                Screen::Catalog(s) => {
                    let mut lines = Vec::new();
                    for r in start_row..=end_row {
                        if r >= inner_y {
                            let idx = (r - inner_y) as usize;
                            if idx < s.items.len() {
                                lines.push(s.items[idx].trim().to_string());
                            }
                        }
                    }
                    return lines.join("\n");
                }
                Screen::Schema(s) => {
                    let mut lines = Vec::new();
                    for r in start_row..=end_row {
                        if r >= inner_y {
                            let idx = (r - inner_y) as usize;
                            if idx < s.items.len() {
                                lines.push(s.items[idx].trim().to_string());
                            }
                        }
                    }
                    return lines.join("\n");
                }
                Screen::Table(s) => {
                    let mut lines = Vec::new();
                    for r in start_row..=end_row {
                        if r >= inner_y {
                            let idx = (r - inner_y) as usize;
                            if idx < s.items.len() {
                                lines.push(s.items[idx].trim().to_string());
                            }
                        }
                    }
                    return lines.join("\n");
                }
                _ => {}
            }
        }
    } else if let Screen::Actions(state) = &app.screen {
        // Phase 2 screen: Screen::Actions
        let menu_pct = app.actions_panel_pct.clamp(10, 60);
        let border_x = ((term_width as u32 * menu_pct as u32) / 100) as u16;

        let preview_w = term_width.saturating_sub(border_x);
        let inner_w = preview_w.saturating_sub(2).max(1) as usize;

        let query_active = matches!(app.mode, Mode::QueryInput);
        let query_buf = state
            .results
            .as_ref()
            .map(|r| r.query_buffer.as_str())
            .unwrap_or(state.query_buffer.as_str());
        let query_height = crate::tui::draw::query_bar_height_with_extra(
            query_buf,
            inner_w,
            query_active,
            app.query_bar_extra_rows,
        );

        // Left Menu Pane (Actions list)
        if max_col < border_x || (app.active_panel == ActivePanel::MenuPane && min_col < border_x) {
            let inner_y = 1;
            let mut lines = Vec::new();
            for r in start_row..=end_row {
                if r >= inner_y {
                    let idx = (r - inner_y) as usize;
                    if idx < ACTIONS.len() {
                        lines.push(ACTIONS[idx].1.to_string());
                    }
                }
            }
            if !lines.is_empty() {
                return lines.join("\n");
            }
        }

        // Right Main Viewer Pane
        let preview_inner_y = query_height + 3 + 1;

        if matches!(
            ACTIONS.get(state.selected).map(|(_, _, a)| a),
            Some(crate::app::Action::Partitions)
        ) {
            // Action::Partitions
            let mut lines = Vec::new();
            for r in start_row..=end_row {
                if r >= preview_inner_y {
                    let idx = (r - preview_inner_y) as usize + app.partition_scroll;
                    if idx < app.partition_tree_lines.len() {
                        lines.push(app.partition_tree_lines[idx].clone());
                    }
                }
            }
            return lines.join("\n");
        } else if matches!(
            ACTIONS.get(state.selected).map(|(_, _, a)| a),
            Some(crate::app::Action::Schema)
        ) {
            // Action::Schema
            let mut lines = Vec::new();
            for r in start_row..=end_row {
                if r >= preview_inner_y + 2 {
                    let idx = (r - (preview_inner_y + 2)) as usize + app.schema_scroll;
                    if idx < app.vertical_schema_cols.len() {
                        let col = &app.vertical_schema_cols[idx];
                        lines.push(format_csv_row([
                            col.name.as_str(),
                            col.data_type.as_str(),
                            col.is_nullable.as_str(),
                            col.key_meta.as_str(),
                            col.description.as_str(),
                        ]));
                    }
                }
            }
            return lines.join("\n");
        } else if let Some(ref res) = state.results {
            // Results table view
            let mut lines = Vec::new();
            if let Some(inner) = results_table_inner_rect(app, term_width, term_height)
                // A drag that stays above the table (query bar, Dataset
                // Records box) is plain screen text, not a grid selection.
                && end_row >= inner.y
            {
                let available_width = inner.width.saturating_sub(4) as usize;
                let (visible_cols, col_width_sizes, _) =
                    crate::tui::screens::results::visible_columns_layout(res, available_width);

                let mut sel_cols = Vec::new();
                let mut cur_col_x = inner.x;
                for (v_idx, (orig_col_idx, _)) in visible_cols.iter().enumerate() {
                    let w = col_width_sizes.get(v_idx).copied().unwrap_or(15) as u16;
                    let next_x = cur_col_x + w + 2;
                    if cur_col_x <= max_col && next_x > min_col {
                        sel_cols.push(*orig_col_idx);
                    }
                    cur_col_x = next_x;
                }
                if sel_cols.is_empty() && !visible_cols.is_empty() {
                    sel_cols = visible_cols.iter().map(|(orig_idx, _)| *orig_idx).collect();
                }

                let height_ctx = crate::tui::screens::results::RowHeightContext::new(
                    res,
                    &visible_cols,
                    &col_width_sizes,
                );

                let has_h_scrollbar = res.columns.len() > 1;
                let table_reserved_rows = if has_h_scrollbar { 3 } else { 2 };
                let viewport_lines = (inner.height as usize)
                    .saturating_sub(table_reserved_rows)
                    .max(1);

                let effective_scroll_v = crate::tui::screens::results::calculate_effective_scroll_v(
                    res.scroll_v.get(),
                    res.selected_row,
                    res.last_selected_row.get(),
                    viewport_lines,
                    res.rows.len(),
                    |r| height_ctx.height_of(r),
                );
                // Same rule as the renderer: a row taller than the viewport
                // starts at the top and is read by scrolling inside it.
                let selected_height = if res.selected_row < res.rows.len() {
                    height_ctx.height_of(res.selected_row) as usize
                } else {
                    0
                };
                let effective_scroll_v = if selected_height > viewport_lines {
                    res.selected_row
                } else {
                    effective_scroll_v
                };

                // The header always travels with copied cells, wherever the drag started.
                let header = format_csv_row(
                    sel_cols
                        .iter()
                        .map(|&i| res.columns.get(i).map(|s| s.as_str()).unwrap_or("")),
                );
                lines.push(header);

                let mut cur_y = inner.y + 2;
                for (row_idx, row) in res.rows.iter().enumerate().skip(effective_scroll_v) {
                    let mut h = height_ctx.height_of(row_idx);
                    if row_idx == res.selected_row {
                        h = h.saturating_sub(res.row_line_offset.get() as u16).max(1);
                    }
                    if cur_y <= end_row && cur_y + h > start_row {
                        let row_line = format_csv_row(
                            sel_cols
                                .iter()
                                .map(|&i| row.get(i).map(|s| s.as_str()).unwrap_or("")),
                        );
                        lines.push(row_line);
                    }
                    cur_y += h;
                    if cur_y >= inner.y + inner.height {
                        break;
                    }
                }
                return lines.join("\n");
            }
        }
    }

    String::new()
}

fn handle_filter_modal_mouse(
    app: &mut App,
    mouse: MouseEvent,
    term_width: u16,
    term_height: u16,
) -> Option<Command> {
    let _ = app.filter_modal.as_ref()?;
    let popup_area =
        crate::tui::screens::modal::modal_medium(Rect::new(0, 0, term_width, term_height));

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if mouse.column < popup_area.x
                || mouse.column >= popup_area.x + popup_area.width
                || mouse.row < popup_area.y
                || mouse.row >= popup_area.y + popup_area.height
            {
                // Click outside modal dismisses it cleanly
                app.filter_modal = None;
                app.mode = Mode::Normal;
                return None;
            }

            // Click inside modal: guarantee mode remains FilterModal
            app.mode = Mode::FilterModal;
            let rel_x = mouse.column.saturating_sub(popup_area.x);
            let rel_y = mouse.row.saturating_sub(popup_area.y);

            let modal = app.filter_modal.as_mut()?;
            // Tab row: row 1
            if rel_y == 1 {
                if rel_x < popup_area.width / 2 {
                    modal.mode = FilterMode::Values;
                } else if modal.is_numeric_col {
                    modal.mode = FilterMode::Numeric;
                } else {
                    modal.mode = FilterMode::Text;
                }
                return None;
            }

            // Footer row: apply or cancel
            if rel_y >= popup_area.height.saturating_sub(2) {
                if rel_x < 15 {
                    return crate::tui::handler::filter_modal::apply_filter_modal(app);
                } else if rel_x >= popup_area.width.saturating_sub(15) {
                    app.filter_modal = None;
                    app.mode = Mode::Normal;
                    return None;
                }
            }

            if modal.mode == FilterMode::Numeric {
                // Operator row is at rel_y == 3
                if rel_y == 3 {
                    let ops = NumericOp::ALL;
                    if (12..18).contains(&rel_x) {
                        modal.numeric_op = ops[0];
                    } else if (18..26).contains(&rel_x) {
                        modal.numeric_op = ops[1];
                    } else if (26..34).contains(&rel_x) {
                        modal.numeric_op = ops[2];
                    } else if (34..42).contains(&rel_x) {
                        modal.numeric_op = ops[3];
                    } else if (42..50).contains(&rel_x) {
                        modal.numeric_op = ops[4];
                    }
                    modal.numeric_focus = NumericFocus::Value;
                } else if (4..=6).contains(&rel_y) {
                    modal.numeric_focus = NumericFocus::Value;
                }
            } else if modal.mode == FilterMode::Text {
                if rel_y == 3 {
                    let ops = crate::app::TextOp::ALL;
                    if (12..19).contains(&rel_x) {
                        modal.text_op = ops[0];
                    } else if (19..27).contains(&rel_x) {
                        modal.text_op = ops[1];
                    } else if (27..35).contains(&rel_x) {
                        modal.text_op = ops[2];
                    } else if (35..43).contains(&rel_x) {
                        modal.text_op = ops[3];
                    }
                    modal.numeric_focus = NumericFocus::Value;
                } else if (4..=6).contains(&rel_y) {
                    modal.numeric_focus = NumericFocus::Value;
                }
            } else if modal.mode == FilterMode::Values {
                let search_box_y = 2;
                if rel_y >= search_box_y && rel_y <= search_box_y + 2 {
                    modal.is_searching = true;
                } else {
                    let list_start_y = search_box_y + 3;
                    if rel_y >= list_start_y && rel_y < popup_area.height.saturating_sub(2) {
                        let item_offset = (rel_y - list_start_y) as usize;
                        let matched = modal.filtered_indices();
                        let target_idx = modal.scroll + item_offset;
                        if target_idx < matched.len() {
                            modal.cursor = target_idx;
                            let orig_idx = matched[target_idx];
                            if let Some(val) = modal.values.get(orig_idx).cloned() {
                                if modal.selected_values.contains(&val) {
                                    modal.selected_values.remove(&val);
                                } else {
                                    modal.selected_values.insert(val);
                                }
                            }
                        }
                    }
                }
            }
            None
        }
        MouseEventKind::ScrollUp => {
            if let Some(ref mut m) = app.filter_modal
                && m.mode == FilterMode::Values
            {
                m.cursor = m.cursor.saturating_sub(1);
                if m.cursor < m.scroll {
                    m.scroll = m.cursor;
                }
            }
            None
        }
        MouseEventKind::ScrollDown => {
            if let Some(ref mut m) = app.filter_modal
                && m.mode == FilterMode::Values
            {
                let matched_len = m.filtered_indices().len();
                if matched_len > 0 {
                    m.cursor = (m.cursor + 1).min(matched_len - 1);
                    m.scroll =
                        crate::app::scroll_into_view(m.cursor, m.scroll, m.visible_rows.get());
                }
            }
            None
        }
        _ => None,
    }
}

fn handle_column_modal_mouse(
    app: &mut App,
    mouse: MouseEvent,
    term_width: u16,
    term_height: u16,
) -> Option<Command> {
    let _ = app.column_modal.as_ref()?;
    let popup_area =
        crate::tui::screens::modal::modal_medium(Rect::new(0, 0, term_width, term_height));
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if mouse.column < popup_area.x
                || mouse.column >= popup_area.x + popup_area.width
                || mouse.row < popup_area.y
                || mouse.row >= popup_area.y + popup_area.height
            {
                app.column_modal = None;
                app.mode = Mode::Normal;
                return None;
            }
            app.mode = Mode::ColumnModal;
            let _rel_x = mouse.column.saturating_sub(popup_area.x);
            let rel_y = mouse.row.saturating_sub(popup_area.y);
            let modal = app.column_modal.as_mut()?;

            // Check if clicking in search box area (rel_y 1..=3)
            if (1..=3).contains(&rel_y) {
                modal.is_searching = true;
                return None;
            }

            // List area starts at rel_y 4
            let list_start_y = 4;
            let list_end_y = popup_area.height.saturating_sub(2);
            if rel_y >= list_start_y && rel_y < list_end_y {
                let item_offset = (rel_y - list_start_y) as usize;
                let matched = modal.filtered_indices();
                let target_idx = modal.scroll + item_offset;
                if target_idx < matched.len() {
                    modal.cursor = target_idx;
                    let orig_idx = matched[target_idx];
                    if !modal.tree_nodes.is_empty() {
                        let prev_selected = modal.selected_columns.clone();
                        crate::trino::flatten::toggle_tree_node_selection(
                            &mut modal.selected_columns,
                            &modal.tree_nodes,
                            orig_idx,
                        );
                        if modal.selected_columns.is_empty() {
                            modal.selected_columns = prev_selected;
                        }
                    } else if let Some(col) = modal.columns.get(orig_idx).cloned() {
                        if modal.selected_columns.contains(&col) {
                            if modal.selected_columns.len() > 1 {
                                modal.selected_columns.remove(&col);
                            }
                        } else {
                            modal.selected_columns.insert(col);
                        }
                    }
                }
            }
            None
        }
        MouseEventKind::ScrollUp => {
            if let Some(ref mut m) = app.column_modal {
                m.cursor = m.cursor.saturating_sub(2);
                if m.cursor < m.scroll {
                    m.scroll = m.cursor;
                }
            }
            None
        }
        MouseEventKind::ScrollDown => {
            if let Some(ref mut m) = app.column_modal {
                let matched_len = m.filtered_indices().len();
                if matched_len > 0 {
                    m.cursor = (m.cursor + 2).min(matched_len - 1);
                    m.scroll =
                        crate::app::scroll_into_view(m.cursor, m.scroll, m.visible_rows.get());
                }
            }
            None
        }
        _ => None,
    }
}

fn handle_help_modal_mouse(
    app: &mut App,
    mouse: MouseEvent,
    term_width: u16,
    term_height: u16,
) -> Option<Command> {
    let _ = app.help_modal.as_ref()?;
    let popup_area =
        crate::tui::screens::modal::modal_large(Rect::new(0, 0, term_width, term_height));

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if mouse.column < popup_area.x
                || mouse.column >= popup_area.x + popup_area.width
                || mouse.row < popup_area.y
                || mouse.row >= popup_area.y + popup_area.height
            {
                crate::tui::handler::help_modal::close_help_modal(app);
            }
            None
        }
        MouseEventKind::ScrollUp => {
            if let Some(ref mut m) = app.help_modal {
                m.scroll = m.scroll.saturating_sub(3);
                app.help_scroll = m.scroll;
            }
            None
        }
        MouseEventKind::ScrollDown => {
            if let Some(ref mut m) = app.help_modal {
                let total_lines = crate::tui::screens::help::wrapped_help_lines(
                    &m.search_query,
                    ratatui::layout::Rect::new(0, 0, term_width, term_height),
                )
                .len();
                let content_h = (popup_area.height.saturating_sub(6) as usize).max(1);
                let max_scroll = total_lines.saturating_sub(content_h);
                m.scroll = (m.scroll + 3).min(max_scroll);
                app.help_scroll = m.scroll;
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConnectionConfig;

    fn sample_app() -> App {
        App::new(
            ConnectionConfig {
                url: "http://localhost:8080".to_string(),
                user: "admin".to_string(),
                password: "".to_string(),
                query_cache_limit: crate::config::DEFAULT_QUERY_CACHE_LIMIT,
            },
            false,
        )
    }

    #[test]
    fn test_extract_selected_text_catalog_screen() {
        let mut app = sample_app();
        app.clear_mouse_selection();
        app.screen = Screen::Catalog(CatalogState {
            items: vec![
                "iceberg".to_string(),
                "tpch".to_string(),
                "system".to_string(),
            ],
            selected: 0,
        });

        let text = extract_selected_text(&app, (5, 7), (5, 8));
        assert_eq!(text, "iceberg\ntpch");
    }

    #[test]
    fn test_extract_selected_text_query_inspector() {
        let mut app = sample_app();
        let term_height = crossterm::terminal::size().unwrap_or((80, 24)).1;
        let bottom_panel_height = app.bottom_panel_height_clamped(term_height);
        let bottom_y = term_height.saturating_sub(bottom_panel_height);

        app.add_query_log("SELECT 1".to_string());
        app.add_query_log("SELECT 2".to_string());

        let text = extract_selected_text(&app, (10, bottom_y + 1), (10, bottom_y + 1));
        assert_eq!(text, "SELECT 2");
    }

    #[test]
    fn the_wheel_over_executed_queries_scrolls_it_and_nothing_else() {
        use ratatui::{Terminal, backend::TestBackend, layout::Rect};
        let mut app = sample_app();
        for i in 0..40 {
            let id = app.add_query_log(format!("SELECT {i}"));
            app.complete_query_log_success(id, 5, 1);
        }
        let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
        term.draw(|f| {
            crate::tui::screens::query_inspector::render(f, Rect::new(0, 17, 100, 7), &app)
        })
        .unwrap();
        let selected_before = get_selected(&app.screen);
        let wheel = |kind, row| MouseEvent {
            kind,
            column: 10,
            row,
            modifiers: KeyModifiers::NONE,
        };

        handle_mouse_sync(&mut app, wheel(MouseEventKind::ScrollDown, 20));
        handle_mouse_sync(&mut app, wheel(MouseEventKind::ScrollDown, 20));
        assert_eq!(app.query_inspector_scroll, 2);
        handle_mouse_sync(&mut app, wheel(MouseEventKind::ScrollUp, 20));
        assert_eq!(app.query_inspector_scroll, 1);
        assert_eq!(get_selected(&app.screen), selected_before, "list untouched");

        // above the pane the wheel keeps doing what it did
        handle_mouse_sync(&mut app, wheel(MouseEventKind::ScrollDown, 5));
        assert_eq!(app.query_inspector_scroll, 1);
    }

    #[test]
    fn test_extract_selected_text_actions_results() {
        let mut app = sample_app();
        let res_state = ResultsState {
            query_buffer: "SELECT * FROM orders".to_string(),
            query_cursor: 20,
            columns: vec!["id".to_string(), "status".to_string()],
            rows: vec![
                vec!["1".to_string(), "OK".to_string()],
                vec!["2".to_string(), "PENDING".to_string()],
            ],
            scroll_v: std::cell::Cell::new(0),
            scroll_h: std::cell::Cell::new(0),
            loading: false,
            error: None,
            is_paginated: true,
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            offset: 0,
            page_size: 100,
            is_fetching_next_page: false,
            has_more_rows: false,
            invalid_query_error: None,
            filters: Vec::new(),
            total_count: None,
            total_count_loading: false,
            table_count: None,
            ..Default::default()
        };

        app.clear_mouse_selection();
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            selected: crate::app::Action::TableView.index(),
            query_buffer: "SELECT * FROM orders".to_string(),
            query_cursor: 20,
            results: Some(res_state),
            ..Default::default()
        });

        let term_width = crossterm::terminal::size().unwrap_or((80, 24)).0;
        let menu_x = term_width / 2; // Right side

        // Header line (inner.y = 7) and first row (inner.y + 2 = 9)
        let text = extract_selected_text(&app, (menu_x, 7), (menu_x, 9));
        assert_eq!(text, "id,status\n1,OK");

        // A drag inside the Dataset Records box (above the table) is not a
        // grid selection: it must be painted and copied as plain screen text.
        assert!(selection_uses_screen_text(
            &app,
            (menu_x, 4),
            (menu_x + 8, 4)
        ));
        assert_eq!(
            extract_structured_text(&app, (menu_x, 4), (menu_x + 8, 4)),
            ""
        );

        // Dragging over data rows only still copies the header
        let text = extract_selected_text(&app, (menu_x, 9), (menu_x, 10));
        assert!(text.starts_with("id,status\n"), "{text}");
    }

    #[test]
    fn test_extract_selected_text_partitions() {
        let mut app = sample_app();
        app.partition_tree_lines = vec![
            " s3a://local-minio-bucket/lakehouse/".to_string(),
            " ├── date=2024-01-01/".to_string(),
            " └── date=2024-01-02/".to_string(),
        ];
        app.clear_mouse_selection();
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            selected: ACTIONS
                .iter()
                .position(|(_, _, a)| *a == crate::app::Action::Partitions)
                .unwrap(),
            query_buffer: "".to_string(),
            query_cursor: 0,
            results: None,
            ..Default::default()
        });

        let term_width = crossterm::terminal::size().unwrap_or((80, 24)).0;
        let right_x = term_width / 2;

        let text = extract_selected_text(&app, (right_x, 7), (right_x, 9));
        assert_eq!(
            text,
            " s3a://local-minio-bucket/lakehouse/\n ├── date=2024-01-01/\n └── date=2024-01-02/"
        );
    }

    #[test]
    fn test_mouse_click_selects_cell_not_entire_line() {
        let mut app = sample_app();
        let res_state = ResultsState {
            query_buffer: "SELECT * FROM orders".to_string(),
            query_cursor: 20,
            columns: vec!["id".to_string(), "status".to_string()],
            rows: vec![
                vec!["1".to_string(), "OK".to_string()],
                vec!["2".to_string(), "PENDING".to_string()],
                vec!["3".to_string(), "FAILED".to_string()],
            ],
            scroll_v: std::cell::Cell::new(0),
            scroll_h: std::cell::Cell::new(0),
            selected_row: 0,
            selected_col: 0,
            loading: false,
            error: None,
            is_paginated: true,
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            offset: 0,
            page_size: 100,
            is_fetching_next_page: false,
            has_more_rows: false,
            invalid_query_error: None,
            ..Default::default()
        };

        app.clear_mouse_selection();
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            selected: crate::app::Action::TableView.index(),
            query_buffer: "SELECT * FROM orders".to_string(),
            query_cursor: 20,
            results: Some(res_state),
            ..Default::default()
        });

        let (term_width, term_height) = crossterm::terminal::size().unwrap_or((80, 24));
        let inner = results_table_inner_rect(&app, term_width, term_height).expect("inner rect");

        // Row 1 click at (inner.x + 2, inner.y + 3)
        // Header is at inner.y, bottom margin is inner.y + 1, row 0 is inner.y + 2, row 1 is inner.y + 3
        let click_event = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: inner.x + 2,
            row: inner.y + 3,
            modifiers: KeyModifiers::NONE,
        };

        handle_mouse_sync(&mut app, click_event);

        if let Screen::Actions(a) = &app.screen {
            let res = a.results.as_ref().unwrap();
            assert_eq!(
                res.selected_row, 1,
                "Clicking row 1 must set selected_row to 1"
            );
            assert_eq!(
                res.selected_col, 0,
                "Clicking column 0 must set selected_col to 0"
            );
        } else {
            panic!("Expected Screen::Actions");
        }

        // Must NOT set is_selecting_text (no blue line highlight)
        assert!(
            !app.is_selecting_text,
            "A single click must not start text selection"
        );

        // MouseUp event without drag
        let up_event = MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: inner.x + 2,
            row: inner.y + 3,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, up_event);
        assert!(
            app.copied_toast.is_none(),
            "A single click must not copy row to clipboard"
        );
    }

    #[test]
    fn test_mouse_scroll_down_and_up_in_table_view() {
        let mut app = App::new(crate::config::ConnectionConfig::default(), false);
        let rows: Vec<Vec<String>> = (0..50)
            .map(|i| vec![format!("id_{i}"), format!("val_{i}")])
            .collect();
        let res_state = ResultsState {
            columns: vec!["id".to_string(), "val".to_string()],
            rows,
            scroll_v: std::cell::Cell::new(0),
            scroll_h: std::cell::Cell::new(0),
            selected_row: 0,
            selected_col: 0,
            is_paginated: true,
            ..Default::default()
        };
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            selected: crate::app::Action::TableView.index(),
            results: Some(res_state),
            ..Default::default()
        });

        let scroll_down = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };

        // Scroll down 4 times
        for _ in 0..4 {
            handle_mouse_sync(&mut app, scroll_down);
        }

        if let Screen::Actions(a) = &app.screen {
            let res = a.results.as_ref().unwrap();
            assert_eq!(
                res.scroll_v.get(),
                12,
                "4 scroll down events must advance scroll_v by 12"
            );
            assert!(
                res.selected_row >= 12,
                "selected_row must stay within visible viewport"
            );
        } else {
            panic!("Expected Screen::Actions");
        }

        let scroll_up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };

        // Scroll up 2 times
        for _ in 0..2 {
            handle_mouse_sync(&mut app, scroll_up);
        }

        if let Screen::Actions(a) = &app.screen {
            let res = a.results.as_ref().unwrap();
            assert_eq!(
                res.scroll_v.get(),
                6,
                "2 scroll up events must retreat scroll_v by 6"
            );
        } else {
            panic!("Expected Screen::Actions");
        }
    }

    #[test]
    fn test_mouse_scroll_in_drilldown() {
        let mut app = App::new(crate::config::ConnectionConfig::default(), false);
        let items: Vec<String> = (0..20).map(|i| format!("partition_{i}")).collect();
        let dd = DrillDownState {
            partition_cols: vec!["dt".to_string()],
            path: Vec::new(),
            levels_cache: vec![items],
            selected: 0,
            ..Default::default()
        };
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            selected: crate::app::Action::TableView.index(),
            drilldown: Some(dd),
            results: None,
            ..Default::default()
        });

        let scroll_down = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, scroll_down);

        if let Screen::Actions(a) = &app.screen {
            let dd = a.drilldown.as_ref().unwrap();
            assert_eq!(
                dd.selected, 3,
                "ScrollDown in drilldown must advance selected by 3"
            );
        }

        let scroll_up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, scroll_up);

        if let Screen::Actions(a) = &app.screen {
            let dd = a.drilldown.as_ref().unwrap();
            assert_eq!(
                dd.selected, 0,
                "ScrollUp in drilldown must retreat selected by 3"
            );
        }
    }

    #[test]
    fn test_mouse_horizontal_scroll_in_table_view() {
        let mut app = App::new(crate::config::ConnectionConfig::default(), false);
        let cols: Vec<String> = (0..20).map(|i| format!("column_{i}")).collect();
        let rows = vec![(0..20).map(|i| format!("val_{i}")).collect()];

        app.screen = Screen::Actions(ActionState {
            catalog: "system".to_string(),
            schema: "runtime".to_string(),
            table: "nodes".to_string(),
            selected: crate::app::Action::TableView.index(),
            drilldown: None,
            results: Some(ResultsState {
                columns: cols,
                rows,
                scroll_v: std::cell::Cell::new(0),
                scroll_h: std::cell::Cell::new(0),
                selected_col: 0,
                selected_row: 0,
                ..Default::default()
            }),
            ..Default::default()
        });

        // 1. Shift + ScrollDown moves right
        let shift_scroll_down = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::SHIFT,
        };
        handle_mouse_sync(&mut app, shift_scroll_down);

        if let Screen::Actions(a) = &app.screen {
            let res = a.results.as_ref().unwrap();
            assert_eq!(
                res.scroll_h.get(),
                1,
                "Shift+ScrollDown should advance scroll_h to 1"
            );
            assert_eq!(res.selected_col, 1);
        }

        // 2. ScrollRight moves right
        let scroll_right = MouseEvent {
            kind: MouseEventKind::ScrollRight,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, scroll_right);

        if let Screen::Actions(a) = &app.screen {
            let res = a.results.as_ref().unwrap();
            assert_eq!(
                res.scroll_h.get(),
                2,
                "ScrollRight should advance scroll_h to 2"
            );
            assert_eq!(res.selected_col, 2);
        }

        // 3. Shift + ScrollUp moves left
        let shift_scroll_up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::SHIFT,
        };
        handle_mouse_sync(&mut app, shift_scroll_up);

        if let Screen::Actions(a) = &app.screen {
            let res = a.results.as_ref().unwrap();
            assert_eq!(
                res.scroll_h.get(),
                1,
                "Shift+ScrollUp should retreat scroll_h to 1"
            );
        }

        // 4. ScrollLeft moves left
        let scroll_left = MouseEvent {
            kind: MouseEventKind::ScrollLeft,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, scroll_left);

        if let Screen::Actions(a) = &app.screen {
            let res = a.results.as_ref().unwrap();
            assert_eq!(
                res.scroll_h.get(),
                0,
                "ScrollLeft should retreat scroll_h to 0"
            );
        }

        let (term_w, term_h) = crossterm::terminal::size().unwrap_or((80, 24));
        if let Some(inner) = results_table_inner_rect(&app, term_w, term_h) {
            let scrollbar_row = inner.y + inner.height - 1;

            // 5. Mouse wheel scroll over bottom scrollbar row (without Shift modifier) does NOT scroll horizontally
            let wheel_on_scrollbar = MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: inner.x + 5,
                row: scrollbar_row,
                modifiers: KeyModifiers::NONE,
            };
            handle_mouse_sync(&mut app, wheel_on_scrollbar);
            if let Screen::Actions(a) = &app.screen {
                let res = a.results.as_ref().unwrap();
                assert_eq!(
                    res.scroll_h.get(),
                    0,
                    "Wheel without Shift must not scroll horizontally"
                );
            }

            // 6. Mouse wheel scroll over header row (without Shift modifier) does NOT scroll horizontally
            let wheel_on_header = MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: inner.x + 5,
                row: inner.y,
                modifiers: KeyModifiers::NONE,
            };
            handle_mouse_sync(&mut app, wheel_on_header);
            if let Screen::Actions(a) = &app.screen {
                let res = a.results.as_ref().unwrap();
                assert_eq!(
                    res.scroll_h.get(),
                    0,
                    "Wheel without Shift must not scroll horizontally"
                );
            }

            // 6b. Mouse wheel scroll with Shift modifier DOES scroll horizontally
            let shift_wheel = MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: inner.x + 5,
                row: inner.y,
                modifiers: KeyModifiers::SHIFT,
            };
            handle_mouse_sync(&mut app, shift_wheel);
            if let Screen::Actions(a) = &app.screen {
                let res = a.results.as_ref().unwrap();
                assert_eq!(res.scroll_h.get(), 1, "Shift+Wheel must scroll right");
            }

            // 7. Clicking right arrow ► on horizontal scrollbar
            let click_right_arrow = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: inner.x + inner.width - 1,
                row: scrollbar_row,
                modifiers: KeyModifiers::NONE,
            };
            handle_mouse_sync(&mut app, click_right_arrow);
            assert!(app.is_dragging_h_scrollbar);
            if let Screen::Actions(a) = &app.screen {
                let res = a.results.as_ref().unwrap();
                assert_eq!(res.scroll_h.get(), 2, "Clicking ► must advance scroll_h");
            }

            // 8. Clicking left arrow ◄ on horizontal scrollbar
            let click_left_arrow = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: inner.x,
                row: scrollbar_row,
                modifiers: KeyModifiers::NONE,
            };
            handle_mouse_sync(&mut app, click_left_arrow);
            assert!(app.is_dragging_h_scrollbar);
            if let Screen::Actions(a) = &app.screen {
                let res = a.results.as_ref().unwrap();
                assert_eq!(res.scroll_h.get(), 2, "Clicking ◄ must retreat scroll_h");
            }

            // 9. Mouse up releases scrollbar dragging
            let mouse_up = MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: inner.x,
                row: scrollbar_row,
                modifiers: KeyModifiers::NONE,
            };
            handle_mouse_sync(&mut app, mouse_up);
            assert!(
                !app.is_dragging_h_scrollbar,
                "Mouse up must reset is_dragging_h_scrollbar"
            );
        }
    }

    #[test]
    fn test_mouse_scroll_and_click_in_help_modal() {
        let mut app = sample_app();
        crate::tui::handler::help_modal::open_help_modal(&mut app);
        assert_eq!(app.help_modal.as_ref().unwrap().scroll, 0);

        // ScrollDown
        let scroll_down = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 30,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, scroll_down);
        assert!(
            app.help_modal.as_ref().unwrap().scroll > 0,
            "Mouse ScrollDown must scroll help modal"
        );

        // ScrollUp
        let scroll_up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 30,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, scroll_up);
        assert_eq!(
            app.help_modal.as_ref().unwrap().scroll,
            0,
            "Mouse ScrollUp must scroll back up"
        );

        // Click outside closes help modal (e.g. at (0, 0))
        let click_outside = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, click_outside);
        assert!(
            app.help_modal.is_none(),
            "Click outside help modal must close it"
        );
    }

    #[test]
    fn test_mouse_scroll_and_click_in_column_modal() {
        let mut app = sample_app();
        app.column_modal = Some(ColumnModalState {
            columns: vec!["id".to_string(), "name".to_string(), "status".to_string()],
            selected_columns: ["id".to_string(), "name".to_string(), "status".to_string()]
                .into_iter()
                .collect(),
            cursor: 0,
            scroll: 0,
            visible_rows: std::cell::Cell::new(10),
            search_query: String::new(),
            is_searching: false,
            tree_nodes: Vec::new(),
        });
        app.mode = Mode::ColumnModal;

        // Mouse scroll down
        let scroll_down = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 30,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, scroll_down);
        assert!(
            app.column_modal.as_ref().unwrap().cursor > 0,
            "Mouse ScrollDown must move cursor"
        );

        // Mouse scroll up
        let scroll_up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 30,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, scroll_up);
        assert_eq!(
            app.column_modal.as_ref().unwrap().cursor,
            0,
            "Mouse ScrollUp must return to 0"
        );

        // Click outside closes column modal
        let click_outside = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, click_outside);
        assert!(
            app.column_modal.is_none(),
            "Click outside column modal must close it"
        );
    }

    #[test]
    fn test_mouse_shift_click_and_drag_selection() {
        let mut app = sample_app();
        let res_state = ResultsState {
            query_buffer: "SELECT * FROM orders".to_string(),
            query_cursor: 20,
            columns: vec!["id".to_string(), "status".to_string()],
            rows: vec![
                vec!["1".to_string(), "OK".to_string()],
                vec!["2".to_string(), "PENDING".to_string()],
                vec!["3".to_string(), "FAILED".to_string()],
            ],
            scroll_v: std::cell::Cell::new(0),
            scroll_h: std::cell::Cell::new(0),
            selected_row: 0,
            selected_col: 0,
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            ..Default::default()
        };

        app.clear_mouse_selection();
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            selected: crate::app::Action::TableView.index(),
            query_buffer: "SELECT * FROM orders".to_string(),
            query_cursor: 20,
            results: Some(res_state),
            ..Default::default()
        });

        let (term_width, term_height) = crossterm::terminal::size().unwrap_or((80, 24));
        let inner = results_table_inner_rect(&app, term_width, term_height).expect("inner rect");

        // 1. Click row 0, col 0
        let click_r0c0 = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: inner.x + 2,
            row: inner.y + 2,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, click_r0c0);
        let Screen::Actions(a) = &app.screen else {
            panic!()
        };
        let res = a.results.as_ref().unwrap();
        assert_eq!(res.visual_mode, VisualMode::None);
        assert_eq!(res.selected_row, 0);
        assert_eq!(res.selected_col, 0);

        // 2. Drag to row 1, col 1
        let drag_r1c1 = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: inner.x + 18,
            row: inner.y + 3,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, drag_r1c1);
        let Screen::Actions(a) = &app.screen else {
            panic!()
        };
        let res = a.results.as_ref().unwrap();
        assert_eq!(
            res.visual_mode,
            VisualMode::Block {
                anchor_row: 0,
                anchor_col: 0
            }
        );
        assert_eq!(res.selected_row, 1);
        assert_eq!(res.selected_col, 1);

        // 3. Right-click copies the block selection
        let right_click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: inner.x + 18,
            row: inner.y + 3,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, right_click);
        let toast = app.copied_toast.as_ref().unwrap().0.clone();
        assert!(toast.contains("cell block with header (CSV)"));
    }

    #[test]
    fn test_drag_selection_stays_highlighted_until_the_next_gesture() {
        use crate::tui::handler::handle_key_sync;
        use crossterm::event::{KeyCode, KeyEvent};
        use ratatui::style::Modifier;
        use ratatui::{Terminal, backend::TestBackend};

        fn drag_select(app: &mut App, x: u16, y0: u16, y1: u16) {
            let ev = |kind, row| MouseEvent {
                kind,
                column: x,
                row,
                modifiers: KeyModifiers::NONE,
            };
            handle_mouse_sync(app, ev(MouseEventKind::Down(MouseButton::Left), y0));
            handle_mouse_sync(app, ev(MouseEventKind::Drag(MouseButton::Left), y1));
            handle_mouse_sync(app, ev(MouseEventKind::Up(MouseButton::Left), y1));
        }

        fn catalog_app() -> App {
            let mut app = sample_app();
            app.screen = Screen::Catalog(CatalogState {
                items: vec!["hive".into(), "iceberg".into(), "delta".into()],
                selected: 0,
            });
            app
        }

        let inner = phase1_list_inner_rect(&catalog_app(), 80, 24).expect("inner rect");
        let name_x = inner.x + 4; // after the "  1 " number prefix
        let reversed_rows = |app: &App| -> Vec<bool> {
            let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
            t.draw(|f| crate::tui::draw::ui(f, app)).unwrap();
            let buf = t.backend().buffer().clone();
            (0..3)
                .map(|i| {
                    let c = buf.cell((name_x, inner.y + i)).unwrap();
                    c.modifier.contains(Modifier::REVERSED)
                })
                .collect()
        };

        // Released selection is committed and stays painted: terminal colors, reverse video.
        let mut app = catalog_app();
        drag_select(&mut app, name_x, inner.y, inner.y + 1);
        assert!(app.mouse_selection_committed && !app.is_selecting_text);
        assert_eq!(reversed_rows(&app), vec![true, true, false]);
        let cell = {
            let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
            t.draw(|f| crate::tui::draw::ui(f, &app)).unwrap();
            t.backend()
                .buffer()
                .cell((name_x, inner.y))
                .unwrap()
                .clone()
        };
        assert_eq!(
            (cell.fg, cell.bg),
            (ratatui::style::Color::Reset, ratatui::style::Color::Reset),
            "selection must use the terminal's own colors"
        );

        // `y` acts on the selection, so it stays.
        handle_key_sync(&mut app, KeyEvent::from(KeyCode::Char('y')));
        assert!(app.mouse_selection_committed);

        // Esc deselects without leaving the screen.
        handle_key_sync(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(!app.mouse_selection_committed);
        assert_eq!(reversed_rows(&app), vec![false, false, false]);
        assert!(matches!(app.screen, Screen::Catalog(_)));

        // Anything that could move content under it clears the highlight.
        for clear in ["key", "scroll", "click"] {
            let mut app = catalog_app();
            drag_select(&mut app, name_x, inner.y, inner.y + 1);
            assert!(app.mouse_selection_committed, "{clear}");
            match clear {
                "key" => {
                    handle_key_sync(&mut app, KeyEvent::from(KeyCode::Char('j')));
                }
                "scroll" => {
                    handle_mouse_sync(
                        &mut app,
                        MouseEvent {
                            kind: MouseEventKind::ScrollDown,
                            column: name_x,
                            row: inner.y,
                            modifiers: KeyModifiers::NONE,
                        },
                    );
                }
                _ => {
                    handle_mouse_sync(
                        &mut app,
                        MouseEvent {
                            kind: MouseEventKind::Down(MouseButton::Left),
                            column: name_x,
                            row: inner.y + 2,
                            modifiers: KeyModifiers::NONE,
                        },
                    );
                }
            }
            assert!(!app.mouse_selection_committed, "{clear} should clear it");
        }
    }

    #[test]
    fn test_mouse_click_to_enter_in_phase1() {
        let mut app = sample_app();
        app.screen = Screen::Catalog(CatalogState {
            items: vec!["hive".to_string(), "iceberg".to_string()],
            selected: 0,
        });
        let (term_w, term_h) = (100, 30);
        let inner = phase1_list_inner_rect(&app, term_w, term_h).expect("inner rect");

        // 1. Mouse Down on item 1 ("iceberg") updates selected cursor
        let down_evt = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: inner.x + 2,
            row: inner.y + 1,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, down_evt);
        assert_eq!(get_selected(&app.screen), Some(1));

        // 2. Mouse Up on item 1 enters / triggers navigation
        let up_evt = MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: inner.x + 2,
            row: inner.y + 1,
            modifiers: KeyModifiers::NONE,
        };
        let cmd = handle_mouse_sync(&mut app, up_evt);
        assert!(matches!(cmd, Some(Command::FetchSchemas { catalog }) if catalog == "iceberg"));
    }

    #[test]
    fn test_mouse_resizer_drag_only() {
        let mut app = sample_app();
        app.screen = Screen::Actions(ActionState {
            catalog: "c".to_string(),
            schema: "s".to_string(),
            table: "t".to_string(),
            selected: crate::app::Action::TableView.index(),
            ..Default::default()
        });
        app.actions_panel_pct = 18;
        let (term_w, _term_h) = crossterm::terminal::size().unwrap_or((80, 24));
        let border_x = ((term_w as u32 * 18) / 100) as u16;

        // 1. Mouse Down on border does NOT change percentage (no resize on click)
        let down_border = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: border_x,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, down_border);
        assert!(app.is_dragging_resizer);
        assert_eq!(app.actions_panel_pct, 18, "No resize on Down");

        // 2. Mouse Up on border leaves percentage unchanged
        let up_border = MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: border_x,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, up_border);
        assert!(!app.is_dragging_resizer);
        assert_eq!(app.actions_panel_pct, 18, "No resize on simple Click");

        // 3. Mouse Drag on border smoothly resizes actions_panel_pct
        handle_mouse_sync(&mut app, down_border);
        let drag_col = ((term_w as u32 * 35) / 100) as u16;
        let drag_border = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: drag_col,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse_sync(&mut app, drag_border);
        assert_eq!(app.actions_panel_pct, 35, "Drag must resize pane");
    }

    #[test]
    fn test_mouse_click_and_drag_in_query_bar_focuses_and_selects() {
        let mut app = sample_app();
        app.actions_panel_pct = 18;
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            selected: crate::app::Action::TableView.index(),
            query_buffer: "SELECT * FROM orders".to_string(),
            query_cursor: 20,
            results: Some(ResultsState {
                query_buffer: "SELECT * FROM orders".to_string(),
                query_cursor: 20,
                is_paginated: true,
                ..Default::default()
            }),
            ..Default::default()
        });
        if let Screen::Actions(ref s) = app.screen
            && let Some(ref r) = s.results
        {
            r.query_editor.set_internal_clipboard();
        }

        let (term_w, term_h) = crossterm::terminal::size().unwrap_or((80, 24));
        let (qx, qy, _, _, _) = query_bar_layout(&app, term_w, term_h).expect("query bar layout");
        // Editor text starts at qx + 1 (border) + 7 (" SQL > ")
        let text_x = qx + 8;
        let text_y = qy + 1;

        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: text_x,
                row: text_y,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert_eq!(app.mode, Mode::QueryInput);
        assert_eq!(app.query_vim_mode(), VimMode::Insert);
        assert!(app.is_dragging_query_select);

        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: text_x + 5,
                row: text_y,
                modifiers: KeyModifiers::NONE,
            },
        );
        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: text_x + 5,
                row: text_y,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert!(!app.is_dragging_query_select);
        assert_eq!(app.query_vim_mode(), VimMode::Visual);
        let Screen::Actions(ref s) = app.screen else {
            panic!()
        };
        assert_eq!(
            s.results
                .as_ref()
                .unwrap()
                .query_editor
                .selected_text()
                .as_deref(),
            Some("SELECT")
        );
    }

    #[test]
    fn test_phase1_list_inner_rect_tracks_multiline_and_unicode_search_bar() {
        let mut app = sample_app();
        app.screen = Screen::Catalog(CatalogState {
            items: vec!["iceberg".into(), "hive".into()],
            selected: 0,
        });
        app.mode = Mode::Search;
        app.search_query = "日本語\nSELECT * FROM iceberg.sales.orders".into();
        let term_w: u16 = 80;
        let term_h: u16 = 24;
        let inner_w = term_w.saturating_sub(2).max(1) as usize;
        let expected_h = crate::tui::draw::search_bar_height(&app.search_query, inner_w, true);
        let rect = phase1_list_inner_rect(&app, term_w, term_h).expect("list rect");
        assert_eq!(rect.y, expected_h + 3 + 1);
    }

    #[test]
    fn test_mouse_drag_query_bar_bottom_border_resizes_extra_rows() {
        let mut app = sample_app();
        app.actions_panel_pct = 18;
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".into(),
            schema: "sales".into(),
            table: "orders".into(),
            selected: crate::app::Action::TableView.index(),
            query_buffer: "SELECT * FROM orders".into(),
            query_cursor: 20,
            results: Some(ResultsState {
                query_buffer: "SELECT * FROM orders".into(),
                query_cursor: 20,
                is_paginated: true,
                ..Default::default()
            }),
            ..Default::default()
        });

        let (term_w, term_h) = crossterm::terminal::size().unwrap_or((80, 24));
        let (qx, qy, qw, qh, _) = query_bar_layout(&app, term_w, term_h).expect("query bar layout");
        let border_y = qy + qh - 1;
        let drag_x = qx + qw / 2;

        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: drag_x,
                row: border_y,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert!(!app.is_dragging_query_select);
        assert_eq!(app.query_bar_extra_rows, 0);

        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: drag_x,
                row: border_y + 3,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert_eq!(app.query_bar_extra_rows, 3);

        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: drag_x,
                row: border_y + 3,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert_eq!(app.query_bar_extra_rows, 3);
        let (_, _, _, new_qh, _) = query_bar_layout(&app, term_w, term_h).expect("updated layout");
        assert_eq!(new_qh, qh + 3);
    }

    #[test]
    fn test_mouse_click_query_bar_blocked_on_partitions() {
        let mut app = sample_app();
        app.actions_panel_pct = 18;
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".into(),
            schema: "sales".into(),
            table: "orders".into(),
            selected: crate::app::Action::Partitions.index(),
            ..Default::default()
        });

        let (term_w, term_h) = crossterm::terminal::size().unwrap_or((80, 24));
        let (qx, qy, _, _, _) = query_bar_layout(&app, term_w, term_h).expect("query bar layout");
        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: qx + 4,
                row: qy + 1,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn test_mouse_wheel_inside_query_bar_scrolls_editor_not_table() {
        let mut app = sample_app();
        app.actions_panel_pct = 18;
        let sql = (1..=12)
            .map(|i| format!("SELECT {i} AS col_{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let rows: Vec<Vec<String>> = (0..10).map(|i| vec![format!("row_{i}")]).collect();
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".into(),
            schema: "sales".into(),
            table: "orders".into(),
            selected: crate::app::Action::TableView.index(),
            query_buffer: sql.clone(),
            query_cursor: 0,
            results: Some(ResultsState {
                query_buffer: sql,
                query_cursor: 0,
                columns: vec!["c".into()],
                rows,
                is_paginated: true,
                ..Default::default()
            }),
            ..Default::default()
        });

        let (term_w, term_h) = crossterm::terminal::size().unwrap_or((80, 24));
        let (qx, qy, _, qh, _) = query_bar_layout(&app, term_w, term_h).expect("query bar layout");

        // Wheel down inside query bar scrolls the query editor, not the results table.
        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: qx + 8,
                row: qy + 1,
                modifiers: KeyModifiers::NONE,
            },
        );
        {
            let Screen::Actions(ref s) = app.screen else {
                panic!();
            };
            let res = s.results.as_ref().unwrap();
            assert_eq!(res.query_editor.scroll_info().0, 1);
            assert_eq!(res.scroll_v.get(), 0);
        }

        // Wheel up inside query bar scrolls back to top.
        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: qx + 8,
                row: qy + 1,
                modifiers: KeyModifiers::NONE,
            },
        );
        {
            let Screen::Actions(ref s) = app.screen else {
                panic!();
            };
            let res = s.results.as_ref().unwrap();
            assert_eq!(res.query_editor.scroll_info().0, 0);
            assert_eq!(res.scroll_v.get(), 0);
        }

        // Wheel down below the query bar scrolls the results table, not the editor.
        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: qx + 8,
                row: qy + qh + 2,
                modifiers: KeyModifiers::NONE,
            },
        );
        let Screen::Actions(ref s) = app.screen else {
            panic!();
        };
        let res = s.results.as_ref().unwrap();
        assert_eq!(res.query_editor.scroll_info().0, 0);
        assert_eq!(res.scroll_v.get(), 3);
    }

    #[test]
    fn dragging_bottom_panel_border_resizes_and_clamps() {
        let mut app = sample_app();
        let (_term_w, term_h) = crossterm::terminal::size().unwrap_or((80, 24));
        let default_h = app.bottom_panel_height_clamped(term_h);
        let bottom_y = term_h.saturating_sub(default_h);
        let max_h = (term_h / 2).max(4);

        assert_eq!(app.bottom_panel_height, 7);
        assert!(!app.is_dragging_bottom_resizer);

        // Down on the bottom panel top border starts dragging without changing height.
        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 10,
                row: bottom_y,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert!(app.is_dragging_bottom_resizer);
        assert_eq!(app.bottom_panel_height, 7);

        // Drag up grows the bottom panel (e.g., 3 rows taller, clamped to max_h).
        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: 10,
                row: bottom_y.saturating_sub(3),
                modifiers: KeyModifiers::NONE,
            },
        );
        assert_eq!(app.bottom_panel_height, (default_h + 3).min(max_h));

        // Drag past top clamps to max_h.
        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: 10,
                row: 0,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert_eq!(app.bottom_panel_height, max_h);

        // Drag near bottom clamps to min 4.
        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: 10,
                row: term_h.saturating_sub(1),
                modifiers: KeyModifiers::NONE,
            },
        );
        assert_eq!(app.bottom_panel_height, 4);

        // MouseUp clears the drag flag without changing height.
        handle_mouse_sync(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 10,
                row: term_h.saturating_sub(1),
                modifiers: KeyModifiers::NONE,
            },
        );
        assert!(!app.is_dragging_bottom_resizer);
        assert_eq!(app.bottom_panel_height, 4);
    }
}
