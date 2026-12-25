use super::types::{ConnectionInput, DbEngine, RowQueryOptions, SlowQueryOrder};
use serde_json::Value;
use std::collections::BTreeMap;

fn quote_double(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn quote_backtick(identifier: &str) -> String {
    format!("`{}`", identifier.replace('`', "``"))
}

fn quote_bracket(identifier: &str) -> String {
    format!("[{}]", identifier.replace(']', "]]"))
}

fn quote_qualified(identifier: &str, quote: fn(&str) -> String) -> String {
    identifier
        .split('.')
        .map(|part| quote(&part.replace(['\'', '"', '`', '[', ']'], "")))
        .collect::<Vec<_>>()
        .join(".")
}

fn clean_where(where_clause: Option<&str>) -> Result<String, String> {
    let Some(trimmed) = where_clause
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(String::new());
    };
    let without_where = trimmed
        .strip_prefix("where ")
        .or_else(|| trimmed.strip_prefix("WHERE "))
        .unwrap_or(trimmed)
        .trim();
    if without_where.contains(';') {
        return Err("WHERE clause cannot contain semicolons.".into());
    }
    Ok(format!(" WHERE {without_where}"))
}

fn parse_identifier_list(value: Option<&str>, quote: fn(&str) -> String) -> Result<String, String> {
    let Some(trimmed) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok("*".into());
    };
    if trimmed.contains(';') || trimmed.contains('(') || trimmed.contains(')') {
        return Err("Project only accepts column names separated by commas.".into());
    }
    Ok(trimmed
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| quote_qualified(part, quote))
        .collect::<Vec<_>>()
        .join(", "))
}

fn clean_order_by(value: Option<&str>, quote: fn(&str) -> String) -> Result<String, String> {
    let Some(trimmed) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(String::new());
    };
    if trimmed.contains(';') || trimmed.contains('(') || trimmed.contains(')') {
        return Err("Sort only accepts column names with optional ASC/DESC.".into());
    }

    let mut parts = Vec::new();
    for part in trimmed.split(',') {
        let tokens = part.split_whitespace().collect::<Vec<_>>();
        if tokens.is_empty() || tokens.len() > 2 {
            return Err("Invalid sort option.".into());
        }
        let direction = tokens
            .get(1)
            .map(|value| value.to_ascii_uppercase())
            .unwrap_or_else(|| "ASC".into());
        if direction != "ASC" && direction != "DESC" {
            return Err("Invalid sort option.".into());
        }
        if !tokens[0]
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
        {
            return Err("Invalid sort option.".into());
        }
        parts.push(format!(
            "{} {}",
            quote_qualified(tokens[0], quote),
            direction
        ));
    }

    Ok(format!(" ORDER BY {}", parts.join(", ")))
}

fn page_limit(
    default_limit: i64,
    default_offset: i64,
    options: Option<&RowQueryOptions>,
) -> (i64, i64) {
    let option_limit = options.and_then(|opts| opts.limit).unwrap_or(0);
    let option_skip = options.and_then(|opts| opts.skip).unwrap_or(0);
    (
        if option_limit > 0 {
            default_limit.min(option_limit)
        } else {
            default_limit
        },
        default_offset + option_skip.max(0),
    )
}

fn build_select_rows(
    table_name: &str,
    limit: i64,
    offset: i64,
    where_clause: Option<&str>,
    options: Option<&RowQueryOptions>,
    quote: fn(&str) -> String,
    paging: impl Fn(i64, i64, bool) -> String,
) -> Result<String, String> {
    let (next_limit, next_offset) = page_limit(limit, offset, options);
    let project = parse_identifier_list(options.and_then(|opts| opts.project.as_deref()), quote)?;
    let sort = clean_order_by(options.and_then(|opts| opts.sort.as_deref()), quote)?;
    Ok(format!(
        "SELECT {project} FROM {}{}{}{}",
        quote_qualified(table_name, quote),
        clean_where(where_clause)?,
        sort,
        paging(
            next_limit,
            next_offset,
            options.and_then(|opts| opts.sort.as_deref()).is_some()
        )
    ))
}

fn exact_where(
    row: &BTreeMap<String, Value>,
    quote: fn(&str) -> String,
    placeholder: impl Fn(usize) -> String,
    start_index: usize,
) -> String {
    let mut value_index = start_index;
    row.iter()
        .map(|(key, value)| {
            if value.is_null() {
                format!("{} IS NULL", quote(key))
            } else {
                let clause = format!("{} = {}", quote(key), placeholder(value_index));
                value_index += 1;
                clause
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn exact_where_text(
    row: &BTreeMap<String, Value>,
    quote: fn(&str) -> String,
    placeholder: impl Fn(usize) -> String,
    start_index: usize,
) -> String {
    let mut value_index = start_index;
    row.iter()
        .map(|(key, value)| {
            if value.is_null() {
                format!("{} IS NULL", quote(key))
            } else {
                let clause = format!("{}::text = {}", quote(key), placeholder(value_index));
                value_index += 1;
                clause
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn build_insert(
    table_name: &str,
    data: &BTreeMap<String, Value>,
    quote: fn(&str) -> String,
    placeholder: impl Fn(usize, &Value) -> String,
) -> String {
    let columns = data
        .keys()
        .map(|key| quote(key))
        .collect::<Vec<_>>()
        .join(", ");
    let values = data
        .iter()
        .enumerate()
        .map(|(index, (_, value))| placeholder(index + 1, value))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "INSERT INTO {} ({columns}) VALUES ({values})",
        quote_qualified(table_name, quote)
    )
}

fn build_update(
    table_name: &str,
    original: &BTreeMap<String, Value>,
    next: &BTreeMap<String, Value>,
    quote: fn(&str) -> String,
    placeholder: impl Fn(usize, &Value) -> String + Copy,
) -> String {
    let assignments = next
        .iter()
        .enumerate()
        .map(|(index, (key, value))| format!("{} = {}", quote(key), placeholder(index + 1, value)))
        .collect::<Vec<_>>()
        .join(", ");
    let where_clause = exact_where(
        original,
        quote,
        |index| placeholder(index, &Value::Null),
        next.len() + 1,
    );
    format!(
        "UPDATE {} SET {assignments} WHERE {where_clause}",
        quote_qualified(table_name, quote)
    )
}

fn build_update_postgres(
    table_name: &str,
    original: &BTreeMap<String, Value>,
    next: &BTreeMap<String, Value>,
) -> String {
    let assignments = next
        .iter()
        .enumerate()
        .map(|(index, (key, value))| {
            format!(
                "{} = {}",
                quote_double(key),
                pg_placeholder(index + 1, value)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let where_clause = exact_where_text(
        original,
        quote_double,
        |index| format!("${index}"),
        next.len() + 1,
    );
    format!(
        "UPDATE {} SET {assignments} WHERE {where_clause}",
        quote_qualified(table_name, quote_double)
    )
}

fn pg_placeholder(index: usize, value: &Value) -> String {
    let placeholder = format!("${index}");
    if let Some(enum_type) = value.get("__romeuSqlEnum").and_then(Value::as_str) {
        return format!("{placeholder}::{}", quote_double(enum_type));
    }
    value
        .get("__romeuSqlType")
        .and_then(Value::as_str)
        .and_then(safe_pg_type)
        .map(|data_type| format!("{placeholder}::{data_type}"))
        .unwrap_or(placeholder)
}

fn safe_pg_type(data_type: &str) -> Option<String> {
    let normalized = data_type.to_ascii_lowercase();
    let allowed = normalized.chars().all(|ch| {
        ch.is_ascii_alphanumeric() || matches!(ch, '_' | ' ' | '(' | ')' | ',' | '[' | ']')
    });
    if !allowed {
        return None;
    }
    let supported = [
        "timestamp",
        "timestamp without time zone",
        "timestamp with time zone",
        "timestamptz",
        "date",
        "time",
        "time without time zone",
        "time with time zone",
        "json",
        "jsonb",
        "bytea",
        "uuid",
    ];
    if supported.iter().any(|item| normalized == *item) {
        Some(normalized)
    } else {
        None
    }
}

fn build_delete(
    table_name: &str,
    row: &BTreeMap<String, Value>,
    quote: fn(&str) -> String,
    placeholder: impl Fn(usize) -> String,
) -> String {
    let where_clause = exact_where(row, quote, placeholder, 1);
    format!(
        "DELETE FROM {} WHERE {where_clause}",
        quote_qualified(table_name, quote)
    )
}

/// The driver has no `allow` and would treat it as plain text, so it becomes `prefer`.
fn tls_parameters(connection: &ConnectionInput) -> Result<String, String> {
    let mode = match connection.ssl_mode.as_deref().unwrap_or("prefer") {
        "" | "allow" | "prefer" => "prefer",
        mode @ ("disable" | "require" | "verify-ca" | "verify-full") => mode,
        other => return Err(format!("Unknown SSL mode: {other}")),
    };
    let certificate = connection
        .ssl_root_cert
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty() && mode.starts_with("verify"))
        .map(|path| urlencoding::encode(path).into_owned());
    let (mode_key, mode, certificate_key) = match connection.engine {
        DbEngine::Postgres => ("sslmode", mode, "sslrootcert"),
        DbEngine::Mysql => (
            "ssl-mode",
            match mode {
                "disable" => "DISABLED",
                "require" => "REQUIRED",
                "verify-ca" => "VERIFY_CA",
                "verify-full" => "VERIFY_IDENTITY",
                _ => "PREFERRED",
            },
            "ssl-ca",
        ),
        DbEngine::Sqlite | DbEngine::Sqlserver => return Ok(String::new()),
    };
    Ok(match certificate {
        Some(path) => format!("?{mode_key}={mode}&{certificate_key}={path}"),
        None => format!("?{mode_key}={mode}"),
    })
}

pub fn connection_string(connection: &ConnectionInput) -> Result<String, String> {
    let password = connection.password.clone().unwrap_or_default();
    let tls = tls_parameters(connection)?;
    Ok(match connection.engine {
        DbEngine::Postgres => format!(
            "postgres://{}:{}@{}:{}/{}{tls}",
            urlencoding::encode(&connection.username),
            urlencoding::encode(&password),
            connection.host,
            connection.port,
            urlencoding::encode(&connection.database)
        ),
        DbEngine::Mysql => format!(
            "mysql://{}:{}@{}:{}/{}{tls}",
            urlencoding::encode(&connection.username),
            urlencoding::encode(&password),
            connection.host,
            connection.port,
            urlencoding::encode(&connection.database)
        ),
        DbEngine::Sqlite => format!("sqlite:{}", connection.host),
        DbEngine::Sqlserver => {
            return Err("SQL Server is not supported by the Rust database backend yet.".into())
        }
    })
}

pub fn list_databases(connection: &ConnectionInput) -> String {
    match connection.engine {
        DbEngine::Postgres => "SELECT datname as name FROM pg_database WHERE datistemplate = false ORDER BY datname ASC".into(),
        DbEngine::Mysql => "SHOW DATABASES".into(),
        DbEngine::Sqlite => format!("SELECT '{}' as name", connection.database.replace('\'', "''")),
        DbEngine::Sqlserver => "SELECT name FROM sys.databases WHERE name NOT IN ('master', 'tempdb', 'model', 'msdb') ORDER BY name ASC".into(),
    }
}

pub fn list_tables(connection: &ConnectionInput) -> String {
    match connection.engine {
        DbEngine::Postgres => "SELECT table_name as name, CASE WHEN table_type = 'VIEW' THEN 'view' ELSE 'table' END as type FROM information_schema.tables WHERE table_schema = 'public' ORDER BY table_name ASC".into(),
        DbEngine::Mysql => "SELECT table_name as name, CASE WHEN table_type = 'VIEW' THEN 'view' ELSE 'table' END as type FROM information_schema.tables WHERE table_schema = DATABASE() ORDER BY table_name ASC".into(),
        DbEngine::Sqlite => "SELECT name, type FROM sqlite_master WHERE type IN ('table', 'view') ORDER BY name ASC".into(),
        DbEngine::Sqlserver => "SELECT TABLE_NAME as name, CASE WHEN TABLE_TYPE = 'VIEW' THEN 'view' ELSE 'table' END as type FROM INFORMATION_SCHEMA.TABLES ORDER BY TABLE_NAME ASC".into(),
    }
}

pub fn list_columns(connection: &ConnectionInput, table_name: &str) -> String {
    let pure_table = table_name
        .replace(['\'', '"', '`', '[', ']'], "")
        .split('.')
        .last()
        .unwrap_or(table_name)
        .to_string();
    match connection.engine {
        DbEngine::Postgres => format!("SELECT c.column_name as name, COALESCE(NULLIF(c.udt_name, ''), c.data_type) as type, c.is_nullable as nullable, c.column_default as \"defaultValue\", COALESCE((SELECT jsonb_agg(e.enumlabel ORDER BY e.enumsortorder) FROM pg_type t JOIN pg_enum e ON e.enumtypid = t.oid JOIN pg_namespace n ON n.oid = t.typnamespace WHERE t.typname = c.udt_name AND n.nspname = c.udt_schema), '[]'::jsonb) as \"enumValues\" FROM information_schema.columns c WHERE c.table_name = '{}' ORDER BY c.ordinal_position", pure_table.replace('\'', "''")),
        DbEngine::Mysql => format!("DESCRIBE {}", quote_qualified(table_name, quote_backtick)),
        DbEngine::Sqlite => format!("PRAGMA table_info({})", quote_qualified(table_name, quote_double)),
        DbEngine::Sqlserver => format!("SELECT COLUMN_NAME as name, DATA_TYPE as type, IS_NULLABLE as nullable, COLUMN_DEFAULT as defaultValue FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_NAME = '{}'", pure_table.replace('\'', "''")),
    }
}

pub fn list_foreign_keys(connection: &ConnectionInput, table_name: &str) -> String {
    let pure_table = table_name
        .rsplit('.')
        .next()
        .unwrap_or(table_name)
        .replace('\'', "''");

    match connection.engine {
        DbEngine::Postgres => format!(
            "SELECT kcu.column_name as \"sourceColumn\", ccu.table_name as \"targetTable\", ccu.column_name as \"targetColumn\" FROM information_schema.table_constraints tc JOIN information_schema.key_column_usage kcu ON tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema JOIN information_schema.constraint_column_usage ccu ON ccu.constraint_name = tc.constraint_name AND ccu.table_schema = tc.table_schema WHERE tc.constraint_type = 'FOREIGN KEY' AND tc.table_schema = 'public' AND tc.table_name = '{}' ORDER BY kcu.ordinal_position",
            pure_table
        ),
        DbEngine::Mysql => format!(
            "SELECT COLUMN_NAME as sourceColumn, REFERENCED_TABLE_NAME as targetTable, REFERENCED_COLUMN_NAME as targetColumn FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = '{}' AND REFERENCED_TABLE_NAME IS NOT NULL ORDER BY ORDINAL_POSITION",
            pure_table
        ),
        DbEngine::Sqlite => format!(
            "PRAGMA foreign_key_list({})",
            quote_qualified(table_name, quote_double)
        ),
        DbEngine::Sqlserver => "SELECT kcu.COLUMN_NAME as sourceColumn, ccu.TABLE_NAME as targetTable, ccu.COLUMN_NAME as targetColumn FROM INFORMATION_SCHEMA.REFERENTIAL_CONSTRAINTS rc JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE kcu ON rc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME JOIN INFORMATION_SCHEMA.CONSTRAINT_COLUMN_USAGE ccu ON rc.UNIQUE_CONSTRAINT_NAME = ccu.CONSTRAINT_NAME WHERE kcu.TABLE_NAME = ''".into(),
    }
}

pub fn list_schema_diagram_columns(connection: &ConnectionInput) -> String {
    match connection.engine {
        DbEngine::Postgres => r#"SELECT c.table_name as "tableName", c.column_name as name, COALESCE(NULLIF(c.udt_name, ''), c.data_type) as type, c.is_nullable as nullable, c.column_default as "defaultValue", EXISTS (SELECT 1 FROM information_schema.table_constraints tc JOIN information_schema.key_column_usage kcu ON tc.constraint_schema = kcu.constraint_schema AND tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema AND tc.table_name = kcu.table_name WHERE tc.constraint_type = 'PRIMARY KEY' AND tc.table_schema = c.table_schema AND tc.table_name = c.table_name AND kcu.column_name = c.column_name) as "isPrimaryKey", COALESCE((SELECT jsonb_agg(e.enumlabel ORDER BY e.enumsortorder) FROM pg_type t JOIN pg_enum e ON e.enumtypid = t.oid JOIN pg_namespace n ON n.oid = t.typnamespace WHERE t.typname = c.udt_name AND n.nspname = c.udt_schema), '[]'::jsonb) as "enumValues" FROM information_schema.columns c WHERE c.table_schema = 'public' ORDER BY c.table_name, c.ordinal_position"#.into(),
        DbEngine::Mysql => "SELECT TABLE_NAME as tableName, COLUMN_NAME as name, COLUMN_TYPE as type, IS_NULLABLE as nullable, COLUMN_DEFAULT as defaultValue, (COLUMN_KEY = 'PRI') as isPrimaryKey FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() ORDER BY TABLE_NAME, ORDINAL_POSITION".into(),
        DbEngine::Sqlite => "SELECT m.name as tableName, p.name, p.type, p.\"notnull\" as notnull, p.dflt_value as defaultValue, p.pk FROM sqlite_master m, pragma_table_info(m.name) p WHERE m.type IN ('table', 'view') ORDER BY m.name, p.cid".into(),
        DbEngine::Sqlserver => "SELECT NULL WHERE 1 = 0".into(),
    }
}

pub fn list_schema_diagram_foreign_keys(connection: &ConnectionInput) -> String {
    match connection.engine {
        DbEngine::Postgres => r#"SELECT src.relname as "sourceTable", src_att.attname as "sourceColumn", tgt.relname as "targetTable", tgt_att.attname as "targetColumn" FROM pg_constraint c JOIN pg_class src ON src.oid = c.conrelid JOIN pg_namespace src_ns ON src_ns.oid = src.relnamespace JOIN pg_class tgt ON tgt.oid = c.confrelid JOIN pg_namespace tgt_ns ON tgt_ns.oid = tgt.relnamespace JOIN LATERAL unnest(c.conkey) WITH ORDINALITY AS src_key(attnum, ord) ON TRUE JOIN LATERAL unnest(c.confkey) WITH ORDINALITY AS tgt_key(attnum, ord) ON tgt_key.ord = src_key.ord JOIN pg_attribute src_att ON src_att.attrelid = src.oid AND src_att.attnum = src_key.attnum JOIN pg_attribute tgt_att ON tgt_att.attrelid = tgt.oid AND tgt_att.attnum = tgt_key.attnum WHERE c.contype = 'f' AND src_ns.nspname = 'public' AND tgt_ns.nspname = 'public' ORDER BY src.relname, c.oid, src_key.ord"#.into(),
        DbEngine::Mysql => "SELECT TABLE_NAME as sourceTable, COLUMN_NAME as sourceColumn, REFERENCED_TABLE_NAME as targetTable, REFERENCED_COLUMN_NAME as targetColumn FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_SCHEMA = DATABASE() AND REFERENCED_TABLE_NAME IS NOT NULL ORDER BY TABLE_NAME, ORDINAL_POSITION".into(),
        DbEngine::Sqlite => "SELECT m.name as sourceTable, fk.\"from\" as sourceColumn, fk.\"table\" as targetTable, fk.\"to\" as targetColumn FROM sqlite_master m, pragma_foreign_key_list(m.name) fk WHERE m.type = 'table' ORDER BY m.name, fk.id, fk.seq".into(),
        DbEngine::Sqlserver => "SELECT NULL WHERE 1 = 0".into(),
    }
}

pub fn list_indexes(connection: &ConnectionInput, table_name: &str) -> String {
    let pure_table = table_name
        .replace(['\'', '"', '`', '[', ']'], "")
        .split('.')
        .last()
        .unwrap_or(table_name)
        .to_string();
    match connection.engine {
        DbEngine::Postgres => format!("SELECT indexname as name, indexdef as columns, indexdef ILIKE '%unique%' as unique, 'btree' as type FROM pg_indexes WHERE schemaname = 'public' AND tablename = '{}' ORDER BY indexname", pure_table.replace('\'', "''")),
        DbEngine::Mysql => format!("SHOW INDEX FROM {}", quote_qualified(table_name, quote_backtick)),
        DbEngine::Sqlite => format!("PRAGMA index_list({})", quote_qualified(table_name, quote_double)),
        DbEngine::Sqlserver => format!("SELECT i.name, COL_NAME(ic.object_id, ic.column_id) as columns, i.is_unique as unique, i.type_desc as type FROM sys.indexes i JOIN sys.index_columns ic ON i.object_id = ic.object_id AND i.index_id = ic.index_id JOIN sys.tables t ON t.object_id = i.object_id WHERE t.name = '{}' AND i.name IS NOT NULL ORDER BY i.name", pure_table.replace('\'', "''")),
    }
}

pub fn list_delete_cascade_impacts(connection: &ConnectionInput, table_name: &str) -> String {
    let pure_table = table_name
        .replace(['\'', '"', '`', '[', ']'], "")
        .split('.')
        .last()
        .unwrap_or(table_name)
        .to_string();
    match connection.engine {
        DbEngine::Postgres => format!(
            "SELECT c.conname AS \"constraintName\", ns.nspname || '.' || src.relname AS \"sourceTable\", string_agg(src_att.attname, ', ' ORDER BY src_ord.ord) AS \"sourceColumns\", nt.nspname || '.' || tgt.relname AS \"targetTable\", string_agg(tgt_att.attname, ', ' ORDER BY tgt_ord.ord) AS \"targetColumns\" FROM pg_constraint c JOIN pg_class src ON src.oid = c.conrelid JOIN pg_namespace ns ON ns.oid = src.relnamespace JOIN pg_class tgt ON tgt.oid = c.confrelid JOIN pg_namespace nt ON nt.oid = tgt.relnamespace JOIN unnest(c.conkey) WITH ORDINALITY AS src_ord(attnum, ord) ON true JOIN pg_attribute src_att ON src_att.attrelid = src.oid AND src_att.attnum = src_ord.attnum JOIN unnest(c.confkey) WITH ORDINALITY AS tgt_ord(attnum, ord) ON tgt_ord.ord = src_ord.ord JOIN pg_attribute tgt_att ON tgt_att.attrelid = tgt.oid AND tgt_att.attnum = tgt_ord.attnum WHERE c.contype = 'f' AND c.confdeltype = 'c' AND nt.nspname = 'public' AND tgt.relname = '{}' GROUP BY c.conname, ns.nspname, src.relname, nt.nspname, tgt.relname ORDER BY ns.nspname, src.relname, c.conname",
            pure_table.replace('\'', "''")
        ),
        DbEngine::Mysql | DbEngine::Sqlite | DbEngine::Sqlserver => "SELECT NULL WHERE 1 = 0".into(),
    }
}

const METRICS_UNSUPPORTED: &str = "Metrics are only available for PostgreSQL.";

/// An empty query. Each `probe` gives different SQL, so it is prepared from
/// scratch and costs the same round trips as a table query.
pub fn latency_probe(probe: usize) -> String {
    format!("SELECT {probe} as probe")
}

pub fn list_table_stats(connection: &ConnectionInput) -> String {
    match connection.engine {
        DbEngine::Postgres => "SELECT c.relname as name, CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' ELSE 'table' END as type, COALESCE(NULLIF(s.n_live_tup, 0), GREATEST(c.reltuples, 0))::bigint as \"estimatedRows\", pg_total_relation_size(c.oid) as \"totalBytes\", s.seq_scan + COALESCE(s.idx_scan, 0) as reads, s.n_tup_ins + s.n_tup_upd + s.n_tup_del as writes FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace LEFT JOIN pg_stat_user_tables s ON s.relid = c.oid WHERE n.nspname = 'public' AND c.relkind IN ('r', 'v', 'm') ORDER BY c.relname ASC".into(),
        DbEngine::Mysql => "SELECT table_name as name, table_type as type, table_rows as estimatedRows, data_length + index_length as totalBytes FROM information_schema.tables WHERE table_schema = DATABASE() ORDER BY table_name ASC".into(),
        DbEngine::Sqlite => "SELECT name, type, NULL as estimatedRows, NULL as totalBytes FROM sqlite_master WHERE type IN ('table', 'view') ORDER BY name ASC".into(),
        DbEngine::Sqlserver => "SELECT t.name, 'table' as type, SUM(p.rows) as estimatedRows, SUM(a.total_pages) * 8192 as totalBytes FROM sys.tables t JOIN sys.indexes i ON t.object_id = i.object_id JOIN sys.partitions p ON i.object_id = p.object_id AND i.index_id = p.index_id JOIN sys.allocation_units a ON p.partition_id = a.container_id GROUP BY t.name ORDER BY t.name ASC".into(),
    }
}

pub fn list_index_counts(connection: &ConnectionInput) -> String {
    match connection.engine {
        DbEngine::Postgres => "SELECT tablename as \"tableName\", COUNT(*) as \"indexCount\" FROM pg_indexes WHERE schemaname = 'public' GROUP BY tablename".into(),
        DbEngine::Mysql => "SELECT TABLE_NAME as tableName, COUNT(DISTINCT INDEX_NAME) as indexCount FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() GROUP BY TABLE_NAME".into(),
        DbEngine::Sqlite => "SELECT m.name as tableName, COUNT(*) as indexCount FROM sqlite_master m, pragma_index_list(m.name) i WHERE m.type = 'table' GROUP BY m.name".into(),
        DbEngine::Sqlserver => "SELECT t.name as tableName, COUNT(*) as indexCount FROM sys.indexes i JOIN sys.tables t ON t.object_id = i.object_id WHERE i.name IS NOT NULL GROUP BY t.name".into(),
    }
}

/// Counts at most `max_rows` rows, so the cost stays bounded on huge tables.
pub fn bounded_scan(connection: &ConnectionInput, table_name: &str, max_rows: i64) -> String {
    let table = quote_qualified(table_name, quote_for(connection.engine));
    match connection.engine {
        DbEngine::Sqlserver => format!(
            "SELECT COUNT(*) as count FROM (SELECT TOP {max_rows} 1 as one FROM {table}) as scanned"
        ),
        _ => format!(
            "SELECT COUNT(*) as count FROM (SELECT 1 as one FROM {table} LIMIT {max_rows}) as scanned"
        ),
    }
}

/// One sample of the server's running counters. The UI turns consecutive samples into rates.
/// Connection counts cover the whole server because `max_connections` does too.
pub fn database_activity(connection: &ConnectionInput) -> Result<String, String> {
    match connection.engine {
        DbEngine::Postgres => Ok(r#"SELECT (extract(epoch FROM clock_timestamp()) * 1000)::float8 as "at", d.xact_commit + d.xact_rollback as "transactions", d.tup_returned as "rowsRead", d.tup_inserted + d.tup_updated + d.tup_deleted as "rowsWritten", d.blks_hit as "blocksHit", d.blks_read as "blocksRead", current_setting('max_connections')::int as "maxConnections", a.* FROM pg_stat_database d CROSS JOIN (SELECT COUNT(*) FILTER (WHERE state IN ('active', 'fastpath function call') AND wait_event_type IS DISTINCT FROM 'Lock') as "active", COUNT(*) FILTER (WHERE state IN ('active', 'fastpath function call') AND wait_event_type = 'Lock') as "blocked", COUNT(*) FILTER (WHERE state LIKE 'idle in transaction%') as "inTransaction", COUNT(*) FILTER (WHERE state = 'idle') as "idle", COUNT(*) FILTER (WHERE state IS NULL OR state = 'disabled') as "unknown" FROM pg_stat_activity WHERE datid IS NOT NULL AND COALESCE(backend_type, 'client backend') = 'client backend') a WHERE d.datname = current_database()"#.into()),
        _ => Err(METRICS_UNSUPPORTED.into()),
    }
}

pub fn table_metrics(connection: &ConnectionInput) -> Result<String, String> {
    match connection.engine {
        DbEngine::Postgres => Ok(r#"SELECT c.relname as "name", s.n_dead_tup as "deadRows", s.seq_tup_read as "fullScanRows", s.seq_scan + COALESCE(s.idx_scan, 0) as "reads", s.n_tup_ins + s.n_tup_upd + s.n_tup_del as "writes", pg_table_size(c.oid) as "tableBytes", pg_indexes_size(c.oid) as "indexBytes" FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_stat_user_tables s ON s.relid = c.oid WHERE n.nspname = 'public' ORDER BY c.relname"#.into()),
        _ => Err(METRICS_UNSUPPORTED.into()),
    }
}

/// Sessions waiting for a lock in this database, plus the ones that make them wait.
/// Waiters come from `pg_locks` because `pg_stat_activity` hides wait events of other users.
pub fn blocked_sessions(connection: &ConnectionInput) -> Result<String, String> {
    match connection.engine {
        // `waitstart` only exists from PostgreSQL 14 on, so it is read through JSON.
        DbEngine::Postgres => Ok(r#"WITH waits AS (SELECT DISTINCT ON (l.pid) l.pid, pg_blocking_pids(l.pid) as blockers, l.locktype, l.mode, COALESCE(l.relation, (SELECT h.relation FROM pg_locks h WHERE h.pid = l.pid AND h.locktype = 'tuple' AND h.granted LIMIT 1)) as relation, (to_jsonb(l)->>'waitstart')::timestamptz as since FROM pg_locks l JOIN pg_stat_activity w ON w.pid = l.pid WHERE NOT l.granted AND w.datname = current_database() ORDER BY l.pid), involved AS (SELECT pid FROM waits WHERE cardinality(blockers) > 0 UNION SELECT unnest(blockers) FROM waits) SELECT i.pid as "pid", a.usename as "user", NULLIF(a.application_name, '') as "application", host(a.client_addr) as "client", a.backend_type as "backendType", a.state as "state", left(a.query, 4000) as "query", (extract(epoch FROM clock_timestamp() - a.state_change) * 1000)::float8 as "stateMs", (extract(epoch FROM clock_timestamp() - a.xact_start) * 1000)::float8 as "transactionMs", CASE WHEN w.pid IS NOT NULL THEN (extract(epoch FROM clock_timestamp() - COALESCE(w.since, a.query_start)) * 1000)::float8 END as "waitMs", COALESCE((SELECT jsonb_agg(DISTINCT b.pid) FROM unnest(w.blockers) b(pid)), '[]'::jsonb) as "blockedBy", w.locktype as "lockType", w.mode as "lockMode", w.relation::regclass::text as "lockTable" FROM involved i LEFT JOIN pg_stat_activity a ON a.pid = i.pid LEFT JOIN waits w ON w.pid = i.pid WHERE a.pid IS NOT NULL OR i.pid = 0"#.into()),
        _ => Err("Blocked sessions are only available for PostgreSQL.".into()),
    }
}

/// Finds out whether `pg_stat_statements` can be read, without needing any privilege.
pub fn slow_query_support(connection: &ConnectionInput) -> Result<String, String> {
    match connection.engine {
        DbEngine::Postgres => Ok(r#"SELECT n.nspname as "schema", EXISTS (SELECT 1 FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid WHERE c.relname = 'pg_stat_statements' AND c.relnamespace = e.extnamespace AND a.attname = 'total_exec_time') as "hasExecTime", EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'pg_stat_statements') as "available", (SELECT setting FROM pg_settings WHERE name = 'shared_preload_libraries') as "preload" FROM (SELECT 1) one LEFT JOIN pg_extension e ON e.extname = 'pg_stat_statements' LEFT JOIN pg_namespace n ON n.oid = e.extnamespace"#.into()),
        _ => Err(METRICS_UNSUPPORTED.into()),
    }
}

/// `has_exec_time` is false for extension versions older than 1.8, which used other names.
pub fn slow_queries(schema: &str, has_exec_time: bool, order: SlowQueryOrder) -> String {
    let (total, mean) = if has_exec_time {
        ("s.total_exec_time", "s.mean_exec_time")
    } else {
        ("s.total_time", "s.mean_time")
    };
    let order = match order {
        SlowQueryOrder::Total => total,
        SlowQueryOrder::Mean => mean,
        SlowQueryOrder::Calls => "s.calls",
    };
    format!(
        r#"SELECT left(s.query, 4000) as "query", s.calls as "calls", {total} as "totalMs", {mean} as "meanMs", s.rows as "rows", (100.0 * s.shared_blks_hit / NULLIF(s.shared_blks_hit + s.shared_blks_read, 0))::float8 as "cachePercent", 100.0 * {total} / NULLIF(SUM({total}) OVER (), 0) as "share" FROM {}.pg_stat_statements s WHERE s.dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) ORDER BY {order} DESC LIMIT 20"#,
        quote_double(schema)
    )
}

/// Reads only statistics the server already keeps, so it is cheap on any table size.
pub fn diagnose_table(connection: &ConnectionInput, table_name: &str) -> Result<String, String> {
    match connection.engine {
        DbEngine::Postgres => Ok(format!(
            r#"SELECT COALESCE(NULLIF(s.n_live_tup, 0), GREATEST(c.reltuples, 0))::bigint as "liveRows", c.reltuples < 0 as "neverAnalyzed", s.n_dead_tup as "deadRows", s.seq_scan as "seqScans", s.seq_tup_read as "seqRowsRead", COALESCE(s.idx_scan, 0) as "indexScans", s.n_mod_since_analyze as "changesSinceAnalyze", GREATEST(s.last_vacuum, s.last_autovacuum) as "lastVacuum", GREATEST(s.last_analyze, s.last_autoanalyze) as "lastAnalyze", pg_table_size(c.oid) as "tableBytes", pg_indexes_size(c.oid) as "indexBytes", (SELECT COUNT(*) FROM pg_index x WHERE x.indrelid = c.oid) as "indexCount", COALESCE(io.heap_blks_read, 0) as "blocksRead", COALESCE(io.heap_blks_hit, 0) as "blocksHit", (SELECT d.stats_reset FROM pg_stat_database d WHERE d.datname = current_database()) as "statsReset", format('VACUUM (ANALYZE) %I.%I', n.nspname, c.relname) as "vacuumSql", format('ANALYZE %I.%I', n.nspname, c.relname) as "analyzeSql", COALESCE((SELECT jsonb_agg(jsonb_build_object('name', i.relname, 'bytes', pg_relation_size(i.oid)) ORDER BY pg_relation_size(i.oid) DESC) FROM pg_index x JOIN pg_class i ON i.oid = x.indexrelid JOIN pg_stat_user_indexes si ON si.indexrelid = x.indexrelid WHERE x.indrelid = c.oid AND si.idx_scan = 0 AND NOT x.indisunique AND NOT x.indisexclusion), '[]'::jsonb) as "unusedIndexes", COALESCE((SELECT jsonb_agg(jsonb_build_object('columns', cols.names, 'sql', format('CREATE INDEX CONCURRENTLY ON %I.%I (%s)', n.nspname, c.relname, cols.quoted)) ORDER BY fk.conname) FROM pg_constraint fk CROSS JOIN LATERAL (SELECT string_agg(a.attname, ', ' ORDER BY k.ord) as names, string_agg(quote_ident(a.attname), ', ' ORDER BY k.ord) as quoted FROM unnest(fk.conkey) WITH ORDINALITY AS k(attnum, ord) JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum) cols WHERE fk.conrelid = c.oid AND fk.contype = 'f' AND NOT EXISTS (SELECT 1 FROM pg_index x WHERE x.indrelid = c.oid AND x.indisvalid AND x.indpred IS NULL AND (x.indkey::int2[])[0:cardinality(fk.conkey) - 1] @> fk.conkey)), '[]'::jsonb) as "unindexedForeignKeys" FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_stat_user_tables s ON s.relid = c.oid LEFT JOIN pg_statio_user_tables io ON io.relid = c.oid WHERE n.nspname = 'public' AND c.relname = '{}'"#,
            table_name.replace('\'', "''")
        )),
        _ => Err("Table diagnosis is only available for PostgreSQL.".into()),
    }
}

/// One row per trigger. PostgreSQL also reports how often the trigger function ran, when the
/// server tracks functions; those counters are per function, not per trigger.
pub fn list_triggers(connection: &ConnectionInput, table_name: &str) -> Result<String, String> {
    let table = table_name.replace('\'', "''");
    match connection.engine {
        // Copies on partitions are "internal" before PostgreSQL 15, but belong to no constraint.
        DbEngine::Postgres => Ok(format!(
            r#"SELECT t.tgname as "name", CASE WHEN t.tgtype & 2 > 0 THEN 'BEFORE' WHEN t.tgtype & 64 > 0 THEN 'INSTEAD OF' ELSE 'AFTER' END as "timing", concat_ws(', ', CASE WHEN t.tgtype & 4 > 0 THEN 'INSERT' END, CASE WHEN t.tgtype & 16 > 0 THEN 'UPDATE' END, CASE WHEN t.tgtype & 8 > 0 THEN 'DELETE' END, CASE WHEN t.tgtype & 32 > 0 THEN 'TRUNCATE' END) as "events", CASE WHEN t.tgtype & 1 > 0 THEN 'row' ELSE 'statement' END as "level", CASE t.tgenabled WHEN 'D' THEN 'disabled' WHEN 'R' THEN 'replica' ELSE 'enabled' END as "status", pg_get_triggerdef(t.oid, true) as "definition", format('%I.%I', fn.nspname, p.proname) as "functionName", pg_get_functiondef(p.oid) as "functionSource", (SELECT COUNT(*) FROM pg_trigger o WHERE o.tgfoid = t.tgfoid AND (NOT o.tgisinternal OR o.tgconstraint = 0)) as "functionTriggers", s.calls as "calls", s.total_time as "totalMs", current_setting('track_functions') as "tracking" FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_proc p ON p.oid = t.tgfoid JOIN pg_namespace fn ON fn.oid = p.pronamespace LEFT JOIN pg_stat_user_functions s ON s.funcid = p.oid WHERE n.nspname = 'public' AND c.relname = '{table}' AND (NOT t.tgisinternal OR t.tgconstraint = 0) ORDER BY t.tgname"#
        )),
        DbEngine::Mysql => Ok(format!(
            "SELECT CAST(TRIGGER_NAME AS CHAR) as name, CAST(ACTION_TIMING AS CHAR) as timing, CAST(EVENT_MANIPULATION AS CHAR) as events, 'row' as level, CAST(CONCAT('CREATE TRIGGER `', REPLACE(TRIGGER_NAME, '`', '``'), '` ', ACTION_TIMING, ' ', EVENT_MANIPULATION, ' ON `', REPLACE(EVENT_OBJECT_TABLE, '`', '``'), '` FOR EACH ROW ', ACTION_STATEMENT) AS CHAR) as definition FROM information_schema.TRIGGERS WHERE EVENT_OBJECT_SCHEMA = DATABASE() AND EVENT_OBJECT_TABLE = '{}' ORDER BY ACTION_TIMING = 'BEFORE' DESC, EVENT_MANIPULATION, ACTION_ORDER",
            table.replace('\\', "\\\\")
        )),
        DbEngine::Sqlite => Ok(format!(
            "SELECT name, sql as definition FROM sqlite_master WHERE type = 'trigger' AND tbl_name = '{table}' COLLATE NOCASE ORDER BY name"
        )),
        DbEngine::Sqlserver => Err("Triggers are not available for SQL Server.".into()),
    }
}

pub fn database_size(connection: &ConnectionInput) -> String {
    match connection.engine {
        DbEngine::Postgres => "SELECT pg_database_size(current_database()) AS \"totalBytes\"".into(),
        DbEngine::Mysql => "SELECT COALESCE(SUM(data_length + index_length), 0) AS totalBytes FROM information_schema.tables WHERE table_schema = DATABASE()".into(),
        DbEngine::Sqlite => "SELECT page_count * page_size AS totalBytes FROM pragma_page_count(), pragma_page_size()".into(),
        DbEngine::Sqlserver => "SELECT COALESCE(SUM(size), 0) * 8192 AS totalBytes FROM sys.database_files".into(),
    }
}

pub fn list_cluster_users(connection: &ConnectionInput) -> String {
    match connection.engine {
        DbEngine::Postgres => "SELECT rolname as name, CASE WHEN rolcanlogin THEN 'login role' ELSE 'group role' END as role, rolcanlogin as \"canLogin\", rolsuper as \"isAdmin\" FROM pg_roles ORDER BY rolname ASC".into(),
        DbEngine::Mysql => "SELECT CAST(User AS CHAR) as name, CAST(Host AS CHAR) as role, true as canLogin, Super_priv = 'Y' as isAdmin FROM mysql.user ORDER BY User ASC, Host ASC".into(),
        DbEngine::Sqlite => "SELECT 'local file' as name, 'owner' as role, 1 as canLogin, 1 as isAdmin".into(),
        DbEngine::Sqlserver => "SELECT name, type_desc as role, CASE WHEN is_disabled = 0 THEN 1 ELSE 0 END as canLogin, IS_SRVROLEMEMBER('sysadmin', name) as isAdmin FROM sys.server_principals WHERE type IN ('S', 'U', 'G') ORDER BY name ASC".into(),
    }
}

pub fn list_cluster_permissions(connection: &ConnectionInput) -> String {
    match connection.engine {
        DbEngine::Postgres => "SELECT grantee as principal, table_schema || '.' || table_name as \"objectName\", privilege_type as privilege FROM information_schema.role_table_grants WHERE table_schema NOT IN ('pg_catalog', 'information_schema') ORDER BY grantee, table_schema, table_name, privilege_type".into(),
        DbEngine::Mysql => "SELECT Grantee as principal, Table_schema as objectName, Privilege_type as privilege FROM information_schema.schema_privileges ORDER BY Grantee, Table_schema, Privilege_type".into(),
        DbEngine::Sqlite => "SELECT 'local file' as principal, 'database file' as objectName, 'read/write' as privilege".into(),
        DbEngine::Sqlserver => "SELECT USER_NAME(grantee_principal_id) as principal, DB_NAME() as objectName, permission_name as privilege FROM sys.database_permissions ORDER BY principal, permission_name".into(),
    }
}

fn mysql_grantee(user: &str, host: &str) -> String {
    let text = |value: &str| value.replace('\\', "\\\\").replace('\'', "''");
    format!(
        "CAST(GRANTEE AS BINARY) = CAST(CONCAT('''', '{}', '''@''', '{}', '''') AS BINARY)",
        text(user),
        text(host)
    )
}

/// Names every server-wide privilege of a MySQL user. Removing admin revokes them one by one,
/// because on MySQL 8 `REVOKE ALL PRIVILEGES ON *.*` also drops the grants on each database.
pub fn list_global_privileges(
    connection: &ConnectionInput,
    user: &str,
    host: &str,
) -> Result<String, String> {
    match connection.engine {
        DbEngine::Mysql => Ok(format!(
            "SELECT PRIVILEGE_TYPE as privilege FROM information_schema.USER_PRIVILEGES WHERE {} AND PRIVILEGE_TYPE <> 'USAGE'",
            mysql_grantee(user, host)
        )),
        _ => Err("Global privileges are only available for MySQL.".into()),
    }
}

/// With `partial_revokes` on, MySQL reads `_` and `%` in a grant literally, so escaping them
/// would name another database. `SHOW` answers with no row where the setting does not exist.
pub const MYSQL_PARTIAL_REVOKES: &str = "SHOW VARIABLES LIKE 'partial_revokes'";

/// Lists what the user editor can change: direct grants only, because access inherited
/// from PUBLIC or another role would stay after a REVOKE. When `public` has no table or
/// sequence yet, the default privileges of the connected user answer for them.
pub fn list_role_permissions(
    connection: &ConnectionInput,
    role_name: &str,
    host: &str,
    literal_database_names: bool,
) -> Result<String, String> {
    match connection.engine {
        DbEngine::Postgres => Ok(format!(
            r#"WITH target AS (
  SELECT oid FROM pg_roles WHERE rolname = '{}'
), objects(kind, acl) AS (
  SELECT 'database', COALESCE(datacl, acldefault('d', datdba)) FROM pg_database WHERE datname = current_database()
  UNION ALL
  SELECT 'schema', COALESCE(nspacl, acldefault('n', nspowner)) FROM pg_namespace WHERE nspname = 'public'
  UNION ALL
  SELECT 'table', COALESCE(c.relacl, acldefault('r', c.relowner)) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'public' AND c.relkind IN ('r', 'v', 'm', 'f', 'p')
  UNION ALL
  SELECT 'sequence', COALESCE(c.relacl, acldefault('s', c.relowner)) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'public' AND c.relkind = 'S'
), defaults(kind, acl) AS (
  SELECT CASE d.defaclobjtype WHEN 'S' THEN 'sequence' ELSE 'table' END, d.defaclacl FROM pg_default_acl d JOIN pg_namespace n ON n.oid = d.defaclnamespace JOIN pg_roles r ON r.oid = d.defaclrole WHERE n.nspname = 'public' AND r.rolname = current_user AND d.defaclobjtype IN ('r', 'S')
), sources AS (
  SELECT kind, acl FROM objects
  UNION ALL
  SELECT kind, acl FROM defaults d WHERE NOT EXISTS (SELECT 1 FROM objects o WHERE o.kind = d.kind)
), wanted(permission, kind, privilege) AS (
  VALUES ('connect', 'database', 'CONNECT'), ('schemaUsage', 'schema', 'USAGE'), ('schemaCreate', 'schema', 'CREATE'),
    ('select', 'table', 'SELECT'), ('insert', 'table', 'INSERT'), ('update', 'table', 'UPDATE'), ('delete', 'table', 'DELETE'),
    ('truncate', 'table', 'TRUNCATE'), ('references', 'table', 'REFERENCES'), ('trigger', 'table', 'TRIGGER'),
    ('sequences', 'sequence', 'USAGE'), ('sequences', 'sequence', 'SELECT'), ('sequences', 'sequence', 'UPDATE')
), checks AS (
  SELECT w.permission, EXISTS (SELECT 1 FROM aclexplode(s.acl) a JOIN target t ON t.oid = a.grantee WHERE a.privilege_type = w.privilege) as held
  FROM wanted w JOIN sources s ON s.kind = w.kind
)
SELECT permission, bool_and(held) as granted, bool_or(held) AND NOT bool_and(held) as partial FROM checks GROUP BY permission"#,
            role_name.replace('\'', "''")
        )),
        DbEngine::Mysql => {
            let grantee = mysql_grantee(role_name, host);
            // `_` and `%` are wildcards in a grant, so one database can be spelled escaped or not.
            // The server applies the escaped entry when both exist, so that is the one to read.
            let escaped = if literal_database_names {
                "DATABASE()"
            } else {
                r"REPLACE(REPLACE(DATABASE(), '_', '\\_'), '%', '\\%')"
            };
            Ok(format!(
                r#"SELECT w.permission,
  EXISTS (SELECT 1 FROM information_schema.SCHEMA_PRIVILEGES WHERE {grantee} AND TABLE_SCHEMA = s.scope AND PRIVILEGE_TYPE = w.privilege) as granted,
  EXISTS (SELECT 1 FROM information_schema.USER_PRIVILEGES WHERE {grantee} AND PRIVILEGE_TYPE = w.privilege) as `global`,
  s.scope
FROM (
  SELECT 'schemaCreate' as permission, 'CREATE' as privilege UNION ALL SELECT 'select', 'SELECT' UNION ALL SELECT 'insert', 'INSERT'
  UNION ALL SELECT 'update', 'UPDATE' UNION ALL SELECT 'delete', 'DELETE' UNION ALL SELECT 'references', 'REFERENCES' UNION ALL SELECT 'trigger', 'TRIGGER'
) w CROSS JOIN (
  SELECT CASE WHEN EXISTS (SELECT 1 FROM information_schema.SCHEMA_PRIVILEGES WHERE {grantee} AND TABLE_SCHEMA = DATABASE())
    AND NOT EXISTS (SELECT 1 FROM information_schema.SCHEMA_PRIVILEGES WHERE {grantee} AND TABLE_SCHEMA = {escaped})
    THEN DATABASE() ELSE {escaped} END as scope
) s"#
            ))
        }
        DbEngine::Sqlserver => Ok(format!(
            r#"SELECT w.permission, CAST(CASE WHEN EXISTS (
  SELECT 1 FROM sys.database_permissions p JOIN sys.database_principals u ON u.principal_id = p.grantee_principal_id
  WHERE u.name = N'{}' AND p.state IN ('G', 'W') AND p.permission_name = w.privilege
    AND ((w.privilege = 'CONNECT' AND p.class = 0) OR (w.privilege <> 'CONNECT' AND p.class = 3 AND p.major_id = SCHEMA_ID('dbo')))
) THEN 1 ELSE 0 END AS bit) as granted
FROM (VALUES ('connect', 'CONNECT'), ('select', 'SELECT'), ('insert', 'INSERT'), ('update', 'UPDATE'), ('delete', 'DELETE'), ('references', 'REFERENCES')) w(permission, privilege)"#,
            role_name.replace('\'', "''")
        )),
        DbEngine::Sqlite => Err("SQLite has no users or permissions.".into()),
    }
}

pub fn count_rows(
    connection: &ConnectionInput,
    table_name: &str,
    where_clause: Option<&str>,
) -> Result<String, String> {
    let quote = quote_for(connection.engine);
    Ok(format!(
        "SELECT COUNT(*) as count FROM {}{}",
        quote_qualified(table_name, quote),
        clean_where(where_clause)?
    ))
}

pub fn select_rows(
    connection: &ConnectionInput,
    table_name: &str,
    limit: i64,
    offset: i64,
    where_clause: Option<&str>,
    options: Option<&RowQueryOptions>,
) -> Result<String, String> {
    match connection.engine {
        DbEngine::Postgres => build_select_rows(
            table_name,
            limit,
            offset,
            where_clause,
            options,
            quote_double,
            |limit, offset, _| format!(" LIMIT {limit} OFFSET {offset}"),
        ),
        DbEngine::Mysql => build_select_rows(
            table_name,
            limit,
            offset,
            where_clause,
            options,
            quote_backtick,
            |limit, offset, _| format!(" LIMIT {limit} OFFSET {offset}"),
        ),
        DbEngine::Sqlite => build_select_rows(
            table_name,
            limit,
            offset,
            where_clause,
            options,
            quote_double,
            |limit, offset, _| format!(" LIMIT {limit} OFFSET {offset}"),
        ),
        DbEngine::Sqlserver => build_select_rows(
            table_name,
            limit,
            offset,
            where_clause,
            options,
            quote_bracket,
            |limit, offset, has_sort| {
                format!(
                    "{} OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY",
                    if has_sort {
                        ""
                    } else {
                        " ORDER BY (SELECT NULL)"
                    }
                )
            },
        ),
    }
}

pub fn explain_rows(
    connection: &ConnectionInput,
    table_name: &str,
    where_clause: Option<&str>,
) -> Result<String, String> {
    let quote = quote_for(connection.engine);
    let base = format!(
        "SELECT * FROM {}{}",
        quote_qualified(table_name, quote),
        clean_where(where_clause)?
    );
    Ok(match connection.engine {
        DbEngine::Postgres | DbEngine::Mysql => format!("EXPLAIN {base} LIMIT 25"),
        DbEngine::Sqlite => format!("EXPLAIN QUERY PLAN {base} LIMIT 25"),
        DbEngine::Sqlserver => {
            format!("{base} ORDER BY (SELECT NULL) OFFSET 0 ROWS FETCH NEXT 25 ROWS ONLY")
        }
    })
}

pub fn insert_row(
    connection: &ConnectionInput,
    table_name: &str,
    data: &BTreeMap<String, Value>,
) -> String {
    match connection.engine {
        DbEngine::Postgres => build_insert(table_name, data, quote_double, pg_placeholder),
        DbEngine::Mysql => build_insert(table_name, data, quote_backtick, |_, _| "?".into()),
        DbEngine::Sqlite => build_insert(table_name, data, quote_double, |_, _| "?".into()),
        DbEngine::Sqlserver => build_insert(table_name, data, quote_bracket, |index, _| {
            format!("@P{index}")
        }),
    }
}

pub fn update_row(
    connection: &ConnectionInput,
    table_name: &str,
    original: &BTreeMap<String, Value>,
    next: &BTreeMap<String, Value>,
) -> String {
    match connection.engine {
        DbEngine::Postgres => build_update_postgres(table_name, original, next),
        DbEngine::Mysql => build_update(table_name, original, next, quote_backtick, |_, _| {
            "?".into()
        }),
        DbEngine::Sqlite => {
            build_update(table_name, original, next, quote_double, |_, _| "?".into())
        }
        DbEngine::Sqlserver => {
            build_update(table_name, original, next, quote_bracket, |index, _| {
                format!("@P{index}")
            })
        }
    }
}

pub fn delete_row(
    connection: &ConnectionInput,
    table_name: &str,
    row: &BTreeMap<String, Value>,
) -> String {
    match connection.engine {
        DbEngine::Postgres => {
            build_delete(table_name, row, quote_double, |index| format!("${index}"))
        }
        DbEngine::Mysql => build_delete(table_name, row, quote_backtick, |_| "?".into()),
        DbEngine::Sqlite => build_delete(table_name, row, quote_double, |_| "?".into()),
        DbEngine::Sqlserver => {
            build_delete(table_name, row, quote_bracket, |index| format!("@P{index}"))
        }
    }
}

pub fn create_database(connection: &ConnectionInput, name: &str) -> String {
    match connection.engine {
        DbEngine::Postgres => format!("CREATE DATABASE {}", quote_double(name)),
        DbEngine::Mysql => format!("CREATE DATABASE {}", quote_backtick(name)),
        DbEngine::Sqlite => format!(
            "ATTACH DATABASE {} AS {}",
            quote_double(name),
            quote_double(name)
        ),
        DbEngine::Sqlserver => format!("CREATE SCHEMA {}", quote_bracket(name)),
    }
}

fn quote_for(engine: DbEngine) -> fn(&str) -> String {
    match engine {
        DbEngine::Postgres | DbEngine::Sqlite => quote_double,
        DbEngine::Mysql => quote_backtick,
        DbEngine::Sqlserver => quote_bracket,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn postgres_connection() -> ConnectionInput {
        ConnectionInput {
            engine: DbEngine::Postgres,
            host: "localhost".into(),
            port: "5432".into(),
            database: "postgres".into(),
            username: "postgres".into(),
            password: Some("postgres".into()),
            ssl_mode: None,
            ssl_root_cert: None,
            production: false,
            write_confirmed: false,
        }
    }

    #[test]
    fn builds_postgres_connection_string_with_encoded_credentials() {
        let connection = ConnectionInput {
            username: "user@example.com".into(),
            password: Some("p@ss word".into()),
            ..postgres_connection()
        };

        let value = connection_string(&connection).expect("connection string");

        assert_eq!(
            value,
            "postgres://user%40example.com:p%40ss%20word@localhost:5432/postgres?sslmode=prefer"
        );
    }

    #[test]
    fn connection_string_carries_the_chosen_ssl_mode() {
        let with_mode = |engine, mode: Option<&str>| {
            connection_string(&ConnectionInput {
                engine,
                ssl_mode: mode.map(Into::into),
                ssl_root_cert: Some("C:/certs/my ca.pem".into()),
                ..postgres_connection()
            })
        };
        let ends_with = |engine, mode, suffix: &str| {
            let url = with_mode(engine, mode).unwrap();
            assert!(url.ends_with(suffix), "{url}");
        };
        ends_with(DbEngine::Postgres, None, "?sslmode=prefer");
        ends_with(DbEngine::Postgres, Some("allow"), "?sslmode=prefer");
        ends_with(DbEngine::Postgres, Some("disable"), "?sslmode=disable");
        ends_with(DbEngine::Postgres, Some("require"), "?sslmode=require");
        ends_with(
            DbEngine::Postgres,
            Some("verify-full"),
            "?sslmode=verify-full&sslrootcert=C%3A%2Fcerts%2Fmy%20ca.pem",
        );
        ends_with(
            DbEngine::Mysql,
            Some("verify-full"),
            "?ssl-mode=VERIFY_IDENTITY&ssl-ca=C%3A%2Fcerts%2Fmy%20ca.pem",
        );
        assert!(with_mode(DbEngine::Postgres, Some("nonsense")).is_err());
    }

    #[test]
    fn slow_queries_follow_the_extension_version_and_order() {
        let recent = slow_queries("pub\"lic", true, SlowQueryOrder::Mean);
        assert!(recent.contains("ORDER BY s.mean_exec_time DESC"));
        assert!(!recent.contains("pub\"lic"));
        let old = slow_queries("public", false, SlowQueryOrder::Total);
        assert!(old.contains("ORDER BY s.total_time DESC"));
        assert!(!old.contains("exec_time"));
    }

    #[test]
    fn metrics_require_postgres() {
        let connection = postgres_connection();
        assert!(database_activity(&connection).is_ok());
        assert!(table_metrics(&connection).is_ok());
        assert!(blocked_sessions(&connection).is_ok());

        let mysql = ConnectionInput {
            engine: DbEngine::Mysql,
            ..connection
        };
        assert!(database_activity(&mysql).is_err());
        assert!(table_metrics(&mysql).is_err());
        assert!(blocked_sessions(&mysql).is_err());
    }

    #[test]
    fn diagnosis_escapes_the_table_name_and_requires_postgres() {
        let connection = postgres_connection();
        let sql = diagnose_table(&connection, "it's").expect("sql");
        assert!(sql.ends_with("c.relname = 'it''s'"));

        let sqlite = ConnectionInput {
            engine: DbEngine::Sqlite,
            ..connection
        };
        assert!(diagnose_table(&sqlite, "users").is_err());
    }

    #[test]
    fn triggers_escape_the_table_name() {
        let postgres = postgres_connection();
        let sql = list_triggers(&postgres, "it's").expect("sql");
        assert!(sql.contains("c.relname = 'it''s'"));

        let mysql = ConnectionInput {
            engine: DbEngine::Mysql,
            ..postgres
        };
        let sql = list_triggers(&mysql, r"it\'s").expect("sql");
        assert!(sql.contains(r"EVENT_OBJECT_TABLE = 'it\\''s'"));
    }

    #[test]
    fn builds_paginated_select_with_where_project_sort_and_skip() {
        let connection = postgres_connection();
        let options = RowQueryOptions {
            project: Some("id, profile.name".into()),
            sort: Some("created_at desc, id asc".into()),
            skip: Some(5),
            limit: Some(10),
        };

        let sql = select_rows(
            &connection,
            "public.users",
            25,
            20,
            Some("WHERE active = true"),
            Some(&options),
        )
        .expect("select sql");

        assert_eq!(
            sql,
            "SELECT \"id\", \"profile\".\"name\" FROM \"public\".\"users\" WHERE active = true ORDER BY \"created_at\" DESC, \"id\" ASC LIMIT 10 OFFSET 25"
        );
    }

    #[test]
    fn rejects_semicolons_in_where_clauses() {
        let connection = postgres_connection();

        let error = count_rows(&connection, "users", Some("id = 1; DROP TABLE users"))
            .expect_err("where clause should be rejected");

        assert!(error.contains("semicolons"));
    }

    #[test]
    fn builds_mutation_sql_with_null_safe_exact_where() {
        let connection = postgres_connection();
        let original = BTreeMap::from([
            ("id".to_string(), Value::from(1)),
            ("deleted_at".to_string(), Value::Null),
        ]);
        let next = BTreeMap::from([
            ("id".to_string(), Value::from(1)),
            ("name".to_string(), Value::from("Romeu")),
        ]);

        let sql = update_row(&connection, "users", &original, &next);

        assert_eq!(
            sql,
            "UPDATE \"users\" SET \"id\" = $1, \"name\" = $2 WHERE \"deleted_at\" IS NULL AND \"id\"::text = $3"
        );
    }

    #[test]
    fn casts_postgres_typed_editor_values() {
        let connection = postgres_connection();
        let original = BTreeMap::from([("id".to_string(), Value::from(1))]);
        let next = BTreeMap::from([
            (
                "created_at".to_string(),
                serde_json::json!({
                    "__romeuSqlType": "timestamp without time zone",
                    "value": "2026-06-27T20:31:03.543"
                }),
            ),
            (
                "payload".to_string(),
                serde_json::json!({
                    "__romeuSqlType": "jsonb",
                    "value": { "active": true }
                }),
            ),
        ]);

        let sql = update_row(&connection, "users", &original, &next);

        assert_eq!(
            sql,
            "UPDATE \"users\" SET \"created_at\" = $1::timestamp without time zone, \"payload\" = $2::jsonb WHERE \"id\"::text = $3"
        );
    }

    #[test]
    fn quotes_identifier_parts_and_strips_dangerous_delimiters() {
        let connection = postgres_connection();

        let sql =
            select_rows(&connection, "public.\"users\"", 10, 0, None, None).expect("select sql");

        assert_eq!(sql, "SELECT * FROM \"public\".\"users\" LIMIT 10 OFFSET 0");
    }
}
