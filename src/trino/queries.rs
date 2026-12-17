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

use std::collections::{HashMap, HashSet};

use crate::app::ColumnFilter;

/// Cap on the number of distinct values fetched per drill-down level, to
/// protect against extremely high-cardinality partition columns.
pub const DRILLDOWN_LEVEL_LIMIT: usize = 200;

/// Trino types of a table's columns and partition expressions, used to write
/// each predicate value as a literal of the right type. Keys are normalised
/// (`"Account_ID"` and `account_id` are the same column).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColumnTypes(HashMap<String, String>);

impl ColumnTypes {
    /// Records `column`'s type, replacing a previous one.
    pub fn insert(&mut self, column: &str, ty: &str) {
        let ty = ty.trim();
        if !ty.is_empty() {
            self.0.insert(column_key(column), ty.to_ascii_lowercase());
        }
    }

    /// Records `column`'s type unless one is already known.
    pub fn insert_if_absent(&mut self, column: &str, ty: &str) {
        if self.get(column).is_none() {
            self.insert(column, ty);
        }
    }

    pub fn get(&self, column: &str) -> Option<&str> {
        self.0.get(&column_key(column)).map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

fn column_key(column: &str) -> String {
    column
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '"')
        .flat_map(char::to_lowercase)
        .collect()
}

/// `value` as a SQL literal for a column of type `ty`.
///
/// Text columns are always quoted — `account_id = '66349'`, never
/// `account_id = 66349` (Trino rejects `varchar = integer`). Numbers stay
/// bare, booleans become keywords, and other types (`date`, `timestamp(3)`,
/// …) are cast from a string, which Trino folds to a constant so partition
/// pruning still applies. Without a known type the value's shape decides.
pub fn sql_literal(value: &str, ty: Option<&str>) -> String {
    let value = value.trim();
    let quoted = || format!("'{}'", value.replace('\'', "''"));
    let Some(ty) = ty else {
        return if value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("false") {
            value.to_lowercase()
        } else if is_numeric_literal(value) {
            value.to_string()
        } else {
            quoted()
        };
    };
    let base = ty.split('(').next().unwrap_or(ty).trim();
    match base {
        "varchar" | "char" => quoted(),
        "tinyint" | "smallint" | "integer" | "int" | "bigint" | "real" | "double" | "decimal" => {
            if is_numeric_literal(value) {
                value.to_string()
            } else {
                quoted()
            }
        }
        "boolean" if value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("false") => {
            value.to_lowercase()
        }
        _ => format!("CAST({} AS {ty})", quoted()),
    }
}

fn q(id: &str) -> String {
    format!("\"{}\"", id.trim().replace('"', "\"\""))
}

pub fn show_catalogs() -> String {
    "SHOW CATALOGS".to_string()
}

pub fn show_schemas(catalog: &str) -> String {
    format!("SHOW SCHEMAS FROM {}", q(catalog))
}

pub fn show_tables(catalog: &str, schema: &str) -> String {
    format!("SHOW TABLES FROM {}.{}", q(catalog), q(schema))
}

pub fn describe(catalog: &str, schema: &str, table: &str) -> String {
    format!("DESCRIBE {}.{}.{}", q(catalog), q(schema), q(table))
}

pub fn show_create(catalog: &str, schema: &str, table: &str) -> String {
    format!(
        "SHOW CREATE TABLE {}.{}.{}",
        q(catalog),
        q(schema),
        q(table)
    )
}

pub fn info_schema_columns(catalog: &str, schema: &str, table: &str) -> String {
    format!(
        "SELECT column_name, data_type, is_nullable, comment \
         FROM {}.information_schema.columns \
         WHERE table_schema = '{}' AND table_name = '{}' \
         ORDER BY ordinal_position",
        q(catalog),
        schema.trim().replace('\'', "''"),
        table.trim().replace('\'', "''"),
    )
}

pub fn show_stats(catalog: &str, schema: &str, table: &str) -> String {
    format!("SHOW STATS FOR {}.{}.{}", q(catalog), q(schema), q(table))
}

pub fn filtered_count(
    catalog: &str,
    schema: &str,
    table: &str,
    filters: &[(String, String)],
    types: &ColumnTypes,
) -> String {
    let where_clause = build_where_clause(filters, types)
        .map(|c| format!(" WHERE {c}"))
        .unwrap_or_default();
    format!(
        "SELECT COUNT(*) AS total_records FROM {}.{}.{}{where_clause}",
        q(catalog),
        q(schema),
        q(table)
    )
}

pub fn count(catalog: &str, schema: &str, table: &str) -> String {
    filtered_count(catalog, schema, table, &[], &ColumnTypes::default())
}

pub fn page_query(catalog: &str, schema: &str, table: &str, offset: usize, limit: usize) -> String {
    format!(
        "SELECT * FROM {}.{}.{} OFFSET {offset} LIMIT {limit}",
        q(catalog),
        q(schema),
        q(table)
    )
}

fn is_numeric_literal(val: &str) -> bool {
    let s = val.trim();
    if s.is_empty() {
        return false;
    }
    s.parse::<i64>().is_ok() || s.parse::<f64>().is_ok()
}

pub fn is_partition_column(partitioned_by: &[String], col_name: &str) -> bool {
    let col = col_name.trim().to_ascii_lowercase();
    if col.is_empty() {
        return false;
    }
    partitioned_by.iter().any(|p| {
        let p_trimmed = p.trim().to_ascii_lowercase();
        if p_trimmed == col {
            return true;
        }
        if let Some(open) = p_trimmed.find('(')
            && let Some(close) = p_trimmed[open + 1..].rfind(')')
        {
            let inside = &p_trimmed[open + 1..open + 1 + close];
            let first_arg = inside.split(',').next().unwrap_or(inside).trim();
            let clean_arg = first_arg.trim_matches('"').trim_matches('\'').trim();
            if clean_arg == col {
                return true;
            }
        }
        false
    })
}

pub(crate) fn format_predicate(col: &str, val: &str, ty: Option<&str>) -> String {
    let col = col.trim();
    if val.trim().eq_ignore_ascii_case("null") {
        format!("{col} IS NULL")
    } else {
        format!("{col} = {}", sql_literal(val, ty))
    }
}

/// Builds a `WHERE` clause fragment (without the leading `WHERE`) from an
/// ordered list of `(column, value)` partition predicates, quoting/escaping
/// each value appropriately (e.g. numeric literals for expressions/numbers,
/// quoted string literals for varchars, IS NULL for nulls).
/// Returns `None` when there are no filters.
fn build_where_clause(filters: &[(String, String)], types: &ColumnTypes) -> Option<String> {
    if filters.is_empty() {
        return None;
    }
    Some(
        filters
            .iter()
            .map(|(col, val)| format_predicate(col, val, types.get(col)))
            .collect::<Vec<_>>()
            .join(" AND "),
    )
}

/// `SELECT DISTINCT <column> FROM t [WHERE k1='v1' AND k2='v2'] ORDER BY <column> LIMIT <limit>`
///
/// Used to list the next level of values in a partition hierarchy (the
/// `ls` step of the cd/ls-style drill-down), scoped by the partition
/// predicates already fixed by the levels above it so Trino can prune
/// partitions instead of scanning the whole table.
pub fn distinct_partition_values(
    catalog: &str,
    schema: &str,
    table: &str,
    filters: &[(String, String)],
    column: &str,
    limit: usize,
    types: &ColumnTypes,
) -> String {
    let where_clause = build_where_clause(filters, types)
        .map(|c| format!(" WHERE {c}"))
        .unwrap_or_default();
    format!(
        "SELECT DISTINCT {} FROM {}.{}.{}{where_clause} ORDER BY {} DESC LIMIT {limit}",
        column.trim(),
        q(catalog),
        q(schema),
        q(table),
        column.trim(),
    )
}

/// Most distinct values the filter modal asks Trino for per column.
pub const COLUMN_VALUES_LIMIT: usize = 1000;

/// `SELECT DISTINCT "<column>" FROM t [WHERE k1='v1' AND k2='v2'] LIMIT <limit>`
///
/// Every value a column holds in the table (or in the partition fixed by
/// `filters`), not just the rows currently loaded — what the filter modal
/// offers. Deliberately unordered: without `ORDER BY` Trino can stop as soon
/// as it has `limit` distinct values instead of scanning the whole table, and
/// the caller sorts what comes back.
pub fn distinct_column_values(
    catalog: &str,
    schema: &str,
    table: &str,
    filters: &[(String, String)],
    column: &str,
    limit: usize,
    types: &ColumnTypes,
) -> String {
    let where_clause = build_where_clause(filters, types)
        .map(|c| format!(" WHERE {c}"))
        .unwrap_or_default();
    format!(
        "SELECT DISTINCT {} FROM {}.{}.{}{where_clause} LIMIT {limit}",
        q(column.trim()),
        q(catalog),
        q(schema),
        q(table),
    )
}

/// `term` as the body of a `LIKE '%…%' ESCAPE '\'` pattern: lower-cased (the
/// search is case-insensitive), `\` `%` `_` escaped so they match literally,
/// and `'` doubled for the SQL string literal.
fn like_pattern_body(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for c in term.to_lowercase().chars() {
        match c {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(c);
            }
            '\'' => out.push_str("''"),
            _ => out.push(c),
        }
    }
    out
}

/// `SELECT DISTINCT "<column>" FROM t WHERE [k1='v1' AND …] lower(CAST("<column>" AS VARCHAR)) LIKE '%term%' ESCAPE '\' LIMIT <limit>`
///
/// The filter modal's search over the whole table (or the partition fixed by
/// `filters`): the distinct values that contain `term`, case-insensitively,
/// whatever the column's type. Used when the modal's list was cut off at
/// `COLUMN_VALUES_LIMIT`, so a value outside it can still be found.
#[allow(clippy::too_many_arguments)]
pub fn search_column_values(
    catalog: &str,
    schema: &str,
    table: &str,
    filters: &[(String, String)],
    column: &str,
    term: &str,
    limit: usize,
    types: &ColumnTypes,
) -> String {
    let col = q(column.trim());
    let mut predicates = Vec::new();
    if let Some(partition) = build_where_clause(filters, types) {
        predicates.push(partition);
    }
    predicates.push(format!(
        "lower(CAST({col} AS VARCHAR)) LIKE '%{}%' ESCAPE '\\'",
        like_pattern_body(term)
    ));
    format!(
        "SELECT DISTINCT {col} FROM {}.{}.{} WHERE {} LIMIT {limit}",
        q(catalog),
        q(schema),
        q(table),
        predicates.join(" AND "),
    )
}

/// `SELECT * FROM t [WHERE k1='v1' AND k2='v2'] OFFSET <offset> LIMIT <limit>`
///
/// The leaf-level query in a partition drill-down: only run once every
/// partition column has been fixed by the levels above it, so Trino never
/// has to plan splits across the whole (potentially huge/broken) partition
/// tree at once.
///
/// `columns` lets the caller select an explicit column list instead of `*`
/// — used to skip columns whose Parquet-encoded type Trino can't safely
/// read (e.g. `map`/`row` columns hitting a schema mismatch), which would
/// otherwise fail the entire query with an "Unsupported ... Parquet
/// column" error. Pass an empty slice to fall back to `SELECT *`.
#[allow(clippy::too_many_arguments)]
pub fn filtered_page_query(
    catalog: &str,
    schema: &str,
    table: &str,
    filters: &[(String, String)],
    offset: usize,
    limit: usize,
    columns: &[String],
    types: &ColumnTypes,
) -> String {
    let where_clause = build_where_clause(filters, types)
        .map(|c| format!(" WHERE {c}"))
        .unwrap_or_default();
    let select_list = if columns.is_empty() {
        "*".to_string()
    } else {
        columns
            .iter()
            .map(|c| q(c.trim()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "SELECT {select_list} FROM {}.{}.{}{where_clause} OFFSET {offset} LIMIT {limit}",
        q(catalog),
        q(schema),
        q(table),
    )
}

/// Splits a plain single-table `SELECT <select_list> FROM "<catalog>"."<schema>"."<table>"<tail>`
/// query into `(select_list, target, tail)`. Returns `None` when the query
/// targets another table, a `$partitions` view, a join, etc.
fn parse_plain_table_select<'a>(
    query: &'a str,
    catalog: &str,
    schema: &str,
    table: &str,
) -> Option<(&'a str, String, &'a str)> {
    let t = query.trim();
    let after_select = t
        .get(..6)
        .filter(|kw| kw.eq_ignore_ascii_case("SELECT"))
        .map(|_| &t[6..])?;
    if !after_select.starts_with(char::is_whitespace) {
        return None;
    }
    let select_and_rest = after_select.trim_start();
    let from_pos = find_top_level_keyword(select_and_rest, "FROM")?;
    let select_list = select_and_rest[..from_pos].trim();
    if select_list.is_empty() {
        return None;
    }
    let after_from = select_and_rest.get(from_pos + 4..)?;
    if !after_from.starts_with(char::is_whitespace) {
        return None;
    }
    let target = format!("{}.{}.{}", q(catalog), q(schema), q(table));
    let tail = after_from.trim_start().strip_prefix(target.as_str())?;
    // The table reference must end here; anything glued to it (alias, join,
    // `$partitions`, ...) means this isn't the plain full-table read.
    if !(tail.is_empty() || tail.starts_with(char::is_whitespace) || tail.starts_with(';')) {
        return None;
    }
    if tail.trim_start().starts_with(',')
        || tail
            .split_whitespace()
            .any(|w| w.eq_ignore_ascii_case("JOIN"))
    {
        return None;
    }
    Some((select_list, target, tail))
}

fn find_top_level_keyword(sql: &str, keyword: &str) -> Option<usize> {
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut paren_depth: usize = 0;
    let mut prev_is_boundary = true;

    for (i, ch) in sql.char_indices() {
        if ch == '\'' && !in_double_quote {
            in_single_quote = !in_single_quote;
            prev_is_boundary = false;
            continue;
        }
        if ch == '"' && !in_single_quote {
            in_double_quote = !in_double_quote;
            prev_is_boundary = false;
            continue;
        }
        if in_single_quote || in_double_quote {
            prev_is_boundary = false;
            continue;
        }
        if ch == '(' {
            paren_depth += 1;
            prev_is_boundary = true;
            continue;
        }
        if ch == ')' {
            paren_depth = paren_depth.saturating_sub(1);
            prev_is_boundary = true;
            continue;
        }
        if paren_depth == 0
            && prev_is_boundary
            && let Some(rest) = sql.get(i..)
            && let Some(head) = rest.get(..keyword.len())
            && head.eq_ignore_ascii_case(keyword)
        {
            let after = &rest[keyword.len()..];
            if after.is_empty() || after.starts_with(char::is_whitespace) || after.starts_with('(')
            {
                return Some(i);
            }
        }
        prev_is_boundary = ch.is_whitespace() || ch == ')';
    }
    None
}

fn split_top_level_csv(list: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut paren_depth: usize = 0;
    let mut bracket_depth: usize = 0;
    let mut start = 0;

    for (i, ch) in list.char_indices() {
        if ch == '\'' && !in_double_quote {
            in_single_quote = !in_single_quote;
        } else if ch == '"' && !in_single_quote {
            in_double_quote = !in_double_quote;
        } else if !in_single_quote && !in_double_quote {
            match ch {
                '(' => paren_depth += 1,
                ')' => paren_depth = paren_depth.saturating_sub(1),
                '[' => bracket_depth += 1,
                ']' => bracket_depth = bracket_depth.saturating_sub(1),
                ',' if paren_depth == 0 && bracket_depth == 0 => {
                    items.push(list[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            }
        }
    }
    items.push(list[start..].trim());
    items
}

fn unquote_identifier(expr: &str) -> Option<String> {
    let trimmed = expr.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Some(inner.replace("\"\"", "\""))
    } else if !trimmed.is_empty()
        && !trimmed.contains(char::is_whitespace)
        && !trimmed.contains(['(', ')', '[', ']', '.', '\'', '"'])
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Rewrites a bare `SELECT * FROM <catalog>.<schema>.<table> ...` into an
/// explicit column list (`columns`), keeping whatever follows the table
/// reference (`LIMIT`, `OFFSET`, ...). Used to recover when a column's
/// Parquet encoding disagrees with the catalog (see [`filtered_page_query`]).
///
/// Returns `None` — leave the query alone — when `columns` is empty or the
/// query isn't exactly that shape for this table (a different table, a
/// `$partitions` view, an explicit select list, a join, ...).
pub fn star_to_columns(
    query: &str,
    catalog: &str,
    schema: &str,
    table: &str,
    columns: &[String],
) -> Option<String> {
    if columns.is_empty() {
        return None;
    }
    let (select_list, target, tail) = parse_plain_table_select(query, catalog, schema, table)?;
    if select_list != "*" {
        return None;
    }
    let select_list = columns
        .iter()
        .map(|c| q(c.trim()))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("SELECT {select_list} FROM {target}{tail}"))
}

/// Removes `column_to_omit` from an explicit `SELECT <cols> FROM <catalog>.<schema>.<table> ...`
/// query when retrying after a Parquet schema-drift error on a subsequent column.
/// Returns `None` if `column_to_omit` isn't present as a selected column or if
/// removing it would leave no columns selected.
pub fn omit_select_column(
    query: &str,
    catalog: &str,
    schema: &str,
    table: &str,
    column_to_omit: &str,
) -> Option<String> {
    let (select_list, target, tail) = parse_plain_table_select(query, catalog, schema, table)?;
    if select_list == "*" {
        return None;
    }
    let target_col = column_to_omit.trim();
    let items = split_top_level_csv(select_list);
    let mut removed = false;
    let mut kept = Vec::with_capacity(items.len());
    for item in items {
        if unquote_identifier(item).is_some_and(|id| id.eq_ignore_ascii_case(target_col)) {
            removed = true;
        } else if !item.is_empty() {
            kept.push(item);
        }
    }
    if !removed || kept.is_empty() {
        return None;
    }
    Some(format!("SELECT {} FROM {target}{tail}", kept.join(", ")))
}

pub fn partitions(catalog: &str, schema: &str, table: &str) -> String {
    format!(
        "SELECT * FROM {}.{}.{}",
        q(catalog),
        q(schema),
        q(&format!("{table}$partitions"))
    )
}

pub fn hudi_timeline_bounds(catalog: &str, schema: &str, table: &str) -> String {
    format!(
        "SELECT min(timestamp), max(timestamp) FROM {}.{}.{}",
        q(catalog),
        q(schema),
        q(&format!("{table}$timeline"))
    )
}

/// Calendar `(year, month, day)` used for partition cutoff predicates.
pub type CivilDate = (i32, u32, u32);

/// Extracts `(year, month, day)` from the leading `YYYYMMDD` of a Hudi instant
/// timestamp (e.g. `"20261116041034730"` -> `(2026, 11, 16)`).
pub fn parse_hudi_timeline_date(ts: &str) -> Option<CivilDate> {
    let s = ts.trim();
    if s.len() < 8 || !s.as_bytes()[..8].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let y: i32 = s[0..4].parse().ok()?;
    let m: u32 = s[4..6].parse().ok()?;
    let d: u32 = s[6..8].parse().ok()?;
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some((y, m, d))
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = m as i64;
    let d = d as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> CivilDate {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (mp + if mp < 10 { 3 } else { -9 }) as u32;
    let y = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (y, m, d)
}

pub fn utc_today() -> CivilDate {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    civil_from_days(secs.div_euclid(86_400))
}

pub fn add_days(date: CivilDate, delta: i64) -> CivilDate {
    civil_from_days(days_from_civil(date.0, date.1, date.2) + delta)
}

/// Ordered date cutoffs (`>=` predicates) to try when recovering from a Trino
/// Hudi split-generation failure. Starts as wide as the active timeline
/// allows and narrows toward the latest commit if older active partitions
/// still fail.
pub fn build_cutoff_candidates(bounds: Option<(CivilDate, CivilDate)>) -> Vec<CivilDate> {
    let mut out = Vec::new();
    let mut push_unique = |d: CivilDate| {
        if !out.contains(&d) {
            out.push(d);
        }
    };
    match bounds {
        Some((min_d, max_d)) => {
            let min_days = days_from_civil(min_d.0, min_d.1, min_d.2);
            let max_days = days_from_civil(max_d.0, max_d.1, max_d.2).max(min_days);
            push_unique(min_d);
            if max_days - min_days > 2 {
                push_unique(civil_from_days(min_days + (max_days - min_days) / 2));
            }
            if max_days - 7 > min_days {
                push_unique(civil_from_days(max_days - 7));
            }
            if max_days - 1 > min_days {
                push_unique(civil_from_days(max_days - 1));
            }
            push_unique(civil_from_days(max_days));
        }
        None => {
            let today = utc_today();
            for delta in [-30, -7, -1, 0] {
                push_unique(add_days(today, delta));
            }
        }
    }
    out
}

pub fn is_month_partition_column(col: &str) -> bool {
    let lower = col.trim().to_ascii_lowercase();
    lower == "month" || lower == "ym" || lower.ends_with("_month")
}

/// Returns the first plain partition column suitable for a date/month range
/// cutoff (`col >= ...`), if the table has one.
pub fn find_date_partition_column<'a>(
    partitioned_by: &'a [String],
    types: &ColumnTypes,
) -> Option<&'a str> {
    for col in partitioned_by {
        let trimmed = col.trim();
        if trimmed.is_empty() || trimmed.contains('(') {
            continue;
        }
        let ty = types.get(trimmed);
        let base = ty.map(|t| t.split('(').next().unwrap_or(t).trim());
        if matches!(
            base,
            Some("date") | Some("timestamp") | Some("timestamp with time zone")
        ) {
            return Some(trimmed);
        }
        let lower = trimmed.to_ascii_lowercase();
        let name_is_date = matches!(
            lower.as_str(),
            "date" | "dt" | "day" | "ds" | "month" | "ym"
        ) || lower.ends_with("_date")
            || lower.ends_with("_day")
            || lower.ends_with("_dt")
            || lower.ends_with("_month");
        if name_is_date
            && base.is_none_or(|b| {
                matches!(
                    b,
                    "varchar"
                        | "char"
                        | "string"
                        | "date"
                        | "timestamp"
                        | "timestamp with time zone"
                        | "integer"
                        | "int"
                        | "bigint"
                )
            })
        {
            return Some(trimmed);
        }
    }
    None
}

/// Formats `col >= <cutoff>` using the column's Trino type and granularity.
pub fn format_partition_cutoff_predicate(
    col: &str,
    ty: Option<&str>,
    (y, m, d): CivilDate,
) -> String {
    let col_trimmed = col.trim();
    let col_ref = q(col_trimmed);
    let ty_trimmed = ty.map(str::trim).filter(|t| !t.is_empty());
    let base = ty_trimmed.map(|t| t.split('(').next().unwrap_or(t).trim());
    let is_month = is_month_partition_column(col_trimmed);

    match base {
        Some("date") => format!("{col_ref} >= DATE '{y:04}-{m:02}-{d:02}'"),
        Some("timestamp") | Some("timestamp with time zone") => {
            let full_ty = ty_trimmed.unwrap_or("timestamp");
            format!("{col_ref} >= CAST('{y:04}-{m:02}-{d:02} 00:00:00' AS {full_ty})")
        }
        Some("integer") | Some("int") | Some("bigint") => {
            if is_month {
                format!("{col_ref} >= {y:04}{m:02}")
            } else {
                format!("{col_ref} >= {y:04}{m:02}{d:02}")
            }
        }
        _ => {
            if is_month {
                format!("{col_ref} >= '{y:04}-{m:02}'")
            } else {
                format!("{col_ref} >= '{y:04}-{m:02}-{d:02}'")
            }
        }
    }
}

/// True when `sql` is a single-table `SELECT ... FROM <table>` query targeting
/// `(catalog, schema, table)` (not a join, metadata `$timeline`/`$partitions`
/// table, or a different table).
pub fn sql_targets_plain_table(sql: &str, catalog: &str, schema: &str, table: &str) -> bool {
    let clean = sql.trim().trim_end_matches(';').trim();
    let (head, _, _) = split_sql_clauses(clean);
    let trimmed_head = head.trim_start();
    if trimmed_head.len() < 7
        || !trimmed_head[..6].eq_ignore_ascii_case("SELECT")
        || !trimmed_head.as_bytes()[6].is_ascii_whitespace()
    {
        return false;
    }

    let bytes = head.as_bytes();
    let len = bytes.len();
    let mut in_single = false;
    let mut in_double = false;
    let mut depth = 0usize;
    let mut from_pos = None;
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if !in_single && !in_double && b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'\'' && !in_double {
            if in_single && i + 1 < len && bytes[i + 1] == b'\'' {
                i += 2;
                continue;
            }
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            if in_double && i + 1 < len && bytes[i + 1] == b'"' {
                i += 2;
                continue;
            }
            in_double = !in_double;
        } else if !in_single && !in_double {
            if b == b'(' {
                depth += 1;
            } else if b == b')' {
                depth = depth.saturating_sub(1);
            } else if depth == 0
                && i > 0
                && bytes[i - 1].is_ascii_whitespace()
                && head
                    .get(i..i + 4)
                    .is_some_and(|w| w.eq_ignore_ascii_case("FROM"))
                && head
                    .get(i + 4..)
                    .is_some_and(|r| r.starts_with(char::is_whitespace))
            {
                from_pos = Some(i + 4);
                break;
            }
        }
        i += 1;
    }

    let Some(after_from) = from_pos.map(|p| head[p..].trim_start()) else {
        return false;
    };
    if after_from.is_empty() || after_from.starts_with('(') {
        return false;
    }

    // Read the table reference (handles `"cat"."sch"."tbl"` with spaces/dashes).
    let mut in_dq = false;
    let mut end = after_from.len();
    for (idx, ch) in after_from.char_indices() {
        match ch {
            '"' => in_dq = !in_dq,
            ',' | ';' | '(' if !in_dq => {
                end = idx;
                break;
            }
            c if !in_dq && c.is_whitespace() => {
                end = idx;
                break;
            }
            _ => {}
        }
    }
    let table_ref = &after_from[..end];
    let rest = after_from[end..].trim();
    if rest.starts_with(',')
        || rest
            .split_whitespace()
            .any(|w| w.eq_ignore_ascii_case("JOIN"))
    {
        return false;
    }

    let normalized = table_ref.replace(['"', '`'], "").to_ascii_lowercase();
    let full = format!("{catalog}.{schema}.{table}").to_ascii_lowercase();
    let sch_tbl = format!("{schema}.{table}").to_ascii_lowercase();
    let tbl = table.to_ascii_lowercase();
    normalized == full || normalized == sch_tbl || normalized == tbl
}

/// True when `where_clause` references `col` as an identifier outside string
/// literals and line comments.
pub fn where_mentions_column(where_clause: &str, col: &str) -> bool {
    let target = col.trim();
    if target.is_empty() {
        return false;
    }
    let bytes = where_clause.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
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
        if b == b'"' {
            i += 1;
            let mut ident = String::new();
            while i < len {
                if bytes[i] == b'"' {
                    if i + 1 < len && bytes[i + 1] == b'"' {
                        ident.push('"');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                if let Some(ch) = where_clause[i..].chars().next() {
                    ident.push(ch);
                    i += ch.len_utf8();
                } else {
                    break;
                }
            }
            if ident.eq_ignore_ascii_case(target) {
                return true;
            }
            continue;
        }
        if b.is_ascii_alphanumeric() || b == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if where_clause[start..i].eq_ignore_ascii_case(target) {
                return true;
            }
            continue;
        }
        i += 1;
    }
    false
}

/// Adds `predicate` to `sql`'s top-level `WHERE` clause (combining with `AND`
/// if a `WHERE` clause already exists), preserving `GROUP BY`/`ORDER BY`/
/// `OFFSET`/`LIMIT` and any trailing semicolon.
pub fn inject_where_predicate(sql: &str, predicate: &str) -> String {
    let trimmed = sql.trim();
    let has_semi = trimmed.ends_with(';');
    let body = trimmed.trim_end_matches(';').trim_end();
    let (head, existing_where, tail) = split_sql_clauses(body);
    let where_clause = match existing_where {
        Some(orig) if !orig.trim().is_empty() => {
            format!("WHERE ({}) AND ({predicate})", orig.trim())
        }
        _ => format!("WHERE {predicate}"),
    };
    let mut parts = Vec::new();
    if !head.is_empty() {
        parts.push(head);
    }
    parts.push(&where_clause);
    if !tail.is_empty() {
        parts.push(tail);
    }
    let joined = parts.join(" ");
    if has_semi {
        format!("{joined};")
    } else {
        joined
    }
}

pub fn resolve_column_sql_ref(col: &str) -> String {
    let col = col.trim();
    if col.starts_with('"') || col.contains('(') || col.contains('[') {
        col.to_string()
    } else if let Some((parent, child)) = col.split_once('.') {
        let path = child.split('.').collect::<Vec<_>>().join(".");
        format!("json_extract_scalar({}, '$.{}')", q(parent), path)
    } else {
        q(col)
    }
}

pub fn format_column_filter_predicate(col: &str, filter: &ColumnFilter) -> String {
    format_column_filter_predicate_with_overrides(col, filter, None, None)
}

pub fn format_column_filter_predicate_with_overrides(
    col: &str,
    filter: &ColumnFilter,
    expr_overrides: Option<&HashMap<String, String>>,
    ty: Option<&str>,
) -> String {
    let col_ref = if let Some(map) = expr_overrides
        && let Some(expr) = map.get(col)
    {
        expr.clone()
    } else {
        resolve_column_sql_ref(col)
    };

    match filter {
        ColumnFilter::Numeric(num) => {
            format!("{col_ref} {} {}", num.op.as_str(), num.raw_value)
        }
        ColumnFilter::Values(selected_values) => {
            format_column_filter_values_predicate_with_ref(&col_ref, selected_values, ty)
        }
        ColumnFilter::Text(tf) => {
            let trimmed = tf.value.trim();
            match tf.op {
                crate::app::TextOp::Contains => format!(
                    "lower(CAST({col_ref} AS VARCHAR)) LIKE '%{}%' ESCAPE '\\'",
                    like_pattern_body(trimmed)
                ),
                crate::app::TextOp::NotContains => format!(
                    "coalesce(lower(CAST({col_ref} AS VARCHAR)), '') NOT LIKE '%{}%' ESCAPE '\\'",
                    like_pattern_body(trimmed)
                ),
                crate::app::TextOp::Equals => {
                    if trimmed.eq_ignore_ascii_case("null") {
                        format!("{col_ref} IS NULL")
                    } else {
                        format!("{col_ref} = {}", sql_literal(trimmed, ty))
                    }
                }
                crate::app::TextOp::NotEquals => {
                    if trimmed.eq_ignore_ascii_case("null") {
                        format!("{col_ref} IS NOT NULL")
                    } else {
                        format!("{col_ref} <> {}", sql_literal(trimmed, ty))
                    }
                }
            }
        }
    }
}

pub fn format_column_filter_values_predicate(
    col: &str,
    selected_values: &HashSet<String>,
) -> String {
    let col_ref = resolve_column_sql_ref(col);
    format_column_filter_values_predicate_with_ref(&col_ref, selected_values, None)
}

pub fn format_column_filter_values_predicate_with_ref(
    col_ref: &str,
    selected_values: &HashSet<String>,
    ty: Option<&str>,
) -> String {
    if selected_values.is_empty() {
        return "1 = 0".to_string();
    }

    let mut vals: Vec<&String> = selected_values.iter().collect();
    vals.sort();

    let has_null = vals
        .iter()
        .any(|v| v.eq_ignore_ascii_case("null") || v.is_empty());
    let non_nulls: Vec<&&String> = vals
        .iter()
        .filter(|v| !v.eq_ignore_ascii_case("null") && !v.is_empty())
        .collect();

    let non_null_predicate = if non_nulls.is_empty() {
        None
    } else if non_nulls.len() == 1 {
        Some(format!("{col_ref} = {}", sql_literal(non_nulls[0], ty)))
    } else {
        let joined = non_nulls
            .iter()
            .map(|v| sql_literal(v, ty))
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!("{col_ref} IN ({joined})"))
    };

    match (non_null_predicate, has_null) {
        (Some(pred), false) => pred,
        (Some(pred), true) => format!("({pred} OR {col_ref} IS NULL)"),
        (None, true) => format!("{col_ref} IS NULL"),
        (None, false) => "1 = 0".to_string(),
    }
}

pub fn split_sql_clauses(sql: &str) -> (&str, Option<&str>, &str) {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut paren_depth: usize = 0;

    let mut where_pos: Option<usize> = None;
    let mut trailing_pos: Option<usize> = None;

    let trailing_keywords = ["GROUP BY", "HAVING", "ORDER BY", "OFFSET", "LIMIT"];

    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if b == b'\'' && !in_double_quote {
            in_single_quote = !in_single_quote;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single_quote {
            in_double_quote = !in_double_quote;
            i += 1;
            continue;
        }
        if in_single_quote || in_double_quote {
            i += 1;
            continue;
        }
        if b == b'(' {
            paren_depth += 1;
            i += 1;
            continue;
        }
        if b == b')' {
            paren_depth = paren_depth.saturating_sub(1);
            i += 1;
            continue;
        }

        if paren_depth == 0 {
            let at_word_start =
                i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b')';
            if at_word_start {
                let rest = &sql[i..];
                if where_pos.is_none()
                    && rest
                        .get(..5)
                        .is_some_and(|w| w.eq_ignore_ascii_case("WHERE"))
                {
                    let after = &rest[5..];
                    if after.is_empty()
                        || after.as_bytes()[0].is_ascii_whitespace()
                        || after.as_bytes()[0] == b'('
                    {
                        where_pos = Some(i);
                        i += 5;
                        continue;
                    }
                }

                let mut found_trailing = false;
                for kw in &trailing_keywords {
                    if rest
                        .get(..kw.len())
                        .is_some_and(|w| w.eq_ignore_ascii_case(kw))
                    {
                        let after = &rest[kw.len()..];
                        if after.is_empty()
                            || after.as_bytes()[0].is_ascii_whitespace()
                            || after.as_bytes()[0] == b'('
                        {
                            trailing_pos = Some(i);
                            found_trailing = true;
                            break;
                        }
                    }
                }
                if found_trailing {
                    break;
                }
            }
        }
        i += 1;
    }

    match (where_pos, trailing_pos) {
        (Some(w_start), Some(t_start)) => {
            let head = sql[..w_start].trim();
            let where_clause = sql[w_start + 5..t_start].trim();
            let tail = sql[t_start..].trim();
            (head, Some(where_clause), tail)
        }
        (Some(w_start), None) => {
            let head = sql[..w_start].trim();
            let where_clause = sql[w_start + 5..].trim();
            (head, Some(where_clause), "")
        }
        (None, Some(t_start)) => {
            let head = sql[..t_start].trim();
            let tail = sql[t_start..].trim();
            (head, None, tail)
        }
        (None, None) => (sql.trim(), None, ""),
    }
}

pub fn replace_select_columns(
    head: &str,
    visible_columns: &[String],
    all_columns_count: usize,
) -> String {
    replace_select_columns_with_overrides(head, visible_columns, all_columns_count, None)
}

pub fn replace_select_columns_with_overrides(
    head: &str,
    visible_columns: &[String],
    all_columns_count: usize,
    expr_overrides: Option<&HashMap<String, String>>,
) -> String {
    if visible_columns.len() == all_columns_count || visible_columns.is_empty() {
        return head.to_string();
    }

    let upper = head.to_ascii_uppercase();
    if !upper.starts_with("SELECT ") {
        return head.to_string();
    }

    let mut depth: usize = 0;
    let mut from_pos = None;
    let bytes = head.as_bytes();
    let len = bytes.len();

    for i in 6..len {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ if depth == 0 && i + 6 <= len && head[i..i + 6].eq_ignore_ascii_case(" FROM ") => {
                from_pos = Some(i);
                break;
            }
            _ => {}
        }
    }

    let Some(f_pos) = from_pos else {
        return head.to_string();
    };

    let from_and_rest = &head[f_pos..];
    let formatted_cols = visible_columns
        .iter()
        .map(|c| {
            if let Some(map) = expr_overrides
                && let Some(expr) = map.get(c)
            {
                format!("{expr} AS {}", q(c))
            } else if c.starts_with('"') || c.contains('(') || c.contains('[') {
                c.to_string()
            } else if let Some((parent, child)) = c.split_once('.') {
                let path = child.split('.').collect::<Vec<_>>().join(".");
                format!(
                    "json_extract_scalar({}, '$.{}') AS {}",
                    q(parent),
                    path,
                    q(c)
                )
            } else {
                q(c)
            }
        })
        .collect::<Vec<_>>()
        .join(", ");

    format!("SELECT {formatted_cols}{from_and_rest}")
}

pub fn build_query_with_all_filters(
    base_query: &str,
    all_columns: &[String],
    hidden_columns: &HashSet<String>,
    column_filters: &HashMap<String, ColumnFilter>,
    col_distinct_values: &HashMap<String, Vec<String>>,
) -> String {
    build_query_with_all_filters_and_overrides(
        base_query,
        all_columns,
        hidden_columns,
        column_filters,
        col_distinct_values,
        None,
        None,
    )
}

pub fn build_query_with_all_filters_and_overrides(
    base_query: &str,
    all_columns: &[String],
    hidden_columns: &HashSet<String>,
    column_filters: &HashMap<String, ColumnFilter>,
    col_distinct_values: &HashMap<String, Vec<String>>,
    expr_overrides: Option<&HashMap<String, String>>,
    types: Option<&ColumnTypes>,
) -> String {
    let mut predicates = Vec::new();
    let mut cols: Vec<&String> = column_filters.keys().collect();
    cols.sort();

    for col in cols {
        let filter = &column_filters[col];
        match filter {
            ColumnFilter::Values(selected) => {
                if let Some(distinct) = col_distinct_values.get(col)
                    && selected.len() == distinct.len()
                {
                    continue;
                }
                predicates.push(format_column_filter_predicate_with_overrides(
                    col,
                    filter,
                    expr_overrides,
                    types.and_then(|t| t.get(col)),
                ));
            }
            ColumnFilter::Numeric(_) => {
                predicates.push(format_column_filter_predicate_with_overrides(
                    col,
                    filter,
                    expr_overrides,
                    None,
                ));
            }
            ColumnFilter::Text(_) => {
                predicates.push(format_column_filter_predicate_with_overrides(
                    col,
                    filter,
                    expr_overrides,
                    types.and_then(|t| t.get(col)),
                ));
            }
        }
    }

    let (head, existing_where, tail) = split_sql_clauses(base_query);

    let visible_cols: Vec<String> = all_columns
        .iter()
        .filter(|c| !hidden_columns.contains(*c))
        .cloned()
        .collect();
    let updated_head = replace_select_columns_with_overrides(
        head,
        &visible_cols,
        all_columns.len(),
        expr_overrides,
    );

    let where_clause = match (existing_where, predicates.is_empty()) {
        (Some(orig), false) if !orig.trim().is_empty() => {
            let preds = predicates.join(" AND ");
            format!("WHERE ({}) AND ({})", orig.trim(), preds)
        }
        (Some(orig), true) if !orig.trim().is_empty() => {
            format!("WHERE {}", orig.trim())
        }
        (_, false) => {
            let preds = predicates.join(" AND ");
            format!("WHERE {preds}")
        }
        (_, true) => String::new(),
    };

    let mut parts = Vec::new();
    if !updated_head.is_empty() {
        parts.push(updated_head.as_str());
    }
    if !where_clause.is_empty() {
        parts.push(&where_clause);
    }
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts.join(" ")
}

pub fn build_query_with_column_filters(
    base_query: &str,
    column_filters: &HashMap<String, ColumnFilter>,
    col_distinct_values: &HashMap<String, Vec<String>>,
) -> String {
    build_query_with_all_filters(
        base_query,
        &[],
        &HashSet::new(),
        column_filters,
        col_distinct_values,
    )
}

/// True if `tail` is only an optional `OFFSET <n> [ROW[S]]` and an optional
/// `LIMIT <n>` (and a `;`): the paging clauses at the end of a query.
fn is_paging_tail(tail: &str) -> bool {
    let tail = tail.trim().trim_end_matches(';');
    let mut words = tail.split_whitespace().peekable();
    let is_number = |w: &str| !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit());
    if words
        .peek()
        .is_some_and(|w| w.eq_ignore_ascii_case("OFFSET"))
    {
        words.next();
        if !words.next().is_some_and(is_number) {
            return false;
        }
        if words
            .peek()
            .is_some_and(|w| w.eq_ignore_ascii_case("ROW") || w.eq_ignore_ascii_case("ROWS"))
        {
            words.next();
        }
    }
    if words
        .peek()
        .is_some_and(|w| w.eq_ignore_ascii_case("LIMIT"))
    {
        words.next();
        if !words.next().is_some_and(is_number) {
            return false;
        }
    }
    words.next().is_none()
}

/// The page of `sql`'s rows that starts at `offset`: the same query (its
/// `WHERE`, column list, `ORDER BY`, ...) with its trailing `OFFSET`/`LIMIT`
/// replaced by `OFFSET <offset> LIMIT <limit>`.
///
/// What infinite scroll runs for each further page, so the rows it appends
/// match the grid's columns and filters. `OFFSET` / `LIMIT` inside quotes,
/// comments or parentheses are left alone.
pub fn query_page(sql: &str, offset: usize, limit: usize) -> String {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut in_single = false;
    let mut in_double = false;
    let mut depth: usize = 0;
    let mut tail_start = len;

    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if !in_single && !in_double && b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'\'' && !in_double {
            if in_single && i + 1 < len && bytes[i + 1] == b'\'' {
                i += 2;
                continue;
            }
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            if in_double && i + 1 < len && bytes[i + 1] == b'"' {
                i += 2;
                continue;
            }
            in_double = !in_double;
        } else if !in_single && !in_double {
            if b == b'(' {
                depth += 1;
            } else if b == b')' {
                depth = depth.saturating_sub(1);
            } else if depth == 0
                && (i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b')')
                && let Some(word) = sql.get(i..).and_then(|rest| {
                    ["OFFSET", "LIMIT"].into_iter().find(|kw| {
                        rest.len() >= kw.len() && rest[..kw.len()].eq_ignore_ascii_case(kw)
                    })
                })
                && is_paging_tail(&sql[i..])
                && sql[i + word.len()..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace)
            {
                tail_start = i;
                break;
            }
        }
        i += 1;
    }

    let head = sql[..tail_start]
        .trim_end()
        .trim_end_matches(';')
        .trim_end();
    // A `-- comment` on the last line would swallow what follows it.
    let sep = if head.rsplit('\n').next().is_some_and(|l| l.contains("--")) {
        '\n'
    } else {
        ' '
    };
    format!("{head}{sep}OFFSET {offset} LIMIT {limit}")
}

/// Incrementally updates the `LIMIT` clause in a SQL query to `new_limit`.
///
/// Accurately parses top-level SQL, ignoring `LIMIT` inside single-quoted strings,
/// double-quoted identifiers, parentheses (subqueries), and line comments.
/// If a top-level `LIMIT <n>` clause is present, it replaces `<n>` with `new_limit`
/// (preserving case, surrounding spacing, and trailing punctuation like `;`).
/// If no `LIMIT` clause is present, it appends `LIMIT {new_limit}`.
pub fn update_query_limit(sql: &str, new_limit: usize) -> String {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut paren_depth: usize = 0;

    let mut last_limit_num_range: Option<(usize, usize)> = None;

    let mut i = 0;
    while i < len {
        let b = bytes[i];

        // Line comment: -- until end of line
        if !in_single_quote && !in_double_quote && b == b'-' && i + 1 < len && bytes[i + 1] == b'-'
        {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        if b == b'\'' && !in_double_quote {
            if in_single_quote && i + 1 < len && bytes[i + 1] == b'\'' {
                i += 2;
                continue;
            }
            in_single_quote = !in_single_quote;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single_quote {
            if in_double_quote && i + 1 < len && bytes[i + 1] == b'"' {
                i += 2;
                continue;
            }
            in_double_quote = !in_double_quote;
            i += 1;
            continue;
        }
        if in_single_quote || in_double_quote {
            i += 1;
            continue;
        }

        if b == b'(' {
            paren_depth += 1;
            i += 1;
            continue;
        }
        if b == b')' {
            paren_depth = paren_depth.saturating_sub(1);
            i += 1;
            continue;
        }

        if paren_depth == 0 {
            let at_word_start =
                i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b')';
            if at_word_start && i + 5 <= len && sql[i..i + 5].eq_ignore_ascii_case("LIMIT") {
                let after_kw = i + 5;
                if after_kw == len || bytes[after_kw].is_ascii_whitespace() {
                    let mut j = after_kw;
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    let num_start = j;
                    while j < len && bytes[j].is_ascii_digit() {
                        j += 1;
                    }
                    let num_end = j;
                    if num_end > num_start {
                        last_limit_num_range = Some((num_start, num_end));
                        i = num_end;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }

    if let Some((num_start, num_end)) = last_limit_num_range {
        format!("{}{new_limit}{}", &sql[..num_start], &sql[num_end..])
    } else {
        let trimmed_end = sql.trim_end();
        if let Some(stripped) = trimmed_end.strip_suffix(';') {
            format!("{} LIMIT {new_limit};", stripped.trim_end())
        } else {
            format!("{trimmed_end} LIMIT {new_limit}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_page_moves_a_query_to_another_page() {
        let t = "\"cat\".\"sch\".\"t\"";
        // The grid's own shape after filters / hidden columns: kept as is.
        assert_eq!(
            query_page(
                &format!("SELECT \"a\", \"b\" FROM {t} WHERE \"b\" = 'x' OFFSET 0 LIMIT 200"),
                200,
                100
            ),
            format!("SELECT \"a\", \"b\" FROM {t} WHERE \"b\" = 'x' OFFSET 200 LIMIT 100")
        );
        // No paging clause, lowercase clauses, ORDER BY, trailing `;`.
        assert_eq!(
            query_page(&format!("SELECT a FROM {t} ORDER BY a;"), 100, 100),
            format!("SELECT a FROM {t} ORDER BY a OFFSET 100 LIMIT 100")
        );
        assert_eq!(
            query_page(&format!("select a from {t} order by a limit 100"), 100, 100),
            format!("select a from {t} order by a OFFSET 100 LIMIT 100")
        );
        assert_eq!(
            query_page("SELECT a FROM t OFFSET 5 ROWS LIMIT 10;", 20, 10),
            "SELECT a FROM t OFFSET 20 LIMIT 10"
        );
    }

    #[test]
    fn query_page_ignores_limit_and_offset_that_are_not_the_paging_clause() {
        // In a string, a quoted identifier, a subquery and a comment.
        assert_eq!(
            query_page("SELECT a FROM t WHERE b = ' LIMIT 5 ' LIMIT 100", 100, 100),
            "SELECT a FROM t WHERE b = ' LIMIT 5 ' OFFSET 100 LIMIT 100"
        );
        assert_eq!(
            query_page("SELECT \"limit\" FROM t LIMIT 100", 100, 100),
            "SELECT \"limit\" FROM t OFFSET 100 LIMIT 100"
        );
        assert_eq!(
            query_page(
                "SELECT a FROM (SELECT a FROM t LIMIT 50) LIMIT 100",
                100,
                100
            ),
            "SELECT a FROM (SELECT a FROM t LIMIT 50) OFFSET 100 LIMIT 100"
        );
        assert_eq!(
            query_page("SELECT a FROM t -- LIMIT 1\nLIMIT 100", 100, 100),
            "SELECT a FROM t -- LIMIT 1\nOFFSET 100 LIMIT 100"
        );
        // A column that merely starts with the keyword.
        assert_eq!(
            query_page("SELECT a FROM t WHERE limits = 1 LIMIT 100", 100, 100),
            "SELECT a FROM t WHERE limits = 1 OFFSET 100 LIMIT 100"
        );
    }

    #[test]
    fn distinct_column_values_reads_the_whole_table_unless_scoped() {
        let types = ColumnTypes::default();
        assert_eq!(
            distinct_column_values("cat", "sch", "t", &[], "event type", 1001, &types),
            "SELECT DISTINCT \"event type\" FROM \"cat\".\"sch\".\"t\" LIMIT 1001"
        );
        let scoped = distinct_column_values(
            "cat",
            "sch",
            "t",
            &[("date".to_string(), "2026-08-06".to_string())],
            "service",
            1001,
            &types,
        );
        assert_eq!(
            scoped,
            "SELECT DISTINCT \"service\" FROM \"cat\".\"sch\".\"t\" WHERE date = '2026-08-06' LIMIT 1001"
        );
        assert!(!scoped.contains("ORDER BY"), "must stay cheap: {scoped}");
    }

    #[test]
    fn star_to_columns_rewrites_plain_table_reads() {
        let cols = vec!["a".to_string(), "b c".to_string()];
        assert_eq!(
            star_to_columns(
                &page_query("cat", "sch", "t", 0, 20),
                "cat",
                "sch",
                "t",
                &cols
            )
            .as_deref(),
            Some("SELECT \"a\", \"b c\" FROM \"cat\".\"sch\".\"t\" OFFSET 0 LIMIT 20")
        );
        assert_eq!(
            star_to_columns(
                &page_query("cat", "sch", "t", 0, 100),
                "cat",
                "sch",
                "t",
                &cols
            )
            .as_deref(),
            Some("SELECT \"a\", \"b c\" FROM \"cat\".\"sch\".\"t\" OFFSET 0 LIMIT 100")
        );
        assert_eq!(
            star_to_columns(
                "select  *  from \"cat\".\"sch\".\"t\" where a = 1;",
                "cat",
                "sch",
                "t",
                &cols
            )
            .as_deref(),
            Some("SELECT \"a\", \"b c\" FROM \"cat\".\"sch\".\"t\" where a = 1;")
        );
    }

    #[test]
    fn star_to_columns_leaves_other_queries_alone() {
        let cols = vec!["a".to_string()];
        let t = "\"cat\".\"sch\".\"t\"";
        for sql in [
            format!("SELECT a FROM {t}"),
            format!("SELECT * FROM {t}$partitions"),
            "SELECT * FROM \"cat\".\"sch\".\"t$partitions\"".to_string(),
            "SELECT * FROM \"cat\".\"sch\".\"other\"".to_string(),
            format!("SELECT * FROM {t} JOIN {t} x ON true"),
            format!("SELECT * FROM {t}, {t}"),
            "SELECT * FROM 世界".to_string(),
        ] {
            assert_eq!(
                star_to_columns(&sql, "cat", "sch", "t", &cols),
                None,
                "{sql}"
            );
        }
        assert_eq!(
            star_to_columns(&format!("SELECT * FROM {t}"), "cat", "sch", "t", &[]),
            None
        );
    }

    #[test]
    fn omit_select_column_removes_only_matching_column() {
        let t = "\"cat\".\"sch\".\"t\"";
        assert_eq!(
            omit_select_column(
                &format!("SELECT \"a\", \"policy_id\", \"b\" FROM {t} WHERE date = '2026-12-09' OFFSET 0 LIMIT 100"),
                "cat",
                "sch",
                "t",
                "policy_id",
            )
            .as_deref(),
            Some("SELECT \"a\", \"b\" FROM \"cat\".\"sch\".\"t\" WHERE date = '2026-12-09' OFFSET 0 LIMIT 100")
        );
        assert_eq!(
            omit_select_column(
                &format!("SELECT a, Policy_ID, b FROM {t}"),
                "cat",
                "sch",
                "t",
                "policy_id",
            )
            .as_deref(),
            Some("SELECT a, b FROM \"cat\".\"sch\".\"t\"")
        );
        assert_eq!(
            omit_select_column(
                &format!("SELECT \"policy_id\" FROM {t}"),
                "cat",
                "sch",
                "t",
                "policy_id"
            ),
            None
        );
        assert_eq!(
            omit_select_column(
                &format!("SELECT * FROM {t}"),
                "cat",
                "sch",
                "t",
                "policy_id"
            ),
            None
        );
    }

    #[test]
    fn clause_splitting_handles_non_ascii_words() {
        // A word starting at a word boundary whose 5th byte is inside "à"
        // used to panic when compared against "WHERE".
        let sql = "SELECT città, naïve FROM t WHERE città = 'Zürich' ORDER BY naïve LIMIT 5";
        let (head, where_clause, tail) = split_sql_clauses(sql);
        assert_eq!(head, "SELECT città, naïve FROM t");
        assert_eq!(where_clause, Some("città = 'Zürich'"));
        assert_eq!(tail, "ORDER BY naïve LIMIT 5");
        for sql in [
            "SELECT 世界 FROM t",
            "SELECT é FROM t WHERE é > 1",
            "ÀÀÀÀÀÀ",
        ] {
            split_sql_clauses(sql);
        }
    }

    #[test]
    fn varchar_partition_values_that_look_numeric_stay_quoted() {
        // The reported failure: `account_id` is varchar, the value is 66349.
        let mut types = ColumnTypes::default();
        types.insert("date", "varchar");
        types.insert("service", "varchar");
        types.insert("account_id", "varchar");
        let filters = vec![
            ("date".to_string(), "2026-10-13".to_string()),
            ("service".to_string(), "onedrivebiz".to_string()),
            ("account_id".to_string(), "66349".to_string()),
        ];
        assert_eq!(
            filtered_count(
                "datalake",
                "customers-2_customers-2_tenant_10003",
                "events",
                &filters,
                &types
            ),
            "SELECT COUNT(*) AS total_records FROM \"datalake\".\"customers-2_customers-2_tenant_10003\".\"events\" \
             WHERE date = '2026-10-13' AND service = 'onedrivebiz' AND account_id = '66349'"
        );
    }

    #[test]
    fn literals_follow_the_column_type() {
        assert_eq!(sql_literal("66349", Some("varchar")), "'66349'");
        assert_eq!(sql_literal("66349", Some("varchar(32)")), "'66349'");
        assert_eq!(sql_literal("o'neil", Some("char(8)")), "'o''neil'");
        assert_eq!(sql_literal("42", Some("bigint")), "42");
        assert_eq!(sql_literal("4.5", Some("decimal(10,2)")), "4.5");
        assert_eq!(sql_literal("TRUE", Some("boolean")), "true");
        assert_eq!(
            sql_literal("2026-10-13", Some("date")),
            "CAST('2026-10-13' AS date)"
        );
        assert_eq!(
            sql_literal("2026-10-13 01:02:03.000", Some("timestamp(3)")),
            "CAST('2026-10-13 01:02:03.000' AS timestamp(3))"
        );
        // unknown type: the value's shape decides (the old behaviour)
        assert_eq!(sql_literal("42", None), "42");
        assert_eq!(sql_literal("abc", None), "'abc'");
        assert_eq!(format_predicate("x", "NULL", Some("varchar")), "x IS NULL");
    }

    #[test]
    fn column_types_are_matched_loosely() {
        let mut types = ColumnTypes::default();
        types.insert("\"Account_ID\"", "VARCHAR");
        assert_eq!(types.get("account_id"), Some("varchar"));
        types.insert_if_absent("account_id", "bigint");
        assert_eq!(types.get("account_id"), Some("varchar"));
        types.insert("day( ts )", "date");
        assert_eq!(types.get("day(ts)"), Some("date"));
        types.insert("ignored", "  ");
        assert_eq!(types.get("ignored"), None);
    }

    #[test]
    fn column_filters_quote_numeric_looking_text() {
        let mut set = HashSet::new();
        set.insert("10".to_string());
        set.insert("20".to_string());
        let mut types = ColumnTypes::default();
        types.insert("code", "varchar");
        let mut filters = HashMap::new();
        filters.insert("code".to_string(), ColumnFilter::Values(set));
        let sql = build_query_with_all_filters_and_overrides(
            "SELECT * FROM t",
            &[],
            &HashSet::new(),
            &filters,
            &HashMap::new(),
            None,
            Some(&types),
        );
        assert!(sql.contains("\"code\" IN ('10', '20')"), "{sql}");
    }

    #[test]
    fn metadata_queries_quote_identifiers() {
        assert_eq!(show_catalogs(), "SHOW CATALOGS");
        assert_eq!(show_schemas("ice berg"), "SHOW SCHEMAS FROM \"ice berg\"");
        assert_eq!(
            show_tables("ice\"berg", "sales data"),
            "SHOW TABLES FROM \"ice\"\"berg\".\"sales data\""
        );
    }

    #[test]
    fn table_inspection_queries_match_expected_sql() {
        let catalog = "ice\"berg";
        let schema = "sales data";
        let table = "orders\"2024";

        assert_eq!(
            describe(catalog, schema, table),
            "DESCRIBE \"ice\"\"berg\".\"sales data\".\"orders\"\"2024\""
        );
        assert_eq!(
            show_create(catalog, schema, table),
            "SHOW CREATE TABLE \"ice\"\"berg\".\"sales data\".\"orders\"\"2024\""
        );
        assert_eq!(
            show_stats(catalog, schema, table),
            "SHOW STATS FOR \"ice\"\"berg\".\"sales data\".\"orders\"\"2024\""
        );
        assert_eq!(
            count(catalog, schema, table),
            "SELECT COUNT(*) AS total_records FROM \"ice\"\"berg\".\"sales data\".\"orders\"\"2024\""
        );
        let filters = vec![("date".to_string(), "2026-08-06".to_string())];
        assert_eq!(
            filtered_count(
                catalog,
                schema,
                table,
                &filters,
                &crate::trino::queries::ColumnTypes::default()
            ),
            "SELECT COUNT(*) AS total_records FROM \"ice\"\"berg\".\"sales data\".\"orders\"\"2024\" WHERE date = '2026-08-06'"
        );
        assert_eq!(
            page_query(catalog, schema, table, 25, 50),
            "SELECT * FROM \"ice\"\"berg\".\"sales data\".\"orders\"\"2024\" OFFSET 25 LIMIT 50"
        );
        assert_eq!(
            partitions(catalog, schema, table),
            "SELECT * FROM \"ice\"\"berg\".\"sales data\".\"orders\"\"2024$partitions\""
        );
    }

    #[test]
    fn search_column_values_matches_any_type_case_insensitively() {
        assert_eq!(
            search_column_values(
                "hive",
                "default",
                "events",
                &[],
                "target_id",
                "AbC",
                1001,
                &ColumnTypes::default(),
            ),
            "SELECT DISTINCT \"target_id\" FROM \"hive\".\"default\".\"events\" \
             WHERE lower(CAST(\"target_id\" AS VARCHAR)) LIKE '%abc%' ESCAPE '\\' LIMIT 1001"
        );
    }

    #[test]
    fn search_column_values_escapes_wildcards_and_quotes_and_keeps_the_partition() {
        let filters = vec![("date".to_string(), "2026-08-06".to_string())];
        let sql = search_column_values(
            "hive",
            "default",
            "events",
            &filters,
            "name",
            r"50%_o'\x",
            10,
            &ColumnTypes::default(),
        );
        assert!(sql.contains(r"LIKE '%50\%\_o''\\x%' ESCAPE"), "{sql}");
        assert!(
            sql.contains("WHERE date = '2026-08-06' AND lower("),
            "{sql}"
        );
    }

    #[test]
    fn distinct_partition_values_builds_query_without_filters() {
        assert_eq!(
            distinct_partition_values(
                "ice berg",
                "sales",
                "orders",
                &[],
                "date",
                200,
                &crate::trino::queries::ColumnTypes::default()
            ),
            "SELECT DISTINCT date FROM \"ice berg\".\"sales\".\"orders\" ORDER BY date DESC LIMIT 200"
        );
    }

    #[test]
    fn distinct_partition_values_builds_query_with_filters_and_escapes_values() {
        let filters = vec![
            ("date".to_string(), "2026-08-06".to_string()),
            ("service".to_string(), "o'brien".to_string()),
        ];
        assert_eq!(
            distinct_partition_values(
                "datalake",
                "tenant",
                "events",
                &filters,
                "account_id",
                200,
                &crate::trino::queries::ColumnTypes::default()
            ),
            "SELECT DISTINCT account_id FROM \"datalake\".\"tenant\".\"events\" \
             WHERE date = '2026-08-06' AND service = 'o''brien' ORDER BY account_id DESC LIMIT 200"
        );
    }

    #[test]
    fn filtered_page_query_builds_query_without_filters() {
        assert_eq!(
            filtered_page_query(
                "ice berg",
                "sales",
                "orders",
                &[],
                0,
                100,
                &[],
                &crate::trino::queries::ColumnTypes::default()
            ),
            "SELECT * FROM \"ice berg\".\"sales\".\"orders\" OFFSET 0 LIMIT 100"
        );
    }

    #[test]
    fn filtered_page_query_builds_query_with_filters() {
        let filters = vec![
            ("date".to_string(), "2026-08-06".to_string()),
            ("service".to_string(), "smb3".to_string()),
            ("account_id".to_string(), "58bfaed0".to_string()),
        ];
        assert_eq!(
            filtered_page_query(
                "datalake",
                "tenant",
                "events",
                &filters,
                0,
                100,
                &[],
                &crate::trino::queries::ColumnTypes::default()
            ),
            "SELECT * FROM \"datalake\".\"tenant\".\"events\" \
             WHERE date = '2026-08-06' AND service = 'smb3' AND account_id = '58bfaed0' \
             OFFSET 0 LIMIT 100"
        );
    }

    #[test]
    fn filtered_page_query_uses_explicit_column_list_when_provided() {
        let columns = vec!["event_type".to_string(), "source_id".to_string()];
        assert_eq!(
            filtered_page_query(
                "datalake",
                "tenant",
                "events",
                &[],
                0,
                100,
                &columns,
                &crate::trino::queries::ColumnTypes::default()
            ),
            "SELECT \"event_type\", \"source_id\" FROM \"datalake\".\"tenant\".\"events\" \
             OFFSET 0 LIMIT 100"
        );
    }

    #[test]
    fn distinct_partition_values_formats_expression_and_numeric_predicates_unquoted() {
        let filters = vec![("year(shipdate)".to_string(), "1998".to_string())];
        assert_eq!(
            distinct_partition_values(
                "iceberg",
                "demo",
                "lineitem_partitioned",
                &filters,
                "shipmode",
                200,
                &crate::trino::queries::ColumnTypes::default()
            ),
            "SELECT DISTINCT shipmode FROM \"iceberg\".\"demo\".\"lineitem_partitioned\" \
             WHERE year(shipdate) = 1998 ORDER BY shipmode DESC LIMIT 200"
        );
    }

    #[test]
    fn filtered_page_query_formats_numeric_boolean_and_null_predicates() {
        let filters = vec![
            ("year(shipdate)".to_string(), "1998".to_string()),
            ("shipmode".to_string(), "AIR".to_string()),
            ("is_active".to_string(), "true".to_string()),
            ("deleted_at".to_string(), "NULL".to_string()),
        ];
        assert_eq!(
            filtered_page_query(
                "iceberg",
                "demo",
                "lineitem_partitioned",
                &filters,
                0,
                100,
                &[],
                &crate::trino::queries::ColumnTypes::default()
            ),
            "SELECT * FROM \"iceberg\".\"demo\".\"lineitem_partitioned\" \
             WHERE year(shipdate) = 1998 AND shipmode = 'AIR' AND is_active = true AND deleted_at IS NULL \
             OFFSET 0 LIMIT 100"
        );
    }

    #[test]
    fn info_schema_query_escapes_single_quotes() {
        assert_eq!(
            info_schema_columns("ice\"berg", "o'hare", "customer's orders"),
            "SELECT column_name, data_type, is_nullable, comment FROM \"ice\"\"berg\".information_schema.columns WHERE table_schema = 'o''hare' AND table_name = 'customer''s orders' ORDER BY ordinal_position"
        );
    }

    #[test]
    fn test_is_partition_column() {
        let partitioned_by = vec![
            "year(shipdate)".to_string(),
            "shipmode".to_string(),
            "month(orderdate)".to_string(),
            "bucket(account_id, 100)".to_string(),
        ];
        assert!(is_partition_column(&partitioned_by, "shipdate"));
        assert!(is_partition_column(&partitioned_by, "shipmode"));
        assert!(is_partition_column(&partitioned_by, "orderdate"));
        assert!(is_partition_column(&partitioned_by, "account_id"));
        assert!(!is_partition_column(&partitioned_by, "orderkey"));
        assert!(!is_partition_column(&partitioned_by, "extendedprice"));
    }

    #[test]
    fn test_format_column_filter_predicate() {
        let mut set = HashSet::new();
        set.insert("ACTIVE".to_string());
        assert_eq!(
            format_column_filter_predicate("status", &ColumnFilter::Values(set.clone())),
            "\"status\" = 'ACTIVE'"
        );

        set.insert("PENDING".to_string());
        assert_eq!(
            format_column_filter_predicate("status", &ColumnFilter::Values(set)),
            "\"status\" IN ('ACTIVE', 'PENDING')"
        );

        let mut num_set = HashSet::new();
        num_set.insert("10".to_string());
        num_set.insert("20".to_string());
        assert_eq!(
            format_column_filter_predicate("amount", &ColumnFilter::Values(num_set)),
            "\"amount\" IN (10, 20)"
        );

        let mut null_set = HashSet::new();
        null_set.insert("null".to_string());
        assert_eq!(
            format_column_filter_predicate("status", &ColumnFilter::Values(null_set.clone())),
            "\"status\" IS NULL"
        );

        null_set.insert("ACTIVE".to_string());
        assert_eq!(
            format_column_filter_predicate("status", &ColumnFilter::Values(null_set)),
            "(\"status\" = 'ACTIVE' OR \"status\" IS NULL)"
        );

        let empty_set: HashSet<String> = HashSet::new();
        assert_eq!(
            format_column_filter_predicate("status", &ColumnFilter::Values(empty_set)),
            "1 = 0"
        );

        // Numeric operators: <, <=, >, >=, =
        use crate::app::{NumericFilter, NumericOp};
        let lt = ColumnFilter::Numeric(NumericFilter {
            op: NumericOp::Lt,
            value: 100.0,
            raw_value: "100".to_string(),
        });
        assert_eq!(
            format_column_filter_predicate("amount", &lt),
            "\"amount\" < 100"
        );

        let lte = ColumnFilter::Numeric(NumericFilter {
            op: NumericOp::Lte,
            value: 50.5,
            raw_value: "50.5".to_string(),
        });
        assert_eq!(
            format_column_filter_predicate("amount", &lte),
            "\"amount\" <= 50.5"
        );

        let gt = ColumnFilter::Numeric(NumericFilter {
            op: NumericOp::Gt,
            value: 0.0,
            raw_value: "0".to_string(),
        });
        assert_eq!(
            format_column_filter_predicate("amount", &gt),
            "\"amount\" > 0"
        );

        use crate::app::{TextFilter, TextOp};
        let contains = ColumnFilter::Text(TextFilter {
            op: TextOp::Contains,
            value: "50%_a'b".to_string(),
        });
        assert_eq!(
            format_column_filter_predicate("comment", &contains),
            "lower(CAST(\"comment\" AS VARCHAR)) LIKE '%50\\%\\_a''b%' ESCAPE '\\'"
        );

        let eq_text = ColumnFilter::Text(TextFilter {
            op: TextOp::Equals,
            value: "Clerk#0001".to_string(),
        });
        assert_eq!(
            format_column_filter_predicate("clerk", &eq_text),
            "\"clerk\" = 'Clerk#0001'"
        );

        let gte = ColumnFilter::Numeric(NumericFilter {
            op: NumericOp::Gte,
            value: 10.0,
            raw_value: "10".to_string(),
        });
        assert_eq!(
            format_column_filter_predicate("amount", &gte),
            "\"amount\" >= 10"
        );

        let eq = ColumnFilter::Numeric(NumericFilter {
            op: NumericOp::Eq,
            value: 42.0,
            raw_value: "42".to_string(),
        });
        assert_eq!(
            format_column_filter_predicate("amount", &eq),
            "\"amount\" = 42"
        );
    }

    #[test]
    fn test_build_query_with_column_filters() {
        use crate::app::{NumericFilter, NumericOp};
        let base_query = "SELECT * FROM \"iceberg\".\"sales\".\"orders\" OFFSET 0 LIMIT 100";
        let mut filters = HashMap::new();
        let mut distinct = HashMap::new();

        let mut sel = HashSet::new();
        sel.insert("ACTIVE".to_string());
        filters.insert("status".to_string(), ColumnFilter::Values(sel));
        distinct.insert(
            "status".to_string(),
            vec!["ACTIVE".to_string(), "PENDING".to_string()],
        );

        let sql = build_query_with_column_filters(base_query, &filters, &distinct);
        assert_eq!(
            sql,
            "SELECT * FROM \"iceberg\".\"sales\".\"orders\" WHERE \"status\" = 'ACTIVE' OFFSET 0 LIMIT 100"
        );

        // When all values selected, no WHERE added
        let mut all_sel = HashSet::new();
        all_sel.insert("ACTIVE".to_string());
        all_sel.insert("PENDING".to_string());
        filters.insert("status".to_string(), ColumnFilter::Values(all_sel));
        let sql_all = build_query_with_column_filters(base_query, &filters, &distinct);
        assert_eq!(sql_all, base_query);

        // Query with existing WHERE and numeric filter
        let base_with_where = "SELECT * FROM tbl WHERE date = '2026-08-06' OFFSET 0 LIMIT 100";
        let mut filters2 = HashMap::new();
        filters2.insert(
            "amount".to_string(),
            ColumnFilter::Numeric(NumericFilter {
                op: NumericOp::Gte,
                value: 50.0,
                raw_value: "50".to_string(),
            }),
        );
        let sql_where = build_query_with_column_filters(base_with_where, &filters2, &distinct);
        assert_eq!(
            sql_where,
            "SELECT * FROM tbl WHERE (date = '2026-08-06') AND (\"amount\" >= 50) OFFSET 0 LIMIT 100"
        );
    }

    #[test]
    fn test_replace_select_columns() {
        let head = "SELECT * FROM \"iceberg\".\"sales\".\"orders\"";
        let cols = vec!["id".to_string(), "status".to_string()];
        let replaced = replace_select_columns(head, &cols, 3);
        assert_eq!(
            replaced,
            "SELECT \"id\", \"status\" FROM \"iceberg\".\"sales\".\"orders\""
        );

        // All columns visible preserves original head
        let all_cols = vec!["id".to_string(), "status".to_string(), "amount".to_string()];
        let preserved = replace_select_columns(head, &all_cols, 3);
        assert_eq!(preserved, head);
    }

    #[test]
    fn test_build_query_with_all_filters() {
        let base_query = "SELECT * FROM orders OFFSET 0 LIMIT 100";
        let all_cols = vec!["id".to_string(), "status".to_string(), "amount".to_string()];
        let mut hidden = HashSet::new();
        hidden.insert("amount".to_string());

        let mut filters = HashMap::new();
        let mut distinct = HashMap::new();
        let mut sel = HashSet::new();
        sel.insert("ACTIVE".to_string());
        filters.insert("status".to_string(), ColumnFilter::Values(sel));
        distinct.insert(
            "status".to_string(),
            vec!["ACTIVE".to_string(), "PENDING".to_string()],
        );

        let sql = build_query_with_all_filters(base_query, &all_cols, &hidden, &filters, &distinct);
        assert_eq!(
            sql,
            "SELECT \"id\", \"status\" FROM orders WHERE \"status\" = 'ACTIVE' OFFSET 0 LIMIT 100"
        );
    }

    #[test]
    fn test_update_query_limit_replaces_top_level_limit() {
        assert_eq!(
            update_query_limit("SELECT * FROM orders OFFSET 0 LIMIT 100", 200),
            "SELECT * FROM orders OFFSET 0 LIMIT 200"
        );
        assert_eq!(
            update_query_limit("SELECT * FROM orders LIMIT 100", 250),
            "SELECT * FROM orders LIMIT 250"
        );
        assert_eq!(
            update_query_limit("SELECT * FROM orders limit 100", 300),
            "SELECT * FROM orders limit 300"
        );
        assert_eq!(
            update_query_limit("SELECT * FROM orders LIMIT 100;", 200),
            "SELECT * FROM orders LIMIT 200;"
        );
        assert_eq!(
            update_query_limit("SELECT * FROM orders LIMIT   100", 200),
            "SELECT * FROM orders LIMIT   200"
        );
    }

    #[test]
    fn test_update_query_limit_ignores_quoted_and_subquery_limit() {
        // Ignores 'LIMIT 50' in string literal
        let query_with_str = "SELECT * FROM t WHERE comment = 'LIMIT 50' LIMIT 100";
        assert_eq!(
            update_query_limit(query_with_str, 200),
            "SELECT * FROM t WHERE comment = 'LIMIT 50' LIMIT 200"
        );

        // Ignores inner subquery LIMIT
        let query_with_sub = "SELECT * FROM (SELECT id FROM t LIMIT 10) AS s LIMIT 100";
        assert_eq!(
            update_query_limit(query_with_sub, 200),
            "SELECT * FROM (SELECT id FROM t LIMIT 10) AS s LIMIT 200"
        );
    }

    #[test]
    fn test_update_query_limit_appends_when_absent() {
        assert_eq!(
            update_query_limit("SELECT * FROM orders", 200),
            "SELECT * FROM orders LIMIT 200"
        );
        assert_eq!(
            update_query_limit("SELECT * FROM orders;", 200),
            "SELECT * FROM orders LIMIT 200;"
        );
    }

    #[test]
    fn test_build_query_with_flattened_nested_fields() {
        let base_query = "SELECT * FROM orders OFFSET 0 LIMIT 100";
        let all_cols = vec![
            "id".to_string(),
            "meta.user".to_string(),
            "tags.env".to_string(),
            "unwanted".to_string(),
        ];
        let mut hidden = HashSet::new();
        hidden.insert("unwanted".to_string());

        let mut expr_overrides = HashMap::new();
        expr_overrides.insert(
            "meta.user".to_string(),
            "json_extract_scalar(\"meta\", '$.user')".to_string(),
        );
        expr_overrides.insert("tags.env".to_string(), "\"tags\"['env']".to_string());

        let mut filters = HashMap::new();
        let mut user_set = HashSet::new();
        user_set.insert("alice".to_string());
        filters.insert("meta.user".to_string(), ColumnFilter::Values(user_set));

        let distinct = HashMap::new();

        let sql = build_query_with_all_filters_and_overrides(
            base_query,
            &all_cols,
            &hidden,
            &filters,
            &distinct,
            Some(&expr_overrides),
            None,
        );

        assert_eq!(
            sql,
            "SELECT \"id\", json_extract_scalar(\"meta\", '$.user') AS \"meta.user\", \"tags\"['env'] AS \"tags.env\" FROM orders WHERE json_extract_scalar(\"meta\", '$.user') = 'alice' OFFSET 0 LIMIT 100"
        );
    }

    #[test]
    fn hudi_split_recovery_helpers_parse_cutoffs_and_inject_where() {
        assert_eq!(
            parse_hudi_timeline_date("20261116041034730"),
            Some((2026, 11, 16))
        );
        assert_eq!(parse_hudi_timeline_date("bad"), None);

        let cands = build_cutoff_candidates(Some(((2026, 11, 16), (2026, 12, 10))));
        assert_eq!(cands[0], (2026, 11, 16));
        assert_eq!(*cands.last().unwrap(), (2026, 12, 10));

        let mut types = ColumnTypes::default();
        types.insert("date", "varchar");
        types.insert("service", "varchar");
        let part_cols = vec!["date".to_string(), "service".to_string()];
        assert_eq!(find_date_partition_column(&part_cols, &types), Some("date"));

        let pred = format_partition_cutoff_predicate("date", types.get("date"), (2026, 11, 16));
        assert_eq!(pred, "\"date\" >= '2026-11-16'");

        let raw = "SELECT \"_hoodie_commit_time\", \"date\" FROM \"datalake\".\"prod-1_analytics\".\"events\" OFFSET 0 LIMIT 100";
        assert!(sql_targets_plain_table(
            raw,
            "datalake",
            "prod-1_analytics",
            "events"
        ));
        assert!(!sql_targets_plain_table(
            "SELECT * FROM \"datalake\".\"prod-1_analytics\".\"events$timeline\"",
            "datalake",
            "prod-1_analytics",
            "events"
        ));

        assert_eq!(
            inject_where_predicate(raw, &pred),
            "SELECT \"_hoodie_commit_time\", \"date\" FROM \"datalake\".\"prod-1_analytics\".\"events\" WHERE \"date\" >= '2026-11-16' OFFSET 0 LIMIT 100"
        );
        assert_eq!(
            inject_where_predicate(
                "SELECT DISTINCT date FROM \"datalake\".\"s\".\"events\" ORDER BY date DESC LIMIT 200",
                &pred
            ),
            "SELECT DISTINCT date FROM \"datalake\".\"s\".\"events\" WHERE \"date\" >= '2026-11-16' ORDER BY date DESC LIMIT 200"
        );
        assert_eq!(
            inject_where_predicate(
                "SELECT * FROM \"datalake\".\"s\".\"events\" WHERE service = 'foo';",
                &pred
            ),
            "SELECT * FROM \"datalake\".\"s\".\"events\" WHERE (service = 'foo') AND (\"date\" >= '2026-11-16');"
        );

        assert!(where_mentions_column("\"date\" = '2026-12-01'", "date"));
        assert!(where_mentions_column("date >= '2026-11-16'", "date"));
        assert!(!where_mentions_column("service = 'date'", "date"));
        assert!(!where_mentions_column("update_date = '2026-12-01'", "date"));
    }
}
