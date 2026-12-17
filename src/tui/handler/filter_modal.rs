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

use std::collections::HashSet;

use crossterm::event::{KeyCode, KeyEvent};

use crate::app::{
    Action, App, ColumnFilter, FilterModalState, FilterMode, Mode, NumericFilter, NumericFocus,
    NumericOp, Screen, TextFilter, TextOp, VerticalColumn,
};
use crate::tui::handler::Command;
use crate::tui::handler::navigation::normalize_key_code;

pub fn is_numeric_type(data_type: &str) -> bool {
    let t = data_type.trim().to_ascii_lowercase();
    t.starts_with("tinyint")
        || t.starts_with("smallint")
        || t.starts_with("integer")
        || t == "int"
        || t.starts_with("bigint")
        || t.starts_with("real")
        || t.starts_with("float")
        || t.starts_with("double")
        || t.starts_with("decimal")
        || t.starts_with("numeric")
}

pub fn is_numeric_column(
    col_name: &str,
    vertical_schema_cols: &[VerticalColumn],
    sample_values: &[String],
) -> bool {
    if let Some(col) = vertical_schema_cols
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(col_name))
        && !col.data_type.is_empty()
    {
        return is_numeric_type(&col.data_type);
    }
    let non_empty: Vec<&str> = sample_values
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
        .collect();
    if non_empty.is_empty() {
        return false;
    }
    non_empty.iter().all(|s| s.parse::<f64>().is_ok())
}

/// Which filter the modal starts from for a column: its mode, the values
/// ticked, and the numeric operator / input.
fn modal_selection(
    filter: Option<&ColumnFilter>,
    values: &[String],
) -> (
    FilterMode,
    HashSet<String>,
    NumericOp,
    String,
    TextOp,
    String,
) {
    match filter {
        Some(ColumnFilter::Numeric(num)) => (
            FilterMode::Numeric,
            values.iter().cloned().collect(),
            num.op,
            num.raw_value.clone(),
            TextOp::Contains,
            String::new(),
        ),
        Some(ColumnFilter::Text(tf)) => (
            FilterMode::Text,
            values.iter().cloned().collect(),
            NumericOp::Lt,
            String::new(),
            tf.op,
            tf.value.clone(),
        ),
        Some(ColumnFilter::Values(existing)) => (
            FilterMode::Values,
            existing.clone(),
            NumericOp::Lt,
            String::new(),
            TextOp::Contains,
            String::new(),
        ),
        None => (
            FilterMode::Values,
            values.iter().cloned().collect(),
            NumericOp::Lt,
            String::new(),
            TextOp::Contains,
            String::new(),
        ),
    }
}

/// Sorted distinct values of column `col_idx` among the rows in memory.
fn loaded_values(res: &crate::app::ResultsState, col_idx: usize) -> Vec<String> {
    let mut vals = Vec::new();
    let rows_source = res.unfiltered_rows.as_ref().unwrap_or(&res.rows);
    for row in rows_source {
        let val = row.get(col_idx).cloned().unwrap_or_default();
        if !vals.contains(&val) {
            vals.push(val);
        }
    }
    vals.sort();
    vals
}

fn truncated_note() -> String {
    format!(
        "first {} values only",
        crate::app::format_count(crate::trino::queries::COLUMN_VALUES_LIMIT)
    )
}

/// Opens the filter modal for the column under the cursor.
///
/// In the All Table View the list should hold every value the column has in
/// the table, not just the page loaded so far, so the modal opens empty and
/// the returned command fetches them (see [`column_values_loaded`]); if the
/// table has more values than fit, Enter in the search box searches the whole
/// table (see [`column_search_loaded`]). Every other grid, and columns
/// already fetched, use what is at hand: the rows that are loaded.
pub fn open_filter_modal(app: &mut App) -> Option<Command> {
    let can_fetch = app.trino_client.is_some();
    let mut fetch = None;
    if let Screen::Actions(ref mut action_state) = app.screen
        && let Some(ref mut res) = action_state.results
        && !res.columns.is_empty()
    {
        let is_table_view = matches!(
            crate::app::ACTIONS
                .get(action_state.selected)
                .map(|(_, _, a)| a),
            Some(Action::AllTableView | Action::TableView)
        ) && action_state.custom_sql.is_none();
        let col_idx = res.selected_col.min(res.columns.len().saturating_sub(1));
        let col_name = res.columns[col_idx].clone();

        // Ensure unfiltered_rows is populated
        if res.unfiltered_rows.is_none() {
            res.unfiltered_rows = Some(res.rows.clone());
        }

        let is_table_column = app
            .vertical_schema_cols
            .iter()
            .any(|c| c.name.eq_ignore_ascii_case(&col_name));
        let search_table = can_fetch && is_table_view && res.is_paginated && is_table_column;
        let loading = search_table && !res.col_values_full.contains(&col_name);

        let values = if loading {
            Vec::new()
        } else {
            let local = loaded_values(res, col_idx);
            res.col_distinct_values
                .entry(col_name.clone())
                .or_insert(local)
                .clone()
        };
        if loading {
            fetch = Some(Command::FetchColumnValues {
                catalog: res.catalog.clone(),
                schema: res.schema.clone(),
                table: res.table.clone(),
                filters: res.filters.clone(),
                column: col_name.clone(),
            });
        }
        let note = (!loading && res.col_values_truncated.contains(&col_name)).then(truncated_note);

        let is_numeric = is_numeric_column(&col_name, &app.vertical_schema_cols, &values);
        let (mode, selected_values, numeric_op, numeric_input, text_op, text_input) =
            modal_selection(res.column_filters.get(&col_name), &values);

        app.filter_modal = Some(FilterModalState {
            column_index: col_idx,
            column_name: col_name,
            is_numeric_col: is_numeric,
            mode,
            values,
            selected_values,
            cursor: 0,
            scroll: 0,
            visible_rows: std::cell::Cell::new(crate::app::estimated_modal_list_rows({
                let (w, h) = crossterm::terminal::size().unwrap_or((80, 24));
                crate::tui::screens::modal::modal_medium(ratatui::layout::Rect::new(0, 0, w, h))
                    .height
            })),
            search_query: String::new(),
            is_searching: false,
            numeric_op,
            numeric_input,
            numeric_focus: NumericFocus::Value,
            numeric_error: None,
            last_op_char: None,
            text_op,
            text_input,
            loading,
            note,
            search_table,
        });
        app.mode = Mode::FilterModal;
    }
    fetch
}

/// Takes the outcome of a [`Command::FetchColumnValues`]: remembers the full
/// list for the grid and, if the modal for that column is still waiting for
/// it, fills the modal in. A failed fetch falls back to the loaded rows (and
/// says so) rather than leaving the modal empty.
pub fn column_values_loaded(
    app: &mut App,
    catalog: &str,
    schema: &str,
    table: &str,
    column: &str,
    outcome: Result<(Vec<String>, bool), String>,
) {
    let Screen::Actions(ref mut action_state) = app.screen else {
        return;
    };
    if action_state.catalog != catalog
        || action_state.schema != schema
        || action_state.table != table
    {
        return;
    }
    let Some(res) = action_state.results.as_mut() else {
        return;
    };

    let (values, note) = match outcome {
        Ok((values, truncated)) => {
            res.col_distinct_values
                .insert(column.to_string(), values.clone());
            res.col_values_full.insert(column.to_string());
            if truncated {
                res.col_values_truncated.insert(column.to_string());
            } else {
                res.col_values_truncated.remove(column);
            }
            (values, truncated.then(truncated_note))
        }
        Err(err) => {
            let local = res
                .columns
                .iter()
                .position(|c| c == column)
                .map(|idx| loaded_values(res, idx))
                .unwrap_or_default();
            let brief: String = err.lines().next().unwrap_or("").chars().take(80).collect();
            (
                local,
                Some(format!(
                    "couldn't load all values ({brief}); loaded rows only"
                )),
            )
        }
    };

    if let Some(m) = app.filter_modal.as_mut()
        && m.loading
        && m.column_name == column
    {
        let (mode, selected_values, numeric_op, numeric_input, text_op, text_input) =
            modal_selection(res.column_filters.get(column), &values);
        m.is_numeric_col = is_numeric_column(column, &app.vertical_schema_cols, &values);
        if m.mode == FilterMode::Values {
            m.mode = mode;
            m.numeric_op = numeric_op;
            m.numeric_input = numeric_input;
            m.text_op = text_op;
            m.text_input = text_input;
        }
        m.values = values;
        m.selected_values = selected_values;
        m.cursor = 0;
        m.scroll = 0;
        m.loading = false;
        m.note = note;
    }
}

/// The table-wide search for what is typed in the modal's search box, when
/// there is something to find that the list cannot already show: the grid is
/// the All Table View and the column has more values than the list holds.
fn table_search_command(app: &App) -> Option<Command> {
    let m = app.filter_modal.as_ref()?;
    if !m.search_table || m.search_query.is_empty() {
        return None;
    }
    let Screen::Actions(action_state) = &app.screen else {
        return None;
    };
    let res = action_state.results.as_ref()?;
    if !res.col_values_truncated.contains(&m.column_name) {
        return None;
    }
    Some(Command::SearchColumnValues {
        catalog: res.catalog.clone(),
        schema: res.schema.clone(),
        table: res.table.clone(),
        filters: res.filters.clone(),
        column: m.column_name.clone(),
        term: m.search_query.clone(),
    })
}

/// Takes the outcome of a [`Command::SearchColumnValues`]: adds the matches
/// to the column's value list (the grid's copy and the open modal's), so they
/// can be ticked like any other value. A value the modal had every box ticked
/// for stays that way — matches arrive ticked — otherwise they arrive
/// unticked, so a selection made so far is not widened behind the user's back.
pub fn column_search_loaded(
    app: &mut App,
    catalog: &str,
    schema: &str,
    table: &str,
    column: &str,
    term: &str,
    outcome: Result<(Vec<String>, bool), String>,
) {
    let Screen::Actions(ref mut action_state) = app.screen else {
        return;
    };
    if action_state.catalog != catalog
        || action_state.schema != schema
        || action_state.table != table
    {
        return;
    }
    let Some(res) = action_state.results.as_mut() else {
        return;
    };

    let (found, more) = match outcome {
        Ok(ok) => ok,
        Err(err) => {
            let brief: String = err.lines().next().unwrap_or("").chars().take(80).collect();
            if let Some(m) = app.filter_modal.as_mut()
                && m.column_name == column
            {
                m.note = Some(format!("table search failed ({brief})"));
            }
            return;
        }
    };

    // The grid's copy: what the next open of this column starts from, and
    // what "everything ticked" is measured against when the filter is built.
    if let Some(list) = res.col_distinct_values.get_mut(column) {
        for v in &found {
            if !list.contains(v) {
                list.push(v.clone());
            }
        }
        list.sort();
    }

    if let Some(m) = app.filter_modal.as_mut()
        && m.column_name == column
        && !m.loading
    {
        let all_ticked = m.selected_values.len() == m.values.len();
        for v in &found {
            if !m.values.contains(v) {
                m.values.push(v.clone());
                if all_ticked {
                    m.selected_values.insert(v.clone());
                }
            }
        }
        m.values.sort();
        m.cursor = 0;
        m.scroll = 0;
        m.note = Some(format!(
            "{} · searched table for \"{term}\": {} match{}{}",
            truncated_note(),
            found.len(),
            if found.len() == 1 { "" } else { "es" },
            if more { ", first 1,000 only" } else { "" },
        ));
    }
}

pub fn handle_filter_modal_key(app: &mut App, key: KeyEvent) -> Option<Command> {
    let mode = app.filter_modal.as_ref().map(|m| m.mode)?;
    // Until the full value list arrives there is nothing to pick from in Values
    // mode, though Tab still lets the user switch straight to Numeric/Text mode.
    if mode == FilterMode::Values && app.filter_modal.as_ref().is_some_and(|m| m.loading) {
        match key.code {
            KeyCode::Esc => {
                app.mode = Mode::Normal;
                app.filter_modal = None;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                if let Some(ref mut m) = app.filter_modal {
                    m.mode = if m.is_numeric_col {
                        FilterMode::Numeric
                    } else {
                        FilterMode::Text
                    };
                }
            }
            _ => {}
        }
        return None;
    }
    let is_numeric_col = app
        .filter_modal
        .as_ref()
        .map(|m| m.is_numeric_col)
        .unwrap_or(false);

    match mode {
        FilterMode::Numeric => handle_numeric_modal_key(app, key),
        FilterMode::Text => handle_text_modal_key(app, key),
        FilterMode::Values => handle_values_modal_key(app, key, is_numeric_col),
    }
}

fn cycle_op_left(op: NumericOp) -> NumericOp {
    match op {
        NumericOp::Lt => NumericOp::Neq,
        NumericOp::Lte => NumericOp::Lt,
        NumericOp::Gt => NumericOp::Lte,
        NumericOp::Gte => NumericOp::Gt,
        NumericOp::Eq => NumericOp::Gte,
        NumericOp::Neq => NumericOp::Eq,
    }
}

fn cycle_op_right(op: NumericOp) -> NumericOp {
    match op {
        NumericOp::Lt => NumericOp::Lte,
        NumericOp::Lte => NumericOp::Gt,
        NumericOp::Gt => NumericOp::Gte,
        NumericOp::Gte => NumericOp::Eq,
        NumericOp::Eq => NumericOp::Neq,
        NumericOp::Neq => NumericOp::Lt,
    }
}

fn handle_numeric_modal_key(app: &mut App, key: KeyEvent) -> Option<Command> {
    if super::query::is_textbox_copy_key(key, true) {
        if let Some(text) = app.filter_modal.as_ref().map(|m| m.numeric_input.clone()) {
            super::query::copy_textbox_to_clipboard(app, &text);
        }
        return None;
    }
    // Backspace-style deletion first, so Ctrl+H / Ctrl+W don't hit the h/w-style shortcuts.
    if let Some(kind) = super::text_edit::deletion(&key) {
        if let Some(ref mut m) = app.filter_modal {
            m.last_op_char = None;
            super::text_edit::delete_back(&mut m.numeric_input, kind);
            m.numeric_error = None;
            if let Some((op, _)) = NumericOp::from_str_prefix(&m.numeric_input) {
                m.numeric_op = op;
            }
        }
        return None;
    }
    match key.code {
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            app.filter_modal = None;
            None
        }
        KeyCode::Tab | KeyCode::BackTab => {
            if let Some(ref mut m) = app.filter_modal {
                m.mode = FilterMode::Values;
            }
            None
        }
        KeyCode::Enter => apply_filter_modal(app),
        KeyCode::Char('c') | KeyCode::Char('C') => {
            if let Some(ref mut m) = app.filter_modal {
                m.numeric_input.clear();
                m.numeric_error = None;
            }
            None
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let Some(ref mut m) = app.filter_modal {
                m.numeric_focus = NumericFocus::Operator;
            }
            None
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let Some(ref mut m) = app.filter_modal {
                m.numeric_focus = NumericFocus::Value;
            }
            None
        }
        KeyCode::Left => {
            if let Some(ref mut m) = app.filter_modal {
                m.last_op_char = None;
                m.numeric_op = cycle_op_left(m.numeric_op);
                if let Some((_, rest)) = NumericOp::from_str_prefix(&m.numeric_input) {
                    m.numeric_input = format!("{} {}", m.numeric_op.as_str(), rest);
                }
                m.numeric_error = None;
            }
            None
        }
        KeyCode::Right => {
            if let Some(ref mut m) = app.filter_modal {
                m.last_op_char = None;
                m.numeric_op = cycle_op_right(m.numeric_op);
                if let Some((_, rest)) = NumericOp::from_str_prefix(&m.numeric_input) {
                    m.numeric_input = format!("{} {}", m.numeric_op.as_str(), rest);
                }
                m.numeric_error = None;
            }
            None
        }
        KeyCode::Delete => {
            if let Some(ref mut m) = app.filter_modal {
                m.last_op_char = None;
                m.numeric_input.clear();
                m.numeric_error = None;
            }
            None
        }
        KeyCode::Char(c) => {
            if let Some(ref mut m) = app.filter_modal {
                if m.numeric_focus == NumericFocus::Operator {
                    m.last_op_char = None;
                    match c {
                        'h' => {
                            m.numeric_op = cycle_op_left(m.numeric_op);
                            return None;
                        }
                        'l' => {
                            m.numeric_op = cycle_op_right(m.numeric_op);
                            return None;
                        }
                        '1' => {
                            m.numeric_op = NumericOp::Lt;
                            return None;
                        }
                        '2' => {
                            m.numeric_op = NumericOp::Lte;
                            return None;
                        }
                        '3' => {
                            m.numeric_op = NumericOp::Gt;
                            return None;
                        }
                        '4' => {
                            m.numeric_op = NumericOp::Gte;
                            return None;
                        }
                        '5' => {
                            m.numeric_op = NumericOp::Eq;
                            return None;
                        }
                        '6' => {
                            m.numeric_op = NumericOp::Neq;
                            return None;
                        }
                        'j' => {
                            m.numeric_focus = NumericFocus::Value;
                            return None;
                        }
                        _ => {
                            m.numeric_focus = NumericFocus::Value;
                        }
                    }
                }

                if c == '<' {
                    m.numeric_op = NumericOp::Lt;
                    m.last_op_char = Some('<');
                    if let Some((_, rest)) = NumericOp::from_str_prefix(&m.numeric_input) {
                        m.numeric_input = format!("< {}", rest);
                    }
                    m.numeric_error = None;
                } else if c == '>' {
                    m.numeric_op = NumericOp::Gt;
                    m.last_op_char = Some('>');
                    if let Some((_, rest)) = NumericOp::from_str_prefix(&m.numeric_input) {
                        m.numeric_input = format!("> {}", rest);
                    }
                    m.numeric_error = None;
                } else if c == '!' {
                    m.numeric_op = NumericOp::Neq;
                    m.last_op_char = Some('!');
                    if let Some((_, rest)) = NumericOp::from_str_prefix(&m.numeric_input) {
                        m.numeric_input = format!("!= {}", rest);
                    }
                    m.numeric_error = None;
                } else if c == '=' {
                    if m.last_op_char == Some('<') {
                        m.numeric_op = NumericOp::Lte;
                        m.last_op_char = None;
                    } else if m.last_op_char == Some('>') {
                        m.numeric_op = NumericOp::Gte;
                        m.last_op_char = None;
                    } else if m.last_op_char == Some('!') {
                        m.numeric_op = NumericOp::Neq;
                        m.last_op_char = None;
                    } else {
                        m.numeric_op = NumericOp::Eq;
                        m.last_op_char = Some('=');
                    }
                    if let Some((_, rest)) = NumericOp::from_str_prefix(&m.numeric_input) {
                        m.numeric_input = format!("{} {}", m.numeric_op.as_str(), rest);
                    }
                    m.numeric_error = None;
                } else if c.is_ascii_digit() || c == '.' || c == '-' || c == ' ' {
                    m.last_op_char = None;
                    if c != ' ' || !m.numeric_input.is_empty() {
                        m.numeric_input.push(c);
                        m.numeric_error = None;
                        m.numeric_focus = NumericFocus::Value;
                        if let Some((op, _)) = NumericOp::from_str_prefix(&m.numeric_input) {
                            m.numeric_op = op;
                        }
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn cycle_text_op_left(op: TextOp) -> TextOp {
    match op {
        TextOp::Contains => TextOp::NotEquals,
        TextOp::NotContains => TextOp::Contains,
        TextOp::Equals => TextOp::NotContains,
        TextOp::NotEquals => TextOp::Equals,
    }
}

fn cycle_text_op_right(op: TextOp) -> TextOp {
    match op {
        TextOp::Contains => TextOp::NotContains,
        TextOp::NotContains => TextOp::Equals,
        TextOp::Equals => TextOp::NotEquals,
        TextOp::NotEquals => TextOp::Contains,
    }
}

fn handle_text_modal_key(app: &mut App, key: KeyEvent) -> Option<Command> {
    if super::query::is_textbox_copy_key(key, true) {
        if let Some(text) = app.filter_modal.as_ref().map(|m| m.text_input.clone()) {
            super::query::copy_textbox_to_clipboard(app, &text);
        }
        return None;
    }
    if let Some(kind) = super::text_edit::deletion(&key) {
        if let Some(ref mut m) = app.filter_modal {
            super::text_edit::delete_back(&mut m.text_input, kind);
        }
        return None;
    }
    match key.code {
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            app.filter_modal = None;
            None
        }
        KeyCode::Tab | KeyCode::BackTab => {
            if let Some(ref mut m) = app.filter_modal {
                m.mode = FilterMode::Values;
            }
            None
        }
        KeyCode::Enter => apply_filter_modal(app),
        KeyCode::Up => {
            if let Some(ref mut m) = app.filter_modal {
                m.numeric_focus = NumericFocus::Operator;
            }
            None
        }
        KeyCode::Down => {
            if let Some(ref mut m) = app.filter_modal {
                m.numeric_focus = NumericFocus::Value;
            }
            None
        }
        KeyCode::Left => {
            if let Some(ref mut m) = app.filter_modal {
                m.text_op = cycle_text_op_left(m.text_op);
            }
            None
        }
        KeyCode::Right => {
            if let Some(ref mut m) = app.filter_modal {
                m.text_op = cycle_text_op_right(m.text_op);
            }
            None
        }
        KeyCode::Delete => {
            if let Some(ref mut m) = app.filter_modal {
                m.text_input.clear();
            }
            None
        }
        KeyCode::Char(c)
            if !c.is_ascii_control()
                && !key.modifiers.intersects(
                    crossterm::event::KeyModifiers::CONTROL
                        | crossterm::event::KeyModifiers::SUPER
                        | crossterm::event::KeyModifiers::ALT,
                ) =>
        {
            if let Some(ref mut m) = app.filter_modal {
                if m.numeric_focus == NumericFocus::Operator {
                    match c {
                        'h' => {
                            m.text_op = cycle_text_op_left(m.text_op);
                            return None;
                        }
                        'l' => {
                            m.text_op = cycle_text_op_right(m.text_op);
                            return None;
                        }
                        '1' => {
                            m.text_op = TextOp::Contains;
                            return None;
                        }
                        '2' => {
                            m.text_op = TextOp::NotContains;
                            return None;
                        }
                        '3' => {
                            m.text_op = TextOp::Equals;
                            return None;
                        }
                        '4' => {
                            m.text_op = TextOp::NotEquals;
                            return None;
                        }
                        'j' => {
                            m.numeric_focus = NumericFocus::Value;
                            return None;
                        }
                        _ => {
                            m.numeric_focus = NumericFocus::Value;
                        }
                    }
                }
                m.text_input.push(c);
            }
            None
        }
        _ => None,
    }
}

fn handle_values_modal_key(app: &mut App, key: KeyEvent, is_numeric_col: bool) -> Option<Command> {
    if super::query::is_textbox_copy_key(key, true) {
        if let Some(text) = app.filter_modal.as_ref().map(|m| m.search_query.clone()) {
            super::query::copy_textbox_to_clipboard(app, &text);
        }
        return None;
    }
    let is_searching = app
        .filter_modal
        .as_ref()
        .map(|m| m.is_searching)
        .unwrap_or(false);

    if is_searching {
        match key.code {
            KeyCode::Esc => {
                if let Some(ref mut m) = app.filter_modal {
                    m.is_searching = false;
                    m.search_query.clear();
                    m.cursor = 0;
                    m.scroll = 0;
                }
                return None;
            }
            KeyCode::Enter => {
                if is_numeric_col
                    && let Some(m) = app.filter_modal.as_ref()
                    && let Some((_op, num_str)) = NumericOp::from_str_prefix(&m.search_query)
                    && num_str.parse::<f64>().is_ok()
                {
                    return apply_filter_modal(app);
                }
                let search = table_search_command(app);
                if let Some(ref mut m) = app.filter_modal {
                    m.is_searching = false;
                    if search.is_some() {
                        m.note = Some(format!("searching table for \"{}\"…", m.search_query));
                    }
                }
                return search;
            }
            _ if super::text_edit::deletion(&key).is_some() => {
                if let Some(kind) = super::text_edit::deletion(&key)
                    && let Some(ref mut m) = app.filter_modal
                {
                    super::text_edit::delete_back(&mut m.search_query, kind);
                    m.cursor = 0;
                    m.scroll = 0;
                }
                return None;
            }
            KeyCode::Char(c) => {
                if let Some(ref mut m) = app.filter_modal {
                    m.search_query.push(c);
                    m.cursor = 0;
                    m.scroll = 0;
                }
                return None;
            }
            _ => return None,
        }
    }

    let code = normalize_key_code(key.code);
    match code {
        KeyCode::Tab | KeyCode::BackTab => {
            if let Some(ref mut m) = app.filter_modal {
                if is_numeric_col {
                    m.mode = FilterMode::Numeric;
                    if let Some((op, num_str)) = NumericOp::from_str_prefix(&m.search_query) {
                        m.numeric_op = op;
                        m.numeric_input = num_str.to_string();
                        m.search_query.clear();
                    }
                } else {
                    m.mode = FilterMode::Text;
                    if m.text_input.is_empty() && !m.search_query.is_empty() {
                        m.text_input = std::mem::take(&mut m.search_query);
                    }
                }
            }
            None
        }
        KeyCode::Char(c)
            if is_numeric_col && (c == '<' || c == '>' || c == '=' || c == '!' || c == '2') =>
        {
            if let Some(ref mut m) = app.filter_modal {
                m.mode = FilterMode::Numeric;
                if c == '<' {
                    m.numeric_op = NumericOp::Lt;
                } else if c == '>' {
                    m.numeric_op = NumericOp::Gt;
                } else if c == '=' {
                    m.numeric_op = NumericOp::Eq;
                } else if c == '!' {
                    m.numeric_op = NumericOp::Neq;
                }
            }
            None
        }
        KeyCode::Char('/') => {
            if let Some(ref mut m) = app.filter_modal {
                m.is_searching = true;
            }
            None
        }
        KeyCode::Char('j') | KeyCode::Down => {
            if let Some(ref mut m) = app.filter_modal {
                let matched = m.filtered_indices();
                if !matched.is_empty() {
                    m.cursor = (m.cursor + 1).min(matched.len() - 1);
                    m.scroll =
                        crate::app::scroll_into_view(m.cursor, m.scroll, m.visible_rows.get());
                }
            }
            None
        }
        KeyCode::Char('k') | KeyCode::Up => {
            if let Some(ref mut m) = app.filter_modal {
                m.cursor = m.cursor.saturating_sub(1);
                if m.cursor < m.scroll {
                    m.scroll = m.cursor;
                }
            }
            None
        }
        KeyCode::PageDown | KeyCode::Char('d') | KeyCode::Char('f')
            if code == KeyCode::PageDown
                || key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
        {
            if let Some(ref mut m) = app.filter_modal {
                let matched = m.filtered_indices();
                if !matched.is_empty() {
                    m.cursor = (m.cursor + 10).min(matched.len() - 1);
                    m.scroll =
                        crate::app::scroll_into_view(m.cursor, m.scroll, m.visible_rows.get());
                }
            }
            None
        }
        KeyCode::PageUp | KeyCode::Char('u') | KeyCode::Char('b')
            if code == KeyCode::PageUp
                || key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
        {
            if let Some(ref mut m) = app.filter_modal {
                m.cursor = m.cursor.saturating_sub(10);
                if m.cursor < m.scroll {
                    m.scroll = m.cursor;
                }
            }
            None
        }
        KeyCode::Char('g') | KeyCode::Home => {
            if let Some(ref mut m) = app.filter_modal {
                m.cursor = 0;
                m.scroll = 0;
            }
            None
        }
        KeyCode::Char('G') | KeyCode::End => {
            if let Some(ref mut m) = app.filter_modal {
                let matched = m.filtered_indices();
                if !matched.is_empty() {
                    m.cursor = matched.len() - 1;
                    m.scroll =
                        crate::app::scroll_into_view(m.cursor, m.scroll, m.visible_rows.get());
                }
            }
            None
        }
        KeyCode::Char(' ') => {
            if let Some(ref mut m) = app.filter_modal {
                let matched = m.filtered_indices();
                if let Some(&orig_idx) = matched.get(m.cursor)
                    && let Some(val) = m.values.get(orig_idx).cloned()
                {
                    if m.selected_values.contains(&val) {
                        m.selected_values.remove(&val);
                    } else {
                        m.selected_values.insert(val);
                    }
                }
            }
            None
        }
        KeyCode::Char('a') | KeyCode::Char('A') => {
            if let Some(ref mut m) = app.filter_modal {
                if m.selected_values.len() == m.values.len() {
                    m.selected_values.clear();
                } else {
                    m.selected_values = m.values.iter().cloned().collect();
                }
            }
            None
        }
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            app.filter_modal = None;
            None
        }
        KeyCode::Enter => apply_filter_modal(app),
        _ => None,
    }
}

pub fn apply_filter_modal(app: &mut App) -> Option<Command> {
    let modal = app.filter_modal.take()?;

    let new_filter = match modal.mode {
        FilterMode::Numeric => match modal.parse_numeric_filter() {
            Ok(Some((op, value, raw_value))) => Some(ColumnFilter::Numeric(NumericFilter {
                op,
                value,
                raw_value,
            })),
            Ok(None) => None,
            Err(err) => {
                let mut m = modal;
                m.numeric_error = Some(err);
                app.filter_modal = Some(m);
                app.mode = Mode::FilterModal;
                return None;
            }
        },
        FilterMode::Text => modal
            .parse_text_filter()
            .map(|(op, value)| ColumnFilter::Text(TextFilter { op, value })),
        FilterMode::Values => {
            if modal.is_numeric_col
                && let Some((op, num_str)) = NumericOp::from_str_prefix(&modal.search_query)
                && let Ok(val) = num_str.parse::<f64>()
            {
                Some(ColumnFilter::Numeric(NumericFilter {
                    op,
                    value: val,
                    raw_value: num_str.to_string(),
                }))
            } else if modal.selected_values.len() == modal.values.len() {
                None
            } else {
                Some(ColumnFilter::Values(modal.selected_values))
            }
        }
    };

    app.mode = Mode::Normal;

    if let Screen::Actions(ref mut action_state) = app.screen
        && let Some(ref mut res) = action_state.results
    {
        // 1. Update column_filters
        match new_filter {
            Some(filter) => {
                res.column_filters.insert(modal.column_name.clone(), filter);
            }
            None => {
                res.column_filters.remove(&modal.column_name);
            }
        }
    }

    reapply_in_memory_filters(app)
}

pub fn reapply_in_memory_filters(app: &mut App) -> Option<Command> {
    if let Screen::Actions(ref mut action_state) = app.screen
        && let Some(ref mut res) = action_state.results
    {
        // 1. Filter in-memory rows from unfiltered_rows
        if res.unfiltered_rows.is_none() {
            res.unfiltered_rows = Some(res.rows.clone());
        }
        let unfiltered = res.unfiltered_rows.as_ref().unwrap();

        let mut filtered_rows = Vec::new();
        for row in unfiltered {
            let mut matches_all = true;
            for (col_name, filter) in &res.column_filters {
                if let Some(col_idx) = res.columns.iter().position(|c| c == col_name) {
                    let val = row.get(col_idx).cloned().unwrap_or_default();
                    if !filter.matches(&val) {
                        matches_all = false;
                        break;
                    }
                }
            }
            if matches_all {
                filtered_rows.push(row.clone());
            }
        }
        res.rows = filtered_rows;
        if res.sort.is_some() {
            res.unsorted_rows = Some(res.rows.clone());
            res.apply_sort(&app.vertical_schema_cols);
        } else {
            res.unsorted_rows = None;
        }
        res.selected_row = 0;
        res.scroll_v.set(0);

        // 2. Update query in query cell
        if res.base_query.is_none() {
            res.base_query = Some(res.query_buffer.clone());
        }
        let base_q = res.base_query.as_ref().unwrap();

        let expr_map = res.column_expr_map();
        let updated_query = crate::trino::queries::build_query_with_all_filters_and_overrides(
            base_q,
            &res.columns,
            &res.hidden_columns,
            &res.column_filters,
            &res.col_distinct_values,
            Some(&expr_map),
            Some(&action_state.column_types),
        );

        res.query_buffer = updated_query.clone();
        res.query_cursor = updated_query.len();
        action_state.query_buffer = updated_query.clone();
        action_state.query_cursor = updated_query.len();

        // 3. Return ExecuteQuery if Trino client is present
        if app.trino_client.is_some() {
            return Some(Command::ExecuteQuery {
                fresh: false,
                query: updated_query,
                is_paginated: res.is_paginated,
                catalog: res.catalog.clone(),
                schema: res.schema.clone(),
                table: res.table.clone(),
                filters: res.filters.clone(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{ActionState, ResultsState};

    fn sample_app_with_results() -> App {
        let config = crate::config::ConnectionConfig {
            url: "https://trino.example".to_string(),
            user: "analyst".to_string(),
            password: "secret".to_string(),
            query_cache_limit: crate::config::DEFAULT_QUERY_CACHE_LIMIT,
        };
        let mut app = App::new(config, false);
        app.screen = Screen::Actions(ActionState {
            catalog: "memory".to_string(),
            schema: "default".to_string(),
            table: "users".to_string(),
            selected: crate::app::Action::TableView.index(),
            results: Some(ResultsState {
                query_buffer: "SELECT id, status FROM users".to_string(),
                query_cursor: 28,
                columns: vec!["id".to_string(), "status".to_string()],
                rows: vec![
                    vec!["1".to_string(), "active".to_string()],
                    vec!["2".to_string(), "pending".to_string()],
                    vec!["3".to_string(), "active".to_string()],
                    vec!["4".to_string(), "inactive".to_string()],
                ],
                scroll_v: std::cell::Cell::new(0),
                scroll_h: std::cell::Cell::new(0),
                selected_row: 0,
                selected_col: 1, // cursor on 'status' column
                ..Default::default()
            }),
            ..Default::default()
        });
        app
    }

    /// An All Table View grid (paginated) on a connected app, cursor on
    /// `status`.
    fn table_grid_app() -> App {
        let mut app = sample_app_with_results();
        app.trino_client =
            Some(crate::trino::client::TrinoClient::new("http://localhost:1", "t").unwrap());
        app.vertical_schema_cols = ["id", "status"]
            .iter()
            .enumerate()
            .map(|(i, name)| VerticalColumn {
                index: i + 1,
                name: name.to_string(),
                data_type: "varchar".to_string(),
                is_nullable: "YES".to_string(),
                key_meta: String::new(),
                description: String::new(),
            })
            .collect();
        if let Screen::Actions(a) = &mut app.screen {
            let res = a.results.as_mut().unwrap();
            res.is_paginated = true;
            res.catalog = "memory".to_string();
            res.schema = "default".to_string();
            res.table = "users".to_string();
            a.selected = crate::app::Action::AllTableView.index();
        }
        app
    }

    /// The modal for `status` on an All Table View whose value list was cut
    /// off at the limit, ready to search.
    fn truncated_modal_app() -> App {
        let mut app = table_grid_app();
        open_filter_modal(&mut app);
        column_values_loaded(
            &mut app,
            "memory",
            "default",
            "users",
            "status",
            Ok((all_statuses(), true)),
        );
        app
    }

    fn type_search(app: &mut App, text: &str) {
        handle_filter_modal_key(app, KeyEvent::from(KeyCode::Char('/')));
        for c in text.chars() {
            handle_filter_modal_key(app, KeyEvent::from(KeyCode::Char(c)));
        }
    }

    fn all_statuses() -> Vec<String> {
        ["active", "inactive", "pending", "suspended"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn a_table_grid_fetches_every_value_instead_of_using_the_loaded_rows() {
        let mut app = table_grid_app();

        let cmd = open_filter_modal(&mut app);
        assert!(matches!(
            cmd,
            Some(Command::FetchColumnValues { ref column, ref filters, .. })
                if column == "status" && filters.is_empty()
        ));
        let m = app.filter_modal.as_ref().unwrap();
        assert!(m.loading);
        assert!(
            m.values.is_empty(),
            "loaded rows must not be offered as if complete"
        );

        column_values_loaded(
            &mut app,
            "memory",
            "default",
            "users",
            "status",
            Ok((all_statuses(), false)),
        );
        let m = app.filter_modal.as_ref().unwrap();
        assert!(!m.loading);
        assert_eq!(m.values, all_statuses());
        assert_eq!(m.selected_values.len(), 4, "everything starts ticked");
        assert!(m.note.is_none());
    }

    #[test]
    fn fetched_values_are_remembered_for_the_next_open() {
        let mut app = table_grid_app();
        open_filter_modal(&mut app);
        column_values_loaded(
            &mut app,
            "memory",
            "default",
            "users",
            "status",
            Ok((all_statuses(), false)),
        );
        app.filter_modal = None;

        let cmd = open_filter_modal(&mut app);
        assert!(
            cmd.is_none(),
            "no second query for a column already fetched"
        );
        assert_eq!(app.filter_modal.as_ref().unwrap().values, all_statuses());
        assert!(!app.filter_modal.as_ref().unwrap().loading);
    }

    #[test]
    fn a_cut_off_list_says_so() {
        let mut app = table_grid_app();
        open_filter_modal(&mut app);
        column_values_loaded(
            &mut app,
            "memory",
            "default",
            "users",
            "status",
            Ok((all_statuses(), true)),
        );
        assert_eq!(
            app.filter_modal.as_ref().unwrap().note.as_deref(),
            Some("first 1,000 values only")
        );
        // ... and still does when reopened from the cache.
        app.filter_modal = None;
        open_filter_modal(&mut app);
        assert!(app.filter_modal.as_ref().unwrap().note.is_some());
    }

    #[test]
    fn a_failed_fetch_falls_back_to_the_loaded_rows_and_says_so() {
        let mut app = table_grid_app();
        open_filter_modal(&mut app);
        column_values_loaded(
            &mut app,
            "memory",
            "default",
            "users",
            "status",
            Err("boom".to_string()),
        );
        let m = app.filter_modal.as_ref().unwrap();
        assert!(!m.loading);
        assert_eq!(m.values, vec!["active", "inactive", "pending"]);
        assert!(m.note.as_deref().unwrap().contains("boom"));

        // Not remembered as complete: the next open tries again.
        app.filter_modal = None;
        assert!(open_filter_modal(&mut app).is_some());
    }

    #[test]
    fn an_earlier_selection_is_kept_when_the_full_list_arrives() {
        let mut app = table_grid_app();
        if let Screen::Actions(a) = &mut app.screen {
            a.results.as_mut().unwrap().column_filters.insert(
                "status".to_string(),
                ColumnFilter::Values(["pending".to_string()].into_iter().collect()),
            );
        }
        open_filter_modal(&mut app);
        column_values_loaded(
            &mut app,
            "memory",
            "default",
            "users",
            "status",
            Ok((all_statuses(), false)),
        );
        let m = app.filter_modal.as_ref().unwrap();
        assert_eq!(m.selected_values.len(), 1);
        assert!(m.selected_values.contains("pending"));
    }

    #[test]
    fn keys_do_nothing_but_cancel_while_values_load() {
        let mut app = table_grid_app();
        open_filter_modal(&mut app);

        for code in [
            KeyCode::Enter,
            KeyCode::Char(' '),
            KeyCode::Tab,
            KeyCode::Down,
        ] {
            assert!(handle_filter_modal_key(&mut app, KeyEvent::from(code)).is_none());
            assert!(
                app.filter_modal.is_some(),
                "{code:?} must not close or apply"
            );
        }
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(app.filter_modal.is_none());
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn a_late_answer_for_a_closed_modal_only_fills_the_cache() {
        let mut app = table_grid_app();
        open_filter_modal(&mut app);
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Esc));

        column_values_loaded(
            &mut app,
            "memory",
            "default",
            "users",
            "status",
            Ok((all_statuses(), false)),
        );
        assert!(app.filter_modal.is_none());
        assert!(
            open_filter_modal(&mut app).is_none(),
            "served from the cache"
        );
        assert_eq!(app.filter_modal.as_ref().unwrap().values, all_statuses());
    }

    #[test]
    fn table_view_partition_fetches_scoped_values_while_custom_sql_uses_loaded_rows() {
        let mut app = table_grid_app();
        if let Screen::Actions(a) = &mut app.screen {
            a.selected = crate::app::Action::TableView.index();
            if let Some(ref mut r) = a.results {
                r.filters = vec![("month(orderdate)".to_string(), "12".to_string())];
            }
        }
        let cmd = open_filter_modal(&mut app);
        assert!(matches!(
            cmd,
            Some(Command::FetchColumnValues { ref column, ref filters, .. })
                if column == "status" && filters == &vec![("month(orderdate)".to_string(), "12".to_string())]
        ));
        let m = app.filter_modal.as_ref().unwrap();
        assert!(m.loading);
        assert!(m.search_table);

        // Custom SQL or non-paginated views filter loaded rows only.
        app.filter_modal = None;
        if let Screen::Actions(a) = &mut app.screen {
            a.custom_sql = Some("SELECT * FROM users".to_string());
        }
        assert!(open_filter_modal(&mut app).is_none());
        let m2 = app.filter_modal.as_ref().unwrap();
        assert!(!m2.loading);
        assert!(!m2.search_table);
        assert_eq!(m2.values, vec!["active", "inactive", "pending"]);
    }

    #[test]
    fn enter_in_the_search_box_searches_the_table_when_the_list_was_cut_off() {
        let mut app = truncated_modal_app();
        type_search(&mut app, "susp_");
        let cmd = handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert!(matches!(
            cmd,
            Some(Command::SearchColumnValues { ref column, ref term, ref filters, .. })
                if column == "status" && term == "susp_" && filters.is_empty()
        ));
        let m = app.filter_modal.as_ref().unwrap();
        assert!(!m.is_searching, "the search box closes, the query stays");
        assert!(m.note.as_deref().unwrap().contains("searching"));
    }

    #[test]
    fn a_complete_list_or_another_view_never_searches_the_table() {
        // The list holds every value: searching it locally is already complete.
        let mut app = table_grid_app();
        open_filter_modal(&mut app);
        column_values_loaded(
            &mut app,
            "memory",
            "default",
            "users",
            "status",
            Ok((all_statuses(), false)),
        );
        type_search(&mut app, "zzz");
        assert!(handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter)).is_none());

        // Not the All Table View: the loaded rows are all there is.
        let mut app = table_grid_app();
        if let Screen::Actions(a) = &mut app.screen {
            a.selected = crate::app::Action::TableView.index();
        }
        open_filter_modal(&mut app);
        type_search(&mut app, "zzz");
        assert!(handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter)).is_none());
    }

    #[test]
    fn matches_found_in_the_table_join_the_list() {
        let mut app = truncated_modal_app();
        type_search(&mut app, "zz");
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));

        column_search_loaded(
            &mut app,
            "memory",
            "default",
            "users",
            "status",
            "zz",
            Ok((vec!["zzz-late".to_string()], false)),
        );
        let m = app.filter_modal.as_ref().unwrap();
        assert!(m.values.contains(&"zzz-late".to_string()));
        assert_eq!(m.filtered_indices().len(), 1, "the search still narrows it");
        assert_eq!(
            m.selected_values.len(),
            m.values.len(),
            "everything was ticked, so the match arrives ticked"
        );
        assert!(m.note.as_deref().unwrap().contains("1 match"));
        // The grid's own copy grew too, so "all ticked" is measured against it.
        if let Screen::Actions(a) = &app.screen {
            assert!(
                a.results.as_ref().unwrap().col_distinct_values["status"]
                    .contains(&"zzz-late".to_string())
            );
        }
    }

    #[test]
    fn matches_do_not_widen_a_selection_the_user_already_narrowed() {
        let mut app = truncated_modal_app();
        // Untick everything, then tick one.
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('a')));
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(' ')));
        type_search(&mut app, "zz");
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));

        column_search_loaded(
            &mut app,
            "memory",
            "default",
            "users",
            "status",
            "zz",
            Ok((vec!["zzz-late".to_string()], false)),
        );
        let m = app.filter_modal.as_ref().unwrap();
        assert!(m.values.contains(&"zzz-late".to_string()));
        assert!(!m.selected_values.contains("zzz-late"));
        assert_eq!(m.selected_values.len(), 1);
    }

    #[test]
    fn a_failed_table_search_keeps_the_list_and_says_so() {
        let mut app = truncated_modal_app();
        type_search(&mut app, "zz");
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));
        column_search_loaded(
            &mut app,
            "memory",
            "default",
            "users",
            "status",
            "zz",
            Err("boom".to_string()),
        );
        let m = app.filter_modal.as_ref().unwrap();
        assert_eq!(m.values, all_statuses());
        assert!(m.note.as_deref().unwrap().contains("boom"));
    }

    #[test]
    fn results_that_are_not_a_table_read_use_the_rows_they_have() {
        let mut app = table_grid_app();
        if let Screen::Actions(a) = &mut app.screen {
            a.results.as_mut().unwrap().is_paginated = false;
        }
        assert!(open_filter_modal(&mut app).is_none());
        let m = app.filter_modal.as_ref().unwrap();
        assert!(!m.loading);
        assert_eq!(m.values, vec!["active", "inactive", "pending"]);
    }

    /// Regression: the keys scrolled the list as if it always showed 10 rows,
    /// but on a short terminal the list area is smaller, so the cursor moved
    /// onto rows that were never drawn.
    #[test]
    fn the_cursor_stays_visible_when_the_modal_is_shorter_than_ten_rows() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = sample_app_with_results();
        if let Screen::Actions(a) = &mut app.screen {
            let res = a.results.as_mut().unwrap();
            res.rows = (0..60)
                .map(|i| vec![i.to_string(), format!("value{i:02}")])
                .collect();
        }
        open_filter_modal(&mut app);
        let mut term = Terminal::new(TestBackend::new(70, 18)).unwrap();
        let screen = |term: &mut Terminal<TestBackend>, app: &App| -> String {
            term.draw(|f| crate::tui::draw::ui(f, app)).unwrap();
            let buf = term.backend().buffer().clone();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf.cell((x, y)).unwrap().symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        screen(&mut term, &app);
        let rows = app.filter_modal.as_ref().unwrap().visible_rows.get();
        assert!(
            rows < 10,
            "this terminal must make the list shorter than 10 rows: {rows}"
        );

        for step in 1..=30 {
            handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('j')));
            let out = screen(&mut term, &app);
            let m = app.filter_modal.as_ref().unwrap();
            let matched = m.filtered_indices();
            let wanted = &m.values[matched[m.cursor]];
            assert!(
                out.contains(wanted.as_str()),
                "step {step}: cursor value {wanted} is not on screen (scroll {}, rows {rows}):\n{out}",
                m.scroll
            );
        }
        // and back up to the top, and jumping to the end
        for _ in 0..30 {
            handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('k')));
        }
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('G')));
        let out = screen(&mut term, &app);
        let m = app.filter_modal.as_ref().unwrap();
        assert!(out.contains(&m.values[m.values.len() - 1]), "{out}");
    }

    #[test]
    fn scroll_into_view_keeps_the_cursor_inside_the_window() {
        use crate::app::scroll_into_view;
        assert_eq!(scroll_into_view(0, 0, 5), 0);
        assert_eq!(scroll_into_view(4, 0, 5), 0);
        assert_eq!(scroll_into_view(5, 0, 5), 1);
        assert_eq!(scroll_into_view(2, 6, 5), 2, "cursor above the window");
        assert_eq!(scroll_into_view(9, 3, 5), 5);
        assert_eq!(
            scroll_into_view(3, 0, 0),
            3,
            "a zero-row window counts as one"
        );
    }

    #[test]
    fn test_open_filter_modal_populates_values_and_defaults_all_selected() {
        let mut app = sample_app_with_results();
        open_filter_modal(&mut app);

        assert!(matches!(app.mode, Mode::FilterModal));
        let modal = app
            .filter_modal
            .as_ref()
            .expect("filter modal should be open");
        assert_eq!(modal.column_index, 1);
        assert_eq!(modal.column_name, "status");
        assert_eq!(modal.values, vec!["active", "inactive", "pending"]);
        assert_eq!(modal.selected_values.len(), 3);
        assert!(modal.selected_values.contains("active"));
        assert!(modal.selected_values.contains("inactive"));
        assert!(modal.selected_values.contains("pending"));
        assert_eq!(modal.cursor, 0);
    }

    #[test]
    fn test_filter_modal_keys_navigation_and_toggle() {
        let mut app = sample_app_with_results();
        open_filter_modal(&mut app);

        // Move down: cursor moves from 0 to 1
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(app.filter_modal.as_ref().unwrap().cursor, 1);

        // Toggle at cursor 1 ("inactive")
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(' ')));
        assert!(
            !app.filter_modal
                .as_ref()
                .unwrap()
                .selected_values
                .contains("inactive")
        );
        assert!(
            app.filter_modal
                .as_ref()
                .unwrap()
                .selected_values
                .contains("active")
        );
        assert!(
            app.filter_modal
                .as_ref()
                .unwrap()
                .selected_values
                .contains("pending")
        );

        // Toggle again to re-enable
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(' ')));
        assert!(
            app.filter_modal
                .as_ref()
                .unwrap()
                .selected_values
                .contains("inactive")
        );

        // 'a' toggles all off when all are selected
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('a')));
        assert!(
            app.filter_modal
                .as_ref()
                .unwrap()
                .selected_values
                .is_empty()
        );

        // 'a' toggles all on when none are selected
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('a')));
        assert_eq!(app.filter_modal.as_ref().unwrap().selected_values.len(), 3);

        // 'G' moves to bottom, 'g' moves to top
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('G')));
        assert_eq!(app.filter_modal.as_ref().unwrap().cursor, 2);
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('g')));
        assert_eq!(app.filter_modal.as_ref().unwrap().cursor, 0);

        // Esc cancels without applying
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(app.filter_modal.is_none());
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[test]
    fn test_apply_filter_modal_updates_rows_and_query() {
        let mut app = sample_app_with_results();
        open_filter_modal(&mut app);

        // Deselect "inactive" and "pending", leaving only "active"
        // Cursor 0 is "active". Move to cursor 1 ("inactive") and toggle off
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('j')));
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(' ')));
        // Move to cursor 2 ("pending") and toggle off
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('j')));
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(' ')));

        // Apply with Enter
        let cmd = handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert!(cmd.is_none()); // app.trino_client is None
        assert!(app.filter_modal.is_none());
        assert!(matches!(app.mode, Mode::Normal));

        let Screen::Actions(action_state) = &app.screen else {
            panic!("expected actions screen");
        };
        let res = action_state.results.as_ref().unwrap();

        // Should filter rows to only active (id 1 and 3)
        assert_eq!(res.rows.len(), 2);
        assert_eq!(res.rows[0], vec!["1", "active"]);
        assert_eq!(res.rows[1], vec!["3", "active"]);

        // Query buffer should be updated with WHERE clause
        assert_eq!(
            res.query_buffer,
            "SELECT id, status FROM users WHERE \"status\" = 'active'"
        );
        assert_eq!(
            action_state.query_buffer,
            "SELECT id, status FROM users WHERE \"status\" = 'active'"
        );
    }

    #[test]
    fn test_reselecting_all_values_clears_filter_and_restores_rows() {
        let mut app = sample_app_with_results();
        open_filter_modal(&mut app);

        // Deselect "inactive"
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('j')));
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(' ')));
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));

        let Screen::Actions(action_state) = &app.screen else {
            panic!("expected actions screen");
        };
        let res = action_state.results.as_ref().unwrap();
        assert_eq!(res.rows.len(), 3);

        // Open modal again
        open_filter_modal(&mut app);
        // Toggle "inactive" back on
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('j')));
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(' ')));
        // Apply with Enter
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));

        let Screen::Actions(action_state) = &app.screen else {
            panic!("expected actions screen");
        };
        let res = action_state.results.as_ref().unwrap();
        // All 4 rows restored
        assert_eq!(res.rows.len(), 4);
        assert_eq!(res.query_buffer, "SELECT id, status FROM users");
    }

    #[test]
    fn test_search_then_a_deselects_entire_list_not_just_visible() {
        let mut app = sample_app_with_results();
        open_filter_modal(&mut app);

        // Values: "active", "inactive", "pending" (all 3 selected)
        assert_eq!(app.filter_modal.as_ref().unwrap().selected_values.len(), 3);

        // Search for "inactive" to limit visible results
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('/')));
        for c in "inactive".chars() {
            handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(c)));
        }
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));

        let m = app.filter_modal.as_ref().unwrap();
        assert_eq!(m.filtered_indices().len(), 1); // Only "inactive" is visible

        // Press 'a' to filter out
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('a')));

        // Must deselect all values across the ENTIRE list, not just "inactive"
        let m = app.filter_modal.as_ref().unwrap();
        assert!(
            m.selected_values.is_empty(),
            "expected entire list to be deselected, but had {:?}",
            m.selected_values
        );

        // Press 'a' again to select all values across the entire list
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('a')));
        let m = app.filter_modal.as_ref().unwrap();
        assert_eq!(m.selected_values.len(), 3);
    }

    #[test]
    fn test_is_numeric_column_detection() {
        // Values based
        assert!(is_numeric_column(
            "num",
            &[],
            &["1".to_string(), "2".to_string(), "3.5".to_string()]
        ));
        assert!(!is_numeric_column(
            "txt",
            &[],
            &["foo".to_string(), "bar".to_string()]
        ));
        assert!(!is_numeric_column("empty", &[], &[]));
        assert!(is_numeric_column(
            "with_null",
            &[],
            &["null".to_string(), "10".to_string()]
        ));

        // Schema based
        let schema_col = VerticalColumn {
            index: 0,
            name: "price".to_string(),
            data_type: "decimal(10, 2)".to_string(),
            is_nullable: "YES".to_string(),
            key_meta: String::new(),
            description: String::new(),
        };
        assert!(is_numeric_column("price", &[schema_col], &[]));

        let text_col = VerticalColumn {
            index: 0,
            name: "price".to_string(),
            data_type: "varchar".to_string(),
            is_nullable: "YES".to_string(),
            key_meta: String::new(),
            description: String::new(),
        };
        assert!(!is_numeric_column("price", &[text_col], &[]));
    }

    #[test]
    fn test_numeric_filter_all_operators() {
        // Test <, <=, >, >=, = on column "id" (values 1, 2, 3, 4)
        for (target_op_keys, input_str, expected_rows, expected_sql_op) in [
            (vec![KeyCode::Char('<')], "3", vec!["1", "2"], "<"),
            (
                vec![KeyCode::Char('<'), KeyCode::Right],
                "2",
                vec!["1", "2"],
                "<=",
            ),
            (vec![KeyCode::Char('>')], "2", vec!["3", "4"], ">"),
            (
                vec![KeyCode::Char('>'), KeyCode::Right],
                "3",
                vec!["3", "4"],
                ">=",
            ),
            (vec![KeyCode::Char('=')], "2", vec!["2"], "="),
        ] {
            let mut app = sample_app_with_results();
            // Cursor on column 0 ("id")
            if let Screen::Actions(ref mut a) = app.screen {
                a.results.as_mut().unwrap().selected_col = 0;
            }
            open_filter_modal(&mut app);
            assert!(app.filter_modal.as_ref().unwrap().is_numeric_col);

            // Switch to Numeric mode via Tab
            handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Tab));
            assert_eq!(app.filter_modal.as_ref().unwrap().mode, FilterMode::Numeric);

            // Select operator via key sequence
            for k in target_op_keys {
                handle_filter_modal_key(&mut app, KeyEvent::from(k));
            }

            // Type number into value input
            for c in input_str.chars() {
                handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(c)));
            }

            // Apply with Enter
            handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));
            assert!(app.filter_modal.is_none());

            let Screen::Actions(action_state) = &app.screen else {
                panic!("expected actions screen");
            };
            let res = action_state.results.as_ref().unwrap();
            let row_ids: Vec<&str> = res.rows.iter().map(|r| r[0].as_str()).collect();
            assert_eq!(
                row_ids, expected_rows,
                "mismatch for op {}",
                expected_sql_op
            );
            assert_eq!(
                res.query_buffer,
                format!("SELECT id, status FROM users WHERE \"id\" {expected_sql_op} {input_str}")
            );
        }
    }

    #[test]
    fn test_numeric_filter_search_box_shorthand() {
        let mut app = sample_app_with_results();
        if let Screen::Actions(ref mut a) = app.screen {
            a.results.as_mut().unwrap().selected_col = 0; // "id" column
        }
        open_filter_modal(&mut app);

        // In Values mode, enter search mode:
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('/')));
        for c in "> 2".chars() {
            handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(c)));
        }
        // Press Enter to apply
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));

        let Screen::Actions(action_state) = &app.screen else {
            panic!("expected actions screen");
        };
        let res = action_state.results.as_ref().unwrap();
        let row_ids: Vec<&str> = res.rows.iter().map(|r| r[0].as_str()).collect();
        assert_eq!(row_ids, vec!["3", "4"]);
        assert_eq!(
            res.query_buffer,
            "SELECT id, status FROM users WHERE \"id\" > 2"
        );
    }

    #[test]
    fn test_numeric_filter_reopen_and_clear() {
        let mut app = sample_app_with_results();
        if let Screen::Actions(ref mut a) = app.screen {
            a.results.as_mut().unwrap().selected_col = 0;
        }
        open_filter_modal(&mut app);
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Tab));
        for c in "2".chars() {
            handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(c)));
        }
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));

        // Reopen modal: should be in Numeric mode with op Lt and value "2"
        open_filter_modal(&mut app);
        let m = app.filter_modal.as_ref().unwrap();
        assert_eq!(m.mode, FilterMode::Numeric);
        assert_eq!(m.numeric_op, NumericOp::Lt);
        assert_eq!(m.numeric_input, "2");

        // Clear filter with 'c' then Enter
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('c')));
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));

        let Screen::Actions(action_state) = &app.screen else {
            panic!("expected actions screen");
        };
        let res = action_state.results.as_ref().unwrap();
        assert_eq!(res.rows.len(), 4);
        assert_eq!(res.query_buffer, "SELECT id, status FROM users");
        assert!(!res.column_filters.contains_key("id"));
    }

    #[test]
    fn test_numeric_filter_operator_cycling() {
        let mut app = sample_app_with_results();
        if let Screen::Actions(ref mut a) = app.screen {
            a.results.as_mut().unwrap().selected_col = 0;
        }
        open_filter_modal(&mut app);
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Tab));

        // Default op is Lt (<)
        assert_eq!(app.filter_modal.as_ref().unwrap().numeric_op, NumericOp::Lt);

        // Move to operator and cycle right
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('k')));
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Right));
        assert_eq!(
            app.filter_modal.as_ref().unwrap().numeric_op,
            NumericOp::Lte
        );

        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Right));
        assert_eq!(app.filter_modal.as_ref().unwrap().numeric_op, NumericOp::Gt);

        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Right));
        assert_eq!(
            app.filter_modal.as_ref().unwrap().numeric_op,
            NumericOp::Gte
        );

        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Right));
        assert_eq!(app.filter_modal.as_ref().unwrap().numeric_op, NumericOp::Eq);

        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Right));
        assert_eq!(
            app.filter_modal.as_ref().unwrap().numeric_op,
            NumericOp::Neq
        );

        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Right));
        assert_eq!(app.filter_modal.as_ref().unwrap().numeric_op, NumericOp::Lt);

        // Cycle left
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Left));
        assert_eq!(
            app.filter_modal.as_ref().unwrap().numeric_op,
            NumericOp::Neq
        );
    }

    #[test]
    fn test_numeric_filter_direct_typing_compound_operators() {
        let mut app = sample_app_with_results();
        if let Screen::Actions(ref mut a) = app.screen {
            a.results.as_mut().unwrap().selected_col = 0; // "id" column
        }
        open_filter_modal(&mut app);
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Tab)); // Switch to numeric

        // Type "<= 2" directly: '<', '=', '2'
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('<')));
        assert_eq!(app.filter_modal.as_ref().unwrap().numeric_op, NumericOp::Lt);
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('=')));
        assert_eq!(
            app.filter_modal.as_ref().unwrap().numeric_op,
            NumericOp::Lte
        );
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('2')));
        assert_eq!(app.filter_modal.as_ref().unwrap().numeric_input, "2");

        // Apply
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert!(app.filter_modal.is_none());

        let Screen::Actions(action_state) = &app.screen else {
            panic!("expected actions screen");
        };
        let res = action_state.results.as_ref().unwrap();
        let row_ids: Vec<&str> = res.rows.iter().map(|r| r[0].as_str()).collect();
        assert_eq!(row_ids, vec!["1", "2"]);
        assert_eq!(
            res.query_buffer,
            "SELECT id, status FROM users WHERE \"id\" <= 2"
        );
    }

    #[test]
    fn test_numeric_filter_direct_typing_neq_operator() {
        let mut app = sample_app_with_results();
        if let Screen::Actions(ref mut a) = app.screen {
            a.results.as_mut().unwrap().selected_col = 0; // "id" column
        }
        open_filter_modal(&mut app);
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Tab)); // Switch to numeric

        // Type "!= 2" directly: '!', '=', '2'
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('!')));
        assert_eq!(
            app.filter_modal.as_ref().unwrap().numeric_op,
            NumericOp::Neq
        );
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('=')));
        assert_eq!(
            app.filter_modal.as_ref().unwrap().numeric_op,
            NumericOp::Neq
        );
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('2')));
        assert_eq!(app.filter_modal.as_ref().unwrap().numeric_input, "2");

        // Apply
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));
        assert!(app.filter_modal.is_none());

        let Screen::Actions(action_state) = &app.screen else {
            panic!("expected actions screen");
        };
        let res = action_state.results.as_ref().unwrap();
        let row_ids: Vec<&str> = res.rows.iter().map(|r| r[0].as_str()).collect();
        assert_eq!(row_ids, vec!["1", "3", "4"]);
        assert_eq!(
            res.query_buffer,
            "SELECT id, status FROM users WHERE \"id\" != 2"
        );
    }

    #[test]
    fn test_numeric_filter_esc_dismisses_immediately() {
        let mut app = sample_app_with_results();
        open_filter_modal(&mut app);
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Tab));
        assert!(app.filter_modal.is_some());
        assert_eq!(app.mode, Mode::FilterModal);

        // Pressing Esc once must close the modal immediately and restore Mode::Normal
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(app.filter_modal.is_none());
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn test_filter_modal_key_sync_guard_recovers_desynced_mode() {
        let mut app = sample_app_with_results();
        open_filter_modal(&mut app);
        assert!(app.filter_modal.is_some());

        // Simulate an external mode desynchronization (e.g. mouse click or bug)
        app.mode = Mode::Normal;

        // handle_key_sync should detect app.filter_modal.is_some() and route Esc to filter modal
        crate::tui::handler::handle_key_sync(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(
            app.filter_modal.is_none(),
            "Filter modal must be closed by Esc"
        );
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn test_filter_modal_values_mode_esc_behavior() {
        let mut app = sample_app_with_results();
        open_filter_modal(&mut app);

        // In values mode, enter search mode
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('/')));
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('a')));
        assert!(app.filter_modal.as_ref().unwrap().is_searching);
        assert_eq!(app.filter_modal.as_ref().unwrap().search_query, "a");

        // Esc clears search query and exits search mode
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(!app.filter_modal.as_ref().unwrap().is_searching);
        assert!(app.filter_modal.as_ref().unwrap().search_query.is_empty());
        assert!(app.filter_modal.is_some());

        // Next Esc immediately closes the modal
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Esc));
        assert!(app.filter_modal.is_none());
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn test_filter_modal_copy_in_numeric_and_values_search() {
        let mut app = sample_app_with_results();
        open_filter_modal(&mut app);

        // Values search mode: Ctrl+C / Super+C copies search_query without appending 'c'
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('/')));
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char('a')));
        handle_filter_modal_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), crossterm::event::KeyModifiers::CONTROL),
        );
        assert_eq!(app.filter_modal.as_ref().unwrap().search_query, "a");
        assert_eq!(
            app.copied_toast.as_ref().map(|(s, _)| s.as_str()),
            Some("a")
        );

        // Numeric mode: Super+C / Ctrl+C copies numeric_input without clearing it
        app.copied_toast = None;
        if let Some(ref mut m) = app.filter_modal {
            m.mode = FilterMode::Numeric;
            m.numeric_input = "42".to_string();
        }
        handle_filter_modal_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), crossterm::event::KeyModifiers::SUPER),
        );
        assert_eq!(app.filter_modal.as_ref().unwrap().numeric_input, "42");
        assert_eq!(
            app.copied_toast.as_ref().map(|(s, _)| s.as_str()),
            Some("42")
        );
    }

    #[test]
    fn test_filter_modal_text_mode_switches_and_applies_full_dataset_sql() {
        let mut app = table_grid_app();
        open_filter_modal(&mut app);

        // Tab switches string column from Values to Text mode
        handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Tab));
        assert_eq!(app.filter_modal.as_ref().unwrap().mode, FilterMode::Text);

        for ch in "pend".chars() {
            handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Char(ch)));
        }
        assert_eq!(app.filter_modal.as_ref().unwrap().text_input, "pend");

        let cmd = handle_filter_modal_key(&mut app, KeyEvent::from(KeyCode::Enter));
        let Some(Command::ExecuteQuery { query, .. }) = cmd else {
            panic!("expected ExecuteQuery");
        };
        assert!(
            query.contains("lower(CAST(\"status\" AS VARCHAR)) LIKE '%pend%'"),
            "expected LIKE predicate in query: {query}"
        );
    }
}
