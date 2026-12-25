use super::dialect::{self, connection_string};
use super::types::{ConnectionInput, DbEngine, ExportFormat, JsonRow};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use futures_util::TryStreamExt;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::mysql::{MySqlPoolOptions, MySqlRow};
use sqlx::postgres::{PgPoolOptions, PgRow};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions, SqliteRow};
use sqlx::types::{Json, Uuid};
use sqlx::{Column, MySqlPool, PgPool, Row, SqlitePool, TypeInfo, ValueRef};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;
use tauri::async_runtime::RwLock;
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufWriter};

#[derive(Clone)]
pub struct DbPoolState {
    pools: Arc<RwLock<HashMap<String, DatabasePool>>>,
    sqlite_readers: Arc<RwLock<HashMap<String, SqlitePool>>>,
}

#[derive(Clone)]
enum DatabasePool {
    Postgres(PgPool),
    Mysql(MySqlPool),
    Sqlite(SqlitePool),
}

impl DbPoolState {
    pub fn new() -> Self {
        // The build carries two TLS providers, and rustls panics when it must pick one to check
        // a certificate. An error here only means one was already chosen.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        Self {
            pools: Arc::new(RwLock::new(HashMap::new())),
            sqlite_readers: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// SQLite has no read-only transactions, only a setting that sticks to the connection.
    /// Reads get connections of their own so the setting never reaches the ones that write.
    async fn sqlite_reader(&self, connection: &ConnectionInput) -> Result<SqlitePool, String> {
        let key = connection_string(connection)?;
        if let Some(pool) = self.sqlite_readers.read().await.get(&key).cloned() {
            return Ok(pool);
        }

        let options = SqliteConnectOptions::from_str(&key)
            .map_err(to_error)?
            .pragma("query_only", "ON");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .map_err(to_error)?;
        self.sqlite_readers.write().await.insert(key, pool.clone());
        Ok(pool)
    }

    async fn get(&self, connection: &ConnectionInput) -> Result<DatabasePool, String> {
        let key = connection_string(connection)?;
        if let Some(pool) = self.pools.read().await.get(&key).cloned() {
            return Ok(pool);
        }

        let started = Instant::now();
        let pool = match connection.engine {
            DbEngine::Postgres => DatabasePool::Postgres(
                PgPoolOptions::new()
                    .max_connections(5)
                    .connect(&key)
                    .await
                    .map_err(to_error)?,
            ),
            DbEngine::Mysql => DatabasePool::Mysql(
                MySqlPoolOptions::new()
                    .max_connections(5)
                    .connect(&key)
                    .await
                    .map_err(to_error)?,
            ),
            DbEngine::Sqlite => DatabasePool::Sqlite(
                SqlitePoolOptions::new()
                    .max_connections(1)
                    .connect(&key)
                    .await
                    .map_err(to_error)?,
            ),
            DbEngine::Sqlserver => {
                return Err("SQL Server is not supported by the Rust database backend yet.".into())
            }
        };
        log_slow("connect", started, &connection.host);

        self.pools.write().await.insert(key, pool.clone());
        Ok(pool)
    }

    pub async fn select(
        &self,
        connection: &ConnectionInput,
        sql: &str,
    ) -> Result<Vec<JsonRow>, String> {
        let started = Instant::now();
        match self.get(connection).await? {
            DatabasePool::Postgres(pool) => {
                let rows = sqlx::query(&postgres_text_wrapped_query(sql))
                    .fetch_all(&pool)
                    .await
                    .map_err(to_error)?;
                log_slow("select", started, sql);
                rows.iter().map(pg_row_to_json).collect()
            }
            DatabasePool::Mysql(pool) => {
                let rows = sqlx::query(sql).fetch_all(&pool).await.map_err(to_error)?;
                log_slow("select", started, sql);
                rows.iter().map(mysql_row_to_json).collect()
            }
            DatabasePool::Sqlite(pool) => {
                let rows = sqlx::query(sql).fetch_all(&pool).await.map_err(to_error)?;
                log_slow("select", started, sql);
                rows.iter().map(sqlite_row_to_json).collect()
            }
        }
    }

    pub async fn execute(
        &self,
        connection: &ConnectionInput,
        sql: &str,
        values: &[Value],
    ) -> Result<u64, String> {
        ensure_write_allowed(connection)?;
        let started = Instant::now();
        match self.get(connection).await? {
            DatabasePool::Postgres(pool) => {
                let mut query = sqlx::query(sql);
                for value in values {
                    query = bind_pg(query, value);
                }
                let rows = query
                    .execute(&pool)
                    .await
                    .map(|done| done.rows_affected())
                    .map_err(to_error)?;
                log_slow("execute", started, sql);
                Ok(rows)
            }
            DatabasePool::Mysql(pool) => {
                let mut query = sqlx::query(sql);
                for value in values {
                    query = bind_mysql(query, value);
                }
                let rows = query
                    .execute(&pool)
                    .await
                    .map(|done| done.rows_affected())
                    .map_err(to_error)?;
                log_slow("execute", started, sql);
                Ok(rows)
            }
            DatabasePool::Sqlite(pool) => {
                let mut query = sqlx::query(sql);
                for value in values {
                    query = bind_sqlite(query, value);
                }
                let rows = query
                    .execute(&pool)
                    .await
                    .map(|done| done.rows_affected())
                    .map_err(to_error)?;
                log_slow("execute", started, sql);
                Ok(rows)
            }
        }
    }

    /// Runs one query inside a read-only transaction that is always rolled back.
    /// Returns at most `max_rows` rows and whether more rows were available.
    pub async fn role_permissions(
        &self,
        connection: &ConnectionInput,
        role_name: &str,
        host: &str,
    ) -> Result<Vec<JsonRow>, String> {
        let literal_database_names = connection.engine == DbEngine::Mysql
            && self
                .select(connection, dialect::MYSQL_PARTIAL_REVOKES)
                .await?
                .iter()
                .any(|row| row.values().any(|value| value == "ON"));
        let sql =
            dialect::list_role_permissions(connection, role_name, host, literal_database_names)?;
        self.select(connection, &sql).await
    }

    pub async fn select_read_only(
        &self,
        connection: &ConnectionInput,
        sql: &str,
        max_rows: usize,
    ) -> Result<(Vec<JsonRow>, bool), String> {
        let started = Instant::now();
        let result = match self.get(connection).await? {
            DatabasePool::Postgres(pool) => {
                let mut tx = pool.begin_with("BEGIN READ ONLY").await.map_err(to_error)?;
                let wrapped = postgres_text_wrapped_query(sql);
                let rows = collect_limited(
                    sqlx::query(&wrapped).fetch(&mut *tx),
                    max_rows,
                    pg_row_to_json,
                )
                .await;
                let _ = tx.rollback().await;
                rows?
            }
            DatabasePool::Mysql(pool) => {
                let mut tx = pool
                    .begin_with("START TRANSACTION READ ONLY")
                    .await
                    .map_err(to_error)?;
                let rows = collect_limited(
                    sqlx::query(sql).fetch(&mut *tx),
                    max_rows,
                    mysql_row_to_json,
                )
                .await;
                let _ = tx.rollback().await;
                rows?
            }
            DatabasePool::Sqlite(_) => {
                let pool = self.sqlite_reader(connection).await?;
                let mut tx = pool.begin().await.map_err(to_error)?;
                let rows = collect_limited(
                    sqlx::query(sql).fetch(&mut *tx),
                    max_rows,
                    sqlite_row_to_json,
                )
                .await;
                let _ = tx.rollback().await;
                rows?
            }
        };
        log_slow("select_read_only", started, sql);
        Ok(result)
    }

    /// Runs one data-changing statement in its own transaction and commits it.
    pub async fn execute_write(
        &self,
        connection: &ConnectionInput,
        sql: &str,
    ) -> Result<u64, String> {
        ensure_write_allowed(connection)?;
        let started = Instant::now();
        let rows = match self.get(connection).await? {
            DatabasePool::Postgres(pool) => {
                let mut tx = pool.begin().await.map_err(to_error)?;
                let rows = sqlx::query(sql)
                    .execute(&mut *tx)
                    .await
                    .map_err(to_error)?
                    .rows_affected();
                tx.commit().await.map_err(to_error)?;
                rows
            }
            DatabasePool::Mysql(pool) => {
                let mut tx = pool.begin().await.map_err(to_error)?;
                let rows = sqlx::query(sql)
                    .execute(&mut *tx)
                    .await
                    .map_err(to_error)?
                    .rows_affected();
                tx.commit().await.map_err(to_error)?;
                rows
            }
            DatabasePool::Sqlite(pool) => {
                let mut tx = pool.begin().await.map_err(to_error)?;
                sqlx::query("PRAGMA query_only = OFF")
                    .execute(&mut *tx)
                    .await
                    .map_err(to_error)?;
                let rows = sqlx::query(sql)
                    .execute(&mut *tx)
                    .await
                    .map_err(to_error)?
                    .rows_affected();
                tx.commit().await.map_err(to_error)?;
                rows
            }
        };
        log_slow("execute_write", started, sql);
        Ok(rows)
    }

    /// Runs a statement inside a transaction and commits only if it touched exactly one row.
    pub async fn execute_single_row(
        &self,
        connection: &ConnectionInput,
        sql: &str,
        values: &[Value],
    ) -> Result<u64, String> {
        ensure_write_allowed(connection)?;
        let started = Instant::now();
        let rows = match self.get(connection).await? {
            DatabasePool::Postgres(pool) => {
                let mut tx = pool.begin().await.map_err(to_error)?;
                let mut query = sqlx::query(sql);
                for value in values {
                    query = bind_pg(query, value);
                }
                let rows = query
                    .execute(&mut *tx)
                    .await
                    .map_err(to_error)?
                    .rows_affected();
                finish_single_row_tx(tx, rows).await?
            }
            DatabasePool::Mysql(pool) => {
                let mut tx = pool.begin().await.map_err(to_error)?;
                let mut query = sqlx::query(sql);
                for value in values {
                    query = bind_mysql(query, value);
                }
                let rows = query
                    .execute(&mut *tx)
                    .await
                    .map_err(to_error)?
                    .rows_affected();
                finish_single_row_tx(tx, rows).await?
            }
            DatabasePool::Sqlite(pool) => {
                let mut tx = pool.begin().await.map_err(to_error)?;
                let mut query = sqlx::query(sql);
                for value in values {
                    query = bind_sqlite(query, value);
                }
                let rows = query
                    .execute(&mut *tx)
                    .await
                    .map_err(to_error)?
                    .rows_affected();
                finish_single_row_tx(tx, rows).await?
            }
        };
        log_slow("execute_single_row", started, sql);
        Ok(rows)
    }

    /// Streams one query to a file, under the same read-only guard as `select_read_only`.
    pub async fn export_query(
        &self,
        connection: &ConnectionInput,
        sql: &str,
        path: &str,
        format: ExportFormat,
    ) -> Result<u64, String> {
        let started = Instant::now();
        let file = File::create(path)
            .await
            .map_err(|error| error.to_string())?;
        let mut writer = ExportWriter::new(BufWriter::new(file), format);

        let rows = match self.get(connection).await? {
            DatabasePool::Postgres(pool) => {
                let wrapped_sql = postgres_text_wrapped_query(sql);
                let mut tx = pool.begin_with("BEGIN READ ONLY").await.map_err(to_error)?;
                let mut rows = sqlx::query(&wrapped_sql).fetch(&mut *tx);
                let mut count = 0;
                while let Some(row) = rows.try_next().await.map_err(to_error)? {
                    writer.write_row(&pg_row_to_json(&row)?).await?;
                    count += 1;
                }
                count
            }
            DatabasePool::Mysql(pool) => {
                let mut tx = pool
                    .begin_with("START TRANSACTION READ ONLY")
                    .await
                    .map_err(to_error)?;
                let mut rows = sqlx::query(sql).fetch(&mut *tx);
                let mut count = 0;
                while let Some(row) = rows.try_next().await.map_err(to_error)? {
                    writer.write_row(&mysql_row_to_json(&row)?).await?;
                    count += 1;
                }
                count
            }
            DatabasePool::Sqlite(_) => {
                let pool = self.sqlite_reader(connection).await?;
                let mut rows = sqlx::query(sql).fetch(&pool);
                let mut count = 0;
                while let Some(row) = rows.try_next().await.map_err(to_error)? {
                    writer.write_row(&sqlite_row_to_json(&row)?).await?;
                    count += 1;
                }
                count
            }
        };

        writer.finish().await?;
        log_slow("export", started, sql);
        Ok(rows)
    }
}

struct ExportWriter {
    writer: BufWriter<File>,
    format: ExportFormat,
    columns: Vec<String>,
    rows: u64,
}

impl ExportWriter {
    fn new(writer: BufWriter<File>, format: ExportFormat) -> Self {
        Self {
            writer,
            format,
            columns: Vec::new(),
            rows: 0,
        }
    }

    async fn write_row(&mut self, row: &JsonRow) -> Result<(), String> {
        if self.columns.is_empty() {
            self.columns = row.keys().cloned().collect();
            self.write_header().await?;
        }

        match self.format {
            ExportFormat::Csv => self.write_csv_row(row).await?,
            ExportFormat::Json => self.write_json_row(row).await?,
            ExportFormat::Xls => self.write_xls_row(row).await?,
        }
        self.rows += 1;
        Ok(())
    }

    async fn write_header(&mut self) -> Result<(), String> {
        match self.format {
            ExportFormat::Csv => {
                let line = self
                    .columns
                    .iter()
                    .map(|column| escape_csv(column))
                    .collect::<Vec<_>>()
                    .join(",");
                self.write_line(&line).await
            }
            ExportFormat::Json => self.write_raw("[\n").await,
            ExportFormat::Xls => {
                self.write_raw("<!doctype html><html><head><meta charset=\"utf-8\" /></head><body><table><thead><tr>").await?;
                let header = self
                    .columns
                    .iter()
                    .map(|column| format!("<th>{}</th>", escape_html(column)))
                    .collect::<Vec<_>>()
                    .join("");
                self.write_raw(&header).await?;
                self.write_raw("</tr></thead><tbody>\n").await
            }
        }
    }

    async fn write_csv_row(&mut self, row: &JsonRow) -> Result<(), String> {
        let line = self
            .columns
            .iter()
            .map(|column| {
                escape_csv(&value_to_export_string(
                    row.get(column).unwrap_or(&Value::Null),
                ))
            })
            .collect::<Vec<_>>()
            .join(",");
        self.write_line(&line).await
    }

    async fn write_json_row(&mut self, row: &JsonRow) -> Result<(), String> {
        if self.rows > 0 {
            self.write_raw(",\n").await?;
        }
        self.write_raw(&serde_json::to_string(row).map_err(|error| error.to_string())?)
            .await
    }

    async fn write_xls_row(&mut self, row: &JsonRow) -> Result<(), String> {
        self.write_raw("<tr>").await?;
        let cells = self
            .columns
            .iter()
            .map(|column| {
                format!(
                    "<td>{}</td>",
                    escape_html(&value_to_export_string(
                        row.get(column).unwrap_or(&Value::Null)
                    ))
                )
            })
            .collect::<Vec<_>>()
            .join("");
        self.write_raw(&cells).await?;
        self.write_raw("</tr>\n").await
    }

    async fn finish(&mut self) -> Result<(), String> {
        if self.columns.is_empty() {
            match self.format {
                ExportFormat::Json => self.write_raw("[]").await?,
                ExportFormat::Xls => {
                    self.write_raw("<!doctype html><html><head><meta charset=\"utf-8\" /></head><body><table></table></body></html>").await?;
                }
                ExportFormat::Csv => {}
            }
        } else {
            match self.format {
                ExportFormat::Json => self.write_raw("\n]").await?,
                ExportFormat::Xls => self.write_raw("</tbody></table></body></html>").await?,
                ExportFormat::Csv => {}
            }
        }
        self.writer.flush().await.map_err(|error| error.to_string())
    }

    async fn write_line(&mut self, value: &str) -> Result<(), String> {
        self.write_raw(value).await?;
        self.write_raw("\n").await
    }

    async fn write_raw(&mut self, value: &str) -> Result<(), String> {
        self.writer
            .write_all(value.as_bytes())
            .await
            .map_err(|error| error.to_string())
    }
}

fn value_to_export_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        other => other.to_string(),
    }
}

fn escape_csv(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn log_slow(kind: &str, started: Instant, detail: &str) {
    let elapsed = started.elapsed();
    if elapsed.as_millis() >= 250 {
        let compact = detail
            .split_whitespace()
            .take(18)
            .collect::<Vec<_>>()
            .join(" ");
        eprintln!("[romeu-sql][db:{kind}] {}ms {compact}", elapsed.as_millis());
    }
}

/// Every write goes through here, so a production connection cannot be changed by a
/// caller that forgot to ask, the MCP server included.
fn ensure_write_allowed(connection: &ConnectionInput) -> Result<(), String> {
    if connection.production && !connection.write_confirmed {
        return Err(
            "This is a production connection: each write must be confirmed in Romeu SQL.".into(),
        );
    }
    Ok(())
}

fn postgres_text_wrapped_query(sql: &str) -> String {
    let trimmed = sql.trim();
    let first_word = trimmed
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if first_word != "select" && first_word != "with" {
        return trimmed.to_string();
    }

    // The line break keeps a trailing `--` comment from swallowing the closing parenthesis.
    format!("SELECT to_jsonb(row_data) AS row FROM ({trimmed}\n) AS row_data")
}

fn to_error(error: sqlx::Error) -> String {
    error.to_string()
}

async fn collect_limited<R, S>(
    mut stream: S,
    max_rows: usize,
    to_json: fn(&R) -> Result<JsonRow, String>,
) -> Result<(Vec<JsonRow>, bool), String>
where
    S: futures_util::Stream<Item = Result<R, sqlx::Error>> + Unpin,
{
    let mut rows = Vec::new();
    while let Some(row) = stream.try_next().await.map_err(to_error)? {
        if rows.len() == max_rows {
            return Ok((rows, true));
        }
        rows.push(to_json(&row)?);
    }
    Ok((rows, false))
}

async fn finish_single_row_tx<DB: sqlx::Database>(
    tx: sqlx::Transaction<'_, DB>,
    rows: u64,
) -> Result<u64, String> {
    if rows == 1 {
        tx.commit().await.map_err(to_error)?;
        return Ok(rows);
    }
    tx.rollback().await.map_err(to_error)?;
    if rows == 0 {
        Err(ROW_NOT_FOUND_ERROR.to_string())
    } else {
        Err(format!("{MULTIPLE_ROWS_ERROR_PREFIX}{rows}"))
    }
}

pub const ROW_NOT_FOUND_ERROR: &str = "ROMEU_ROW_NOT_FOUND";
pub const MULTIPLE_ROWS_ERROR_PREFIX: &str = "ROMEU_MULTIPLE_ROWS:";

fn bind_pg<'q>(
    query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    value: &'q Value,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    match value {
        Value::Null => query.bind(Option::<String>::None),
        Value::Bool(value) => query.bind(*value),
        Value::Number(value) if value.is_i64() => query.bind(value.as_i64()),
        Value::Number(value) if value.is_u64() => query.bind(value.as_u64().map(|v| v as i64)),
        Value::Number(value) => query.bind(value.as_f64()),
        Value::String(value) => query.bind(value),
        other => query.bind(other.to_string()),
    }
}

fn bind_mysql<'q>(
    query: sqlx::query::Query<'q, sqlx::MySql, sqlx::mysql::MySqlArguments>,
    value: &'q Value,
) -> sqlx::query::Query<'q, sqlx::MySql, sqlx::mysql::MySqlArguments> {
    match value {
        Value::Null => query.bind(Option::<String>::None),
        Value::Bool(value) => query.bind(*value),
        Value::Number(value) if value.is_i64() => query.bind(value.as_i64()),
        Value::Number(value) if value.is_u64() => query.bind(value.as_u64().map(|v| v as i64)),
        Value::Number(value) => query.bind(value.as_f64()),
        Value::String(value) => query.bind(value),
        other => query.bind(other.to_string()),
    }
}

fn bind_sqlite<'q>(
    query: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>,
    value: &'q Value,
) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>> {
    match value {
        Value::Null => query.bind(Option::<String>::None),
        Value::Bool(value) => query.bind(*value),
        Value::Number(value) if value.is_i64() => query.bind(value.as_i64()),
        Value::Number(value) if value.is_u64() => query.bind(value.as_u64().map(|v| v as i64)),
        Value::Number(value) => query.bind(value.as_f64()),
        Value::String(value) => query.bind(value),
        other => query.bind(other.to_string()),
    }
}

fn pg_row_to_json(row: &PgRow) -> Result<JsonRow, String> {
    if row.len() == 1 && row.column(0).name() == "row" {
        if let Ok(value) = row.try_get::<Json<Value>, _>(0) {
            if let Value::Object(map) = value.0 {
                return Ok(map.into_iter().collect());
            }
        }
    }

    let mut out = JsonRow::new();
    for (index, column) in row.columns().iter().enumerate() {
        out.insert(column.name().to_string(), pg_value(row, index)?);
    }
    Ok(out)
}

fn mysql_row_to_json(row: &MySqlRow) -> Result<JsonRow, String> {
    let mut out = JsonRow::new();
    for (index, column) in row.columns().iter().enumerate() {
        out.insert(column.name().to_string(), mysql_value(row, index)?);
    }
    Ok(out)
}

fn sqlite_row_to_json(row: &SqliteRow) -> Result<JsonRow, String> {
    let mut out = JsonRow::new();
    for (index, column) in row.columns().iter().enumerate() {
        out.insert(column.name().to_string(), sqlite_value(row, index)?);
    }
    Ok(out)
}

fn pg_value(row: &PgRow, index: usize) -> Result<Value, String> {
    if row.try_get_raw(index).map_err(to_error)?.is_null() {
        return Ok(Value::Null);
    }
    if let Ok(value) = row.try_get::<Json<Value>, _>(index) {
        return Ok(value.0);
    }
    if let Ok(value) = row.try_get::<Uuid, _>(index) {
        return Ok(Value::String(value.to_string()));
    }
    if let Ok(value) = row.try_get::<DateTime<Utc>, _>(index) {
        return Ok(Value::String(value.to_rfc3339()));
    }
    if let Ok(value) = row.try_get::<NaiveDateTime, _>(index) {
        return Ok(Value::String(value.to_string()));
    }
    if let Ok(value) = row.try_get::<NaiveDate, _>(index) {
        return Ok(Value::String(value.to_string()));
    }
    if let Ok(value) = row.try_get::<NaiveTime, _>(index) {
        return Ok(Value::String(value.to_string()));
    }
    if let Ok(value) = row.try_get::<Decimal, _>(index) {
        return Ok(value
            .to_string()
            .parse::<f64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::String(value.to_string())));
    }
    if let Ok(value) = row.try_get::<Vec<u8>, _>(index) {
        return Ok(Value::String(format!("<bytea {} bytes>", value.len())));
    }
    if let Ok(value) = row.try_get::<&str, _>(index) {
        return Ok(Value::String(value.to_string()));
    }
    if let Ok(value) = row.try_get::<String, _>(index) {
        return Ok(Value::String(value));
    }
    if let Ok(value) = row.try_get::<i64, _>(index) {
        return Ok(json!(value));
    }
    if let Ok(value) = row.try_get::<i32, _>(index) {
        return Ok(json!(value));
    }
    if let Ok(value) = row.try_get::<f64, _>(index) {
        return Ok(json!(value));
    }
    if let Ok(value) = row.try_get::<bool, _>(index) {
        return Ok(json!(value));
    }
    Ok(Value::String(format!(
        "<{}>",
        row.column(index).type_info().name()
    )))
}

fn mysql_value(row: &MySqlRow, index: usize) -> Result<Value, String> {
    if row.try_get_raw(index).map_err(to_error)?.is_null() {
        return Ok(Value::Null);
    }
    if let Ok(value) = row.try_get::<String, _>(index) {
        return Ok(Value::String(value));
    }
    if let Ok(value) = row.try_get::<i64, _>(index) {
        return Ok(json!(value));
    }
    if let Ok(value) = row.try_get::<i32, _>(index) {
        return Ok(json!(value));
    }
    if let Ok(value) = row.try_get::<f64, _>(index) {
        return Ok(json!(value));
    }
    if let Ok(value) = row.try_get::<bool, _>(index) {
        return Ok(json!(value));
    }
    Ok(Value::String(format!(
        "<{}>",
        row.column(index).type_info().name()
    )))
}

fn sqlite_value(row: &SqliteRow, index: usize) -> Result<Value, String> {
    if row.try_get_raw(index).map_err(to_error)?.is_null() {
        return Ok(Value::Null);
    }
    if let Ok(value) = row.try_get::<String, _>(index) {
        return Ok(Value::String(value));
    }
    if let Ok(value) = row.try_get::<i64, _>(index) {
        return Ok(json!(value));
    }
    if let Ok(value) = row.try_get::<f64, _>(index) {
        return Ok(json!(value));
    }
    if let Ok(value) = row.try_get::<bool, _>(index) {
        return Ok(json!(value));
    }
    Ok(Value::String(format!(
        "<{}>",
        row.column(index).type_info().name()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn postgres_connection_from_env() -> Option<ConnectionInput> {
        if std::env::var("ROMEU_SQL_TEST_POSTGRES").ok().as_deref() != Some("1") {
            return None;
        }

        Some(ConnectionInput {
            engine: DbEngine::Postgres,
            host: std::env::var("ROMEU_SQL_TEST_PG_HOST").unwrap_or_else(|_| "localhost".into()),
            port: std::env::var("ROMEU_SQL_TEST_PG_PORT").unwrap_or_else(|_| "5432".into()),
            database: std::env::var("ROMEU_SQL_TEST_PG_DATABASE")
                .unwrap_or_else(|_| "postgres".into()),
            username: std::env::var("ROMEU_SQL_TEST_PG_USERNAME")
                .unwrap_or_else(|_| "postgres".into()),
            password: Some(
                std::env::var("ROMEU_SQL_TEST_PG_PASSWORD").unwrap_or_else(|_| "postgres".into()),
            ),
            ssl_mode: None,
            ssl_root_cert: None,
            production: false,
            write_confirmed: false,
        })
    }

    async fn count_items(state: &DbPoolState, connection: &ConnectionInput) -> Value {
        let rows = state
            .select(
                connection,
                "SELECT COUNT(*) AS total FROM romeu_sql_ro_items",
            )
            .await
            .expect("count rows");
        rows[0]["total"].clone()
    }

    #[tokio::test]
    async fn sqlite_reads_cannot_write_and_leave_writes_working() {
        let dir = std::env::temp_dir();
        let id = Uuid::new_v4();
        let database = dir.join(format!("romeu-ro-{id}.db"));
        let export = dir.join(format!("romeu-ro-{id}.json"));
        File::create(&database).await.expect("create database file");
        let connection = ConnectionInput {
            engine: DbEngine::Sqlite,
            host: database.to_string_lossy().into_owned(),
            port: String::new(),
            database: String::new(),
            username: String::new(),
            password: None,
            ssl_mode: None,
            ssl_root_cert: None,
            production: false,
            write_confirmed: false,
        };
        let state = DbPoolState::new();
        let locked = ConnectionInput {
            production: true,
            ..connection.clone()
        };
        let create = "CREATE TABLE romeu_sql_ro_locked (id INT)";
        assert!(state.execute(&locked, create, &[]).await.is_err());
        assert!(state.execute_write(&locked, create).await.is_err());
        assert!(state
            .execute_single_row(&locked, create, &[])
            .await
            .is_err());
        let confirmed = ConnectionInput {
            write_confirmed: true,
            ..locked
        };
        assert!(state.execute(&confirmed, create, &[]).await.is_ok());

        for sql in [
            "CREATE TABLE romeu_sql_ro_items (id INT)",
            "INSERT INTO romeu_sql_ro_items VALUES (1), (2)",
        ] {
            state.execute(&connection, sql, &[]).await.expect(sql);
        }

        let write = "WITH x AS (SELECT 1) DELETE FROM romeu_sql_ro_items";
        assert!(state
            .select_read_only(&connection, write, usize::MAX)
            .await
            .is_err());
        assert!(state
            .export_query(
                &connection,
                write,
                &export.to_string_lossy(),
                ExportFormat::Json
            )
            .await
            .is_err());
        assert_eq!(count_items(&state, &connection).await, json!(2));

        state
            .execute(
                &connection,
                "INSERT INTO romeu_sql_ro_items VALUES (3)",
                &[],
            )
            .await
            .expect("writes still work after a read");
        let (rows, _) = state
            .select_read_only(&connection, "SELECT id FROM romeu_sql_ro_items", usize::MAX)
            .await
            .expect("read rows");
        assert_eq!(rows.len(), 3);

        state
            .execute(
                &connection,
                "CREATE TRIGGER on_item AFTER INSERT ON romeu_sql_ro_items BEGIN SELECT 1; END",
                &[],
            )
            .await
            .expect("create trigger");
        let triggers = triggers(&state, &connection, "romeu_sql_ro_items").await;
        assert_eq!(triggers.len(), 1);
        assert_eq!(triggers[0]["name"], json!("on_item"));
        assert!(triggers[0]["definition"]
            .as_str()
            .unwrap()
            .ends_with("SELECT 1; END"));

        for reader in state.sqlite_readers.read().await.values() {
            reader.close().await;
        }
        if let Ok(DatabasePool::Sqlite(pool)) = state.get(&connection).await {
            pool.close().await;
        }
        let _ = std::fs::remove_file(database);
        let _ = std::fs::remove_file(export);
    }

    #[tokio::test]
    async fn postgres_reports_who_blocks_a_migration_when_enabled() {
        let Some(connection) = postgres_connection_from_env() else {
            return;
        };
        let state = DbPoolState::new();
        let DatabasePool::Postgres(pool) = state.get(&connection).await.expect("pool") else {
            panic!("expected a postgres pool");
        };
        let table = format!("romeu_sql_lock_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE TABLE {table} (id INT)"))
            .execute(&pool)
            .await
            .expect("create table");

        let mut holder = pool.begin().await.expect("begin");
        let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *holder)
            .await
            .expect("pid");
        sqlx::query(&format!("SELECT * FROM {table}"))
            .execute(&mut *holder)
            .await
            .expect("read inside the transaction");

        let migration = tokio::spawn({
            let pool = pool.clone();
            let sql = format!("ALTER TABLE {table} ADD COLUMN name TEXT");
            async move { sqlx::query(&sql).execute(&pool).await }
        });

        let sql = crate::db::dialect::blocked_sessions(&connection).expect("sql");
        let mut waiting = None;
        for _ in 0..50 {
            let rows = state
                .select(&connection, &sql)
                .await
                .expect("blocked sessions");
            waiting = rows.iter().find(|row| row["lockTable"] == table).cloned();
            if waiting.is_some() {
                assert!(rows
                    .iter()
                    .any(|row| row["pid"] == holder_pid && row["state"] == "idle in transaction"));
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }

        holder.rollback().await.expect("rollback");
        migration.await.expect("join").expect("migration");
        sqlx::query(&format!("DROP TABLE {table}"))
            .execute(&pool)
            .await
            .expect("drop table");

        let waiting = waiting.expect("the migration should show up as blocked");
        assert_eq!(waiting["blockedBy"], json!([holder_pid]));
        assert_eq!(waiting["lockMode"], "AccessExclusiveLock");
        assert!(waiting["waitMs"].as_f64().is_some());
    }

    #[tokio::test]
    async fn postgres_reads_cannot_write_through_functions_when_enabled() {
        let Some(connection) = postgres_connection_from_env() else {
            return;
        };
        let state = DbPoolState::new();
        for sql in [
            "DROP TABLE IF EXISTS romeu_sql_ro_items",
            "CREATE TABLE romeu_sql_ro_items AS SELECT 1 AS id",
            "CREATE OR REPLACE FUNCTION romeu_sql_ro_wipe() RETURNS int LANGUAGE plpgsql AS 'BEGIN DELETE FROM romeu_sql_ro_items; RETURN 1; END'",
        ] {
            state.execute(&connection, sql, &[]).await.expect(sql);
        }

        let export = std::env::temp_dir().join(format!("romeu-ro-{}.json", Uuid::new_v4()));
        let write = "SELECT romeu_sql_ro_wipe()";
        let error = state
            .select_read_only(&connection, write, usize::MAX)
            .await
            .expect_err("the function must not write");
        assert!(error.contains("read-only transaction"), "{error}");
        assert!(state
            .export_query(
                &connection,
                write,
                &export.to_string_lossy(),
                ExportFormat::Json
            )
            .await
            .is_err());
        assert_eq!(count_items(&state, &connection).await, json!(1));

        let (rows, _) = state
            .select_read_only(
                &connection,
                "SELECT\n id FROM romeu_sql_ro_items -- note",
                usize::MAX,
            )
            .await
            .expect("line breaks and trailing comments work");
        assert_eq!(rows[0]["id"], json!(1));

        for sql in [
            "DROP FUNCTION romeu_sql_ro_wipe()",
            "DROP TABLE romeu_sql_ro_items",
        ] {
            state.execute(&connection, sql, &[]).await.expect(sql);
        }
        let _ = std::fs::remove_file(export);
    }

    #[tokio::test]
    async fn postgres_pool_executes_parameterized_crud_when_enabled() {
        let Some(connection) = postgres_connection_from_env() else {
            eprintln!(
                "skipping postgres integration test; set ROMEU_SQL_TEST_POSTGRES=1 to enable"
            );
            return;
        };

        let state = DbPoolState::new();
        state
            .execute(
                &connection,
                "CREATE TABLE IF NOT EXISTS romeu_sql_ci_items (id INT PRIMARY KEY, name TEXT NOT NULL, active BOOLEAN NOT NULL)",
                &[],
            )
            .await
            .expect("create test table");
        state
            .execute(&connection, "TRUNCATE TABLE romeu_sql_ci_items", &[])
            .await
            .expect("truncate test table");
        state
            .execute(
                &connection,
                "INSERT INTO romeu_sql_ci_items (id, name, active) VALUES ($1, $2, $3)",
                &[json!(1), json!("alpha"), json!(true)],
            )
            .await
            .expect("insert test row");

        let rows = state
            .select(
                &connection,
                "SELECT id, name, active FROM romeu_sql_ci_items WHERE id = 1",
            )
            .await
            .expect("select test row");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("id"), Some(&json!(1)));
        assert_eq!(rows[0].get("name"), Some(&json!("alpha")));
        assert_eq!(rows[0].get("active"), Some(&json!(true)));

        state
            .execute(&connection, "DROP TABLE romeu_sql_ci_items", &[])
            .await
            .expect("drop test table");
    }

    async fn triggers(
        state: &DbPoolState,
        connection: &ConnectionInput,
        table: &str,
    ) -> Vec<JsonRow> {
        let sql = dialect::list_triggers(connection, table).expect("supported engine");
        state.select(connection, &sql).await.expect("triggers")
    }

    #[tokio::test]
    async fn postgres_pool_lists_triggers_when_enabled() {
        let Some(admin) = postgres_connection_from_env() else {
            return;
        };
        let state = DbPoolState::new();
        let cleanup = ["DROP DATABASE IF EXISTS romeu_sql_triggers WITH (FORCE)"];
        run_all(&state, &admin, &cleanup).await;
        run_all(
            &state,
            &admin,
            &[
                "CREATE DATABASE romeu_sql_triggers",
                "ALTER DATABASE romeu_sql_triggers SET track_functions = 'pl'",
            ],
        )
        .await;
        let connection = ConnectionInput {
            database: "romeu_sql_triggers".into(),
            ..admin.clone()
        };
        run_all(
            &state,
            &connection,
            &[
                "CREATE TABLE \"o'rders\" (id INT PRIMARY KEY)",
                // A foreign key creates internal triggers on both tables; they must stay hidden.
                "CREATE TABLE lines (order_id INT REFERENCES \"o'rders\") PARTITION BY RANGE (order_id)",
                "CREATE TABLE lines_1 PARTITION OF lines FOR VALUES FROM (0) TO (100)",
                "CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'",
                "CREATE TRIGGER a_touch BEFORE INSERT OR UPDATE ON \"o'rders\" FOR EACH ROW EXECUTE FUNCTION touch()",
                "CREATE TRIGGER b_off AFTER TRUNCATE ON \"o'rders\" FOR EACH STATEMENT EXECUTE FUNCTION touch()",
                "ALTER TABLE \"o'rders\" DISABLE TRIGGER b_off",
                "CREATE TRIGGER c_lines AFTER DELETE ON lines FOR EACH ROW EXECUTE FUNCTION touch()",
                "INSERT INTO \"o'rders\" VALUES (1), (2)",
            ],
        )
        .await;

        let rows = triggers(&state, &connection, "o'rders").await;
        let field = |key: &str| rows.iter().map(|row| row[key].clone()).collect::<Vec<_>>();
        assert_eq!(field("name"), ["a_touch", "b_off"]);
        assert_eq!(field("timing"), ["BEFORE", "AFTER"]);
        assert_eq!(field("events"), ["INSERT, UPDATE", "TRUNCATE"]);
        assert_eq!(field("level"), ["row", "statement"]);
        assert_eq!(field("status"), ["enabled", "disabled"]);
        assert_eq!(field("functionTriggers"), [4, 4]);
        assert_eq!(rows[0]["functionName"], json!("public.touch"));
        assert_eq!(rows[0]["tracking"], json!("pl"));
        assert!(rows[0]["functionSource"]
            .as_str()
            .unwrap()
            .contains("RETURN NEW"));
        for table in ["lines", "lines_1"] {
            let rows = triggers(&state, &connection, table).await;
            assert_eq!(rows.len(), 1, "{table}");
            assert_eq!(rows[0]["name"], json!("c_lines"));
        }

        // The server reports the counters with a small delay.
        let mut counted = Value::Null;
        for _ in 0..50 {
            let row = triggers(&state, &connection, "o'rders").await.remove(0);
            counted = row["calls"].clone();
            if counted == json!(2) {
                assert!(row["totalMs"].is_number());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        assert_eq!(counted, json!(2));

        run_all(&state, &admin, &cleanup).await;
    }

    async fn run_all(state: &DbPoolState, connection: &ConnectionInput, statements: &[&str]) {
        for sql in statements {
            state.execute(connection, sql, &[]).await.expect(sql);
        }
    }

    /// Returns the permissions held on every object, then the ones held on some only.
    async fn role_permissions(
        state: &DbPoolState,
        connection: &ConnectionInput,
    ) -> (Vec<String>, Vec<String>) {
        let rows = state
            .role_permissions(connection, "romeu_sql_o'role", "")
            .await
            .expect("permissions");
        assert_eq!(rows.len(), 11, "every permission must be answered");
        let names = |key: &str| {
            let mut names: Vec<String> = rows
                .iter()
                .filter(|row| row[key] == json!(true))
                .map(|row| row["permission"].as_str().unwrap().to_string())
                .collect();
            names.sort();
            names
        };
        (names("granted"), names("partial"))
    }

    #[tokio::test]
    async fn postgres_pool_reads_back_role_permissions() {
        let Some(admin) = postgres_connection_from_env() else {
            return;
        };
        let state = DbPoolState::new();
        // Schema-wide grants would reach the other tests' tables, so this runs in its own database.
        let cleanup = [
            "DROP DATABASE IF EXISTS romeu_sql_roles WITH (FORCE)",
            "DROP ROLE IF EXISTS \"romeu_sql_o'role\"",
        ];
        run_all(&state, &admin, &cleanup).await;
        run_all(
            &state,
            &admin,
            &[
                "CREATE DATABASE romeu_sql_roles",
                "CREATE ROLE \"romeu_sql_o'role\"",
            ],
        )
        .await;
        let connection = ConnectionInput {
            database: "romeu_sql_roles".into(),
            ..admin.clone()
        };
        let none = Vec::<String>::new();

        run_all(
            &state,
            &connection,
            &[
                "CREATE TABLE first_items (id INT)",
                "GRANT CONNECT ON DATABASE romeu_sql_roles TO \"romeu_sql_o'role\"",
                "GRANT SELECT, DELETE ON ALL TABLES IN SCHEMA public TO \"romeu_sql_o'role\"",
                // No sequence exists, so only the default privileges can hold this one.
                "ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT USAGE, SELECT, UPDATE ON SEQUENCES TO \"romeu_sql_o'role\"",
            ],
        )
        .await;
        let (granted, partial) = role_permissions(&state, &connection).await;
        assert_eq!(granted, ["connect", "delete", "select", "sequences"]);
        assert_eq!(partial, none);

        run_all(
            &state,
            &connection,
            &[
                "REVOKE DELETE ON ALL TABLES IN SCHEMA public FROM \"romeu_sql_o'role\"",
                "CREATE TABLE second_items (id INT)",
            ],
        )
        .await;
        let (granted, partial) = role_permissions(&state, &connection).await;
        assert_eq!(granted, ["connect", "sequences"]);
        assert_eq!(partial, ["select"]);

        run_all(&state, &admin, &cleanup).await;
    }

    #[tokio::test]
    async fn mysql_pool_reads_back_role_permissions_when_enabled() {
        let Ok(port) = std::env::var("ROMEU_SQL_TEST_MYSQL_PORT") else {
            return;
        };
        let admin = ConnectionInput {
            engine: DbEngine::Mysql,
            host: "127.0.0.1".into(),
            port,
            database: "mysql".into(),
            username: "root".into(),
            password: Some("root".into()),
            ssl_mode: None,
            ssl_root_cert: None,
            production: false,
            write_confirmed: false,
        };
        let state = DbPoolState::new();
        let cleanup = [
            "DROP DATABASE IF EXISTS romeu_sql_roles",
            r"DROP USER IF EXISTS 'romeu_o''r\\ole'@'%'",
        ];
        run_all(&state, &admin, &cleanup).await;
        run_all(
            &state,
            &admin,
            &[
                "CREATE DATABASE romeu_sql_roles",
                r"CREATE USER 'romeu_o''r\\ole'@'%' IDENTIFIED BY 'x'",
            ],
        )
        .await;
        let connection = ConnectionInput {
            database: "romeu_sql_roles".into(),
            ..admin.clone()
        };
        let read = || async {
            let rows = state
                .role_permissions(&connection, r"romeu_o'r\ole", "%")
                .await
                .expect("permissions");
            assert_eq!(rows.len(), 7, "every permission must be answered");
            let names = |key: &str| {
                let mut names: Vec<String> = rows
                    .iter()
                    .filter(|row| row[key] == json!(1))
                    .map(|row| row["permission"].as_str().unwrap().to_string())
                    .collect();
                names.sort();
                names
            };
            let scope = rows[0]["scope"].as_str().unwrap().to_string();
            (names("granted"), names("global"), scope)
        };
        let none = Vec::<String>::new();

        let escaped = r"romeu\_sql\_roles";
        assert_eq!(read().await, (none.clone(), none, escaped.to_string()));

        run_all(
            &state,
            &connection,
            &[
                r"GRANT SELECT, DELETE ON `romeu_sql_roles`.* TO 'romeu_o''r\\ole'@'%'",
                r"GRANT INSERT ON *.* TO 'romeu_o''r\\ole'@'%'",
            ],
        )
        .await;
        let (granted, global, scope) = read().await;
        assert_eq!(granted, ["delete", "select"]);
        assert_eq!(global, ["insert"]);
        assert_eq!(scope, "romeu_sql_roles");

        // Leaving admin must keep what was granted on this database.
        run_all(
            &state,
            &connection,
            &[
                r"REVOKE DELETE ON `romeu_sql_roles`.* FROM 'romeu_o''r\\ole'@'%'",
                r"GRANT ALL PRIVILEGES ON *.* TO 'romeu_o''r\\ole'@'%' WITH GRANT OPTION",
            ],
        )
        .await;
        let sql = crate::db::dialect::list_global_privileges(&connection, r"romeu_o'r\ole", "%")
            .expect("mysql is supported");
        let privileges: Vec<String> = state
            .select(&connection, &sql)
            .await
            .expect("global privileges")
            .iter()
            .map(|row| row["privilege"].as_str().unwrap().to_string())
            .collect();
        let revoke = format!(
            r"REVOKE {} ON *.* FROM 'romeu_o''r\\ole'@'%'",
            privileges.join(", ")
        );
        run_all(
            &state,
            &connection,
            &[
                &revoke,
                r"REVOKE GRANT OPTION ON *.* FROM 'romeu_o''r\\ole'@'%'",
            ],
        )
        .await;
        let (granted, global, _) = read().await;
        assert_eq!(granted, ["select"]);
        assert!(global.is_empty());

        // The escaped entry hides the other one on the server, so it is the one to show.
        run_all(
            &state,
            &connection,
            &[r"GRANT UPDATE ON `romeu\_sql\_roles`.* TO 'romeu_o''r\\ole'@'%'"],
        )
        .await;
        let (granted, _, scope) = read().await;
        assert_eq!(granted, ["update"]);
        assert_eq!(scope, escaped);

        // MariaDB does not have this setting. Where it is on, only the plain name works.
        let has_setting = !state
            .select(&connection, dialect::MYSQL_PARTIAL_REVOKES)
            .await
            .expect("setting")
            .is_empty();
        if has_setting {
            run_all(&state, &admin, &["SET GLOBAL partial_revokes = ON"]).await;
            let (granted, _, scope) = read().await;
            run_all(&state, &admin, &["SET GLOBAL partial_revokes = OFF"]).await;
            assert_eq!(granted, ["select"]);
            assert_eq!(scope, "romeu_sql_roles");
        }

        // The app sends statements prepared, and the server refuses CREATE TRIGGER that way.
        let Ok(DatabasePool::Mysql(pool)) = state.get(&connection).await else {
            panic!("mysql pool");
        };
        run_all(&state, &connection, &["CREATE TABLE `it's` (id INT)"]).await;
        for sql in [
            "CREATE TRIGGER `on``item` BEFORE INSERT ON `it's` FOR EACH ROW BEGIN SET NEW.id = 2; END",
            "CREATE TRIGGER after_item AFTER DELETE ON `it's` FOR EACH ROW SET @x = 1",
        ] {
            sqlx::raw_sql(sql).execute(&pool).await.expect(sql);
        }
        let rows = triggers(&state, &connection, "it's").await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["name"], json!("on`item"));
        assert_eq!(rows[0]["timing"], json!("BEFORE"));
        assert_eq!(rows[0]["events"], json!("INSERT"));
        assert_eq!(
            rows[0]["definition"],
            json!("CREATE TRIGGER `on``item` BEFORE INSERT ON `it's` FOR EACH ROW BEGIN SET NEW.id = 2; END")
        );
        assert_eq!(rows[1]["events"], json!("DELETE"));

        let users = crate::db::dialect::list_cluster_users(&connection);
        let users = state.select(&connection, &users).await.expect("users");
        assert!(users
            .iter()
            .any(|row| row["name"] == json!(r"romeu_o'r\ole") && row["role"] == json!("%")));

        let permissions = crate::db::dialect::list_cluster_permissions(&connection);
        let permissions = state
            .select(&connection, &permissions)
            .await
            .expect("permission list");
        assert!(permissions
            .iter()
            .any(|row| row["principal"] == json!(r"'romeu_o'r\ole'@'%'")));

        run_all(&state, &admin, &cleanup).await;
    }
}
