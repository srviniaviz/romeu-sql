import { useState } from "react";
import type { ReactNode } from "react";
import { ChevronLeft, Database, RefreshCw } from "lucide-react";
import { useTranslation } from "react-i18next";
import { toast } from "@/components/ui/toast";
import { changedRowValues, rowIdentityWhere, sortRowObject } from "@/domain/database/rows";
import type { ColumnInfo, DeleteCascadeImpact, ExportFormat, ForeignKeyInfo, IndexInfo, RowQueryOptions } from "@/domain/database/types";
import { DEFAULT_APP_SETTINGS } from "@/domain/settings/types";
import { useSettings } from "@/domain/settings/useSettings";
import type { DataTab, DataViewMode, RowQueryDraft } from "@/domain/workspace/types";
import { cn } from "@/lib/utils";
import { DeleteRowDialog } from "./data-preview/DeleteRowDialog";
import { DocumentRow } from "./data-preview/DocumentRow";
import { ExportDialog } from "./data-preview/ExportDialog";
import { IndexesTab } from "./data-preview/IndexesTab";
import { QueryTab } from "./data-preview/QueryTab";
import { RowEditorDialog } from "./data-preview/RowEditorDialog";
import { RowsTable } from "./data-preview/RowsTable";
import { RowsToolbar } from "./data-preview/RowsToolbar";
import { SchemaTab } from "./data-preview/SchemaTab";
import { useRowExport } from "./data-preview/useRowExport";
import { useSplitPane } from "./data-preview/useSplitPane";

export type { DataTab, DataViewMode } from "@/domain/workspace/types";

interface DataPreviewProps {
  selectedTable: string;
  rows: Record<string, unknown>[];
  loading: boolean;
  viewMode: DataViewMode;
  page: number;
  pageSize: number;
  totalRows: number;
  columnCount?: number;
  columns?: ColumnInfo[];
  foreignKeys?: ForeignKeyInfo[];
  indexes?: IndexInfo[];
  triggers?: ReactNode;
  diagnosis?: ReactNode;
  deleteCascadeImpacts?: DeleteCascadeImpact[];
  loadingDeleteCascadeImpacts?: boolean;
  refreshing: boolean;
  whereClause: string;
  queryRows: Record<string, unknown>[];
  queryLoading: boolean;
  queryError: string | null;
  activeTab: DataTab;
  sql: string;
  lastQuerySql: string;
  whereDraft: string;
  rowOptionsDraft: RowQueryDraft;
  onBack: () => void;
  onInsert: () => void;
  onRefresh: () => void;
  onViewModeChange: (mode: DataViewMode) => void;
  onActiveTabChange: (tab: DataTab) => void;
  onSqlChange: (value: string) => void;
  onWhereDraftChange: (value: string) => void;
  onRowOptionsDraftChange: (value: RowQueryDraft) => void;
  onPageChange: (page: number) => void;
  onPageSizeChange: (pageSize: number) => void;
  onFilterApply: (whereClause: string) => void;
  onFilterReset: () => void;
  onOptionsApply: (options: RowQueryOptions) => void;
  onFind: () => void;
  onValidateWhere: (whereClause: string) => Promise<unknown>;
  onRunQuery: (query: string) => Promise<unknown>;
  onExportQuery: (query: string, path: string, format: ExportFormat) => Promise<{ rows: number }>;
  onExportStatusChange: (status: string | null) => void;
  onUpdateRow: (original: Record<string, unknown>, next: Record<string, unknown>) => Promise<unknown>;
  onDeleteRow: (row: Record<string, unknown>) => Promise<unknown>;
  onNavigateForeignKey: (foreignKey: ForeignKeyInfo, value: unknown) => void;
}
const ROW_NOT_FOUND_ERROR = "ROMEU_ROW_NOT_FOUND";
const MULTIPLE_ROWS_ERROR_PREFIX = "ROMEU_MULTIPLE_ROWS:";

function describeUpdateError(error: string | undefined, t: (key: string, options?: Record<string, unknown>) => string) {
  if (!error) return t("common.error");
  if (error.includes(ROW_NOT_FOUND_ERROR)) return t("toast.update_no_rows");
  const multiple = error.indexOf(MULTIPLE_ROWS_ERROR_PREFIX);
  if (multiple >= 0) {
    const count = Number.parseInt(error.slice(multiple + MULTIPLE_ROWS_ERROR_PREFIX.length), 10);
    return t("toast.update_multiple_rows", { count: Number.isFinite(count) ? count : 2 });
  }
  return error;
}

export function DataPreview({
  selectedTable,
  rows,
  loading,
  viewMode,
  page,
  pageSize,
  totalRows,
  columnCount = 0,
  columns: schemaColumns = [],
  indexes = [],
  triggers,
  diagnosis,
  deleteCascadeImpacts = [],
  loadingDeleteCascadeImpacts = false,
  refreshing,
  whereClause,
  queryRows,
  queryLoading,
  queryError,
  activeTab,
  sql,
  lastQuerySql,
  whereDraft,
  rowOptionsDraft,
  onBack,
  onInsert,
  onRefresh,
  onViewModeChange,
  onActiveTabChange,
  onSqlChange,
  onWhereDraftChange,
  onRowOptionsDraftChange,
  onPageChange,
  onPageSizeChange,
  onFilterApply,
  onFilterReset,
  onOptionsApply,
  onFind,
  onValidateWhere,
  onRunQuery,
  onExportQuery,
  onExportStatusChange,
  onUpdateRow,
  onDeleteRow,
  foreignKeys = [],
  onNavigateForeignKey,
}: DataPreviewProps) {
  const { t } = useTranslation();
  const { settings } = useSettings();
  const appSettings = settings ?? DEFAULT_APP_SETTINGS;
  const [optionsOpen, setOptionsOpen] = useState(false);
  const [exportOpen, setExportOpen] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [filterError, setFilterError] = useState<string | null>(null);
  const [validatingFilter, setValidatingFilter] = useState(false);
  const [editingRow, setEditingRow] = useState<Record<string, unknown> | null>(null);
  const [deleteRow, setDeleteRow] = useState<Record<string, unknown> | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const querySplit = useSplitPane(52);
  const rowExport = useRowExport({
    tableName: selectedTable,
    allowed: appSettings.security.allowExports,
    onExportQuery,
    onStatusChange: onExportStatusChange,
  });
  const completions = [selectedTable, ...schemaColumns.map((column) => column.name)];

  async function applyRows() {
    const nextWhere = whereDraft.trim();
    setValidatingFilter(true);
    setFilterError(null);
    try {
      await onValidateWhere(nextWhere);
      onOptionsApply({
        project: rowOptionsDraft.project.trim() || undefined,
        sort: rowOptionsDraft.sort.trim() || undefined,
        skip: Number(rowOptionsDraft.skip) > 0 ? Number(rowOptionsDraft.skip) : undefined,
        limit: Number(rowOptionsDraft.limit) > 0 ? Number(rowOptionsDraft.limit) : undefined,
      });
      onFilterApply(nextWhere);
      onFind();
      setMessage(null);
    } catch (err) {
      setFilterError(err instanceof Error ? err.message : String(err));
    } finally {
      setValidatingFilter(false);
    }
  }

  function resetRows() {
    onWhereDraftChange("");
    onRowOptionsDraftChange({ project: "", sort: "", skip: "", limit: "" });
    setMessage(null);
    setFilterError(null);
    onFilterReset();
    onFind();
  }

  function handleExport(query: string, format: ExportFormat) {
    void (query.trim() ? rowExport.exportQuery(query, format) : rowExport.exportRows(rows, format));
  }

  function handleQueryResultExport(format: ExportFormat) {
    if (queryRows.length) void rowExport.exportQuery(lastQuerySql || sql, format, "query-result");
  }

  async function handleRunQuery() {
    const nextQuery = appSettings.editor.formatOnRun ? sql.trim() : sql;
    await onRunQuery(nextQuery);
  }

  async function runAction(action: () => Promise<unknown>) {
    setBusy(true);
    setMessage(null);
    try {
      await action();
      setMessage(t("data_preview.done"));
      return { ok: true };
    } catch (err) {
      const error = err instanceof Error ? err.message : String(err);
      setMessage(error);
      return { ok: false, error };
    } finally {
      setBusy(false);
    }
  }

  function handleDelete(row: Record<string, unknown>) {
    if (!appSettings.security.allowDeleteRows) return;
    setDeleteError(null);
    setDeleteRow(row);
  }

  async function confirmDeleteRow() {
    if (!deleteRow) return;
    setDeleteError(null);
    const where = rowIdentityWhere(deleteRow, schemaColumns);
    const result = await runAction(() => onDeleteRow(where));
    if (result.ok) {
      setDeleteRow(null);
      toast({ title: t("toast.row_deleted"), variant: "success" });
      return;
    }
    setDeleteError(result.error ?? t("common.error"));
    toast({ title: t("toast.delete_failed"), description: result.error ?? t("common.error"), variant: "error" });
  }

  const tabs: Array<{ id: DataTab; label: string; count?: number }> = [
    { id: "rows", label: t("data_preview.rows"), count: totalRows },
    { id: "query", label: t("data_preview.query") },
    { id: "schema", label: t("data_preview.schema"), count: columnCount },
    { id: "indexes", label: t("data_preview.indexes"), count: indexes.length },
    ...(triggers ? [{ id: "triggers" as const, label: t("triggers.title") }] : []),
    ...(diagnosis ? [{ id: "diagnosis" as const, label: t("diagnosis.title") }] : []),
  ];

  return (
    <section className="flex h-full min-h-0 flex-col overflow-hidden rounded-lg bg-background">
      <div className="z-20 shrink-0 bg-background pb-1">
        <div className="flex h-10 items-center gap-2 px-5">
          <button type="button" onClick={onBack} className="flex size-6 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-muted hover:text-foreground">
            <ChevronLeft size={14} />
          </button>
          <Database size={15} className="text-foreground" />
          <span className="font-mono text-[13px] font-semibold text-foreground">{selectedTable}</span>
        </div>

        <div className="flex h-11 items-end gap-6 border-b border-border px-5">
          {tabs.map((tab) => (
            <button
              key={tab.id}
              type="button"
              onClick={() => onActiveTabChange(tab.id)}
              className={cn(
                "h-11 border-b-2 px-0 text-[13px] font-medium transition-colors",
                activeTab === tab.id ? "border-primary text-foreground" : "border-transparent text-muted-foreground hover:text-foreground"
              )}
            >
              {tab.label}
              {tab.count !== undefined && (
                <span className="ml-1.5 rounded-full bg-muted px-1.5 py-0.5 text-[11px] tabular-nums text-muted-foreground">{tab.count}</span>
              )}
            </button>
          ))}
        </div>

        {activeTab === "rows" && (
          <RowsToolbar
            columns={schemaColumns}
            whereClause={whereClause}
            whereDraft={whereDraft}
            options={rowOptionsDraft}
            optionsOpen={optionsOpen}
            filterError={filterError}
            message={message}
            busy={busy}
            loading={loading}
            refreshing={refreshing}
            validatingFilter={validatingFilter}
            canExport={rows.length > 0 && appSettings.security.allowExports}
            page={page}
            pageSize={pageSize}
            totalRows={totalRows}
            viewMode={viewMode}
            onWhereDraftChange={onWhereDraftChange}
            onFilterErrorClear={() => setFilterError(null)}
            onOptionsChange={onRowOptionsDraftChange}
            onOptionsToggle={() => setOptionsOpen((open) => !open)}
            onApply={() => void applyRows()}
            onReset={resetRows}
            onInsert={onInsert}
            onExport={() => setExportOpen(true)}
            onRefresh={onRefresh}
            onPageChange={onPageChange}
            onPageSizeChange={onPageSizeChange}
            onViewModeChange={onViewModeChange}
          />
        )}
      </div>

      <div className={cn("min-h-0 flex-1 p-3", (activeTab === "rows" && viewMode === "table") || activeTab === "query" ? "overflow-hidden" : "overflow-auto")}>
        {activeTab === "query" ? (
          <QueryTab
            sql={sql}
            rows={queryRows}
            loading={queryLoading}
            error={queryError}
            completions={completions}
            settings={appSettings}
            split={querySplit}
            exportState={rowExport}
            onSqlChange={onSqlChange}
            onRun={() => void handleRunQuery()}
            onExport={handleQueryResultExport}
          />
        ) : activeTab === "schema" ? (
          <SchemaTab tableName={selectedTable} columns={schemaColumns} indexes={indexes} />
        ) : activeTab === "triggers" ? (
          triggers
        ) : activeTab === "diagnosis" ? (
          diagnosis
        ) : activeTab === "indexes" ? (
          <IndexesTab indexes={indexes} />
        ) : loading ? (
          <div className="flex h-56 flex-col items-center justify-center gap-3 rounded-md text-muted-foreground">
            <RefreshCw size={24} className="animate-spin" />
            <span className="text-[12px]">{t("data_preview.fetching_rows")}</span>
          </div>
        ) : rows.length === 0 && totalRows > 0 && refreshing ? (
          <div className="flex h-56 flex-col items-center justify-center gap-3 rounded-md bg-muted/25 text-muted-foreground">
            <RefreshCw size={24} className="animate-spin" />
            <span className="text-[12px]">{t("data_preview.syncing_rows")}</span>
          </div>
        ) : rows.length === 0 ? (
          <div className="rounded-lg border border-dashed border-border py-20 text-center text-[13px] text-muted-foreground">{t("data_preview.no_rows")}</div>
        ) : viewMode === "table" ? (
          <RowsTable rows={rows} page={page} pageSize={pageSize} busy={busy} settings={appSettings} onEdit={setEditingRow} onDelete={handleDelete} />
        ) : viewMode === "json" ? (
          <div className="space-y-2 overflow-auto">
            {rows.map((row, rowIndex) => (
              <pre key={rowIndex} className="rounded-lg border border-border bg-card p-3 font-mono text-[12px] leading-5 text-foreground">
                {JSON.stringify(sortRowObject(row), null, 2)}
              </pre>
            ))}
          </div>
        ) : (
          <div className="space-y-2">
            {rows.map((row, rowIndex) => (
              <DocumentRow key={rowIndex} row={row} busy={busy} settings={appSettings} onEdit={setEditingRow} onDelete={handleDelete} foreignKeys={foreignKeys} onNavigateForeignKey={onNavigateForeignKey} />
            ))}
          </div>
        )}
      </div>

      {editingRow && (
        <RowEditorDialog
          row={editingRow}
          columns={schemaColumns}
          saving={busy}
          onClose={() => setEditingRow(null)}
          onSave={async (next) => {
            const changed = changedRowValues(editingRow, next);
            if (Object.keys(changed).length === 0) {
              setEditingRow(null);
              return;
            }
            const where = rowIdentityWhere(editingRow, schemaColumns);
            const result = await runAction(() => onUpdateRow(where, changed));
            if (result.ok) {
              setEditingRow(null);
              toast({ title: t("toast.row_updated"), variant: "success" });
              return;
            }
            const message = describeUpdateError(result.error, t);
            toast({ title: t("toast.update_failed"), description: message, variant: "error" });
            throw new Error(message);
          }}
        />
      )}
      {deleteRow && (
        <DeleteRowDialog
          row={deleteRow}
          busy={busy}
          error={deleteError}
          cascadeImpacts={deleteCascadeImpacts}
          loadingCascadeImpacts={loadingDeleteCascadeImpacts}
          onCancel={() => {
            setDeleteError(null);
            setDeleteRow(null);
          }}
          onConfirm={() => void confirmDeleteRow()}
        />
      )}
      {exportOpen && (
        <ExportDialog
          tableName={selectedTable}
          defaultQuery={`SELECT * FROM ${selectedTable}`}
          completions={completions}
          editorSettings={appSettings.editor}
          defaultFormat={appSettings.query.exportFormat}
          exporting={rowExport.exporting}
          error={rowExport.error}
          message={rowExport.message}
          onClose={() => {
            if (!rowExport.exporting) setExportOpen(false);
          }}
          onExport={handleExport}
        />
      )}
    </section>
  );
}
