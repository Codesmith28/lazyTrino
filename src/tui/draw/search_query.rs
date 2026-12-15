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

use edtui::{EditorState, EditorTheme, EditorView, Lines};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Widget},
};
use unicode_width::UnicodeWidthChar;

use crate::app::{App, Mode, Screen};
use crate::tui::theme;

pub const QUERY_PROMPT: &str = " SQL > ";
pub const QUERY_PROMPT_WIDTH: usize = 7;

pub fn query_bar_height(buf: &str, inner_w: usize, is_editing: bool) -> u16 {
    if !is_editing {
        return 3;
    }
    let editor_w = inner_w.saturating_sub(QUERY_PROMPT_WIDTH).max(1);
    let visual_lines: usize = if buf.is_empty() {
        1
    } else {
        buf.split('\n')
            .map(|line| {
                let w: usize = line.chars().map(|c| c.width().unwrap_or(0)).sum();
                w.max(1).div_ceil(editor_w)
            })
            .sum()
    };
    (visual_lines as u16 + 2).clamp(3, 7)
}

pub fn chunk_query_buffer(
    buf: &str,
    line0_cap: usize,
    inner_w: usize,
) -> Vec<(usize, usize, &str)> {
    if buf.is_empty() {
        return vec![(0, 0, "")];
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut cap = line0_cap.max(1);

    while start < buf.len() {
        let mut byte_count = 0;
        for (char_count, (idx, ch)) in buf[start..].char_indices().enumerate() {
            if char_count >= cap {
                break;
            }
            byte_count = idx + ch.len_utf8();
        }
        let end = start + byte_count;
        chunks.push((start, end, &buf[start..end]));
        start = end;
        cap = inner_w.max(1);
    }
    chunks
}

pub fn cursor_line_and_col(
    buf: &str,
    cursor: usize,
    line0_cap: usize,
    inner_w: usize,
    prefix_len: usize,
) -> (usize, usize) {
    let cursor = cursor.min(buf.len());
    let chunks = chunk_query_buffer(buf, line0_cap, inner_w);
    for (line_idx, (start, end, _)) in chunks.iter().enumerate() {
        if cursor >= *start && (cursor < *end || line_idx == chunks.len() - 1) {
            let char_offset = buf[*start..cursor.min(*end)].chars().count();
            let col = if line_idx == 0 {
                prefix_len + char_offset
            } else {
                char_offset
            };
            return (line_idx, col);
        }
    }
    (0, prefix_len)
}

pub fn render_search_bar(frame: &mut Frame, area: Rect, app: &App) {
    let is_editing = matches!(app.mode, Mode::Search);
    let title = if is_editing {
        " Search [/] [Filter or SQL — Enter:run/done, Esc:clear] "
    } else {
        " Search [/] "
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::border_style(is_editing));

    let inner_width = area.width.saturating_sub(2).max(1) as usize;
    let line0_cap = inner_width.saturating_sub(3);

    let (lines, cursor_line, cursor_col) = if app.search_query.is_empty() {
        let span = Span::styled(
            "Type / to filter or enter SQL (SELECT, SHOW, WITH...)",
            theme::muted_style(),
        );
        (vec![Line::from(vec![Span::raw(" / "), span])], 0, 3)
    } else {
        let text_style = if app.search_all_selected {
            theme::query_selection_style()
        } else {
            theme::bold_text_style()
        };
        let mut lines = Vec::new();
        let mut last_line_chars = 0usize;
        for (raw_idx, raw_line) in app.search_query.split('\n').enumerate() {
            let cap = if raw_idx == 0 { line0_cap } else { inner_width };
            let chunks = chunk_query_buffer(raw_line, cap, inner_width);
            for (chunk_idx, (_, _, chunk_str)) in chunks.iter().enumerate() {
                last_line_chars = chunk_str.chars().count();
                if raw_idx == 0 && chunk_idx == 0 {
                    lines.push(Line::from(vec![
                        Span::raw(" / "),
                        Span::styled(*chunk_str, text_style),
                    ]));
                    last_line_chars += 3;
                } else {
                    lines.push(Line::from(vec![Span::styled(*chunk_str, text_style)]));
                }
            }
        }
        if app.search_query.contains('\n') {
            let cline = lines.len().saturating_sub(1);
            (lines, cline, last_line_chars)
        } else {
            let (cline, ccol) = cursor_line_and_col(
                &app.search_query,
                app.search_query.len(),
                line0_cap,
                inner_width,
                3,
            );
            (lines, cline, ccol)
        }
    };

    let visible_lines = area.height.saturating_sub(2).max(1) as usize;
    let mut scroll_y: u16 = 0;
    if is_editing && cursor_line >= visible_lines {
        scroll_y = (cursor_line - visible_lines + 1) as u16;
    }

    let p = Paragraph::new(lines).block(block).scroll((scroll_y, 0));
    frame.render_widget(p, area);

    if is_editing && cursor_line >= scroll_y as usize {
        let rel_line = cursor_line - scroll_y as usize;
        let cursor_x = area.x + 1 + (cursor_col as u16);
        let cursor_y = area.y + 1 + (rel_line as u16);
        if cursor_y < area.y + area.height - 1 && cursor_x < area.x + area.width - 1 {
            frame.set_cursor_position((cursor_x, cursor_y));
        }
    }
}

pub fn render_query_bar(frame: &mut Frame, area: Rect, app: &App) {
    let effective_screen = if let Screen::Help = &app.screen {
        app.prev_screen.as_deref().unwrap_or(&app.screen)
    } else {
        &app.screen
    };
    let is_editing = matches!(app.mode, Mode::QueryInput);
    let is_table_view = matches!(
        effective_screen,
        Screen::Actions(state)
            if matches!(
                crate::app::ACTIONS.get(state.selected).map(|(_, _, a)| a),
                Some(crate::app::Action::TableView | crate::app::Action::AllTableView)
            ) && (state.drilldown.as_ref().is_some_and(|d| d.is_leaf())
                    || state.custom_sql.is_some()
                    || state.table.is_empty()
                    || state.results.as_ref().is_some_and(|results| results.is_paginated))
    );

    let table_scope = match effective_screen {
        Screen::Actions(state) if !state.table.is_empty() => {
            format!(" — {} › {} › {} ", state.catalog, state.schema, state.table)
        }
        Screen::Actions(_) => " — Ad-hoc SQL ".to_string(),
        _ => " ".to_string(),
    };

    let vim_mode = match effective_screen {
        Screen::Actions(state) => state
            .results
            .as_ref()
            .map(|r| r.query_editor.mode())
            .unwrap_or_default(),
        _ => crate::app::VimMode::Insert,
    };
    let title = if is_editing {
        let mode = match vim_mode {
            crate::app::VimMode::Insert => "INSERT - Enter: run, Esc: normal mode",
            crate::app::VimMode::Normal => "NORMAL - i: insert, Enter: run, Esc: cancel",
            crate::app::VimMode::Visual => "VISUAL - y: yank, d: delete, Esc: normal mode",
        };
        format!(" Table Query Bar{table_scope}[{mode}] ")
    } else if is_table_view {
        format!(" Table Query Bar{table_scope}[Press 'q' or ':' to write query] ")
    } else {
        format!(" Table Query Bar{table_scope}[Disabled - Active only in full data table view] ")
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::style(theme::query_bar_border_color(
            is_editing,
            is_table_view,
            app.active_panel == crate::app::ActivePanel::MenuPane,
        )));

    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let prefix_w = (QUERY_PROMPT_WIDTH as u16).min(inner.width);
    let [prefix_area, editor_area] =
        Layout::horizontal([Constraint::Length(prefix_w), Constraint::Min(0)]).areas(inner);

    let prompt = Paragraph::new(Line::from(Span::styled(
        QUERY_PROMPT,
        theme::warning_style(),
    )));
    frame.render_widget(prompt, prefix_area);

    if editor_area.width == 0 || editor_area.height == 0 {
        return;
    }

    let active_results = match effective_screen {
        Screen::Actions(state) => {
            let is_partitions_or_schema = matches!(
                crate::app::ACTIONS.get(state.selected).map(|(_, _, a)| a),
                Some(crate::app::Action::Partitions | crate::app::Action::Schema)
            );
            if !is_partitions_or_schema {
                state.results.as_ref()
            } else {
                None
            }
        }
        _ => None,
    };

    if let Some(res) = active_results {
        res.query_editor
            .sync_from_buffer(&res.query_buffer, res.query_cursor);
        res.query_editor
            .render(editor_area, frame.buffer_mut(), is_editing);
        if res.query_buffer.is_empty() {
            render_placeholder(frame, editor_area);
        }
        if is_editing
            && let Some(pos) = res.query_editor.cursor_screen_position()
            && editor_area.contains(pos)
        {
            frame.set_cursor_position(pos);
        }
    } else {
        let buf = match effective_screen {
            Screen::Actions(state) => state.query_buffer.as_str(),
            _ => "",
        };
        if buf.is_empty() {
            render_placeholder(frame, editor_area);
        } else {
            let mut preview_state = EditorState::new(Lines::from(buf));
            preview_state.set_highlights(super::sql_highlight::highlights(buf));
            let editor_theme = EditorTheme::default()
                .base(theme::text_style())
                .cursor_style(Style::default())
                .hide_status_line();
            EditorView::new(&mut preview_state)
                .wrap(true)
                .theme(editor_theme)
                .render(editor_area, frame.buffer_mut());
        }
        if is_editing {
            frame.set_cursor_position((editor_area.x, editor_area.y));
        }
    }
}

fn render_placeholder(frame: &mut Frame, area: Rect) {
    let placeholder = Paragraph::new(Line::from(Span::styled(
        "Write query (e.g. SELECT * FROM table)...",
        theme::muted_style(),
    )));
    frame.render_widget(placeholder, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{ActionState, ResultsState};
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn render_query_bar_shows_prompt_mode_and_sql_highlight_without_breaking_search_bar() {
        let mut app = App::new(crate::config::ConnectionConfig::default(), false);
        app.mode = Mode::QueryInput;
        app.screen = Screen::Actions(ActionState {
            catalog: "iceberg".into(),
            schema: "sales".into(),
            table: "orders".into(),
            selected: crate::app::Action::TableView.index(),
            query_buffer: "SELECT id FROM orders".into(),
            query_cursor: 21,
            results: Some(ResultsState {
                query_buffer: "SELECT id FROM orders".into(),
                query_cursor: 21,
                is_paginated: true,
                ..Default::default()
            }),
            ..Default::default()
        });

        let mut term = Terminal::new(TestBackend::new(100, 5)).unwrap();
        term.draw(|f| render_query_bar(f, Rect::new(0, 0, 100, 3), &app))
            .unwrap();

        let buf = term.backend().buffer();
        let row0: String = (0..100).map(|x| buf.cell((x, 0)).unwrap().symbol()).collect();
        let row1: String = (0..100).map(|x| buf.cell((x, 1)).unwrap().symbol()).collect();
        assert!(row0.contains("INSERT - Enter: run, Esc: normal mode"));
        assert!(row1.contains(" SQL > SELECT id FROM orders"));
        assert_eq!(
            buf.cell((8, 1)).unwrap().fg,
            theme::sql_keyword_style().fg.unwrap()
        );
        // Hardware cursor placed at end of "SELECT id FROM orders" (1 + 7 + 21 = 29).
        assert_eq!(term.get_cursor_position().unwrap(), (29, 1).into());

        // Search bar still renders cleanly.
        app.mode = Mode::Search;
        app.search_query = "orders".into();
        let mut sterm = Terminal::new(TestBackend::new(60, 3)).unwrap();
        sterm
            .draw(|f| render_search_bar(f, Rect::new(0, 0, 60, 3), &app))
            .unwrap();
        let sbuf = sterm.backend().buffer();
        let srow1: String = (0..60).map(|x| sbuf.cell((x, 1)).unwrap().symbol()).collect();
        assert!(srow1.contains(" / orders"));
    }

    #[test]
    fn query_bar_title_shows_normal_visual_and_disabled_states() {
        let mut app = App::new(crate::config::ConnectionConfig::default(), false);
        app.mode = Mode::QueryInput;
        app.screen = Screen::Actions(ActionState {
            catalog: "c".into(),
            schema: "s".into(),
            table: "t".into(),
            selected: crate::app::Action::TableView.index(),
            query_buffer: "SELECT 1".into(),
            query_cursor: 8,
            results: Some(ResultsState {
                query_buffer: "SELECT 1".into(),
                query_cursor: 8,
                is_paginated: true,
                ..Default::default()
            }),
            ..Default::default()
        });

        let draw_title = |app: &App| -> String {
            let mut term = Terminal::new(TestBackend::new(100, 3)).unwrap();
            term.draw(|f| render_query_bar(f, Rect::new(0, 0, 100, 3), app))
                .unwrap();
            let buf = term.backend().buffer();
            (0..100).map(|x| buf.cell((x, 0)).unwrap().symbol()).collect()
        };

        if let Screen::Actions(ref mut s) = app.screen
            && let Some(ref mut r) = s.results
        {
            r.query_editor.handle_key(
                crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Esc),
                80,
                &mut || None,
            );
        }
        assert!(draw_title(&app).contains("[NORMAL - i: insert, Enter: run, Esc: cancel]"));

        if let Screen::Actions(ref mut s) = app.screen
            && let Some(ref mut r) = s.results
        {
            r.query_editor.handle_key(
                crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('v')),
                80,
                &mut || None,
            );
        }
        assert!(draw_title(&app).contains("[VISUAL - y: yank, d: delete, Esc: normal mode]"));

        app.mode = Mode::Normal;
        if let Screen::Actions(ref mut s) = app.screen {
            s.selected = crate::app::Action::Schema.index();
            s.results = None;
        }
        assert!(draw_title(&app).contains("[Disabled - Active only in full data table view]"));
    }

    #[test]
    fn query_bar_height_clamps_between_3_and_7_for_wrapped_and_multiline_sql() {
        assert_eq!(query_bar_height("SELECT 1", 40, false), 3);
        assert_eq!(query_bar_height("SELECT 1", 40, true), 3);
        assert_eq!(query_bar_height("SELECT 1\nFROM t\nWHERE 1=1", 40, true), 5);
        let many_lines = (0..10).map(|i| format!("col_{i}")).collect::<Vec<_>>().join("\n");
        assert_eq!(query_bar_height(&many_lines, 40, true), 7);
    }

    #[test]
    fn query_bar_enables_editing_and_shows_adhoc_scope_for_search_sql() {
        let mut app = App::new(crate::config::ConnectionConfig::default(), false);
        app.screen = Screen::Actions(crate::app::ActionState {
            selected: crate::app::Action::TableView.index(),
            custom_sql: Some("SELECT 1".into()),
            query_buffer: "SELECT 1".into(),
            query_cursor: 8,
            results: Some(ResultsState {
                query_buffer: "SELECT 1".into(),
                query_cursor: 8,
                is_paginated: false,
                ..Default::default()
            }),
            ..Default::default()
        });

        let mut term = Terminal::new(TestBackend::new(100, 3)).unwrap();
        term.draw(|f| render_query_bar(f, Rect::new(0, 0, 100, 3), &app))
            .unwrap();
        let buf = term.backend().buffer();
        let title: String = (0..100).map(|x| buf.cell((x, 0)).unwrap().symbol()).collect();
        assert!(title.contains("Ad-hoc SQL"), "unexpected title: {title}");
        assert!(
            title.contains("[Press 'q' or ':' to write query]"),
            "query bar should be enabled for ad-hoc SQL: {title}"
        );
    }

    #[test]
    fn render_search_bar_shows_sql_hint_and_selection_style() {
        let mut app = App::new(crate::config::ConnectionConfig::default(), false);
        app.mode = Mode::Search;

        let mut term = Terminal::new(TestBackend::new(100, 3)).unwrap();
        term.draw(|f| render_search_bar(f, Rect::new(0, 0, 100, 3), &app))
            .unwrap();
        let row0: String = (0..100)
            .map(|x| term.backend().buffer().cell((x, 0)).unwrap().symbol())
            .collect();
        let row1: String = (0..100)
            .map(|x| term.backend().buffer().cell((x, 1)).unwrap().symbol())
            .collect();
        assert!(row0.contains("Filter or SQL"));
        assert!(row1.contains("SELECT, SHOW, WITH"));

        app.search_query = "SELECT 1".into();
        app.search_all_selected = true;
        term.draw(|f| render_search_bar(f, Rect::new(0, 0, 100, 3), &app))
            .unwrap();
        let cell_style = term.backend().buffer().cell((4, 1)).unwrap().style();
        assert!(
            cell_style
                .add_modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
    }
}
