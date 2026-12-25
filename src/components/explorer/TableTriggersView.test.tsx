import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen } from "@testing-library/react";
import { createInstance } from "i18next";
import { I18nextProvider, initReactI18next } from "react-i18next";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Connection } from "@/domain/connections/types";
import { listTriggers } from "@/domain/database/service";
import type { TableTrigger } from "@/domain/database/types";
import pt from "@/i18n/locales/pt.json";
import { TableTriggersView } from "./TableTriggersView";

vi.mock("@/domain/database/service", () => ({ listTriggers: vi.fn() }));

const postgresTrigger: TableTrigger = {
  name: "orders_total",
  timing: "AFTER",
  events: "INSERT, UPDATE",
  level: "row",
  status: "disabled",
  definition: "CREATE TRIGGER orders_total",
  functionName: "public.sum_orders",
  functionSource: "CREATE FUNCTION public.sum_orders()\n",
  functionTriggers: 2,
  calls: 4,
  totalMs: 10,
  tracking: "pl",
};

async function renderView(result: TableTrigger[] | Error, type: Connection["type"] = "postgres") {
  if (result instanceof Error) vi.mocked(listTriggers).mockRejectedValue(result);
  else vi.mocked(listTriggers).mockResolvedValue(result);
  const i18n = createInstance();
  await i18n.use(initReactI18next).init({ lng: "pt", resources: { pt: { translation: pt } } });
  return render(
    <I18nextProvider i18n={i18n}>
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <TableTriggersView connection={{ id: "c", database: "db", type } as Connection} tableName="orders" />
      </QueryClientProvider>
    </I18nextProvider>,
  );
}

afterEach(cleanup);

describe("TableTriggersView", () => {
  it("shows when a trigger runs, its cost and its code", async () => {
    const { container } = await renderView([postgresTrigger]);

    expect(await screen.findByText("AFTER INSERT, UPDATE")).toBeTruthy();
    expect(screen.getByText(pt.triggers.disabled)).toBeTruthy();
    expect(screen.getByText("2,5 ms")).toBeTruthy();
    expect(screen.getByText(/usada por 2 triggers/)).toBeTruthy();
    expect(container.querySelector("details pre")?.textContent).toBe(
      "CREATE TRIGGER orders_total;\n\nCREATE FUNCTION public.sum_orders();",
    );
    expect(screen.queryByText(pt.triggers.tracking_off)).toBeNull();
    expect(container.textContent).not.toMatch(/triggers\.[a-z]|\{\{/);
  });

  it("explains how to count runs when the server does not", async () => {
    await renderView([{ ...postgresTrigger, calls: null, totalMs: null, tracking: "none" }]);
    expect(await screen.findByText(pt.triggers.tracking_off)).toBeTruthy();
    expect(screen.queryByText(pt.triggers.not_counted)).toBeNull();
  });

  it("does not claim MySQL has no triggers without naming the permission", async () => {
    await renderView([], "mysql");
    expect(await screen.findByText(pt.triggers.mysql_hint)).toBeTruthy();
  });

  it("shows engines that report only the code, and the real error", async () => {
    await renderView([{ name: "on_item", definition: "CREATE TRIGGER on_item" }], "sqlite");
    expect(await screen.findByText("CREATE TRIGGER on_item")).toBeTruthy();
    cleanup();
    await renderView(new Error("connection refused"));
    expect(await screen.findByText("connection refused")).toBeTruthy();
  });
});
