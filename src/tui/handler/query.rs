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

use crossterm::event::{KeyCode, KeyEvent};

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

pub fn validate_and_build_query(
    user_input: &str,
    catalog: &str,
    schema: &str,
    table: &str,
) -> Result<String, String> {
    let trimmed = user_input.trim();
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

pub(super) fn handle_search_mode(app: &mut App, key: KeyEvent) -> Option<Command> {
    if let Some(kind) = super::text_edit::deletion(&key) {
        super::text_edit::delete_back(&mut app.search_query, kind);
        app.help_scroll = 0;
        super::navigation::reset_list_selected_for_search(app);
        return None;
    }
    match key.code {
        KeyCode::Char(c) if !c.is_ascii_control() => {
            app.search_query.push(c);
            app.bind_search_to_pane();
            app.help_scroll = 0;
            super::navigation::reset_list_selected_for_search(app);
        }
        KeyCode::Enter | KeyCode::Esc => {
            if key.code == KeyCode::Esc {
                app.search_query.clear();
                app.help_scroll = 0;
                super::navigation::reset_list_selected_for_search(app);
            }
            app.mode = Mode::Normal;
            app.set_active_panel(ActivePanel::MainViewer);
        }
        _ => {}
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
}
