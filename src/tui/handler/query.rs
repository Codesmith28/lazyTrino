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

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::*;

use super::Command;

pub fn extract_from_tables(sql: &str) -> Vec<String> {
    let mut tables = Vec::new();
    let tokens: Vec<&str> = sql.split_whitespace().collect();
    let mut i = 0;
    while i < tokens.len() {
        let upper = tokens[i].to_uppercase();
        let is_table_intro = upper == "FROM"
            || upper == "JOIN"
            || upper == "TABLE"
            || upper == "FOR"
            || upper == "DESCRIBE"
            || upper == "DESC";
        if is_table_intro && i + 1 < tokens.len() {
            let next_token = tokens[i + 1];
            if !next_token.starts_with('(') {
                let clean_table =
                    next_token.trim_matches(|c| c == ',' || c == ';' || c == '(' || c == ')');
                let clean_upper = clean_table.to_uppercase();
                let sql_keywords = [
                    "SELECT", "WHERE", "GROUP", "HAVING", "ORDER", "LIMIT", "JOIN", "LEFT",
                    "RIGHT", "INNER", "OUTER", "CROSS", "FULL", "ON", "USING", "AS", "TABLE",
                    "FROM", "FOR", "VIEW",
                ];
                if !clean_table.is_empty() && !sql_keywords.contains(&clean_upper.as_str()) {
                    tables.push(clean_table.to_string());
                }
            }
        }
        i += 1;
    }
    tables
}

fn skip_leading_sql_comments_and_ws(mut input: &str) -> &str {
    loop {
        let trimmed = input.trim_start();
        if let Some(after_line) = trimmed.strip_prefix("--") {
            match after_line.find('\n') {
                Some(idx) => input = &after_line[idx + 1..],
                None => return "",
            }
        } else if let Some(after_block) = trimmed.strip_prefix("/*") {
            match after_block.find("*/") {
                Some(idx) => input = &after_block[idx + 2..],
                None => return "",
            }
        } else {
            return trimmed;
        }
    }
}

fn leading_sql_keyword(input: &str) -> Option<(String, &str)> {
    let rest = skip_leading_sql_comments_and_ws(input);
    let first_end = rest.find(|c: char| c.is_whitespace() || c == '(')?;
    let keyword = &rest[..first_end];
    let after = &rest[first_end..];
    if keyword.is_empty() || after.trim().is_empty() {
        return None;
    }
    Some((keyword.to_ascii_uppercase(), after))
}

/// Returns true when the search bar text is an executable SQL statement
/// rather than a catalog/schema/table substring filter.
pub fn is_sql_query(input: &str) -> bool {
    let Some((kw, _)) = leading_sql_keyword(input) else {
        return false;
    };
    matches!(
        kw.as_str(),
        "SELECT" | "WITH" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "VALUES" | "TABLE"
    )
}

fn strip_sql_identifier_quotes(part: &str) -> Option<String> {
    let trimmed = part.trim();
    if trimmed.is_empty() {
        return None;
    }
    for quote in ['"', '`', '\''] {
        if trimmed.len() >= 2 && trimmed.starts_with(quote) && trimmed.ends_with(quote) {
            let inner = &trimmed[1..trimmed.len() - 1];
            if inner.is_empty() {
                return None;
            }
            let escaped = format!("{quote}{quote}");
            return Some(inner.replace(&escaped, &quote.to_string()));
        }
    }
    Some(trimmed.to_string())
}

fn split_qualified_identifier(ident: &str) -> Option<Vec<String>> {
    let clean = ident.trim().trim_end_matches(';').trim();
    if clean.is_empty() {
        return None;
    }
    let mut raw_parts = Vec::new();
    let mut start = 0usize;
    let mut in_quote: Option<char> = None;
    let chars: Vec<(usize, char)> = clean.char_indices().collect();
    let mut idx = 0usize;
    while idx < chars.len() {
        let (byte_i, ch) = chars[idx];
        match in_quote {
            Some(q) if ch == q => {
                if idx + 1 < chars.len() && chars[idx + 1].1 == q {
                    idx += 2;
                    continue;
                }
                in_quote = None;
            }
            Some(_) => {}
            None if matches!(ch, '"' | '`' | '\'') => {
                in_quote = Some(ch);
            }
            None if ch == '.' => {
                raw_parts.push(&clean[start..byte_i]);
                start = byte_i + 1;
            }
            None => {}
        }
        idx += 1;
    }
    raw_parts.push(&clean[start..]);

    let mut out = Vec::with_capacity(raw_parts.len());
    for part in raw_parts {
        out.push(strip_sql_identifier_quotes(part)?);
    }
    Some(out)
}

/// Resolves an unambiguous `(catalog, schema, table)` scope for a SQL query
/// launched from a Phase 1 browser screen, or `("", "", "")` for ad-hoc SQL
/// (`SELECT 1`, `SHOW CATALOGS`, `WITH` CTEs, multi-table `JOIN`, `VALUES`,
/// `EXPLAIN`, or unqualified tables when catalog/schema aren't in scope).
pub fn resolve_query_target(sql: &str, screen: &Screen) -> (String, String, String) {
    if let Some((kw, _)) = leading_sql_keyword(sql)
        && matches!(kw.as_str(), "WITH" | "SHOW" | "VALUES" | "EXPLAIN")
    {
        return (String::new(), String::new(), String::new());
    }

    let tables = extract_from_tables(sql);
    if tables.len() != 1 {
        return (String::new(), String::new(), String::new());
    }

    let Some(parts) = split_qualified_identifier(&tables[0]) else {
        return (String::new(), String::new(), String::new());
    };

    match parts.as_slice() {
        [cat, sch, tbl] => (cat.clone(), sch.clone(), tbl.clone()),
        [sch, tbl] => match screen {
            Screen::Schema(s) => (s.catalog.clone(), sch.clone(), tbl.clone()),
            Screen::Table(t) => (t.catalog.clone(), sch.clone(), tbl.clone()),
            _ => (String::new(), String::new(), String::new()),
        },
        [tbl] => match screen {
            Screen::Table(t) => (t.catalog.clone(), t.schema.clone(), tbl.clone()),
            _ => (String::new(), String::new(), String::new()),
        },
        _ => (String::new(), String::new(), String::new()),
    }
}

pub fn validate_and_build_query(
    user_input: &str,
    catalog: &str,
    schema: &str,
    table: &str,
) -> Result<String, String> {
    let trimmed = user_input.trim();
    if catalog.is_empty() || schema.is_empty() || table.is_empty() {
        if trimmed.is_empty() {
            return Err("Invalid query: Please enter a SQL query to run.".to_string());
        }
        return Ok(trimmed.to_string());
    }
    if trimmed.is_empty() {
        return Ok(crate::trino::queries::page_query(
            catalog, schema, table, 0, 100,
        ));
    }

    let full_target = format!("{catalog}.{schema}.{table}").to_lowercase();
    let schema_target = format!("{schema}.{table}").to_lowercase();
    let table_target = table.to_lowercase();

    let extracted_tables = extract_from_tables(trimmed);

    if extracted_tables.is_empty() {
        let lower = trimmed.to_lowercase();
        let stripped_lower = lower.replace(['"', '`', '\''], "");
        if stripped_lower.contains(&full_target)
            || stripped_lower.contains(&schema_target)
            || stripped_lower.contains(&table_target)
        {
            return Ok(trimmed.to_string());
        }

        return Err(format!(
            "Invalid query: Please enter a full SQL query targeting table '{table}' (e.g. SELECT * FROM {table} WHERE ...)."
        ));
    }

    for t in &extracted_tables {
        let normalized = t.replace(['"', '`', '\''], "").to_lowercase();
        let matches_table =
            normalized == table_target || normalized == schema_target || normalized == full_target;
        if !matches_table {
            return Err(format!(
                "Query targets table '{}', but current view scope is '{}.{}.{}'. Queries in this view must operate on table '{}'.",
                t, catalog, schema, table, table
            ));
        }
    }

    Ok(trimmed.to_string())
}

fn launch_sql_from_search(app: &mut App) -> Option<Command> {
    let sql = app.search_query.trim().to_string();
    if sql.is_empty() {
        return None;
    }

    super::navigation::sync_list_selected_to_app(app);
    let (catalog, schema, table) = resolve_query_target(&sql, &app.screen);
    app.navigation_stack.push(app.screen.clone());

    app.search_query.clear();
    app.search_pane = None;
    app.search_all_selected = false;
    app.help_scroll = 0;
    app.mode = Mode::Normal;

    let res = ResultsState {
        loading: true,
        catalog: catalog.clone(),
        schema: schema.clone(),
        table: table.clone(),
        query_buffer: sql.clone(),
        query_cursor: sql.len(),
        is_paginated: false,
        has_more_rows: false,
        ..Default::default()
    };
    res.query_editor
        .sync_from_buffer(&res.query_buffer, res.query_cursor);

    let state = ActionState {
        catalog: catalog.clone(),
        schema: schema.clone(),
        table: table.clone(),
        selected: Action::TableView.index(),
        results: Some(res),
        custom_sql: Some(sql.clone()),
        query_buffer: sql.clone(),
        query_cursor: sql.len(),
        ..Default::default()
    };

    app.partition_tree_lines.clear();
    app.partition_scroll = 0;
    app.partition_scroll_h = 0;
    app.vertical_schema_cols.clear();
    app.schema_scroll = 0;
    app.main_panel_pct = 15;
    app.set_active_panel(ActivePanel::MainViewer);
    app.set_screen(Screen::Actions(state));

    Some(Command::ExecuteQuery {
        fresh: false,
        query: sql,
        is_paginated: false,
        catalog,
        schema,
        table,
        filters: Vec::new(),
    })
}

pub(super) fn handle_search_paste(app: &mut App, raw: &str) {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let text = normalized.trim_end_matches('\n');
    if text.is_empty() {
        return;
    }
    if app.search_all_selected {
        app.search_query.clear();
        app.search_all_selected = false;
    }
    app.search_query.push_str(text);
    app.bind_search_to_pane();
    app.help_scroll = 0;
    super::navigation::reset_list_selected_for_search(app);
}

pub(super) fn handle_query_paste(app: &mut App, raw: &str) {
    if let Some(state) = active_query_state_mut(app) {
        state.query_editor.paste(raw);
        let (text, cursor) = state.query_editor.text_and_cursor();
        if text != state.query_buffer {
            state.invalid_query_error = None;
        }
        state.query_buffer = text;
        state.query_cursor = cursor;
    }
    sync_action_query_from_results(app);
}

pub(super) fn handle_search_mode(app: &mut App, key: KeyEvent) -> Option<Command> {
    let cmd_mod = key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);

    if cmd_mod {
        match key.code {
            KeyCode::Char('a') | KeyCode::Char('A') => {
                app.search_all_selected = !app.search_query.is_empty();
                return None;
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                if !app.search_query.is_empty() {
                    copy_to_clipboard(&app.search_query);
                    app.copied_toast = Some((
                        app.search_query.chars().take(30).collect(),
                        std::time::Instant::now(),
                    ));
                }
                return None;
            }
            KeyCode::Char('v') | KeyCode::Char('V') => {
                if let Some(text) = paste_from_clipboard() {
                    handle_search_paste(app, &text);
                }
                return None;
            }
            _ => {}
        }
    }

    if let Some(kind) = super::text_edit::deletion(&key) {
        if app.search_all_selected {
            app.search_query.clear();
            app.search_all_selected = false;
        } else {
            super::text_edit::delete_back(&mut app.search_query, kind);
        }
        if app.search_query.is_empty() {
            app.search_pane = None;
        }
        app.help_scroll = 0;
        super::navigation::reset_list_selected_for_search(app);
        return None;
    }

    if key.code == KeyCode::Delete {
        if app.search_all_selected {
            app.search_query.clear();
            app.search_pane = None;
            app.search_all_selected = false;
            app.help_scroll = 0;
            super::navigation::reset_list_selected_for_search(app);
        }
        return None;
    }

    match key.code {
        KeyCode::Char(c)
            if !c.is_ascii_control()
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT) =>
        {
            if app.search_all_selected {
                app.search_query.clear();
                app.search_all_selected = false;
            }
            app.search_query.push(c);
            app.bind_search_to_pane();
            app.help_scroll = 0;
            super::navigation::reset_list_selected_for_search(app);
        }
        KeyCode::Esc => {
            app.search_query.clear();
            app.search_pane = None;
            app.search_all_selected = false;
            app.help_scroll = 0;
            super::navigation::reset_list_selected_for_search(app);
            app.mode = Mode::Normal;
            app.set_active_panel(ActivePanel::MainViewer);
        }
        code if is_enter_key(code) => {
            app.search_all_selected = false;
            if matches!(
                app.screen,
                Screen::Catalog(_) | Screen::Schema(_) | Screen::Table(_)
            ) && is_sql_query(&app.search_query)
            {
                return launch_sql_from_search(app);
            }
            app.mode = Mode::Normal;
            app.set_active_panel(ActivePanel::MainViewer);
        }
        _ => {
            app.search_all_selected = false;
        }
    }
    None
}

fn is_enter_key(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::Enter | KeyCode::Char('\r') | KeyCode::Char('\n')
    )
}

pub(crate) fn try_copy_to_clipboard(text: &str) -> Result<(), String> {
    let mut board = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    board.set_text(text).map_err(|e| e.to_string())
}

pub(crate) fn copy_to_clipboard(text: &str) {
    let _ = try_copy_to_clipboard(text);
}

pub(super) fn paste_from_clipboard() -> Option<String> {
    if let Ok(mut board) = arboard::Clipboard::new() {
        board.get_text().ok()
    } else {
        None
    }
}

pub(super) fn active_query_state_mut(app: &mut App) -> Option<&mut ResultsState> {
    match &mut app.screen {
        Screen::Actions(action_state) => {
            if action_state.results.is_none() {
                let is_paginated = matches!(
                    ACTIONS.get(action_state.selected).map(|(_, _, a)| a),
                    Some(Action::TableView | Action::AllTableView)
                );
                let res = ResultsState {
                    query_buffer: action_state.query_buffer.clone(),
                    query_cursor: action_state.query_cursor,
                    catalog: action_state.catalog.clone(),
                    schema: action_state.schema.clone(),
                    table: action_state.table.clone(),
                    is_paginated,
                    ..Default::default()
                };
                res.query_editor
                    .sync_from_buffer(&res.query_buffer, res.query_cursor);
                action_state.results = Some(res);
            } else if let Some(ref mut res) = action_state.results
                && res.query_buffer.is_empty()
                && !action_state.query_buffer.is_empty()
            {
                res.query_buffer = action_state.query_buffer.clone();
                res.query_cursor = action_state.query_cursor;
                res.query_editor
                    .sync_from_buffer(&res.query_buffer, res.query_cursor);
            }
            action_state.results.as_mut()
        }
        _ => None,
    }
}

pub(super) fn active_query_buffer(app: &App) -> Option<String> {
    match &app.screen {
        Screen::Actions(action_state) => {
            let is_partitions_or_schema = matches!(
                crate::app::ACTIONS
                    .get(action_state.selected)
                    .map(|(_, _, a)| a),
                Some(crate::app::Action::Partitions | crate::app::Action::Schema)
            );
            if !is_partitions_or_schema && let Some(ref res) = action_state.results {
                Some(res.query_buffer.clone())
            } else {
                Some(action_state.query_buffer.clone())
            }
        }
        _ => None,
    }
}

pub(super) fn sync_action_query_from_results(app: &mut App) {
    if let Screen::Actions(ref mut a) = app.screen
        && let Some(ref r) = a.results
    {
        a.query_buffer = r.query_buffer.clone();
        a.query_cursor = r.query_cursor;
    }
}

pub(super) fn query_bar_layout(
    app: &App,
    term_width: u16,
    term_height: u16,
) -> Option<(u16, u16, u16, u16, usize)> {
    let query_buf = active_query_buffer(app)?;
    let bottom_y = term_height.saturating_sub(7);
    if bottom_y == 0 {
        return None;
    }

    let menu_pct = app.actions_panel_pct.clamp(10, 60);
    let query_x = ((term_width as u32 * menu_pct as u32) / 100) as u16;
    let query_width = term_width.saturating_sub(query_x);
    let inner_w = query_width.saturating_sub(2).max(1) as usize;
    let query_height = crate::tui::draw::query_bar_height(
        &query_buf,
        inner_w,
        matches!(app.mode, Mode::QueryInput),
    );

    if query_height > bottom_y {
        return None;
    }

    Some((query_x, 0, query_width, query_height, inner_w))
}

/// Opens the query panel in a fresh insert session (a click on the panel while
/// it is already open keeps the current vim mode).
pub(super) fn begin_query_input(app: &mut App) {
    if app.mode != Mode::QueryInput
        && let Some(state) = active_query_state_mut(app)
    {
        state
            .query_editor
            .reset_insert_session(&state.query_buffer, state.query_cursor);
        let (text, cursor) = state.query_editor.text_and_cursor();
        state.query_buffer = text;
        state.query_cursor = cursor;
    }
    app.mode = Mode::QueryInput;
}

pub(super) fn handle_query_input_mode(app: &mut App, key: KeyEvent) -> Option<Command> {
    let mut copied_text = None;
    let mut exit_mode = false;
    let mut command = None;
    let mut ran_custom_sql = None;
    let editor_width = {
        let (w, h) = crossterm::terminal::size().unwrap_or((120, 40));
        query_bar_layout(app, w, h)
            .map(|l| {
                l.4.saturating_sub(crate::tui::draw::QUERY_PROMPT_WIDTH)
                    .max(1)
            })
            .unwrap_or(73)
    };

    {
        let Some(state) = active_query_state_mut(app) else {
            app.mode = Mode::Normal;
            return None;
        };
        state
            .query_editor
            .sync_from_buffer(&state.query_buffer, state.query_cursor);

        if is_enter_key(key.code) {
            let (input, _) = state.query_editor.text_and_cursor();
            let cat = state.catalog.clone();
            let sch = state.schema.clone();
            let tbl = state.table.clone();
            let is_paginated = state.is_paginated;

            match validate_and_build_query(&input, &cat, &sch, &tbl) {
                Ok(full_sql) => {
                    state.invalid_query_error = None;
                    state.clear_selection();
                    // Column filters / hidden columns now build on this SQL.
                    state.base_query = None;
                    ran_custom_sql = Some(full_sql.clone());
                    exit_mode = true;
                    command = Some(Command::ExecuteQuery {
                        fresh: false,
                        query: full_sql,
                        is_paginated,
                        catalog: cat,
                        schema: sch,
                        table: tbl,
                        filters: Vec::new(),
                    });
                }
                Err(err_msg) => {
                    state.invalid_query_error = Some(err_msg);
                }
            }
        } else {
            let outcome =
                state
                    .query_editor
                    .handle_key(key, editor_width, &mut paste_from_clipboard);
            let (text, cursor) = state.query_editor.text_and_cursor();
            if text != state.query_buffer {
                state.invalid_query_error = None;
            }
            state.query_buffer = text;
            state.query_cursor = cursor;
            exit_mode = outcome.exit;
            copied_text = outcome.copied;
        }
    }

    sync_action_query_from_results(app);
    if let Screen::Actions(ref mut a) = app.screen
        && ran_custom_sql.is_some()
    {
        a.custom_sql = ran_custom_sql;
    }

    if let Some(text) = copied_text {
        copy_to_clipboard(&text);
        app.copied_toast = Some((text.chars().take(30).collect(), std::time::Instant::now()));
        return None;
    }

    if exit_mode {
        if let Some(state) = active_query_state_mut(app) {
            state
                .query_editor
                .reset_insert_session(&state.query_buffer, state.query_cursor);
        }
        app.mode = Mode::Normal;
    }

    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    #[test]
    fn test_extract_from_tables() {
        assert_eq!(
            extract_from_tables("SELECT * FROM datalake.some_db.some_table WHERE id > 5"),
            vec!["datalake.some_db.some_table"]
        );
        assert_eq!(
            extract_from_tables("SELECT * FROM some_table"),
            vec!["some_table"]
        );
        assert_eq!(
            extract_from_tables("WHERE age > 20 ORDER BY id"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn test_full_query_table_name() {
        let res = validate_and_build_query(
            "SELECT * FROM some_table WHERE status = 'ACTIVE'",
            "datalake",
            "some_db",
            "some_table",
        );
        assert!(res.is_ok());
        assert_eq!(
            res.unwrap(),
            "SELECT * FROM some_table WHERE status = 'ACTIVE'"
        );
    }

    #[test]
    fn test_full_query_qualified() {
        let res = validate_and_build_query(
            "SELECT * FROM datalake.some_db.some_table WHERE age > 10",
            "datalake",
            "some_db",
            "some_table",
        );
        assert!(res.is_ok());
        assert_eq!(
            res.unwrap(),
            "SELECT * FROM datalake.some_db.some_table WHERE age > 10"
        );
    }

    #[test]
    fn test_missing_from_clause() {
        let res = validate_and_build_query("WHERE age > 10", "datalake", "some_db", "some_table");
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("Please enter a full SQL query"));
    }

    #[test]
    fn test_quoted_table_query() {
        let res = validate_and_build_query(
            "SELECT * FROM \"datalake\".\"some_db\".\"some_table\" OFFSET 0 LIMIT 100",
            "datalake",
            "some_db",
            "some_table",
        );
        assert!(res.is_ok());
        assert_eq!(
            res.unwrap(),
            "SELECT * FROM \"datalake\".\"some_db\".\"some_table\" OFFSET 0 LIMIT 100"
        );
    }

    #[test]
    fn test_partially_quoted_table_query() {
        let res = validate_and_build_query(
            "SELECT * FROM \"some_db\".\"some_table\"",
            "datalake",
            "some_db",
            "some_table",
        );
        assert!(res.is_ok());
        assert_eq!(res.unwrap(), "SELECT * FROM \"some_db\".\"some_table\"");
    }

    #[test]
    fn test_invalid_query_different_table() {
        let res = validate_and_build_query(
            "SELECT * FROM table_a WHERE age > 10",
            "datalake",
            "some_db",
            "some_table",
        );
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("Query targets table 'table_a'"));
    }

    #[test]
    fn test_chunk_query_buffer_and_cursor_sync() {
        use crate::tui::draw::{chunk_query_buffer, cursor_line_and_col};
        let query = "SELECT * FROM iceberg.demo.lineitem_partitioned WHERE year(shipdate) = 1998 ORDER BY shipmode DESC";
        let inner_w = 40;
        let line0_cap = inner_w - 7;
        let chunks = chunk_query_buffer(query, line0_cap, inner_w);
        assert!(chunks.len() >= 3);
        assert_eq!(chunks[0].0, 0);
        assert_eq!(chunks[0].1, 33);
        assert_eq!(chunks[1].0, 33);
        assert_eq!(chunks[1].1, 73);

        // Cursor at index 0 is at line 0, column 7 (after prefix " SQL > ")
        assert_eq!(cursor_line_and_col(query, 0, line0_cap, inner_w, 7), (0, 7));

        // Cursor at index 33 (start of line 1) is at line 1, column 0
        assert_eq!(
            cursor_line_and_col(query, 33, line0_cap, inner_w, 7),
            (1, 0)
        );

        // Cursor at index 35 (line 1, char 2) is at line 1, column 2
        assert_eq!(
            cursor_line_and_col(query, 35, line0_cap, inner_w, 7),
            (1, 2)
        );

        // Cursor at index 73 (start of line 2) is at line 2, column 0
        assert_eq!(
            cursor_line_and_col(query, 73, line0_cap, inner_w, 7),
            (2, 0)
        );
    }

    #[test]
    fn test_wrap_text() {
        use crate::tui::screens::results::wrap_text;
        let wrapped = wrap_text("hello world this is a test of long text wrapping", 10);
        assert!(wrapped.len() > 1);
        for line in &wrapped {
            assert!(line.len() <= 10);
        }
    }

    fn panel(query: &str) -> App {
        let mut app = App::new(crate::config::ConnectionConfig::default(), false);
        app.screen = Screen::Actions(ActionState {
            catalog: "c".to_string(),
            schema: "s".to_string(),
            table: "t".to_string(),
            selected: crate::app::Action::TableView.index(),
            query_buffer: query.to_string(),
            query_cursor: query.len(),
            ..Default::default()
        });
        begin_query_input(&mut app);
        if let Screen::Actions(ref s) = app.screen
            && let Some(ref r) = s.results
        {
            r.query_editor.set_internal_clipboard();
        }
        app
    }

    fn send(app: &mut App, code: KeyCode, mods: KeyModifiers) -> Option<Command> {
        handle_query_input_mode(app, KeyEvent::new(code, mods))
    }

    fn typed(app: &mut App, text: &str) {
        for c in text.chars() {
            send(app, KeyCode::Char(c), KeyModifiers::NONE);
        }
    }

    fn query(app: &App) -> (String, usize) {
        let Screen::Actions(s) = &app.screen else {
            panic!()
        };
        let r = s.results.as_ref().unwrap();
        (r.query_buffer.clone(), r.query_cursor)
    }

    #[test]
    fn panel_opens_in_insert_and_esc_goes_normal_then_leaves() {
        let mut app = panel("SELECT 1");
        assert_eq!(app.query_vim_mode(), VimMode::Insert);
        typed(&mut app, "0");
        assert_eq!(query(&app).0, "SELECT 10");

        send(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.query_vim_mode(), VimMode::Normal);
        assert_eq!(app.mode, Mode::QueryInput);
        // vim keys edit, they do not type
        typed(&mut app, "x");
        assert_eq!(query(&app).0, "SELECT 1");

        send(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.mode, Mode::Normal);
        // a later open starts in insert again
        begin_query_input(&mut app);
        assert_eq!(app.query_vim_mode(), VimMode::Insert);
    }

    #[test]
    fn insert_mode_alt_cmd_and_ctrl_navigation() {
        let mut app = panel("SELECT * FROM orders");
        let word = |app: &mut App, code, mods| {
            send(app, code, mods);
            query(app).1
        };
        assert_eq!(word(&mut app, KeyCode::Left, KeyModifiers::ALT), 14);
        assert_eq!(word(&mut app, KeyCode::Char('b'), KeyModifiers::ALT), 9);
        assert_eq!(word(&mut app, KeyCode::Char('f'), KeyModifiers::ALT), 14);
        assert_eq!(word(&mut app, KeyCode::Right, KeyModifiers::ALT), 20);
        assert_eq!(word(&mut app, KeyCode::Left, KeyModifiers::CONTROL), 14);
        // Cmd+arrows go to the ends
        assert_eq!(word(&mut app, KeyCode::Left, KeyModifiers::SUPER), 0);
        assert_eq!(word(&mut app, KeyCode::Right, KeyModifiers::SUPER), 20);
        assert_eq!(word(&mut app, KeyCode::Up, KeyModifiers::SUPER), 0);
        assert_eq!(word(&mut app, KeyCode::Down, KeyModifiers::SUPER), 20);
        // nothing was typed by those chords
        assert_eq!(query(&app).0, "SELECT * FROM orders");
    }

    #[test]
    fn insert_mode_word_and_line_deletion_and_undo() {
        let mut app = panel("SELECT * FROM orders");
        send(&mut app, KeyCode::Backspace, KeyModifiers::ALT);
        assert_eq!(query(&app).0, "SELECT * FROM ");
        send(&mut app, KeyCode::Backspace, KeyModifiers::SUPER);
        assert_eq!(query(&app), (String::new(), 0));
        // undo restores step by step from normal mode
        send(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        typed(&mut app, "u");
        assert_eq!(query(&app).0, "SELECT * FROM ");
        typed(&mut app, "u");
        assert_eq!(query(&app).0, "SELECT * FROM orders");
    }

    #[test]
    fn insert_mode_cross_platform_delete_chords() {
        let mut app = panel("SELECT * FROM orders");
        send(&mut app, KeyCode::Backspace, KeyModifiers::CONTROL);
        assert_eq!(query(&app).0, "SELECT * FROM ");
        send(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(query(&app).0, "SELECT * ");
        send(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
        assert_eq!(query(&app).0, "SELECT ");
        send(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(query(&app), (String::new(), 0));
    }

    #[test]
    fn normal_mode_navigation_matches_insert_mode_chords() {
        let mut app = panel("SELECT * FROM orders");
        send(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        send(&mut app, KeyCode::Left, KeyModifiers::SUPER);
        assert_eq!(query(&app).1, 0);
        send(&mut app, KeyCode::Right, KeyModifiers::ALT);
        assert_eq!(query(&app).1, 7);
        send(&mut app, KeyCode::Char('f'), KeyModifiers::ALT);
        assert_eq!(query(&app).1, 9);
        send(&mut app, KeyCode::Right, KeyModifiers::SUPER);
        assert_eq!(query(&app).1, 19); // last character, not past it
        assert_eq!(query(&app).0, "SELECT * FROM orders");
    }

    #[test]
    fn yank_in_normal_mode_reports_text_and_ctrl_r_redoes() {
        let mut app = panel("SELECT 1");
        send(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        typed(&mut app, "0dw");
        assert_eq!(query(&app).0, "1");
        typed(&mut app, "u");
        assert_eq!(query(&app).0, "SELECT 1");
        send(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(query(&app).0, "1");
    }

    #[test]
    fn enter_runs_the_query_from_any_vim_mode() {
        // Insert mode
        let mut app = panel("SELECT * FROM t");
        let cmd = send(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(cmd, Some(Command::ExecuteQuery { .. })));
        assert_eq!(app.mode, Mode::Normal);

        // Normal mode
        let mut app = panel("SELECT * FROM t");
        send(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.query_vim_mode(), VimMode::Normal);
        let cmd = send(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(cmd, Some(Command::ExecuteQuery { .. })));
        assert_eq!(app.mode, Mode::Normal);

        // Visual mode
        let mut app = panel("SELECT * FROM t");
        send(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        typed(&mut app, "v");
        assert_eq!(app.query_vim_mode(), VimMode::Visual);
        let cmd = send(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(cmd, Some(Command::ExecuteQuery { .. })));
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn action_state_and_results_state_stay_synced_on_edits() {
        let mut app = panel("SELECT * FROM t");
        typed(&mut app, " LIMIT 5");
        let Screen::Actions(ref s) = app.screen else {
            panic!()
        };
        assert_eq!(s.query_buffer, "SELECT * FROM t LIMIT 5");
        assert_eq!(
            s.results.as_ref().unwrap().query_buffer,
            "SELECT * FROM t LIMIT 5"
        );
        assert_eq!(s.query_cursor, 23);
        assert_eq!(s.results.as_ref().unwrap().query_cursor, 23);
    }

    #[test]
    fn test_edit_query_in_sample_view() {
        let sample_query = "SELECT * FROM \"iceberg\".\"sales\".\"orders\" LIMIT 20";
        let mut app = App::new(
            crate::config::ConnectionConfig {
                url: "http://localhost:8080".to_string(),
                user: "test".to_string(),
                password: "".to_string(),
                query_cache_limit: crate::config::DEFAULT_QUERY_CACHE_LIMIT,
            },
            false,
        );
        // Action index 4 is Show Stats
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            selected: 4,
            query_buffer: sample_query.to_string(),
            query_cursor: sample_query.len(),
            results: None,
            ..Default::default()
        });

        // Triggering 'q' enters QueryInput even in Sample view
        crate::tui::handler::navigation::actions_keys(
            &mut app,
            crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('q')),
        );
        assert_eq!(app.mode, Mode::QueryInput);

        // active_query_state_mut initializes ResultsState from ActionState query_buffer
        let state = active_query_state_mut(&mut app).expect("state should be active");
        assert_eq!(state.query_buffer, sample_query);

        // Type additional text (e.g. backspace 20 and type 50)
        for _ in 0..2 {
            let _ = handle_query_input_mode(
                &mut app,
                crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Backspace),
            );
        }
        let _ = handle_query_input_mode(
            &mut app,
            crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('5')),
        );
        let _ = handle_query_input_mode(
            &mut app,
            crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('0')),
        );

        let cmd = handle_query_input_mode(
            &mut app,
            crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Enter),
        );
        assert_eq!(app.mode, Mode::Normal);
        assert!(
            matches!(cmd, Some(Command::ExecuteQuery { query, .. }) if query.ends_with("LIMIT 50"))
        );
    }

    fn test_app() -> App {
        App::new(
            crate::config::ConnectionConfig {
                url: "http://localhost:8080".to_string(),
                user: "test".to_string(),
                password: String::new(),
                query_cache_limit: crate::config::DEFAULT_QUERY_CACHE_LIMIT,
            },
            false,
        )
    }

    #[test]
    fn search_sql_detection_covers_keywords_comments_whitespace_and_plain_search_words() {
        for sql in [
            "SELECT 1",
            "select * from datalake.sales.orders",
            "   \n\t with cte as (select 1) select * from cte",
            "-- fetch catalogs\nSHOW CATALOGS",
            "/* block comment */\n  describe datalake.sales.orders",
            "/* a */ /* b */ DESC datalake.sales.orders",
            "EXPLAIN SELECT * FROM datalake.sales.orders",
            "VALUES (1, 'ok')",
            "values(1)",
            "TABLE datalake.sales.orders",
        ] {
            assert!(is_sql_query(sql), "expected SQL query for {sql:?}");
        }

        for filter in [
            "",
            "   ",
            "orders",
            "table",
            "table_a",
            "values",
            "select",
            "show",
            "table ",
            "-- only a comment",
            "/* unclosed comment SELECT 1",
        ] {
            assert!(!is_sql_query(filter), "expected plain filter for {filter:?}");
        }
    }

    #[test]
    fn resolve_query_target_resolves_scoped_single_tables_and_leaves_adhoc_empty() {
        let cat_screen = Screen::Catalog(CatalogState {
            items: Vec::new(),
            selected: 0,
        });
        let sch_screen = Screen::Schema(SchemaState {
            catalog: "datalake".into(),
            items: Vec::new(),
            selected: 0,
        });
        let tbl_screen = Screen::Table(TableState {
            catalog: "datalake".into(),
            schema: "sales".into(),
            items: Vec::new(),
            selected: 0,
        });

        assert_eq!(
            resolve_query_target("SELECT * FROM datalake.sales.orders", &cat_screen),
            ("datalake".into(), "sales".into(), "orders".into())
        );
        assert_eq!(
            resolve_query_target(
                "SELECT * FROM \"datalake\".\"sales\".\"orders\" LIMIT 10",
                &cat_screen
            ),
            ("datalake".into(), "sales".into(), "orders".into())
        );
        assert_eq!(
            resolve_query_target("SELECT * FROM sales.orders", &sch_screen),
            ("datalake".into(), "sales".into(), "orders".into())
        );
        assert_eq!(
            resolve_query_target("SELECT * FROM sales.orders", &cat_screen),
            (String::new(), String::new(), String::new())
        );
        assert_eq!(
            resolve_query_target("SELECT * FROM orders", &tbl_screen),
            ("datalake".into(), "sales".into(), "orders".into())
        );
        assert_eq!(
            resolve_query_target("SELECT * FROM orders", &sch_screen),
            (String::new(), String::new(), String::new())
        );

        for adhoc in [
            "SELECT 1",
            "SHOW CATALOGS",
            "SHOW TABLES FROM sales",
            "WITH cte AS (SELECT * FROM datalake.sales.orders) SELECT * FROM cte",
            "SELECT * FROM datalake.sales.orders JOIN datalake.sales.items ON true",
            "VALUES (1, 2)",
            "EXPLAIN SELECT * FROM datalake.sales.orders",
        ] {
            assert_eq!(
                resolve_query_target(adhoc, &tbl_screen),
                (String::new(), String::new(), String::new()),
                "expected ad-hoc scope for {adhoc:?}"
            );
        }
    }

    #[test]
    fn search_enter_runs_sql_opens_viewer_and_go_back_restores_browser_screen() {
        let mut app = test_app();
        app.catalogs = vec!["datalake".into(), "analytics".into()];
        app.screen = Screen::Catalog(CatalogState {
            items: app.catalogs.clone(),
            selected: 1,
        });
        app.mode = Mode::Search;
        crate::tui::handler::handle_paste_sync(&mut app, "  SELECT 1  ".into());

        let cmd = handle_search_mode(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert!(matches!(
            cmd,
            Some(Command::ExecuteQuery {
                fresh: false,
                ref query,
                is_paginated: false,
                ref catalog,
                ref schema,
                ref table,
                ..
            }) if query == "SELECT 1" && catalog.is_empty() && schema.is_empty() && table.is_empty()
        ));
        assert_eq!(app.mode, Mode::Normal);
        assert!(app.search_query.is_empty());
        assert_eq!(app.active_panel, ActivePanel::MainViewer);
        assert!(matches!(
            &app.screen,
            Screen::Actions(s)
                if s.custom_sql.as_deref() == Some("SELECT 1")
                    && s.query_buffer == "SELECT 1"
                    && s.results.as_ref().is_some_and(|r| !r.is_paginated && r.query_buffer == "SELECT 1")
        ));

        super::super::navigation::go_back(&mut app);
        assert!(matches!(
            &app.screen,
            Screen::Catalog(c) if c.items == vec!["datalake", "analytics"]
        ));
    }

    #[test]
    fn search_enter_with_scoped_table_populates_target_and_returns_to_origin_screen() {
        let mut app = test_app();
        app.screen = Screen::Schema(SchemaState {
            catalog: "datalake".into(),
            items: vec!["sales".into()],
            selected: 0,
        });
        app.mode = Mode::Search;
        crate::tui::handler::handle_paste_sync(&mut app, "SELECT * FROM sales.orders".into());

        let cmd = handle_search_mode(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert!(matches!(
            cmd,
            Some(Command::ExecuteQuery {
                ref catalog,
                ref schema,
                ref table,
                is_paginated: false,
                ..
            }) if catalog == "datalake" && schema == "sales" && table == "orders"
        ));

        super::super::navigation::go_back(&mut app);
        assert!(matches!(
            &app.screen,
            Screen::Schema(s) if s.catalog == "datalake"
        ));
        assert!(
            !app.cached_action_states.contains_key(&(
                "datalake".into(),
                "sales".into(),
                "orders".into()
            )),
            "Search-launched scoped viewer must not pollute cached_action_states on go_back"
        );
    }

    #[test]
    fn search_enter_with_plain_filter_preserves_filter_on_browser_screen() {
        let mut app = test_app();
        app.catalogs = vec!["datalake".into(), "orders_db".into()];
        app.screen = Screen::Catalog(CatalogState {
            items: app.catalogs.clone(),
            selected: 0,
        });
        app.mode = Mode::Search;
        crate::tui::handler::handle_paste_sync(&mut app, "orders".into());

        let cmd = handle_search_mode(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert!(cmd.is_none());
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.search_query, "orders");
        assert!(matches!(&app.screen, Screen::Catalog(_)));
    }

    #[test]
    fn search_mode_supports_paste_select_all_and_editing_chords() {
        let mut app = test_app();
        app.screen = Screen::Catalog(CatalogState {
            items: Vec::new(),
            selected: 0,
        });
        app.mode = Mode::Search;

        crate::tui::handler::handle_paste_sync(&mut app, "-- header\nSELECT 1\n".into());
        assert_eq!(app.search_query, "-- header\nSELECT 1");
        assert!(is_sql_query(&app.search_query));

        // Ctrl+A selects all instead of pushing 'a'
        handle_search_mode(&mut app, KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert!(app.search_all_selected);
        assert_eq!(app.search_query, "-- header\nSELECT 1");

        // Typing replaces selection cleanly
        handle_search_mode(&mut app, KeyEvent::new(KeyCode::Char('S'), KeyModifiers::NONE));
        assert!(!app.search_all_selected);
        assert_eq!(app.search_query, "S");

        // Ctrl+V / Super+V without matching literal char push does not insert 'v'
        crate::tui::handler::handle_paste_sync(&mut app, "HOW CATALOGS".into());
        assert_eq!(app.search_query, "SHOW CATALOGS");

        // Ctrl+W removes last word; Ctrl+U clears line
        handle_search_mode(&mut app, KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(app.search_query, "SHOW ");
        handle_search_mode(&mut app, KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(app.search_query.is_empty());
    }

    #[test]
    fn adhoc_query_viewer_supports_query_bar_edits_and_skips_table_metadata_refresh() {
        assert_eq!(
            validate_and_build_query("SHOW CATALOGS", "", "", ""),
            Ok("SHOW CATALOGS".to_string())
        );
        assert!(validate_and_build_query("   ", "", "", "").is_err());

        let mut app = test_app();
        app.screen = Screen::Catalog(CatalogState {
            items: Vec::new(),
            selected: 0,
        });
        app.mode = Mode::Search;
        crate::tui::handler::handle_paste_sync(&mut app, "SELECT 1".into());
        let _ = handle_search_mode(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // Open query bar via 'q' and edit SQL to SHOW CATALOGS
        crate::tui::handler::navigation::actions_keys(
            &mut app,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
        );
        assert_eq!(app.mode, Mode::QueryInput);

        handle_query_input_mode(&mut app, KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        crate::tui::handler::handle_paste_sync(&mut app, "SHOW CATALOGS".into());
        let cmd = handle_query_input_mode(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            cmd,
            Some(Command::ExecuteQuery { ref query, is_paginated: false, .. }) if query == "SHOW CATALOGS"
        ));

        // Refresh re-runs the query without FetchTableMetadata
        let refresh_cmd = crate::tui::handler::navigation::refresh::refresh_current_view(&mut app);
        assert!(matches!(
            refresh_cmd,
            Some(Command::Batch(ref cmds))
                if cmds.len() == 1
                    && matches!(&cmds[0], Command::ExecuteQuery { query, .. } if query == "SHOW CATALOGS")
        ));
    }
}
