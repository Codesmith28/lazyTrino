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
use std::collections::{HashMap, HashSet};

use crate::config::ConnectionConfig;
use crate::trino::client::TrinoClient;

#[derive(Clone, Debug, PartialEq)]
pub enum QueryStatus {
    Running,
    Success,
    Error,
}

#[derive(Clone, Debug)]
pub struct QueryLogEntry {
    pub id: usize,
    pub sql: String,
    pub status: QueryStatus,
    pub duration_ms: Option<u64>,
    pub row_count: Option<usize>,
    pub error_msg: Option<String>,
    /// Answered from the query cache instead of being sent to Trino.
    pub cached: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VerticalColumn {
    pub index: usize,
    pub name: String,
    pub data_type: String,
    pub is_nullable: String,
    pub key_meta: String,
    pub description: String,
}

/// Returns the subset of column names to include in a `SELECT` list when a
/// table has known Parquet schema-drift columns (`excluded_columns`) that
/// failed with `"Unsupported Trino column type (...) for Parquet column (...)"`.
///
/// By default (`excluded_columns` is empty), returns an empty list so callers
/// use `SELECT *` and include every column (including healthy `map` and `row`
/// columns). Also falls back to an empty list (`SELECT *`) when no columns
/// are cached or when excluding `excluded_columns` would leave nothing or
/// exclude nothing.
pub fn safe_select_columns(
    columns: &[VerticalColumn],
    excluded_columns: &HashSet<String>,
) -> Vec<String> {
    if columns.is_empty() || excluded_columns.is_empty() {
        return Vec::new();
    }
    let safe: Vec<String> = columns
        .iter()
        .filter(|c| !excluded_columns.contains(&c.name.trim().to_ascii_lowercase()))
        .map(|c| c.name.clone())
        .collect();
    if safe.is_empty() || safe.len() == columns.len() {
        Vec::new()
    } else {
        safe
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ActivePanel {
    MenuPane,
    MainViewer,
}

#[derive(Clone)]
pub struct ConnectState {
    pub url: String,
    pub user: String,
    pub password: String,
    pub focused: usize,
    pub loading: bool,
    pub error: Option<String>,
}

impl Default for ConnectState {
    fn default() -> Self {
        let default_config = ConnectionConfig::default();
        Self {
            url: default_config.url,
            user: default_config.user,
            password: String::new(),
            focused: 0,
            loading: false,
            error: None,
        }
    }
}

#[derive(Clone)]
pub struct CatalogState {
    pub items: Vec<String>,
    pub selected: usize,
}

#[derive(Clone)]
pub struct SchemaState {
    pub catalog: String,
    pub items: Vec<String>,
    pub selected: usize,
}

#[derive(Clone)]
pub struct TableState {
    pub catalog: String,
    pub schema: String,
    pub items: Vec<String>,
    pub selected: usize,
}

pub trait SelectableList {
    fn items(&self) -> &[String];
    fn selected(&self) -> usize;
    fn set_selected(&mut self, selected: usize);
    fn selected_item(&self) -> Option<&str> {
        let items = self.items();
        let idx = self.selected();
        if idx < items.len() {
            Some(&items[idx])
        } else {
            None
        }
    }
}

impl SelectableList for CatalogState {
    fn items(&self) -> &[String] {
        &self.items
    }
    fn selected(&self) -> usize {
        self.selected
    }
    fn set_selected(&mut self, selected: usize) {
        self.selected = selected;
    }
}

impl SelectableList for SchemaState {
    fn items(&self) -> &[String] {
        &self.items
    }
    fn selected(&self) -> usize {
        self.selected
    }
    fn set_selected(&mut self, selected: usize) {
        self.selected = selected;
    }
}

impl SelectableList for TableState {
    fn items(&self) -> &[String] {
        &self.items
    }
    fn selected(&self) -> usize {
        self.selected
    }
    fn set_selected(&mut self, selected: usize) {
        self.selected = selected;
    }
}

/// Ordered partition-column layout + storage location for a table, parsed
/// once (per table) from a live `SHOW CREATE TABLE` response during table
/// entry recon. `partitioned_by` is empty for unpartitioned tables. This is
/// always derived dynamically from that table's own DDL — never hardcoded
/// by table/schema name.
#[derive(Clone, Debug, Default)]
pub struct TableRecon {
    pub partitioned_by: Vec<String>,
    pub location: String,
    /// Raw `SHOW CREATE TABLE` DDL text fetched during recon. Cached here so
    /// `Action::TableDDL` can render it instantly without re-querying Trino.
    pub ddl_text: String,
}

/// Tracks cd/ls-style drill-down progress through a partitioned table's
/// hierarchy: which partition columns exist (from `TableRecon`), which
/// values have been fixed so far (`path`), and the distinct values shown
/// at each previously-visited depth (`levels_cache`, so navigating back up
/// with `h` doesn't need to re-query Trino).
#[derive(Clone, Debug, Default)]
pub struct DrillDownState {
    pub partition_cols: Vec<String>,
    pub path: Vec<(String, String)>,
    pub levels_cache: Vec<Vec<String>>,
    pub selected: usize,
    pub loading: bool,
    pub error: Option<String>,
    pub truncated: bool,
    pub table_count: Option<usize>,
    pub table_count_loading: bool,
    pub counts_cache: HashMap<Vec<(String, String)>, usize>,
    pub current_count_loading: bool,
    pub path_cursors: HashMap<Vec<(String, String)>, usize>,
    /// Value to put the cursor on once the current level's values arrive
    /// (set when going up into a level that was never loaded, e.g. after
    /// restoring a saved view deep in the hierarchy).
    pub focus_value: Option<String>,
}

impl DrillDownState {
    /// Depth (0-based) of the level currently being displayed, i.e. how
    /// many partition columns have already been fixed.
    pub fn depth(&self) -> usize {
        self.path.len()
    }

    /// True once every partition column has a fixed value and the caller
    /// should switch to the leaf record view instead of another distinct
    /// value list.
    pub fn is_leaf(&self) -> bool {
        self.path.len() >= self.partition_cols.len()
    }

    /// The next partition column to fetch distinct values for, if any
    /// levels remain.
    pub fn next_column(&self) -> Option<&str> {
        self.partition_cols.get(self.path.len()).map(|s| s.as_str())
    }

    /// Cached record count for `value` at the level currently displayed.
    pub fn count_for_value(&self, value: &str) -> Option<usize> {
        let column = self.next_column()?;
        let mut key = self.path.clone();
        key.push((column.to_string(), value.to_string()));
        self.counts_cache.get(&key).copied()
    }

    /// Gets the cached count for the current partition path (or table count if path is empty).
    pub fn current_count(&self) -> Option<usize> {
        self.counts_cache
            .get(&self.path)
            .copied()
            .or(if self.path.is_empty() {
                self.table_count
            } else {
                None
            })
    }

    /// Gets the cached count for a specific prefix of the path up to `depth`.
    pub fn count_at_depth(&self, depth: usize) -> Option<usize> {
        if depth == 0 {
            self.table_count
                .or_else(|| self.counts_cache.get(&vec![]).copied())
        } else {
            let prefix: Vec<(String, String)> = self.path[..depth.min(self.path.len())].to_vec();
            self.counts_cache.get(&prefix).copied()
        }
    }
}

#[derive(Clone, Default)]
pub struct ActionState {
    pub catalog: String,
    pub schema: String,
    pub table: String,
    pub selected: usize,
    pub query_buffer: String,
    pub query_cursor: usize,
    pub results: Option<ResultsState>,
    pub metadata: Option<TableRecon>,
    /// True until `SHOW CREATE TABLE` (the DDL/partition-layout part of
    /// recon) resolves. Only gates `Table DDL` and `Table View`, which only
    /// need `metadata`, not the slower `$partitions`/info-schema queries.
    pub ddl_loading: bool,
    /// True until the `$partitions` and `information_schema.columns` recon
    /// queries resolve. Gates `Partitions` and `Schema`.
    pub metadata_loading: bool,
    pub drilldown: Option<DrillDownState>,
    /// SQL the user ran from the query bar, when the current view is not
    /// the one the app generated for this location. Cleared whenever
    /// navigation regenerates the query.
    pub custom_sql: Option<String>,
    /// Column / partition-expression types, so predicate values are written
    /// as literals of the right type (see `queries::sql_literal`).
    pub column_types: crate::trino::queries::ColumnTypes,
    pub pending_action: Option<usize>,
    /// Predicate automatically added to recover from Trino split-generation
    /// failures on older partitions (e.g. `"date" >= '2026-11-16'`).
    pub auto_split_scope: Option<String>,
}

/// Editing mode of the SQL query panel (vim-style). The panel opens in
/// `Insert`, so typing works immediately; `Esc` drops to `Normal`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VimMode {
    #[default]
    Insert,
    Normal,
    Visual,
}

#[derive(Clone, Debug, Default)]
pub struct ResultsState {
    pub query_editor: crate::tui::handler::query_editor::QueryEditor,
    pub query_buffer: String,
    pub query_cursor: usize,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub scroll_v: Cell<usize>,
    pub scroll_h: Cell<usize>,
    pub selected_row: usize,
    pub selected_col: usize,
    pub last_selected_row: Cell<usize>,
    /// Lines of the selected row hidden above the viewport, for a row taller
    /// than the viewport (e.g. a long DDL cell). Set by keys / wheel, clamped
    /// by the renderer, which also records the geometry below.
    pub row_line_offset: Cell<usize>,
    /// The selected row `row_line_offset` belongs to (it resets on change).
    pub row_offset_for: Cell<usize>,
    pub sel_row_height: Cell<usize>,
    pub viewport_lines: Cell<usize>,
    pub last_selected_col: Cell<usize>,
    pub loading: bool,
    pub error: Option<String>,
    pub is_paginated: bool,
    pub catalog: String,
    pub schema: String,
    pub table: String,
    pub offset: usize,
    pub page_size: usize,
    pub is_fetching_next_page: bool,
    pub has_more_rows: bool,
    pub invalid_query_error: Option<String>,
    /// Partition predicates (`col`, `value`) baked into this view's query,
    /// e.g. when viewing leaf-level records reached via partition
    /// drill-down. Empty for ordinary (non-drill-down) queries. Threaded
    /// through to `FetchNextPage` so infinite scroll keeps the same
    /// predicate on subsequent pages.
    pub filters: Vec<(String, String)>,
    pub total_count: Option<usize>,
    pub total_count_loading: bool,
    pub table_count: Option<usize>,
    pub base_query: Option<String>,
    pub unfiltered_rows: Option<Vec<Vec<String>>>,
    pub column_filters: HashMap<String, ColumnFilter>,
    pub col_distinct_values: HashMap<String, Vec<String>>,
    /// Columns whose `col_distinct_values` entry is the table's full value
    /// list fetched from Trino, rather than just what the loaded rows hold.
    pub col_values_full: HashSet<String>,
    /// Of those, the ones cut off at `COLUMN_VALUES_LIMIT` (more exist).
    pub col_values_truncated: HashSet<String>,
    pub hidden_columns: HashSet<String>,
    pub sort: Option<(String, SortDirection)>,
    pub unsorted_rows: Option<Vec<Vec<String>>>,
    pub visual_mode: VisualMode,
    pub flattened_fields: Vec<crate::trino::flatten::FlattenedField>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VisualMode {
    #[default]
    None,
    Line {
        anchor_row: usize,
    },
    Block {
        anchor_row: usize,
        anchor_col: usize,
    },
}

/// Smallest scroll offset that keeps `cursor` inside a window of `visible`
/// rows starting at `scroll`.
pub fn scroll_into_view(cursor: usize, scroll: usize, visible: usize) -> usize {
    let visible = visible.max(1);
    if cursor < scroll {
        cursor
    } else if cursor >= scroll + visible {
        cursor + 1 - visible
    } else {
        scroll
    }
}

/// Rows a modal's list area has when the terminal is `height` tall, before
/// the first frame reports the real number (the list is the modal minus its
/// borders, search box and hint line).
pub fn estimated_modal_list_rows(medium_modal_height: u16) -> usize {
    medium_modal_height.saturating_sub(7).max(1) as usize
}

pub fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut result = String::with_capacity(s.len() + s.len() / 3);
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len();
    for (i, c) in chars.iter().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(*c);
    }
    result
}

impl ResultsState {
    /// Forgets the value lists fetched from Trino for the filter modal (a
    /// refresh may have changed them); lists built from loaded rows stay.
    pub fn forget_fetched_values(&mut self) {
        let full = std::mem::take(&mut self.col_values_full);
        self.col_distinct_values
            .retain(|col, _| !full.contains(col));
        self.col_values_truncated.clear();
    }

    /// The fetched value lists of this grid, if it is showing the partition
    /// `filters` (a different partition has different values).
    pub fn fetched_values_for(
        &self,
        filters: &[(String, String)],
    ) -> (
        HashMap<String, Vec<String>>,
        HashSet<String>,
        HashSet<String>,
    ) {
        if self.filters != filters {
            return Default::default();
        }
        let distinct = self
            .col_distinct_values
            .iter()
            .filter(|(col, _)| self.col_values_full.contains(*col))
            .map(|(col, vals)| (col.clone(), vals.clone()))
            .collect();
        (
            distinct,
            self.col_values_full.clone(),
            self.col_values_truncated.clone(),
        )
    }

    pub fn is_column_visible(&self, col_name: &str) -> bool {
        !self.hidden_columns.contains(col_name)
    }

    pub fn visible_columns(&self) -> Vec<(usize, &String)> {
        if self.hidden_columns.is_empty() {
            self.columns.iter().enumerate().collect()
        } else {
            let vis: Vec<_> = self
                .columns
                .iter()
                .enumerate()
                .filter(|(_, c)| !self.hidden_columns.contains(*c))
                .collect();
            if vis.is_empty() {
                self.columns.iter().enumerate().collect()
            } else {
                vis
            }
        }
    }

    pub fn next_visible_col(&self) -> usize {
        let vis = self.visible_columns();
        if vis.is_empty() {
            return self.selected_col;
        }
        if let Some(pos) = vis.iter().position(|(idx, _)| *idx == self.selected_col) {
            let next_pos = (pos + 1).min(vis.len() - 1);
            vis[next_pos].0
        } else {
            vis.iter()
                .find(|(idx, _)| *idx > self.selected_col)
                .map(|(idx, _)| *idx)
                .unwrap_or_else(|| vis.last().map(|(idx, _)| *idx).unwrap_or(0))
        }
    }

    pub fn prev_visible_col(&self) -> usize {
        let vis = self.visible_columns();
        if vis.is_empty() {
            return self.selected_col;
        }
        if let Some(pos) = vis.iter().position(|(idx, _)| *idx == self.selected_col) {
            let prev_pos = pos.saturating_sub(1);
            vis[prev_pos].0
        } else {
            vis.iter()
                .rfind(|(idx, _)| *idx < self.selected_col)
                .map(|(idx, _)| *idx)
                .unwrap_or_else(|| vis.first().map(|(idx, _)| *idx).unwrap_or(0))
        }
    }

    pub fn first_visible_col(&self) -> usize {
        self.visible_columns()
            .first()
            .map(|(idx, _)| *idx)
            .unwrap_or(0)
    }

    pub fn last_visible_col(&self) -> usize {
        self.visible_columns()
            .last()
            .map(|(idx, _)| *idx)
            .unwrap_or(0)
    }

    pub fn has_query_selection(&self) -> bool {
        self.query_editor.has_selection()
    }

    pub fn clear_selection(&mut self) {
        self.query_editor.clear_selection();
    }

    /// Scrolls inside the selected row when it is taller than the viewport.
    /// Returns true when it moved (the key / wheel event is consumed); false
    /// when the row fits, or its top / bottom was reached — so the caller
    /// moves on to the previous / next row.
    pub fn scroll_within_row(&self, delta: isize) -> bool {
        if self.visual_mode != VisualMode::None {
            return false;
        }
        let max = self
            .sel_row_height
            .get()
            .saturating_sub(self.viewport_lines.get());
        if max == 0 {
            return false;
        }
        let cur = self.row_line_offset.get();
        let new = (cur as isize + delta).clamp(0, max as isize) as usize;
        if new == cur {
            return false;
        }
        self.row_line_offset.set(new);
        true
    }

    /// Lines per page when scrolling inside a tall row.
    pub fn row_scroll_page(&self) -> isize {
        self.viewport_lines.get().saturating_sub(1).max(1) as isize
    }

    pub fn is_in_visual_mode(&self) -> bool {
        self.visual_mode != VisualMode::None
    }

    pub fn enter_visual_line(&mut self) {
        self.visual_mode = VisualMode::Line {
            anchor_row: self.selected_row,
        };
    }

    pub fn enter_visual_block(&mut self) {
        self.visual_mode = VisualMode::Block {
            anchor_row: self.selected_row,
            anchor_col: self.selected_col,
        };
    }

    pub fn exit_visual_mode(&mut self) {
        self.visual_mode = VisualMode::None;
    }

    pub fn toggle_visual_ends(&mut self) {
        match self.visual_mode {
            VisualMode::Line { ref mut anchor_row } => {
                std::mem::swap(anchor_row, &mut self.selected_row);
            }
            VisualMode::Block {
                ref mut anchor_row,
                ref mut anchor_col,
            } => {
                std::mem::swap(anchor_row, &mut self.selected_row);
                std::mem::swap(anchor_col, &mut self.selected_col);
            }
            VisualMode::None => {}
        }
    }

    pub fn is_cell_selected(&self, row: usize, col: usize) -> bool {
        match self.visual_mode {
            VisualMode::None => false,
            VisualMode::Line { anchor_row } => {
                let min_r = anchor_row.min(self.selected_row);
                let max_r = anchor_row.max(self.selected_row);
                row >= min_r && row <= max_r
            }
            VisualMode::Block {
                anchor_row,
                anchor_col,
            } => {
                let min_r = anchor_row.min(self.selected_row);
                let max_r = anchor_row.max(self.selected_row);
                let min_c = anchor_col.min(self.selected_col);
                let max_c = anchor_col.max(self.selected_col);
                row >= min_r && row <= max_r && col >= min_c && col <= max_c
            }
        }
    }

    pub fn is_row_selected(&self, row: usize) -> bool {
        match self.visual_mode {
            VisualMode::None => false,
            VisualMode::Line { anchor_row } | VisualMode::Block { anchor_row, .. } => {
                let min_r = anchor_row.min(self.selected_row);
                let max_r = anchor_row.max(self.selected_row);
                row >= min_r && row <= max_r
            }
        }
    }

    pub fn toggle_sort(&mut self, vertical_schema_cols: &[VerticalColumn]) {
        if self.columns.is_empty() || self.rows.is_empty() {
            return;
        }
        if let Some(col_name) = self.columns.get(self.selected_col)
            && !self.is_column_visible(col_name)
        {
            self.selected_col = self.first_visible_col();
        }
        let col_idx = self.selected_col.min(self.columns.len().saturating_sub(1));
        let col_name = self.columns[col_idx].clone();

        if self.unsorted_rows.is_none() {
            self.unsorted_rows = Some(self.rows.clone());
        }

        let next_sort = match &self.sort {
            Some((cur_col, SortDirection::Desc)) if cur_col == &col_name => {
                Some((col_name.clone(), SortDirection::Asc))
            }
            Some((cur_col, SortDirection::Asc)) if cur_col == &col_name => None,
            _ => Some((col_name.clone(), SortDirection::Desc)),
        };

        self.sort = next_sort;
        self.apply_sort(vertical_schema_cols);
    }

    pub fn apply_sort(&mut self, vertical_schema_cols: &[VerticalColumn]) {
        if let Some((ref col_name, direction)) = self.sort {
            if let Some(col_idx) = self.columns.iter().position(|c| c == col_name) {
                let data_type = vertical_schema_cols
                    .iter()
                    .find(|c| c.name.eq_ignore_ascii_case(col_name))
                    .map(|c| c.data_type.as_str());

                self.rows.sort_by(|row_a, row_b| {
                    let val_a = row_a.get(col_idx).map(|s| s.as_str()).unwrap_or("");
                    let val_b = row_b.get(col_idx).map(|s| s.as_str()).unwrap_or("");
                    let is_null_a =
                        val_a.trim().is_empty() || val_a.trim().eq_ignore_ascii_case("null");
                    let is_null_b =
                        val_b.trim().is_empty() || val_b.trim().eq_ignore_ascii_case("null");

                    if is_null_a && is_null_b {
                        return std::cmp::Ordering::Equal;
                    }
                    if is_null_a {
                        return std::cmp::Ordering::Greater;
                    }
                    if is_null_b {
                        return std::cmp::Ordering::Less;
                    }

                    let ord = compare_non_null_cell_values(val_a.trim(), val_b.trim(), data_type);
                    match direction {
                        SortDirection::Asc => ord,
                        SortDirection::Desc => ord.reverse(),
                    }
                });
            }
        } else if let Some(ref unsorted) = self.unsorted_rows {
            if self.column_filters.is_empty() {
                self.rows = unsorted.clone();
            } else {
                self.rows = unsorted
                    .iter()
                    .filter(|row| {
                        for (filter_col, filter) in &self.column_filters {
                            if let Some(idx) = self.columns.iter().position(|c| c == filter_col) {
                                let val = row.get(idx).map(|s| s.as_str()).unwrap_or("");
                                if !filter.matches(val) {
                                    return false;
                                }
                            }
                        }
                        true
                    })
                    .cloned()
                    .collect();
            }
            self.unsorted_rows = None;
        }
        self.selected_row = 0;
        self.scroll_v.set(0);
    }

    pub fn auto_flatten(&mut self, schema_cols: &[VerticalColumn]) {
        if self.columns.is_empty() || self.rows.is_empty() {
            return;
        }

        let orig_columns = self.columns.clone();
        let mut new_fields = Vec::new();

        for (col_idx, col_name) in orig_columns.iter().enumerate() {
            if col_name.contains('.') {
                continue;
            }

            let data_type = schema_cols
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(col_name))
                .map(|c| c.data_type.as_str())
                .unwrap_or("");

            let sample_values: Vec<String> = self
                .rows
                .iter()
                .filter_map(|r| r.get(col_idx).cloned())
                .take(50)
                .collect();

            if let Some(nested_type) =
                crate::trino::flatten::detect_nested_type(col_name, data_type, &sample_values)
            {
                let paths =
                    crate::trino::flatten::discover_nested_paths(&sample_values, nested_type);
                for path in paths {
                    let field =
                        crate::trino::flatten::FlattenedField::new(col_name, &path, nested_type);
                    if !self.columns.contains(&field.full_name) {
                        new_fields.push(field);
                    }
                }
            }
        }

        if new_fields.is_empty() {
            return;
        }

        for field in &new_fields {
            let parent_idx = self.columns.iter().position(|c| c == &field.parent_col);
            let Some(p_idx) = parent_idx else { continue };

            self.columns.push(field.full_name.clone());
            for row in &mut self.rows {
                let parent_raw = row.get(p_idx).map(|s| s.as_str()).unwrap_or("");
                let extracted = crate::trino::flatten::extract_nested_value(
                    parent_raw,
                    &field.path,
                    field.nested_type,
                );
                row.push(extracted);
            }
            if let Some(ref mut unfilt) = self.unfiltered_rows {
                for row in unfilt {
                    let parent_raw = row.get(p_idx).map(|s| s.as_str()).unwrap_or("");
                    let extracted = crate::trino::flatten::extract_nested_value(
                        parent_raw,
                        &field.path,
                        field.nested_type,
                    );
                    row.push(extracted);
                }
            }
        }

        self.flattened_fields.extend(new_fields);
    }

    pub fn column_expr_map(&self) -> std::collections::HashMap<String, String> {
        self.flattened_fields
            .iter()
            .map(|f| (f.full_name.clone(), f.expr_sql.clone()))
            .collect()
    }

    pub fn extend_rows_with_flattening(&mut self, mut new_rows: Vec<Vec<String>>) {
        if !self.flattened_fields.is_empty() {
            for row in &mut new_rows {
                for field in &self.flattened_fields {
                    let p_idx = self.columns.iter().position(|c| c == &field.parent_col);
                    let val = if let Some(idx) = p_idx {
                        let parent_raw = row.get(idx).map(|s| s.as_str()).unwrap_or("");
                        crate::trino::flatten::extract_nested_value(
                            parent_raw,
                            &field.path,
                            field.nested_type,
                        )
                    } else {
                        String::new()
                    };
                    row.push(val);
                }
            }
        }
        self.rows.extend(new_rows.clone());
        if let Some(ref mut unfilt) = self.unfiltered_rows {
            unfilt.extend(new_rows.clone());
        }
        if let Some(ref mut unsorted) = self.unsorted_rows {
            unsorted.extend(new_rows);
        }
    }
}

// `ActionState` (which embeds the optional `ResultsState` with query text/rows) is
// substantially larger than the other variants. `Screen` is only ever held as a single
// top-level app field (never collected into large vectors or hot loops), so boxing the
// large variant would add pattern-matching overhead across handler.rs/mod.rs for no
// measurable benefit.
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub enum Screen {
    Connect(ConnectState),
    Catalog(CatalogState),
    Schema(SchemaState),
    Table(TableState),
    Actions(ActionState),
    Help,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortDirection {
    Desc,
    Asc,
}

pub fn is_numeric_type(t: &str) -> bool {
    let t = t.to_lowercase();
    t.starts_with("tinyint")
        || t.starts_with("smallint")
        || t.starts_with("integer")
        || t.starts_with("int")
        || t.starts_with("bigint")
        || t.starts_with("real")
        || t.starts_with("float")
        || t.starts_with("double")
        || t.starts_with("decimal")
        || t.starts_with("numeric")
}

pub fn compare_cell_values(a: &str, b: &str, data_type: Option<&str>) -> std::cmp::Ordering {
    let a_trim = a.trim();
    let b_trim = b.trim();
    let is_null_a = a_trim.is_empty() || a_trim.eq_ignore_ascii_case("null");
    let is_null_b = b_trim.is_empty() || b_trim.eq_ignore_ascii_case("null");

    if is_null_a && is_null_b {
        return std::cmp::Ordering::Equal;
    }
    if is_null_a {
        return std::cmp::Ordering::Greater;
    }
    if is_null_b {
        return std::cmp::Ordering::Less;
    }

    compare_non_null_cell_values(a_trim, b_trim, data_type)
}

pub fn compare_non_null_cell_values(
    a: &str,
    b: &str,
    data_type: Option<&str>,
) -> std::cmp::Ordering {
    let is_numeric = data_type.map(is_numeric_type).unwrap_or(false)
        || (a.parse::<f64>().is_ok() && b.parse::<f64>().is_ok());

    if is_numeric && let (Ok(num_a), Ok(num_b)) = (a.parse::<f64>(), b.parse::<f64>()) {
        return num_a
            .partial_cmp(&num_b)
            .unwrap_or(std::cmp::Ordering::Equal);
    }

    if let (Ok(bool_a), Ok(bool_b)) = (a.parse::<bool>(), b.parse::<bool>()) {
        return bool_a.cmp(&bool_b);
    }

    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Normal,
    Search,
    QueryInput,
    FilterModal,
    ColumnModal,
    HelpModal,
    SavedViewsModal,
    SaveViewPrompt,
    AppliedFiltersModal,
    ExportModal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppliedFilterKind {
    Partition,
    Column,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppliedFilterItem {
    pub kind: AppliedFilterKind,
    pub name: String,
    pub display_value: String,
    pub column_filter: Option<ColumnFilter>,
    pub partition_index: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct AppliedFiltersModalState {
    pub items: Vec<AppliedFilterItem>,
    pub selected: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumericOp {
    Lt,
    Lte,
    Gt,
    Gte,
    Eq,
    Neq,
}

impl NumericOp {
    pub const ALL: [NumericOp; 6] = [
        NumericOp::Lt,
        NumericOp::Lte,
        NumericOp::Gt,
        NumericOp::Gte,
        NumericOp::Eq,
        NumericOp::Neq,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            NumericOp::Lt => "<",
            NumericOp::Lte => "<=",
            NumericOp::Gt => ">",
            NumericOp::Gte => ">=",
            NumericOp::Eq => "=",
            NumericOp::Neq => "!=",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            NumericOp::Lt => "Less than (<)",
            NumericOp::Lte => "Less than or equal (<=)",
            NumericOp::Gt => "Greater than (>)",
            NumericOp::Gte => "Greater than or equal (>=)",
            NumericOp::Eq => "Equal (=)",
            NumericOp::Neq => "Not equal (!=)",
        }
    }

    pub fn matches(&self, val: f64, target: f64) -> bool {
        match self {
            NumericOp::Lt => val < target,
            NumericOp::Lte => val <= target,
            NumericOp::Gt => val > target,
            NumericOp::Gte => val >= target,
            NumericOp::Eq => (val - target).abs() < 1e-9 || val == target,
            NumericOp::Neq => (val - target).abs() >= 1e-9 && val != target,
        }
    }

    pub fn from_str_prefix(s: &str) -> Option<(NumericOp, &str)> {
        let s = s.trim_start();
        if let Some(rest) = s.strip_prefix("!=") {
            Some((NumericOp::Neq, rest.trim()))
        } else if let Some(rest) = s.strip_prefix("<>") {
            Some((NumericOp::Neq, rest.trim()))
        } else if let Some(rest) = s.strip_prefix("<=") {
            Some((NumericOp::Lte, rest.trim()))
        } else if let Some(rest) = s.strip_prefix(">=") {
            Some((NumericOp::Gte, rest.trim()))
        } else if let Some(rest) = s.strip_prefix("<") {
            Some((NumericOp::Lt, rest.trim()))
        } else if let Some(rest) = s.strip_prefix(">") {
            Some((NumericOp::Gt, rest.trim()))
        } else if let Some(rest) = s.strip_prefix("==") {
            Some((NumericOp::Eq, rest.trim()))
        } else if let Some(rest) = s.strip_prefix("=") {
            Some((NumericOp::Eq, rest.trim()))
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NumericFilter {
    pub op: NumericOp,
    pub value: f64,
    pub raw_value: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextOp {
    #[default]
    Contains,
    NotContains,
    Equals,
    NotEquals,
}

impl TextOp {
    pub const ALL: [TextOp; 4] = [
        TextOp::Contains,
        TextOp::NotContains,
        TextOp::Equals,
        TextOp::NotEquals,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            TextOp::Contains => "~",
            TextOp::NotContains => "!~",
            TextOp::Equals => "=",
            TextOp::NotEquals => "!=",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            TextOp::Contains => "Contains (LIKE)",
            TextOp::NotContains => "Does not contain (NOT LIKE)",
            TextOp::Equals => "Equals (=)",
            TextOp::NotEquals => "Not equal (!=)",
        }
    }

    pub fn matches(&self, cell_value: &str, target: &str) -> bool {
        let cell_lower = cell_value.to_lowercase();
        let target_lower = target.to_lowercase();
        match self {
            TextOp::Contains => cell_lower.contains(&target_lower),
            TextOp::NotContains => !cell_lower.contains(&target_lower),
            TextOp::Equals => cell_value.trim() == target.trim(),
            TextOp::NotEquals => cell_value.trim() != target.trim(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextFilter {
    pub op: TextOp,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ColumnFilter {
    Values(HashSet<String>),
    Numeric(NumericFilter),
    Text(TextFilter),
}

impl From<HashSet<String>> for ColumnFilter {
    fn from(s: HashSet<String>) -> Self {
        ColumnFilter::Values(s)
    }
}

impl ColumnFilter {
    pub fn matches(&self, cell_value: &str) -> bool {
        match self {
            ColumnFilter::Values(selected) => selected.contains(cell_value),
            ColumnFilter::Numeric(num) => {
                let s = cell_value.trim();
                if s.is_empty() || s.eq_ignore_ascii_case("null") {
                    return false;
                }
                if let Ok(v) = s.parse::<f64>() {
                    num.op.matches(v, num.value)
                } else {
                    false
                }
            }
            ColumnFilter::Text(tf) => tf.op.matches(cell_value, &tf.value),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterMode {
    Values,
    Numeric,
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumericFocus {
    Operator,
    Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FilterModalState {
    pub column_index: usize,
    pub column_name: String,
    pub is_numeric_col: bool,
    pub mode: FilterMode,
    pub values: Vec<String>,
    pub selected_values: HashSet<String>,
    pub cursor: usize,
    pub scroll: usize,
    /// List rows the renderer showed last time (what the keys scroll by).
    pub visible_rows: Cell<usize>,
    pub search_query: String,
    pub is_searching: bool,
    pub numeric_op: NumericOp,
    pub numeric_input: String,
    pub numeric_focus: NumericFocus,
    pub numeric_error: Option<String>,
    pub last_op_char: Option<char>,
    pub text_op: TextOp,
    pub text_input: String,
    /// The full value list is still being fetched from Trino.
    pub loading: bool,
    /// Shown beside the title: the list was cut off, or the fetch failed.
    pub note: Option<String>,
    /// The grid is a paginated table/partition view: when the value list was
    /// cut off, Enter in the search box searches the table/partition in Trino.
    /// Non-paginated or custom-SQL grids search only loaded rows.
    pub search_table: bool,
}

impl FilterModalState {
    pub fn filtered_indices(&self) -> Vec<usize> {
        if self.search_query.is_empty() {
            (0..self.values.len()).collect()
        } else if self.is_numeric_col
            && let Some((op, target_str)) = NumericOp::from_str_prefix(&self.search_query)
            && let Ok(target) = target_str.parse::<f64>()
        {
            self.values
                .iter()
                .enumerate()
                .filter(|(_, v)| {
                    v.trim()
                        .parse::<f64>()
                        .map(|num| op.matches(num, target))
                        .unwrap_or(false)
                })
                .map(|(i, _)| i)
                .collect()
        } else {
            let q = self.search_query.to_lowercase();
            self.values
                .iter()
                .enumerate()
                .filter(|(_, v)| v.to_lowercase().contains(&q))
                .map(|(i, _)| i)
                .collect()
        }
    }

    pub fn parse_numeric_filter(&self) -> Result<Option<(NumericOp, f64, String)>, String> {
        let trimmed = self.numeric_input.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if let Some((op, rest)) = NumericOp::from_str_prefix(trimmed) {
            let rest_trimmed = rest.trim();
            if rest_trimmed.is_empty() {
                return Err("Enter a number after operator (e.g. >= 50)".to_string());
            }
            match rest_trimmed.parse::<f64>() {
                Ok(val) => Ok(Some((op, val, rest_trimmed.to_string()))),
                Err(_) => Err(format!("Invalid number: '{rest_trimmed}'")),
            }
        } else {
            match trimmed.parse::<f64>() {
                Ok(val) => Ok(Some((self.numeric_op, val, trimmed.to_string()))),
                Err(_) => Err(format!("Invalid number: '{trimmed}'")),
            }
        }
    }

    pub fn numeric_matching_count(&self) -> Option<(usize, usize)> {
        if let Ok(Some((op, target, _))) = self.parse_numeric_filter() {
            let mut matching = 0;
            let mut total = 0;
            for v in &self.values {
                let s = v.trim();
                if !s.is_empty()
                    && !s.eq_ignore_ascii_case("null")
                    && let Ok(num) = s.parse::<f64>()
                {
                    total += 1;
                    if op.matches(num, target) {
                        matching += 1;
                    }
                }
            }
            Some((matching, total))
        } else {
            None
        }
    }

    pub fn parse_text_filter(&self) -> Option<(TextOp, String)> {
        let trimmed = self.text_input.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some((self.text_op, trimmed.to_string()))
        }
    }

    pub fn text_matching_count(&self) -> Option<(usize, usize)> {
        let (op, target) = self.parse_text_filter()?;
        let total = self.values.len();
        let matching = self
            .values
            .iter()
            .filter(|v| op.matches(v, &target))
            .count();
        Some((matching, total))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnModalState {
    pub columns: Vec<String>,
    pub selected_columns: HashSet<String>,
    pub cursor: usize,
    pub scroll: usize,
    /// List rows the renderer showed last time (what the keys scroll by).
    pub visible_rows: Cell<usize>,
    pub search_query: String,
    pub is_searching: bool,
    pub tree_nodes: Vec<crate::trino::flatten::ColumnTreeNode>,
}

impl ColumnModalState {
    pub fn filtered_indices(&self) -> Vec<usize> {
        if self.tree_nodes.is_empty() {
            if self.search_query.is_empty() {
                (0..self.columns.len()).collect()
            } else {
                let q = self.search_query.to_lowercase();
                self.columns
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.to_lowercase().contains(&q))
                    .map(|(i, _)| i)
                    .collect()
            }
        } else if self.search_query.is_empty() {
            (0..self.tree_nodes.len()).collect()
        } else {
            let q = self.search_query.to_lowercase();
            self.tree_nodes
                .iter()
                .enumerate()
                .filter(|(_, node)| {
                    node.name.to_lowercase().contains(&q) || node.label.to_lowercase().contains(&q)
                })
                .map(|(i, _)| i)
                .collect()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HelpModalState {
    pub search_query: String,
    pub is_searching: bool,
    pub scroll: usize,
}

/// Which vim-style visual key started a keyboard selection in a list view.
/// List rows are single-column, so all three select a contiguous row range;
/// the kind only drives the `-- VISUAL ... --` indicator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineSelectKind {
    Line,
    Char,
    Block,
}

impl LineSelectKind {
    pub fn label(self) -> &'static str {
        match self {
            LineSelectKind::Line => "VISUAL LINE",
            LineSelectKind::Char => "VISUAL",
            LineSelectKind::Block => "VISUAL BLOCK",
        }
    }
}

/// Keyboard row-range selection for cursor-based list views (catalog /
/// schema / table lists and the partition drill-down). The selection spans
/// `anchor..=cursor`, where the cursor is the view's own selected index
/// (so it keeps following `j`/`k`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineSelection {
    pub anchor: usize,
    pub kind: LineSelectKind,
    /// Fingerprint of the view (screen, drill-down path, search filter, row
    /// count) the selection was made in. Async results or a changed filter
    /// can replace the list under an index-based anchor; a selection whose
    /// scope no longer matches is discarded instead of highlighting the
    /// wrong rows.
    pub scope: u64,
}

impl LineSelection {
    pub fn range(self, cursor: usize) -> (usize, usize) {
        (self.anchor.min(cursor), self.anchor.max(cursor))
    }

    pub fn contains(self, cursor: usize, idx: usize) -> bool {
        let (lo, hi) = self.range(cursor);
        idx >= lo && idx <= hi
    }
}

/// Snapshot of whatever view "copy / export entire view" acts on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewExport {
    /// Human-readable name shown in the modal title.
    pub title: String,
    /// Base for the exported file name (sanitized, without extension).
    pub file_stem: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// Extra caveat shown in the modal (e.g. only loaded rows are included).
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExportModalState {
    pub view: ViewExport,
    /// 0 = copy to clipboard, 1 = export to CSV file.
    pub selected: usize,
    pub size_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Success,
    Error,
}

/// A self-describing status message (unlike `copied_toast`, which is always
/// rendered as `Copied: "..."`), used for copy/export results and failures.
#[derive(Clone, Debug)]
pub struct NoticeToast {
    pub text: String,
    pub kind: NoticeKind,
    pub at: std::time::Instant,
}

impl NoticeToast {
    /// Errors stay up longer than successes so they can actually be read.
    pub fn ttl(&self) -> std::time::Duration {
        match self.kind {
            NoticeKind::Success => std::time::Duration::from_secs(4),
            NoticeKind::Error => std::time::Duration::from_secs(7),
        }
    }

    pub fn is_active(&self) -> bool {
        self.at.elapsed() < self.ttl()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SaveViewPromptState {
    pub name_input: String,
    pub view: crate::saved_views::SavedView,
}

/// Which step a saved-view restore is waiting on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreStage {
    Schemas,
    Tables,
    Metadata,
    Results,
}

/// A saved view being rebuilt step by step (lists → table → partitions →
/// results) as the async results arrive. See `tui::handler::restore`.
#[derive(Clone, Debug)]
pub struct RestorePlan {
    pub view: crate::saved_views::SavedView,
    pub stage: RestoreStage,
    /// Things that could not be restored exactly, reported when done.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedViewsModalState {
    pub views: Vec<crate::saved_views::SavedView>,
    pub selected: usize,
    pub scroll: usize,
    pub selected_ids: std::collections::HashSet<String>,
    pub pending_delete_ids: Vec<String>,
    /// Trino URL of the current connection, to flag views saved elsewhere.
    pub current_url: String,
}

impl SavedViewsModalState {
    pub fn new() -> Self {
        let views = crate::saved_views::load_saved_views().unwrap_or_default();
        Self {
            views,
            selected: 0,
            scroll: 0,
            selected_ids: std::collections::HashSet::new(),
            pending_delete_ids: Vec::new(),
            current_url: String::new(),
        }
    }
}

/// Serialized by name (`table_view`, `table_ddl`, …) so saved views do not
/// depend on the menu order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Every row of the table as one flat, scrollable result — no partition
    /// drill-down. Saved views written before this existed called it `sample`.
    #[serde(alias = "sample")]
    AllTableView,
    TableView,
    #[serde(rename = "table_ddl")]
    TableDDL,
    Schema,
    ShowStats,
    Partitions,
}

pub const ACTIONS: &[(char, &str, Action)] = &[
    ('a', "All Table View", Action::AllTableView),
    ('v', "Table View Mode", Action::TableView),
    ('c', "Table DDL", Action::TableDDL),
    ('e', "Schema", Action::Schema),
    ('t', "Show Stats", Action::ShowStats),
    ('p', "Partitions", Action::Partitions),
];

impl Action {
    /// Position of this action in the menu (`ACTIONS`).
    pub fn index(self) -> usize {
        ACTIONS.iter().position(|(_, _, a)| *a == self).unwrap_or(0)
    }

    pub fn label(self) -> &'static str {
        ACTIONS[self.index()].1
    }

    /// Whether the action reads catalog metadata rather than table rows.
    /// Its queries bypass the query cache.
    pub fn is_metadata(self) -> bool {
        matches!(
            self,
            Action::Schema | Action::ShowStats | Action::Partitions
        )
    }

    pub fn build_query(&self, catalog: &str, schema: &str, table: &str) -> String {
        match self {
            Action::AllTableView | Action::TableView => {
                crate::trino::queries::page_query(catalog, schema, table, 0, 100)
            }
            Action::TableDDL => crate::trino::queries::show_create(catalog, schema, table),
            Action::Schema => crate::trino::queries::describe(catalog, schema, table),
            Action::ShowStats => crate::trino::queries::show_stats(catalog, schema, table),
            Action::Partitions => crate::trino::queries::show_create(catalog, schema, table),
        }
    }
}

pub struct App {
    pub screen: Screen,
    /// Previous screen saved while `Screen::Help` overlay is open, restored on close.
    pub prev_screen: Option<Box<Screen>>,
    /// Screens pushed before jumping straight from Phase 1 Search into `Screen::Actions`,
    /// popped by `go_back` so `Esc`/`Backspace`/`h` returns to the originating browser screen.
    pub navigation_stack: Vec<Screen>,
    pub mode: Mode,
    pub should_quit: bool,
    pub number_buffer: String,
    pub search_query: String,
    /// Pane the current `search_query` was typed in; see `sync_search_scope`.
    pub search_pane: Option<String>,
    /// True after `Ctrl+A` / `Super+A` in `Mode::Search` until edited or cleared.
    pub search_all_selected: bool,
    pub loading: bool,
    pub trino_client: Option<TrinoClient>,
    pub config: ConnectionConfig,
    pub catalogs: Vec<String>,
    pub schemas: HashMap<String, Vec<String>>,
    pub tables: HashMap<(String, String), Vec<String>>,
    pub frame_count: u64,
    pub query_logs: Vec<QueryLogEntry>,
    pub active_panel: ActivePanel,
    pub partition_tree_lines: Vec<String>,
    pub partition_scroll: usize,
    /// Characters the Partitions tree is scrolled to the left, for lines wider
    /// than the pane (long storage locations). The renderer records the
    /// largest useful value in `partition_max_h`.
    pub partition_scroll_h: usize,
    pub partition_max_h: Cell<usize>,
    pub vertical_schema_cols: Vec<VerticalColumn>,
    pub schema_scroll: usize,
    pub auto_connect: bool,
    pub main_panel_pct: u16,
    pub actions_panel_pct: u16,
    pub control_panel_split_pct: u16,
    /// Extra rows added to (or subtracted from) the query bar height, clamped to `-2..=12`.
    pub query_bar_extra_rows: i16,
    /// Height of the bottom panel (query inspector + 1-row footer), default 7.
    pub bottom_panel_height: u16,
    pub is_dragging_resizer: bool,
    pub is_dragging_bottom_resizer: bool,
    pub is_dragging_query_select: bool,
    pub is_dragging_h_scrollbar: bool,
    /// First visible line of the Executed Queries pane (0 = newest at top).
    pub query_inspector_scroll: usize,
    /// Where the pane was last drawn (set by the renderer, read by the
    /// mouse wheel hit-test and scroll clamping).
    pub inspector_rect: Cell<ratatui::layout::Rect>,
    /// The bottom help bar. Where it was last drawn, how far it is scrolled
    /// sideways, how far it can scroll (all set by the renderer), and whether
    /// it holds keyboard focus: while it does, it alone takes the scroll
    /// keys, so the active pane never moves at the same time.
    pub footer_rect: Cell<ratatui::layout::Rect>,
    pub footer_scroll: Cell<usize>,
    pub footer_max_scroll: Cell<usize>,
    /// Identifies the hint the scroll offset belongs to, so a new hint
    /// starts from its beginning.
    pub footer_hint_key: Cell<usize>,
    pub footer_focused: bool,
    pub mouse_selection_anchor: Option<(u16, u16)>,
    pub mouse_selection_current: Option<(u16, u16)>,
    pub is_selecting_text: bool,
    /// A finished mouse selection (already copied) that stays highlighted
    /// until the next click, scroll, key press or Esc.
    pub mouse_selection_committed: bool,
    pub copied_toast: Option<(String, std::time::Instant)>,
    pub notice_toast: Option<NoticeToast>,
    /// Keyboard row-range selection in list views; see [`LineSelection`].
    pub line_selection: Option<LineSelection>,
    pub export_modal: Option<ExportModalState>,
    /// Last fully rendered frame. Lets text selection fall back to "what is
    /// on screen" for any view that has no dedicated extractor.
    pub last_frame: ratatui::buffer::Buffer,
    pub filter_modal: Option<FilterModalState>,
    pub column_modal: Option<ColumnModalState>,
    pub help_modal: Option<HelpModalState>,
    pub help_scroll: usize,
    pub saved_views_modal: Option<SavedViewsModalState>,
    pub save_view_prompt: Option<SaveViewPromptState>,
    pub restore: Option<RestorePlan>,
    pub applied_filters_modal: Option<AppliedFiltersModalState>,
    pub last_selected_catalog: usize,
    pub last_selected_schema: HashMap<String, usize>,
    pub last_selected_table: HashMap<(String, String), usize>,
    pub last_selected_action: HashMap<(String, String, String), usize>,
    pub cached_action_states: HashMap<(String, String, String), ActionState>,
    /// Columns per `(catalog, schema, table)` discovered to fail with Trino's
    /// Parquet schema-drift error, normalized to lowercase for matching.
    pub broken_parquet_columns: HashMap<(String, String, String), HashSet<String>>,
    /// Abort handle for the currently in-flight `ExecuteQuery` task.
    pub active_query_abort: Option<tokio::task::AbortHandle>,
    /// Abort handle for the currently in-flight `FetchNextPage` task.
    pub active_next_page_abort: Option<tokio::task::AbortHandle>,
    /// Abort handle for the currently in-flight `spawn_partition_count_task`.
    pub active_partition_count_abort: Option<tokio::task::AbortHandle>,
    /// Query log ID of the latest dispatched `ExecuteQuery`, used to drop stale responses.
    pub active_query_log_id: Option<usize>,
    /// Query log ID of the latest dispatched `FetchNextPage`, used to drop stale responses.
    pub active_next_page_log_id: Option<usize>,
    /// Query log ID of the latest dispatched `spawn_partition_count_task`, used to drop stale responses.
    pub active_partition_count_log_id: Option<usize>,
    /// Any async query result with `log_id < min_valid_log_id` was superseded by
    /// `abort_active_queries` and must be ignored.
    pub min_valid_log_id: usize,
}

impl App {
    /// Adjusts `query_bar_extra_rows` by `delta`, clamping to `-2..=12`.
    pub fn adjust_query_bar_rows(&mut self, delta: i16) {
        self.query_bar_extra_rows = self
            .query_bar_extra_rows
            .saturating_add(delta)
            .clamp(-2, 12);
    }

    /// Sets `query_bar_extra_rows`, clamping to `-2..=12`.
    pub fn set_query_bar_extra_rows(&mut self, rows: i16) {
        self.query_bar_extra_rows = rows.clamp(-2, 12);
    }

    /// Returns the bottom panel height (inspector + 1-row footer) clamped to a
    /// sensible range for the given terminal height.
    pub fn bottom_panel_height_clamped(&self, term_height: u16) -> u16 {
        let max_h = (term_height / 2).max(4);
        self.bottom_panel_height.clamp(4, max_h)
    }

    pub fn new(config: ConnectionConfig, auto_connect: bool) -> Self {
        Self {
            screen: Screen::Connect(ConnectState {
                url: config.url.clone(),
                user: config.user.clone(),
                password: config.password.clone(),
                focused: 0,
                loading: false,
                error: None,
            }),
            prev_screen: None,
            navigation_stack: Vec::new(),
            mode: Mode::Normal,
            should_quit: false,
            number_buffer: String::new(),
            search_query: String::new(),
            search_pane: None,
            search_all_selected: false,
            loading: false,
            trino_client: None,
            config,
            catalogs: Vec::new(),
            schemas: HashMap::new(),
            tables: HashMap::new(),
            frame_count: 0,
            query_logs: Vec::new(),
            active_panel: ActivePanel::MainViewer,
            partition_tree_lines: Vec::new(),
            partition_scroll: 0,
            partition_scroll_h: 0,
            partition_max_h: Cell::new(0),
            vertical_schema_cols: Vec::new(),
            schema_scroll: 0,
            auto_connect,
            main_panel_pct: 60,
            actions_panel_pct: 18,
            control_panel_split_pct: 40,
            query_bar_extra_rows: 0,
            bottom_panel_height: 7,
            is_dragging_resizer: false,
            is_dragging_bottom_resizer: false,
            is_dragging_query_select: false,
            is_dragging_h_scrollbar: false,
            query_inspector_scroll: 0,
            inspector_rect: Cell::new(ratatui::layout::Rect::default()),
            footer_rect: Cell::new(ratatui::layout::Rect::default()),
            footer_scroll: Cell::new(0),
            footer_max_scroll: Cell::new(0),
            footer_hint_key: Cell::new(0),
            footer_focused: false,
            mouse_selection_anchor: None,
            mouse_selection_current: None,
            is_selecting_text: false,
            mouse_selection_committed: false,
            copied_toast: None,
            notice_toast: None,
            line_selection: None,
            export_modal: None,
            last_frame: ratatui::buffer::Buffer::default(),
            filter_modal: None,
            column_modal: None,
            help_modal: None,
            help_scroll: 0,
            saved_views_modal: None,
            restore: None,
            save_view_prompt: None,
            applied_filters_modal: None,
            last_selected_catalog: 0,
            last_selected_schema: HashMap::new(),
            last_selected_table: HashMap::new(),
            last_selected_action: HashMap::new(),
            cached_action_states: HashMap::new(),
            broken_parquet_columns: HashMap::new(),
            active_query_abort: None,
            active_next_page_abort: None,
            active_partition_count_abort: None,
            active_query_log_id: None,
            active_next_page_log_id: None,
            active_partition_count_log_id: None,
            min_valid_log_id: 0,
        }
    }

    /// Aborts any in-flight `ExecuteQuery`, `FetchNextPage`, and partition count
    /// background tasks so their `TrinoClient::run` `CancelGuard`s send `DELETE`
    /// to Trino immediately, and advances `min_valid_log_id` so late responses
    /// are ignored.
    pub fn abort_active_queries(&mut self) {
        if let Some(handle) = self.active_query_abort.take() {
            handle.abort();
        }
        self.abort_next_page();
        self.abort_partition_count();
        self.active_query_log_id = None;
        self.min_valid_log_id = self.query_logs.last().map(|e| e.id + 1).unwrap_or(0);
        self.loading = false;
    }

    /// Aborts any in-flight `FetchNextPage` task and clears its expected log ID.
    pub fn abort_next_page(&mut self) {
        if let Some(handle) = self.active_next_page_abort.take() {
            handle.abort();
        }
        self.active_next_page_log_id = None;
    }

    /// Aborts any in-flight `spawn_partition_count_task` and clears its expected log ID.
    pub fn abort_partition_count(&mut self) {
        if let Some(handle) = self.active_partition_count_abort.take() {
            handle.abort();
        }
        self.active_partition_count_log_id = None;
    }

    /// Returns the explicit safe column list for `(catalog, schema, table)`
    /// when Parquet schema-drift columns have been discovered on that table,
    /// or an empty list (meaning `SELECT *`) otherwise.
    pub fn safe_columns_for_table(&self, catalog: &str, schema: &str, table: &str) -> Vec<String> {
        if table.is_empty() {
            return Vec::new();
        }
        let matches_active_table = matches!(
            &self.screen,
            Screen::Actions(a)
                if a.catalog == catalog && a.schema == schema && a.table == table
        );
        if !matches_active_table {
            return Vec::new();
        }
        let key = (catalog.to_string(), schema.to_string(), table.to_string());
        let Some(excluded) = self.broken_parquet_columns.get(&key) else {
            return Vec::new();
        };
        safe_select_columns(&self.vertical_schema_cols, excluded)
    }

    pub fn add_query_log(&mut self, sql: String) -> usize {
        const MAX_QUERY_LOGS: usize = 500;
        let id = self.query_logs.last().map(|e| e.id + 1).unwrap_or(1);
        if self.query_logs.len() >= MAX_QUERY_LOGS {
            self.query_logs.remove(0);
        }
        self.query_logs.push(QueryLogEntry {
            id,
            sql,
            status: QueryStatus::Running,
            duration_ms: None,
            row_count: None,
            error_msg: None,
            cached: false,
        });
        id
    }

    /// Like `add_query_log`, but flags the entry when `cached` (the query is
    /// served from the client's cache, so nothing is sent to Trino).
    pub fn add_query_log_with_cache(&mut self, sql: String, cached: bool) -> usize {
        let id = self.add_query_log(sql);
        if cached && let Some(entry) = self.query_logs.last_mut() {
            entry.cached = true;
        }
        id
    }

    pub fn complete_query_log_success(&mut self, id: usize, duration_ms: u64, row_count: usize) {
        if let Some(entry) = self.query_logs.iter_mut().find(|e| e.id == id) {
            entry.status = QueryStatus::Success;
            entry.duration_ms = Some(duration_ms);
            entry.row_count = Some(row_count);
        }
    }

    pub fn update_query_log_sql(&mut self, id: usize, sql: String) {
        if let Some(entry) = self.query_logs.iter_mut().find(|e| e.id == id) {
            entry.sql = sql;
        }
    }

    pub fn complete_query_log_error(&mut self, id: usize, err: String) {
        if let Some(entry) = self.query_logs.iter_mut().find(|e| e.id == id) {
            entry.status = QueryStatus::Error;
            entry.error_msg = Some(err);
        }
    }

    /// Clears any leftover mouse click/drag highlight. `mouse_selection_anchor`
    /// / `mouse_selection_current` are otherwise only reset by the *next*
    /// mouse click, so without calling this on every keyboard-driven change
    /// of focus (active panel or screen), a row/cell clicked once would keep
    /// rendering as "selected" forever, even after navigating elsewhere.
    pub fn clear_mouse_selection(&mut self) {
        self.mouse_selection_anchor = None;
        self.mouse_selection_current = None;
        self.mouse_selection_committed = false;
        // A keyboard row selection is just as stale once focus or screen changes.
        self.line_selection = None;
    }

    /// True if any kind of selection (mouse drag, list row range, or grid
    /// visual mode) is currently showing. Esc clears these before doing
    /// anything else.
    pub fn has_active_selection(&self) -> bool {
        // Only a drag in progress counts as a mouse selection: a bare click
        // leaves anchors behind that aren't visible, and Esc must not be
        // swallowed deselecting something the user can't see.
        if self.mouse_highlight_active() || self.line_selection.is_some() {
            return true;
        }
        matches!(&self.screen, Screen::Actions(s)
            if s.results.as_ref().is_some_and(|r| r.is_in_visual_mode()))
    }

    /// True while a mouse selection should be painted: during the drag, and
    /// after release until something invalidates it.
    pub fn mouse_highlight_active(&self) -> bool {
        self.is_selecting_text || self.mouse_selection_committed
    }

    /// Identifies the list pane a search applies to. Drilling into or backing
    /// out of a pane yields a different id.
    fn search_pane_id(&self) -> String {
        match &self.screen {
            Screen::Catalog(_) => "catalog".to_string(),
            Screen::Schema(s) => format!("schema:{}", s.catalog),
            Screen::Table(s) => format!("table:{}.{}", s.catalog, s.schema),
            Screen::Help => "help".to_string(),
            _ => "other".to_string(),
        }
    }

    /// Records that the search query belongs to the pane currently shown.
    pub fn bind_search_to_pane(&mut self) {
        self.search_pane = Some(self.search_pane_id());
    }

    /// A search filters only the pane it was typed in: once another pane is
    /// showing (drill-down or back), the query is dropped.
    pub fn sync_search_scope(&mut self) {
        if self.search_query.is_empty() {
            self.search_pane = None;
            self.search_all_selected = false;
            return;
        }
        let here = self.search_pane_id();
        match &self.search_pane {
            Some(pane) if *pane != here => {
                self.search_query.clear();
                self.search_pane = None;
                self.search_all_selected = false;
                self.help_scroll = 0;
            }
            Some(_) => {}
            None => self.search_pane = Some(here),
        }
    }

    /// Vim mode of the query panel (`Insert` when there is no query state yet).
    pub fn query_vim_mode(&self) -> VimMode {
        match &self.screen {
            Screen::Actions(s) => s
                .results
                .as_ref()
                .map(|r| r.query_editor.mode())
                .unwrap_or_default(),
            _ => VimMode::Insert,
        }
    }

    pub fn clear_all_selections(&mut self) {
        self.clear_mouse_selection();
        self.is_selecting_text = false;
        self.mouse_selection_committed = false;
        if let Screen::Actions(s) = &mut self.screen
            && let Some(res) = s.results.as_mut()
        {
            res.exit_visual_mode();
        }
    }

    pub fn set_notice(&mut self, kind: NoticeKind, text: impl Into<String>) {
        self.notice_toast = Some(NoticeToast {
            text: text.into(),
            kind,
            at: std::time::Instant::now(),
        });
    }

    pub fn has_mouse_selection(&self) -> bool {
        self.mouse_selection_anchor.is_some()
            || self.mouse_selection_current.is_some()
            || self.is_selecting_text
    }

    /// Switches the focused pane, clearing any stale mouse-click highlight
    /// left over from the pane being unfocused.
    pub fn set_active_panel(&mut self, panel: ActivePanel) {
        if self.active_panel != panel {
            self.clear_mouse_selection();
        }
        self.active_panel = panel;
    }

    /// Replaces the current screen, clearing any stale mouse-click highlight
    /// left over from the previous screen (e.g. a clicked catalog row must
    /// not still appear "selected" once you've drilled into its schemas).
    pub fn set_screen(&mut self, screen: Screen) {
        self.clear_mouse_selection();
        self.screen = screen;
    }

    pub fn is_area_mouse_selected(&self, area_x: u16, area_w: u16, row_y: u16) -> bool {
        self.is_area_mouse_selected_rect(area_x, area_w, row_y, 1)
    }

    pub fn is_area_mouse_selected_rect(
        &self,
        area_x: u16,
        area_w: u16,
        area_y: u16,
        area_h: u16,
    ) -> bool {
        if !self.mouse_highlight_active() {
            return false;
        }
        if let (Some((a_x, a_y)), Some((c_x, c_y))) =
            (self.mouse_selection_anchor, self.mouse_selection_current)
        {
            if a_x == c_x && a_y == c_y {
                return false;
            }
            let start_y = a_y.min(c_y);
            let end_y = a_y.max(c_y);
            let start_x = a_x.min(c_x);
            let end_x = a_x.max(c_x);

            let y_match = area_y <= end_y && area_y.saturating_add(area_h) > start_y;
            let x_match = area_x <= end_x && area_x.saturating_add(area_w) > start_x;
            y_match && x_match
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConnectionConfig;
    use crate::trino::queries;

    fn sample_config() -> ConnectionConfig {
        ConnectionConfig {
            url: "https://trino.example".to_string(),
            user: "analyst".to_string(),
            password: "secret".to_string(),
            query_cache_limit: crate::config::DEFAULT_QUERY_CACHE_LIMIT,
        }
    }

    #[test]
    fn app_new_initializes_connect_screen_and_defaults() {
        let config = sample_config();
        let app = App::new(config.clone(), true);

        let Screen::Connect(state) = &app.screen else {
            panic!("expected connect screen");
        };
        assert_eq!(state.url, config.url);
        assert_eq!(state.user, config.user);
        assert_eq!(state.password, config.password);
        assert_eq!(state.focused, 0);
        assert!(!state.loading);
        assert!(state.error.is_none());

        assert!(app.prev_screen.is_none());
        assert!(matches!(app.mode, Mode::Normal));
        assert!(!app.should_quit);
        assert!(app.number_buffer.is_empty());
        assert!(app.search_query.is_empty());
        assert!(!app.loading);
        assert!(app.trino_client.is_none());
        assert_eq!(app.config, config);
        assert!(app.catalogs.is_empty());
        assert!(app.schemas.is_empty());
        assert!(app.tables.is_empty());
        assert_eq!(app.frame_count, 0);
        assert!(app.query_logs.is_empty());
        assert_eq!(app.active_panel, ActivePanel::MainViewer);
        assert!(app.partition_tree_lines.is_empty());
        assert_eq!(app.partition_scroll, 0);
        assert!(app.vertical_schema_cols.is_empty());
        assert_eq!(app.schema_scroll, 0);
        assert!(app.auto_connect);
        assert_eq!(app.main_panel_pct, 60);
        assert_eq!(app.control_panel_split_pct, 40);
        assert_eq!(app.query_bar_extra_rows, 0);
        assert!(!app.is_dragging_resizer);
        assert!(!app.is_dragging_query_select);
        assert_eq!(app.query_inspector_scroll, 0);
        assert!(app.mouse_selection_anchor.is_none());
        assert!(app.mouse_selection_current.is_none());
        assert!(!app.is_selecting_text);
        assert!(app.copied_toast.is_none());
    }

    #[test]
    fn query_log_lifecycle_tracks_success_and_error_entries() {
        let mut app = App::new(sample_config(), false);

        let first_id = app.add_query_log("SELECT 1".to_string());
        let second_id = app.add_query_log("SELECT 2".to_string());

        assert_eq!(first_id, 1);
        assert_eq!(second_id, 2);

        app.complete_query_log_success(first_id, 125, 7);
        app.complete_query_log_error(second_id, "boom".to_string());

        assert_eq!(app.query_logs.len(), 2);

        let first = &app.query_logs[0];
        assert_eq!(first.id, 1);
        assert_eq!(first.sql, "SELECT 1");
        assert_eq!(first.status, QueryStatus::Success);
        assert_eq!(first.duration_ms, Some(125));
        assert_eq!(first.row_count, Some(7));
        assert!(first.error_msg.is_none());

        let second = &app.query_logs[1];
        assert_eq!(second.id, 2);
        assert_eq!(second.sql, "SELECT 2");
        assert_eq!(second.status, QueryStatus::Error);
        assert_eq!(second.duration_ms, None);
        assert_eq!(second.row_count, None);
        assert_eq!(second.error_msg.as_deref(), Some("boom"));
    }

    #[test]
    fn query_log_caps_at_maximum_entries() {
        let mut app = App::new(sample_config(), false);
        for i in 0..510 {
            app.add_query_log(format!("SELECT {i}"));
        }
        assert_eq!(app.query_logs.len(), 500);
        assert_eq!(app.query_logs.last().unwrap().sql, "SELECT 509");
    }

    #[test]
    fn action_build_query_matches_queries_module_for_all_variants() {
        let catalog = "iceberg";
        let schema = "sales";
        let table = "orders";
        let cases = vec![
            (
                Action::TableView,
                queries::page_query(catalog, schema, table, 0, 100),
            ),
            (
                Action::TableDDL,
                queries::show_create(catalog, schema, table),
            ),
            (Action::Schema, queries::describe(catalog, schema, table)),
            (
                Action::ShowStats,
                queries::show_stats(catalog, schema, table),
            ),
            (
                Action::AllTableView,
                queries::page_query(catalog, schema, table, 0, 100),
            ),
            (
                Action::Partitions,
                queries::show_create(catalog, schema, table),
            ),
        ];

        for (action, expected) in cases {
            assert_eq!(action.build_query(catalog, schema, table), expected);
        }
    }

    #[test]
    fn format_count_adds_comma_separators() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1,000");
        assert_eq!(format_count(1234567), "1,234,567");
    }

    fn vcol(name: &str, data_type: &str) -> VerticalColumn {
        VerticalColumn {
            index: 0,
            name: name.to_string(),
            data_type: data_type.to_string(),
            is_nullable: "YES".to_string(),
            key_meta: String::new(),
            description: String::new(),
        }
    }

    #[test]
    fn safe_select_columns_returns_empty_when_no_schema_or_exclusions() {
        assert!(safe_select_columns(&[], &HashSet::new()).is_empty());
        let cols = vec![
            vcol("event_type", "varchar"),
            vcol("identifier_values", "map(varchar, varchar)"),
            vcol("nested", "row(a varchar, b bigint)"),
        ];
        assert!(
            safe_select_columns(&cols, &HashSet::new()).is_empty(),
            "healthy map/row columns must stay included via SELECT *"
        );
    }

    #[test]
    fn safe_select_columns_excludes_only_broken_columns() {
        let cols = vec![
            vcol("event_type", "varchar"),
            vcol("identifier_values", "map(varchar, varchar)"),
            vcol("policy_id", "map(varchar, varchar)"),
            vcol("timestamp", "bigint"),
        ];
        let excluded = HashSet::from(["policy_id".to_string()]);
        assert_eq!(
            safe_select_columns(&cols, &excluded),
            vec![
                "event_type".to_string(),
                "identifier_values".to_string(),
                "timestamp".to_string(),
            ]
        );
    }

    #[test]
    fn safe_select_columns_falls_back_to_select_star_when_all_columns_unsafe() {
        let cols = vec![vcol("policy_id", "map(varchar, varchar)")];
        let excluded = HashSet::from(["policy_id".to_string()]);
        assert!(safe_select_columns(&cols, &excluded).is_empty());
    }

    #[test]
    fn test_auto_flatten_and_extend_rows() {
        let schema_cols = vec![
            vcol("id", "bigint"),
            vcol("meta", "json"),
            vcol("tags", "map(varchar, varchar)"),
        ];

        let mut res = ResultsState {
            columns: vec!["id".to_string(), "meta".to_string(), "tags".to_string()],
            rows: vec![
                vec![
                    "1".to_string(),
                    r#"{"user": "alice", "role": "admin"}"#.to_string(),
                    "{env=prod, region=us}".to_string(),
                ],
                vec![
                    "2".to_string(),
                    r#"{"user": "bob", "role": "viewer"}"#.to_string(),
                    "{env=stage, region=eu}".to_string(),
                ],
            ],
            ..Default::default()
        };

        res.auto_flatten(&schema_cols);

        // Columns must now include the flattened nested fields
        assert!(res.columns.contains(&"meta.user".to_string()));
        assert!(res.columns.contains(&"meta.role".to_string()));
        assert!(res.columns.contains(&"tags.env".to_string()));
        assert!(res.columns.contains(&"tags.region".to_string()));

        let user_idx = res.columns.iter().position(|c| c == "meta.user").unwrap();
        let role_idx = res.columns.iter().position(|c| c == "meta.role").unwrap();
        let env_idx = res.columns.iter().position(|c| c == "tags.env").unwrap();

        assert_eq!(res.rows[0][user_idx], "alice");
        assert_eq!(res.rows[0][role_idx], "admin");
        assert_eq!(res.rows[0][env_idx], "prod");

        assert_eq!(res.rows[1][user_idx], "bob");
        assert_eq!(res.rows[1][role_idx], "viewer");
        assert_eq!(res.rows[1][env_idx], "stage");

        // Now test extending with new rows (e.g. infinite scroll page)
        let new_rows = vec![vec![
            "3".to_string(),
            r#"{"user": "charlie", "role": "dev"}"#.to_string(),
            "{env=dev, region=ap}".to_string(),
        ]];
        res.extend_rows_with_flattening(new_rows);

        assert_eq!(res.rows.len(), 3);
        assert_eq!(res.rows[2][user_idx], "charlie");
        assert_eq!(res.rows[2][role_idx], "dev");
        assert_eq!(res.rows[2][env_idx], "dev");
    }

    #[test]
    fn query_bar_extra_rows_clamps_within_bounds() {
        let mut app = App::new(ConnectionConfig::default(), false);
        assert_eq!(app.query_bar_extra_rows, 0);

        app.adjust_query_bar_rows(3);
        assert_eq!(app.query_bar_extra_rows, 3);

        app.adjust_query_bar_rows(100);
        assert_eq!(app.query_bar_extra_rows, 12);

        app.adjust_query_bar_rows(-50);
        assert_eq!(app.query_bar_extra_rows, -2);

        app.set_query_bar_extra_rows(7);
        assert_eq!(app.query_bar_extra_rows, 7);

        app.set_query_bar_extra_rows(-10);
        assert_eq!(app.query_bar_extra_rows, -2);

        app.set_query_bar_extra_rows(99);
        assert_eq!(app.query_bar_extra_rows, 12);
    }
}
