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

#[derive(Debug, Clone, PartialEq, Eq)]
enum SqlToken {
    Word(String),
    LParen,
    RParen,
    Comma,
    Semicolon,
}

fn tokenize_sql_for_tables(sql: &str) -> Vec<SqlToken> {
    let mut tokens = Vec::new();
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment: -- ...
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment: /* ... */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Single-quoted string literal: '...'
        if b == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        match b {
            b'(' => {
                tokens.push(SqlToken::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(SqlToken::RParen);
                i += 1;
            }
            b',' => {
                tokens.push(SqlToken::Comma);
                i += 1;
            }
            b';' => {
                tokens.push(SqlToken::Semicolon);
                i += 1;
            }
            _ => {
                let start = i;
                while i < len {
                    let ch = bytes[i];
                    if ch.is_ascii_whitespace() || matches!(ch, b'(' | b')' | b',' | b';') {
                        break;
                    }
                    if ch == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
                        break;
                    }
                    if ch == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                        break;
                    }
                    if ch == b'"' || ch == b'`' {
                        let q = ch;
                        i += 1;
                        while i < len {
                            if bytes[i] == q {
                                if i + 1 < len && bytes[i + 1] == q {
                                    i += 2;
                                    continue;
                                }
                                i += 1;
                                break;
                            }
                            i += 1;
                        }
                    } else {
                        i += 1;
                    }
                }
                if i > start {
                    tokens.push(SqlToken::Word(sql[start..i].to_string()));
                }
            }
        }
    }

    tokens
}

fn skip_balanced_parens(tokens: &[SqlToken], mut i: usize) -> usize {
    if !matches!(tokens.get(i), Some(SqlToken::LParen)) {
        return i;
    }
    let mut depth = 0usize;
    while i < tokens.len() {
        match tokens[i] {
            SqlToken::LParen => depth += 1,
            SqlToken::RParen => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    i
}

fn is_non_table_keyword(upper: &str) -> bool {
    matches!(
        upper,
        "SELECT"
            | "WHERE"
            | "GROUP"
            | "HAVING"
            | "ORDER"
            | "LIMIT"
            | "OFFSET"
            | "FETCH"
            | "JOIN"
            | "LEFT"
            | "RIGHT"
            | "INNER"
            | "OUTER"
            | "CROSS"
            | "FULL"
            | "NATURAL"
            | "ON"
            | "USING"
            | "AS"
            | "TABLE"
            | "FROM"
            | "FOR"
            | "VIEW"
            | "UNION"
            | "INTERSECT"
            | "EXCEPT"
            | "WINDOW"
            | "LATERAL"
            | "UNNEST"
    )
}

pub fn extract_from_tables(sql: &str) -> Vec<String> {
    let mut tables = Vec::new();
    let tokens = tokenize_sql_for_tables(sql);
    let mut i = 0;

    while i < tokens.len() {
        let SqlToken::Word(ref w) = tokens[i] else {
            i += 1;
            continue;
        };
        let upper = w.to_ascii_uppercase();
        if upper == "FROM" {
            i += 1;
            // Parse comma-separated table references: FROM t1 [AS a], (sub) b, t2
            loop {
                while matches!(tokens.get(i), Some(SqlToken::Word(kw)) if kw.eq_ignore_ascii_case("LATERAL"))
                {
                    i += 1;
                }
                match tokens.get(i) {
                    Some(SqlToken::LParen) => {
                        i = skip_balanced_parens(&tokens, i);
                    }
                    Some(SqlToken::Word(tbl)) => {
                        let tbl_upper = tbl.to_ascii_uppercase();
                        if is_non_table_keyword(&tbl_upper) {
                            break;
                        }
                        tables.push(tbl.clone());
                        i += 1;
                    }
                    _ => break,
                }
                // Skip optional alias: [AS] alias
                if matches!(tokens.get(i), Some(SqlToken::Word(kw)) if kw.eq_ignore_ascii_case("AS"))
                {
                    i += 1;
                    if matches!(tokens.get(i), Some(SqlToken::Word(_))) {
                        i += 1;
                    }
                } else if let Some(SqlToken::Word(next_w)) = tokens.get(i)
                    && !is_non_table_keyword(&next_w.to_ascii_uppercase())
                {
                    i += 1;
                }
                if matches!(tokens.get(i), Some(SqlToken::Comma)) {
                    i += 1;
                    continue;
                }
                break;
            }
            continue;
        }

        let is_single_table_intro = matches!(
            upper.as_str(),
            "JOIN" | "TABLE" | "FOR" | "DESCRIBE" | "DESC"
        );
        if is_single_table_intro {
            i += 1;
            match tokens.get(i) {
                Some(SqlToken::LParen) => {
                    i = skip_balanced_parens(&tokens, i);
                }
                Some(SqlToken::Word(tbl)) => {
                    let tbl_upper = tbl.to_ascii_uppercase();
                    if !is_non_table_keyword(&tbl_upper) {
                        tables.push(tbl.clone());
                        i += 1;
                    }
                }
                _ => {}
            }
            continue;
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
    let mut rest = skip_leading_sql_comments_and_ws(input);
    while let Some(after_paren) = rest.strip_prefix('(') {
        rest = skip_leading_sql_comments_and_ws(after_paren);
    }
    let first_end = rest.find(|c: char| c.is_whitespace() || c == '(')?;
    let keyword = &rest[..first_end];
    let after = &rest[first_end..];
    let after_trimmed = after.trim_matches(|c: char| c.is_whitespace() || c == ')');
    if keyword.is_empty() || after_trimmed.is_empty() {
        return None;
    }
    Some((keyword.to_ascii_uppercase(), after))
}

/// Returns true when the search bar text is an executable SQL statement
/// rather than a catalog/schema/table substring filter.
pub fn is_sql_query(input: &str) -> bool {
    let Some((kw, after)) = leading_sql_keyword(input) else {
        return false;
    };
    match kw.as_str() {
        "SELECT" | "WITH" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "VALUES" => true,
        "TABLE" => {
            let trimmed = after.trim();
            trimmed.contains('.')
                || trimmed.contains('"')
                || trimmed.contains('`')
                || trimmed.ends_with(';')
        }
        _ => false,
    }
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

    let has_table_scope = !catalog.is_empty() && !schema.is_empty() && !table.is_empty();
    let state = ActionState {
        catalog: catalog.clone(),
        schema: schema.clone(),
        table: table.clone(),
        selected: Action::TableView.index(),
        results: Some(res),
        custom_sql: Some(sql.clone()),
        query_buffer: sql.clone(),
        query_cursor: sql.len(),
        ddl_loading: has_table_scope,
        metadata_loading: has_table_scope,
        ..Default::default()
    };

    app.partition_tree_lines.clear();
    app.partition_scroll = 0;
    app.partition_scroll_h = 0;
    app.vertical_schema_cols.clear();
    app.schema_scroll = 0;
    app.set_active_panel(ActivePanel::MainViewer);
    app.set_screen(Screen::Actions(state));

    let exec_cmd = Command::ExecuteQuery {
        fresh: false,
        query: sql,
        is_paginated: false,
        catalog: catalog.clone(),
        schema: schema.clone(),
        table: table.clone(),
        filters: Vec::new(),
    };
    if has_table_scope {
        Some(Command::Batch(vec![
            Command::FetchTableMetadata {
                catalog,
                schema,
                table,
            },
            exec_cmd,
        ]))
    } else {
        Some(exec_cmd)
    }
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
                let query = app.search_query.clone();
                copy_textbox_to_clipboard(app, &query);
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
                && !key.modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT,
                ) =>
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

#[cfg(not(test))]
static SYSTEM_CLIPBOARD: std::sync::OnceLock<std::sync::Mutex<Option<arboard::Clipboard>>> =
    std::sync::OnceLock::new();

#[cfg(not(test))]
fn with_system_clipboard<T>(
    f: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
) -> Result<T, String> {
    let lock = SYSTEM_CLIPBOARD.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(arboard::Clipboard::new().map_err(|e| e.to_string())?);
    }
    let board = guard.as_mut().expect("clipboard initialized");
    match f(board) {
        Ok(val) => Ok(val),
        Err(err) => {
            // Reset so the next call can re-open the display/clipboard connection.
            *guard = None;
            Err(err.to_string())
        }
    }
}

pub(crate) fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(crate) fn osc52_sequence(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", encode_base64(text.as_bytes()))
}

#[cfg(not(test))]
fn write_osc52_to_stdout(text: &str) -> bool {
    use std::io::{IsTerminal, Write};
    let mut stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return false;
    }
    let seq = osc52_sequence(text);
    stdout.write_all(seq.as_bytes()).is_ok() && stdout.flush().is_ok()
}

#[cfg(not(test))]
fn run_clipboard_helper(program: &str, args: &[&str], text: &str) -> Result<bool, String> {
    use std::io::Write;
    use std::process::{Command as ProcessCommand, Stdio};

    let mut child = match ProcessCommand::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(format!("{program}: {err}")),
    };

    if let Some(mut stdin) = child.stdin.take()
        && let Err(err) = stdin.write_all(text.as_bytes())
    {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return Err(format!("{program}: {err}"));
    }

    // Reap in a background thread so backgrounded X11/Wayland clipboard servers
    // never block the TUI event loop.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(true)
}

#[cfg(not(test))]
fn write_platform_clipboard(text: &str) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        return run_clipboard_helper("pbcopy", &[], text);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            match run_clipboard_helper("wl-copy", &[], text) {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(err) => return Err(err),
            }
        }
        if std::env::var_os("DISPLAY").is_some() {
            match run_clipboard_helper("xclip", &["-selection", "clipboard"], text) {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(err) => return Err(err),
            }
            return run_clipboard_helper("xsel", &["--clipboard", "--input"], text);
        }
        Ok(false)
    }
    #[cfg(not(unix))]
    {
        let _ = text;
        Ok(false)
    }
}

pub(crate) fn try_copy_to_clipboard(text: &str) -> Result<(), String> {
    #[cfg(test)]
    {
        let _ = text;
        Ok(())
    }
    #[cfg(not(test))]
    {
        let mut any_ok = false;
        let mut last_err: Option<String> = None;

        match with_system_clipboard(|board| board.set_text(text)) {
            Ok(()) => any_ok = true,
            Err(err) => last_err = Some(err),
        }

        match write_platform_clipboard(text) {
            Ok(true) => any_ok = true,
            Ok(false) => {}
            Err(err) => {
                if last_err.is_none() {
                    last_err = Some(err);
                }
            }
        }

        if write_osc52_to_stdout(text) {
            any_ok = true;
        }

        if any_ok {
            Ok(())
        } else {
            Err(last_err.unwrap_or_else(|| "No clipboard backend available".to_string()))
        }
    }
}

pub(crate) fn copy_to_clipboard(text: &str) {
    let _ = try_copy_to_clipboard(text);
}

pub(crate) fn paste_from_clipboard() -> Option<String> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        with_system_clipboard(|board| board.get_text()).ok()
    }
}

/// Copies `text` to the system clipboard (when non-empty) and updates
/// `app.copied_toast` (or sets an error notice if all clipboard backends fail).
pub(crate) fn copy_textbox_to_clipboard(app: &mut App, text: &str) {
    if text.is_empty() {
        return;
    }
    match try_copy_to_clipboard(text) {
        Ok(()) => {
            app.copied_toast = Some((text.chars().take(30).collect(), std::time::Instant::now()));
        }
        Err(err) => {
            app.set_notice(NoticeKind::Error, format!("Clipboard copy failed: {err}"));
        }
    }
}

/// Returns `true` when `key` is a copy shortcut for a modal/textbox:
/// `Cmd+C`, `Ctrl+Shift+C`, or (when `allow_ctrl_c` is true) `Ctrl+C`.
pub(crate) fn is_textbox_copy_key(key: KeyEvent, allow_ctrl_c: bool) -> bool {
    let is_c = matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'));
    if !is_c {
        return false;
    }
    let mods = key.modifiers;
    if mods.contains(KeyModifiers::SUPER) {
        return true;
    }
    if mods.contains(KeyModifiers::CONTROL) {
        return allow_ctrl_c
            || mods.contains(KeyModifiers::SHIFT)
            || key.code == KeyCode::Char('C');
    }
    false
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

pub(crate) fn can_open_query_bar(state: &ActionState) -> bool {
    let action = ACTIONS.get(state.selected).map(|(_, _, a)| *a);
    !matches!(action, Some(Action::Partitions | Action::Schema))
        && (matches!(action, Some(Action::TableView | Action::AllTableView))
            || state.results.is_some())
}

pub(super) fn query_bar_layout(
    app: &App,
    term_width: u16,
    term_height: u16,
) -> Option<(u16, u16, u16, u16, usize)> {
    let query_buf = active_query_buffer(app)?;
    let bottom_y = term_height.saturating_sub(app.bottom_panel_height_clamped(term_height));
    if bottom_y == 0 {
        return None;
    }

    let menu_pct = app.actions_panel_pct.clamp(10, 60);
    let query_x = ((term_width as u32 * menu_pct as u32) / 100) as u16;
    let query_width = term_width.saturating_sub(query_x);
    let inner_w = query_width.saturating_sub(2).max(1) as usize;
    let query_height = crate::tui::draw::query_bar_height_with_extra(
        &query_buf,
        inner_w,
        matches!(app.mode, Mode::QueryInput),
        app.query_bar_extra_rows,
    );

    if query_height > bottom_y {
        return None;
    }

    Some((query_x, 0, query_width, query_height, inner_w))
}

/// Opens the query panel in an insert session, preserving undo/redo history.
pub(super) fn begin_query_input(app: &mut App) {
    if app.mode != Mode::QueryInput
        && let Some(state) = active_query_state_mut(app)
    {
        state
            .query_editor
            .enter_insert_session(&state.query_buffer, state.query_cursor);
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

        if is_enter_key(key.code)
            && !key.modifiers.intersects(
                KeyModifiers::SHIFT
                    | KeyModifiers::ALT
                    | KeyModifiers::CONTROL
                    | KeyModifiers::SUPER,
            )
        {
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
        copy_textbox_to_clipboard(app, &text);
        return None;
    }

    if exit_mode {
        if let Some(state) = active_query_state_mut(app) {
            state.query_editor.exit_insert_session();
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
        assert_eq!(
            extract_from_tables("SELECT * FROM t1, t2 WHERE t1.id = t2.id"),
            vec!["t1", "t2"]
        );
        assert_eq!(
            extract_from_tables("SELECT * FROM t1 AS a, t2 b JOIN t3 ON a.id = t3.id"),
            vec!["t1", "t2", "t3"]
        );
        assert_eq!(
            extract_from_tables(
                "SELECT * FROM orders -- from fake_tbl\n/* join fake_2 */ WHERE note = 'from fake_3'"
            ),
            vec!["orders"]
        );
        assert_eq!(
            extract_from_tables("SELECT * FROM (SELECT * FROM cat.sch.tbl) sub"),
            Vec::<String>::new()
        );
        assert_eq!(
            extract_from_tables("(SELECT * FROM datalake.sales.orders)"),
            vec!["datalake.sales.orders"]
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
        // Action::AllTableView with custom_sql (or leaf/paginated view) supports the query bar
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".to_string(),
            schema: "sales".to_string(),
            table: "orders".to_string(),
            selected: Action::AllTableView.index(),
            query_buffer: sample_query.to_string(),
            query_cursor: sample_query.len(),
            custom_sql: Some(sample_query.to_string()),
            results: None,
            ..Default::default()
        });

        // Triggering 'q' enters QueryInput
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
            "(SELECT 1)",
            "  ( SELECT * FROM datalake.sales.orders )",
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
            "table orders",
            "table_a",
            "values",
            "select",
            "show",
            "table ",
            "-- only a comment",
            "/* unclosed comment SELECT 1",
        ] {
            assert!(
                !is_sql_query(filter),
                "expected plain filter for {filter:?}"
            );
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

        let cmd = handle_search_mode(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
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

        let cmd = handle_search_mode(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            cmd,
            Some(Command::Batch(ref cmds))
                if cmds.len() == 2
                    && matches!(
                        &cmds[0],
                        Command::FetchTableMetadata { catalog, schema, table }
                            if catalog == "datalake" && schema == "sales" && table == "orders"
                    )
                    && matches!(
                        &cmds[1],
                        Command::ExecuteQuery {
                            catalog,
                            schema,
                            table,
                            is_paginated: false,
                            ..
                        } if catalog == "datalake" && schema == "sales" && table == "orders"
                    )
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

        let cmd = handle_search_mode(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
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
        handle_search_mode(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
        );
        assert!(app.search_all_selected);
        assert_eq!(app.search_query, "-- header\nSELECT 1");

        // Typing replaces selection cleanly
        handle_search_mode(
            &mut app,
            KeyEvent::new(KeyCode::Char('S'), KeyModifiers::NONE),
        );
        assert!(!app.search_all_selected);
        assert_eq!(app.search_query, "S");

        // Ctrl+V / Super+V without matching literal char push does not insert 'v'
        crate::tui::handler::handle_paste_sync(&mut app, "HOW CATALOGS".into());
        assert_eq!(app.search_query, "SHOW CATALOGS");

        // Ctrl+W removes last word; Ctrl+U clears line
        handle_search_mode(
            &mut app,
            KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
        );
        assert_eq!(app.search_query, "SHOW ");
        handle_search_mode(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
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

        handle_query_input_mode(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
        );
        crate::tui::handler::handle_paste_sync(&mut app, "SHOW CATALOGS".into());
        let cmd =
            handle_query_input_mode(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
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

    #[test]
    fn query_input_newline_shortcuts_and_undo_preservation() {
        let mut app = panel("SELECT 1");
        assert!(send(&mut app, KeyCode::Enter, KeyModifiers::SHIFT).is_none());
        assert_eq!(app.mode, Mode::QueryInput);
        typed(&mut app, "FROM t");
        assert_eq!(query(&app).0, "SELECT 1\nFROM t");

        assert!(send(&mut app, KeyCode::Char('j'), KeyModifiers::CONTROL).is_none());
        typed(&mut app, "WHERE x = 1");
        assert_eq!(query(&app).0, "SELECT 1\nFROM t\nWHERE x = 1");

        // Exit to Normal mode via Esc -> Esc, then re-enter and undo with 'u'.
        send(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        send(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.mode, Mode::Normal);

        begin_query_input(&mut app);
        assert_eq!(app.mode, Mode::QueryInput);
        assert_eq!(app.query_vim_mode(), VimMode::Insert);
        send(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        typed(&mut app, "u");
        assert_ne!(query(&app).0, "SELECT 1\nFROM t\nWHERE x = 1");
    }

    #[test]
    fn partitions_and_schema_actions_block_query_input() {
        let mut app = test_app();
        app.screen = Screen::Actions(ActionState {
            catalog: "c".into(),
            schema: "s".into(),
            table: "t".into(),
            selected: Action::Partitions.index(),
            ..Default::default()
        });
        app.set_active_panel(ActivePanel::MainViewer);
        crate::tui::handler::navigation::actions_keys(
            &mut app,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
        );
        assert_eq!(app.mode, Mode::Normal);

        if let Screen::Actions(ref mut s) = app.screen {
            s.selected = Action::Schema.index();
        }
        crate::tui::handler::navigation::actions_keys(
            &mut app,
            KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE),
        );
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn encode_base64_and_osc52_sequence() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foob"), "Zm9vYg==");
        assert_eq!(encode_base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode_base64("hello 世界".as_bytes()), "aGVsbG8g5LiW55WM");
        assert_eq!(osc52_sequence("foobar"), "\x1b]52;c;Zm9vYmFy\x07");
    }

    #[test]
    fn search_mode_copy_shortcuts_set_toast() {
        for (code, mods) in [
            (KeyCode::Char('c'), KeyModifiers::CONTROL),
            (KeyCode::Char('c'), KeyModifiers::SUPER),
            (
                KeyCode::Char('C'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ),
        ] {
            let mut app = test_app();
            app.mode = Mode::Search;
            app.search_query = "orders_2026".to_string();
            handle_search_mode(&mut app, KeyEvent::new(code, mods));
            assert_eq!(app.search_query, "orders_2026");
            assert_eq!(
                app.copied_toast.as_ref().map(|(s, _)| s.as_str()),
                Some("orders_2026")
            );
        }
    }
}
