import type { DbEngine } from "../connections/types";
import type { RolePermissionInfo, UserPermission } from "./types";

export type PermissionPreset = "viewer" | "editor" | "admin";

export interface RolePermissions {
  granted: UserPermission[];
  /** Held on some objects only. */
  partial: UserPermission[];
  /** Held on every database of the server, which this editor does not change. */
  global: UserPermission[];
  /** MySQL only: the database name exactly as the user's grants spell it. */
  scope?: string | null;
}

export const NO_PERMISSIONS: RolePermissions = { granted: [], partial: [], global: [] };

const TABLE_PRIVILEGES: Partial<Record<UserPermission, string>> = {
  select: "SELECT",
  insert: "INSERT",
  update: "UPDATE",
  delete: "DELETE",
  references: "REFERENCES",
};

/** The privileges each engine can grant and revoke for the whole database. */
const PRIVILEGES: Record<DbEngine, Partial<Record<UserPermission, string>>> = {
  postgres: {
    connect: "CONNECT",
    schemaUsage: "USAGE",
    schemaCreate: "CREATE",
    select: "SELECT",
    insert: "INSERT",
    update: "UPDATE",
    delete: "DELETE",
    truncate: "TRUNCATE",
    references: "REFERENCES",
    trigger: "TRIGGER",
    sequences: "USAGE, SELECT, UPDATE",
  },
  mysql: { schemaCreate: "CREATE", ...TABLE_PRIVILEGES, trigger: "TRIGGER" },
  sqlserver: { connect: "CONNECT", ...TABLE_PRIVILEGES },
  sqlite: {},
};

const PRESETS: Record<Exclude<PermissionPreset, "admin">, UserPermission[]> = {
  viewer: ["connect", "schemaUsage", "select"],
  editor: ["connect", "schemaUsage", "select", "insert", "update", "delete", "sequences"],
};

const POSTGRES_TABLE_PERMISSIONS: UserPermission[] = [
  "select",
  "insert",
  "update",
  "delete",
  "truncate",
  "references",
  "trigger",
];

export function quoteDouble(value: string) {
  return `"${value.replace(/"/g, '""')}"`;
}

export function quoteSingle(value: string) {
  return `'${value.replace(/'/g, "''")}'`;
}

export function quoteSqlServerIdentifier(value: string) {
  return `[${value.replace(/]/g, "]]")}]`;
}

/** MySQL also reads backslashes inside a string as escapes. */
export function quoteMysqlString(value: string) {
  return quoteSingle(value.replace(/\\/g, "\\\\"));
}

export function mysqlAccount(username: string, host: string) {
  return `${quoteMysqlString(username)}@${quoteMysqlString(host)}`;
}

export function supportedPermissions(engine: DbEngine) {
  return Object.keys(PRIVILEGES[engine]) as UserPermission[];
}

export function privilegeName(engine: DbEngine, permission: UserPermission) {
  return PRIVILEGES[engine][permission] ?? "";
}

export function presetPermissions(engine: DbEngine, preset: PermissionPreset) {
  const supported = supportedPermissions(engine);
  return preset === "admin" ? supported : supported.filter((permission) => PRESETS[preset].includes(permission));
}

export function toRolePermissions(rows: RolePermissionInfo[]): RolePermissions {
  const having = (key: "granted" | "partial" | "global") =>
    rows.filter((row) => row[key]).map((row) => row.permission);
  return {
    granted: having("granted"),
    partial: having("partial"),
    global: having("global"),
    scope: rows[0]?.scope,
  };
}

export function matchingPreset(
  engine: DbEngine,
  { granted, partial }: RolePermissions,
  isAdmin: boolean
): PermissionPreset | null {
  if (isAdmin) return "admin";
  if (partial.length) return null;
  return (["viewer", "editor"] as const).find((preset) => {
    const expected = presetPermissions(engine, preset);
    return expected.length === granted.length && expected.every((permission) => granted.includes(permission));
  }) ?? null;
}

/** Only what changed is sent, so access the user did not touch stays as it is. */
function permissionChanges(before: RolePermissions, after: RolePermissions) {
  const kept = [...after.granted, ...after.partial];
  return {
    granted: after.granted.filter((permission) => !before.granted.includes(permission)),
    revoked: [...before.granted, ...before.partial].filter((permission) => !kept.includes(permission)),
  };
}

function privilegeList(engine: DbEngine, permissions: UserPermission[]) {
  return permissions.map((permission) => PRIVILEGES[engine][permission]).filter(Boolean).join(", ");
}

function postgresStatements(
  action: "GRANT" | "REVOKE",
  permissions: UserPermission[],
  database: string,
  role: string
) {
  const target = `${action === "GRANT" ? "TO" : "FROM"} ${role}`;
  const statements: string[] = [];

  if (permissions.includes("connect")) {
    statements.push(`${action} CONNECT ON DATABASE ${database} ${target};`);
  }
  if (permissions.includes("schemaUsage")) {
    statements.push(`${action} USAGE ON SCHEMA public ${target};`);
  }
  if (permissions.includes("schemaCreate")) {
    statements.push(`${action} CREATE ON SCHEMA public ${target};`);
  }
  const tablePrivileges = privilegeList(
    "postgres",
    POSTGRES_TABLE_PERMISSIONS.filter((permission) => permissions.includes(permission))
  );
  if (tablePrivileges) {
    statements.push(`${action} ${tablePrivileges} ON ALL TABLES IN SCHEMA public ${target};`);
    statements.push(`ALTER DEFAULT PRIVILEGES IN SCHEMA public ${action} ${tablePrivileges} ON TABLES ${target};`);
  }
  if (permissions.includes("sequences")) {
    statements.push(`${action} USAGE, SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA public ${target};`);
    statements.push(`ALTER DEFAULT PRIVILEGES IN SCHEMA public ${action} USAGE, SELECT, UPDATE ON SEQUENCES ${target};`);
  }

  return statements;
}

export function buildPostgresPermissionSql(
  database: string,
  username: string,
  before: RolePermissions,
  after: RolePermissions
) {
  const { granted, revoked } = permissionChanges(before, after);
  const quotedDatabase = quoteDouble(database);
  const role = quoteDouble(username);

  return [
    ...postgresStatements("REVOKE", revoked, quotedDatabase, role),
    ...postgresStatements("GRANT", granted, quotedDatabase, role),
  ];
}

export function buildMysqlPermissionSql(
  database: string,
  account: string,
  before: RolePermissions,
  after: RolePermissions
) {
  const { granted, revoked } = permissionChanges(before, after);
  // `_` and `%` are wildcards here. MySQL applies only one matching entry per user, so a second
  // spelling of the same database would hide the first one: keep the spelling already in use.
  const scope = before.scope ?? database.replace(/[_%]/g, "\\$&");
  const target = `\`${scope.replace(/`/g, "``")}\`.*`;
  const revokedPrivileges = privilegeList("mysql", revoked);
  const grantedPrivileges = privilegeList("mysql", granted);

  return [
    ...(revokedPrivileges ? [`REVOKE ${revokedPrivileges} ON ${target} FROM ${account};`] : []),
    ...(grantedPrivileges ? [`GRANT ${grantedPrivileges} ON ${target} TO ${account};`] : []),
  ];
}

export function buildSqlServerPermissionSql(username: string, before: RolePermissions, after: RolePermissions) {
  const { granted, revoked } = permissionChanges(before, after);
  const user = quoteSqlServerIdentifier(username);
  const statements = (action: "GRANT" | "REVOKE", permissions: UserPermission[]) => {
    const target = `${action === "GRANT" ? "TO" : "FROM"} ${user}`;
    const tablePrivileges = privilegeList("sqlserver", permissions.filter((permission) => permission !== "connect"));
    return [
      ...(permissions.includes("connect") ? [`${action} CONNECT ${target};`] : []),
      ...(tablePrivileges ? [`${action} ${tablePrivileges} ON SCHEMA::dbo ${target};`] : []),
    ];
  };

  return [...statements("REVOKE", revoked), ...statements("GRANT", granted)];
}
