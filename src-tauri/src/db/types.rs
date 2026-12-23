use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionInput {
    #[serde(rename = "type")]
    pub engine: DbEngine,
    pub host: String,
    pub port: String,
    pub database: String,
    pub username: String,
    pub password: Option<String>,
    #[serde(default)]
    pub ssl_mode: Option<String>,
    #[serde(default)]
    pub ssl_root_cert: Option<String>,
    #[serde(default)]
    pub production: bool,
    /// Set for a single call, after the user confirmed that write.
    #[serde(default)]
    pub write_confirmed: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DbEngine {
    Postgres,
    Mysql,
    Sqlite,
    Sqlserver,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RowQueryOptions {
    pub project: Option<String>,
    pub sort: Option<String>,
    pub skip: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SlowQueryOrder {
    Total,
    Mean,
    Calls,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SlowQueryStatus {
    Ready,
    /// The server does not ship the extension.
    Unavailable,
    /// `CREATE EXTENSION` has not been run in this database.
    NotInstalled,
    /// Installed, but the server was not started with the library loaded.
    NotLoaded,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlowQueries {
    pub status: SlowQueryStatus,
    /// `None` when this user may not see the server's preload setting.
    pub preloaded: Option<bool>,
    pub rows: Vec<JsonRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub data_type: String,
    pub nullable: bool,
    pub default_value: Value,
    pub is_primary_key: bool,
    pub enum_values: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexInfo {
    pub name: String,
    pub columns: String,
    pub unique: bool,
    #[serde(rename = "type")]
    pub index_type: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForeignKeyInfo {
    pub source_column: String,
    pub target_table: String,
    pub target_column: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaDiagramColumn {
    pub table_name: String,
    #[serde(flatten)]
    pub column: ColumnInfo,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaDiagramForeignKey {
    pub source_table: String,
    #[serde(flatten)]
    pub foreign_key: ForeignKeyInfo,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaDiagramMetadata {
    pub columns: Vec<SchemaDiagramColumn>,
    pub foreign_keys: Vec<SchemaDiagramForeignKey>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub table_type: String,
    pub estimated_rows: Option<i64>,
    pub total_bytes: Option<i64>,
    /// Scans started on the table since the last statistics reset.
    pub reads: Option<i64>,
    /// Rows inserted, updated or deleted since the last statistics reset.
    pub writes: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterUserInfo {
    pub name: String,
    pub role: String,
    pub can_login: bool,
    pub is_admin: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterPermissionInfo {
    pub principal: String,
    pub object_name: String,
    pub privilege: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RolePermissionInfo {
    pub permission: String,
    pub granted: bool,
    pub partial: bool,
    pub global: bool,
    pub scope: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteCascadeImpact {
    pub constraint_name: String,
    pub source_table: String,
    pub source_columns: String,
    pub target_table: String,
    pub target_columns: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchmarkNote {
    pub code: &'static str,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchmarkTableResult {
    pub table_name: String,
    pub estimated_rows: Option<i64>,
    pub total_bytes: Option<i64>,
    pub index_count: i64,
    pub count_ms: f64,
    pub sample_ms: f64,
    pub total_ms: f64,
    pub score: i64,
    pub grade: String,
    pub notes: Vec<BenchmarkNote>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchmarkAnalyzeResult {
    pub database: String,
    pub table_count: i64,
    pub average_score: i64,
    pub slowest_table: Option<String>,
    /// Typical time of an empty query, already subtracted from the table times.
    pub latency_ms: f64,
    pub total_ms: f64,
    pub tables: Vec<BenchmarkTableResult>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BenchmarkProgress {
    pub done: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Csv,
    Json,
    Xls,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub path: String,
    pub rows: u64,
}

pub type JsonRow = BTreeMap<String, Value>;
