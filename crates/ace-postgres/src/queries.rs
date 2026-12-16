//! PostgreSQL catalog SQL used by the driver.
//!
//! All catalog queries read directly from `pg_catalog` (rather than
//! `information_schema`) so PostgreSQL 10+ and KingbaseES V008 behave
//! consistently without tripping over Kingbase `information_schema` quirks.
//! The `$1` bind parameter on object-listing and table-metadata queries is a
//! schema name (`public` by default), not a database name (`datname`).

/// Schema used when the session has not selected a different one.
pub const DEFAULT_SCHEMA: &str = "public";

/// Lists all non-toast/temp schemas (namespaces) in the current database.
///
/// System schemas such as sys, sys_catalog, and pg_catalog are included on
/// purpose so Ace matches Navicat's default tree, while internal toast/temp
/// namespaces are excluded to stay consistent with cross-schema search.
pub const LIST_SCHEMAS_SQL: &str = "\
SELECT n.nspname::text \
FROM pg_catalog.pg_namespace n \
WHERE n.nspname NOT LIKE 'pg_toast%' \
  AND n.nspname NOT LIKE 'pg_temp_%' \
ORDER BY 1";

/// Lists tables and views in a single schema (`$1`).
pub const LIST_OBJECTS_SQL: &str = "\
SELECT c.relname::text, \
CASE c.relkind \
  WHEN 'v' THEN 'VIEW' \
  WHEN 'm' THEN 'MATERIALIZED VIEW' \
  ELSE 'BASE TABLE' \
END \
FROM pg_catalog.pg_class c \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = $1 \
  AND c.relkind IN ('r', 'p', 'v', 'm') \
  AND NOT c.relispartition \
ORDER BY 1";

/// Lists functions and procedures in schema $1.
///
/// prokind is PostgreSQL 11+ / KingbaseES V008R6-compatible. Overloaded
/// names are collapsed with DISTINCT so the sidebar shows one entry per name.
pub const LIST_ROUTINES_SQL: &str = "\
SELECT DISTINCT p.proname::text, \
CASE p.prokind WHEN 'p' THEN 'PROCEDURE' ELSE 'FUNCTION' END \
FROM pg_catalog.pg_proc p \
JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
WHERE n.nspname = $1 \
  AND p.prokind IN ('f', 'p') \
ORDER BY 1";

/// Searches tables and views across all non-toast/temp schemas (`$1` is an ILIKE pattern).
///
/// User schemas sort before system schemas so `LIMIT 200` does not crowd out user objects.
pub const SEARCH_OBJECTS_SQL: &str = "\
SELECT nspname, relname, kind FROM ( \
  SELECT n.nspname::text AS nspname, c.relname::text AS relname, \
  CASE c.relkind \
    WHEN 'v' THEN 'VIEW' \
    WHEN 'm' THEN 'MATERIALIZED VIEW' \
    ELSE 'BASE TABLE' \
  END AS kind, \
  CASE WHEN n.nspname IN ('pg_catalog', 'information_schema', 'sys', 'sys_catalog') THEN 1 ELSE 0 END AS is_sys \
  FROM pg_catalog.pg_class c \
  JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
  WHERE n.nspname NOT LIKE 'pg_toast%' \
    AND n.nspname NOT LIKE 'pg_temp_%' \
    AND c.relkind IN ('r', 'p', 'v', 'm') \
    AND NOT c.relispartition \
    AND c.relname ILIKE $1 \
) s \
ORDER BY is_sys, nspname, relname \
LIMIT 200";

/// Searches functions and procedures across all non-toast/temp schemas (`$1` is an ILIKE pattern).
///
/// Matches the same schema scope as `LIST_SCHEMAS_SQL` and `SEARCH_OBJECTS_SQL`,
/// ranking user schemas ahead of system schemas so `LIMIT 100` prefers user routines.
pub const SEARCH_ROUTINES_SQL: &str = "\
SELECT nspname, proname, kind FROM ( \
  SELECT DISTINCT n.nspname::text AS nspname, p.proname::text AS proname, \
  CASE p.prokind WHEN 'p' THEN 'PROCEDURE' ELSE 'FUNCTION' END AS kind, \
  CASE WHEN n.nspname IN ('pg_catalog', 'information_schema', 'sys', 'sys_catalog') THEN 1 ELSE 0 END AS is_sys \
  FROM pg_catalog.pg_proc p \
  JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
  WHERE n.nspname NOT LIKE 'pg_toast%' \
    AND n.nspname NOT LIKE 'pg_temp_%' \
    AND p.prokind IN ('f', 'p') \
    AND p.proname ILIKE $1 \
) s \
ORDER BY is_sys, nspname, proname \
LIMIT 100";

/// Describes columns of a table or view in schema `$1` named `$2`.
pub const TABLE_COLUMNS_SQL: &str = "\
SELECT a.attname::text, \
pg_catalog.format_type(a.atttypid, NULL)::text, \
CASE WHEN a.attnotnull THEN 'NO' ELSE 'YES' END, \
pg_catalog.pg_get_expr(ad.adbin, ad.adrelid)::text, \
a.attnum::int, \
CASE \
  WHEN a.atttypmod > 4 AND t.typname IN ('varchar', 'bpchar', 'varcharbyte', 'bpcharbyte') THEN (a.atttypmod - 4)::int \
  WHEN a.atttypmod >= 0 AND t.typname IN ('bit', 'varbit') THEN a.atttypmod::int \
  ELSE NULL \
END, \
CASE \
  WHEN a.atttypmod > 4 AND t.typname = 'numeric' THEN (((a.atttypmod - 4) >> 16) & 65535)::int \
  ELSE NULL \
END, \
CASE \
  WHEN a.atttypmod > 4 AND t.typname = 'numeric' THEN ((a.atttypmod - 4) & 65535)::int \
  ELSE NULL \
END, \
CASE WHEN col.collname IS NOT NULL AND col.collname <> 'default' THEN col.collname::text ELSE NULL END, \
CASE a.attidentity WHEN 'a' THEN 'YES' WHEN 'd' THEN 'YES' ELSE 'NO' END, \
CASE a.attidentity WHEN 'a' THEN 'ALWAYS' WHEN 'd' THEN 'BY DEFAULT' ELSE NULL END, \
CASE \
  WHEN a.atttypmod >= 0 AND t.typname IN ('time', 'timetz', 'timestamp', 'timestamptz', 'datetime') THEN a.atttypmod::int \
  WHEN a.atttypmod >= 0 AND t.typname = 'interval' THEN (a.atttypmod & 65535)::int \
  ELSE NULL \
END, \
t.typname::text \
FROM pg_catalog.pg_attribute a \
JOIN pg_catalog.pg_class r ON r.oid = a.attrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = r.relnamespace \
JOIN pg_catalog.pg_type t ON t.oid = a.atttypid \
LEFT JOIN pg_catalog.pg_attrdef ad ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum \
LEFT JOIN pg_catalog.pg_collation col ON col.oid = a.attcollation \
WHERE n.nspname = $1 \
  AND r.relname = $2 \
  AND r.relkind IN ('r', 'p', 'v', 'm', 'f') \
  AND a.attnum > 0 \
  AND NOT a.attisdropped \
ORDER BY a.attnum";

/// Lists primary-key and unique constraints for a table in schema `$1` named `$2`.
pub const TABLE_KEY_CONSTRAINTS_SQL: &str = "\
SELECT con.conname::text, \
CASE con.contype WHEN 'p' THEN 'PRIMARY KEY' ELSE 'UNIQUE' END, \
a.attname::text, \
k.ord::int \
FROM pg_catalog.pg_constraint con \
JOIN pg_catalog.pg_class r ON r.oid = con.conrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = r.relnamespace \
JOIN LATERAL unnest(con.conkey) WITH ORDINALITY AS k(attnum, ord) ON true \
JOIN pg_catalog.pg_attribute a ON a.attrelid = r.oid AND a.attnum = k.attnum AND NOT a.attisdropped \
WHERE n.nspname = $1 \
  AND r.relname = $2 \
  AND con.contype IN ('p', 'u') \
ORDER BY con.contype, con.conname, k.ord";

/// Process list from `pg_stat_activity`.
///
/// `usename`/`datname`/`state`/`query` are cast to `text`, and `pid` to
/// `bigint`. KingbaseES may advertise a non-standard OID for the `name` type,
/// and may return `pid` as int8; uncast `Row::get` then panics and aborts the
/// Tokio runtime.
pub const PROCESS_LIST_SQL: &str = "\
SELECT pid::bigint, usename::text, coalesce(client_addr::text, ''), datname::text, state::text, \
coalesce(EXTRACT(EPOCH FROM (now() - query_start))::bigint, 0), query::text \
FROM pg_stat_activity";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_queries_use_pg_catalog_and_bind_schema() {
        for sql in [LIST_OBJECTS_SQL, LIST_ROUTINES_SQL, TABLE_COLUMNS_SQL, TABLE_KEY_CONSTRAINTS_SQL] {
            assert!(sql.contains("n.nspname = $1"));
            assert!(sql.contains("pg_catalog."));
            assert!(!sql.contains("information_schema."));
            assert!(!sql.contains("datname"));
            assert!(!sql.contains("current_database"));
        }
        assert!(LIST_SCHEMAS_SQL.contains("pg_catalog.pg_namespace"));
        assert!(LIST_SCHEMAS_SQL.contains("nspname"));
        assert!(LIST_SCHEMAS_SQL.contains("NOT LIKE 'pg_toast%'"));
        assert!(LIST_SCHEMAS_SQL.contains("NOT LIKE 'pg_temp_%'"));
        assert!(TABLE_COLUMNS_SQL.contains("r.relname = $2"));
        assert!(TABLE_KEY_CONSTRAINTS_SQL.contains("r.relname = $2"));
        assert!(SEARCH_OBJECTS_SQL.contains("pg_catalog.pg_class"));
        assert!(SEARCH_OBJECTS_SQL.contains("ILIKE $1"));
        assert!(SEARCH_OBJECTS_SQL.contains("NOT LIKE 'pg_toast%'"));
        assert!(SEARCH_OBJECTS_SQL.contains("NOT LIKE 'pg_temp_%'"));
        assert!(SEARCH_ROUTINES_SQL.contains("pg_catalog.pg_proc"));
        assert!(SEARCH_ROUTINES_SQL.contains("ILIKE $1"));
        assert!(SEARCH_ROUTINES_SQL.contains("NOT LIKE 'pg_toast%'"));
        assert!(SEARCH_ROUTINES_SQL.contains("NOT LIKE 'pg_temp_%'"));
        assert!(!SEARCH_ROUTINES_SQL.contains("NOT IN"));
        assert!(SEARCH_ROUTINES_SQL.contains("ORDER BY is_sys"));
        assert_eq!(DEFAULT_SCHEMA, "public");
    }

    #[test]
    fn process_list_sql_casts_name_and_pid_for_kingbase() {
        assert!(PROCESS_LIST_SQL.contains("pg_stat_activity"));
        assert!(PROCESS_LIST_SQL.contains("pid::bigint"));
        assert!(PROCESS_LIST_SQL.contains("usename::text"));
        assert!(PROCESS_LIST_SQL.contains("client_addr::text"));
        assert!(PROCESS_LIST_SQL.contains("datname::text"));
        assert!(PROCESS_LIST_SQL.contains("state::text"));
        assert!(PROCESS_LIST_SQL.contains("query::text"));
        assert!(PROCESS_LIST_SQL.contains("EXTRACT(EPOCH FROM (now() - query_start))::bigint"));
    }
}
