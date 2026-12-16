use crate::capability::Capabilities;
use ace_core::{EngineKind, Value};

/// SQL dialect helpers — UI never concatenates SQL by hand.
pub trait Dialect: Send + Sync {
    fn engine(&self) -> EngineKind;
    fn capabilities(&self) -> Capabilities;
    fn quote_ident(&self, name: &str) -> String;
    fn quote_string(&self, value: &str) -> String;

    fn format_value(&self, value: &Value) -> String {
        value.to_sql_literal()
    }

    fn qualified_name(&self, database: Option<&str>, table: &str) -> String {
        match database {
            Some(db) if !db.is_empty() => {
                format!("{}.{}", self.quote_ident(db), self.quote_ident(table))
            }
            _ => self.quote_ident(table),
        }
    }

    fn limit_offset(&self, limit: usize, offset: usize) -> String {
        format!("LIMIT {limit} OFFSET {offset}")
    }

    fn show_databases_sql(&self) -> String;
    fn show_tables_sql(&self, database: &str) -> String;
    fn describe_table_sql(&self, database: &str, table: &str) -> String;
    fn show_create_table_sql(&self, database: &str, table: &str) -> String;
    fn select_all_sql(&self, database: &str, table: &str, where_clause: Option<&str>) -> String {
        let mut sql = format!(
            "SELECT * FROM {}",
            self.qualified_name(Some(database), table)
        );
        if let Some(w) = where_clause {
            if !w.trim().is_empty() {
                sql.push_str(" WHERE ");
                sql.push_str(w);
            }
        }
        sql
    }

    fn count_sql(&self, database: &str, table: &str, where_clause: Option<&str>) -> String {
        let mut sql = format!(
            "SELECT COUNT(*) AS cnt FROM {}",
            self.qualified_name(Some(database), table)
        );
        if let Some(w) = where_clause {
            if !w.trim().is_empty() {
                sql.push_str(" WHERE ");
                sql.push_str(w);
            }
        }
        sql
    }

    fn explain_sql(&self, query: &str) -> String {
        format!("EXPLAIN {query}")
    }

    /// Statement that switches the current database (or current schema on Oracle).
    fn use_database_sql(&self, name: &str) -> String {
        format!("USE {}", self.quote_ident(name))
    }

    fn kill_query_sql(&self, process_id: u64) -> String {
        format!("KILL QUERY {process_id}")
    }

    fn process_list_sql(&self) -> String {
        "SHOW FULL PROCESSLIST".into()
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MysqlDialect;

impl Dialect for MysqlDialect {
    fn engine(&self) -> EngineKind {
        EngineKind::Mysql
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::mysql_full()
    }

    fn quote_ident(&self, name: &str) -> String {
        format!("`{}`", name.replace('`', "``"))
    }

    fn quote_string(&self, value: &str) -> String {
        format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
    }

    fn show_databases_sql(&self) -> String {
        "SHOW DATABASES".into()
    }

    fn show_tables_sql(&self, database: &str) -> String {
        format!("SHOW FULL TABLES FROM {}", self.quote_ident(database))
    }

    fn describe_table_sql(&self, database: &str, table: &str) -> String {
        format!(
            "SHOW FULL COLUMNS FROM {}",
            self.qualified_name(Some(database), table)
        )
    }

    fn show_create_table_sql(&self, database: &str, table: &str) -> String {
        format!(
            "SHOW CREATE TABLE {}",
            self.qualified_name(Some(database), table)
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PostgresDialect {
    engine: EngineKind,
}

impl Default for PostgresDialect {
    fn default() -> Self {
        Self {
            engine: EngineKind::Postgres,
        }
    }
}

impl PostgresDialect {
    pub fn new(engine: EngineKind) -> Self {
        Self {
            engine: if engine.is_postgres_family() {
                engine
            } else {
                EngineKind::Postgres
            },
        }
    }
}

impl Dialect for PostgresDialect {
    fn engine(&self) -> EngineKind {
        self.engine
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::postgres_full()
    }

    fn quote_ident(&self, name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    fn quote_string(&self, value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }

    fn format_value(&self, value: &Value) -> String {
        match value {
            Value::Null => "NULL".into(),
            Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
            Value::I64(v) => v.to_string(),
            Value::U64(v) => v.to_string(),
            Value::F64(v) => {
                if v.is_finite() {
                    v.to_string()
                } else {
                    "NULL".into()
                }
            }
            Value::String(s) => self.quote_string(s),
            Value::Bytes(b) => {
                let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
                format!("'\\x{hex}'::bytea")
            }
            Value::Date(d) => format!("'{d}'"),
            Value::Time(t) => format!("'{t}'"),
            Value::DateTime(dt) => format!("'{}'", dt.format("%Y-%m-%d %H:%M:%S%.f")),
            Value::Json(j) => self.quote_string(&j.to_string()),
        }
    }

    fn show_databases_sql(&self) -> String {
        "SELECT datname FROM pg_database WHERE datistemplate = false ORDER BY 1".into()
    }

    fn show_tables_sql(&self, schema: &str) -> String {
        format!(
            "SELECT table_name::text, table_type::text FROM information_schema.tables \
             WHERE table_schema = {} ORDER BY 1",
            self.quote_string(schema)
        )
    }

    fn describe_table_sql(&self, schema: &str, table: &str) -> String {
        format!(
            "SELECT column_name::text, data_type::text, is_nullable::text, column_default::text \
             FROM information_schema.columns \
             WHERE table_schema = {} AND table_name = {} ORDER BY ordinal_position",
            self.quote_string(schema),
            self.quote_string(table)
        )
    }

    fn show_create_table_sql(&self, schema: &str, table: &str) -> String {
        // PostgreSQL has no SHOW CREATE; callers use pg_dump-style reconstruction.
        format!(
            "SELECT '/* use information_schema for {}.{} */'",
            schema, table
        )
    }

    fn process_list_sql(&self) -> String {
        "SELECT pid, usename, client_addr::text, datname, state, query, \
         EXTRACT(EPOCH FROM (now() - query_start))::bigint AS time \
         FROM pg_stat_activity"
            .into()
    }

    fn kill_query_sql(&self, process_id: u64) -> String {
        format!("SELECT pg_cancel_backend({process_id})")
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct OracleDialect;

impl Dialect for OracleDialect {
    fn engine(&self) -> EngineKind {
        EngineKind::Oracle
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            schemas: true,
            triggers: true,
            views: true,
            routines: true,
            foreign_keys: true,
            indexes: true,
            transactions: true,
            ..Capabilities::default()
        }
    }

    fn quote_ident(&self, name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    fn quote_string(&self, value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }

    fn use_database_sql(&self, name: &str) -> String {
        format!(
            "ALTER SESSION SET CURRENT_SCHEMA = {}",
            self.quote_ident(name)
        )
    }

    fn format_value(&self, value: &Value) -> String {
        match value {
            Value::String(s) => self.quote_string(s),
            Value::Json(j) => self.quote_string(&j.to_string()),
            Value::Time(t) => self.quote_string(&t.to_string()),
            Value::Bytes(b) => {
                let hex: String = b.iter().map(|byte| format!("{byte:02X}")).collect();
                format!("HEXTORAW('{hex}')")
            }
            Value::Date(d) => format!("DATE '{d}'"),
            Value::DateTime(dt) => format!("TIMESTAMP '{}'", dt.format("%Y-%m-%d %H:%M:%S%.f")),
            other => other.to_sql_literal(),
        }
    }

    fn limit_offset(&self, limit: usize, offset: usize) -> String {
        format!("OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY")
    }

    fn show_databases_sql(&self) -> String {
        "SELECT DISTINCT owner FROM all_objects ORDER BY owner".into()
    }

    fn show_tables_sql(&self, schema: &str) -> String {
        format!(
            "SELECT object_name, object_type FROM all_objects WHERE owner = {} ORDER BY object_name",
            self.quote_string(schema)
        )
    }

    fn describe_table_sql(&self, schema: &str, table: &str) -> String {
        format!(
            "SELECT column_name, data_type, nullable FROM all_tab_columns WHERE owner = {} AND table_name = {} ORDER BY column_id",
            self.quote_string(schema),
            self.quote_string(table)
        )
    }

    fn show_create_table_sql(&self, schema: &str, table: &str) -> String {
        format!(
            "SELECT DBMS_METADATA.GET_DDL('TABLE', {}, {}) FROM DUAL",
            self.quote_string(table),
            self.quote_string(schema)
        )
    }

    fn explain_sql(&self, query: &str) -> String {
        format!("EXPLAIN PLAN FOR {query}")
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SqliteDialect;

impl Dialect for SqliteDialect {
    fn engine(&self) -> EngineKind {
        EngineKind::Sqlite
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::sqlite_full()
    }

    fn quote_ident(&self, name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    fn quote_string(&self, value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }

    fn format_value(&self, value: &Value) -> String {
        match value {
            Value::Null => "NULL".into(),
            Value::Bool(b) => if *b { "1" } else { "0" }.into(),
            Value::I64(v) => v.to_string(),
            Value::U64(v) => v.to_string(),
            Value::F64(v) => {
                if v.is_finite() {
                    v.to_string()
                } else {
                    "NULL".into()
                }
            }
            Value::String(s) => self.quote_string(s),
            Value::Bytes(b) => {
                let hex: String = b.iter().map(|byte| format!("{byte:02X}")).collect();
                format!("X'{hex}'")
            }
            Value::Date(d) => format!("'{d}'"),
            Value::Time(t) => format!("'{t}'"),
            Value::DateTime(dt) => format!("'{}'", dt.format("%Y-%m-%d %H:%M:%S%.f")),
            Value::Json(j) => self.quote_string(&j.to_string()),
        }
    }

    fn qualified_name(&self, _database: Option<&str>, table: &str) -> String {
        // SQLite attachment names like "main" are fine; file paths must never be
        // interpolated as schema qualifiers.
        self.quote_ident(table)
    }

    fn show_databases_sql(&self) -> String {
        "PRAGMA database_list".into()
    }

    fn show_tables_sql(&self, _database: &str) -> String {
        "SELECT name, type FROM sqlite_master WHERE type IN ('table','view') \
         AND name NOT LIKE 'sqlite_%' ORDER BY name"
            .into()
    }

    fn describe_table_sql(&self, _database: &str, table: &str) -> String {
        format!("PRAGMA table_info({})", self.quote_ident(table))
    }

    fn show_create_table_sql(&self, _database: &str, table: &str) -> String {
        format!(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name={}",
            self.quote_string(table)
        )
    }
}
