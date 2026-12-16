use crate::convert::{column_meta, row_to_values};
use crate::meta_queries;
use ace_core::{AceError, AceResult, ConnectionInfo, Value};
use ace_driver::dialect::{Dialect, MysqlDialect};
use ace_driver::meta::*;
use ace_driver::query::{CancelToken, QueryOptions};
use ace_driver::result::{QueryResult, ResultColumn, StreamingQueryResult};
use ace_driver::{require_one_affected_row, BatchError, BatchWriter, BoundStatement, Connection};
use async_trait::async_trait;
use futures::stream;
use mysql_async::prelude::*;
use mysql_async::{Conn, Opts, OptsBuilder, Params, Pool, Row};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;
use uuid::Uuid;

pub struct MysqlConnection {
    id: Uuid,
    info: ConnectionInfo,
    pool: Pool,
    dialect: Arc<dyn Dialect>,
    session: Mutex<Option<Conn>>,
    /// Last successfully selected schema. Applied to overflow pool
    /// checkouts because `USE` only sticks on the connection that ran it.
    current_database: std::sync::Mutex<Option<String>>,
    /// CONNECTION_ID of the conn currently inside `execute` (0 = idle).
    /// Lets a sibling pool connection `KILL QUERY` the busy session.
    active_thread_id: std::sync::atomic::AtomicU64,
}

impl MysqlConnection {
    pub async fn connect(info: &ConnectionInfo) -> AceResult<Self> {
        let opts = build_opts(info)?;
        let pool = Pool::new(opts);
        let mut conn = pool
            .get_conn()
            .await
            .map_err(|e| AceError::Connection(e.to_string()))?;

        let current_database = info.database.clone().filter(|s| !s.trim().is_empty());
        let this = Self {
            id: Uuid::new_v4(),
            info: info.clone(),
            pool,
            dialect: Arc::new(MysqlDialect),
            session: Mutex::new(None),
            current_database: std::sync::Mutex::new(current_database),
            active_thread_id: std::sync::atomic::AtomicU64::new(0),
        };
        this.apply_session_settings(&mut conn).await?;
        *this.session.lock().await = Some(conn);
        Ok(this)
    }

    fn remembered_database(&self) -> Option<String> {
        self.current_database
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .filter(|s| !s.trim().is_empty())
    }

    fn remember_database(&self, name: &str) {
        *self
            .current_database
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(name.to_string());
    }

    async fn apply_session_settings(&self, conn: &mut Conn) -> AceResult<()> {
        if let Some(tz) = self.info.timezone.mysql_set_value() {
            let _ = conn
                .query_drop(format!("SET time_zone = '{}'", tz.replace('\'', "''")))
                .await;
        }
        if let Some(db) = checkout_database_to_apply(self.remembered_database().as_deref(), false) {
            conn.query_drop(MysqlDialect.use_database_sql(&db))
                .await
                .map_err(|e| AceError::Connection(e.to_string()))?;
        }
        Ok(())
    }

    async fn take_conn(&self) -> AceResult<Conn> {
        {
            let mut guard = self.session.lock().await;
            if let Some(conn) = guard.take() {
                return Ok(conn);
            }
        }
        // Session is busy (e.g. a previous query still running). A raw pool
        // connection does not inherit a later UI `USE`, which surfaces as
        // MySQL 1046 / "No database selected".
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| AceError::Connection(e.to_string()))?;
        self.apply_session_settings(&mut conn).await?;
        Ok(conn)
    }

    async fn put_conn(&self, conn: Conn) {
        let mut guard = self.session.lock().await;
        if restore_session(&mut *guard, conn).is_some() {
            // Overflow checkout: drop it back to the pool rather than evicting
            // the primary session, which may already have a newer `USE`.
        }
    }
}

fn build_opts(info: &ConnectionInfo) -> AceResult<Opts> {
    let mut builder = OptsBuilder::default()
        .user(Some(info.user.clone()))
        .pass(info.password.clone())
        .db_name(info.database.clone());

    match info.method {
        ace_core::ConnectionMethod::Socket => {
            let socket = info
                .socket_path
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "/tmp/mysql.sock".into());
            builder = builder.socket(Some(socket)).prefer_socket(true);
        }
        _ => {
            builder = builder
                .ip_or_hostname(info.host.clone())
                .tcp_port(info.port)
                .prefer_socket(false);
        }
    }

    if info.use_compression {
        // Still negotiate the compressed protocol so the server compresses responses; client sends at level 0 (uncompressed).
        // mysql_common (through 0.38.2) truncates packets when compress() grows the payload,
        // then the server returns 1157 and the client hangs forever (short multi-byte text / binary params). Restore fast() after the upstream fix.
        builder = builder.compression(mysql_async::Compression::none());
    }

    if info.ssl.enabled {
        let mut ssl = mysql_async::SslOpts::default();
        if let Some(ca) = info
            .ssl
            .ca_cert_path
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            let expanded = expand_tilde(ca);
            ssl = ssl.with_root_certs(vec![std::path::PathBuf::from(expanded).into()]);
        }
        if !info.ssl.verify_server_cert {
            ssl = ssl
                .with_danger_accept_invalid_certs(true)
                .with_danger_skip_domain_validation(true);
        }
        builder = builder.ssl_opts(Some(ssl));
    }

    Ok(Opts::from(builder))
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::Path::new(&home).join(rest).display().to_string();
        }
    }
    path.to_string()
}

/// `USE` is only required for a freshly checked-out pool connection.
/// Re-applying it to the existing session would undo an in-script `USE`.
fn checkout_database_to_apply(current: Option<&str>, has_session: bool) -> Option<String> {
    if has_session {
        return None;
    }
    current
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// Keep the first restored session connection. Returns the overflow value so
/// the caller can drop it back to the pool.
fn restore_session<T>(slot: &mut Option<T>, conn: T) -> Option<T> {
    if slot.is_some() {
        Some(conn)
    } else {
        *slot = Some(conn);
        None
    }
}

async fn collect_rows<P: Protocol>(
    mut query: mysql_async::QueryResult<'_, '_, P>,
    max_rows: Option<usize>,
) -> mysql_async::Result<(Vec<ResultColumn>, Vec<ace_driver::Row>)> {
    let columns = query.columns_ref().iter().map(column_meta).collect();
    let mut rows = Vec::new();
    while max_rows.is_none_or(|limit| rows.len() < limit) {
        let Some(row) = query.next().await? else {
            break;
        };
        rows.push(row_to_values(row));
    }
    query.drop_result().await?;
    Ok((columns, rows))
}

async fn cancellable_mysql<T>(
    work: impl std::future::Future<Output = mysql_async::Result<T>>,
    cancel: &CancelToken,
    opts: Opts,
    connection_id: u32,
) -> AceResult<T> {
    if cancel.is_cancelled() {
        return Err(AceError::Cancelled);
    }
    tokio::pin!(work);
    let result = tokio::select! {
        biased;
        result = &mut work => result,
        () = cancel.cancelled() => {
            let sibling = tokio::select! {
                biased;
                result = &mut work => return result.map_err(mysql_query_error),
                sibling = Conn::new(opts) => sibling,
            };
            if let Ok(mut sibling) = sibling {
                // Wait for both sides to finish before returning the connection, so later queries are not interrupted;
                // prefer the original query outcome so a completed write is not reported as Cancelled.
                let (result, _) = tokio::join!(
                    &mut work,
                    sibling.query_drop(format!("KILL QUERY {connection_id}")),
                );
                let _ = sibling.disconnect().await;
                result
            } else {
                work.await
            }
        }
    };
    match result {
        Err(mysql_async::Error::Server(error)) if error.code == 1317 && cancel.is_cancelled() => {
            Err(AceError::Cancelled)
        }
        other => other.map_err(mysql_query_error),
    }
}

impl MysqlConnection {
    async fn execute_prepared(
        &self,
        sql: &str,
        params: &[Value],
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        if cancel.is_cancelled() {
            return Err(AceError::Cancelled);
        }
        let params = mysql_params(params)?;
        let started = Instant::now();
        let mut conn = self.take_conn().await?;
        let opts = conn.opts().clone();
        let connection_id = conn.id();
        self.active_thread_id.store(
            u64::from(connection_id),
            std::sync::atomic::Ordering::SeqCst,
        );
        let result = async {
            let statement =
                cancellable_mysql(conn.prep(sql), &cancel, opts.clone(), connection_id).await?;
            let (columns, rows) = cancellable_mysql(
                async {
                    collect_rows(conn.exec_iter(&statement, params).await?, options.max_rows).await
                },
                &cancel,
                opts,
                connection_id,
            )
            .await?;
            Ok(mysql_result(&conn, columns, rows, started))
        }
        .await;
        self.active_thread_id
            .store(0, std::sync::atomic::Ordering::SeqCst);
        self.put_conn(conn).await;
        result
    }
}

#[async_trait]
impl Connection for MysqlConnection {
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
        let mut conn = self.take_conn().await?;
        let result = conn
            .ping()
            .await
            .map_err(|e| AceError::Connection(e.to_string()));
        self.put_conn(conn).await;
        result
    }

    async fn close(&self) -> AceResult<()> {
        let mut guard = self.session.lock().await;
        if let Some(conn) = guard.take() {
            drop(conn);
        }
        let _ = self.pool.clone().disconnect().await;
        Ok(())
    }

    async fn server_info(&self) -> AceResult<ServerInfo> {
        let mut conn = self.take_conn().await?;
        let result =
            meta_queries::fetch_server_info(&mut conn, &self.info.host, self.info.port).await;
        self.put_conn(conn).await;
        result
    }

    async fn list_databases(&self) -> AceResult<Vec<String>> {
        let mut conn = self.take_conn().await?;
        let result = meta_queries::list_databases(&mut conn).await;
        self.put_conn(conn).await;
        result
    }

    async fn use_database(&self, name: &str) -> AceResult<()> {
        let sql = MysqlDialect.use_database_sql(name);
        let mut conn = self.take_conn().await?;
        let result = conn
            .query_drop(&sql)
            .await
            .map_err(|e| AceError::Query(e.to_string()));
        self.put_conn(conn).await;
        if result.is_ok() {
            self.remember_database(name);
        }
        result
    }

    async fn current_database(&self) -> AceResult<Option<String>> {
        let mut conn = self.take_conn().await?;
        let result = async {
            let row: Option<Row> = conn
                .query_first("SELECT DATABASE()")
                .await
                .map_err(|e| AceError::Query(e.to_string()))?;
            Ok(row.and_then(|r| {
                let v = row_to_values(r);
                match v.first() {
                    Some(ace_core::Value::Null) | None => None,
                    Some(val) => Some(val.to_string()),
                }
            }))
        }
        .await;
        self.put_conn(conn).await;
        result
    }

    async fn list_objects(&self, database: &str) -> AceResult<Vec<DatabaseObject>> {
        let mut conn = self.take_conn().await?;
        let result = meta_queries::list_objects(&mut conn, database).await;
        self.put_conn(conn).await;
        result
    }

    async fn table_meta(&self, database: &str, table: &str) -> AceResult<TableMeta> {
        let mut conn = self.take_conn().await?;
        let result = meta_queries::table_meta(&mut conn, database, table).await;
        self.put_conn(conn).await;
        result
    }

    async fn list_indexes(&self, database: &str, table: &str) -> AceResult<Vec<IndexMeta>> {
        let mut conn = self.take_conn().await?;
        let result = meta_queries::list_indexes(&mut conn, database, table).await;
        self.put_conn(conn).await;
        result
    }

    async fn list_foreign_keys(
        &self,
        database: &str,
        table: &str,
    ) -> AceResult<Vec<ForeignKeyMeta>> {
        let mut conn = self.take_conn().await?;
        let result = meta_queries::list_foreign_keys(&mut conn, database, table).await;
        self.put_conn(conn).await;
        result
    }

    async fn list_triggers(&self, database: &str, table: &str) -> AceResult<Vec<TriggerMeta>> {
        let mut conn = self.take_conn().await?;
        let result = meta_queries::list_triggers(&mut conn, database, table).await;
        self.put_conn(conn).await;
        result
    }

    async fn execute(
        &self,
        sql: &str,
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        if cancel.is_cancelled() {
            return Err(AceError::Cancelled);
        }
        let started = Instant::now();
        let mut conn = self.take_conn().await?;
        let opts = conn.opts().clone();
        let connection_id = conn.id();
        self.active_thread_id.store(
            u64::from(connection_id),
            std::sync::atomic::Ordering::SeqCst,
        );
        let result = cancellable_mysql(
            async { collect_rows(conn.query_iter(sql).await?, options.max_rows).await },
            &cancel,
            opts,
            connection_id,
        )
        .await
        .map(|(columns, rows)| mysql_result(&conn, columns, rows, started));

        self.active_thread_id
            .store(0, std::sync::atomic::Ordering::SeqCst);
        self.put_conn(conn).await;
        result
    }

    async fn execute_bound(
        &self,
        sql: &str,
        params: &[Value],
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        if params.is_empty() {
            return self.execute(sql, options, cancel).await;
        }
        self.execute_prepared(sql, params, options, cancel).await
    }

    async fn execute_single(
        &self,
        sql: &str,
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        self.execute_prepared(sql, &[], options, cancel).await
    }
    async fn begin_batch_writer(&self) -> AceResult<Box<dyn BatchWriter + '_>> {
        let mut conn = self.take_conn().await?;
        // Drop the connection on failure: pool reset ends any leftover transaction.
        conn.query_drop("START TRANSACTION")
            .await
            .map_err(mysql_query_error)?;
        let grants = conn.query("SHOW GRANTS").await.map_err(mysql_query_error)?;
        Ok(Box::new(MysqlBatchWriter {
            owner: self,
            conn: Some(conn),
            grants,
            checked: BTreeSet::new(),
            checked_events: BTreeSet::new(),
        }))
    }

    async fn stream_query(
        &self,
        sql: &str,
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<StreamingQueryResult> {
        let result = self.execute(sql, options, cancel).await?;
        let columns = result.columns.clone();
        let affected = result.affected_rows;
        let rows = result.rows;
        let stream = stream::iter(rows.into_iter().map(Ok));
        Ok(StreamingQueryResult {
            columns,
            stream: Box::pin(stream),
            affected_rows: affected,
        })
    }

    async fn process_list(&self) -> AceResult<Vec<ProcessInfo>> {
        let mut conn = self.take_conn().await?;
        let result = meta_queries::process_list(&mut conn).await;
        self.put_conn(conn).await;
        result
    }

    async fn kill_query(&self, process_id: u64) -> AceResult<()> {
        // Use a separate pool connection so we can kill while the session is busy.
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| AceError::Connection(e.to_string()))?;
        conn.query_drop(format!("KILL QUERY {process_id}"))
            .await
            .map_err(|e| AceError::Query(e.to_string()))
    }

    async fn kill_connection(&self, process_id: u64) -> AceResult<()> {
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| AceError::Connection(e.to_string()))?;
        conn.query_drop(format!("KILL CONNECTION {process_id}"))
            .await
            .map_err(|e| AceError::Query(e.to_string()))
    }

    async fn server_variables(&self) -> AceResult<HashMap<String, String>> {
        let mut conn = self.take_conn().await?;
        let result = meta_queries::server_variables(&mut conn).await;
        self.put_conn(conn).await;
        result
    }

    async fn list_users(&self) -> AceResult<Vec<UserPrivilege>> {
        let mut conn = self.take_conn().await?;
        let result = async {
            let rows: Vec<Row> = conn
                .query("SELECT User, Host FROM mysql.user ORDER BY User, Host")
                .await
                .map_err(|e| AceError::Query(e.to_string()))?;
            Ok(rows
                .into_iter()
                .map(|r| {
                    let v = row_to_values(r);
                    UserPrivilege {
                        user: v.first().map(|x| x.to_string()).unwrap_or_default(),
                        host: v.get(1).map(|x| x.to_string()).unwrap_or_default(),
                        global_privileges: Vec::new(),
                        database_privileges: Vec::new(),
                        max_questions: None,
                        max_updates: None,
                        max_connections: None,
                        max_user_connections: None,
                    }
                })
                .collect())
        }
        .await;
        self.put_conn(conn).await;
        result
    }

    async fn thread_id(&self) -> AceResult<Option<u64>> {
        let active = self
            .active_thread_id
            .load(std::sync::atomic::Ordering::SeqCst);
        if active != 0 {
            return Ok(Some(active));
        }
        let conn = self.take_conn().await?;
        let id = u64::from(conn.id());
        self.put_conn(conn).await;
        Ok(Some(id))
    }
}

fn mysql_result(
    conn: &Conn,
    columns: Vec<ResultColumn>,
    rows: Vec<ace_driver::Row>,
    started: Instant,
) -> QueryResult {
    QueryResult {
        columns,
        rows,
        affected_rows: conn.affected_rows(),
        last_insert_id: conn.last_insert_id().filter(|id| *id > 0),
        warnings: conn.get_warnings() as u64,
        info: conn.info().into_owned(),
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

fn mysql_query_error(error: mysql_async::Error) -> AceError {
    AceError::Query(error.to_string())
}

fn mysql_params(values: &[Value]) -> AceResult<Params> {
    use chrono::{Datelike, Timelike};
    use mysql_async::Value as Native;

    let values = values
        .iter()
        .map(|value| {
            Ok(match value {
                Value::Null => Native::NULL,
                Value::Bool(value) => Native::Int(i64::from(*value)),
                Value::I64(value) => Native::Int(*value),
                Value::U64(value) => Native::UInt(*value),
                Value::F64(value) if value.is_finite() => Native::Double(*value),
                Value::String(value) => Native::Bytes(value.as_bytes().to_vec()),
                Value::Bytes(value) => Native::Bytes(value.clone()),
                Value::Json(value) => Native::Bytes(value.to_string().into_bytes()),
                Value::Date(date) => Native::Date(
                    u16::try_from(date.year())
                        .map_err(|_| AceError::Query("Date year is out of range".into()))?,
                    date.month() as u8,
                    date.day() as u8,
                    0,
                    0,
                    0,
                    0,
                ),
                Value::DateTime(date) => Native::Date(
                    u16::try_from(date.year())
                        .map_err(|_| AceError::Query("Date year is out of range".into()))?,
                    date.month() as u8,
                    date.day() as u8,
                    date.hour() as u8,
                    date.minute() as u8,
                    date.second() as u8,
                    date.nanosecond() / 1_000,
                ),
                Value::Time(time) => Native::Time(
                    false,
                    0,
                    time.hour() as u8,
                    time.minute() as u8,
                    time.second() as u8,
                    time.nanosecond() / 1_000,
                ),
                _ => return Err(AceError::Query("Unsupported MySQL bind value".into())),
            })
        })
        .collect::<AceResult<_>>()?;
    Ok(Params::Positional(values))
}

/// A write transaction owns one connection and returns it to the session slot when finished.
/// Dropping an unfinished writer returns the connection to the pool; the pool resets on return (COM_RESET_CONNECTION,
/// older servers fall back to COM_CHANGE_USER), which rolls the transaction back.
struct MysqlBatchWriter<'a> {
    owner: &'a MysqlConnection,
    conn: Option<Conn>,
    grants: Vec<String>,
    checked: BTreeSet<(String, String)>,
    checked_events: BTreeSet<(String, String, String)>,
}

impl MysqlBatchWriter<'_> {
    fn conn(&mut self) -> Result<&mut Conn, BatchError> {
        self.conn.as_mut().ok_or_else(BatchError::ended)
    }

    /// Finish the transaction and return the connection; on failure disconnect and treat the outcome as unknown.
    async fn finish(&mut self, sql: &str) -> Result<(), AceError> {
        let Some(mut conn) = self.conn.take() else {
            return Ok(());
        };
        match conn.query_drop(sql).await {
            Ok(()) => {
                self.owner.put_conn(conn).await;
                Ok(())
            }
            Err(error) => {
                let _ = conn.disconnect().await;
                Err(mysql_query_error(error))
            }
        }
    }

    async fn apply_statements(
        &mut self,
        statements: &[BoundStatement],
        cancel: &CancelToken,
    ) -> Result<(), (Option<usize>, AceError)> {
        let Self {
            conn,
            grants,
            checked,
            checked_events,
            ..
        } = self;
        let conn = conn
            .as_mut()
            .ok_or_else(|| (None, ace_driver::transaction_ended()))?;
        for (index, statement) in statements.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err((None, AceError::Cancelled));
            }
            let table = (statement.namespace.clone(), statement.table.clone());
            if !checked.contains(&table) {
                check_mysql_sync_table(conn, statement, grants)
                    .await
                    .map_err(|error| (None, error))?;
                checked.insert(table.clone());
            }
            let event = statement.sql.split_ascii_whitespace().next().unwrap_or("");
            let event_key = (table.0, table.1, event.to_owned());
            if !checked_events.contains(&event_key) {
                check_mysql_sync_event(conn, statement, event)
                    .await
                    .map_err(|error| (None, error))?;
                checked_events.insert(event_key);
            }
            let params = mysql_params(&statement.params).map_err(|error| (Some(index), error))?;
            conn.exec_drop(&statement.sql, params)
                .await
                .map_err(|error| (Some(index), mysql_query_error(error)))?;
            require_one_affected_row(conn.affected_rows()).map_err(|error| (Some(index), error))?;
        }
        if cancel.is_cancelled() {
            return Err((None, AceError::Cancelled));
        }
        Ok(())
    }
}

#[async_trait]
impl BatchWriter for MysqlBatchWriter<'_> {
    async fn apply(
        &mut self,
        statements: &[BoundStatement],
        cancel: CancelToken,
    ) -> Result<(), BatchError> {
        self.conn()?;
        let Err((statement_index, error)) = self.apply_statements(statements, &cancel).await else {
            return Ok(());
        };
        // Keep the original error if rollback fails, and mark the outcome unknown.
        let outcome_unknown = self.finish("ROLLBACK").await.is_err();
        Err(BatchError {
            statement_index,
            error,
            outcome_unknown,
        })
    }

    async fn checkpoint(&mut self) -> Result<(), BatchError> {
        let result = self.conn()?.query_drop("COMMIT AND CHAIN").await;
        if let Err(error) = result {
            if let Some(conn) = self.conn.take() {
                let _ = conn.disconnect().await;
            }
            return Err(BatchError::unknown(mysql_query_error(error)));
        }
        Ok(())
    }

    async fn commit(mut self: Box<Self>) -> Result<(), BatchError> {
        self.conn()?;
        self.finish("COMMIT").await.map_err(BatchError::unknown)
    }

    async fn rollback(mut self: Box<Self>) -> AceResult<()> {
        self.finish("ROLLBACK").await
    }
}

async fn check_mysql_sync_table(
    conn: &mut Conn,
    statement: &BoundStatement,
    grants: &[String],
) -> AceResult<()> {
    let can_inspect = match can_inspect_triggers(grants, &statement.namespace, &statement.table) {
        TriggerGrant::Granted => true,
        TriggerGrant::Revoked => false,
        TriggerGrant::Unknown => {
            has_trigger_privilege_in_schema(conn, &statement.namespace, &statement.table).await?
        }
    };
    if !can_inspect {
        return Err(AceError::NotSupported(format!(
            "Cannot verify target triggers for {}.{} with the current privileges",
            statement.namespace, statement.table
        )));
    }
    let qualified = MysqlDialect.qualified_name(Some(&statement.namespace), &statement.table);
    conn.query_drop(format!("SELECT 1 FROM {qualified} LIMIT 0"))
        .await
        .map_err(mysql_query_error)?;
    let engine: Option<String> = conn.exec_first(
        "SELECT ENGINE FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
        (&statement.namespace, &statement.table),
    ).await.map_err(mysql_query_error)?;
    if !engine.is_some_and(|engine| engine.eq_ignore_ascii_case("InnoDB")) {
        return Err(AceError::NotSupported(format!(
            "Target table {qualified} is not InnoDB"
        )));
    }
    Ok(())
}

async fn check_mysql_sync_event(
    conn: &mut Conn,
    statement: &BoundStatement,
    event: &str,
) -> AceResult<()> {
    let trigger: Option<String> = conn.exec_first(
        "SELECT TRIGGER_NAME FROM information_schema.TRIGGERS WHERE EVENT_OBJECT_SCHEMA = ? AND EVENT_OBJECT_TABLE = ? AND EVENT_MANIPULATION = ? LIMIT 1",
        (&statement.namespace, &statement.table, event),
    ).await.map_err(mysql_query_error)?;
    if trigger.is_some() {
        return Err(AceError::NotSupported(
            "Target operation would fire a trigger".into(),
        ));
    }
    Ok(())
}

async fn has_trigger_privilege_in_schema(
    conn: &mut Conn,
    namespace: &str,
    table: &str,
) -> AceResult<bool> {
    let found: Option<i64> = conn
        .exec_first(
            "SELECT 1 FROM information_schema.USER_PRIVILEGES \
             WHERE PRIVILEGE_TYPE = 'TRIGGER' \
             UNION ALL \
             SELECT 1 FROM information_schema.SCHEMA_PRIVILEGES \
             WHERE PRIVILEGE_TYPE = 'TRIGGER' AND ? LIKE TABLE_SCHEMA ESCAPE '\\\\' \
             UNION ALL \
             SELECT 1 FROM information_schema.TABLE_PRIVILEGES \
             WHERE PRIVILEGE_TYPE = 'TRIGGER' AND TABLE_SCHEMA = ? AND TABLE_NAME = ? \
             LIMIT 1",
            (namespace, namespace, table),
        )
        .await
        .map_err(mysql_query_error)?;
    Ok(found.is_some())
}

fn parse_mysql_ident_token(input: &str) -> Option<(String, &str)> {
    if let Some(rest) = input.strip_prefix('*') {
        return Some(("*".to_owned(), rest));
    }
    if let Some(rest) = input.strip_prefix('`') {
        let mut out = String::new();
        let mut chars = rest.char_indices().peekable();
        while let Some((idx, ch)) = chars.next() {
            if ch == '`' {
                if let Some(&(_, '`')) = chars.peek() {
                    chars.next();
                    out.push('`');
                } else {
                    return Some((out, &rest[idx + 1..]));
                }
            } else {
                out.push(ch);
            }
        }
        return None;
    }
    let end = input
        .find(|c: char| c == '.' || c.is_whitespace())
        .unwrap_or(input.len());
    if end == 0 {
        return None;
    }
    Some((input[..end].to_owned(), &input[end..]))
}

/// Match a MySQL `SHOW GRANTS` schema pattern (supports `\_` / `\%` escapes and LIKE wildcards).
fn mysql_schema_pattern_matches(pattern: &str, namespace: &str) -> bool {
    enum Token {
        Literal(char),
        AnyOne,
        AnyMany,
    }
    let mut tokens = Vec::new();
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(escaped) = chars.next() {
                    tokens.push(Token::Literal(escaped));
                } else {
                    tokens.push(Token::Literal('\\'));
                }
            }
            '_' => tokens.push(Token::AnyOne),
            '%' => tokens.push(Token::AnyMany),
            other => tokens.push(Token::Literal(other)),
        }
    }
    let target: Vec<char> = namespace.chars().collect();
    let mut dp = vec![false; target.len() + 1];
    dp[0] = true;
    for token in tokens {
        let mut next = vec![false; target.len() + 1];
        match token {
            Token::AnyMany => {
                let mut seen = false;
                for i in 0..=target.len() {
                    seen |= dp[i];
                    next[i] = seen;
                }
            }
            Token::AnyOne => {
                next[1..=target.len()].copy_from_slice(&dp[..target.len()]);
            }
            Token::Literal(expected) => {
                for i in 0..target.len() {
                    if dp[i] && target[i] == expected {
                        next[i + 1] = true;
                    }
                }
            }
        }
        dp = next;
    }
    dp[target.len()]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TriggerGrant {
    Granted,
    Revoked,
    Unknown,
}

fn can_inspect_triggers(grants: &[String], namespace: &str, table: &str) -> TriggerGrant {
    let mut granted = false;
    let mut global_revoked = false;
    for grant in grants {
        let Some((privileges, scope)) = grant.split_once(" ON ") else {
            continue;
        };
        let Some((verb, privileges)) = privileges.split_once(' ') else {
            continue;
        };
        if !privileges
            .split(", ")
            .any(|value| matches!(value, "TRIGGER" | "ALL PRIVILEGES" | "SUPER"))
        {
            continue;
        }
        let Some((grant_schema, rest)) = parse_mysql_ident_token(scope.trim_start()) else {
            continue;
        };
        let Some(rest) = rest.strip_prefix('.') else {
            continue;
        };
        let Some((grant_table, tail)) = parse_mysql_ident_token(rest) else {
            continue;
        };
        if !tail.is_empty() && !tail.starts_with(' ') {
            continue;
        }
        let matches_global = grant_schema == "*" && grant_table == "*";
        let matches_schema = grant_table == "*"
            && grant_schema != "*"
            && (grant_schema == namespace || mysql_schema_pattern_matches(&grant_schema, namespace));
        let matches_table = grant_schema == namespace && grant_table == table;
        if matches_schema || matches_table {
            if verb == "REVOKE" {
                return TriggerGrant::Revoked;
            }
            if verb == "GRANT" {
                granted = true;
            }
        } else if matches_global {
            if verb == "REVOKE" {
                granted = false;
                global_revoked = true;
            } else if verb == "GRANT" {
                granted = true;
                global_revoked = false;
            }
        }
    }
    if granted {
        TriggerGrant::Granted
    } else if global_revoked {
        TriggerGrant::Revoked
    } else {
        TriggerGrant::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn use_database_sql_quotes_identifiers() {
        assert_eq!(MysqlDialect.use_database_sql("cr-0908"), "USE `cr-0908`");
        assert_eq!(MysqlDialect.use_database_sql("a`b"), "USE `a``b`");
    }

    #[test]
    fn pool_checkout_applies_remembered_database() {
        assert_eq!(
            checkout_database_to_apply(Some("cr-0908"), false).as_deref(),
            Some("cr-0908")
        );
        assert_eq!(
            checkout_database_to_apply(Some("  cr-0908  "), false).as_deref(),
            Some("cr-0908")
        );
        assert_eq!(checkout_database_to_apply(Some(""), false), None);
        assert_eq!(checkout_database_to_apply(Some("   "), false), None);
        assert_eq!(checkout_database_to_apply(None, false), None);
    }

    #[test]
    fn existing_session_does_not_reapply_use() {
        // A script may have run `USE otherdb` on the session connection.
        // Re-selecting the UI database on every take would undo that.
        assert_eq!(checkout_database_to_apply(Some("cr-0908"), true), None);
    }

    #[test]
    fn restore_session_does_not_evict_primary() {
        let mut slot = None;
        assert!(restore_session(&mut slot, 1).is_none());
        assert_eq!(slot, Some(1));
        assert_eq!(restore_session(&mut slot, 2), Some(2));
        assert_eq!(slot, Some(1));
    }

    #[test]
    fn can_inspect_triggers_handles_escaped_underscores_and_scopes() {
        let escaped_schema = vec![
            "GRANT TRIGGER ON `my\\_app\\_db`.* TO `sync`@`%`".to_owned(),
        ];
        assert_eq!(
            can_inspect_triggers(&escaped_schema, "my_app_db", "orders"),
            TriggerGrant::Granted
        );
        assert_eq!(
            can_inspect_triggers(&escaped_schema, "myXappXdb", "orders"),
            TriggerGrant::Unknown
        );

        let wildcard_schema = vec![
            "GRANT ALL PRIVILEGES ON `tenant_%`.* TO `sync`@`%`".to_owned(),
        ];
        assert_eq!(
            can_inspect_triggers(&wildcard_schema, "tenant_42", "orders"),
            TriggerGrant::Granted
        );
        assert_eq!(
            can_inspect_triggers(&wildcard_schema, "other_42", "orders"),
            TriggerGrant::Unknown
        );

        let revoked_table = vec![
            "GRANT ALL PRIVILEGES ON *.* TO `sync`@`%`".to_owned(),
            "REVOKE TRIGGER ON `app_db`.`orders` FROM `sync`@`%`".to_owned(),
        ];
        assert_eq!(
            can_inspect_triggers(&revoked_table, "app_db", "orders"),
            TriggerGrant::Revoked
        );
        assert_eq!(
            can_inspect_triggers(&revoked_table, "app_db", "users"),
            TriggerGrant::Granted
        );

        let revoked_global = vec![
            "GRANT ALL PRIVILEGES ON *.* TO `sync`@`%`".to_owned(),
            "REVOKE TRIGGER ON *.* FROM `sync`@`%`".to_owned(),
        ];
        assert_eq!(
            can_inspect_triggers(&revoked_global, "app_db", "orders"),
            TriggerGrant::Revoked
        );

        let revoked_global_then_schema_granted = vec![
            "GRANT ALL PRIVILEGES ON *.* TO `sync`@`%`".to_owned(),
            "REVOKE TRIGGER ON *.* FROM `sync`@`%`".to_owned(),
            "GRANT TRIGGER ON `app_db`.* TO `sync`@`%`".to_owned(),
        ];
        assert_eq!(
            can_inspect_triggers(&revoked_global_then_schema_granted, "app_db", "orders"),
            TriggerGrant::Granted
        );
        assert_eq!(
            can_inspect_triggers(&revoked_global_then_schema_granted, "other_db", "orders"),
            TriggerGrant::Revoked
        );
    }
}
