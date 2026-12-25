use super::dialect;
use super::pool::DbPoolState;
use super::types::{
    BenchmarkAnalyzeResult, BenchmarkNote, BenchmarkProgress, BenchmarkTableResult,
    ClusterPermissionInfo, ClusterUserInfo, ColumnInfo, ConnectionInput, DbEngine,
    DeleteCascadeImpact, ExportFormat, ExportResult, ForeignKeyInfo, IndexInfo, JsonRow,
    RolePermissionInfo, RowQueryOptions, SchemaDiagramColumn, SchemaDiagramForeignKey,
    SchemaDiagramMetadata, SlowQueries, SlowQueryOrder, SlowQueryStatus, TableInfo,
};
use crate::mcp::validate_read_only_sql;
use futures_util::future::join_all;
use futures_util::{stream, StreamExt};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::time::{Duration, Instant};
use tauri::ipc::Channel;
use tauri::State;
use tokio::time::timeout;

type DbResult<T> = Result<T, String>;
const DEFAULT_QUERY_TIMEOUT_MS: u64 = 60_000;
const MIN_QUERY_TIMEOUT_MS: u64 = 1_000;
const MAX_QUERY_TIMEOUT_MS: u64 = 600_000;
const BENCHMARK_SCAN_ROWS: i64 = 10_000;
const BENCHMARK_TABLE_QUERY_TIMEOUT_MS: u64 = 10_000;
// Below the pool size, so the UI can still query during a run.
const BENCHMARK_CONCURRENCY: usize = 3;
const BENCHMARK_LATENCY_ROUNDS: usize = 3;

fn normalized_timeout_ms(query_timeout_ms: Option<u64>) -> u64 {
    query_timeout_ms
        .unwrap_or(DEFAULT_QUERY_TIMEOUT_MS)
        .clamp(MIN_QUERY_TIMEOUT_MS, MAX_QUERY_TIMEOUT_MS)
}

pub(crate) async fn with_query_timeout<T, F>(
    query_timeout_ms: Option<u64>,
    future: F,
) -> DbResult<T>
where
    F: Future<Output = DbResult<T>>,
{
    let ms = normalized_timeout_ms(query_timeout_ms);
    match timeout(Duration::from_millis(ms), future).await {
        Ok(result) => result,
        Err(_) => Err(format!("Query timed out after {ms} ms")),
    }
}

#[tauri::command]
pub async fn db_test_connection(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
) -> DbResult<()> {
    let sql = match connection.engine {
        super::types::DbEngine::Postgres | super::types::DbEngine::Mysql => "SELECT 1 as ok",
        super::types::DbEngine::Sqlite => "SELECT 1 as ok",
        super::types::DbEngine::Sqlserver => {
            return Err("SQL Server is not supported by the Rust database backend yet.".into())
        }
    };
    with_query_timeout(query_timeout_ms, async {
        state.select(&connection, sql).await?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn db_list_databases(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
) -> DbResult<Vec<String>> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .select(&connection, &dialect::list_databases(&connection))
            .await?;
        Ok(names_from(
            &rows,
            &["name", "datname", "Database"],
            &connection.database,
        ))
    })
    .await
}

#[tauri::command]
pub async fn db_list_tables(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
) -> DbResult<Vec<TableInfo>> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .select(&connection, &dialect::list_tables(&connection))
            .await?;
        Ok(tables_from_rows(&rows))
    })
    .await
}

pub(crate) fn tables_from_rows(rows: &[JsonRow]) -> Vec<TableInfo> {
    rows.iter()
        .map(|row| {
            let name = row
                .get("name")
                .or_else(|| row.get("TABLE_NAME"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let table_type = row
                .get("type")
                .or_else(|| row.get("TABLE_TYPE"))
                .and_then(|v| v.as_str())
                .map(|t| {
                    if t.eq_ignore_ascii_case("view") {
                        "view".to_string()
                    } else {
                        "table".to_string()
                    }
                })
                .unwrap_or_else(|| "table".to_string());
            TableInfo {
                name,
                table_type,
                estimated_rows: None,
                total_bytes: None,
                reads: None,
                writes: None,
            }
        })
        .collect()
}

#[tauri::command]
pub async fn db_list_table_stats(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
) -> DbResult<Vec<TableInfo>> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .select(&connection, &dialect::list_table_stats(&connection))
            .await?;
        Ok(rows.iter().map(normalize_table_stats).collect())
    })
    .await
}

#[tauri::command]
pub async fn db_database_activity(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
) -> DbResult<Option<JsonRow>> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::database_activity(&connection)?;
        Ok(state.select(&connection, &sql).await?.into_iter().next())
    })
    .await
}

#[tauri::command]
pub async fn db_table_metrics(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
) -> DbResult<Vec<JsonRow>> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::table_metrics(&connection)?;
        state.select(&connection, &sql).await
    })
    .await
}

#[tauri::command]
pub async fn db_blocked_sessions(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
) -> DbResult<Vec<JsonRow>> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::blocked_sessions(&connection)?;
        state.select(&connection, &sql).await
    })
    .await
}

#[tauri::command]
pub async fn db_slow_queries(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    order: SlowQueryOrder,
) -> DbResult<SlowQueries> {
    with_query_timeout(
        query_timeout_ms,
        load_slow_queries(&state, &connection, order),
    )
    .await
}

async fn load_slow_queries(
    state: &DbPoolState,
    connection: &ConnectionInput,
    order: SlowQueryOrder,
) -> DbResult<SlowQueries> {
    let support_sql = dialect::slow_query_support(connection)?;
    let support = state
        .select(connection, &support_sql)
        .await?
        .into_iter()
        .next()
        .unwrap_or_default();
    let flag = |key: &str| support.get(key).and_then(Value::as_bool).unwrap_or(false);
    let preloaded = support
        .get("preload")
        .and_then(Value::as_str)
        .map(|libraries| libraries.contains("pg_stat_statements"));
    let without_rows = |status| SlowQueries {
        status,
        preloaded,
        rows: Vec::new(),
    };

    let Some(schema) = support.get("schema").and_then(Value::as_str) else {
        return Ok(without_rows(if flag("available") {
            SlowQueryStatus::NotInstalled
        } else {
            SlowQueryStatus::Unavailable
        }));
    };
    let sql = dialect::slow_queries(schema, flag("hasExecTime"), order);
    match state.select(connection, &sql).await {
        Ok(rows) => Ok(SlowQueries {
            status: SlowQueryStatus::Ready,
            preloaded,
            rows,
        }),
        Err(error) if error.contains("shared_preload_libraries") => {
            Ok(without_rows(SlowQueryStatus::NotLoaded))
        }
        Err(error) => Err(error),
    }
}

#[tauri::command]
pub async fn db_diagnose_table(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
) -> DbResult<Option<JsonRow>> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::diagnose_table(&connection, &table_name)?;
        Ok(state.select(&connection, &sql).await?.into_iter().next())
    })
    .await
}

#[tauri::command]
pub async fn db_database_size(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
) -> DbResult<i64> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .select(&connection, &dialect::database_size(&connection))
            .await?;
        Ok(rows.first().and_then(first_number).unwrap_or(0))
    })
    .await
}

#[tauri::command]
pub async fn db_benchmark_analyze(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    on_progress: Channel<BenchmarkProgress>,
) -> DbResult<BenchmarkAnalyzeResult> {
    run_benchmark(
        state.inner().clone(),
        connection,
        query_timeout_ms,
        move |progress| {
            let _ = on_progress.send(progress);
        },
    )
    .await
}

/// Timeouts apply to each query, not to the whole run: a database with hundreds
/// of tables cannot finish within a single query timeout.
async fn run_benchmark(
    state: DbPoolState,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    on_progress: impl Fn(BenchmarkProgress),
) -> DbResult<BenchmarkAnalyzeResult> {
    let started = Instant::now();
    let stats_sql = dialect::list_table_stats(&connection);
    let index_sql = dialect::list_index_counts(&connection);
    let (stats_rows, index_rows) = tokio::try_join!(
        with_query_timeout(query_timeout_ms, state.select(&connection, &stats_sql)),
        with_query_timeout(query_timeout_ms, state.select(&connection, &index_sql)),
    )?;
    let index_counts = index_rows
        .iter()
        .map(|row| {
            (
                get_string(row, &["tableName"]),
                get_number(row, &["indexCount"]).unwrap_or(0),
            )
        })
        .collect::<HashMap<_, _>>();
    let stats = stats_rows
        .iter()
        .map(normalize_table_stats)
        .filter(|table| !table.table_type.contains("view"))
        .collect::<Vec<_>>();

    let total = stats.len();
    let table_timeout_ms =
        normalized_timeout_ms(query_timeout_ms).min(BENCHMARK_TABLE_QUERY_TIMEOUT_MS);
    on_progress(BenchmarkProgress { done: 0, total });
    let latency_ms = measure_latency(&state, &connection, table_timeout_ms).await?;

    let mut pending = stream::iter(stats.into_iter().map(|table| {
        let index_count = index_counts.get(&table.name).copied().unwrap_or(0);
        benchmark_table(
            state.clone(),
            connection.clone(),
            table,
            index_count,
            table_timeout_ms,
            latency_ms,
        )
    }))
    .buffer_unordered(BENCHMARK_CONCURRENCY);

    let mut tables = Vec::with_capacity(total);
    while let Some(result) = pending.next().await {
        tables.push(result);
        on_progress(BenchmarkProgress {
            done: tables.len(),
            total,
        });
    }

    tables.sort_by(|left, right| {
        left.score
            .cmp(&right.score)
            .then_with(|| right.total_ms.total_cmp(&left.total_ms))
    });

    let average_score = if tables.is_empty() {
        0
    } else {
        tables.iter().map(|table| table.score).sum::<i64>() / tables.len() as i64
    };
    let slowest_table = tables
        .iter()
        .max_by(|left, right| left.total_ms.total_cmp(&right.total_ms))
        .map(|table| table.table_name.clone());

    Ok(BenchmarkAnalyzeResult {
        database: connection.database.clone(),
        table_count: tables.len() as i64,
        average_score,
        slowest_table,
        latency_ms,
        total_ms: started.elapsed().as_secs_f64() * 1000.0,
        tables,
    })
}

/// Median time of an empty query at the benchmark's own concurrency. On a remote
/// database this is mostly network time, which says nothing about the tables.
async fn measure_latency(
    state: &DbPoolState,
    connection: &ConnectionInput,
    timeout_ms: u64,
) -> DbResult<f64> {
    let mut samples = Vec::new();
    // Round 0 only opens the connections, so no table pays for the handshake.
    for round in 0..=BENCHMARK_LATENCY_ROUNDS {
        let probes = (0..BENCHMARK_CONCURRENCY).map(|slot| async move {
            let sql = dialect::latency_probe(round * BENCHMARK_CONCURRENCY + slot);
            timed_select(state, connection, &sql, timeout_ms).await
        });
        for (elapsed_ms, error) in join_all(probes).await {
            if let Some(error) = error {
                return Err(error);
            }
            if round > 0 {
                samples.push(elapsed_ms);
            }
        }
    }
    samples.sort_by(f64::total_cmp);
    Ok(samples[samples.len() / 2])
}

async fn benchmark_table(
    state: DbPoolState,
    connection: ConnectionInput,
    table: TableInfo,
    index_count: i64,
    timeout_ms: u64,
    latency_ms: f64,
) -> BenchmarkTableResult {
    let mut notes = Vec::new();
    let mut note = |code, detail| notes.push(BenchmarkNote { code, detail });

    let count_sql = dialect::bounded_scan(&connection, &table.name, BENCHMARK_SCAN_ROWS);
    let (count_ms, count_error) = timed_select(&state, &connection, &count_sql, timeout_ms).await;

    let (sample_ms, sample_error) =
        match dialect::select_rows(&connection, &table.name, 25, 0, None, None) {
            Ok(sql) => timed_select(&state, &connection, &sql, timeout_ms).await,
            Err(error) => (0.0, Some(error)),
        };
    let count_ms = (count_ms - latency_ms).max(0.0);
    let sample_ms = (sample_ms - latency_ms).max(0.0);

    if let Some(error) = &count_error {
        note("scan_failed", Some(error.clone()));
    }
    if let Some(error) = &sample_error {
        note("sample_failed", Some(error.clone()));
    }
    if index_count == 0 && table.estimated_rows.unwrap_or_default() > 10_000 {
        note("no_index", None);
    }
    if count_error.is_none() && count_ms > 750.0 {
        note("slow_scan", None);
    }
    if sample_error.is_none() && sample_ms > 250.0 {
        note("slow_sample", None);
    }

    // A failed query gets the full penalty instead of looking instantaneous.
    let score = table_score(
        table.estimated_rows,
        index_count,
        if count_error.is_some() {
            f64::INFINITY
        } else {
            count_ms
        },
        if sample_error.is_some() {
            f64::INFINITY
        } else {
            sample_ms
        },
    );
    BenchmarkTableResult {
        table_name: table.name,
        estimated_rows: table.estimated_rows,
        total_bytes: table.total_bytes,
        index_count,
        count_ms,
        sample_ms,
        total_ms: count_ms + sample_ms,
        score,
        grade: score_grade(score),
        notes,
    }
}

async fn timed_select(
    state: &DbPoolState,
    connection: &ConnectionInput,
    sql: &str,
    timeout_ms: u64,
) -> (f64, Option<String>) {
    let started = Instant::now();
    let error = with_query_timeout(Some(timeout_ms), state.select(connection, sql))
        .await
        .err();
    (started.elapsed().as_secs_f64() * 1000.0, error)
}

#[tauri::command]
pub async fn db_list_cluster_users(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
) -> DbResult<Vec<ClusterUserInfo>> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .select(&connection, &dialect::list_cluster_users(&connection))
            .await?;
        Ok(rows.iter().map(normalize_cluster_user).collect())
    })
    .await
}

#[tauri::command]
pub async fn db_list_cluster_permissions(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
) -> DbResult<Vec<ClusterPermissionInfo>> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .select(&connection, &dialect::list_cluster_permissions(&connection))
            .await?;
        Ok(rows.iter().map(normalize_cluster_permission).collect())
    })
    .await
}

#[tauri::command]
pub async fn db_list_role_permissions(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    role_name: String,
    host: String,
) -> DbResult<Vec<RolePermissionInfo>> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .role_permissions(&connection, &role_name, &host)
            .await?;
        Ok(rows.iter().map(normalize_role_permission).collect())
    })
    .await
}

#[tauri::command]
pub async fn db_list_global_privileges(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    user: String,
    host: String,
) -> DbResult<Vec<String>> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .select(
                &connection,
                &dialect::list_global_privileges(&connection, &user, &host)?,
            )
            .await?;
        Ok(rows
            .iter()
            .map(|row| get_string(row, &["privilege"]))
            .collect())
    })
    .await
}

#[tauri::command]
pub async fn db_select_rows_page(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
    limit: i64,
    offset: i64,
    where_clause: Option<String>,
    options: Option<RowQueryOptions>,
) -> DbResult<Vec<JsonRow>> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::select_rows(
            &connection,
            &table_name,
            limit,
            offset,
            where_clause.as_deref(),
            options.as_ref(),
        )?;
        state.select(&connection, &sql).await
    })
    .await
}

#[tauri::command]
pub async fn db_count_rows(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
    where_clause: Option<String>,
) -> DbResult<i64> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::count_rows(&connection, &table_name, where_clause.as_deref())?;
        let rows = state.select(&connection, &sql).await?;
        Ok(rows.first().and_then(first_number).unwrap_or(0))
    })
    .await
}

#[tauri::command]
pub async fn db_explain_rows(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
    where_clause: Option<String>,
) -> DbResult<Vec<JsonRow>> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::explain_rows(&connection, &table_name, where_clause.as_deref())?;
        state.select(&connection, &sql).await
    })
    .await
}

#[tauri::command]
pub async fn db_list_columns(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
) -> DbResult<Vec<ColumnInfo>> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .select(
                &connection,
                &dialect::list_columns(&connection, &table_name),
            )
            .await?;
        Ok(rows.iter().map(normalize_column).collect())
    })
    .await
}

#[tauri::command]
pub async fn db_list_foreign_keys(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
) -> DbResult<Vec<ForeignKeyInfo>> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .select(
                &connection,
                &dialect::list_foreign_keys(&connection, &table_name),
            )
            .await?;
        Ok(rows.iter().map(normalize_foreign_key).collect())
    })
    .await
}

#[tauri::command]
pub async fn db_load_schema_diagram(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
) -> DbResult<SchemaDiagramMetadata> {
    with_query_timeout(query_timeout_ms, async {
        let columns_sql = dialect::list_schema_diagram_columns(&connection);
        let foreign_keys_sql = dialect::list_schema_diagram_foreign_keys(&connection);
        let (column_rows, foreign_key_rows) = tokio::try_join!(
            state.select(&connection, &columns_sql),
            state.select(&connection, &foreign_keys_sql),
        )?;

        Ok(SchemaDiagramMetadata {
            columns: column_rows
                .iter()
                .map(|row| SchemaDiagramColumn {
                    table_name: get_string(row, &["tableName", "table_name", "TABLE_NAME"]),
                    column: normalize_column(row),
                })
                .filter(|column| !column.table_name.is_empty())
                .collect(),
            foreign_keys: foreign_key_rows
                .iter()
                .map(|row| SchemaDiagramForeignKey {
                    source_table: get_string(row, &["sourceTable", "source_table", "TABLE_NAME"]),
                    foreign_key: normalize_foreign_key(row),
                })
                .filter(|foreign_key| !foreign_key.source_table.is_empty())
                .collect(),
        })
    })
    .await
}

#[tauri::command]
pub async fn db_list_indexes(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
) -> DbResult<Vec<IndexInfo>> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .select(
                &connection,
                &dialect::list_indexes(&connection, &table_name),
            )
            .await?;
        Ok(rows.iter().map(normalize_index).collect())
    })
    .await
}

#[tauri::command]
pub async fn db_list_triggers(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
) -> DbResult<Vec<JsonRow>> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::list_triggers(&connection, &table_name)?;
        state.select(&connection, &sql).await
    })
    .await
}

#[tauri::command]
pub async fn db_list_delete_cascade_impacts(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
) -> DbResult<Vec<DeleteCascadeImpact>> {
    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .select(
                &connection,
                &dialect::list_delete_cascade_impacts(&connection, &table_name),
            )
            .await?;
        Ok(rows.iter().map(normalize_delete_cascade_impact).collect())
    })
    .await
}

#[tauri::command]
pub async fn db_execute_sql(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    query: String,
) -> DbResult<String> {
    with_query_timeout(query_timeout_ms, async {
        let statements = split_sql_statements(&query);
        if statements.is_empty() {
            return Err("No SQL statement to execute.".into());
        }
        for statement in statements {
            state.execute(&connection, &statement, &[]).await?;
        }
        Ok(query)
    })
    .await
}

fn split_sql_statements(sql: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut chars = sql.chars().peekable();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;

    while let Some(ch) = chars.next() {
        if in_line_comment {
            current.push(ch);
            if ch == '\n' {
                in_line_comment = false;
            }
            continue;
        }

        if in_block_comment {
            current.push(ch);
            if ch == '*' && chars.peek() == Some(&'/') {
                current.push('/');
                chars.next();
                in_block_comment = false;
            }
            continue;
        }

        if in_single_quote {
            current.push(ch);
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    current.push('\'');
                    chars.next();
                } else {
                    in_single_quote = false;
                }
            }
            continue;
        }

        if in_double_quote {
            current.push(ch);
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    current.push('"');
                    chars.next();
                } else {
                    in_double_quote = false;
                }
            }
            continue;
        }

        match ch {
            '\'' => {
                in_single_quote = true;
                current.push(ch);
            }
            '"' => {
                in_double_quote = true;
                current.push(ch);
            }
            '-' if chars.peek() == Some(&'-') => {
                current.push(ch);
                current.push('-');
                chars.next();
                in_line_comment = true;
            }
            '/' if chars.peek() == Some(&'*') => {
                current.push(ch);
                current.push('*');
                chars.next();
                in_block_comment = true;
            }
            ';' => {
                let statement = current.trim();
                if !statement.is_empty() {
                    statements.push(statement.to_string());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }

    let statement = current.trim();
    if !statement.is_empty() {
        statements.push(statement.to_string());
    }

    statements
}

const WRITE_HINT: &str = "To change data, use the SQL console.";

#[tauri::command]
pub async fn db_select_query(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    query: String,
) -> DbResult<Vec<JsonRow>> {
    let statement = validate_read_only_sql(&query, connection.engine, WRITE_HINT)?;
    with_query_timeout(query_timeout_ms, async {
        let (rows, _) = state
            .select_read_only(&connection, &statement, usize::MAX)
            .await?;
        Ok(rows)
    })
    .await
}

#[tauri::command]
pub async fn db_export_query(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    query: String,
    path: String,
    format: ExportFormat,
) -> DbResult<ExportResult> {
    let statement = validate_read_only_sql(&query, connection.engine, WRITE_HINT)?;

    with_query_timeout(query_timeout_ms, async {
        let rows = state
            .export_query(&connection, &statement, &path, format)
            .await?;
        Ok(ExportResult { path, rows })
    })
    .await
}

#[tauri::command]
pub async fn db_insert_row(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
    data: BTreeMap<String, Value>,
) -> DbResult<String> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::insert_row(&connection, &table_name, &data);
        let values = data.values().map(bind_value).collect::<Vec<_>>();
        state.execute(&connection, &sql, &values).await?;
        Ok(sql)
    })
    .await
}

#[tauri::command]
pub async fn db_update_row(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
    original: BTreeMap<String, Value>,
    next: BTreeMap<String, Value>,
) -> DbResult<String> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::update_row(&connection, &table_name, &original, &next);
        let mut values = next.values().map(bind_value).collect::<Vec<_>>();
        values.extend(
            original
                .values()
                .filter(|value| !value.is_null())
                .map(|value| match connection.engine {
                    DbEngine::Postgres => Value::String(original_value_to_text(value)),
                    _ => value.clone(),
                }),
        );
        state.execute_single_row(&connection, &sql, &values).await?;
        Ok(sql)
    })
    .await
}

fn bind_value(value: &Value) -> Value {
    value
        .get("value")
        .filter(|_| value.get("__romeuSqlEnum").is_some() || value.get("__romeuSqlType").is_some())
        .cloned()
        .unwrap_or_else(|| value.clone())
}

fn original_value_to_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        other => other.to_string(),
    }
}

#[tauri::command]
pub async fn db_delete_row(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    table_name: String,
    row: BTreeMap<String, Value>,
) -> DbResult<String> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::delete_row(&connection, &table_name, &row);
        let values = row
            .values()
            .filter(|value| !value.is_null())
            .cloned()
            .collect::<Vec<_>>();
        state.execute(&connection, &sql, &values).await?;
        Ok(sql)
    })
    .await
}

#[tauri::command]
pub async fn db_create_table(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    query: String,
) -> DbResult<()> {
    with_query_timeout(query_timeout_ms, async {
        state.execute(&connection, &query, &[]).await?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn db_create_database(
    state: State<'_, DbPoolState>,
    connection: ConnectionInput,
    query_timeout_ms: Option<u64>,
    name: String,
) -> DbResult<()> {
    with_query_timeout(query_timeout_ms, async {
        let sql = dialect::create_database(&connection, &name);
        state.execute(&connection, &sql, &[]).await?;
        Ok(())
    })
    .await
}

pub(crate) fn names_from(rows: &[JsonRow], keys: &[&str], fallback: &str) -> Vec<String> {
    let names = rows
        .iter()
        .filter_map(|row| {
            keys.iter()
                .find_map(|key| row.get(*key))
                .or_else(|| row.values().next())
                .and_then(value_to_string)
        })
        .collect::<Vec<_>>();
    if names.is_empty() && !fallback.is_empty() {
        vec![fallback.to_string()]
    } else {
        names
    }
}

pub(crate) fn normalize_column(row: &JsonRow) -> ColumnInfo {
    let default_value = get_value(row, &["defaultValue", "Default", "COLUMN_DEFAULT"]);
    let is_primary_key = get_bool(row, &["isPrimaryKey", "is_primary_key"]).unwrap_or(false)
        || number_eq(row.get("pk"), 1)
        || string_eq(row.get("Key"), "PRI")
        || number_eq(row.get("is_identity"), 1)
        || default_value
            .as_ref()
            .and_then(value_to_string)
            .is_some_and(|value| value.to_ascii_lowercase().contains("nextval"));

    ColumnInfo {
        name: get_string(row, &["name", "column_name", "Field", "COLUMN_NAME"]),
        data_type: get_string(row, &["type", "data_type", "Type", "DATA_TYPE"]),
        nullable: string_eq(row.get("nullable"), "YES")
            || string_eq(row.get("Null"), "YES")
            || string_eq(row.get("IS_NULLABLE"), "YES")
            || number_eq(row.get("notnull"), 0)
            || number_eq(row.get("pk"), 0),
        default_value: default_value.unwrap_or(Value::Null),
        is_primary_key,
        enum_values: get_string_array(row, &["enumValues"]),
    }
}

pub(crate) fn normalize_foreign_key(row: &JsonRow) -> ForeignKeyInfo {
    ForeignKeyInfo {
        source_column: get_string(row, &["sourceColumn", "COLUMN_NAME", "from"]),
        target_table: get_string(row, &["targetTable", "REFERENCED_TABLE_NAME", "table"]),
        target_column: get_string(row, &["targetColumn", "REFERENCED_COLUMN_NAME", "to"]),
    }
}

pub(crate) fn normalize_index(row: &JsonRow) -> IndexInfo {
    let non_unique = row.get("Non_unique").and_then(value_to_i64);
    IndexInfo {
        name: get_string(row, &["name", "indexname", "Key_name", "INDEX_NAME"]),
        columns: get_string(row, &["columns", "indexdef", "Column_name", "COLUMN_NAME"]),
        unique: non_unique
            .map(|value| value == 0)
            .unwrap_or_else(|| get_bool(row, &["unique", "is_unique"]).unwrap_or(false)),
        index_type: get_string(row, &["type", "index_type", "Index_type", "type_desc"]),
    }
}

fn normalize_table_stats(row: &JsonRow) -> TableInfo {
    TableInfo {
        name: get_string(row, &["name", "table_name", "TABLE_NAME"]),
        table_type: get_string(row, &["type", "table_type", "TABLE_TYPE"]).to_ascii_lowercase(),
        estimated_rows: get_number(row, &["estimatedRows", "table_rows", "TABLE_ROWS", "rows"]),
        total_bytes: get_number(row, &["totalBytes", "total_bytes", "bytes"]),
        reads: get_number(row, &["reads"]),
        writes: get_number(row, &["writes"]),
    }
}

fn normalize_cluster_user(row: &JsonRow) -> ClusterUserInfo {
    ClusterUserInfo {
        name: get_string(row, &["name", "user", "User", "username", "principal"]),
        role: get_string(row, &["role", "type", "Type", "principal_type"]),
        can_login: get_bool(row, &["canLogin", "can_login", "login", "can_connect"])
            .unwrap_or(true),
        is_admin: get_bool(
            row,
            &["isAdmin", "is_admin", "admin", "superuser", "rolsuper"],
        )
        .unwrap_or(false),
    }
}

fn normalize_cluster_permission(row: &JsonRow) -> ClusterPermissionInfo {
    ClusterPermissionInfo {
        principal: get_string(row, &["principal", "grantee", "user", "User", "name"]),
        object_name: get_string(
            row,
            &["objectName", "object_name", "table_name", "database", "Db"],
        ),
        privilege: get_string(
            row,
            &[
                "privilege",
                "privilege_type",
                "permission_name",
                "Privilege",
                "permission",
            ],
        ),
    }
}

fn normalize_role_permission(row: &JsonRow) -> RolePermissionInfo {
    RolePermissionInfo {
        permission: get_string(row, &["permission"]),
        granted: get_bool(row, &["granted"]).unwrap_or(false),
        partial: get_bool(row, &["partial"]).unwrap_or(false),
        global: get_bool(row, &["global"]).unwrap_or(false),
        scope: Some(get_string(row, &["scope"])).filter(|scope| !scope.is_empty()),
    }
}

fn normalize_delete_cascade_impact(row: &JsonRow) -> DeleteCascadeImpact {
    DeleteCascadeImpact {
        constraint_name: get_string(row, &["constraintName"]),
        source_table: get_string(row, &["sourceTable"]),
        source_columns: get_string(row, &["sourceColumns"]),
        target_table: get_string(row, &["targetTable"]),
        target_columns: get_string(row, &["targetColumns"]),
    }
}

fn table_score(
    estimated_rows: Option<i64>,
    index_count: i64,
    count_ms: f64,
    sample_ms: f64,
) -> i64 {
    let mut score = 100.0;
    score -= (count_ms / 25.0).min(35.0);
    score -= (sample_ms / 10.0).min(30.0);
    if estimated_rows.unwrap_or_default() > 10_000 && index_count == 0 {
        score -= 25.0;
    }
    if estimated_rows.unwrap_or_default() > 100_000 && index_count < 2 {
        score -= 10.0;
    }
    score.round().clamp(0.0, 100.0) as i64
}

fn score_grade(score: i64) -> String {
    match score {
        90..=100 => "A".into(),
        75..=89 => "B".into(),
        60..=74 => "C".into(),
        40..=59 => "D".into(),
        _ => "E".into(),
    }
}

fn get_value(row: &JsonRow, keys: &[&str]) -> Option<Value> {
    keys.iter().find_map(|key| row.get(*key)).cloned()
}

fn get_string(row: &JsonRow, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| row.get(*key))
        .and_then(value_to_string)
        .unwrap_or_default()
}

fn get_number(row: &JsonRow, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| row.get(*key))
        .and_then(value_to_i64)
}

fn get_bool(row: &JsonRow, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|key| row.get(*key))
        .and_then(value_to_bool)
}

fn get_string_array(row: &JsonRow, keys: &[&str]) -> Vec<String> {
    keys.iter()
        .find_map(|key| row.get(*key))
        .and_then(|value| match value {
            Value::Array(items) => {
                Some(items.iter().filter_map(value_to_string).collect::<Vec<_>>())
            }
            Value::String(value) => serde_json::from_str::<Vec<String>>(value).ok(),
            _ => None,
        })
        .unwrap_or_default()
}

fn first_number(row: &JsonRow) -> Option<i64> {
    row.get("count")
        .or_else(|| row.get("COUNT"))
        .or_else(|| row.get("COUNT(*)"))
        .or_else(|| row.values().next())
        .and_then(value_to_i64)
}

fn value_to_string(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(value) => Some(value.clone()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(value.to_string()),
        other => Some(other.to_string()),
    }
}

fn value_to_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(value) => value
            .as_i64()
            .or_else(|| value.as_u64().map(|value| value as i64)),
        Value::String(value) => value.parse::<i64>().ok(),
        Value::Bool(value) => Some(if *value { 1 } else { 0 }),
        _ => None,
    }
}

fn value_to_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        Value::Number(value) => Some(value.as_i64().unwrap_or_default() != 0),
        Value::String(value) => {
            let lower = value.to_ascii_lowercase();
            Some(matches!(lower.as_str(), "true" | "t" | "yes" | "y" | "1"))
        }
        _ => None,
    }
}

fn number_eq(value: Option<&Value>, expected: i64) -> bool {
    value.and_then(value_to_i64) == Some(expected)
}

fn string_eq(value: Option<&Value>, expected: &str) -> bool {
    value.and_then(value_to_string).as_deref() == Some(expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[tokio::test]
    async fn benchmark_covers_every_table_and_penalizes_failures() {
        let path = std::env::temp_dir().join(format!("romeu-bench-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::fs::File::create(&path).unwrap();
        let connection: ConnectionInput = serde_json::from_value(serde_json::json!({
            "id": "bench", "name": "bench", "type": "sqlite",
            "host": path.to_string_lossy(), "port": "", "database": "main",
            "username": "", "password": null
        }))
        .unwrap();
        let state = DbPoolState::new();
        for index in 0..12 {
            let sql = format!("CREATE TABLE t{index} (id INTEGER, code TEXT UNIQUE)");
            state.execute(&connection, &sql, &[]).await.unwrap();
        }
        state
            .execute(&connection, "CREATE VIEW ignored AS SELECT * FROM t0", &[])
            .await
            .unwrap();

        let progress = RefCell::new(Vec::new());
        let result = run_benchmark(state.clone(), connection.clone(), None, |step| {
            progress.borrow_mut().push((step.done, step.total));
        })
        .await
        .unwrap();

        assert_eq!(result.table_count, 12);
        assert!(result.tables.iter().all(|table| table.index_count == 1));
        assert!(result.tables.iter().all(|table| table.notes.is_empty()));
        assert_eq!(progress.borrow().first(), Some(&(0, 12)));
        assert_eq!(progress.borrow().last(), Some(&(12, 12)));

        assert!(result.latency_ms > 0.0);

        let first = TableInfo {
            name: "t0".into(),
            table_type: "table".into(),
            estimated_rows: None,
            total_bytes: None,
            reads: None,
            writes: None,
        };
        let distant =
            benchmark_table(state.clone(), connection.clone(), first, 1, 1_000, 5_000.0).await;
        assert_eq!((distant.total_ms, distant.score), (0.0, 100));

        let missing = TableInfo {
            name: "missing".into(),
            table_type: "table".into(),
            estimated_rows: None,
            total_bytes: None,
            reads: None,
            writes: None,
        };
        let failed = benchmark_table(state, connection, missing, 0, 1_000, 0.0).await;
        assert_eq!(failed.score, 35);
        let codes: Vec<_> = failed.notes.iter().map(|note| note.code).collect();
        assert_eq!(codes, ["scan_failed", "sample_failed"]);
        let _ = std::fs::remove_file(&path);
    }
}
