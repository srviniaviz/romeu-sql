import { Channel, invoke } from "@tauri-apps/api/core";
import { hydrateConnectionSecrets } from "../connections/repository";
import type { Connection } from "../connections/types";
import { authorizeWrite, type WriteAction } from "../connections/writeGuard";
import type { ActivitySample, BlockedSession, SlowQueries, SlowQueryOrder, TableMetrics } from "../metrics/types";
import { loadSettings } from "../settings/repository";
import type {
  BenchmarkAnalyzeResult,
  BenchmarkProgress,
  ClusterPermissionInfo,
  ClusterUserInfo,
  ColumnInfo,
  DeleteCascadeImpact,
  ExportFormat,
  ExportResult,
  ForeignKeyInfo,
  IndexInfo,
  RolePermissionInfo,
  RowQueryOptions,
  SchemaDiagramMetadata,
  SchemaDiagramData,
  TableDiagnosis,
  TableTrigger,
  TableInfo,
} from "./types";

async function prepareConnection(connection: Connection) {
  const started = performance.now();
  const hydrated = await hydrateConnectionSecrets(connection);
  logSlow("hydrate password", started, connection);
  if (hydrated.type !== "sqlite" && !hydrated.password) {
    throw new Error("No password is saved for this connection. Edit the connection, enter the password, and save it again.");
  }
  return hydrated;
}

async function dbInvoke<T>(command: string, connection: Connection, args: Record<string, unknown> = {}) {
  const [readyConnection, settings] = await Promise.all([
    prepareConnection(connection),
    loadSettings(),
  ]);
  const started = performance.now();
  const result = await invoke<T>(command, {
    connection: readyConnection,
    queryTimeoutMs: settings.query.timeoutMs,
    ...args,
  }).catch((error: unknown) => {
    // Rust commands reject with plain strings; the UI reads Error.message.
    throw error instanceof Error ? error : new Error(typeof error === "string" ? error : JSON.stringify(error));
  });
  logSlow(command, started, connection);
  return result;
}

/** Production connections ask the user first; `detail` is what they review. */
async function dbWrite<T>(
  command: string,
  connection: Connection,
  args: Record<string, unknown>,
  action: WriteAction,
  detail: string,
) {
  return dbInvoke<T>(command, await authorizeWrite({ connection, action, detail }), args);
}

function rowDetail(tableName: string, ...parts: Record<string, unknown>[]) {
  return [tableName, ...parts.map((part) => JSON.stringify(part, null, 2))].join("\n");
}

function logSlow(label: string, started: number, connection: Connection) {
  const elapsed = performance.now() - started;
  if (elapsed >= 250) {
    console.warn(
      `[romeu-sql][db] ${label} ${elapsed.toFixed(0)}ms`,
      `${connection.name}/${connection.database}`
    );
  }
}

const metadataCache = new Map<string, Promise<unknown>>();

function metadataKey(connection: Connection, scope: string, extra = "") {
  return [scope, connection.id, connection.type, connection.host, connection.port, connection.database, extra].join(":");
}

async function cachedMetadata<T>(
  key: string,
  force: boolean,
  loader: () => Promise<T>
) {
  if (force) metadataCache.delete(key);
  const existing = metadataCache.get(key);
  if (existing) return existing as Promise<T>;

  const next = loader().catch((error) => {
    metadataCache.delete(key);
    throw error;
  });
  metadataCache.set(key, next);
  return next;
}

export function clearDatabaseMetadataCache(connection?: Connection) {
  if (!connection) {
    metadataCache.clear();
    return;
  }

  const marker = `:${connection.id}:`;
  for (const key of metadataCache.keys()) {
    if (key.includes(marker)) metadataCache.delete(key);
  }
}

export async function testConnection(connection: Connection) {
  await dbInvoke<void>("db_test_connection", connection);
}

export async function listDatabases(connection: Connection, options: { force?: boolean } = {}) {
  return cachedMetadata(
    metadataKey(connection, "databases"),
    !!options.force,
    () => dbInvoke<string[]>("db_list_databases", connection)
  );
}

export async function listTables(connection: Connection, options: { force?: boolean } = {}): Promise<TableInfo[]> {
  return cachedMetadata(
    metadataKey(connection, "tables"),
    !!options.force,
    () => dbInvoke<TableInfo[]>("db_list_tables", connection)
  );
}

export async function listTableStats(connection: Connection, options: { force?: boolean } = {}) {
  return cachedMetadata(
    metadataKey(connection, "tableStats"),
    !!options.force,
    () => dbInvoke<TableInfo[]>("db_list_table_stats", connection)
  );
}

export async function diagnoseTable(connection: Connection, tableName: string) {
  return dbInvoke<TableDiagnosis | null>("db_diagnose_table", connection, { tableName });
}

export async function getDatabaseActivity(connection: Connection) {
  const sample = await dbInvoke<ActivitySample | null>("db_database_activity", connection);
  if (!sample) throw new Error("The server returned no statistics for this database.");
  return sample;
}

export async function listTableMetrics(connection: Connection) {
  return dbInvoke<TableMetrics[]>("db_table_metrics", connection);
}

export async function listBlockedSessions(connection: Connection) {
  return dbInvoke<BlockedSession[]>("db_blocked_sessions", connection);
}

export async function getSlowQueries(connection: Connection, order: SlowQueryOrder) {
  return dbInvoke<SlowQueries>("db_slow_queries", connection, { order });
}

export async function getDatabaseSize(connection: Connection) {
  return dbInvoke<number>("db_database_size", connection);
}

export async function benchmarkAnalyze(
  connection: Connection,
  onProgress: (progress: BenchmarkProgress) => void
) {
  const channel = new Channel<BenchmarkProgress>();
  channel.onmessage = onProgress;
  return dbInvoke<BenchmarkAnalyzeResult>("db_benchmark_analyze", connection, { onProgress: channel });
}

export async function listClusterUsers(connection: Connection) {
  return dbInvoke<ClusterUserInfo[]>("db_list_cluster_users", connection);
}

export async function listClusterPermissions(connection: Connection) {
  return dbInvoke<ClusterPermissionInfo[]>("db_list_cluster_permissions", connection);
}

/** Permissions granted directly to one user. `host` is the MySQL account host. */
export async function listRolePermissions(connection: Connection, roleName: string, host: string) {
  return dbInvoke<RolePermissionInfo[]>("db_list_role_permissions", connection, { roleName, host });
}

/** Server-wide privileges of a MySQL user. */
export async function listGlobalPrivileges(connection: Connection, user: string, host: string) {
  return dbInvoke<string[]>("db_list_global_privileges", connection, { user, host });
}

export async function selectRows(connection: Connection, tableName: string, limit = 100) {
  return selectRowsPage(connection, tableName, limit, 0);
}

export async function selectRowsPage(
  connection: Connection,
  tableName: string,
  limit: number,
  offset: number,
  whereClause = "",
  options?: RowQueryOptions
) {
  return dbInvoke<Record<string, unknown>[]>("db_select_rows_page", connection, {
    tableName,
    limit,
    offset,
    whereClause,
    options,
  });
}

export async function countRows(connection: Connection, tableName: string, whereClause = "") {
  return dbInvoke<number>("db_count_rows", connection, { tableName, whereClause });
}

export async function explainRows(connection: Connection, tableName: string, whereClause = "") {
  return dbInvoke<Record<string, unknown>[]>("db_explain_rows", connection, { tableName, whereClause });
}

export async function listColumns(connection: Connection, tableName: string) {
  return dbInvoke<ColumnInfo[]>("db_list_columns", connection, { tableName });
}

export async function listForeignKeys(connection: Connection, tableName: string) {
  return dbInvoke<ForeignKeyInfo[]>("db_list_foreign_keys", connection, { tableName });
}

export async function loadSchemaDiagram(connection: Connection, tables: TableInfo[]): Promise<SchemaDiagramData> {
  const metadata = await dbInvoke<SchemaDiagramMetadata>("db_load_schema_diagram", connection);
  const columnsByTable = new Map<string, ColumnInfo[]>();

  for (const column of metadata.columns) {
    const tableColumns = columnsByTable.get(column.tableName) ?? [];
    tableColumns.push({
      name: column.name,
      type: column.type,
      nullable: column.nullable,
      defaultValue: column.defaultValue,
      isPrimaryKey: column.isPrimaryKey,
      enumValues: column.enumValues,
    });
    columnsByTable.set(column.tableName, tableColumns);
  }

  const tableNames = new Set(tables.map((table) => table.name));
  const relations = metadata.foreignKeys
    .filter(
      (foreignKey) =>
        tableNames.has(foreignKey.sourceTable) && tableNames.has(foreignKey.targetTable),
    )
    .map((foreignKey, index) => ({
      sourceColumn: foreignKey.sourceColumn,
      targetTable: foreignKey.targetTable,
      targetColumn: foreignKey.targetColumn,
      id: `${foreignKey.sourceTable}:${foreignKey.sourceColumn}:${foreignKey.targetTable}:${foreignKey.targetColumn}:${index}`,
      sourceTable: foreignKey.sourceTable,
    }));

  return {
    tables: tables.map((table) => ({
      ...table,
      columns: columnsByTable.get(table.name) ?? [],
    })),
    relations,
  };
}

export async function listIndexes(connection: Connection, tableName: string) {
  return dbInvoke<IndexInfo[]>("db_list_indexes", connection, { tableName });
}

export async function listTriggers(connection: Connection, tableName: string) {
  return dbInvoke<TableTrigger[]>("db_list_triggers", connection, { tableName });
}

export async function listDeleteCascadeImpacts(connection: Connection, tableName: string) {
  return dbInvoke<DeleteCascadeImpact[]>("db_list_delete_cascade_impacts", connection, { tableName });
}

export async function executeSql(connection: Connection, query: string) {
  const executedQuery = await dbWrite<string>("db_execute_sql", connection, { query }, "sql", query);
  return { query: executedQuery };
}

export async function selectQuery(connection: Connection, query: string) {
  return dbInvoke<Record<string, unknown>[]>("db_select_query", connection, { query });
}

export async function exportQuery(
  connection: Connection,
  query: string,
  path: string,
  format: ExportFormat
) {
  return dbInvoke<ExportResult>("db_export_query", connection, { query, path, format });
}

export async function insertRow(
  connection: Connection,
  tableName: string,
  data: Record<string, unknown>
) {
  const query = await dbWrite<string>("db_insert_row", connection, { tableName, data }, "insert", rowDetail(tableName, data));
  return { query };
}

export async function updateRow(
  connection: Connection,
  tableName: string,
  original: Record<string, unknown>,
  next: Record<string, unknown>
) {
  const query = await dbWrite<string>(
    "db_update_row",
    connection,
    { tableName, original, next },
    "update",
    rowDetail(tableName, original, next),
  );
  return { query };
}

export async function deleteRow(
  connection: Connection,
  tableName: string,
  row: Record<string, unknown>
) {
  const query = await dbWrite<string>("db_delete_row", connection, { tableName, row }, "delete", rowDetail(tableName, row));
  return { query };
}

export async function createTable(connection: Connection, query: string) {
  await dbWrite<void>("db_create_table", connection, { query }, "sql", query);
  clearDatabaseMetadataCache(connection);
}

export async function createDatabase(connection: Connection, name: string) {
  await dbWrite<void>("db_create_database", connection, { name }, "create_database", name);
  clearDatabaseMetadataCache(connection);
}
