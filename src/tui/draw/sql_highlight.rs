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

//! Lightweight SQL syntax highlighting for the query bar. Maps SQL tokens onto
//! `edtui::Highlight` ranges using terminal-native ANSI styles from `theme`.

use edtui::{Highlight, Index2};
use ratatui::style::Style;

use crate::tui::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Plain,
    Keyword,
    Str,
    Number,
    Comment,
    QuotedIdent,
}

impl Class {
    fn style(self) -> Style {
        match self {
            Class::Plain => theme::bold_text_style(),
            Class::Keyword => theme::sql_keyword_style(),
            Class::Str => theme::sql_string_style(),
            Class::Number => theme::number_bold_style(),
            Class::Comment => theme::sql_comment_style(),
            Class::QuotedIdent => theme::sql_ident_style(),
        }
    }
}

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "IN",
    "IS",
    "NULL",
    "LIKE",
    "BETWEEN",
    "AS",
    "ON",
    "JOIN",
    "LEFT",
    "RIGHT",
    "INNER",
    "OUTER",
    "FULL",
    "CROSS",
    "USING",
    "GROUP",
    "BY",
    "ORDER",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "DISTINCT",
    "UNION",
    "ALL",
    "EXCEPT",
    "INTERSECT",
    "WITH",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "ASC",
    "DESC",
    "CAST",
    "TRUE",
    "FALSE",
    "EXISTS",
    "OVER",
    "PARTITION",
    "SHOW",
    "DESCRIBE",
    "EXPLAIN",
    "TABLE",
    "TABLES",
    "SCHEMAS",
    "CATALOGS",
    "COLUMNS",
    "VALUES",
    "INSERT",
    "INTO",
    "CREATE",
    "DROP",
    "ALTER",
    "DELETE",
    "UPDATE",
    "SET",
    "TIMESTAMP",
    "DATE",
    "INTERVAL",
    "ANY",
    "SOME",
    "UNNEST",
    "TABLESAMPLE",
    "FETCH",
    "FIRST",
    "NEXT",
    "ROWS",
    "ONLY",
];

fn is_keyword(word: &str) -> bool {
    KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(word))
}

/// Classifies every byte of `sql`; `out[i]` is the class of byte `i`.
fn classify(sql: &str) -> Vec<Class> {
    let bytes = sql.as_bytes();
    let mut out = vec![Class::Plain; bytes.len()];
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let start = i;
        let class = if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            Class::Comment
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            Class::Comment
        } else if b == b'\'' || b == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b {
                    // a doubled quote is an escaped quote
                    if bytes.get(i + 1) == Some(&b) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            if b == b'\'' {
                Class::Str
            } else {
                Class::QuotedIdent
            }
        } else if b.is_ascii_digit() {
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            Class::Number
        } else if b.is_ascii_alphabetic() || b == b'_' {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if is_keyword(&sql[start..i]) {
                Class::Keyword
            } else {
                Class::Plain
            }
        } else {
            i += 1;
            Class::Plain
        };
        for slot in &mut out[start..i] {
            *slot = class;
        }
    }
    out
}

/// Converts SQL token classifications into inclusive `(row, char_col)`
/// `edtui::Highlight` ranges.
pub fn highlights(sql: &str) -> Vec<Highlight> {
    if sql.is_empty() {
        return Vec::new();
    }
    let classes = classify(sql);
    let mut out = Vec::new();
    let mut row = 0usize;
    let mut col = 0usize;
    let mut active: Option<(usize, usize, Class)> = None;

    for (byte_idx, ch) in sql.char_indices() {
        if ch == '\n' {
            if let Some((start, end, cls)) = active.take() {
                out.push(Highlight::new(
                    Index2::new(row, start),
                    Index2::new(row, end),
                    cls.style(),
                ));
            }
            row += 1;
            col = 0;
            continue;
        }
        let cls = classes.get(byte_idx).copied().unwrap_or(Class::Plain);
        match active {
            Some((start, _, prev)) if prev == cls => {
                active = Some((start, col, cls));
            }
            Some((start, end, prev)) => {
                out.push(Highlight::new(
                    Index2::new(row, start),
                    Index2::new(row, end),
                    prev.style(),
                ));
                active = Some((col, col, cls));
            }
            None => {
                active = Some((col, col, cls));
            }
        }
        col += 1;
    }

    if let Some((start, end, cls)) = active {
        out.push(Highlight::new(
            Index2::new(row, start),
            Index2::new(row, end),
            cls.style(),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use edtui::{EditorState, EditorTheme, EditorView, Lines};
    use ratatui::{buffer::Buffer, layout::Rect, widgets::Widget};

    #[test]
    fn highlights_tokens_with_terminal_native_theme_styles() {
        let sql = "SELECT id, 'a''b', 42 FROM t -- tail\nWHERE x = \"c\"";
        let hl = highlights(sql);

        let style_at = |row: usize, col: usize| {
            hl.iter()
                .find(|h| h.contains(&Index2::new(row, col)))
                .unwrap_or_else(|| panic!("missing highlight at ({row}, {col})"))
                .style
        };

        assert_eq!(style_at(0, 0), Class::Keyword.style()); // SELECT
        assert_eq!(style_at(0, 7), Class::Plain.style()); // id
        assert_eq!(style_at(0, 11), Class::Str.style()); // 'a''b'
        assert_eq!(style_at(0, 19), Class::Number.style()); // 42
        assert_eq!(style_at(0, 22), Class::Keyword.style()); // FROM
        assert_eq!(style_at(0, 29), Class::Comment.style()); // -- tail
        assert_eq!(style_at(1, 0), Class::Keyword.style()); // WHERE
        assert_eq!(style_at(1, 10), Class::QuotedIdent.style()); // "c"
    }

    #[test]
    fn identifiers_containing_keywords_are_not_keywords() {
        let sql = "selected_at from_x";
        let hl = highlights(sql);
        assert!(hl.iter().all(|h| h.style == Class::Plain.style()));
    }

    #[test]
    fn multibyte_and_multiline_highlights_align_with_edtui_cells() {
        use edtui::actions::{Execute, SelectInnerBetween};

        let sql = "SELECT 'héllo' FROM t";
        let mut state = EditorState::new(Lines::from(sql));
        state.set_highlights(highlights(sql));
        state.cursor = Index2::new(0, 9);
        SelectInnerBetween::new('\'', '\'').execute(&mut state);

        let area = Rect::new(0, 0, 30, 1);
        let mut buf = Buffer::empty(area);
        EditorView::new(&mut state)
            .theme(
                EditorTheme::default()
                    .base(theme::text_style())
                    .selection_style(theme::query_selection_style())
                    .cursor_style(Style::default())
                    .hide_status_line(),
            )
            .render(area, &mut buf);

        assert_eq!(
            buf.cell((0, 0)).unwrap().fg,
            theme::sql_keyword_style().fg.unwrap()
        );
        // 'héllo' is selected with REVERSED style overriding highlight
        assert!(
            buf.cell((8, 0))
                .unwrap()
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
        assert_eq!(
            buf.cell((15, 0)).unwrap().fg,
            theme::sql_keyword_style().fg.unwrap()
        );
    }
}
