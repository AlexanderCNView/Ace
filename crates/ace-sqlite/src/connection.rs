use ace_core::{AceError, AceResult, ConnectionInfo, Value};
use ace_driver::dialect::{Dialect, SqliteDialect};
use ace_driver::meta::*;
use ace_driver::query::{CancelToken, QueryOptions};
use ace_driver::result::{QueryResult, ResultColumn, StreamingQueryResult};
use ace_driver::{
    require_one_affected_row, transaction_ended, BatchError, BatchWriter, BoundStatement,
    Connection,
};
use async_trait::async_trait;
use futures::stream;
use rusqlite::types::{Value as SqliteValue, ValueRef};
use rusqlite::Connection as RuConnection;
use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;
use tokio::sync::oneshot;
use uuid::Uuid;

pub struct SqliteConnection {
    id: Uuid,
    info: ConnectionInfo,
    conn: Arc<Mutex<RuConnection>>,
    dialect: Arc<dyn Dialect>,
}

impl SqliteConnection {
    pub async fn connect(info: &ConnectionInfo) -> AceResult<Self> {
        let path = info.database.as_deref().unwrap_or(":memory:");
        let path = path.to_string();
        let conn = tokio::task::spawn_blocking(move || RuConnection::open(path))
            .await
            .map_err(|e| AceError::Connection(e.to_string()))?
            .map_err(|e| AceError::Connection(e.to_string()))?;
        Ok(Self {
            id: Uuid::new_v4(),
            info: info.clone(),
            conn: Arc::new(Mutex::new(conn)),
            dialect: Arc::new(SqliteDialect),
        })
    }

    async fn with_conn<T, F>(&self, op: F) -> AceResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&RuConnection) -> AceResult<T> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|e| AceError::Connection(e.to_string()))?;
            op(&guard)
        })
        .await
        .map_err(|e| AceError::Query(e.to_string()))?
    }
}

fn sqlite_params(values: &[Value]) -> AceResult<Vec<SqliteValue>> {
    values
        .iter()
        .map(|value| match value {
            Value::Null => Ok(SqliteValue::Null),
            Value::Bool(flag) => Ok(SqliteValue::Integer(i64::from(*flag))),
            Value::String(text) => Ok(SqliteValue::Text(text.clone())),
            Value::Bytes(bytes) => Ok(SqliteValue::Blob(bytes.clone())),
            Value::I64(number) => Ok(SqliteValue::Integer(*number)),
            Value::U64(number) => i64::try_from(*number)
                .map(SqliteValue::Integer)
                .map_err(|_| AceError::msg("Integer parameter is out of SQLite range")),
            Value::F64(number) if number.is_finite() => Ok(SqliteValue::Real(*number)),
            Value::Date(date) => Ok(SqliteValue::Text(date.format("%Y-%m-%d").to_string())),
            Value::Time(time) => Ok(SqliteValue::Text(time.format("%H:%M:%S%.f").to_string())),
            Value::DateTime(dt) => Ok(SqliteValue::Text(
                dt.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
            )),
            Value::Json(json) => Ok(SqliteValue::Text(json.to_string())),
            _ => Err(AceError::msg("Unsupported SQLite parameter")),
        })
        .collect()
}

enum WriterCommand {
    Apply(
        Vec<BoundStatement>,
        CancelToken,
        oneshot::Sender<Result<(), BatchError>>,
    ),
    Checkpoint(oneshot::Sender<AceResult<()>>),
    Finish(bool, oneshot::Sender<AceResult<()>>),
}

/// A blocking thread holds the connection lock for the transaction; dropping the writer closes the channel and the lock is released after rollback.
struct SqliteBatchWriter {
    commands: Option<mpsc::Sender<WriterCommand>>,
}

impl SqliteBatchWriter {
    async fn finish(&mut self, commit: bool) -> AceResult<()> {
        let Some(commands) = self.commands.take() else {
            return Ok(());
        };
        let (reply, response) = oneshot::channel();
        commands
            .send(WriterCommand::Finish(commit, reply))
            .map_err(|_| transaction_ended())?;
        response.await.map_err(|_| transaction_ended())?
    }
}

#[async_trait]
impl BatchWriter for SqliteBatchWriter {
    async fn apply(
        &mut self,
        statements: &[BoundStatement],
        cancel: CancelToken,
    ) -> Result<(), BatchError> {
        let commands = self.commands.as_ref().ok_or_else(BatchError::ended)?;
        let (reply, response) = oneshot::channel();
        commands
            .send(WriterCommand::Apply(statements.to_vec(), cancel, reply))
            .map_err(|_| BatchError::ended())?;
        let result = response.await.map_err(|_| BatchError::ended())?;
        if result.is_err() {
            self.commands = None;
        }
        result
    }

    async fn checkpoint(&mut self) -> Result<(), BatchError> {
        let commands = self.commands.as_ref().ok_or_else(BatchError::ended)?;
        let (reply, response) = oneshot::channel();
        commands
            .send(WriterCommand::Checkpoint(reply))
            .map_err(|_| BatchError::ended())?;
        let result = response.await.map_err(|_| BatchError::ended())?;
        if result.is_err() {
            self.commands = None;
        }
        result.map_err(BatchError::unknown)
    }

    async fn commit(mut self: Box<Self>) -> Result<(), BatchError> {
        if self.commands.is_none() {
            return Err(BatchError::ended());
        }
        self.finish(true).await.map_err(BatchError::unknown)
    }

    async fn rollback(mut self: Box<Self>) -> AceResult<()> {
        self.finish(false).await
    }
}

fn run_sqlite_writer(conn: &RuConnection, commands: mpsc::Receiver<WriterCommand>) {
    for command in commands {
        match command {
            WriterCommand::Apply(statements, cancel, reply) => {
                let result = apply_sqlite_statements(conn, &statements, &cancel);
                let failed = result.is_err();
                // Keep the original error if rollback fails, and mark the outcome unknown.
                let _ = reply.send(result.map_err(|(statement_index, error)| BatchError {
                    statement_index,
                    error,
                    outcome_unknown: conn.execute_batch("ROLLBACK").is_err(),
                }));
                if failed {
                    return;
                }
            }
            WriterCommand::Checkpoint(reply) => {
                let result = conn
                    .execute_batch("COMMIT; BEGIN IMMEDIATE")
                    .map_err(|error| sqlite_query_error(error, &CancelToken::new()));
                let failed = result.is_err();
                if failed {
                    let _ = conn.execute_batch("ROLLBACK");
                }
                let _ = reply.send(result);
                if failed {
                    return;
                }
            }
            WriterCommand::Finish(commit, reply) => {
                let result = conn
                    .execute_batch(if commit { "COMMIT" } else { "ROLLBACK" })
                    .map_err(|error| sqlite_query_error(error, &CancelToken::new()));
                if result.is_err() {
                    let _ = conn.execute_batch("ROLLBACK");
                }
                let _ = reply.send(result);
                return;
            }
        }
    }
    let _ = conn.execute_batch("ROLLBACK");
}

fn apply_sqlite_statements(
    conn: &RuConnection,
    statements: &[BoundStatement],
    cancel: &CancelToken,
) -> Result<(), (Option<usize>, AceError)> {
    let progress = cancel.child();
    conn.progress_handler(1000, Some(move || progress.is_cancelled()));
    let result = (|| {
        for (index, statement) in statements.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err((None, AceError::Cancelled));
            }
            let affected = sqlite_params(&statement.params)
                .and_then(|params| {
                    conn.prepare_cached(&statement.sql)
                        .and_then(|mut prepared| {
                            prepared.execute(rusqlite::params_from_iter(params))
                        })
                        .map_err(|error| sqlite_query_error(error, cancel))
                })
                .map_err(|error| (Some(index), error))?;
            require_one_affected_row(affected as u64).map_err(|error| (Some(index), error))?;
        }
        Ok(())
    })();
    conn.progress_handler(0, None::<fn() -> bool>);
    result
}

fn execute_sqlite(
    conn: &RuConnection,
    sql: &str,
    params: &[SqliteValue],
    options: QueryOptions,
    cancel: &CancelToken,
) -> AceResult<QueryResult> {
    let started = Instant::now();
    let mut stmt = conn
        .prepare(sql)
        .map_err(|error| sqlite_query_error(error, cancel))?;
    let column_count = stmt.column_count();
    let columns: Vec<ResultColumn> = (0..column_count)
        .map(|i| ResultColumn {
            name: stmt.column_name(i).unwrap_or("?").to_string(),
            table: None,
            database: None,
            data_type: String::new(),
            nullable: true,
            primary_key: false,
            org_name: None,
        })
        .collect();

    if columns.is_empty() {
        let affected = stmt
            .execute(rusqlite::params_from_iter(params))
            .map_err(|error| sqlite_query_error(error, cancel))? as u64;
        return Ok(QueryResult {
            columns: Vec::new(),
            rows: Vec::new(),
            affected_rows: affected,
            last_insert_id: Some(conn.last_insert_rowid() as u64),
            warnings: 0,
            info: String::new(),
            duration_ms: started.elapsed().as_millis() as u64,
        });
    }

    let max = options.max_rows.unwrap_or(usize::MAX);
    let mut rows = Vec::new();
    let mut rows_iter = stmt
        .query(rusqlite::params_from_iter(params))
        .map_err(|error| sqlite_query_error(error, cancel))?;
    while rows.len() < max {
        if cancel.is_cancelled() {
            return Err(AceError::Cancelled);
        }
        let Some(row) = rows_iter
            .next()
            .map_err(|error| sqlite_query_error(error, cancel))?
        else {
            break;
        };
        let mut values = Vec::with_capacity(column_count);
        for i in 0..column_count {
            values.push(value_ref_to_ace(
                row.get_ref(i)
                    .map_err(|error| sqlite_query_error(error, cancel))?,
            ));
        }
        rows.push(values);
    }
    Ok(QueryResult {
        columns,
        rows,
        affected_rows: 0,
        last_insert_id: None,
        warnings: 0,
        info: String::new(),
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

fn sqlite_query_error(error: rusqlite::Error, cancel: &CancelToken) -> AceError {
    if cancel.is_cancelled()
        && error.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted)
    {
        AceError::Cancelled
    } else {
        AceError::Query(error.to_string())
    }
}

fn value_ref_to_ace(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::I64(i),
        ValueRef::Real(f) => Value::F64(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Bytes(b.to_vec()),
    }
}

fn query_sqlite_indexes(conn: &RuConnection, table: &str) -> AceResult<Vec<IndexMeta>> {
    let mut stmt = conn
        .prepare(&format!(
            "PRAGMA index_list(\"{}\")",
            table.replace('"', "\"\"")
        ))
        .map_err(|e| AceError::Query(e.to_string()))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3).unwrap_or_default(),
            ))
        })
        .map_err(|e| AceError::Query(e.to_string()))?;
    let mut list = Vec::new();
    for r in rows {
        list.push(r.map_err(|e| AceError::Query(e.to_string()))?);
    }
    let mut out = Vec::new();
    for (name, unique, origin) in list {
        let mut cols = Vec::new();
        if let Ok(mut cs) = conn.prepare(&format!(
            "PRAGMA index_info(\"{}\")",
            name.replace('"', "\"\"")
        )) {
            if let Ok(crows) = cs.query_map([], |r| r.get::<_, String>(2)) {
                for cr in crows.flatten() {
                    cols.push(IndexColumn {
                        name: cr,
                        sub_part: None,
                        descending: false,
                    });
                }
            }
        }
        out.push(IndexMeta {
            name,
            columns: cols,
            unique: unique != 0,
            primary: origin == "pk",
            index_type: "BTREE".into(),
            comment: None,
        });
    }
    Ok(out)
}

fn query_sqlite_foreign_keys(conn: &RuConnection, table: &str) -> AceResult<Vec<ForeignKeyMeta>> {
    let mut stmt = conn
        .prepare(&format!(
            "PRAGMA foreign_key_list(\"{}\")",
            table.replace('"', "\"\"")
        ))
        .map_err(|e| AceError::Query(e.to_string()))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })
        .map_err(|e| AceError::Query(e.to_string()))?;
    let mut out: Vec<ForeignKeyMeta> = Vec::new();
    for r in rows {
        let (id, ref_table, col, ref_col, on_update, on_delete) =
            r.map_err(|e| AceError::Query(e.to_string()))?;
        let name = format!("fk_{table}_{id}");
        if let Some(existing) = out.iter_mut().find(|f| f.name == name) {
            existing.columns.push(col);
            existing.ref_columns.push(ref_col);
        } else {
            out.push(ForeignKeyMeta {
                name,
                columns: vec![col],
                ref_database: Some("main".into()),
                ref_table,
                ref_columns: vec![ref_col],
                on_update,
                on_delete,
            });
        }
    }
    Ok(out)
}

#[async_trait]
impl Connection for SqliteConnection {
    fn id(&self) -> Uuid {
        self.id
    }
    fn info(&self) -> &ConnectionInfo {
        &self.info
    }
    fn dialect(&self) -> Arc<dyn Dialect> {
        self.dialect.clone()
    }

    async fn ping(&self) -> AceResult<()> {
        self.with_conn(|conn| {
            conn.execute_batch("SELECT 1")
                .map_err(|e| AceError::Connection(e.to_string()))
        })
        .await
    }

    async fn close(&self) -> AceResult<()> {
        Ok(())
    }

    async fn server_info(&self) -> AceResult<ServerInfo> {
        let current_database = self.info.database.clone();
        self.with_conn(move |conn| {
            let version: String = conn
                .query_row("SELECT sqlite_version()", [], |r| r.get(0))
                .map_err(|e| AceError::Query(e.to_string()))?;
            Ok(ServerInfo {
                version,
                version_comment: String::new(),
                host: String::new(),
                port: 0,
                current_user: String::new(),
                current_database,
                charset: "UTF-8".into(),
                engine_name: "SQLite".into(),
            })
        })
        .await
    }

    async fn list_databases(&self) -> AceResult<Vec<String>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("PRAGMA database_list")
                .map_err(|e| AceError::Query(e.to_string()))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .map_err(|e| AceError::Query(e.to_string()))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| AceError::Query(e.to_string()))?);
            }
            Ok(out)
        })
        .await
    }

    async fn use_database(&self, _name: &str) -> AceResult<()> {
        Ok(())
    }

    async fn current_database(&self) -> AceResult<Option<String>> {
        Ok(Some("main".into()))
    }

    async fn list_objects(&self, _database: &str) -> AceResult<Vec<DatabaseObject>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT name, type FROM sqlite_master WHERE type IN ('table','view') \
                     AND name NOT LIKE 'sqlite_%' ORDER BY name",
                )
                .map_err(|e| AceError::Query(e.to_string()))?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(|e| AceError::Query(e.to_string()))?;
            let mut out = Vec::new();
            for r in rows {
                let (name, kind) = r.map_err(|e| AceError::Query(e.to_string()))?;
                out.push(DatabaseObject {
                    name,
                    kind: if kind == "view" {
                        ObjectKind::View
                    } else {
                        ObjectKind::Table
                    },
                    engine: Some("SQLite".into()),
                    rows_estimate: None,
                    data_length: None,
                    comment: None,
                    pinned: false,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn table_meta(&self, database: &str, table: &str) -> AceResult<TableMeta> {
        let database = database.to_owned();
        let table = table.to_owned();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "PRAGMA table_info(\"{}\")",
                    table.replace('"', "\"\"")
                ))
                .map_err(|e| AceError::Query(e.to_string()))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                })
                .map_err(|e| AceError::Query(e.to_string()))?;
            let mut columns = Vec::new();
            for (i, r) in rows.enumerate() {
                let (name, dtype, notnull, default, pk) =
                    r.map_err(|e| AceError::Query(e.to_string()))?;
                columns.push(ColumnMeta {
                    name,
                    data_type: dtype.clone(),
                    full_type: dtype,
                    nullable: notnull == 0,
                    primary_key: pk != 0,
                    auto_increment: false,
                    default,
                    extra: None,
                    comment: None,
                    charset: None,
                    collation: None,
                    unsigned: false,
                    zerofill: false,
                    character_maximum_length: None,
                    numeric_precision: None,
                    numeric_scale: None,
                    ordinal_position: (i + 1) as u32,
                });
            }
            let create_sql: Option<String> = conn
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type IN ('table','view') AND name=?1",
                    [&table],
                    |r| r.get(0),
                )
                .ok();
            let indexes = query_sqlite_indexes(conn, &table).unwrap_or_default();
            let foreign_keys = query_sqlite_foreign_keys(conn, &table).unwrap_or_default();
            Ok(TableMeta {
                name: table,
                database,
                engine: Some("SQLite".into()),
                charset: Some("UTF-8".into()),
                collation: Some("BINARY".into()),
                comment: None,
                auto_increment: None,
                create_options: None,
                columns,
                indexes,
                foreign_keys,
                create_sql,
            })
        })
        .await
    }

    async fn list_indexes(&self, _database: &str, table: &str) -> AceResult<Vec<IndexMeta>> {
        let table = table.to_owned();
        self.with_conn(move |conn| query_sqlite_indexes(conn, &table))
            .await
    }
    async fn list_foreign_keys(
        &self,
        _database: &str,
        table: &str,
    ) -> AceResult<Vec<ForeignKeyMeta>> {
        let table = table.to_owned();
        self.with_conn(move |conn| query_sqlite_foreign_keys(conn, &table))
            .await
    }
    async fn list_triggers(&self, _database: &str, table: &str) -> AceResult<Vec<TriggerMeta>> {
        let table = table.to_owned();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare("SELECT name, sql FROM sqlite_master WHERE type='trigger' AND tbl_name=?1 ORDER BY name")
                .map_err(|e| AceError::Query(e.to_string()))?;
            let rows = stmt
                .query_map([&table], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .map_err(|e| AceError::Query(e.to_string()))?;
            let mut out = Vec::new();
            for r in rows {
                let (name, sql) = r.map_err(|e| AceError::Query(e.to_string()))?;
                let statement = sql.unwrap_or_default();
                let upper = statement.to_uppercase();
                let timing = if upper.contains("BEFORE") {
                    "BEFORE"
                } else if upper.contains("INSTEAD OF") {
                    "INSTEAD OF"
                } else {
                    "AFTER"
                };
                let event = if upper.contains("INSERT") {
                    "INSERT"
                } else if upper.contains("UPDATE") {
                    "UPDATE"
                } else if upper.contains("DELETE") {
                    "DELETE"
                } else {
                    ""
                };
                out.push(TriggerMeta {
                    name,
                    timing: timing.into(),
                    event: event.into(),
                    statement,
                    definer: None,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn execute(
        &self,
        sql: &str,
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        self.execute_bound(sql, &[], options, cancel).await
    }

    async fn execute_bound(
        &self,
        sql: &str,
        values: &[Value],
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        if cancel.is_cancelled() {
            return Err(AceError::Cancelled);
        }
        let params = sqlite_params(values)?;
        let conn = self.conn.clone();
        let sql = sql.to_owned();
        tokio::task::spawn_blocking(move || {
            let conn = conn
                .lock()
                .map_err(|error| AceError::Connection(error.to_string()))?;
            if cancel.is_cancelled() {
                return Err(AceError::Cancelled);
            }
            let progress = cancel.child();
            conn.progress_handler(1000, Some(move || progress.is_cancelled()));
            let result = execute_sqlite(&conn, &sql, &params, options, &cancel);
            conn.progress_handler(0, None::<fn() -> bool>);
            result
        })
        .await
        .map_err(|error| AceError::Query(error.to_string()))?
    }

    async fn begin_batch_writer(&self) -> AceResult<Box<dyn BatchWriter + '_>> {
        let (commands, receiver) = mpsc::channel();
        let (ready, started) = oneshot::channel();
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = match conn.lock() {
                Ok(conn) => conn,
                Err(error) => {
                    let _ = ready.send(Err(AceError::Connection(error.to_string())));
                    return;
                }
            };
            let begun = conn
                .execute_batch("BEGIN IMMEDIATE")
                .map_err(|error| sqlite_query_error(error, &CancelToken::new()));
            let begun_ok = begun.is_ok();
            let _ = ready.send(begun);
            // If the caller abandons the writer the sender is dropped and the worker rolls back as soon as it sees no more commands.
            if begun_ok {
                run_sqlite_writer(&conn, receiver);
            }
        });
        started.await.map_err(|_| transaction_ended())??;
        Ok(Box::new(SqliteBatchWriter {
            commands: Some(commands),
        }))
    }

    async fn stream_query(
        &self,
        sql: &str,
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<StreamingQueryResult> {
        let result = self.execute(sql, options, cancel).await?;
        Ok(StreamingQueryResult {
            columns: result.columns.clone(),
            stream: Box::pin(stream::iter(result.rows.into_iter().map(Ok))),
            affected_rows: result.affected_rows,
        })
    }

    async fn process_list(&self) -> AceResult<Vec<ProcessInfo>> {
        Ok(Vec::new())
    }
    async fn kill_query(&self, _process_id: u64) -> AceResult<()> {
        Err(AceError::NotSupported("SQLite has no process list".into()))
    }
    async fn kill_connection(&self, _process_id: u64) -> AceResult<()> {
        Err(AceError::NotSupported("SQLite has no process list".into()))
    }
    async fn server_variables(&self) -> AceResult<HashMap<String, String>> {
        Ok(HashMap::new())
    }
    async fn list_users(&self) -> AceResult<Vec<UserPrivilege>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod query_tests {
    use super::*;

    #[tokio::test]
    async fn interrupts_running_query_and_reuses_connection() {
        let connection = SqliteConnection::connect(&ConnectionInfo::default())
            .await
            .unwrap();
        let token = CancelToken::new();
        let stop = async {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            token.cancel();
        };
        let query = connection.execute(
            "WITH RECURSIVE seq(i) AS (VALUES (1) UNION ALL SELECT i + 1 FROM seq WHERE i < 1000000000) SELECT sum(i) FROM seq",
            QueryOptions::default(),
            token.child(),
        );
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::join!(query, stop)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(AceError::Cancelled)));

        let result = connection
            .execute(
                "SELECT 1 UNION ALL SELECT 2",
                QueryOptions {
                    max_rows: Some(1),
                    ..Default::default()
                },
                CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.rows, vec![vec![Value::I64(1)]]);
    }

    #[test]
    fn sqlite_params_supports_bool_temporal_and_json() {
        let date = chrono::NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        let time = chrono::NaiveTime::from_hms_opt(9, 8, 7).unwrap();
        let params = sqlite_params(&[
            Value::Bool(true),
            Value::Date(date),
            Value::Time(time),
            Value::DateTime(date.and_time(time)),
            Value::Json(serde_json::json!({"a": 1})),
        ])
        .unwrap();
        assert_eq!(params[0], SqliteValue::Integer(1));
        assert_eq!(params[1], SqliteValue::Text("2026-12-16".into()));
        assert_eq!(params[2], SqliteValue::Text("09:08:07".into()));
        assert_eq!(params[3], SqliteValue::Text("2026-12-16 09:08:07".into()));
        assert_eq!(params[4], SqliteValue::Text("{\"a\":1}".into()));
    }
}
