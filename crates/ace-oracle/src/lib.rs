mod catalog;
mod query;

use ace_core::{validate_connection, AceError, AceResult, ConnectionInfo, EngineKind, Value};
use ace_driver::{
    require_one_affected_row, BatchError, BatchWriter, BoundStatement, CancelToken, Connection,
    DatabaseObject, Dialect, Driver, ForeignKeyMeta, IndexMeta, OracleDialect, ProcessInfo,
    QueryOptions, QueryResult, ServerInfo, StreamingQueryResult, TableMeta, TriggerMeta,
    UserPrivilege,
};
use async_trait::async_trait;
use futures::stream;
use oracledb::{Config, Connection as NativeConnection};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, OwnedMutexGuard};
use uuid::Uuid;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

pub fn driver() -> Arc<dyn Driver> {
    Arc::new(OracleDriver)
}

struct OracleDriver;

#[async_trait]
impl Driver for OracleDriver {
    fn name(&self) -> &str {
        "Oracle"
    }

    fn engines(&self) -> &[EngineKind] {
        &[EngineKind::Oracle]
    }

    async fn connect(&self, info: &ConnectionInfo) -> AceResult<Arc<dyn Connection>> {
        let mut info = info.clone();
        info.sanitize_inputs();
        validate_connection(&info).map_err(AceError::Connection)?;

        let config = Config::default()
            .set_credentials(&info.user, info.password.as_deref().unwrap_or_default())
            .set_transport_connect_timeout(Some(CONNECT_TIMEOUT))
            .set_connect_string(&connect_descriptor(&info)?)
            .map_err(connection_error)?;
        let session = tokio::task::spawn_blocking(move || {
            let mut session = Session {
                config,
                native: None,
                schema: None,
                closed: false,
            };
            session.connection()?;
            Ok::<_, AceError>(session)
        })
        .await
        .map_err(task_error)??;

        Ok(Arc::new(OracleConnection {
            info: info.without_secrets(),
            session: Arc::new(Mutex::new(session)),
            dialect: Arc::new(OracleDialect),
        }))
    }
}

/// Native session. The driver may disconnect after a call timeout; on error, drop the session if it is gone,
/// and reconnect with the original settings while restoring CURRENT_SCHEMA on next use; the failed call is not retried.
struct Session {
    config: Config,
    native: Option<NativeConnection>,
    schema: Option<String>,
    closed: bool,
}

impl Session {
    fn connection(&mut self) -> AceResult<&NativeConnection> {
        if self.closed {
            return Err(closed());
        }
        if self.native.is_none() {
            let native = oracledb::connect(self.config.clone()).map_err(connection_error)?;
            native
                .set_call_timeout(Some(CALL_TIMEOUT))
                .map_err(connection_error)?;
            if let Some(schema) = &self.schema {
                native
                    .execute(&OracleDialect.use_database_sql(schema), &[])
                    .map_err(query_error)?;
            }
            self.native = Some(native);
        }
        self.native.as_ref().ok_or_else(closed)
    }

    fn run<T>(
        &mut self,
        operation: impl FnOnce(&NativeConnection) -> AceResult<T>,
    ) -> AceResult<T> {
        let result = operation(self.connection()?);
        if result.is_err() && self.native.as_ref().is_some_and(|c| c.ping().is_err()) {
            self.discard();
        }
        result
    }

    fn discard(&mut self) {
        if let Some(mut connection) = self.native.take() {
            let _ = connection.close();
        }
    }
}

fn closed() -> AceError {
    AceError::Connection("Oracle connection is closed".into())
}

fn connect_descriptor(info: &ConnectionInfo) -> AceResult<String> {
    let service = info
        .database
        .as_deref()
        .filter(|service| !service.is_empty())
        .ok_or_else(|| AceError::Connection("Oracle service name is required".into()))?;
    let host = info.host.trim_matches(['[', ']']);
    Ok(format!(
        "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST={host})(PORT={}))(CONNECT_DATA=(SERVICE_NAME={service})))",
        info.port
    ))
}

struct OracleConnection {
    info: ConnectionInfo,
    session: Arc<Mutex<Session>>,
    dialect: Arc<dyn Dialect>,
}

impl OracleConnection {
    async fn with_connection<T, F>(&self, operation: F) -> AceResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&NativeConnection) -> AceResult<T> + Send + 'static,
    {
        let mut session = self.session.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || session.run(operation))
            .await
            .map_err(task_error)?
    }
}

#[async_trait]
impl Connection for OracleConnection {
    fn id(&self) -> Uuid {
        self.info.id
    }

    fn info(&self) -> &ConnectionInfo {
        &self.info
    }

    fn dialect(&self) -> Arc<dyn Dialect> {
        self.dialect.clone()
    }

    async fn ping(&self) -> AceResult<()> {
        self.with_connection(|connection| connection.ping().map_err(connection_error))
            .await
    }

    async fn close(&self) -> AceResult<()> {
        let mut session = self.session.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || {
            session.closed = true;
            match session.native.take() {
                Some(mut connection) => connection.close().map_err(connection_error),
                None => Ok(()),
            }
        })
        .await
        .map_err(task_error)?
    }

    async fn server_info(&self) -> AceResult<ServerInfo> {
        let host = self.info.host.clone();
        let port = self.info.port;
        self.with_connection(move |connection| {
            let identity = catalog::session_identity(connection)?;
            Ok(ServerInfo {
                version: connection.version().map_err(connection_error)?.to_string(),
                host,
                port,
                engine_name: "Oracle".into(),
                current_user: identity.user,
                current_database: Some(identity.schema),
                version_comment: String::new(),
                charset: String::new(),
            })
        })
        .await
    }

    async fn list_databases(&self) -> AceResult<Vec<String>> {
        self.with_connection(catalog::schemas).await
    }

    async fn use_database(&self, name: &str) -> AceResult<()> {
        let name = name.to_owned();
        let mut session = self.session.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || {
            let sql = OracleDialect.use_database_sql(&name);
            // Remember the target schema first: if the session is already gone, reconnect straight into it instead of restoring a stale schema.
            let previous = session.schema.replace(name);
            let result =
                session.run(|connection| connection.execute(&sql, &[]).map_err(query_error));
            if result.is_err() {
                session.schema = previous;
            }
            result.map(drop)
        })
        .await
        .map_err(task_error)?
    }

    async fn current_database(&self) -> AceResult<Option<String>> {
        self.with_connection(|connection| Ok(Some(catalog::session_identity(connection)?.schema)))
            .await
    }

    async fn list_objects(&self, schema: &str) -> AceResult<Vec<DatabaseObject>> {
        let schema = schema.to_owned();
        self.with_connection(move |connection| catalog::objects(connection, &schema))
            .await
    }

    async fn table_meta(&self, schema: &str, table: &str) -> AceResult<TableMeta> {
        let schema = schema.to_owned();
        let table = table.to_owned();
        self.with_connection(move |connection| catalog::table(connection, &schema, &table))
            .await
    }

    async fn list_indexes(&self, schema: &str, table: &str) -> AceResult<Vec<IndexMeta>> {
        let schema = schema.to_owned();
        let table = table.to_owned();
        self.with_connection(move |connection| catalog::indexes(connection, &schema, &table))
            .await
    }

    async fn list_foreign_keys(&self, schema: &str, table: &str) -> AceResult<Vec<ForeignKeyMeta>> {
        let schema = schema.to_owned();
        let table = table.to_owned();
        self.with_connection(move |connection| catalog::foreign_keys(connection, &schema, &table))
            .await
    }

    async fn list_triggers(&self, schema: &str, table: &str) -> AceResult<Vec<TriggerMeta>> {
        let schema = schema.to_owned();
        let table = table.to_owned();
        self.with_connection(move |connection| catalog::triggers(connection, &schema, &table))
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
        params: &[Value],
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        query::check_cancelled(&cancel)?;
        let sql = sql.to_owned();
        let params = params.to_vec();
        self.with_connection(move |connection| {
            query::check_cancelled(&cancel)?;
            let run =
                || query::execute_bound(connection, &sql, &params, options.max_rows, true, &cancel);
            let Some(timeout_secs) = options.timeout_secs else {
                return run();
            };
            let previous_timeout = connection.call_timeout().map_err(connection_error)?;
            connection
                .set_call_timeout(Some(Duration::from_secs(timeout_secs)))
                .map_err(connection_error)?;
            let result = run();
            let restore = connection
                .set_call_timeout(previous_timeout)
                .map_err(connection_error);
            result.and_then(|result| restore.map(|()| result))
        })
        .await
    }

    async fn begin_batch_writer(&self) -> AceResult<Box<dyn BatchWriter + '_>> {
        let mut guard = self.session.clone().lock_owned().await;
        let guard = tokio::task::spawn_blocking(move || {
            guard.connection()?;
            Ok::<_, AceError>(guard)
        })
        .await
        .map_err(task_error)??;
        Ok(Box::new(OracleBatchWriter {
            transaction: Some(Transaction(Some(guard))),
            locked: BTreeSet::new(),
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
            columns: result.columns,
            stream: Box::pin(stream::iter(result.rows.into_iter().map(Ok))),
            affected_rows: result.affected_rows,
        })
    }

    async fn process_list(&self) -> AceResult<Vec<ProcessInfo>> {
        Err(unsupported("process list"))
    }

    async fn kill_query(&self, _process_id: u64) -> AceResult<()> {
        Err(unsupported("query termination"))
    }

    async fn kill_connection(&self, _process_id: u64) -> AceResult<()> {
        Err(unsupported("session termination"))
    }

    async fn server_variables(&self) -> AceResult<HashMap<String, String>> {
        Err(unsupported("server variables"))
    }

    async fn list_users(&self) -> AceResult<Vec<UserPrivilege>> {
        Err(unsupported("user administration"))
    }
}

type ConnectionGuard = OwnedMutexGuard<Session>;

/// Owns the connection for the transaction; if dropped unfinished, the lock moves with rollback onto a blocking thread and is released after rollback.
struct OracleBatchWriter {
    transaction: Option<Transaction>,
    locked: BTreeSet<(String, String)>,
}

/// An unfinished transaction. Dropped only on a blocking thread, which rolls back so panics or abandoned waiters leave no uncommitted writes.
struct Transaction(Option<ConnectionGuard>);

impl Transaction {
    fn connection(&self) -> Option<&NativeConnection> {
        self.0.as_ref()?.native.as_ref()
    }

    fn finish(mut self, commit: bool) -> AceResult<()> {
        match self.0.take() {
            Some(mut guard) => finish_oracle(&mut guard, commit),
            None => Ok(()),
        }
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        if let Some(mut guard) = self.0.take() {
            let _ = finish_oracle(&mut guard, false);
        }
    }
}

/// Finish the transaction; on failure drop the session (outcome unknown) and reconnect on next use.
fn finish_oracle(guard: &mut ConnectionGuard, commit: bool) -> AceResult<()> {
    let connection = guard.native.as_ref().ok_or_else(closed)?;
    let result = if commit {
        connection.commit()
    } else {
        connection.rollback()
    };
    result.map_err(|error| {
        guard.discard();
        query_error(error)
    })
}

async fn finish_blocking(transaction: Transaction, commit: bool) -> AceResult<()> {
    tokio::task::spawn_blocking(move || transaction.finish(commit))
        .await
        .map_err(task_error)?
}

#[async_trait]
impl BatchWriter for OracleBatchWriter {
    async fn apply(
        &mut self,
        statements: &[BoundStatement],
        cancel: CancelToken,
    ) -> Result<(), BatchError> {
        let transaction = self.transaction.take().ok_or_else(BatchError::ended)?;
        let mut locked = std::mem::take(&mut self.locked);
        let statements = statements.to_vec();
        let (transaction, locked, result) = tokio::task::spawn_blocking(move || {
            // Never reconnect mid-transaction: if the session is gone, fail instead of continuing writes on a new session.
            let result = match transaction.connection() {
                Some(connection) => {
                    apply_oracle_statements(connection, &statements, &mut locked, &cancel)
                }
                None => Err((None, closed())),
            };
            match result {
                Ok(()) => (Some(transaction), locked, Ok(())),
                // Keep the original error if rollback fails, and mark the outcome unknown.
                Err((statement_index, error)) => {
                    let outcome_unknown = transaction.finish(false).is_err();
                    let error = BatchError {
                        statement_index,
                        error,
                        outcome_unknown,
                    };
                    (None, locked, Err(error))
                }
            }
        })
        .await
        .map_err(|error| BatchError::unknown(task_error(error)))?;
        self.transaction = transaction;
        self.locked = locked;
        result
    }

    /// Oracle starts a transaction with the next DML; table locks release on commit and are reacquired for the next batch.
    async fn checkpoint(&mut self) -> Result<(), BatchError> {
        let mut transaction = self.transaction.take().ok_or_else(BatchError::ended)?;
        let (transaction, result) = tokio::task::spawn_blocking(move || {
            let result = match transaction.0.as_mut() {
                Some(guard) => finish_oracle(guard, true),
                None => Err(closed()),
            };
            (result.is_ok().then_some(transaction), result)
        })
        .await
        .map_err(|error| BatchError::unknown(task_error(error)))?;
        self.transaction = transaction;
        self.locked.clear();
        result.map_err(BatchError::unknown)
    }

    async fn commit(mut self: Box<Self>) -> Result<(), BatchError> {
        let transaction = self.transaction.take().ok_or_else(BatchError::ended)?;
        finish_blocking(transaction, true)
            .await
            .map_err(BatchError::unknown)
    }

    async fn rollback(mut self: Box<Self>) -> AceResult<()> {
        match self.transaction.take() {
            Some(transaction) => finish_blocking(transaction, false).await,
            None => Ok(()),
        }
    }
}

impl Drop for OracleBatchWriter {
    fn drop(&mut self) {
        if let Some(transaction) = self.transaction.take() {
            match tokio::runtime::Handle::try_current() {
                Ok(runtime) => drop(runtime.spawn_blocking(move || drop(transaction))),
                Err(_) => drop(transaction),
            }
        }
    }
}

/// Take a NOWAIT exclusive row lock before the first write to each table; locks release when the transaction ends.
fn apply_oracle_statements(
    connection: &NativeConnection,
    statements: &[BoundStatement],
    locked: &mut BTreeSet<(String, String)>,
    cancel: &CancelToken,
) -> Result<(), (Option<usize>, AceError)> {
    statements
        .iter()
        .enumerate()
        .try_for_each(|(index, statement)| {
            query::check_cancelled(cancel)
                .and_then(|()| {
                    let table = (statement.namespace.clone(), statement.table.clone());
                    if !locked.contains(&table) {
                        let qualified = OracleDialect
                            .qualified_name(Some(&statement.namespace), &statement.table);
                        connection
                            .execute(
                                &format!("LOCK TABLE {qualified} IN ROW EXCLUSIVE MODE NOWAIT"),
                                &[],
                            )
                            .map_err(query_error)?;
                        locked.insert(table);
                    }
                    Ok(())
                })
                .map_err(|error| (None, error))?;
            query::execute_bound(
                connection,
                &statement.sql,
                &statement.params,
                None,
                false,
                cancel,
            )
            .and_then(|result| require_one_affected_row(result.affected_rows))
            .map_err(|error| (Some(index), error))
        })?;
    query::check_cancelled(cancel).map_err(|error| (None, error))
}

fn unsupported(feature: &str) -> AceError {
    AceError::NotSupported(format!("Oracle {feature}"))
}

fn query_error(error: oracledb::Error) -> AceError {
    AceError::Query(error.to_string())
}

fn connection_error(error: oracledb::Error) -> AceError {
    AceError::Connection(error.to_string())
}

fn task_error(error: tokio::task::JoinError) -> AceError {
    AceError::Connection(format!("Oracle worker failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_preserves_ipv6_and_full_service_name() {
        let info = ConnectionInfo {
            engine: EngineKind::Oracle,
            host: "[2001:db8::1]".into(),
            port: 1521,
            user: "scott".into(),
            database: Some("sales-prod$east.example".into()),
            ..Default::default()
        };
        validate_connection(&info).unwrap();
        let config = Config::default()
            .set_connect_string(&connect_descriptor(&info).unwrap())
            .unwrap();
        let descriptor = config.get_connect_descriptor();
        assert!(descriptor.contains("(HOST=[2001:db8::1])"));
        assert!(descriptor.contains("(SERVICE_NAME=sales-prod$east.example)"));
    }
}
