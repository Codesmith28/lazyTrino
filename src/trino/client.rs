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

use reqwest::header::{HeaderMap, HeaderValue};

use std::sync::{Arc, Mutex};

use super::cache::{DEFAULT_QUERY_CACHE_LIMIT, QueryCache};
use super::error::TrinoClientError;
use super::queries;
use super::types::{QueryResults, TrinoResponse, format_value};

/// Maximum number of rows buffered in memory for a single TUI query.
/// Queries exceeding this cap are truncated and cancelled on Trino via `DELETE`.
pub const MAX_RESULT_ROWS: usize = 50_000;

/// Queries returning more than this many rows are not stored in `QueryCache`
/// to avoid deep-cloning tens of thousands of rows on completion.
pub const MAX_CACHEABLE_ROWS: usize = 10_000;

#[derive(Clone, Debug)]
pub struct TrinoClient {
    http: reqwest::Client,
    server_url: String,
    user: String,
    password: Option<String>,
    cache: Arc<Mutex<QueryCache>>,
    max_result_rows: usize,
}

impl TrinoClient {
    pub fn new(server_url: &str, user: &str) -> Result<Self, TrinoClientError> {
        Self::with_cache_limit(server_url, user, DEFAULT_QUERY_CACHE_LIMIT)
    }

    pub fn with_cache_limit(
        server_url: &str,
        user: &str,
        cache_limit: usize,
    ) -> Result<Self, TrinoClientError> {
        Self::with_password_and_cache_limit(server_url, user, None, cache_limit)
    }

    pub fn with_password_and_cache_limit(
        server_url: &str,
        user: &str,
        password: Option<&str>,
        cache_limit: usize,
    ) -> Result<Self, TrinoClientError> {
        let http = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map_err(|source| TrinoClientError::HttpClientBuild { source })?;

        let password = password
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(ToString::to_string);

        Ok(Self {
            http,
            server_url: server_url.trim_end_matches('/').to_string(),
            user: user.to_string(),
            password,
            cache: Arc::new(Mutex::new(QueryCache::new(cache_limit))),
            max_result_rows: MAX_RESULT_ROWS,
        })
    }

    /// Overrides the maximum number of rows buffered per query (defaults to [`MAX_RESULT_ROWS`]).
    pub fn with_max_result_rows(mut self, max_rows: usize) -> Self {
        self.max_result_rows = max_rows;
        self
    }

    /// Rebuilds the underlying HTTP client with TLS certificate verification
    /// enabled (`insecure = false`) or disabled (`insecure = true`).
    pub fn with_tls_insecure(mut self, insecure: bool) -> Result<Self, TrinoClientError> {
        self.http = reqwest::Client::builder()
            .danger_accept_invalid_certs(insecure)
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map_err(|source| TrinoClientError::HttpClientBuild { source })?;
        Ok(self)
    }

    fn headers(&self) -> Result<HeaderMap, TrinoClientError> {
        let mut h = HeaderMap::new();
        h.insert(
            "X-Trino-User",
            HeaderValue::from_str(&self.user).map_err(|source| {
                TrinoClientError::InvalidUserHeader {
                    user: self.user.clone(),
                    source,
                }
            })?,
        );
        h.insert("X-Trino-Source", HeaderValue::from_static("lazyTrino"));
        Ok(h)
    }

    fn rewrite_uri(&self, uri: &str) -> String {
        if let Some((_, path)) = uri.split_once("/v1/statement/") {
            format!("{}/v1/statement/{path}", self.server_url)
        } else {
            uri.to_string()
        }
    }

    async fn parse_response(
        response: reqwest::Response,
        stage: &'static str,
    ) -> Result<TrinoResponse, TrinoClientError> {
        let status = response.status();
        let body = response
            .bytes()
            .await
            .map_err(|source| TrinoClientError::ResponseBodyReadFailed { stage, source })?;

        if !status.is_success() {
            return Err(TrinoClientError::HttpStatus {
                status,
                body: format_response_body(&body),
            });
        }

        serde_json::from_slice(&body)
            .map_err(|source| TrinoClientError::ResponseParseFailed { stage, source })
    }

    fn ensure_success(response: &TrinoResponse) -> Result<(), TrinoClientError> {
        if let Some(err) = &response.error {
            let message = err.message.clone().unwrap_or_else(|| "unknown".to_string());
            let message = with_hudi_split_hint(with_parquet_mismatch_hint(message));
            return Err(TrinoClientError::QueryError { message });
        }

        Ok(())
    }

    /// True when `execute(sql)` would be answered from the cache (no query is
    /// sent to Trino). Does not change what the cache evicts next.
    pub fn is_cached(&self, sql: &str) -> bool {
        self.cache.lock().is_ok_and(|cache| cache.contains(sql))
    }

    /// Runs `sql`, answered from the cache when a fresh copy is there.
    /// Mutating statements (e.g. `INSERT`, `UPDATE`, `DELETE`, `CREATE`, `DROP`)
    /// are never read from or written to the cache.
    pub async fn execute(&self, sql: &str) -> Result<QueryResults, TrinoClientError> {
        if !is_cacheable_sql(sql) {
            return self.run(sql).await;
        }

        if let Ok(mut cache) = self.cache.lock()
            && let Some(cached) = cache.get(sql)
        {
            return Ok(cached);
        }

        let results = self.run(sql).await?;
        if results.data.len() <= MAX_CACHEABLE_ROWS
            && let Ok(mut cache) = self.cache.lock()
        {
            cache.insert(sql.to_string(), results.clone());
        }
        Ok(results)
    }

    /// Runs `sql` on Trino without reading or writing the cache. Catalog,
    /// schema and partition lookups use this so they show the live state.
    pub async fn execute_fresh(&self, sql: &str) -> Result<QueryResults, TrinoClientError> {
        self.run(sql).await
    }

    /// Drops every cached result, so the next run of each query reaches Trino.
    pub fn clear_cache(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
    }

    async fn run(&self, sql: &str) -> Result<QueryResults, TrinoClientError> {
        let start = std::time::Instant::now();
        let headers = self.headers()?;

        let mut req = self
            .http
            .post(format!("{}/v1/statement", self.server_url))
            .headers(headers.clone())
            .body(sql.to_string());

        if let Some(ref pass) = self.password {
            req = req.basic_auth(&self.user, Some(pass));
        }

        let resp = req
            .send()
            .await
            .map_err(|source| TrinoClientError::RequestFailed {
                stage: "query",
                source,
            })?;

        let mut data = Self::parse_response(resp, "query").await?;
        Self::ensure_success(&data)?;

        let mut columns = data.columns.clone().unwrap_or_default();
        let mut all_data: Vec<Vec<String>> = Vec::new();
        let (has_rows, mut truncated) = if let Some(rows) = &data.data {
            append_capped_rows(
                &mut all_data,
                rows,
                self.max_result_rows,
                data.next_uri.is_some(),
            )
        } else {
            (false, false)
        };

        let mut poll_delay_ms: u64 = if has_rows { 0 } else { 50 };
        let mut cancel_guard = CancelGuard {
            http: self.http.clone(),
            headers: headers.clone(),
            user: self.user.clone(),
            password: self.password.clone(),
            next_uri: data.next_uri.as_ref().map(|u| self.rewrite_uri(u)),
        };

        while !truncated && let Some(ref next_uri) = data.next_uri {
            if poll_delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(poll_delay_ms)).await;
            }

            let uri = self.rewrite_uri(next_uri);

            let mut req = self.http.get(&uri).headers(headers.clone());

            if let Some(ref pass) = self.password {
                req = req.basic_auth(&self.user, Some(pass));
            }

            let resp = req
                .send()
                .await
                .map_err(|source| TrinoClientError::RequestFailed {
                    stage: "pagination",
                    source,
                })?;

            data = Self::parse_response(resp, "pagination").await?;
            Self::ensure_success(&data)?;
            cancel_guard.set_next_uri(data.next_uri.as_ref().map(|u| self.rewrite_uri(u)));

            if columns.is_empty()
                && let Some(ref cols) = data.columns
            {
                columns = cols.clone();
            }

            let page_has_rows = if let Some(rows) = &data.data {
                let (has, page_truncated) = append_capped_rows(
                    &mut all_data,
                    rows,
                    self.max_result_rows,
                    data.next_uri.is_some(),
                );
                truncated = page_truncated;
                has
            } else {
                false
            };

            poll_delay_ms = if page_has_rows {
                0
            } else if poll_delay_ms == 0 {
                50
            } else {
                (poll_delay_ms * 2).min(250)
            };
        }

        if truncated {
            // Leave `cancel_guard` armed so dropping it sends `DELETE` to
            // `next_uri` and cancels any remaining pages on Trino.
            drop(cancel_guard);
        } else {
            cancel_guard.disarm();
        }

        let duration_ms = start.elapsed().as_millis() as u64;

        let results = QueryResults {
            columns,
            data: all_data,
            duration_ms,
        };

        Ok(results)
    }

    pub async fn fetch_catalogs(&self) -> Result<Vec<String>, TrinoClientError> {
        let results = self.execute_fresh(&queries::show_catalogs()).await?;
        Ok(results
            .data
            .into_iter()
            .map(|r| r.into_iter().next().unwrap_or_default())
            .collect())
    }

    pub async fn fetch_schemas(&self, catalog: &str) -> Result<Vec<String>, TrinoClientError> {
        let results = self.execute_fresh(&queries::show_schemas(catalog)).await?;
        Ok(results
            .data
            .into_iter()
            .map(|r| r.into_iter().next().unwrap_or_default())
            .collect())
    }

    pub async fn fetch_tables(
        &self,
        catalog: &str,
        schema: &str,
    ) -> Result<Vec<String>, TrinoClientError> {
        let results = self
            .execute_fresh(&queries::show_tables(catalog, schema))
            .await?;
        Ok(results
            .data
            .into_iter()
            .map(|r| r.into_iter().next().unwrap_or_default())
            .collect())
    }
}

fn append_capped_rows(
    all_data: &mut Vec<Vec<String>>,
    rows: &[Vec<Option<serde_json::Value>>],
    max_rows: usize,
    has_next_uri: bool,
) -> (bool, bool) {
    let has_rows = !rows.is_empty();
    let remaining = max_rows.saturating_sub(all_data.len());
    if rows.len() > remaining {
        for row in rows.iter().take(remaining) {
            all_data.push(row.iter().map(format_value).collect());
        }
        (has_rows, true)
    } else {
        for row in rows {
            all_data.push(row.iter().map(format_value).collect());
        }
        let truncated = all_data.len() >= max_rows && has_next_uri;
        (has_rows, truncated)
    }
}

fn format_response_body(body: &[u8]) -> String {
    let body = String::from_utf8_lossy(body);
    let body = body.trim();
    if body.is_empty() {
        return "<empty response body>".to_string();
    }

    const MAX_CHARS: usize = 200;
    let truncated: String = body.chars().take(MAX_CHARS).collect();
    if body.chars().count() > MAX_CHARS {
        format!("{truncated}...")
    } else {
        truncated
    }
}

/// Extracts the offending column name from Trino's Parquet schema-drift error:
/// `"Unsupported Trino column type (X) for Parquet column ([col, ...] ...)"`.
pub fn extract_parquet_mismatch_column(message: &str) -> Option<&str> {
    const MARKER: &str = "Unsupported Trino column type";
    const PATH: &str = "for Parquet column ([";
    if !message.contains(MARKER) {
        return None;
    }
    let start = message.find(PATH).map(|i| i + PATH.len())?;
    let column = message[start..]
        .split([',', ']'])
        .next()
        .unwrap_or("")
        .trim();
    (!column.is_empty()).then_some(column)
}

/// Trino reports "Unsupported Trino column type (X) for Parquet column
/// ([col, ...] ...)" when the catalog's declared type for a column doesn't
/// match what a Parquet file actually stores (schema drift). Say which
/// column to leave out, since the bare message doesn't make that obvious.
struct CancelGuard {
    http: reqwest::Client,
    headers: HeaderMap,
    user: String,
    password: Option<String>,
    next_uri: Option<String>,
}

impl CancelGuard {
    fn set_next_uri(&mut self, uri: Option<String>) {
        self.next_uri = uri;
    }

    fn disarm(&mut self) {
        self.next_uri = None;
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some(uri) = self.next_uri.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let mut req = self.http.delete(&uri).headers(self.headers.clone());
            if let Some(ref pass) = self.password {
                req = req.basic_auth(&self.user, Some(pass));
            }
            handle.spawn(async move {
                let _ = req.send().await;
            });
        }
    }
}

fn is_cacheable_sql(sql: &str) -> bool {
    let mut rest = sql.trim_start();
    loop {
        if let Some(after_line) = rest.strip_prefix("--") {
            rest = match after_line.find('\n') {
                Some(idx) => after_line[idx + 1..].trim_start(),
                None => "",
            };
        } else if let Some(after_block) = rest.strip_prefix("/*") {
            rest = match after_block.find("*/") {
                Some(idx) => after_block[idx + 2..].trim_start(),
                None => "",
            };
        } else {
            break;
        }
    }

    let keyword: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>()
        .to_ascii_uppercase();

    matches!(
        keyword.as_str(),
        "SELECT" | "WITH" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "VALUES" | "TABLE"
    )
}

fn with_parquet_mismatch_hint(message: String) -> String {
    let Some(column) = extract_parquet_mismatch_column(&message) else {
        return message;
    };
    format!(
        "{message}\nHint: column \"{column}\" is stored in the data files with a different type than \
         the table schema declares. Select the other columns explicitly (omit \"{column}\") instead of SELECT *."
    )
}

/// True when `err` is Trino's split-planning failure (`Failed to generate splits ...`).
pub fn is_split_generation_error(err: &TrinoClientError) -> bool {
    matches!(
        err,
        TrinoClientError::QueryError { message }
            if message.contains("Failed to generate splits")
    )
}

/// Trino reports `Failed to generate splits for <table>` when split planning
/// fails on at least one partition — commonly in Hudi tables where older
/// uncompacted log files reference an archived Parquet timeline unsupported by
/// older Trino Hudi readers. Give an actionable fallback hint when auto-recovery
/// could not bypass it.
fn with_hudi_split_hint(message: String) -> String {
    const MARKER: &str = "Failed to generate splits";
    if !message.contains(MARKER) || message.contains("\nHint:") {
        return message;
    }
    let already_ro = message.trim_end().ends_with("_ro") || message.trim_end().ends_with("_rt");
    let ro_note = if already_ro {
        ""
    } else {
        " or query a `_ro` read-optimized table if available"
    };
    format!(
        "{message}\nHint: Trino failed to generate splits for one or more partitions \
         (often caused in Hudi tables by uncompacted log files referencing an archived timeline). \
         Add a WHERE filter on a recent partition value (e.g. WHERE \"date\" >= 'YYYY-MM-DD'){ro_note}."
    )
}

/// Refines a split-generation error's hint using live table metadata once
/// `SHOW CREATE TABLE` has resolved `partitioned_by`.
pub fn refine_hudi_split_error(
    err: TrinoClientError,
    table: &str,
    partitioned_by: &[String],
    metadata_known: bool,
) -> TrinoClientError {
    if !metadata_known || !is_split_generation_error(&err) {
        return err;
    }
    let TrinoClientError::QueryError { message } = err else {
        return err;
    };
    let base = message
        .split_once("\nHint:")
        .map(|(head, _)| head)
        .unwrap_or(message.as_str());

    let hint = if partitioned_by.is_empty() {
        "Hint: This table is unpartitioned and Trino failed to generate splits \
         (often caused in Hudi tables by uncompacted .log files referencing an archived Parquet \
         timeline unsupported by this Trino version). Because there are no partitions to prune with \
         WHERE, the Hudi table must be compacted or queried from a newer Trino version."
            .to_string()
    } else {
        let cols = partitioned_by.join(", ");
        let ro_note = if table.ends_with("_ro") {
            ""
        } else {
            ", or query a `_ro` read-optimized table if available"
        };
        format!(
            "Hint: Trino failed to generate splits for one or more partitions \
             (often caused in Hudi tables by uncompacted .log files referencing an archived timeline). \
             Add a WHERE filter on a recent partition value (partitioned by: {cols}){ro_note}."
        )
    };

    TrinoClientError::QueryError {
        message: format!("{base}\n{hint}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::{Matcher, Server};
    use reqwest::StatusCode;
    use serde_json::json;

    #[test]
    fn headers_reject_invalid_user_values() {
        let client = TrinoClient::new("https://example.com", "bad\nuser").unwrap();
        let err = client.headers().unwrap_err();

        assert!(matches!(err, TrinoClientError::InvalidUserHeader { .. }));
    }

    #[test]
    fn headers_accept_valid_user_values() {
        let client = TrinoClient::new("https://example.com", "valid-user").unwrap();
        let headers = client.headers().unwrap();

        assert_eq!(headers["X-Trino-User"], "valid-user");
        assert_eq!(headers["X-Trino-Source"], "lazyTrino");
    }

    #[tokio::test]
    async fn execute_sends_basic_auth_when_password_provided() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("POST", "/v1/statement")
            .match_header("x-trino-user", "alice")
            .match_header("x-trino-source", "lazyTrino")
            .match_header("authorization", Matcher::Regex(r"^Basic \S+".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                json!({
                    "columns": [{ "name": "ok" }],
                    "data": [[1]]
                })
                .to_string(),
            )
            .create_async()
            .await;

        let client = TrinoClient::with_password_and_cache_limit(
            &server.url(),
            "alice",
            Some("secret123"),
            30,
        )
        .unwrap();
        let res = client.execute("SELECT 1").await.unwrap();
        mock.assert_async().await;
        assert_eq!(res.data.len(), 1);
    }

    #[tokio::test]
    async fn execute_omits_basic_auth_when_no_password() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("POST", "/v1/statement")
            .match_header("x-trino-user", "bob")
            .match_header("x-trino-source", "lazyTrino")
            .match_header("authorization", Matcher::Missing)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                json!({
                    "columns": [{ "name": "ok" }],
                    "data": [[1]]
                })
                .to_string(),
            )
            .create_async()
            .await;

        let client =
            TrinoClient::with_password_and_cache_limit(&server.url(), "bob", None, 30).unwrap();
        let res = client.execute("SELECT 1").await.unwrap();
        mock.assert_async().await;
        assert_eq!(res.data.len(), 1);
    }

    #[tokio::test]
    async fn execute_collects_paginated_results_and_formats_values() {
        let mut server = Server::new_async().await;
        let post_mock = server
            .mock("POST", "/v1/statement")
            .match_body(Matcher::Exact("SELECT * FROM test_table".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                json!({
                    "columns": [
                        { "name": "id" },
                        { "name": "tags" },
                        { "name": "meta" }
                    ],
                    "data": [
                        [1, ["alpha", true], { "k": "v" }]
                    ],
                    "nextUri": "http://ignored.invalid/v1/statement/queued/1"
                })
                .to_string(),
            )
            .create_async()
            .await;
        let get_mock = server
            .mock("GET", "/v1/statement/queued/1")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                json!({
                    "data": [
                        [null, ["beta"], { "n": 2 }]
                    ]
                })
                .to_string(),
            )
            .create_async()
            .await;

        let client = TrinoClient::new(&server.url(), "test_user").unwrap();
        let results = client.execute("SELECT * FROM test_table").await.unwrap();

        post_mock.assert_async().await;
        get_mock.assert_async().await;

        assert_eq!(
            results
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            vec!["id", "tags", "meta"]
        );
        assert_eq!(
            results.data,
            vec![
                vec![
                    "1".to_string(),
                    "[alpha, true]".to_string(),
                    "{\"k\":\"v\"}".to_string()
                ],
                vec![
                    "NULL".to_string(),
                    "[beta]".to_string(),
                    "{\"n\":2}".to_string()
                ],
            ]
        );
        assert!(results.duration_ms < 5_000);
    }

    #[tokio::test]
    async fn repeated_queries_are_served_from_the_cache_and_reported_as_cached() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("POST", "/v1/statement")
            .match_body(Matcher::Exact("SELECT 1".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!({"columns": [{"name": "x"}], "data": [[1]]}).to_string())
            .expect(1) // the second execute must not reach Trino
            .create_async()
            .await;
        let client = TrinoClient::new(&server.url(), "test_user").unwrap();

        assert!(!client.is_cached("SELECT 1"));
        client.execute("SELECT 1").await.unwrap();
        assert!(client.is_cached("SELECT 1"));
        assert!(!client.is_cached("SELECT 2"));

        let again = client.execute("SELECT 1").await.unwrap();
        assert_eq!(again.data, vec![vec!["1".to_string()]]);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn failed_queries_are_not_cached() {
        let mut server = Server::new_async().await;
        server
            .mock("POST", "/v1/statement")
            .with_status(503)
            .with_body("down")
            .create_async()
            .await;
        let client = TrinoClient::new(&server.url(), "test_user").unwrap();
        assert!(client.execute("SELECT 1").await.is_err());
        assert!(!client.is_cached("SELECT 1"));
    }

    #[tokio::test]
    async fn fresh_queries_always_reach_trino_and_never_use_the_cache() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("POST", "/v1/statement")
            .match_body(Matcher::Exact("SHOW SCHEMAS FROM datalake".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!({"columns": [{"name": "x"}], "data": [["tenant"]]}).to_string())
            .expect(2) // both calls must reach Trino
            .create_async()
            .await;
        let client = TrinoClient::new(&server.url(), "test_user").unwrap();

        client
            .execute_fresh("SHOW SCHEMAS FROM datalake")
            .await
            .unwrap();
        assert!(
            !client.is_cached("SHOW SCHEMAS FROM datalake"),
            "a fresh run does not fill the cache"
        );
        client
            .execute_fresh("SHOW SCHEMAS FROM datalake")
            .await
            .unwrap();
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn clearing_the_cache_sends_the_next_run_to_trino() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("POST", "/v1/statement")
            .match_body(Matcher::Exact("SELECT 1".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!({"columns": [{"name": "x"}], "data": [[1]]}).to_string())
            .expect(2) // once before and once after the clear
            .create_async()
            .await;
        let client = TrinoClient::new(&server.url(), "test_user").unwrap();

        client.execute("SELECT 1").await.unwrap();
        assert!(client.is_cached("SELECT 1"));
        client.clear_cache();
        assert!(!client.is_cached("SELECT 1"));
        client.execute("SELECT 1").await.unwrap();
        mock.assert_async().await;
    }

    #[test]
    fn the_default_cache_holds_30_queries() {
        let client = TrinoClient::new("https://example.com", "u").unwrap();
        for i in 0..40 {
            client.cache.lock().unwrap().insert(
                format!("q{i}"),
                QueryResults {
                    columns: vec![],
                    data: vec![],
                    duration_ms: 1,
                },
            );
        }
        assert_eq!(client.cache.lock().unwrap().len(), 30);
    }

    #[tokio::test]
    async fn execute_returns_http_status_error_for_non_success_response() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("POST", "/v1/statement")
            .with_status(503)
            .with_header("content-type", "text/plain")
            .with_body("coordinator unavailable")
            .create_async()
            .await;

        let client = TrinoClient::new(&server.url(), "test_user").unwrap();
        let err = client.execute("SELECT 1").await.unwrap_err();

        mock.assert_async().await;

        match err {
            TrinoClientError::HttpStatus { status, body } => {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(body, "coordinator unavailable");
            }
            other => panic!("expected HttpStatus error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn execute_returns_query_error_for_trino_error_payload() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("POST", "/v1/statement")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(json!({ "error": { "message": "column not found" } }).to_string())
            .create_async()
            .await;

        let client = TrinoClient::new(&server.url(), "test_user").unwrap();
        let err = client.execute("SELECT missing").await.unwrap_err();

        mock.assert_async().await;

        match err {
            TrinoClientError::QueryError { message } => {
                assert_eq!(message, "column not found");
            }
            other => panic!("expected QueryError, got {other:?}"),
        }
    }

    #[test]
    fn parquet_mismatch_error_names_the_column_to_skip() {
        let msg = "Unsupported Trino column type (varchar) for Parquet column ([policy_id, key_value, value] optional int64 value)";
        let out = with_parquet_mismatch_hint(msg.to_string());
        assert!(out.starts_with(msg));
        assert!(out.contains("omit \"policy_id\""), "{out}");
        let other = "line 1:8: Column 'x' cannot be resolved";
        assert_eq!(with_parquet_mismatch_hint(other.to_string()), other);
    }

    #[test]
    fn hudi_split_error_adds_hint_and_is_detected() {
        let msg = "Failed to generate splits for analytics_db.events";
        let out = with_hudi_split_hint(msg.to_string());
        assert!(out.starts_with(msg));
        assert!(out.contains("WHERE"), "{out}");
        let err = TrinoClientError::QueryError { message: out };
        assert!(is_split_generation_error(&err));

        let unpart = refine_hudi_split_error(err, "content_ro", &[], true);
        let unpart_msg = unpart.to_string();
        assert!(unpart_msg.contains("unpartitioned"), "{unpart_msg}");
        assert!(!unpart_msg.contains("WHERE \"date\""), "{unpart_msg}");
        assert!(!unpart_msg.contains("_ro`"), "{unpart_msg}");

        let part = refine_hudi_split_error(
            TrinoClientError::QueryError {
                message: msg.to_string(),
            },
            "remediation_snapshot",
            &["remediation_id".to_string()],
            true,
        );
        let part_msg = part.to_string();
        assert!(
            part_msg.contains("partitioned by: remediation_id"),
            "{part_msg}"
        );

        let other = "line 1:8: Column 'x' cannot be resolved";
        assert_eq!(with_hudi_split_hint(other.to_string()), other);
        assert!(!is_split_generation_error(&TrinoClientError::QueryError {
            message: other.to_string(),
        }));
    }

    #[tokio::test]
    async fn execute_returns_parse_error_for_malformed_json() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("POST", "/v1/statement")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body("{not-json")
            .create_async()
            .await;

        let client = TrinoClient::new(&server.url(), "test_user").unwrap();
        let err = client.execute("SELECT 1").await.unwrap_err();

        mock.assert_async().await;

        match err {
            TrinoClientError::ResponseParseFailed { stage, .. } => {
                assert_eq!(stage, "query");
            }
            other => panic!("expected ResponseParseFailed error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn non_select_statements_bypass_the_cache() {
        let mut server = mockito::Server::new_async().await;
        let insert_mock = server
            .mock("POST", "/v1/statement")
            .match_body("INSERT INTO t VALUES (1)")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"id":"q_ins","data":[[1]]}"#)
            .expect(2)
            .create_async()
            .await;

        let select_mock = server
            .mock("POST", "/v1/statement")
            .match_body("/* leading comment */\n-- another\nSELECT 1")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"id":"q_sel","data":[[1]]}"#)
            .expect(1)
            .create_async()
            .await;

        let client = TrinoClient::new(&server.url(), "test_user").unwrap();

        client.execute("INSERT INTO t VALUES (1)").await.unwrap();
        assert!(!client.is_cached("INSERT INTO t VALUES (1)"));
        client.execute("INSERT INTO t VALUES (1)").await.unwrap();

        let commented_select = "/* leading comment */\n-- another\nSELECT 1";
        client.execute(commented_select).await.unwrap();
        assert!(client.is_cached(commented_select));
        client.execute(commented_select).await.unwrap();

        assert!(!is_cacheable_sql("UPDATE t SET a = 1"));
        assert!(!is_cacheable_sql("DELETE FROM t"));
        assert!(!is_cacheable_sql("CREATE TABLE t (a INT)"));
        assert!(!is_cacheable_sql("DROP TABLE t"));

        insert_mock.assert_async().await;
        select_mock.assert_async().await;
    }

    #[test]
    fn rewrite_uri_uses_first_statement_segment() {
        let client = TrinoClient::new("https://trino.local:8443/", "test_user").unwrap();
        let rewritten = client.rewrite_uri(
            "http://internal:8080/v1/statement/executing/20260101_0001/v1/statement/extra",
        );
        assert_eq!(
            rewritten,
            "https://trino.local:8443/v1/statement/executing/20260101_0001/v1/statement/extra"
        );
    }

    #[tokio::test]
    async fn empty_poll_pages_back_off_and_collect_final_rows() {
        let mut server = mockito::Server::new_async().await;
        let next_uri = format!("{}/v1/statement/executing/q_poll/1", server.url());

        let first = server
            .mock("POST", "/v1/statement")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(format!(r#"{{"id":"q_poll","nextUri":"{next_uri}"}}"#))
            .create_async()
            .await;

        let second = server
            .mock("GET", "/v1/statement/executing/q_poll/1")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"id":"q_poll","columns":[{"name":"v","type":"integer"}],"data":[[42]]}"#)
            .create_async()
            .await;

        let client = TrinoClient::new(&server.url(), "test_user").unwrap();
        let results = client.execute("SELECT 42").await.unwrap();

        first.assert_async().await;
        second.assert_async().await;
        assert_eq!(results.data, vec![vec!["42"]]);
    }

    #[tokio::test]
    async fn dropping_run_future_mid_poll_sends_delete_cancellation() {
        let mut server = mockito::Server::new_async().await;
        let next_uri = format!("{}/v1/statement/executing/q_cancel/1", server.url());

        let first = server
            .mock("POST", "/v1/statement")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(format!(r#"{{"id":"q_cancel","nextUri":"{next_uri}"}}"#))
            .create_async()
            .await;

        let poll_started = std::sync::Arc::new(tokio::sync::Notify::new());
        let poll_started_clone = poll_started.clone();

        let _second = server
            .mock("GET", "/v1/statement/executing/q_cancel/1")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_chunked_body(move |_w| {
                poll_started_clone.notify_one();
                std::thread::sleep(std::time::Duration::from_millis(20));
                Ok(())
            })
            .create_async()
            .await;

        let cancel_mock = server
            .mock("DELETE", "/v1/statement/executing/q_cancel/1")
            .match_header("X-Trino-User", "test_user")
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let client = TrinoClient::new(&server.url(), "test_user").unwrap();
        tokio::select! {
            res = client.execute_fresh("SELECT 1") => {
                panic!("expected cancellation before completion, got {res:?}");
            }
            _ = poll_started.notified() => {}
        }

        // Give the spawned DELETE task a moment to complete.
        for _ in 0..50 {
            if cancel_mock.matched_async().await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        first.assert_async().await;
        cancel_mock.assert_async().await;
    }

    #[tokio::test]
    async fn run_caps_rows_at_max_result_rows_and_sends_delete_cancellation() {
        let mut server = mockito::Server::new_async().await;
        let next_uri_1 = format!("{}/v1/statement/executing/q_cap/1", server.url());
        let next_uri_2 = format!("{}/v1/statement/executing/q_cap/2", server.url());

        let first = server
            .mock("POST", "/v1/statement")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(format!(
                r#"{{"id":"q_cap","columns":[{{"name":"v","type":"integer"}}],"data":[[1],[2]],"nextUri":"{next_uri_1}"}}"#
            ))
            .create_async()
            .await;

        let second = server
            .mock("GET", "/v1/statement/executing/q_cap/1")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(format!(
                r#"{{"id":"q_cap","data":[[3],[4],[5]],"nextUri":"{next_uri_2}"}}"#
            ))
            .create_async()
            .await;

        // Page 2 must never be fetched once the cap is reached; instead next_uri_2 is cancelled.
        let third_unreached = server
            .mock("GET", "/v1/statement/executing/q_cap/2")
            .with_status(200)
            .expect(0)
            .create_async()
            .await;

        let cancel_mock = server
            .mock("DELETE", "/v1/statement/executing/q_cap/2")
            .match_header("X-Trino-User", "test_user")
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let client = TrinoClient::new(&server.url(), "test_user")
            .unwrap()
            .with_max_result_rows(4);
        let results = client.execute("SELECT v FROM big_table").await.unwrap();

        for _ in 0..50 {
            if cancel_mock.matched_async().await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        first.assert_async().await;
        second.assert_async().await;
        third_unreached.assert_async().await;
        cancel_mock.assert_async().await;
        assert_eq!(
            results.data,
            vec![vec!["1"], vec!["2"], vec!["3"], vec!["4"]]
        );
    }

    #[tokio::test]
    async fn execute_skips_cache_when_results_exceed_max_cacheable_rows() {
        let mut server = mockito::Server::new_async().await;
        let row_count = MAX_CACHEABLE_ROWS + 1;
        let mut rows_json = String::from("[");
        for i in 0..row_count {
            if i > 0 {
                rows_json.push(',');
            }
            rows_json.push_str(&format!("[{i}]"));
        }
        rows_json.push(']');

        let mock = server
            .mock("POST", "/v1/statement")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(format!(
                r#"{{"id":"q_huge","columns":[{{"name":"v","type":"integer"}}],"data":{rows_json}}}"#
            ))
            .expect(2)
            .create_async()
            .await;

        let client = TrinoClient::new(&server.url(), "test_user").unwrap();
        let sql = "SELECT v FROM huge_table";
        let first = client.execute(sql).await.unwrap();
        assert_eq!(first.data.len(), row_count);
        assert!(!client.is_cached(sql));

        // Second execution must hit Trino again because the huge result was not cached.
        let second = client.execute(sql).await.unwrap();
        assert_eq!(second.data.len(), row_count);
        mock.assert_async().await;
    }
}
