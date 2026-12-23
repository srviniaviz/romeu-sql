import { useEffect, useMemo, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import {
  ChevronLeft,
  ChevronRight,
  Database,
  KeyRound,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Shield,
  Shuffle,
  Terminal,
  Users,
  X,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { cn } from "@/lib/utils";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { SqlEditor } from "@/components/ui/SqlEditor";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import type { Connection } from "@/lib/useConnections";
import type { ClusterUserInfo, UserPermission } from "@/domain/database/types";
import {
  buildMysqlPermissionSql,
  buildPostgresPermissionSql,
  buildSqlServerPermissionSql,
  matchingPreset,
  mysqlAccount,
  NO_PERMISSIONS,
  presetPermissions,
  privilegeName,
  quoteDouble,
  quoteMysqlString,
  quoteSingle,
  quoteSqlServerIdentifier,
  supportedPermissions,
  toRolePermissions,
  type PermissionPreset,
  type RolePermissions,
} from "@/domain/database/rolePermissions";
import {
  executeSql,
  listClusterPermissions,
  listClusterUsers,
  listGlobalPrivileges,
  listRolePermissions,
} from "@/domain/database/service";

interface Props {
  connection: Connection | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

interface UserEditorState {
  mode: "create" | "edit";
  /** The user as last read from the server, to save only what changed. */
  original?: ClusterUserInfo & { permissions: RolePermissions };
  username: string;
  host: string;
  password: string;
  canLogin: boolean;
  isAdmin: boolean;
  roleInfo: string;
  permissions: RolePermissions;
}

function adminTemplate(connection: Connection) {
  if (connection.type === "postgres") {
    return `CREATE ROLE analyst LOGIN PASSWORD 'change-me';\nGRANT CONNECT ON DATABASE ${quoteDouble(connection.database || "postgres")} TO analyst;`;
  }

  if (connection.type === "mysql") {
    return "CREATE USER 'analyst'@'%' IDENTIFIED BY 'change-me';\nGRANT SELECT ON *.* TO 'analyst'@'%';";
  }

  if (connection.type === "sqlserver") {
    return "CREATE LOGIN analyst WITH PASSWORD = 'change-me';\nCREATE USER analyst FOR LOGIN analyst;";
  }

  return "-- SQLite does not have cluster users. Use file permissions outside the database.";
}

function buildCreateUserSql(connection: Connection, state: UserEditorState, before: RolePermissions) {
  const username = state.username.trim();
  const host = state.host.trim() || "%";
  const password = state.password;

  if (connection.type === "postgres") {
    const attrs = [state.canLogin ? "LOGIN" : "NOLOGIN", state.isAdmin ? "SUPERUSER" : "NOSUPERUSER"];
    if (password) attrs.push(`PASSWORD ${quoteSingle(password)}`);
    return [
      `CREATE ROLE ${quoteDouble(username)} WITH ${attrs.join(" ")};`,
      ...buildPostgresPermissionSql(connection.database || "postgres", username, NO_PERMISSIONS, state.permissions),
    ].join("\n");
  }

  if (connection.type === "mysql") {
    const account = mysqlAccount(username, host);
    return [
      `CREATE USER ${account} IDENTIFIED BY ${quoteMysqlString(password || "change-me")};`,
      ...(state.isAdmin ? [`GRANT ALL PRIVILEGES ON *.* TO ${account} WITH GRANT OPTION;`] : []),
      ...buildMysqlPermissionSql(connection.database, account, before, state.permissions),
    ].join("\n");
  }

  if (connection.type === "sqlserver") {
    const statements = [
      `CREATE LOGIN ${quoteSqlServerIdentifier(username)} WITH PASSWORD = ${quoteSingle(password || "Change-me-123!")};`,
      `CREATE USER ${quoteSqlServerIdentifier(username)} FOR LOGIN ${quoteSqlServerIdentifier(username)};`,
    ];
    if (!state.canLogin) statements.push(`ALTER LOGIN ${quoteSqlServerIdentifier(username)} DISABLE;`);
    if (state.isAdmin) statements.push(`ALTER SERVER ROLE [sysadmin] ADD MEMBER ${quoteSqlServerIdentifier(username)};`);
    statements.push(...buildSqlServerPermissionSql(username, NO_PERMISSIONS, state.permissions));
    return statements.join("\n");
  }

  return "";
}

function buildEditUserSql(connection: Connection, state: UserEditorState, globalPrivileges: string[]) {
  const username = state.original?.name || state.username.trim();
  const host = state.host.trim() || state.roleInfo || "%";
  const loginChanged = state.canLogin !== state.original?.canLogin;
  const adminChanged = state.isAdmin !== state.original?.isAdmin;
  const before = state.original?.permissions ?? NO_PERMISSIONS;

  if (connection.type === "postgres") {
    const attrs: string[] = [];
    if (loginChanged) attrs.push(state.canLogin ? "LOGIN" : "NOLOGIN");
    if (adminChanged) attrs.push(state.isAdmin ? "SUPERUSER" : "NOSUPERUSER");
    if (state.password) attrs.push(`PASSWORD ${quoteSingle(state.password)}`);
    return [
      ...(attrs.length ? [`ALTER ROLE ${quoteDouble(username)} WITH ${attrs.join(" ")};`] : []),
      ...buildPostgresPermissionSql(connection.database || "postgres", username, before, state.permissions),
    ].join("\n");
  }

  if (connection.type === "mysql") {
    const account = mysqlAccount(username, host);
    const statements: string[] = [];
    if (state.password) statements.push(`ALTER USER ${account} IDENTIFIED BY ${quoteMysqlString(state.password)};`);
    if (adminChanged && state.isAdmin) {
      statements.push(`GRANT ALL PRIVILEGES ON *.* TO ${account} WITH GRANT OPTION;`);
    } else if (adminChanged) {
      if (globalPrivileges.length) statements.push(`REVOKE ${globalPrivileges.join(", ")} ON *.* FROM ${account};`);
      statements.push(`REVOKE GRANT OPTION ON *.* FROM ${account};`);
    }
    statements.push(...buildMysqlPermissionSql(connection.database, account, before, state.permissions));
    return statements.join("\n");
  }

  if (connection.type === "sqlserver") {
    const login = quoteSqlServerIdentifier(username);
    const statements: string[] = [];
    if (loginChanged) statements.push(`ALTER LOGIN ${login} ${state.canLogin ? "ENABLE" : "DISABLE"};`);
    if (state.password) statements.push(`ALTER LOGIN ${login} WITH PASSWORD = ${quoteSingle(state.password)};`);
    if (adminChanged) statements.push(`ALTER SERVER ROLE [sysadmin] ${state.isAdmin ? "ADD" : "DROP"} MEMBER ${login};`);
    statements.push(...buildSqlServerPermissionSql(username, before, state.permissions));
    return statements.join("\n");
  }

  return "";
}

async function buildUserEditorSql(connection: Connection, state: UserEditorState) {
  if (state.mode === "create") {
    // How a MySQL grant must spell the database name depends on the server.
    const scope = connection.type === "mysql"
      ? toRolePermissions(await listRolePermissions(connection, state.username.trim(), state.host.trim() || "%")).scope
      : null;
    return buildCreateUserSql(connection, state, { ...NO_PERMISSIONS, scope });
  }
  const { original } = state;
  const globalPrivileges = connection.type === "mysql" && original?.isAdmin && !state.isAdmin
    ? await listGlobalPrivileges(connection, original.name, original.role)
    : [];
  return buildEditUserSql(connection, state, globalPrivileges);
}

function userEditorFromUser(user: ClusterUserInfo, permissions: RolePermissions): UserEditorState {
  return {
    mode: "edit",
    original: { ...user, permissions },
    username: user.name,
    host: user.role,
    password: "",
    canLogin: user.canLogin,
    isAdmin: user.isAdmin,
    roleInfo: user.role,
    permissions,
  };
}

function newUserEditor(connection: Connection): UserEditorState {
  return {
    mode: "create",
    username: "",
    host: "%",
    password: "",
    canLogin: true,
    isAdmin: false,
    roleInfo: "%",
    permissions: { ...NO_PERMISSIONS, granted: presetPermissions(connection.type, "viewer") },
  };
}

function generateSecurePassword(length = 28) {
  const chars = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%^&*()-_=+[]{}";
  const random = new Uint32Array(length);
  crypto.getRandomValues(random);
  return Array.from(random, (value) => chars[value % chars.length]).join("");
}

function clampPage(page: number, totalPages: number) {
  return Math.min(Math.max(page, 1), Math.max(totalPages, 1));
}

function pageBounds(page: number, pageSize: number, total: number) {
  if (total === 0) return "0 - 0 of 0";
  const start = (page - 1) * pageSize + 1;
  const end = Math.min(page * pageSize, total);
  return `${start} - ${end} of ${total}`;
}

function getErrorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "Command failed.";
}

export function ClusterManagerModal({ connection, open, onOpenChange }: Props) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [activeTab, setActiveTab] = useState("overview");
  const [search, setSearch] = useState("");
  const [adminSql, setAdminSql] = useState("");
  const [usersPage, setUsersPage] = useState(1);
  const [permissionsPage, setPermissionsPage] = useState(1);
  const [usersPageSize, setUsersPageSize] = useState(10);
  const [permissionsPageSize, setPermissionsPageSize] = useState(12);
  const [userEditor, setUserEditor] = useState<UserEditorState | null>(null);

  const enabled = open && !!connection;
  const usersQueryKey = ["clusterUsers", connection?.id, connection?.database];
  const permissionsQueryKey = ["clusterPermissions", connection?.id, connection?.database];

  const {
    data: users = [],
    isFetching: fetchingUsers,
    error: usersError,
    refetch: refetchUsers,
  } = useQuery({
    queryKey: usersQueryKey,
    queryFn: () => listClusterUsers(connection!),
    enabled,
  });

  const {
    data: permissions = [],
    isFetching: fetchingPermissions,
    error: permissionsError,
    refetch: refetchPermissions,
  } = useQuery({
    queryKey: permissionsQueryKey,
    queryFn: () => listClusterPermissions(connection!),
    enabled,
  });

  const executeMutation = useMutation({
    mutationFn: (query: string) => executeSql(connection!, query),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: usersQueryKey });
      queryClient.invalidateQueries({ queryKey: permissionsQueryKey });
    },
  });

  const userMutation = useMutation({
    mutationFn: async (state: UserEditorState) => {
      if (!connection) throw new Error(t("cluster.no_active_connection"));
      const query = await buildUserEditorSql(connection, state);
      if (!query.trim()) {
        if (connection.type !== "sqlite") return;
        throw new Error(t("cluster.unsupported_user_management"));
      }
      await executeSql(connection, query);
    },
    onSuccess: () => {
      setUserEditor(null);
      queryClient.invalidateQueries({ queryKey: usersQueryKey });
      queryClient.invalidateQueries({ queryKey: permissionsQueryKey });
    },
  });

  const loadEditorMutation = useMutation({
    mutationFn: async (user: ClusterUserInfo) =>
      connection && connection.type !== "sqlite"
        ? toRolePermissions(await listRolePermissions(connection, user.name, user.role))
        : NO_PERMISSIONS,
  });
  const { reset: resetEditorLoad } = loadEditorMutation;

  // Every SQL Server entry is a login, and a disabled one must stay listed to be enabled again.
  const loginUsers = useMemo(
    () => users.filter((user) => user.canLogin || connection?.type === "sqlserver"),
    [users, connection?.type]
  );

  const filteredUsers = useMemo(() => {
    const term = search.trim().toLowerCase();
    if (!term) return loginUsers;
    return loginUsers.filter((user) =>
      [user.name, user.role, user.canLogin ? "login" : "group", user.isAdmin ? "admin" : "user"]
        .some((value) => String(value).toLowerCase().includes(term))
    );
  }, [loginUsers, search]);

  const filteredPermissions = useMemo(() => {
    const term = search.trim().toLowerCase();
    if (!term) return permissions;
    return permissions.filter((permission) =>
      [permission.principal, permission.objectName, permission.privilege]
        .some((value) => String(value).toLowerCase().includes(term))
    );
  }, [permissions, search]);

  const usersTotalPages = Math.max(1, Math.ceil(filteredUsers.length / usersPageSize));
  const permissionsTotalPages = Math.max(1, Math.ceil(filteredPermissions.length / permissionsPageSize));
  const safeUsersPage = clampPage(usersPage, usersTotalPages);
  const safePermissionsPage = clampPage(permissionsPage, permissionsTotalPages);
  const pagedUsers = filteredUsers.slice(
    (safeUsersPage - 1) * usersPageSize,
    safeUsersPage * usersPageSize
  );
  const pagedPermissions = filteredPermissions.slice(
    (safePermissionsPage - 1) * permissionsPageSize,
    safePermissionsPage * permissionsPageSize
  );

  const refreshAll = () => {
    void refetchUsers();
    void refetchPermissions();
  };

  const startNewUser = () => {
    if (connection) setUserEditor(newUserEditor(connection));
  };

  const startEditUser = (user: ClusterUserInfo) => {
    // Per-call callbacks are dropped by reset(), so a late answer cannot open the editor on another connection.
    loadEditorMutation.mutate(user, {
      onSuccess: (permissions) => setUserEditor(userEditorFromUser(user, permissions)),
    });
  };

  useEffect(() => {
    resetEditorLoad();
    if (open && connection) {
      setAdminSql(adminTemplate(connection));
    }
  }, [connection, open, resetEditorLoad]);

  useEffect(() => {
    setUsersPage(1);
    setPermissionsPage(1);
  }, [search, activeTab]);

  if (!connection) return null;

  const loading = fetchingUsers || fetchingPermissions;
  const error = usersError || permissionsError || loadEditorMutation.error;

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent showCloseButton={false} className="max-h-[86vh] gap-0 overflow-hidden rounded-lg border-border/50 bg-background p-0 text-foreground shadow-2xl sm:max-w-[920px]">
        <DialogHeader className="border-b border-border/30 px-6 py-5 pr-24">
          <div className="flex items-start justify-between gap-4">
            <div className="flex min-w-0 items-center gap-3">
              <div className="flex size-10 items-center justify-center rounded-md bg-primary/10 text-primary">
                <Shield size={20} />
              </div>
              <div className="min-w-0">
                <DialogTitle className="truncate text-[18px] font-semibold tracking-tight">
                  {t("cluster.manager")}
                </DialogTitle>
                <DialogDescription className="truncate text-[12px] text-muted-foreground">
                  {connection.name} · {connection.host}:{connection.port} · {connection.type}
                </DialogDescription>
              </div>
            </div>
            <div className="absolute right-4 top-4 flex items-center rounded-md bg-muted/25 p-0.5">
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                className="size-7 rounded-[5px] text-muted-foreground hover:bg-background hover:text-foreground"
                onClick={refreshAll}
                disabled={loading}
                title={t("cluster.refresh")}
              >
                <RefreshCw size={14} className={loading ? "animate-spin" : ""} />
                <span className="sr-only">{t("cluster.refresh")}</span>
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                className="size-7 rounded-[5px] text-muted-foreground hover:bg-background hover:text-foreground"
                onClick={() => onOpenChange(false)}
                title={t("common.cancel")}
              >
                <X size={14} />
                <span className="sr-only">{t("common.cancel")}</span>
              </Button>
            </div>
          </div>
        </DialogHeader>

        <Tabs value={activeTab} onValueChange={setActiveTab} className="flex min-h-0 flex-1 flex-col">
          <div className="flex items-center justify-between gap-4 border-b border-border/25 px-6 py-3">
            <TabsList className="bg-muted/35">
              <TabsTrigger value="overview">{t("common.overview")}</TabsTrigger>
              <TabsTrigger value="members">{t("cluster.users")} {loginUsers.length > 0 && <span className="rounded bg-muted px-1 text-[11px]">{loginUsers.length}</span>}</TabsTrigger>
              <TabsTrigger value="permissions">{t("cluster.permissions")} {permissions.length > 0 && <span className="rounded bg-muted px-1 text-[11px]">{permissions.length}</span>}</TabsTrigger>
              <TabsTrigger value="sql">{t("cluster.admin_sql")}</TabsTrigger>
            </TabsList>
            <div className="relative w-[300px] max-w-[40vw]">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground/60" />
              <Input
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                placeholder={activeTab === "permissions" ? t("cluster.search_permissions") : t("cluster.search_users")}
                className="h-8 rounded-md border-border/50 bg-background pl-8 text-[12px] shadow-none"
              />
            </div>
          </div>

          <div className="min-h-0 flex-1 overflow-auto px-6 py-5">
            {error && (
              <div className="mb-4 rounded-md bg-destructive/10 px-3 py-2 text-[12px] text-destructive">
                {getErrorMessage(error)}
              </div>
            )}

            <TabsContent value="overview" className="m-0 space-y-4">
              <div className="grid grid-cols-3 gap-3">
                <div className="rounded-lg bg-muted/35 p-4">
                  <Database className="mb-3 text-primary" size={18} />
                  <div className="text-[11px] text-muted-foreground">{t("cluster.database")}</div>
                  <div className="mt-1 truncate text-[15px] font-semibold">{connection.database}</div>
                </div>
                <div className="rounded-lg bg-muted/35 p-4">
                  <Users className="mb-3 text-primary" size={18} />
                  <div className="text-[11px] text-muted-foreground">{t("cluster.login_users")}</div>
                  <div className="mt-1 text-[15px] font-semibold">{loginUsers.length}</div>
                </div>
                <div className="rounded-lg bg-muted/35 p-4">
                  <KeyRound className="mb-3 text-primary" size={18} />
                  <div className="text-[11px] text-muted-foreground">{t("cluster.permission_entries")}</div>
                  <div className="mt-1 text-[15px] font-semibold">{permissions.length}</div>
                </div>
              </div>

              <div className="rounded-lg bg-muted/25 p-4 text-[12px] leading-5 text-muted-foreground">
                Use this manager for cluster-level inspection and administrative SQL. Role creation,
                grants, revokes, and password changes still depend on the permissions of the connected database user.
              </div>
            </TabsContent>

            <TabsContent value="members" className="m-0">
              <div className="mb-3 flex items-center justify-between gap-3">
                <div className="text-[12px] text-muted-foreground">
                  {t("cluster.users_count", { count: filteredUsers.length })}
                </div>
                <Button type="button" size="sm" className="h-8 rounded-md text-[12px]" onClick={startNewUser}>
                  <Plus size={14} />
                  {t("cluster.new_user")}
                </Button>
              </div>
              <div className="overflow-hidden rounded-lg bg-muted/20">
                <div className="grid grid-cols-[minmax(160px,1fr)_150px_90px_90px_80px] gap-3 px-4 py-2 text-[11px] font-medium text-muted-foreground">
                  <span>{t("cluster.user_role")}</span>
                  <span>{t("data_preview.type")}</span>
                  <span>{t("cluster.login")}</span>
                  <span>{t("cluster.admin")}</span>
                  <span className="text-right">{t("cluster.actions")}</span>
                </div>
                {pagedUsers.map((user) => (
                  <div key={`${user.name}:${user.role}`} className="group grid grid-cols-[minmax(160px,1fr)_150px_90px_90px_80px] items-center gap-3 px-4 py-2 text-[12px] transition-colors hover:bg-muted/35">
                    <span className="truncate font-medium">{user.name}</span>
                    <span className="truncate text-muted-foreground">{user.role}</span>
                    <span>{user.canLogin ? t("data_preview.yes") : t("data_preview.no")}</span>
                    <span className={user.isAdmin ? "text-primary" : "text-muted-foreground"}>{user.isAdmin ? t("data_preview.yes") : t("data_preview.no")}</span>
                    <span className="flex justify-end">
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon-xs"
                        className="opacity-70 hover:opacity-100"
                        title={t("cluster.edit_user", { name: user.name })}
                        disabled={loadEditorMutation.isPending}
                        onClick={() => startEditUser(user)}
                      >
                        {loadEditorMutation.isPending && loadEditorMutation.variables === user
                          ? <RefreshCw size={13} className="animate-spin" />
                          : <Pencil size={13} />}
                      </Button>
                    </span>
                  </div>
                ))}
                {!loading && pagedUsers.length === 0 && (
                  <div className="px-4 py-8 text-center text-[12px] text-muted-foreground">{t("cluster.no_users")}</div>
                )}
              </div>
              <div className="mt-3 flex items-center justify-between">
                <PageSizeSelect value={usersPageSize} onChange={setUsersPageSize} />
                <Pager
                  page={safeUsersPage}
                  totalPages={usersTotalPages}
                  label={pageBounds(safeUsersPage, usersPageSize, filteredUsers.length)}
                  onPageChange={setUsersPage}
                />
              </div>
            </TabsContent>

            <TabsContent value="permissions" className="m-0">
              <div className="mb-3 text-[12px] text-muted-foreground">
                {t("cluster.permission_entries_count", { count: filteredPermissions.length })}
              </div>
              <div className="overflow-hidden rounded-lg bg-muted/20">
                <div className="grid grid-cols-[180px_1fr_180px] gap-3 px-4 py-2 text-[11px] font-medium text-muted-foreground">
                  <span>{t("cluster.principal")}</span>
                  <span>{t("cluster.object")}</span>
                  <span>{t("cluster.privilege")}</span>
                </div>
                {pagedPermissions.map((permission, index) => (
                  <div key={`${permission.principal}:${permission.objectName}:${permission.privilege}:${index}`} className="grid grid-cols-[180px_1fr_180px] gap-3 px-4 py-2 text-[12px] transition-colors hover:bg-muted/35">
                    <span className="truncate font-medium">{permission.principal}</span>
                    <span className="truncate text-muted-foreground">{permission.objectName}</span>
                    <span className="truncate text-primary">{permission.privilege}</span>
                  </div>
                ))}
                {!loading && pagedPermissions.length === 0 && (
                  <div className="px-4 py-8 text-center text-[12px] text-muted-foreground">{t("cluster.no_permissions")}</div>
                )}
              </div>
              <div className="mt-3 flex items-center justify-between">
                <PageSizeSelect value={permissionsPageSize} onChange={setPermissionsPageSize} />
                <Pager
                  page={safePermissionsPage}
                  totalPages={permissionsTotalPages}
                  label={pageBounds(safePermissionsPage, permissionsPageSize, filteredPermissions.length)}
                  onPageChange={setPermissionsPage}
                />
              </div>
            </TabsContent>

            <TabsContent value="sql" className="m-0 space-y-3">
              <div className="h-[260px] overflow-hidden rounded-lg bg-muted/25">
                <SqlEditor
                  value={adminSql}
                  onChange={setAdminSql}
                  minHeight="260px"
                  completions={["CREATE ROLE", "CREATE USER", "GRANT", "REVOKE", "ALTER USER", "DROP ROLE", "DROP USER"]}
                />
              </div>
              <div className="flex items-center justify-between">
                <div className="text-[12px] text-muted-foreground">
                  {executeMutation.isError ? (
                    <span className="text-destructive">{getErrorMessage(executeMutation.error)}</span>
                  ) : executeMutation.isSuccess ? (
                    <span className="text-primary">{t("cluster.command_ok")}</span>
                  ) : (
                    t("cluster.admin_sql_hint")
                  )}
                </div>
                <Button
                  type="button"
                  className="h-8 rounded-md px-3 text-[12px]"
                  disabled={executeMutation.isPending || !adminSql.trim()}
                  onClick={() => executeMutation.mutate(adminSql.trim())}
                >
                  <Terminal size={14} />
                  {t("cluster.run_sql")}
                </Button>
              </div>
            </TabsContent>
          </div>
        </Tabs>
        <UserEditorDialog
          connection={connection}
          state={userEditor}
          loading={userMutation.isPending}
          error={userMutation.isError ? getErrorMessage(userMutation.error) : ""}
          onChange={setUserEditor}
          onClose={() => setUserEditor(null)}
          onSave={(next) => userMutation.mutate(next)}
        />
      </DialogContent>
    </Dialog>
  );
}

function UserEditorDialog({
  connection,
  state,
  loading,
  error,
  onChange,
  onClose,
  onSave,
}: {
  connection: Connection;
  state: UserEditorState | null;
  loading: boolean;
  error: string;
  onChange: (state: UserEditorState | null) => void;
  onClose: () => void;
  onSave: (state: UserEditorState) => void;
}) {
  const { t } = useTranslation();
  if (!state) return null;

  const isCreate = state.mode === "create";
  const supportsLoginToggle = connection.type === "postgres" || connection.type === "sqlserver";
  const supportsAdminToggle = connection.type !== "sqlite";
  const supportsHost = connection.type === "mysql";
  const saveDisabled = loading || !state.username.trim() || (isCreate && !state.password.trim());

  const update = (patch: Partial<UserEditorState>) => {
    onChange({ ...state, ...patch });
  };
  const applyPreset = (preset: PermissionPreset) => {
    onChange({
      ...state,
      permissions: { ...state.permissions, granted: presetPermissions(connection.type, preset), partial: [] },
      isAdmin: preset === "admin",
      canLogin: true,
    });
  };
  const togglePermission = (permission: UserPermission, checked: boolean) => {
    const granted = state.permissions.granted.filter((item) => item !== permission);
    update({
      permissions: {
        ...state.permissions,
        granted: checked ? [...granted, permission] : granted,
        partial: state.permissions.partial.filter((item) => item !== permission),
      },
    });
  };
  const activePreset = matchingPreset(connection.type, state.permissions, state.isAdmin);
  const permissions = supportedPermissions(connection.type);
  const permissionDescription = (permission: UserPermission) => {
    if (connection.type === "postgres") return t(`cluster.permission_descriptions.${permission}`);
    const target = connection.type === "sqlserver" && permission !== "connect" ? "dbo" : connection.database;
    return t("cluster.privilege_on", { privilege: privilegeName(connection.type, permission), target });
  };

  const presetOptions = [
    { value: "viewer" as const, label: t("cluster.viewer"), description: t("cluster.viewer_desc") },
    { value: "editor" as const, label: t("cluster.editor"), description: t("cluster.editor_desc") },
    { value: "admin" as const, label: t("cluster.admin"), description: t("cluster.admin_desc") },
  ];

  return (
    <Dialog open onOpenChange={(nextOpen) => {
      if (!nextOpen) onClose();
    }}>
      <DialogContent className="flex max-h-[86vh] w-[calc(100vw-64px)] max-w-none flex-col gap-0 overflow-hidden rounded-xl border-border/60 bg-background p-0 shadow-2xl sm:max-w-[880px]">
        <DialogHeader className="border-b border-border/25 px-6 py-5 pr-14">
          <div className="flex items-start gap-3">
            <div className="mt-0.5 flex size-9 items-center justify-center rounded-lg bg-primary/10 text-primary">
              <Users size={17} />
            </div>
            <div className="min-w-0">
              <DialogTitle className="truncate text-[17px] font-semibold tracking-tight">
                {isCreate ? t("cluster.new_cluster_user") : t("cluster.edit_user", { name: state.original?.name })}
              </DialogTitle>
              <DialogDescription className="mt-1 truncate text-[12px]">
                {connection.name} · {connection.database} · {connection.type}
              </DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <div className="min-h-0 flex-1 overflow-y-auto px-6 py-5 custom-scrollbar">
          {error && (
            <div className="mb-4 rounded-md bg-destructive/10 px-3 py-2 text-[12px] text-destructive">
              {error}
            </div>
          )}

          <div className="grid gap-6 lg:grid-cols-[minmax(320px,380px)_1fr]">
            <section className="space-y-5">
              <div className="grid grid-cols-[1fr_150px] gap-3">
                <div className="space-y-2">
                  <Label>{t("cluster.user_name")}</Label>
                  <Input
                    value={state.username}
                    disabled={!isCreate}
                    onChange={(event) => update({ username: event.target.value })}
                    placeholder="analyst"
                    className="h-9 rounded-md border-border/50 bg-muted/20 text-[13px] shadow-none"
                  />
                </div>

                {supportsHost ? (
                  <div className="space-y-2">
                    <Label>{t("cluster.host")}</Label>
                    <Input
                      value={state.host}
                      disabled={!isCreate}
                      onChange={(event) => update({ host: event.target.value })}
                      placeholder="%"
                      className="h-9 rounded-md border-border/50 bg-muted/20 text-[13px] shadow-none"
                    />
                  </div>
                ) : (
                  <div className="space-y-2">
                    <Label>{t("cluster.role_type")}</Label>
                    <Input
                      value={state.roleInfo}
                      disabled
                      className="h-9 rounded-md border-border/40 bg-muted/30 text-[13px] shadow-none"
                    />
                  </div>
                )}
              </div>

              <div className="space-y-2">
                <Label>{isCreate ? t("cluster.password") : t("cluster.new_password")}</Label>
                <div className="grid grid-cols-[1fr_auto] gap-2">
                  <Input
                    type="text"
                    value={state.password}
                    onChange={(event) => update({ password: event.target.value })}
                    placeholder={isCreate ? t("cluster.set_initial_password") : t("cluster.keep_password")}
                    className="h-9 rounded-md border-border/50 bg-muted/20 font-mono text-[13px] shadow-none"
                  />
                  <Button
                    type="button"
                    variant="outline"
                    className="h-9 rounded-md border-border/50 bg-muted/10 px-3 text-[12px] shadow-none hover:bg-muted/35"
                    onClick={() => update({ password: generateSecurePassword() })}
                  >
                    <Shuffle size={13} />
                    {t("cluster.generate")}
                  </Button>
                </div>
              </div>

              <div className="space-y-2">
                <Label>{t("cluster.permission_preset")}</Label>
                <div className="grid grid-cols-3 rounded-lg bg-muted/25 p-1">
                  {presetOptions.map((preset) => (
                    <button
                      key={preset.value}
                      type="button"
                      onClick={() => applyPreset(preset.value)}
                      className={cn(
                        "rounded-md px-3 py-2 text-left transition-colors hover:bg-background/70",
                        activePreset === preset.value && "bg-background text-foreground shadow-sm ring-1 ring-border/60"
                      )}
                    >
                      <span className="block text-[12px] font-medium">{preset.label}</span>
                      <span className="mt-0.5 block truncate text-[11px] text-muted-foreground">{preset.description}</span>
                    </button>
                  ))}
                </div>
              </div>

              <div className="divide-y divide-border/25 rounded-lg bg-muted/15">
                <PermissionSwitch
                  checked={state.canLogin}
                  disabled={!supportsLoginToggle}
                  title={t("cluster.can_login")}
                  description={supportsLoginToggle ? t("cluster.can_login_desc") : t("cluster.login_auto_desc")}
                  onCheckedChange={(checked) => update({ canLogin: checked })}
                />
                <PermissionSwitch
                  checked={state.isAdmin}
                  disabled={!supportsAdminToggle}
                  title={t("cluster.admin")}
                  description={
                    connection.type === "postgres"
                      ? t("cluster.admin_pg_desc")
                      : connection.type === "mysql"
                        ? t("cluster.admin_mysql_desc")
                        : connection.type === "sqlserver"
                          ? t("cluster.admin_sqlserver_desc")
                          : t("cluster.admin_sqlite_desc")
                  }
                  onCheckedChange={(checked) => update({ isAdmin: checked })}
                />
              </div>
            </section>

            <section className="min-w-0 space-y-2">
              <div className="flex items-center justify-between">
                <Label>{t("cluster.specific_permissions")}</Label>
                <span className="text-[11px] text-muted-foreground">{state.permissions.granted.length}/{permissions.length}</span>
              </div>
              <div className="grid max-h-[420px] gap-x-5 overflow-auto rounded-lg bg-muted/15 p-3 sm:grid-cols-2 custom-scrollbar">
                {permissions.map((permission) => {
                  const partial = state.permissions.partial.includes(permission);
                  return (
                    <label key={permission} className="flex items-start gap-2.5 rounded-md px-2 py-2 text-[12px] hover:bg-background/60">
                      <Checkbox
                        checked={partial ? "indeterminate" : state.permissions.granted.includes(permission)}
                        onCheckedChange={(checked) => togglePermission(permission, checked === true)}
                      />
                      <span className="min-w-0">
                        <span className="block font-medium text-foreground">{t(`cluster.permission_labels.${permission}`)}</span>
                        <span className="block text-[11px] text-muted-foreground">{permissionDescription(permission)}</span>
                        {partial && <span className="block text-[11px] text-primary">{t("cluster.partial_permission")}</span>}
                        {state.permissions.global.includes(permission) && <span className="block text-[11px] text-primary">{t("cluster.global_permission")}</span>}
                      </span>
                    </label>
                  );
                })}
              </div>
            </section>
          </div>

        </div>

        <DialogFooter className="border-t border-border/25 bg-muted/10 px-6 py-4">
          <Button type="button" variant="ghost" className="h-8 rounded-md text-[12px]" onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button
            type="button"
            className="h-8 min-w-[116px] rounded-md text-[12px]"
            disabled={saveDisabled}
            onClick={() => onSave(state)}
          >
            {loading ? t("cluster.saving") : isCreate ? t("cluster.create_user") : t("cluster.save_changes")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function PermissionSwitch({
  checked,
  disabled,
  title,
  description,
  onCheckedChange,
}: {
  checked: boolean;
  disabled?: boolean;
  title: string;
  description: string;
  onCheckedChange: (checked: boolean) => void;
}) {
  return (
    <label className={cn(
      "flex items-center gap-3 px-3 py-2.5 text-[12px]",
      disabled ? "cursor-not-allowed opacity-55" : "cursor-pointer"
    )}>
      <Checkbox
        checked={checked}
        disabled={disabled}
        onCheckedChange={(next) => onCheckedChange(next === true)}
      />
      <span className="min-w-0 flex-1">
        <span className="block font-medium text-foreground">{title}</span>
        <span className="block text-[11px] text-muted-foreground">{description}</span>
      </span>
    </label>
  );
}

function PageSizeSelect({
  value,
  onChange,
}: {
  value: number;
  onChange: (value: number) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex items-center gap-2 text-[12px] text-muted-foreground">
      <span>{t("cluster.rows")}</span>
      <Select value={String(value)} onValueChange={(next) => onChange(Number(next))}>
        <SelectTrigger className="h-8 w-[76px] rounded-md border-border/50 bg-background text-[12px] shadow-none">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {[10, 25, 50, 100].map((size) => (
            <SelectItem key={size} value={String(size)}>
              {size}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </div>
  );
}

function Pager({
  page,
  totalPages,
  label,
  onPageChange,
}: {
  page: number;
  totalPages: number;
  label: string;
  onPageChange: (page: number) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex items-center gap-2 text-[12px] text-muted-foreground">
      <span>{label}</span>
      <Button
        type="button"
        variant="ghost"
        size="icon-xs"
        disabled={page <= 1}
        onClick={() => onPageChange(page - 1)}
        title={t("cluster.previous_page")}
      >
        <ChevronLeft size={14} />
      </Button>
      <span className="min-w-14 text-center">
        {page} / {totalPages}
      </span>
      <Button
        type="button"
        variant="ghost"
        size="icon-xs"
        disabled={page >= totalPages}
        onClick={() => onPageChange(page + 1)}
        title={t("cluster.next_page")}
      >
        <ChevronRight size={14} />
      </Button>
    </div>
  );
}

