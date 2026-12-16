use crate::capability::Capabilities;
use crate::dialect::Dialect;
use crate::meta::{
    DatabaseObject, ForeignKeyMeta, IndexMeta, ProcessInfo, ServerInfo, TableMeta, TriggerMeta,
    UserPrivilege,
};
use crate::query::{CancelToken, QueryOptions};
use crate::result::{QueryResult, StreamingQueryResult};
use ace_core::{AceError, AceResult, ConnectionInfo, Value};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct BoundStatement {
    pub namespace: String,
    pub table: String,
    pub sql: String,
    pub params: Vec<Value>,
}

#[derive(Debug)]
pub struct BatchError {
    pub statement_index: Option<usize>,
    pub error: AceError,
    pub outcome_unknown: bool,
}

impl BatchError {
    /// The failing statement is unknown and the transaction outcome may be unknown (commit failure, writer panic, etc.).
    pub fn unknown(error: AceError) -> Self {
        Self {
            statement_index: None,
            error,
            outcome_unknown: true,
        }
    }

    /// Called after the transaction has already ended.
    pub fn ended() -> Self {
        Self::unknown(transaction_ended())
    }
}

pub fn transaction_ended() -> AceError {
    AceError::msg("The synchronization transaction has already ended")
}

pub fn require_one_affected_row(affected: u64) -> AceResult<()> {
    if affected == 1 {
        Ok(())
    } else {
        Err(AceError::Query(format!(
            "Target row changed after comparison (expected one affected row, got {affected})"
        )))
    }
}

/// One write transaction: may `apply` multiple times, then `commit` or `rollback`; each statement must affect exactly one row.
/// On `apply`/`checkpoint` error the transaction is rolled back (or outcome unknown) and must not be reused; dropping an unfinished writer rolls back.
#[async_trait]
pub trait BatchWriter: Send {
    async fn apply(
        &mut self,
        statements: &[BoundStatement],
        cancel: CancelToken,
    ) -> Result<(), BatchError>;
    /// Commit what has been written and continue a new transaction on the same session, keeping privilege checks and prepared statements.
    async fn checkpoint(&mut self) -> Result<(), BatchError>;
    async fn commit(self: Box<Self>) -> Result<(), BatchError>;
    async fn rollback(self: Box<Self>) -> AceResult<()>;
}

#[async_trait]
pub trait Connection: Send + Sync {
    fn id(&self) -> uuid::Uuid;
    fn info(&self) -> &ConnectionInfo;
    fn dialect(&self) -> Arc<dyn Dialect>;
    fn capabilities(&self) -> Capabilities {
        self.dialect().capabilities()
    }

    async fn ping(&self) -> AceResult<()>;
    async fn close(&self) -> AceResult<()>;
    async fn server_info(&self) -> AceResult<ServerInfo>;

    async fn list_databases(&self) -> AceResult<Vec<String>>;
    async fn use_database(&self, name: &str) -> AceResult<()>;
    async fn current_database(&self) -> AceResult<Option<String>>;

    /// List schemas in the current database.
    ///
    /// PostgreSQL/Kingbase return namespace names. MySQL/MariaDB/SQLite default
    /// to an empty list because their sidebar has no schema layer.
    async fn list_schemas(&self) -> AceResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn list_objects(&self, database: &str) -> AceResult<Vec<DatabaseObject>>;

    /// Search objects across all schemas matching `query` (case-insensitive substring).
    ///
    /// Used by multi-schema sidebars (PostgreSQL / Kingbase) to discover objects
    /// inside collapsed schemas that have not been expanded yet.
    async fn search_objects(&self, _query: &str) -> AceResult<Vec<(String, DatabaseObject)>> {
        Ok(Vec::new())
    }

    async fn table_meta(&self, database: &str, table: &str) -> AceResult<TableMeta>;
    async fn list_indexes(&self, database: &str, table: &str) -> AceResult<Vec<IndexMeta>>;
    async fn list_foreign_keys(
        &self,
        database: &str,
        table: &str,
    ) -> AceResult<Vec<ForeignKeyMeta>>;
    async fn list_triggers(&self, database: &str, table: &str) -> AceResult<Vec<TriggerMeta>>;

    async fn execute(
        &self,
        sql: &str,
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult>;

    async fn execute_single(
        &self,
        sql: &str,
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        self.execute(sql, options, cancel).await
    }

    async fn execute_bound(
        &self,
        sql: &str,
        params: &[Value],
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        if params.is_empty() {
            self.execute(sql, options, cancel).await
        } else {
            Err(AceError::NotSupported("bound statements".into()))
        }
    }

    async fn begin_batch_writer(&self) -> AceResult<Box<dyn BatchWriter + '_>> {
        Err(AceError::NotSupported(
            "transactional synchronization".into(),
        ))
    }

    async fn execute_many(
        &self,
        statements: &[String],
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<Vec<QueryResult>> {
        let mut out = Vec::with_capacity(statements.len());
        for sql in statements {
            if cancel.is_cancelled() {
                return Err(ace_core::AceError::Cancelled);
            }
            out.push(self.execute(sql, options.clone(), cancel.child()).await?);
        }
        Ok(out)
    }

    async fn execute_ddl_transaction(&self, _statements: &[String]) -> AceResult<()> {
        Err(AceError::NotSupported("transactional DDL".into()))
    }

    async fn stream_query(
        &self,
        sql: &str,
        options: QueryOptions,
        cancel: CancelToken,
    ) -> AceResult<StreamingQueryResult>;

    async fn process_list(&self) -> AceResult<Vec<ProcessInfo>>;
    async fn kill_query(&self, process_id: u64) -> AceResult<()>;
    async fn kill_connection(&self, process_id: u64) -> AceResult<()>;
    async fn server_variables(&self) -> AceResult<HashMap<String, String>>;
    async fn list_users(&self) -> AceResult<Vec<UserPrivilege>>;

    /// Connection-thread id used for KILL QUERY from a sibling connection.
    async fn thread_id(&self) -> AceResult<Option<u64>> {
        Ok(None)
    }

    async fn fetch_page(
        &self,
        database: &str,
        table: &str,
        where_clause: Option<&str>,
        order_by: Option<&str>,
        limit: usize,
        offset: usize,
        cancel: CancelToken,
    ) -> AceResult<QueryResult> {
        let dialect = self.dialect();
        let mut sql = dialect.select_all_sql(database, table, where_clause);
        if let Some(ob) = order_by {
            if !ob.trim().is_empty() {
                sql.push_str(" ORDER BY ");
                sql.push_str(ob);
            }
        }
        sql.push(' ');
        sql.push_str(&dialect.limit_offset(limit, offset));
        self.execute(&sql, QueryOptions::default(), cancel).await
    }

    async fn count_rows(
        &self,
        database: &str,
        table: &str,
        where_clause: Option<&str>,
        cancel: CancelToken,
    ) -> AceResult<u64> {
        let sql = self.dialect().count_sql(database, table, where_clause);
        let result = self.execute(&sql, QueryOptions::default(), cancel).await?;
        match result.rows.first().and_then(|r| r.first()) {
            Some(Value::I64(v)) => Ok(*v as u64),
            Some(Value::U64(v)) => Ok(*v),
            Some(Value::String(s)) => Ok(s.parse().unwrap_or(0)),
            _ => Ok(0),
        }
    }
}
