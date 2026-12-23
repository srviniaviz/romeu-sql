import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Connection } from "@/domain/connections/types";
import { executeSql, listClusterUsers, listGlobalPrivileges, listRolePermissions } from "@/domain/database/service";
import { ClusterManagerModal } from "./ClusterManagerModal";

vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));
vi.mock("@/components/ui/SqlEditor", () => ({ SqlEditor: () => null }));
vi.mock("@/domain/database/service", () => ({
  executeSql: vi.fn(async () => ({ query: "" })),
  listClusterPermissions: vi.fn(async () => []),
  listClusterUsers: vi.fn(async () => [{ name: "walker", role: "login role", canLogin: true, isAdmin: false }]),
  listGlobalPrivileges: vi.fn(async () => ["SELECT", "SUPER"]),
  listRolePermissions: vi.fn(),
}));

const connection = { id: "1", name: "app", type: "postgres", host: "localhost", port: "5432", database: "app" } as Connection;

afterEach(cleanup);
beforeEach(() => {
  vi.mocked(executeSql).mockClear();
  vi.mocked(listRolePermissions).mockResolvedValue([
    { permission: "connect", granted: true, partial: false, global: false, scope: null },
    { permission: "delete", granted: true, partial: false, global: false, scope: null },
    { permission: "select", granted: false, partial: true, global: false, scope: null },
  ]);
});

async function openEditor(target = connection) {
  render(
    <QueryClientProvider client={new QueryClient()}>
      <ClusterManagerModal connection={target} open onOpenChange={() => {}} />
    </QueryClientProvider>
  );
  fireEvent.mouseDown(await screen.findByRole("tab", { name: /cluster.users/ }), { button: 0 });
  fireEvent.click(await screen.findByTitle("cluster.edit_user"));
  await screen.findByText("cluster.specific_permissions");
}

const permission = (name: string) =>
  screen.getByRole("checkbox", { name: new RegExp(`permission_labels.${name}`) });

it("shows the saved permissions and revokes the one that is unchecked", async () => {
  await openEditor();

  expect(permission("delete").getAttribute("aria-checked")).toBe("true");
  expect(permission("select").getAttribute("aria-checked")).toBe("mixed");
  expect(permission("insert").getAttribute("aria-checked")).toBe("false");

  fireEvent.click(permission("delete"));
  fireEvent.click(screen.getByText("cluster.save_changes"));

  await waitFor(() => expect(executeSql).toHaveBeenCalledWith(connection, [
    'REVOKE DELETE ON ALL TABLES IN SCHEMA public FROM "walker";',
    'ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE DELETE ON TABLES FROM "walker";',
  ].join("\n")));
});

it("closes without running SQL when nothing changed", async () => {
  await openEditor();
  fireEvent.click(screen.getByText("cluster.save_changes"));

  await waitFor(() => expect(screen.queryByText("cluster.specific_permissions")).toBeNull());
  expect(executeSql).not.toHaveBeenCalled();
});

it("keeps the permissions of a MySQL user when only the password changes", async () => {
  const mysql = { ...connection, type: "mysql" } as Connection;
  vi.mocked(listClusterUsers).mockResolvedValueOnce([{ name: "walker", role: "10.0.0.%", canLogin: true, isAdmin: false }]);
  vi.mocked(listRolePermissions).mockResolvedValue([
    { permission: "select", granted: true, partial: false, global: false, scope: "app" },
    { permission: "insert", granted: false, partial: false, global: true, scope: "app" },
  ]);
  await openEditor(mysql);

  expect(listRolePermissions).toHaveBeenLastCalledWith(mysql, "walker", "10.0.0.%");
  expect(screen.queryByText("cluster.permission_labels.truncate")).toBeNull();
  expect(screen.getAllByText("cluster.global_permission")).toHaveLength(1);

  fireEvent.change(screen.getByPlaceholderText("cluster.keep_password"), { target: { value: "new" } });
  fireEvent.click(screen.getByText("cluster.save_changes"));

  await waitFor(() => expect(executeSql).toHaveBeenCalledWith(mysql, "ALTER USER 'walker'@'10.0.0.%' IDENTIFIED BY 'new';"));
});

it("creates a MySQL user with the database name spelled as the server expects", async () => {
  const mysql = { ...connection, type: "mysql", database: "my_db" } as Connection;
  vi.mocked(listRolePermissions).mockResolvedValue([
    { permission: "select", granted: false, partial: false, global: false, scope: "my_db" },
  ]);
  render(
    <QueryClientProvider client={new QueryClient()}>
      <ClusterManagerModal connection={mysql} open onOpenChange={() => {}} />
    </QueryClientProvider>
  );
  fireEvent.mouseDown(await screen.findByRole("tab", { name: /cluster.users/ }), { button: 0 });
  fireEvent.click(await screen.findByText("cluster.new_user"));
  fireEvent.change(await screen.findByPlaceholderText("analyst"), { target: { value: "ana" } });
  fireEvent.change(screen.getByPlaceholderText("cluster.set_initial_password"), { target: { value: "x" } });
  fireEvent.click(screen.getByRole("button", { name: /cluster.create_user/ }));

  await waitFor(() => expect(executeSql).toHaveBeenCalledWith(mysql, [
    "CREATE USER 'ana'@'%' IDENTIFIED BY 'x';",
    "GRANT SELECT ON `my_db`.* TO 'ana'@'%';",
  ].join("\n")));
});

it("removes MySQL admin by naming the privileges, so grants on other databases survive", async () => {
  const mysql = { ...connection, type: "mysql" } as Connection;
  vi.mocked(listClusterUsers).mockResolvedValueOnce([{ name: "walker", role: "%", canLogin: true, isAdmin: true }]);
  await openEditor(mysql);

  fireEvent.click(screen.getByRole("checkbox", { name: /admin_mysql_desc/ }));
  fireEvent.click(screen.getByText("cluster.save_changes"));

  await waitFor(() => expect(executeSql).toHaveBeenCalledWith(mysql, [
    "REVOKE SELECT, SUPER ON *.* FROM 'walker'@'%';",
    "REVOKE GRANT OPTION ON *.* FROM 'walker'@'%';",
  ].join("\n")));
  expect(listGlobalPrivileges).toHaveBeenCalledWith(mysql, "walker", "%");
});
