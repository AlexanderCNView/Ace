//! Engine differences for session, identity, and catalog queries. Value/SQL expression differences are dispatched by Family in data.rs.

use crate::Endpoint;
use ace_core::{AceError, AceResult, EngineKind, Value};
use ace_driver::{CancelToken, TableMeta, TriggerMeta};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Family {
    /// MySQL and MariaDB
    Mysql,
    Oracle,
    /// PostgreSQL and KingbaseES (PostgreSQL-compatible mode)
    Postgres,
    Sqlite,
}

impl Family {
    pub fn of(engine: EngineKind) -> Self {
        match engine {
            EngineKind::Mysql | EngineKind::MariaDb => Self::Mysql,
            EngineKind::Oracle => Self::Oracle,
            EngineKind::Postgres | EngineKind::Kingbase => Self::Postgres,
            EngineKind::Sqlite => Self::Sqlite,
        }
    }

    /// Placeholder for the `position`-th bind parameter (1-based).
    pub fn bind_marker(self, position: usize) -> String {
        match self {
            Self::Oracle => format!(":{position}"),
            Self::Postgres => format!("${position}"),
            Self::Mysql | Self::Sqlite => "?".into(),
        }
    }
}

impl Endpoint {
    pub(crate) fn family(&self) -> Family {
        Family::of(self.engine())
    }
}

/// Identity is equal when the same database appears on both sides; used before apply to confirm the target was not replaced.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Identity {
    engine: EngineKind,
    database: Vec<Value>,
    namespace: String,
}

pub(crate) async fn identity(endpoint: &Endpoint, cancel: &CancelToken) -> AceResult<Identity> {
    let engine = endpoint.engine();
    let mut database = if endpoint.family() == Family::Postgres {
        let primary = "SELECT system_identifier::text, d.datname::text, d.oid::text \
                       FROM pg_control_system(), pg_database d \
                       WHERE d.datname = current_database()";
        let fallback = "SELECT COALESCE(inet_server_addr()::text, current_setting('unix_socket_directories', true)), \
                        COALESCE(inet_server_port()::text, current_setting('port', true)), \
                        d.datname::text, d.oid::text \
                        FROM pg_database d WHERE d.datname = current_database()";
        let rows = match endpoint.execute(primary, cancel).await {
            Ok(rows) if !rows.is_empty() => rows,
            Err(AceError::Cancelled) => return Err(AceError::Cancelled),
            _ => endpoint.execute(fallback, cancel).await?,
        };
        rows.into_iter()
            .next()
            .filter(|row| !row.is_empty())
            .ok_or_else(|| AceError::Connection("Could not verify the server identity".into()))?
    } else {
        let sql = match (endpoint.family(), engine) {
            (Family::Mysql, EngineKind::MariaDb) => {
                "SELECT @@hostname, @@port, @@datadir, @@lower_case_table_names"
            }
            (Family::Mysql, _) => "SELECT @@server_uuid, @@lower_case_table_names",
            (Family::Oracle, _) => {
                "SELECT SYS_CONTEXT('USERENV', 'DB_UNIQUE_NAME'), SYS_CONTEXT('USERENV', 'CON_NAME') FROM SYS.DUAL"
            }
            (Family::Sqlite, _) => "SELECT file FROM pragma_database_list WHERE name = 'main'",
            (Family::Postgres, _) => unreachable!(),
        };
        endpoint
            .execute(sql, cancel)
            .await?
            .into_iter()
            .next()
            .filter(|row| !row.is_empty())
            .ok_or_else(|| AceError::Connection("Could not verify the server identity".into()))?
    };
    let mut namespace = endpoint.namespace.clone();
    match endpoint.family() {
        Family::Mysql => {
            if database.pop().is_some_and(|value| value.to_string() != "0") {
                namespace = namespace.to_lowercase();
            }
        }
        Family::Sqlite => {
            // In-memory databases have no file path, so identity falls back to the connection id.
            let file = database[0].as_str().unwrap_or_default();
            let path = std::fs::canonicalize(file)
                .map(|path| path.display().to_string())
                .unwrap_or_else(|_| format!("memory:{}", endpoint.connection.id()));
            database = vec![Value::String(path)];
        }
        Family::Oracle | Family::Postgres => {}
    }
    Ok(Identity {
        engine,
        database,
        namespace,
    })
}

/// Compare both sides inside a read-only snapshot taken at the same moment.
pub(crate) async fn begin_read_snapshot(
    endpoint: &Endpoint,
    cancel: &CancelToken,
) -> AceResult<()> {
    let statements: &[&str] = match endpoint.family() {
        Family::Mysql => &[
            "SET SESSION time_zone = '+00:00'",
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ",
            "START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY",
        ],
        Family::Oracle => &["SET TRANSACTION READ ONLY"],
        Family::Postgres => &["BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"],
        Family::Sqlite => &["BEGIN"],
    };
    for sql in statements {
        endpoint.execute(sql, cancel).await?;
    }
    Ok(())
}

pub(crate) async fn end_read_snapshot(endpoint: &Endpoint) -> AceResult<()> {
    endpoint
        .execute("ROLLBACK", &CancelToken::new())
        .await
        .map(drop)
}

/// Session setup before writes: strict mode, foreign-key checks, and UTC time zone.
pub(crate) async fn prepare_session(target: &Endpoint, cancel: &CancelToken) -> AceResult<()> {
    let sql = match target.family() {
        Family::Mysql => {
            "SET SESSION time_zone = '+00:00', foreign_key_checks = 1, unique_checks = 1, sql_mode = CONCAT_WS(',', NULLIF(@@SESSION.sql_mode, ''), 'STRICT_ALL_TABLES')"
        }
        Family::Postgres => "SET TIME ZONE 'UTC'",
        Family::Sqlite => "PRAGMA foreign_keys = ON",
        Family::Oracle => return Ok(()),
    };
    target.execute(sql, cancel).await.map(drop)
}

/// Enabled triggers on the target table that would fire for the write.
pub(crate) async fn triggers(
    endpoint: &Endpoint,
    table: &str,
    cancel: &CancelToken,
) -> AceResult<Vec<TriggerMeta>> {
    let sql = match endpoint.family() {
        Family::Mysql => {
            "SELECT TRIGGER_NAME, EVENT_MANIPULATION, ACTION_STATEMENT, ACTION_TIMING, DEFINER
             FROM INFORMATION_SCHEMA.TRIGGERS WHERE EVENT_OBJECT_SCHEMA = ? AND EVENT_OBJECT_TABLE = ?"
        }
        Family::Oracle => {
            "SELECT trigger_name, triggering_event, trigger_body, trigger_type, owner
             FROM SYS.ALL_TRIGGERS WHERE table_owner = :1 AND table_name = :2 AND status = 'ENABLED'"
        }
        Family::Postgres => {
            "SELECT t.tgname::text,
                    concat_ws(' ', CASE WHEN t.tgtype::int & 4 <> 0 THEN 'INSERT' END,
                                   CASE WHEN t.tgtype::int & 16 <> 0 THEN 'UPDATE' END,
                                   CASE WHEN t.tgtype::int & 8 <> 0 THEN 'DELETE' END),
                    pg_get_triggerdef(t.oid), t.tgtype::text, NULL::text
             FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = $1::text AND c.relname = $2::text
               AND NOT t.tgisinternal AND t.tgenabled <> 'D'"
        }
        Family::Sqlite => {
            let mut triggers = endpoint
                .connection
                .list_triggers(&endpoint.namespace, table)
                .await?;
            triggers.sort_by(|left, right| left.name.cmp(&right.name));
            return Ok(triggers);
        }
    };
    let mut triggers: Vec<_> = endpoint
        .query_table(sql, table, cancel)
        .await?
        .iter()
        .map(|row| {
            let field = |index: usize| row.get(index).and_then(Value::as_str).map(str::to_owned);
            TriggerMeta {
                name: field(0).unwrap_or_default(),
                event: field(1).unwrap_or_default(),
                statement: field(2).unwrap_or_default(),
                timing: field(3).unwrap_or_default(),
                definer: field(4),
            }
        })
        .collect();
    triggers.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(triggers)
}

/// Whether updating this table's key values would cascade to rows in other tables. Oracle has no ON UPDATE cascade.
pub(crate) async fn cascading_updates(
    endpoint: &Endpoint,
    table: &str,
    cancel: &CancelToken,
) -> AceResult<bool> {
    let sql = match endpoint.family() {
        Family::Oracle => return Ok(false),
        Family::Mysql => {
            "SELECT 1 FROM INFORMATION_SCHEMA.REFERENTIAL_CONSTRAINTS r
             JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE k
             ON k.CONSTRAINT_SCHEMA = r.CONSTRAINT_SCHEMA AND k.CONSTRAINT_NAME = r.CONSTRAINT_NAME
             AND k.TABLE_NAME = r.TABLE_NAME
             WHERE k.REFERENCED_TABLE_SCHEMA = ? AND k.REFERENCED_TABLE_NAME = ?
             AND r.UPDATE_RULE IN ('CASCADE', 'SET NULL', 'SET DEFAULT') LIMIT 1"
        }
        Family::Postgres => {
            "SELECT 1 FROM pg_constraint con JOIN pg_class c ON c.oid = con.confrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = $1::text AND c.relname = $2::text
               AND con.contype = 'f' AND con.confupdtype IN ('c', 'n', 'd') LIMIT 1"
        }
        Family::Sqlite => {
            "SELECT 1 FROM sqlite_master m JOIN pragma_foreign_key_list(m.name) f
             WHERE m.type = 'table' AND f.\"table\" = ?2 COLLATE NOCASE
               AND f.on_update IN ('CASCADE', 'SET NULL', 'SET DEFAULT') LIMIT 1"
        }
    };
    Ok(!endpoint.query_table(sql, table, cancel).await?.is_empty())
}

/// Explicitly inserting key values does not advance PostgreSQL/Oracle sequences; after inserts, advance owned ascending sequences to the table maximum.
pub(crate) async fn advance_sequences(
    target: &Endpoint,
    meta: &TableMeta,
    cancel: &CancelToken,
) -> AceResult<()> {
    let dialect = target.connection.dialect();
    let table = target.qualified(&meta.name);
    match target.family() {
        Family::Postgres => {
            for column in meta.columns.iter().filter(|column| column.auto_increment) {
                let sql = format!(
                    "SELECT setval(v.seq, v.top) FROM (
                         SELECT pg_get_serial_sequence($1::text, $2::text)::regclass AS seq,
                                (SELECT max({column}) FROM {table}) AS top
                     ) v JOIN pg_sequence s ON s.seqrelid = v.seq
                     WHERE v.top IS NOT NULL AND s.seqincrement = 1 AND NOT s.seqcycle
                       AND v.top > COALESCE(pg_sequence_last_value(v.seq), s.seqstart - 1)",
                    column = dialect.quote_ident(&column.name),
                );
                let params = [
                    Value::from(table.as_str()),
                    Value::from(column.name.as_str()),
                ];
                target.query(&sql, &params, cancel).await?;
            }
        }
        Family::Oracle => {
            let identity_columns: Vec<_> = meta
                .columns
                .iter()
                .filter(|column| column.auto_increment)
                .collect();
            if identity_columns.is_empty() {
                return Ok(());
            }
            let rows = target
                .query_table(
                    "SELECT column_name, generation_type \
                     FROM all_tab_identity_cols \
                     WHERE owner = :1 AND table_name = :2",
                    &meta.name,
                    cancel,
                )
                .await?;
            for row in rows {
                let Some(col_name) = row.first().and_then(Value::as_str) else {
                    continue;
                };
                let generation = row.get(1).and_then(Value::as_str).unwrap_or("");
                if !generation.eq_ignore_ascii_case("BY DEFAULT") {
                    continue;
                }
                let col = dialect.quote_ident(col_name);
                let sql = format!(
                    "ALTER TABLE {table} MODIFY ({col} GENERATED BY DEFAULT AS IDENTITY (START WITH LIMIT VALUE))"
                );
                target.execute(&sql, cancel).await?;
            }
        }
        Family::Mysql | Family::Sqlite => {}
    }
    Ok(())
}

/// Extract unquoted SQLite DDL tokens outside strings/comments (uppercased) so identifiers or comment words are not mistaken for keywords.
pub(crate) fn sqlite_ddl_has_keyword(sql: &str, phrase: &str) -> bool {
    let want: Vec<String> = phrase
        .split_whitespace()
        .map(str::to_ascii_uppercase)
        .collect();
    if want.is_empty() {
        return false;
    }
    let tokens = sqlite_unquoted_words(sql);
    tokens.windows(want.len()).any(|window| window == want.as_slice())
}

fn sqlite_unquoted_words(sql: &str) -> Vec<String> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut words = Vec::new();
    while i < len {
        match bytes[i] {
            // Line comment -- ...
            b'-' if i + 1 < len && bytes[i + 1] == b'-' => {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            // Block comment /* ... */
            b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(len);
            }
            // Single-quoted string / double-quoted identifier / backtick identifier
            q @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < len {
                    if bytes[i] == q {
                        if i + 1 < len && bytes[i + 1] == q {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            // Bracket identifier [...]
            b'[' => {
                i += 1;
                while i < len && bytes[i] != b']' {
                    i += 1;
                }
                if i < len {
                    i += 1;
                }
            }
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let start = i;
                i += 1;
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                words.push(sql[start..i].to_ascii_uppercase());
            }
            _ => {
                i += 1;
            }
        }
    }
    words
}

#[cfg(test)]
mod sqlite_keyword_tests {
    use super::*;

    #[test]
    fn ignores_keywords_inside_identifiers_strings_and_comments() {
        let ddl = r#"CREATE TABLE "check_records" (
            id INTEGER PRIMARY KEY,
            "conflict_status" TEXT DEFAULT 'ON CONFLICT REPLACE',
            `strict_mode` INTEGER,
            [generated_as] TEXT,
            check_count INTEGER, -- CHECK (id > 0) WITHOUT ROWID
            /* REFERENCES other(id) COLLATE NOCASE */
            as_of_date TEXT
        )"#;
        for kw in [
            "CHECK",
            "GENERATED",
            "VIRTUAL",
            "WITHOUT ROWID",
            "STRICT",
            "COLLATE",
            "CONFLICT",
            "ON CONFLICT",
            "REFERENCES",
            "AS",
            "AUTOINCREMENT",
        ] {
            assert!(!sqlite_ddl_has_keyword(ddl, kw), "false positive on {kw}");
        }
    }

    #[test]
    fn detects_real_sqlite_ddl_keywords() {
        assert!(sqlite_ddl_has_keyword(
            "CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, v INT CHECK (v > 0)) STRICT",
            "AUTOINCREMENT"
        ));
        assert!(sqlite_ddl_has_keyword(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v INT UNIQUE ON CONFLICT REPLACE) WITHOUT ROWID",
            "ON CONFLICT"
        ));
        assert!(sqlite_ddl_has_keyword(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v INT) WITHOUT ROWID",
            "WITHOUT ROWID"
        ));
    }
}
