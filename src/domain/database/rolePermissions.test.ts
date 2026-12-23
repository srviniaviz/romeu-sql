import { describe, expect, it } from "vitest";
import {
  buildMysqlPermissionSql,
  buildPostgresPermissionSql,
  buildSqlServerPermissionSql,
  matchingPreset,
  mysqlAccount,
  NO_PERMISSIONS,
  presetPermissions,
  type RolePermissions,
} from "./rolePermissions";
import type { UserPermission } from "./types";

const permissions = (granted: UserPermission[], rest: Partial<RolePermissions> = {}): RolePermissions => ({
  ...NO_PERMISSIONS,
  granted,
  ...rest,
});

describe("role permissions", () => {
  it("revokes what was unchecked and grants only what is new", () => {
    const sql = buildPostgresPermissionSql(
      "app",
      'wal"ker',
      permissions(["connect", "select", "delete", "sequences"]),
      permissions(["connect", "select", "insert"])
    );

    expect(sql).toEqual([
      'REVOKE DELETE ON ALL TABLES IN SCHEMA public FROM "wal""ker";',
      'ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE DELETE ON TABLES FROM "wal""ker";',
      'REVOKE USAGE, SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA public FROM "wal""ker";',
      'ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE USAGE, SELECT, UPDATE ON SEQUENCES FROM "wal""ker";',
      'GRANT INSERT ON ALL TABLES IN SCHEMA public TO "wal""ker";',
      'ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT INSERT ON TABLES TO "wal""ker";',
    ]);
  });

  it("leaves untouched partial access alone, and completes or revokes it when changed", () => {
    const before = permissions(["connect"], { partial: ["select"] });

    expect(buildPostgresPermissionSql("app", "walker", before, before)).toEqual([]);
    expect(buildPostgresPermissionSql("app", "walker", before, permissions(["connect", "select"]))[0])
      .toBe('GRANT SELECT ON ALL TABLES IN SCHEMA public TO "walker";');
    expect(buildPostgresPermissionSql("app", "walker", before, permissions(["connect"]))[0])
      .toBe('REVOKE SELECT ON ALL TABLES IN SCHEMA public FROM "walker";');
  });

  it("escapes a new MySQL grant and keeps the spelling of an existing one", () => {
    const account = mysqlAccount("o'neil\\", "%");
    expect(account).toBe("'o''neil\\\\'@'%'");

    expect(buildMysqlPermissionSql("my_db", account, NO_PERMISSIONS, permissions(["select"])))
      .toEqual([`GRANT SELECT ON \`my\\_db\`.* TO ${account};`]);
    expect(buildMysqlPermissionSql(
      "my_db",
      account,
      permissions(["select", "delete"], { scope: "my_db" }),
      permissions(["select", "insert"], { scope: "my_db" })
    )).toEqual([
      `REVOKE DELETE ON \`my_db\`.* FROM ${account};`,
      `GRANT INSERT ON \`my_db\`.* TO ${account};`,
    ]);
  });

  it("grants and revokes SQL Server permissions on the dbo schema", () => {
    expect(buildSqlServerPermissionSql("wal]ker", permissions(["connect", "delete"]), permissions(["select", "update"])))
      .toEqual([
        "REVOKE CONNECT FROM [wal]]ker];",
        "REVOKE DELETE ON SCHEMA::dbo FROM [wal]]ker];",
        "GRANT SELECT, UPDATE ON SCHEMA::dbo TO [wal]]ker];",
      ]);
  });

  it("offers per engine only what it can apply, and recognizes the presets", () => {
    expect(presetPermissions("mysql", "viewer")).toEqual(["select"]);
    expect(presetPermissions("mysql", "admin")).not.toContain("truncate");
    expect(presetPermissions("sqlite", "admin")).toEqual([]);

    expect(matchingPreset("mysql", permissions(["select"]), false)).toBe("viewer");
    expect(matchingPreset("postgres", permissions(["select"]), false)).toBeNull();
    expect(matchingPreset("postgres", permissions(presetPermissions("postgres", "editor")), false)).toBe("editor");
    expect(matchingPreset("postgres", permissions([]), true)).toBe("admin");
  });
});
