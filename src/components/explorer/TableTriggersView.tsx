import { useQuery } from "@tanstack/react-query";
import { AlertTriangle, Copy, RefreshCw } from "lucide-react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import type { Connection } from "@/domain/connections/types";
import { listTriggers } from "@/domain/database/service";
import type { TableTrigger } from "@/domain/database/types";
import { copyText } from "@/lib/clipboard";
import { formatCount, formatDuration } from "@/lib/format";

const ENABLE_TRACKING_SQL = "ALTER SYSTEM SET track_functions = 'pl';\nSELECT pg_reload_conf();";

function triggerCode({ definition, functionSource }: TableTrigger) {
  return functionSource ? `${definition};\n\n${functionSource.trimEnd()};` : definition;
}

export function TableTriggersView({ connection, tableName }: { connection: Connection; tableName: string }) {
  const { t } = useTranslation();
  const { data, error, isFetching, refetch } = useQuery({
    queryKey: ["triggers", connection.id, connection.database, tableName],
    queryFn: () => listTriggers(connection, tableName),
    staleTime: 0,
  });

  return (
    <div className="mx-auto max-w-4xl space-y-3">
      <div className="flex items-start justify-between gap-3">
        <div>
          <p className="text-[12px] text-foreground">{t("triggers.description")}</p>
          <p className="text-[11px] text-muted-foreground">{t("triggers.note")}</p>
        </div>
        <Button type="button" variant="outline" size="sm" className="h-7 text-[12px]" disabled={isFetching} onClick={() => refetch()}>
          <RefreshCw size={13} className={isFetching ? "animate-spin" : undefined} />
          {t("triggers.refresh")}
        </Button>
      </div>

      {error ? (
        <div className="flex items-center gap-2 rounded-md bg-destructive/10 px-3 py-2 text-[12px] text-destructive">
          <AlertTriangle size={14} className="shrink-0" />
          {error.message}
        </div>
      ) : data === undefined ? (
        <p className="py-16 text-center text-[12px] text-muted-foreground">{t("triggers.loading")}</p>
      ) : data.length === 0 ? (
        <div className="py-16 text-center text-[12px] text-muted-foreground">
          <p>{t("triggers.empty")}</p>
          {connection.type === "mysql" && <p className="mt-1 text-[11px]">{t("triggers.mysql_hint")}</p>}
        </div>
      ) : (
        <>
          {data.map((trigger) => <TriggerCard key={trigger.name} trigger={trigger} />)}
          {data[0].tracking === "none" && (
            <div className="rounded-lg border border-border bg-card p-3">
              <p className="text-[12px] text-muted-foreground">{t("triggers.tracking_off")}</p>
              <CodeBlock code={ENABLE_TRACKING_SQL} copyLabel={t("triggers.copy_sql")} />
            </div>
          )}
        </>
      )}
    </div>
  );
}

function TriggerCard({ trigger }: { trigger: TableTrigger }) {
  const { t, i18n } = useTranslation();
  const { calls, totalMs, functionTriggers = 1 } = trigger;
  const when = [trigger.timing, trigger.events].filter(Boolean).join(" ");
  const counted = typeof calls === "number" && typeof totalMs === "number";

  return (
    <article className="rounded-lg border border-border bg-card p-3">
      <div className="flex flex-wrap items-center gap-2">
        <h4 className="break-all font-mono text-[13px] font-semibold text-foreground">{trigger.name}</h4>
        {when && <span className="rounded bg-primary/10 px-1.5 py-0.5 text-[11px] font-medium text-primary">{when}</span>}
        {trigger.level && <span className="text-[11.5px] text-muted-foreground">{t(`triggers.level_${trigger.level}`)}</span>}
        {trigger.status === "disabled" && (
          <span className="rounded bg-amber-500/10 px-1.5 py-0.5 text-[11px] font-medium text-amber-600 dark:text-amber-400">{t("triggers.disabled")}</span>
        )}
        {trigger.status === "replica" && (
          <span className="rounded bg-muted px-1.5 py-0.5 text-[11px] font-medium text-muted-foreground" title={t("triggers.replica_hint")}>{t("triggers.replica")}</span>
        )}
      </div>

      {trigger.functionName && (
        <p className="mt-1.5 text-[12px] text-muted-foreground">
          {t("triggers.function")} <span className="break-all font-mono text-foreground">{trigger.functionName}</span>
        </p>
      )}

      {counted ? (
        <>
          <dl className="mt-2 flex flex-wrap gap-x-6 gap-y-1 text-[12px]">
            <Stat label={t("triggers.calls")} value={formatCount(calls)} />
            <Stat label={t("triggers.average")} value={formatDuration(calls > 0 ? totalMs / calls : 0, i18n.language)} />
            <Stat label={t("triggers.total")} value={formatDuration(totalMs, i18n.language)} />
          </dl>
          <p className="mt-1 text-[11px] text-muted-foreground">
            {t("triggers.counters_hint")}
            {functionTriggers > 1 && ` ${t("triggers.shared_hint", { count: functionTriggers })}`}
          </p>
        </>
      ) : trigger.tracking && trigger.tracking !== "none" && (
        <p className="mt-1 text-[11px] text-muted-foreground">{t("triggers.not_counted")}</p>
      )}

      <details className="mt-2">
        <summary className="w-fit cursor-pointer text-[12px] text-muted-foreground hover:text-foreground">{t("triggers.code")}</summary>
        <CodeBlock code={triggerCode(trigger)} copyLabel={t("triggers.copy_code")} />
      </details>
    </article>
  );
}

function Stat({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex gap-1.5">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="font-medium tabular-nums text-foreground">{value}</dd>
    </div>
  );
}

function CodeBlock({ code, copyLabel }: { code: string; copyLabel: string }) {
  const { t } = useTranslation();

  const copy = async () => {
    try {
      await copyText(code);
      toast({ title: t("toast.copy_success"), variant: "success" });
    } catch (err) {
      toast({ title: t("common.error"), description: err instanceof Error ? err.message : String(err), variant: "error" });
    }
  };

  return (
    <div className="mt-2 flex items-start gap-2 rounded-md bg-muted/50 p-2">
      <pre className="max-h-96 min-w-0 flex-1 overflow-auto font-mono text-[11.5px] leading-5 text-foreground">{code}</pre>
      <Button type="button" variant="ghost" size="icon" className="size-6 shrink-0" title={copyLabel} aria-label={copyLabel} onClick={() => void copy()}>
        <Copy size={12} />
      </Button>
    </div>
  );
}
