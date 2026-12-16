use ace_core::{AceError, AceResult, ConnectionInfo, EngineKind, Value};
use ace_driver::dialect::{Dialect, PostgresDialect};
use ace_driver::meta::*;
use ace_driver::query::{CancelToken, QueryOptions};
use ace_driver::result::{QueryResult, ResultColumn, StreamingQueryResult};
use ace_driver::{require_one_affected_row, BatchError, BatchWriter, BoundStatement, Connection};
use async_trait::async_trait;
use futures::{stream, TryStreamExt};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio_postgres::{types::ToSql, Client, Config, NoTls, Statement};
use uuid::Uuid;

use crate::decode::{cell_text, process_info_from_row, read_cell, row_values};
use crate::queries::{
    LIST_OBJECTS_SQL, LIST_ROUTINES_SQL, LIST_SCHEMAS_SQL, PROCESS_LIST_SQL, SEARCH_OBJECTS_SQL,
    SEARCH_ROUTINES_SQL, TABLE_COLUMNS_SQL, TABLE_KEY_CONSTRAINTS_SQL,
};

fn map_pg_error(context: &'static str, e: tokio_postgres::Error) -> AceError {
    if let Some(db) = e.as_db_error() {
        let mut msg = db.message().to_string();
        if let Some(detail) = db.detail() {
            msg.push_str(" (");
            msg.push_str(detail);
            msg.push(')');
        }
        if let Some(hint) = db.hint() {
            msg.push_str(" hint: ");
            msg.push_str(hint);
        }
        AceError::query_with_context(context, msg)
    } else {
        AceError::query_with_context(context, e.to_string())
    }
}

async fn read_query(
    client: &Client,
    statement: &Statement,
    params: &[&(dyn ToSql + Sync)],
    max_rows: Option<usize>,
) -> Result<(Vec<ResultColumn>, Vec<ace_driver::Row>, u64), tokio_postgres::Error> {
    let columns: Vec<_> = statement
        .columns()
        .iter()
        .map(|column| ResultColumn {
            name: column.name().to_string(),
            table: None,
            database: None,
            data_type: format!("{:?}", column.type_()),
            nullable: true,
            primary_key: false,
            org_name: None,
        })
        .collect();
    let stream = client.query_raw(statement, params.iter().copied()).await?;
    tokio::pin!(stream);
    let mut rows = Vec::new();
    while let Some(row) = stream.try_next().await? {
        if max_rows.is_none_or(|limit| rows.len() < limit) {
            rows.push(row_values(&row));
        }
    }
    let affected = if columns.is_empty() {
        stream.rows_affected().unwrap_or_default()
    } else {
        0
    };
    Ok((columns, rows, affected))
}

async fn cancellable_pg<T>(
    interrupt: tokio_postgres::CancelToken,
    work: impl std::future::Future<Output = Result<T, tokio_postgres::Error>>,
    cancel: &CancelToken,
) -> AceResult<T> {
    if cancel.is_cancelled() {
        return Err(AceError::Cancelled);
    }
    tokio::pin!(work);
    let result = tokio::select! {
        biased;
        result = &mut work => result,
        () = cancel.cancelled() => {
            // Wait for both the work and the cancel request to finish before releasing the client lock.
            let (result, _) = tokio::join!(&mut work, interrupt.cancel_query(NoTls));
            result
        }
    };
    match result {
        Err(error)
            if cancel.is_cancelled()
                && error.code() == Some(&tokio_postgres::error::SqlState::QUERY_CANCELED) =>
        {
            Err(AceError::Cancelled)
        }
        other => other.map_err(|error| map_pg_error("Execute query", error)),
    }
}

/// Bind parameters as text; the SQL side CAST decides the target type.
fn text_params(values: &[Value]) -> AceResult<Vec<Option<String>>> {
    values
        .iter()
        .map(|value| {
            Ok(match value {
                Value::Null => None,
                Value::String(text) => Some(text.clone()),
                Value::Bool(value) => Some(value.to_string()),
                Value::I64(value) => Some(value.to_string()),
                Value::U64(value) => Some(value.to_string()),
                Value::F64(value) if value.is_finite() => Some(value.to_string()),
                Value::F64(_) => return Err(AceError::msg("Non-finite PostgreSQL parameter")),
                Value::Bytes(bytes) => {
                    Some(bytes.iter().fold("\\x".to_owned(), |mut text, byte| {
                        text.push_str(&format!("{byte:02x}"));
                        text
                    }))
                }
                Value::Date(date) => Some(date.format("%Y-%m-%d").to_string()),
                Value::Time(time) => Some(time.format("%H:%M:%S%.f").to_string()),
                Value::DateTime(value) => Some(value.format("%Y-%m-%d %H:%M:%S%.f").to_string()),
                Value::Json(json) => Some(json.to_string()),
            })
        })
        .collect()
}

fn param_refs(values: &[Option<String>]) -> Vec<&(dyn ToSql + Sync)> {
    values.iter().map(|value| value as _).collect()
}

pub struct PostgresConnection {
    id: Uuid,
    info: ConnectionInfo,
    client: Arc<Mutex<Client>>,
    dialect: Arc<dyn Dialect>,
    /// Cached `pg_backend_pid()` so self-cancel can target this session.
    backend_pid: u32,
    /// Protocol-level cancel handle that works without locking the busy client.
    pg_cancel: tokio_postgres::CancelToken,
}

impl PostgresConnection {
    pub async fn connect(info: &ConnectionInfo) -> AceResult<Self> {
        let db = info
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| info.engine.default_database().unwrap_or("postgres"));

        let mut config = Config::new();
        if !info.host.trim().is_empty() {
            config.host(info.host.trim());
        }
        config.port(info.port);
        if !info.user.is_empty() {
            config.user(&info.user);
        }
        if let Some(password) = info.password.as_deref() {
            config.password(password);
        }
        config.dbname(db);

        if let Some(options) = search_path_options(info) {
            config.options(&options);
        }

        let (client, connection) = config
            .connect(NoTls)
            .await
            .map_err(|e| AceError::Connection(e.to_string()))?;
        tokio::spawn(async move {
            if let Err(e) = connection.await {
                tracing::error!("postgres connection error: {e}");
            }
        });
        let pg_cancel = client.cancel_token();
        let backend_pid = client
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .ok()
            .and_then(|row| row.try_get::<_, i32>(0).ok())
            .map(|pid| pid as u32)
            .unwrap_or(0);
        Ok(Self {
            id: Uuid::new_v4(),
            info: info.clone(),
            client: Arc::new(Mutex::new(client)),
            dialect: Arc::new(PostgresDialect::new(info.engine)),
            backend_pid,
            pg_cancel,
        })
    }
}

/// Kingbase JDBC `currentSchema` maps to PostgreSQL `search_path`.
/// Default Kingbase path includes `sys_catalog` alongside `public`.
fn search_path_options(info: &ConnectionInfo) -> Option<String> {
    let raw = info
        .search_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            if info.engine == EngineKind::Kingbase {
                Some("public,sys_catalog".into())
            } else {
                None
            }
        })?;
    if !is_safe_search_path(&raw) {
        return None;
    }
    Some(format!("-c search_path={raw}"))
}

fn is_safe_search_path(value: &str) -> bool {
    !value.is_empty()
        && value.split(',').all(|part| {
            let ident = part.trim();
            !ident.is_empty()
                && ident
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        })
}

#[async_trait]
impl Connection for PostgresConnection {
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
        let client = self.client.lock().await;
        client
            .simple_query("SELECT 1")
            .await
            .map_err(|e| AceError::Connection(e.to_string()))?;
        Ok(())
    }

    async fn close(&self) -> AceResult<()> {
        Ok(())
    }

    async fn server_info(&self) -> AceResult<ServerInfo> {
        let client = self.client.lock().await;
        let row = client
            .query_one(
                "SELECT version()::text, current_user::text, current_database()::text",
                &[],
            )
            .await
            .map_err(|e| map_pg_error("server info", e))?;
        Ok(ServerInfo {
            version: row.get(0),
            version_comment: String::new(),
            host: self.info.host.clone(),
            port: self.info.port,
            current_user: row.get(1),
            current_database: row.get(2),
            charset: "UTF8".into(),
            engine_name: self.info.engine.display_name().into(),
        })
    }

    async fn list_databases(&self) -> AceResult<Vec<String>> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT datname::text FROM pg_database WHERE datistemplate = false ORDER BY 1",
                &[],
            )
            .await
            .map_err(|e| map_pg_error("list databases", e))?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    async fn use_database(&self, _name: &str) -> AceResult<()> {
        Err(AceError::NotSupported(
            "PostgreSQL requires a new connection to change database".into(),
        ))
    }

    async fn current_database(&self) -> AceResult<Option<String>> {
        let client = self.client.lock().await;
        let row = client
            .query_one("SELECT current_database()::text", &[])
            .await
            .map_err(|e| map_pg_error("current database", e))?;
        Ok(Some(row.get(0)))
    }

    async fn list_schemas(&self) -> AceResult<Vec<String>> {
        let client = self.client.lock().await;
        let rows = client
            .query(LIST_SCHEMAS_SQL, &[])
            .await
            .map_err(|e| map_pg_error("list schemas", e))?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    async fn list_objects(&self, schema: &str) -> AceResult<Vec<DatabaseObject>> {
        let client = self.client.lock().await;
        let rows = client
            .query(LIST_OBJECTS_SQL, &[&schema])
            .await
            .map_err(|e| map_pg_error("list objects", e))?;
        let mut objects: Vec<DatabaseObject> = rows
            .iter()
            .map(|r| {
                let name: String = r.get(0);
                let t: String = r.get(1);
                let kind = match t.as_str() {
                    "VIEW" => ObjectKind::View,
                    "MATERIALIZED VIEW" => ObjectKind::MaterializedView,
                    "FUNCTION" => ObjectKind::Function,
                    "PROCEDURE" => ObjectKind::Procedure,
                    _ => ObjectKind::Table,
                };
                DatabaseObject {
                    name,
                    kind,
                    engine: None,
                    rows_estimate: None,
                    data_length: None,
                    comment: None,
                    pinned: false,
                }
            })
            .collect();

        // Routines are optional: older catalogs without prokind should not
        // empty the table/view list.
        match client.query(LIST_ROUTINES_SQL, &[&schema]).await {
            Ok(routine_rows) => {
                let mut seen: std::collections::HashSet<(String, ObjectKind)> = objects
                    .iter()
                    .map(|o| (o.name.clone(), o.kind))
                    .collect();
                for r in routine_rows.iter() {
                    let name: String = r.get(0);
                    let t: String = r.get(1);
                    let kind = if t == "PROCEDURE" {
                        ObjectKind::Procedure
                    } else {
                        ObjectKind::Function
                    };
                    if seen.insert((name.clone(), kind)) {
                        objects.push(DatabaseObject {
                            name,
                            kind,
                            engine: None,
                            rows_estimate: None,
                            data_length: None,
                            comment: None,
                            pinned: false,
                        });
                    }
                }
                objects.sort_by(|a, b| a.name.cmp(&b.name));
            }
            Err(e) => {
                tracing::debug!(error = %e, schema, "list routines skipped");
            }
        }

        Ok(objects)
    }

    async fn search_objects(&self, query: &str) -> AceResult<Vec<(String, DatabaseObject)>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let escaped = trimmed
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        let client = self.client.lock().await;
        let rows = client
            .query(SEARCH_OBJECTS_SQL, &[&pattern])
            .await
            .map_err(|e| map_pg_error("search objects", e))?;
        let mut results: Vec<(String, DatabaseObject)> = Vec::with_capacity(rows.len());
        let mut seen: std::collections::HashSet<(String, String, ObjectKind)> =
            std::collections::HashSet::with_capacity(rows.len());
        for r in &rows {
            let schema: String = r.get(0);
            let name: String = r.get(1);
            let t: String = r.get(2);
            let kind = match t.as_str() {
                "VIEW" => ObjectKind::View,
                "MATERIALIZED VIEW" => ObjectKind::MaterializedView,
                _ => ObjectKind::Table,
            };
            if seen.insert((schema.clone(), name.clone(), kind)) {
                results.push((
                    schema,
                    DatabaseObject {
                        name,
                        kind,
                        engine: None,
                        rows_estimate: None,
                        data_length: None,
                        comment: None,
                        pinned: false,
                    },
                ));
            }
        }
        if let Ok(routine_rows) = client.query(SEARCH_ROUTINES_SQL, &[&pattern]).await {
            for r in &routine_rows {
                let schema: String = r.get(0);
                let name: String = r.get(1);
                let t: String = r.get(2);
                let kind = if t == "PROCEDURE" {
                    ObjectKind::Procedure
                } else {
                    ObjectKind::Function
                };
                if seen.insert((schema.clone(), name.clone(), kind)) {
                    results.push((
                        schema,
                        DatabaseObject {
                            name,
                            kind,
                            engine: None,
                            rows_estimate: None,
                            data_length: None,
                            comment: None,
                            pinned: false,
                        },
                    ));
                }
            }
        }
        Ok(results)
    }

    async fn table_meta(&self, schema: &str, table: &str) -> AceResult<TableMeta> {
        let client = self.client.lock().await;
        let rows = client
            .query(TABLE_COLUMNS_SQL, &[&schema, &table])
            .await
            .map_err(|e| map_pg_error("table columns", e))?;
        let mut columns: Vec<ColumnMeta> = rows
            .iter()
            .map(|r| {
                let data_type: String = r.get(1);
                let nullable: String = r.get(2);
                let default: Option<String> = r.get(3);
                let char_len: Option<i32> = r.get(5);
                let num_prec: Option<i32> = r.get(6);
                let num_scale: Option<i32> = r.get(7);
                let collation: Option<String> = r.get(8);
                let is_identity: String = r.get(9);
                let identity_generation: Option<String> = r.get(10);
                let dt_prec: Option<i32> = r.get(11);
                let udt_name: String = r.get(12);
                let lower = data_type.to_ascii_lowercase();
                let udt_lower = udt_name.to_ascii_lowercase();
                let typmod = if matches!(
                    lower.as_str(),
                    "character varying"
                        | "character"
                        | "char"
                        | "varchar"
                        | "varcharbyte"
                        | "bpcharbyte"
                        | "bit"
                        | "bit varying"
                ) || matches!(udt_lower.as_str(), "varcharbyte" | "bpcharbyte")
                {
                    char_len.map(|n| n.to_string())
                } else if matches!(lower.as_str(), "numeric" | "decimal") {
                    match (num_prec, num_scale) {
                        (Some(p), Some(s)) => Some(format!("{p},{s}")),
                        (Some(p), None) => Some(p.to_string()),
                        _ => None,
                    }
                } else if matches!(
                    lower.as_str(),
                    "timestamp"
                        | "timestamp without time zone"
                        | "timestamp with time zone"
                        | "time"
                        | "time without time zone"
                        | "time with time zone"
                        | "datetime"
                        | "interval"
                ) {
                    dt_prec.filter(|n| *n > 0).map(|n| n.to_string())
                } else {
                    None
                };
                let base = if lower == "user-defined" && !udt_name.is_empty() {
                    udt_name
                } else {
                    data_type.clone()
                };
                let full_type = match typmod {
                    Some(m) => format!("{base}({m})"),
                    None => base,
                };
                let auto_increment = is_identity.eq_ignore_ascii_case("YES")
                    || default
                        .as_deref()
                        .is_some_and(|d| d.to_ascii_lowercase().starts_with("nextval("));
                let extra = if is_identity.eq_ignore_ascii_case("YES") {
                    Some(format!(
                        "identity {}",
                        identity_generation
                            .unwrap_or_else(|| "BY DEFAULT".into())
                            .to_ascii_lowercase()
                    ))
                } else {
                    None
                };
                ColumnMeta {
                    name: r.get(0),
                    data_type,
                    full_type,
                    nullable: nullable.eq_ignore_ascii_case("YES"),
                    primary_key: false,
                    auto_increment,
                    default,
                    extra,
                    comment: None,
                    charset: None,
                    collation,
                    unsigned: false,
                    zerofill: false,
                    character_maximum_length: char_len.map(|n| n as u64),
                    numeric_precision: num_prec.map(|n| n as u32),
                    numeric_scale: num_scale.map(|n| n as u32),
                    ordinal_position: {
                        let n: i32 = r.get(4);
                        n as u32
                    },
                }
            })
            .collect();

        let key_rows = client
            .query(TABLE_KEY_CONSTRAINTS_SQL, &[&schema, &table])
            .await
            .map_err(|e| map_pg_error("key constraints", e))?;

        let mut indexes: Vec<IndexMeta> = Vec::new();
        for row in &key_rows {
            let name: String = row.get(0);
            let kind: String = row.get(1);
            let column: String = row.get(2);
            let is_primary = kind.eq_ignore_ascii_case("PRIMARY KEY");
            if is_primary {
                if let Some(col) = columns.iter_mut().find(|c| c.name == column) {
                    col.primary_key = true;
                }
            }
            match indexes.iter_mut().find(|idx| idx.name == name) {
                Some(idx) => idx.columns.push(IndexColumn {
                    name: column,
                    sub_part: None,
                    descending: false,
                }),
                None => indexes.push(IndexMeta {
                    name,
                    columns: vec![IndexColumn {
                        name: column,
                        sub_part: None,
                        descending: false,
                    }],
                    unique: true,
                    primary: is_primary,
                    index_type: if is_primary {
                        "PRIMARY".into()
                    } else {
                        "UNIQUE".into()
                    },
                    comment: None,
                }),
            }
        }

        Ok(TableMeta {
            name: table.to_string(),
            database: schema.to_string(),
            engine: None,
            charset: None,
            collation: None,
            comment: None,
            auto_increment: None,
            create_options: None,
            columns,
            indexes,
            foreign_keys: Vec::new(),
            create_sql: None,
        })
    }

    async fn list_indexes(&self, _database: &str, _table: &str) -> AceResult<Vec<IndexMeta>> {
        Ok(Vec::new())
    }
    async fn list_foreign_keys(
        &self,
        _database: &str,
        _table: &str,
    ) -> AceResult<Vec<ForeignKeyMeta>> {
        Ok(Vec::new())
    }
    async fn list_triggers(&self, _database: &str, _table: &str) -> AceResult<Vec<TriggerMeta>> {
        Ok(Vec::new())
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
        let text = text_params(values)?;
        let params = param_refs(&text);
        let started = Instant::now();
        let client = tokio::select! {
            client = self.client.lock() => client,
            () = cancel.cancelled() => return Err(AceError::Cancelled),
        };
        let statement = cancellable_pg(client.cancel_token(), client.prepare(sql), &cancel).await?;
        let (columns, rows, affected_rows) = cancellable_pg(
            client.cancel_token(),
            read_query(&client, &statement, &params, options.max_rows),
            &cancel,
        )
        .await?;
        Ok(QueryResult {
            columns,
            rows,
            affected_rows,
            last_insert_id: None,
            warnings: 0,
            info: String::new(),
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }

    async fn begin_batch_writer(&self) -> AceResult<Box<dyn BatchWriter + '_>> {
        let client = self.client.clone().lock_owned().await;
        client
            .batch_execute("BEGIN")
            .await
            .map_err(|error| map_pg_error("Begin transaction", error))?;
        Ok(Box::new(PostgresBatchWriter {
            client: Some(client),
            prepared: HashMap::new(),
        }))
    }

    async fn execute_ddl_transaction(&self, statements: &[String]) -> AceResult<()> {
        let mut client = self.client.lock().await;
        let transaction = client
            .transaction()
            .await
            .map_err(|error| map_pg_error("Begin DDL transaction", error))?;
        for sql in statements {
            if let Err(error) = transaction.execute(sql.as_str(), &[]).await {
                let _ = transaction.rollback().await;
                return Err(map_pg_error("Execute DDL", error));
            }
        }
        transaction
            .commit()
            .await
            .map_err(|error| map_pg_error("Commit DDL transaction", error))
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
        let client = self.client.lock().await;
        let rows = client
            .query(PROCESS_LIST_SQL, &[])
            .await
            .map_err(|e| map_pg_error("process list", e))?;
        Ok(rows.iter().map(process_info_from_row).collect())
    }

    async fn kill_query(&self, process_id: u64) -> AceResult<()> {
        // Self-cancel must not take the busy client lock; use the protocol cancel token.
        if self.backend_pid != 0 && process_id == u64::from(self.backend_pid) {
            self.pg_cancel
                .cancel_query(NoTls)
                .await
                .map_err(|e| map_pg_error("kill query", e))?;
            return Ok(());
        }
        // Other backends: open a short-lived helper so we still work while primary is busy.
        match Self::connect(&self.info).await {
            Ok(helper) => {
                let client = helper.client.lock().await;
                client
                    .execute("SELECT pg_cancel_backend($1)", &[&(process_id as i32)])
                    .await
                    .map_err(|e| map_pg_error("kill query", e))?;
                Ok(())
            }
            Err(_) => {
                let client = self.client.lock().await;
                client
                    .execute("SELECT pg_cancel_backend($1)", &[&(process_id as i32)])
                    .await
                    .map_err(|e| map_pg_error("kill query", e))?;
                Ok(())
            }
        }
    }

    async fn kill_connection(&self, process_id: u64) -> AceResult<()> {
        match Self::connect(&self.info).await {
            Ok(helper) => {
                let client = helper.client.lock().await;
                client
                    .execute("SELECT pg_terminate_backend($1)", &[&(process_id as i32)])
                    .await
                    .map_err(|e| map_pg_error("kill connection", e))?;
                Ok(())
            }
            Err(_) => {
                let client = self.client.lock().await;
                client
                    .execute("SELECT pg_terminate_backend($1)", &[&(process_id as i32)])
                    .await
                    .map_err(|e| map_pg_error("kill connection", e))?;
                Ok(())
            }
        }
    }

    async fn thread_id(&self) -> AceResult<Option<u64>> {
        if self.backend_pid == 0 {
            Ok(None)
        } else {
            Ok(Some(u64::from(self.backend_pid)))
        }
    }

    async fn server_variables(&self) -> AceResult<HashMap<String, String>> {
        let client = self.client.lock().await;
        let rows = client
            .query("SHOW ALL", &[])
            .await
            .map_err(|e| map_pg_error("server variables", e))?;
        let mut map = HashMap::new();
        for r in rows {
            map.insert(cell_text(&read_cell(&r, 0)), cell_text(&read_cell(&r, 1)));
        }
        Ok(map)
    }

    async fn list_users(&self) -> AceResult<Vec<UserPrivilege>> {
        let client = self.client.lock().await;
        let rows = client
            .query("SELECT usename::text FROM pg_user ORDER BY 1", &[])
            .await
            .map_err(|e| map_pg_error("list users", e))?;
        Ok(rows
            .iter()
            .map(|r| UserPrivilege {
                user: cell_text(&read_cell(r, 0)),
                host: String::new(),
                global_privileges: Vec::new(),
                database_privileges: Vec::new(),
                max_questions: None,
                max_updates: None,
                max_connections: None,
                max_user_connections: None,
            })
            .collect())
    }
}

/// Owns the client for the transaction; if dropped unfinished, the lock moves with ROLLBACK onto a background task and is released after rollback.
struct PostgresBatchWriter {
    client: Option<OwnedMutexGuard<Client>>,
    prepared: HashMap<String, Statement>,
}

impl PostgresBatchWriter {
    /// Finish the transaction and release the client.
    async fn finish(&mut self, sql: &str, action: &'static str) -> AceResult<()> {
        match self.client.take() {
            Some(client) => client
                .batch_execute(sql)
                .await
                .map_err(|error| map_pg_error(action, error)),
            None => Ok(()),
        }
    }

    async fn apply_statements(
        &mut self,
        statements: &[BoundStatement],
        cancel: &CancelToken,
    ) -> Result<(), (Option<usize>, AceError)> {
        let client = self
            .client
            .as_ref()
            .ok_or_else(|| (None, ace_driver::transaction_ended()))?;
        for (index, statement) in statements.iter().enumerate() {
            let step = async {
                let text = text_params(&statement.params)?;
                if !self.prepared.contains_key(&statement.sql) {
                    const MAX_PREPARED_STATEMENTS: usize = 64;
                    if self.prepared.len() >= MAX_PREPARED_STATEMENTS {
                        self.prepared.clear();
                    }
                    let ready = cancellable_pg(
                        client.cancel_token(),
                        client.prepare(&statement.sql),
                        cancel,
                    )
                    .await?;
                    self.prepared.insert(statement.sql.clone(), ready);
                }
                let affected = cancellable_pg(
                    client.cancel_token(),
                    client.execute(&self.prepared[&statement.sql], &param_refs(&text)),
                    cancel,
                )
                .await?;
                require_one_affected_row(affected)
            };
            step.await.map_err(|error| (Some(index), error))?;
        }
        if cancel.is_cancelled() {
            return Err((None, AceError::Cancelled));
        }
        Ok(())
    }
}

#[async_trait]
impl BatchWriter for PostgresBatchWriter {
    async fn apply(
        &mut self,
        statements: &[BoundStatement],
        cancel: CancelToken,
    ) -> Result<(), BatchError> {
        let Err((statement_index, error)) = self.apply_statements(statements, &cancel).await else {
            return Ok(());
        };
        // Keep the original error if rollback fails, and mark the outcome unknown.
        let outcome_unknown = self
            .finish("ROLLBACK", "Roll back transaction")
            .await
            .is_err();
        Err(BatchError {
            statement_index,
            error,
            outcome_unknown,
        })
    }

    async fn checkpoint(&mut self) -> Result<(), BatchError> {
        let client = self.client.as_ref().ok_or_else(BatchError::ended)?;
        let Err(error) = client.batch_execute("COMMIT; BEGIN").await else {
            return Ok(());
        };
        let error = map_pg_error("Commit transaction", error);
        let _ = self.finish("ROLLBACK", "Roll back transaction").await;
        Err(BatchError::unknown(error))
    }

    async fn commit(mut self: Box<Self>) -> Result<(), BatchError> {
        if self.client.is_none() {
            return Err(BatchError::ended());
        }
        self.finish("COMMIT", "Commit transaction")
            .await
            .map_err(BatchError::unknown)
    }

    async fn rollback(mut self: Box<Self>) -> AceResult<()> {
        self.finish("ROLLBACK", "Roll back transaction").await
    }
}

impl Drop for PostgresBatchWriter {
    /// Without a runtime the connection task is already gone; the server rolls back when the connection drops.
    fn drop(&mut self) {
        if let (Some(client), Ok(runtime)) =
            (self.client.take(), tokio::runtime::Handle::try_current())
        {
            runtime.spawn(async move {
                let _ = client.batch_execute("ROLLBACK").await;
            });
        }
    }
}
