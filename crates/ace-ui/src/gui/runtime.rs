//! Async Tokio runtime bridge, LoggedConnection (for SQL Console), SSH tunnel lifecycle,
//! metadata fetchers, export/import, and multi-DB driver dispatch.

use crate::gui::console::ConsoleLog;
use crate::gui::data_grid::GridCell;
use crate::gui::sql_complete::ColumnHint;
use crate::gui::state::{EntireTableExport, QueryResultOrigin};
use crate::i18n::{t_str, tf, Msg};
use ace_core::{
    parse_connection_string, AceError, AceResult, ConnectionInfo, ConnectionMethod, EngineKind,
    Value,
};
use ace_driver::connection::BatchWriter;
use ace_driver::dialect::Dialect;
use ace_driver::meta::{
    ColumnMeta, DatabaseObject, ForeignKeyMeta, IndexMeta, ObjectKind, ProcessInfo, ServerInfo,
    TableMeta, TriggerMeta, UserPrivilege,
};
use ace_driver::query::{CancelToken, QueryOptions};
use ace_driver::result::{QueryResult, StreamingQueryResult};
use ace_driver::{Connection, DriverRegistry};
use ace_io::{AtomicExport, ExportFormat};
use ace_net::SshTunnel;
use ace_sql::{apply_catalog_result, catalog_queries, initial_catalog, DdlCatalog};
use parking_lot::RwLock;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tokio::runtime::Runtime;
use tokio::sync::Mutex as TokioMutex;
use uuid::Uuid;

static TOKIO: OnceLock<Runtime> = OnceLock::new();

pub fn tokio_rt() -> &'static Runtime {
    TOKIO.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("ace-tokio")
            .build()
            .expect("tokio runtime")
    })
}

pub fn registry() -> DriverRegistry {
    let mut reg = DriverRegistry::new();
    reg.register(ace_mysql::driver());
    reg.register(ace_oracle::driver());
    reg.register(ace_postgres::driver());
    reg.register(ace_sqlite::driver());
    reg
}

/// Connection wrapper that records executed queries into the session's SQL Console
/// and owns any SSH tunnel so it is torn down cleanly on disconnect.
pub struct LoggedConnection {
    inner: Arc<dyn Connection>,
    console: ConsoleLog,
    current_db: RwLock<String>,
    tunnel: TokioMutex<Option<SshTunnel>>,
}

impl LoggedConnection {
    pub fn new(
        inner: Arc<dyn Connection>,
        console: ConsoleLog,
        initial_db: String,
        tunnel: Option<SshTunnel>,
    ) -> Self {
        Self {
            inner,
            console,
            current_db: RwLock::new(initial_db),
            tunnel: TokioMutex::new(tunnel),
        }
    }

    pub fn set_current_db_label(&self, db: &str) {
        *self.current_db.write() = db.to_string();
    }

    fn db_label(&self) -> String {
        self.current_db.read().clone()
    }
}

#[async_trait::async_trait]
impl Connection for LoggedConnection {
    fn id(&self) -> Uuid {
        self.inner.id()
    }

    fn info(&self) -> &ConnectionInfo {
        self.inner.info()
    }

    fn dialect(&self) -> Arc<dyn Dialect> {
        self.inner.dialect()
    }

    async fn ping(&self) -> AceResult<()> {
        self.inner.ping().await
    }

    async fn close(&self) -> AceResult<()> {
        let res = self.inner.close().await;
        if let Some(tunnel) = self.tunnel.lock().await.take() {
            let _ = tunnel.close().await;
        }
        res
    }

    async fn server_info(&self) -> AceResult<ServerInfo> {
        self.inner.server_info().await
    }

    async fn list_databases(&self) -> AceResult<Vec<String>> {
        let sql = self.inner.dialect().show_databases_sql();
        let started = Instant::now();
        let res = self.inner.list_databases().await;
        self.console.push(
            self.db_label(),
            sql,
            started.elapsed().as_millis() as u64,
            res.as_ref().err().map(|e| e.to_string()),
        );
        res
    }

    async fn use_database(&self, name: &str) -> AceResult<()> {
        let sql = self.inner.dialect().use_database_sql(name);
        let started = Instant::now();
        let res = self.inner.use_database(name).await;
        if res.is_ok() {
            self.set_current_db_label(name);
        }
        self.console.push(
            name.to_string(),
            sql,
            started.elapsed().as_millis() as u64,
            res.as_ref().err().map(|e| e.to_string()),
        );
        res
    }

    async fn current_database(&self) -> AceResult<Option<String>> {
        self.inner.current_database().await
    }

    async fn list_schemas(&self) -> AceResult<Vec<String>> {
        self.inner.list_schemas().await
    }

    async fn list_objects(&self, database: &str) -> AceResult<Vec<DatabaseObject>> {
        let sql = self.inner.dialect().show_tables_sql(database);
        let started = Instant::now();
        let res = self.inner.list_objects(database).await;
        self.console.push(
            database.to_string(),
            sql,
            started.elapsed().as_millis() as u64,
            res.as_ref().err().map(|e| e.to_string()),
        );
        res
    }

    async fn search_objects(&self, query: &str) -> AceResult<Vec<(String, DatabaseObject)>> {
        self.inner.search_objects(query).await
    }

    async fn table_meta(&self, database: &str, table: &str) -> AceResult<TableMeta> {
        let sql = self.inner.dialect().describe_table_sql(database, table);
        let started = Instant::now();
        let res = self.inner.table_meta(database, table).await;
        self.console.push(
            database.to_string(),
            sql,
            started.elapsed().as_millis() as u64,
            res.as_ref().err().map(|e| e.to_string()),
        );
        res
    }

    async fn list_indexes(&self, database: &str, table: &str) -> AceResult<Vec<IndexMeta>> {
        self.inner.list_indexes(database, table).await
    }

    async fn list_foreign_keys(
        &self,
        database: &str,
        table: &str,
    ) -> AceResult<Vec<ForeignKeyMeta>> {
        self.inner.list_foreign_keys(database, table).await
    }

    async fn list_triggers(&self, database: &str, table: &str) -> AceResult<Vec<TriggerMeta>> {
        self.inner.list_triggers(database, table).await
    }

    async fn execute(
        &self,
        sql: &str,
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        let started = Instant::now();
        let res = self.inner.execute(sql, options, cancel).await;
        let ms = res
            .as_ref()
            .map(|r| r.duration_ms)
            .unwrap_or_else(|_| started.elapsed().as_millis() as u64);
        self.console.push(
            self.db_label(),
            sql.trim().to_string(),
            ms,
            res.as_ref().err().map(|e| e.to_string()),
        );
        res
    }

    async fn execute_single(
        &self,
        sql: &str,
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        let started = Instant::now();
        let result = self.inner.execute_single(sql, options, cancel).await;
        self.console.push(
            self.db_label(),
            sql.trim().to_owned(),
            started.elapsed().as_millis() as u64,
            result.as_ref().err().map(|e| e.to_string()),
        );
        result
    }

    async fn execute_bound(
        &self,
        sql: &str,
        params: &[Value],
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        self.inner.execute_bound(sql, params, options, cancel).await
    }

    async fn begin_batch_writer(&self) -> AceResult<Box<dyn BatchWriter + '_>> {
        self.inner.begin_batch_writer().await
    }

    async fn execute_ddl_transaction(&self, statements: &[String]) -> AceResult<()> {
        let started = Instant::now();
        let result = self.inner.execute_ddl_transaction(statements).await;
        self.console.push(
            self.db_label(),
            statements.join(";\n"),
            started.elapsed().as_millis() as u64,
            result.as_ref().err().map(|error| error.to_string()),
        );
        result
    }

    async fn stream_query(
        &self,
        sql: &str,
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<StreamingQueryResult> {
        self.inner.stream_query(sql, options, cancel).await
    }

    async fn process_list(&self) -> AceResult<Vec<ProcessInfo>> {
        let sql = self.inner.dialect().process_list_sql();
        let started = Instant::now();
        let res = self.inner.process_list().await;
        self.console.push(
            self.db_label(),
            sql,
            started.elapsed().as_millis() as u64,
            res.as_ref().err().map(|e| e.to_string()),
        );
        res
    }

    async fn kill_query(&self, process_id: u64) -> AceResult<()> {
        let sql = self.inner.dialect().kill_query_sql(process_id);
        let started = Instant::now();
        let res = self.inner.kill_query(process_id).await;
        self.console.push(
            self.db_label(),
            sql,
            started.elapsed().as_millis() as u64,
            res.as_ref().err().map(|e| e.to_string()),
        );
        res
    }

    async fn kill_connection(&self, process_id: u64) -> AceResult<()> {
        let sql = format!("KILL CONNECTION {process_id}");
        let started = Instant::now();
        let res = self.inner.kill_connection(process_id).await;
        self.console.push(
            self.db_label(),
            sql,
            started.elapsed().as_millis() as u64,
            res.as_ref().err().map(|e| e.to_string()),
        );
        res
    }

    async fn server_variables(&self) -> AceResult<HashMap<String, String>> {
        let started = Instant::now();
        let res = self.inner.server_variables().await;
        self.console.push(
            self.db_label(),
            "SHOW VARIABLES",
            started.elapsed().as_millis() as u64,
            res.as_ref().err().map(|e| e.to_string()),
        );
        res
    }

    async fn list_users(&self) -> AceResult<Vec<UserPrivilege>> {
        self.inner.list_users().await
    }

    async fn thread_id(&self) -> AceResult<Option<u64>> {
        self.inner.thread_id().await
    }
}

pub struct ConnectedBundle {
    pub conn: Arc<dyn Connection>,
    pub raw_conn: Arc<dyn Connection>,
    pub server_info: Option<ServerInfo>,
    pub databases: Vec<String>,
    pub current_db: String,
    pub current_schema: String,
    pub query_schema: String,
    pub schemas: Vec<String>,
    pub schema_objects: HashMap<String, Vec<DatabaseObject>>,
    pub expanded_schemas: HashSet<String>,
    pub objects: Vec<DatabaseObject>,
    pub ddl_catalog: DdlCatalog,
    pub status: String,
}

/// Filter out functions/procedures when fetching table/view column metadata for autocomplete.
pub fn relation_table_names(objects: &[DatabaseObject]) -> Vec<String> {
    objects
        .iter()
        .filter(|o| {
            matches!(
                o.kind,
                ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView
            )
        })
        .map(|o| o.name.clone())
        .collect()
}

fn pg_sql_string_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn pg_quoted_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// Resolve the real table schema and relation kind for a custom query result using the
/// same underlying connection that executed the query.
///
/// For PostgreSQL / KingbaseES, clicking a sidebar object changes `session.current_schema`
/// without changing the connection's `search_path`. For unqualified table references
/// (`SELECT * FROM users`), this queries `pg_catalog.to_regclass` on `raw_conn` so we get
/// the exact schema that PostgreSQL resolved at execution time; if it cannot be determined,
/// `resolved_schema` is `None` and result-grid editing/deleting is disabled.
pub async fn resolve_query_result_origin(
    raw_conn: &Arc<dyn Connection>,
    engine: EngineKind,
    query_schema: &str,
    source_sql: String,
    result: &QueryResult,
) -> QueryResultOrigin {
    let mut explicit_db = result
        .columns
        .iter()
        .find_map(|c| c.database.as_deref().filter(|s| !s.is_empty()))
        .map(|s| s.to_string());

    let parsed = ace_sql::updatable_select_table(&source_sql).ok();
    if explicit_db.is_none() {
        explicit_db = parsed
            .as_ref()
            .and_then(|t| t.database.as_deref().filter(|s| !s.is_empty()))
            .map(|s| s.to_string());
    }

    if !engine.is_postgres_family() {
        let resolved_schema = explicit_db.or_else(|| {
            if query_schema.is_empty() {
                None
            } else {
                Some(query_schema.to_string())
            }
        });
        return QueryResultOrigin {
            source_sql,
            resolved_schema,
            resolved_is_view: None,
        };
    }

    let table_name = result
        .columns
        .iter()
        .find_map(|c| c.table.as_deref().filter(|s| !s.is_empty()))
        .map(|s| s.to_string())
        .or_else(|| parsed.as_ref().map(|t| t.table.clone()));

    let Some(table) = table_name else {
        return QueryResultOrigin {
            source_sql,
            resolved_schema: explicit_db,
            resolved_is_view: None,
        };
    };

    if let Some(schema) = explicit_db {
        // Explicit `schema.table`: verify relation kind if possible so views are rejected reliably.
        let sql = format!(
            "SELECT c.relkind::text \
             FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = {} AND c.relname IN ({}, {}) \
             LIMIT 1",
            pg_sql_string_literal(&schema),
            pg_sql_string_literal(&table),
            pg_sql_string_literal(&table.to_lowercase()),
        );
        let resolved_is_view = raw_conn
            .execute(&sql, QueryOptions::default(), CancelToken::new())
            .await
            .ok()
            .and_then(|r| r.rows.first().and_then(|row| row.first()).cloned())
            .and_then(|v| match v {
                ace_core::Value::String(s) => Some(matches!(s.as_str(), "v" | "m")),
                _ => None,
            });
        return QueryResultOrigin {
            source_sql,
            resolved_schema: Some(schema),
            resolved_is_view,
        };
    }

    // Unqualified table on Postgres/Kingbase: resolve via the connection's live search_path.
    let exact = pg_sql_string_literal(&pg_quoted_ident(&table));
    let folded = pg_sql_string_literal(&pg_quoted_ident(&table.to_lowercase()));
    let sql = format!(
        "SELECT n.nspname::text, c.relkind::text \
         FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.oid = COALESCE(pg_catalog.to_regclass({exact}), pg_catalog.to_regclass({folded})) \
         LIMIT 1"
    );
    match raw_conn
        .execute(&sql, QueryOptions::default(), CancelToken::new())
        .await
    {
        Ok(res) => {
            if let Some(row) = res.rows.first() {
                let schema = match row.first() {
                    Some(ace_core::Value::String(s)) if !s.is_empty() => Some(s.clone()),
                    _ => None,
                };
                let is_view = match row.get(1) {
                    Some(ace_core::Value::String(k)) => Some(matches!(k.as_str(), "v" | "m")),
                    _ => None,
                };
                return QueryResultOrigin {
                    source_sql,
                    resolved_schema: schema,
                    resolved_is_view: is_view,
                };
            }
            QueryResultOrigin {
                source_sql,
                resolved_schema: None,
                resolved_is_view: None,
            }
        }
        Err(_) => QueryResultOrigin {
            source_sql,
            resolved_schema: None,
            resolved_is_view: None,
        },
    }
}

pub async fn load_ddl_catalog(conn: &Arc<dyn Connection>, engine: EngineKind) -> DdlCatalog {
    let mut catalog = DdlCatalog::fallback(engine);
    for (kind, sql) in catalog_queries(engine) {
        if let Ok(result) = conn
            .execute(&sql, QueryOptions::default(), CancelToken::new())
            .await
        {
            let _ = apply_catalog_result(&mut catalog, kind, &result);
        }
    }
    catalog
}

pub(crate) async fn open_raw_connection(
    info: &ConnectionInfo,
) -> AceResult<(Arc<dyn Connection>, Option<SshTunnel>)> {
    let mut info = info.clone();
    if info.method == ConnectionMethod::AwsIam {
        info.aws.enabled = true;
        info.ssl.enabled = true;
    }
    if info.method == ConnectionMethod::Vault {
        info.vault.enabled = true;
    }
    if info.aws.enabled {
        let token =
            ace_net::resolve_aws_token(&info.aws, &info.host, info.port, &info.user).await?;
        info.password = Some(token);
    }
    let mut tunnel = None;
    if info.method == ConnectionMethod::SshTunnel {
        if let Some(ssh) = info.ssh.clone() {
            let t = SshTunnel::open(&ssh, &info.host, info.port, "ssh").await?;
            info.host = "127.0.0.1".into();
            info.port = t.local_port;
            tunnel = Some(t);
        }
    }
    match registry().open(&info).await {
        Ok(conn) => Ok((conn, tunnel)),
        Err(e) => {
            if let Some(t) = tunnel {
                let _ = t.close().await;
            }
            Err(e)
        }
    }
}

pub async fn connect_session(
    info: &ConnectionInfo,
    console: ConsoleLog,
    oracle_schema: Option<&str>,
) -> AceResult<ConnectedBundle> {
    let (raw_conn, tunnel) = open_raw_connection(info).await?;
    let initial_db = info.database.clone().unwrap_or_default();
    let logged = Arc::new(LoggedConnection::new(
        raw_conn.clone(),
        console,
        initial_db,
        tunnel,
    ));
    let conn: Arc<dyn Connection> = logged.clone();

    if let Some(schema) = oracle_schema {
        if let Err(error) = conn.use_database(schema).await {
            let _ = conn.close().await;
            return Err(error);
        }
    }

    let server_info = conn.server_info().await.ok();
    let databases = conn.list_databases().await.unwrap_or_default();
    let catalog = initial_catalog(
        info.engine,
        info.database.as_deref(),
        server_info
            .as_ref()
            .and_then(|s| s.current_database.as_deref()),
        &databases,
    );
    let current_db = catalog.database;
    let current_schema = catalog.schema;

    if !current_db.is_empty()
        && !matches!(info.engine, EngineKind::Sqlite | EngineKind::Oracle)
        && !info.engine.is_postgres_family()
    {
        let _ = conn.use_database(&current_db).await;
    } else {
        logged.set_current_db_label(&current_db);
    }

    let query_schema = if info.engine.is_postgres_family() {
        raw_conn
            .execute(
                "SELECT current_schema()::text",
                QueryOptions::default(),
                CancelToken::new(),
            )
            .await
            .ok()
            .and_then(|r| r.rows.first().and_then(|row| row.first()).cloned())
            .and_then(|v| match v {
                ace_core::Value::String(s) if !s.is_empty() => Some(s),
                _ => None,
            })
            .unwrap_or_else(|| current_schema.clone())
    } else {
        current_schema.clone()
    };

    let mut objects_error: Option<String> = None;
    let schemas = if info.engine.is_postgres_family() {
        match conn.list_schemas().await {
            Ok(list) => list,
            Err(e) => {
                tracing::warn!(error = %e, "failed to list schemas after connect");
                objects_error = Some(e.user_message().to_string());
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    let mut schema_objects: HashMap<String, Vec<DatabaseObject>> = HashMap::new();
    let mut expanded_schemas: HashSet<String> = HashSet::new();
    let objects = if current_schema.is_empty() {
        Vec::new()
    } else {
        match conn.list_objects(&current_schema).await {
            Ok(objects) => {
                if info.engine.is_postgres_family() {
                    schema_objects.insert(current_schema.clone(), objects.clone());
                    expanded_schemas.insert(current_schema.clone());
                }
                objects
            }
            Err(e) => {
                tracing::warn!(
                    schema = %current_schema,
                    error = %e,
                    "failed to list objects after connect"
                );
                if objects_error.is_none() {
                    objects_error = Some(e.user_message().to_string());
                }
                Vec::new()
            }
        }
    };

    let base_status = match &server_info {
        Some(s) => format!("{} {}", s.engine_name, s.version),
        None => tf(Msg::ConnectedTo, &[("target", info.display_host())]),
    };
    let status = match objects_error {
        Some(err) => format!("{base_status} — {err}"),
        None => base_status,
    };

    let ddl_catalog = load_ddl_catalog(&raw_conn, info.engine).await;

    Ok(ConnectedBundle {
        conn,
        raw_conn,
        server_info,
        databases,
        current_db,
        current_schema,
        query_schema,
        schemas,
        schema_objects,
        expanded_schemas,
        objects,
        ddl_catalog,
        status,
    })
}

/// Silently fetch all `(table -> columns)` for autocomplete without cluttering the SQL Console.
///
/// `namespace` is the object schema: a MySQL database, a PostgreSQL schema, or
/// SQLite `main`.
pub async fn fetch_database_columns(
    raw_conn: &Arc<dyn Connection>,
    engine: EngineKind,
    namespace: &str,
    table_names: &[String],
) -> HashMap<String, Vec<ColumnHint>> {
    let mut map: HashMap<String, Vec<ColumnHint>> = HashMap::new();
    if namespace.is_empty() {
        return map;
    }

    // Every engine returns the same five columns: table, column, type, nullable (YES/Y), key (MySQL COLUMN_KEY).
    let sql = match engine {
        EngineKind::Mysql | EngineKind::MariaDb => {
            "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_KEY \
             FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? \
             ORDER BY TABLE_NAME, ORDINAL_POSITION"
        }
        EngineKind::Postgres | EngineKind::Kingbase => {
            "SELECT table_name::text, column_name::text, data_type::text, is_nullable::text, '' \
             FROM information_schema.columns WHERE table_schema = $1::text \
             ORDER BY table_name, ordinal_position"
        }
        EngineKind::Oracle => {
            "SELECT table_name, column_name, data_type, nullable, '' \
             FROM SYS.ALL_TAB_COLUMNS WHERE owner = :1 \
             ORDER BY table_name, column_id"
        }
        EngineKind::Sqlite => {
            for tbl in table_names.iter().take(200) {
                if let Ok(meta) = raw_conn.table_meta(namespace, tbl).await {
                    let cols = meta.columns.iter().map(ColumnHint::from).collect();
                    map.insert(tbl.clone(), cols);
                }
            }
            return map;
        }
    };
    let Ok(res) = raw_conn
        .execute_bound(
            sql,
            &[Value::from(namespace)],
            QueryOptions {
                max_rows: Some(50_000),
                ..Default::default()
            },
            CancelToken::new(),
        )
        .await
    else {
        return map;
    };
    for row in res.rows {
        let text = |index: usize| row.get(index).map(|v| v.to_string()).unwrap_or_default();
        let (tbl, col) = (text(0), text(1));
        if tbl.is_empty() || col.is_empty() {
            continue;
        }
        map.entry(tbl).or_default().push(ColumnHint {
            name: col,
            data_type: text(2),
            nullable: matches!(text(3).to_ascii_uppercase().as_str(), "YES" | "Y"),
            primary_key: text(4).contains("PRI"),
        });
    }
    map
}

pub async fn test_connection(info: &ConnectionInfo) -> AceResult<String> {
    let (conn, tunnel) = open_raw_connection(info).await?;
    let ping_res = conn.ping().await;
    let ver = conn
        .server_info()
        .await
        .ok()
        .map(|s| format!("{} {}", s.engine_name, s.version));
    let _ = conn.close().await;
    if let Some(t) = tunnel {
        let _ = t.close().await;
    }
    ping_res?;
    Ok(ver.unwrap_or_else(|| t_str(Msg::ConnectionSucceeded).to_string()))
}

pub fn demo_sqlite_path() -> String {
    let mut path = std::env::current_dir().unwrap_or_else(|_| ".".into());
    path.push("demo");
    path.push("demo.db");
    if !path.exists() {
        let fallback = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("demo")
            .join("demo.db");
        if fallback.exists() {
            path = fallback;
        }
    }
    path.display().to_string()
}

pub fn demo_connection() -> ConnectionInfo {
    let path = demo_sqlite_path();
    let mut info = parse_connection_string(&format!("sqlite://{path}")).unwrap_or_default();
    info.name = t_str(Msg::DemoSqlite).to_string();
    info.engine = EngineKind::Sqlite;
    info.color_index = 4;
    info.color = Some("#76b9e8".into());
    info
}

pub struct TablePageData {
    pub columns: Vec<String>,
    pub cells: Vec<Vec<GridCell>>,
    pub raw_result: QueryResult,
    pub total_count: Option<u64>,
}

pub async fn fetch_table_page(
    conn: &Arc<dyn Connection>,
    database: &str,
    table: &str,
    limit: usize,
    offset: usize,
    order_by: Option<&str>,
    where_clause: Option<&str>,
    cancel: CancelToken,
) -> AceResult<TablePageData> {
    let raw_result = if limit == 0 {
        let mut sql = conn.dialect().select_all_sql(database, table, where_clause);
        if let Some(order) = order_by.filter(|order| !order.trim().is_empty()) {
            sql.push_str(" ORDER BY ");
            sql.push_str(order);
        }
        conn.execute(&sql, QueryOptions::default(), cancel.child())
            .await?
    } else {
        conn.fetch_page(
            database,
            table,
            where_clause,
            order_by,
            limit,
            offset,
            cancel.child(),
        )
        .await?
    };
    // A short page determines the exact end without scanning the whole table.
    // An empty page after a nonzero offset only gives an upper bound.
    let loaded = raw_result.rows.len();
    let total_count = if limit == 0 || (loaded < limit && (offset == 0 || loaded > 0)) {
        Some(offset.saturating_add(loaded) as u64)
    } else {
        None
    };
    let columns: Vec<String> = raw_result.columns.iter().map(|c| c.name.clone()).collect();
    let cells: Vec<Vec<GridCell>> = raw_result
        .rows
        .iter()
        .map(|r| r.iter().map(GridCell::from_value).collect())
        .collect();
    Ok(TablePageData {
        columns,
        cells,
        raw_result,
        total_count,
    })
}

const EXPORT_TABLE_PAGE_SIZE: usize = 1000;

pub async fn export_table(
    conn: &Arc<dyn Connection>,
    path: &str,
    spec: EntireTableExport,
    format: ExportFormat,
    cancel: CancelToken,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> AceResult<u64> {
    let path = PathBuf::from(expand_home(path));
    let mut writer = None;
    let mut offset = 0usize;
    loop {
        if cancel.is_cancelled() {
            return Err(AceError::Cancelled);
        }
        let page = conn
            .fetch_page(
                &spec.database,
                &spec.table,
                spec.where_clause.as_deref(),
                spec.order_by.as_deref(),
                EXPORT_TABLE_PAGE_SIZE,
                offset,
                cancel.child(),
            )
            .await?;
        let rows = page.rows.len();
        let end = rows < EXPORT_TABLE_PAGE_SIZE || format == ExportFormat::Dot;
        let path = path.clone();
        let table = spec.table.clone();
        let dialect = conn.dialect();
        let cancel = cancel.child();
        (writer, offset) = tokio::task::spawn_blocking(move || {
            let mut output = match writer {
                Some(output) => output,
                None => AtomicExport::new(&path, page.columns, Some(&table), dialect, format)?,
            };
            output.write_page(&page.rows, &cancel, |_| {})?;
            if end {
                return Ok::<_, AceError>((None, output.finish(&cancel)? as usize));
            }
            Ok((Some(output), offset + rows))
        })
        .await
        .map_err(|error| AceError::Io(error.to_string()))??;
        on_progress(offset as u64, spec.total_count);
        if end {
            return Ok(offset as u64);
        }
    }
}

pub async fn fetch_structure(
    conn: &Arc<dyn Connection>,
    database: &str,
    table: &str,
) -> AceResult<(TableMeta, Vec<TriggerMeta>)> {
    let meta = conn.table_meta(database, table).await?;
    let triggers = conn
        .list_triggers(database, table)
        .await
        .unwrap_or_default();
    Ok((meta, triggers))
}

pub fn structure_column_rows(columns: &[ColumnMeta]) -> (Vec<String>, Vec<Vec<GridCell>>) {
    let headers = vec![
        t_str(Msg::Field).to_string(),
        t_str(Msg::Type).to_string(),
        t_str(Msg::Length).to_string(),
        t_str(Msg::Unsigned).to_string(),
        t_str(Msg::Zerofill).to_string(),
        t_str(Msg::Binary).to_string(),
        t_str(Msg::AllowNull).to_string(),
        t_str(Msg::Key).to_string(),
        t_str(Msg::Default).to_string(),
        t_str(Msg::Extra).to_string(),
        t_str(Msg::Encoding).to_string(),
        t_str(Msg::Collation).to_string(),
        t_str(Msg::Comment).to_string(),
    ];
    let rows = columns
        .iter()
        .map(|c| {
            let length = c
                .character_maximum_length
                .map(|n| n.to_string())
                .or_else(|| {
                    c.numeric_precision.map(|p| match c.numeric_scale {
                        Some(s) if s > 0 => format!("{p},{s}"),
                        _ => p.to_string(),
                    })
                })
                .unwrap_or_default();
            let key = if c.primary_key { "PRI" } else { "" };
            let binary = c.full_type.to_lowercase().contains("binary")
                || c.full_type.to_lowercase().contains("blob")
                || c.collation
                    .as_deref()
                    .map(|x| x.to_lowercase().contains("bin"))
                    .unwrap_or(false);
            let default_cell = match &c.default {
                Some(d) => GridCell::text(d.clone()),
                None if c.nullable => GridCell {
                    display: "NULL".into(),
                    is_null: true,
                    is_numeric: false,
                },
                None => GridCell::text(""),
            };
            vec![
                GridCell::text(c.name.clone()),
                GridCell::text(c.full_type.clone()),
                GridCell::text(length),
                GridCell::text(yn(c.unsigned)),
                GridCell::text(yn(c.zerofill)),
                GridCell::text(yn(binary)),
                GridCell::text(if c.nullable { "YES" } else { "NO" }),
                GridCell::text(key),
                default_cell,
                GridCell::text(c.extra.clone().unwrap_or_else(|| {
                    if c.auto_increment {
                        "auto_increment".into()
                    } else {
                        String::new()
                    }
                })),
                GridCell::text(c.charset.clone().unwrap_or_default()),
                GridCell::text(c.collation.clone().unwrap_or_default()),
                GridCell::text(c.comment.clone().unwrap_or_default()),
            ]
        })
        .collect();
    (headers, rows)
}

pub fn index_rows(indexes: &[IndexMeta]) -> (Vec<String>, Vec<Vec<GridCell>>) {
    let headers = vec![
        t_str(Msg::KeyName).to_string(),
        t_str(Msg::Type).to_string(),
        t_str(Msg::Unique).to_string(),
        t_str(Msg::Columns).to_string(),
        t_str(Msg::Comment).to_string(),
    ];
    let rows = indexes
        .iter()
        .map(|i| {
            let cols = i
                .columns
                .iter()
                .map(|c| match c.sub_part {
                    Some(n) => format!("{}({n})", c.name),
                    None => c.name.clone(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            vec![
                GridCell::text(i.name.clone()),
                GridCell::text(i.index_type.clone()),
                GridCell::text(if i.unique || i.primary { "YES" } else { "NO" }),
                GridCell::text(cols),
                GridCell::text(i.comment.clone().unwrap_or_default()),
            ]
        })
        .collect();
    (headers, rows)
}

pub fn relation_rows(fks: &[ForeignKeyMeta]) -> (Vec<String>, Vec<Vec<GridCell>>) {
    let headers = vec![
        t_str(Msg::Name).to_string(),
        t_str(Msg::Columns).to_string(),
        t_str(Msg::References).to_string(),
        t_str(Msg::OnUpdate).to_string(),
        t_str(Msg::OnDelete).to_string(),
    ];
    let rows = fks
        .iter()
        .map(|fk| {
            let refs = match fk.ref_database.as_deref().filter(|s| !s.is_empty()) {
                Some(db) => format!("{db}.{} ({})", fk.ref_table, fk.ref_columns.join(", ")),
                None => format!("{} ({})", fk.ref_table, fk.ref_columns.join(", ")),
            };
            vec![
                GridCell::text(fk.name.clone()),
                GridCell::text(fk.columns.join(", ")),
                GridCell::text(refs),
                GridCell::text(fk.on_update.clone()),
                GridCell::text(fk.on_delete.clone()),
            ]
        })
        .collect();
    (headers, rows)
}

pub fn trigger_rows(triggers: &[TriggerMeta]) -> (Vec<String>, Vec<Vec<GridCell>>) {
    let headers = vec![
        t_str(Msg::Name).to_string(),
        t_str(Msg::Timing).to_string(),
        t_str(Msg::Event).to_string(),
        t_str(Msg::Statement).to_string(),
        t_str(Msg::Definer).to_string(),
    ];
    let rows = triggers
        .iter()
        .map(|t| {
            vec![
                GridCell::text(t.name.clone()),
                GridCell::text(t.timing.clone()),
                GridCell::text(t.event.clone()),
                GridCell::text(t.statement.clone()),
                GridCell::text(t.definer.clone().unwrap_or_default()),
            ]
        })
        .collect();
    (headers, rows)
}

fn yn(v: bool) -> &'static str {
    if v {
        "YES"
    } else {
        ""
    }
}

pub struct MultiQueryOutput {
    pub results: Vec<QueryResult>,
    pub statements: Vec<String>,
    pub total_affected: u64,
    pub total_duration_ms: u64,
    pub statement_count: usize,
}

pub async fn run_sql_multi(
    conn: &Arc<dyn Connection>,
    sql: &str,
    cancel: CancelToken,
) -> AceResult<MultiQueryOutput> {
    let statements: Vec<String> = ace_sql::split_statements(sql)
        .into_iter()
        .map(|s| s.sql)
        .filter(|s| !s.trim().is_empty())
        .collect();
    if statements.is_empty() {
        return Ok(MultiQueryOutput {
            results: Vec::new(),
            statements: Vec::new(),
            total_affected: 0,
            total_duration_ms: 0,
            statement_count: 0,
        });
    }
    let results = conn
        .execute_many(&statements, QueryOptions::default(), cancel.child())
        .await?;
    Ok(query_output(statements, results))
}

pub async fn run_explain(
    conn: &Arc<dyn Connection>,
    sql: &str,
    cancel: CancelToken,
) -> AceResult<MultiQueryOutput> {
    let result = conn
        .execute_single(
            sql,
            QueryOptions {
                max_rows: Some(2000),
                ..Default::default()
            },
            cancel,
        )
        .await?;
    Ok(query_output(vec![sql.to_owned()], vec![result]))
}

fn query_output(statements: Vec<String>, results: Vec<QueryResult>) -> MultiQueryOutput {
    let statement_count = statements.len();
    let total_affected = results.iter().map(|r| r.affected_rows).sum();
    let total_duration_ms = results.iter().map(|r| r.duration_ms).sum();
    MultiQueryOutput {
        results,
        statements,
        total_affected,
        total_duration_ms,
        statement_count,
    }
}

pub async fn exec_single_sql(conn: &Arc<dyn Connection>, sql: &str) -> AceResult<QueryResult> {
    conn.execute(sql, QueryOptions::default(), CancelToken::new())
        .await
}

pub async fn export_data_with_progress(
    path: &str,
    result: QueryResult,
    table: Option<String>,
    dialect: Arc<dyn Dialect>,
    format: ExportFormat,
    cancel: CancelToken,
    mut on_progress: impl FnMut(u64, Option<u64>) + Send + 'static,
) -> AceResult<u64> {
    let path = PathBuf::from(expand_home(path));
    tokio::task::spawn_blocking(move || {
        let total = Some(result.rows.len() as u64);
        let mut writer =
            AtomicExport::new(&path, result.columns, table.as_deref(), dialect, format)?;
        writer.write_page(&result.rows, &cancel, |done| on_progress(done, total))?;
        writer.finish(&cancel)
    })
    .await
    .map_err(|e| AceError::Io(e.to_string()))?
}

pub async fn import_sql_file(conn: &Arc<dyn Connection>, path: &str) -> AceResult<(usize, u64)> {
    let path_str = expand_home(path);
    let content = tokio::fs::read_to_string(&path_str).await.map_err(|e| {
        AceError::Io(tf(
            Msg::FailedToReadPath,
            &[("path", &path_str), ("error", &e.to_string())],
        ))
    })?;
    let statements: Vec<String> = ace_sql::split_statements(&content)
        .into_iter()
        .map(|s| s.sql)
        .filter(|s| !s.trim().is_empty())
        .collect();
    let started = Instant::now();
    let mut executed = 0usize;
    for stmt in &statements {
        conn.execute(stmt, QueryOptions::default(), CancelToken::new())
            .await?;
        executed += 1;
    }
    Ok((executed, started.elapsed().as_millis() as u64))
}

pub fn home_dir() -> Option<PathBuf> {
    directories::UserDirs::new()
        .map(|dirs| dirs.home_dir().to_path_buf())
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
        })
}

pub fn default_export_dir() -> PathBuf {
    if let Some(dirs) = directories::UserDirs::new() {
        if let Some(desktop) = dirs.desktop_dir() {
            if desktop.is_dir() {
                return desktop.to_path_buf();
            }
        }
        if let Some(docs) = dirs.document_dir() {
            if docs.is_dir() {
                return docs.to_path_buf();
            }
        }
        return dirs.home_dir().to_path_buf();
    }
    home_dir()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn sanitize_export_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim_matches(|c: char| c == ' ' || c == '.' || c == '_');
    if cleaned.is_empty() {
        "export".into()
    } else {
        cleaned.to_string()
    }
}

pub fn default_export_path(file_stem: &str, ext: &str) -> String {
    default_export_dir()
        .join(format!("{}.{ext}", sanitize_export_stem(file_stem)))
        .to_string_lossy()
        .into_owned()
}

pub fn export_format_ext(fmt: ExportFormat) -> &'static str {
    match fmt {
        ExportFormat::Sql => "sql",
        ExportFormat::Csv => "csv",
        ExportFormat::Json => "json",
        ExportFormat::Xml => "xml",
        ExportFormat::Html => "html",
        ExportFormat::Dot => "dot",
    }
}

const KNOWN_EXPORT_EXTS: &[&str] = &["sql", "csv", "json", "xml", "html", "htm", "dot"];

pub fn export_format_from_ext(ext: Option<&std::ffi::OsStr>) -> Option<ExportFormat> {
    let ext = ext?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "sql" => ExportFormat::Sql,
        "csv" => ExportFormat::Csv,
        "json" => ExportFormat::Json,
        "xml" => ExportFormat::Xml,
        "html" | "htm" => ExportFormat::Html,
        "dot" => ExportFormat::Dot,
        _ => return None,
    })
}

/// Replace the file extension when it is a known export format (or missing).
/// Custom extensions such as `.backup` are left unchanged.
pub fn with_export_extension(path: &str, fmt: ExportFormat) -> String {
    let ext = export_format_ext(fmt);
    let path = path.trim();
    if path.is_empty() {
        return format!("export.{ext}");
    }
    let p = Path::new(path);
    let current = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match current.as_deref() {
        Some(cur) if KNOWN_EXPORT_EXTS.contains(&cur) => {
            p.with_extension(ext).to_string_lossy().into_owned()
        }
        Some(_) => path.to_string(),
        None => format!("{path}.{ext}"),
    }
}

pub fn expand_home(path: &str) -> String {
    expand_home_in(path, home_dir())
}

pub fn expand_home_in(path: &str, home: Option<PathBuf>) -> String {
    let rest = if path == "~" {
        Some("")
    } else {
        path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\"))
    };
    match (rest, home) {
        (Some(""), Some(home)) => home.to_string_lossy().into_owned(),
        (Some(rest), Some(home)) => {
            // Split on both slash styles so Windows-style remainders
            // after ~ expand correctly on Unix as well as Windows.
            let mut out = home;
            for part in rest.split(['/', '\\']) {
                if !part.is_empty() {
                    out.push(part);
                }
            }
            out.to_string_lossy().into_owned()
        }
        _ => path.to_string(),
    }
}

pub fn query_result_to_cells(res: &QueryResult) -> (Vec<String>, Vec<Vec<GridCell>>) {
    let cols = res.columns.iter().map(|c| c.name.clone()).collect();
    let rows = res
        .rows
        .iter()
        .map(|r| r.iter().map(GridCell::from_value).collect())
        .collect();
    (cols, rows)
}

#[cfg(test)]
mod query_limit_tests {
    use super::*;
    use ace_core::Value;

    #[tokio::test]
    async fn custom_sql_returns_all_rows_and_respects_explicit_limit() {
        let info = ConnectionInfo {
            database: Some(":memory:".into()),
            ..Default::default()
        };
        let conn: Arc<dyn Connection> =
            Arc::new(ace_sqlite::SqliteConnection::connect(&info).await.unwrap());
        run_sql_multi(&conn, "CREATE TABLE sample (id INTEGER); WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM numbers WHERE n<2501) INSERT INTO sample SELECT n FROM numbers;", CancelToken::new()).await.unwrap();
        let result = run_sql_multi(
            &conn,
            "SELECT * FROM sample ORDER BY id",
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(result.results[0].rows.len(), 2501);
        let limited = run_sql_multi(
            &conn,
            "SELECT * FROM sample ORDER BY id LIMIT 3",
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(limited.results[0].rows.len(), 3);

        let console = ConsoleLog::new();
        let conn: Arc<dyn Connection> = Arc::new(LoggedConnection::new(
            conn,
            console.clone(),
            "main".into(),
            None,
        ));
        let page = fetch_table_page(
            &conn,
            "main",
            "sample",
            3,
            3,
            Some("id"),
            None,
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(page.raw_result.rows.len(), 3);
        assert_eq!(page.raw_result.rows[0][0], Value::I64(4));
        assert_eq!(page.total_count, None);
        assert_eq!(
            console.len(),
            1,
            "a page should only execute its limited SELECT"
        );
        assert!(!console.as_text().to_uppercase().contains("COUNT("));
        let tail = fetch_table_page(
            &conn,
            "main",
            "sample",
            1000,
            2000,
            Some("id"),
            None,
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(tail.total_count, Some(2501));
        let empty = fetch_table_page(
            &conn,
            "main",
            "sample",
            1000,
            3000,
            None,
            None,
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(empty.total_count, None);
        let all = fetch_table_page(
            &conn,
            "main",
            "sample",
            0,
            0,
            Some("id DESC"),
            Some("id > 2"),
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(all.raw_result.rows.len(), 2499);
        assert_eq!(all.raw_result.rows[0][0], Value::I64(2501));
        assert_eq!(all.total_count, Some(2499));
        assert!(!console.as_text().to_uppercase().contains("COUNT("));
    }
}

#[cfg(test)]
mod export_path_tests {
    use super::*;
    use std::path::PathBuf;

    #[tokio::test]
    async fn exports_filtered_sorted_pages_and_preserves_file_on_cancel() {
        let conn = ace_sqlite::driver()
            .connect(&ConnectionInfo {
                engine: EngineKind::Sqlite,
                ..ConnectionInfo::default()
            })
            .await
            .unwrap();
        exec_single_sql(&conn, "CREATE TABLE items (n INTEGER PRIMARY KEY)")
            .await
            .unwrap();
        exec_single_sql(
            &conn,
            "WITH RECURSIVE numbers(n) AS (
                 SELECT 1 UNION ALL SELECT n + 1 FROM numbers WHERE n < 2500
             ) INSERT INTO items SELECT n FROM numbers",
        )
        .await
        .unwrap();

        let path = std::env::temp_dir().join(format!("ace-export-{}.csv", Uuid::new_v4()));
        let spec = EntireTableExport {
            database: "main".into(),
            table: "items".into(),
            where_clause: Some("n > 400".into()),
            order_by: Some("n DESC".into()),
            total_count: None,
        };
        let path_str = path.to_str().unwrap();
        let mut pages = Vec::new();
        let written = export_table(
            &conn,
            path_str,
            spec.clone(),
            ExportFormat::Csv,
            CancelToken::new(),
            |done, _| pages.push(done),
        )
        .await
        .unwrap();
        assert_eq!(written, 2100);
        assert_eq!(pages, [1000, 2000, 2100]);
        let expected = std::fs::read_to_string(&path).unwrap();
        assert_eq!(expected.lines().next(), Some("n"));
        assert_eq!(expected.lines().nth(1), Some("2500"));
        assert_eq!(expected.lines().last(), Some("401"));

        let cancel = CancelToken::new();
        let result = export_table(
            &conn,
            path_str,
            spec,
            ExportFormat::Csv,
            cancel.child(),
            |done, _| {
                if done == 1000 {
                    cancel.cancel();
                }
            },
        )
        .await;
        assert!(matches!(result, Err(AceError::Cancelled)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn expand_home_uses_userprofile_style_home() {
        let home = PathBuf::from(if cfg!(windows) {
            r"C:\Users\ace"
        } else {
            "/home/ace"
        });
        let expanded = expand_home_in("~/Desktop/export.csv", Some(home.clone()));
        assert_eq!(
            PathBuf::from(&expanded),
            home.join("Desktop").join("export.csv")
        );
        assert!(!expanded.starts_with("~/"), "expanded path was {expanded}");
    }

    #[test]
    fn expand_home_accepts_backslash_tilde() {
        let home = PathBuf::from(r"C:\Users\ace");
        let expanded = expand_home_in(r"~\Desktop\export.sql", Some(home.clone()));
        assert_eq!(
            PathBuf::from(&expanded),
            home.join("Desktop").join("export.sql")
        );
    }

    #[test]
    fn expand_home_leaves_absolute_and_unresolvable_paths() {
        assert_eq!(
            expand_home_in(r"C:\tmp\export.csv", Some(PathBuf::from(r"C:\Users\ace"))),
            r"C:\tmp\export.csv"
        );
        assert_eq!(
            expand_home_in("~/Desktop/export.csv", None),
            "~/Desktop/export.csv"
        );
        assert_eq!(
            expand_home_in("export.csv", Some(PathBuf::from(r"C:\Users\ace"))),
            "export.csv"
        );
    }

    #[test]
    fn default_export_path_is_absolute_and_not_tilde() {
        let path = default_export_path("orders", "csv");
        let p = PathBuf::from(&path);
        assert!(
            p.is_absolute(),
            "default path should be absolute, got {path}"
        );
        assert!(
            !path.starts_with('~'),
            "default path must not use unexpanded tilde: {path}"
        );
        assert!(
            path.ends_with("orders.csv") || path.ends_with(r"orders.csv"),
            "got {path}"
        );
    }

    #[test]
    fn with_export_extension_replaces_known_or_missing_ext() {
        assert_eq!(
            with_export_extension(r"C:\Users\ace\Desktop\export.sql", ExportFormat::Csv),
            r"C:\Users\ace\Desktop\export.csv"
        );
        assert_eq!(
            with_export_extension("~/Desktop/export.sql", ExportFormat::Json),
            "~/Desktop/export.json"
        );
        assert_eq!(
            with_export_extension("/tmp/export", ExportFormat::Xml),
            "/tmp/export.xml"
        );
        assert_eq!(with_export_extension("", ExportFormat::Html), "export.html");
        assert_eq!(
            with_export_extension(r"C:\tmp\my.data.backup", ExportFormat::Csv),
            r"C:\tmp\my.data.backup"
        );
    }

    #[test]
    fn sanitize_export_stem_strips_illegal_filename_chars() {
        assert_eq!(sanitize_export_stem("orders"), "orders");
        assert_eq!(sanitize_export_stem(r"db/table:name"), "db_table_name");
        assert_eq!(sanitize_export_stem("..."), "export");
    }

    #[test]
    fn relation_table_names_skips_functions_and_procedures() {
        let obj = |name: &str, kind: ObjectKind| DatabaseObject {
            name: name.into(),
            kind,
            engine: None,
            rows_estimate: None,
            data_length: None,
            comment: None,
            pinned: false,
        };
        let list = vec![
            obj("users", ObjectKind::Table),
            obj("v_users", ObjectKind::View),
            obj("mv_stats", ObjectKind::MaterializedView),
            obj("calc_total", ObjectKind::Function),
            obj("sync_proc", ObjectKind::Procedure),
        ];
        assert_eq!(
            relation_table_names(&list),
            vec!["users", "v_users", "mv_stats"]
        );
    }
}
