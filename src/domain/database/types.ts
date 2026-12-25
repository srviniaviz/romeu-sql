import type { Connection, DbEngine } from "../connections/types";

export type { Connection, DbEngine };

export interface ColumnInfo {
  name: string;
  type: string;
  nullable: boolean;
  defaultValue: unknown;
  isPrimaryKey: boolean;
  enumValues?: string[];
}

export interface IndexInfo {
  name: string;
  columns: string;
  unique: boolean;
  type: string;
}

export interface ForeignKeyInfo {
  sourceColumn: string;
  targetTable: string;
  targetColumn: string;
}

export interface SchemaDiagramColumn extends ColumnInfo {
  tableName: string;
}

export interface SchemaDiagramForeignKey extends ForeignKeyInfo {
  sourceTable: string;
}

export interface SchemaDiagramMetadata {
  columns: SchemaDiagramColumn[];
  foreignKeys: SchemaDiagramForeignKey[];
}

export interface TableInfo {
  name: string;
  type: string;
  estimatedRows: number | null;
  totalBytes: number | null;
  reads: number | null;
  writes: number | null;
}

export interface SchemaDiagramTable extends TableInfo {
  columns: ColumnInfo[];
}

export interface SchemaDiagramRelation extends ForeignKeyInfo {
  id: string;
  sourceTable: string;
}

export interface SchemaDiagramData {
  tables: SchemaDiagramTable[];
  relations: SchemaDiagramRelation[];
}

export interface BenchmarkNote {
  code: "no_index" | "slow_scan" | "slow_sample" | "scan_failed" | "sample_failed";
  detail: string | null;
}

export interface BenchmarkTableResult {
  tableName: string;
  estimatedRows: number | null;
  totalBytes: number | null;
  indexCount: number;
  countMs: number;
  sampleMs: number;
  totalMs: number;
  score: number;
  grade: string;
  notes: BenchmarkNote[];
}

/** Fields the engine does not report are missing. */
export interface TableTrigger {
  name: string;
  definition: string;
  timing?: string;
  events?: string;
  level?: "row" | "statement";
  status?: "enabled" | "disabled" | "replica";
  functionName?: string;
  functionSource?: string;
  /** How many triggers use the function. `calls` and `totalMs` add all of them up. */
  functionTriggers?: number;
  calls?: number | null;
  totalMs?: number | null;
  /** PostgreSQL `track_functions`: without it, the server does not count calls. */
  tracking?: "none" | "pl" | "all";
}

/** Statistics PostgreSQL keeps for one table. Counters restart at `statsReset`. */
export interface TableDiagnosis {
  liveRows: number;
  deadRows: number;
  neverAnalyzed: boolean;
  seqScans: number;
  seqRowsRead: number;
  indexScans: number;
  changesSinceAnalyze: number;
  lastVacuum: string | null;
  lastAnalyze: string | null;
  tableBytes: number;
  indexBytes: number;
  indexCount: number;
  blocksRead: number;
  blocksHit: number;
  statsReset: string | null;
  vacuumSql: string;
  analyzeSql: string;
  unusedIndexes: Array<{ name: string; bytes: number }>;
  unindexedForeignKeys: Array<{ columns: string; sql: string }>;
}

export interface BenchmarkProgress {
  done: number;
  total: number;
}

export interface BenchmarkAnalyzeResult {
  database: string;
  tableCount: number;
  averageScore: number;
  slowestTable: string | null;
  /** Typical time of an empty query, already subtracted from the table times. */
  latencyMs: number;
  totalMs: number;
  tables: BenchmarkTableResult[];
}

export interface ClusterUserInfo {
  name: string;
  role: string;
  canLogin: boolean;
  isAdmin: boolean;
}

export interface ClusterPermissionInfo {
  principal: string;
  objectName: string;
  privilege: string;
}

export type UserPermission =
  | "connect"
  | "schemaUsage"
  | "schemaCreate"
  | "select"
  | "insert"
  | "update"
  | "delete"
  | "truncate"
  | "references"
  | "trigger"
  | "sequences";

export interface RolePermissionInfo {
  permission: UserPermission;
  /** Granted on every object it applies to. */
  granted: boolean;
  /** Granted on some of the objects only. */
  partial: boolean;
  /** Granted on every database of the server. */
  global: boolean;
  /** MySQL only: the database name exactly as the user's grants spell it. */
  scope: string | null;
}

export interface DeleteCascadeImpact {
  constraintName: string;
  sourceTable: string;
  sourceColumns: string;
  targetTable: string;
  targetColumns: string;
}

export interface RowQueryOptions {
  project?: string;
  sort?: string;
  skip?: number;
  limit?: number;
}

export type ExportFormat = "csv" | "json" | "xls";

export interface ExportResult {
  path: string;
  rows: number;
}

export interface Dialect {
  listDatabases(connection: Connection): string;
  listTables(connection: Connection): string;
  listColumns(tableName: string): string;
  listIndexes(tableName: string): string;
  listTableStats(): string;
  listClusterUsers(): string;
  listClusterPermissions(): string;
  createDatabase(name: string): string;
  countRows(tableName: string, whereClause?: string): string;
  selectRows(tableName: string, limit: number, offset: number, whereClause?: string, options?: RowQueryOptions): string;
  insertRow(tableName: string, data: Record<string, unknown>): {
    sql: string;
    values: unknown[];
  };
  updateRow(tableName: string, original: Record<string, unknown>, next: Record<string, unknown>): {
    sql: string;
    values: unknown[];
  };
  deleteRow(tableName: string, row: Record<string, unknown>): {
    sql: string;
    values: unknown[];
  };
  explainRows(tableName: string, whereClause?: string): string;
  normalizeDatabases(rows: Record<string, unknown>[], fallback: string): string[];
  normalizeTables(rows: Record<string, unknown>[]): string[];
  normalizeColumns(rows: Record<string, unknown>[]): ColumnInfo[];
  normalizeIndexes(rows: Record<string, unknown>[]): IndexInfo[];
  normalizeTableStats(rows: Record<string, unknown>[]): TableInfo[];
  normalizeClusterUsers(rows: Record<string, unknown>[]): ClusterUserInfo[];
  normalizeClusterPermissions(rows: Record<string, unknown>[]): ClusterPermissionInfo[];
  quoteIdentifier(identifier: string): string;
}
