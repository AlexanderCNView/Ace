//! One-way structure and data sync between two schemas of the same engine. The connection pair is exclusive to the sync job.

mod data;
mod data_plan;
mod engine;
mod error;
mod structure;

pub use error::{ApplyFailure, Error, Note, Outcome, Result};
pub use structure::duplicate_oracle_table;

use ace_core::{AceError, AceResult, EngineKind, Value};
use ace_driver::{
    BatchError, BoundStatement, CancelToken, Connection, ObjectKind, QueryOptions, TableMeta,
    TriggerMeta,
};
use data_plan::{DataPlan, WriteKind};
use engine::Identity;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Endpoint {
    pub connection: Arc<dyn Connection>,
    pub namespace: String,
}

impl Endpoint {
    fn engine(&self) -> EngineKind {
        self.connection.info().engine
    }

    fn qualified(&self, table: &str) -> String {
        self.connection
            .dialect()
            .qualified_name(Some(&self.namespace), table)
    }

    async fn execute(&self, sql: &str, cancel: &CancelToken) -> AceResult<Vec<Vec<Value>>> {
        check_cancel(cancel)?;
        Ok(self
            .connection
            .execute(sql, QueryOptions::default(), cancel.child())
            .await?
            .rows)
    }

    async fn tables(&self) -> AceResult<BTreeSet<String>> {
        let objects = self.connection.list_objects(&self.namespace).await?;
        Ok(structure::names(&objects, ObjectKind::Table)
            .into_iter()
            .map(str::to_owned)
            .collect())
    }

    /// Catalog query that binds namespace then table name.
    async fn query_table(
        &self,
        sql: &str,
        table: &str,
        cancel: &CancelToken,
    ) -> AceResult<Vec<Vec<Value>>> {
        let params = [Value::from(self.namespace.as_str()), Value::from(table)];
        self.query(sql, &params, cancel).await
    }

    /// Bound-parameter query that returns rows only.
    async fn query(
        &self,
        sql: &str,
        params: &[Value],
        cancel: &CancelToken,
    ) -> AceResult<Vec<Vec<Value>>> {
        check_cancel(cancel)?;
        Ok(self
            .connection
            .execute_bound(sql, params, QueryOptions::default(), cancel.child())
            .await?
            .rows)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Structure,
    Insert,
    Merge,
}

/// Commit granularity for data writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Commit {
    /// One transaction per batch (2000 rows / 4MB).
    #[default]
    Batch,
    /// One transaction per table; roll the whole table back on error.
    Table,
}

impl Commit {
    fn unit(self) -> &'static str {
        match self {
            Self::Batch => "batch",
            Self::Table => "table",
        }
    }
}

#[derive(Clone)]
pub struct Pair {
    source: Endpoint,
    target: Endpoint,
    target_identity: Identity,
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Counts {
    pub insert: u64,
    pub update: u64,
    pub keep: u64,
    pub equal: u64,
    pub examples: Vec<String>,
    pub insert_sql: Option<String>,
    pub update_sql: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TablePlan {
    pub name: String,
    pub notes: Vec<Note>,
    pub ddl: Vec<String>,
    pub counts: Option<Counts>,
    pub blocked: Option<Note>,
    omitted: BTreeSet<usize>,
    change_indices: Vec<usize>,
}

impl TablePlan {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            notes: Vec::new(),
            ddl: Vec::new(),
            counts: None,
            blocked: None,
            omitted: BTreeSet::new(),
            change_indices: Vec::new(),
        }
    }

    pub fn selected(&self, index: usize) -> bool {
        index < self.ddl.len() && !self.omitted.contains(&index)
    }

    pub fn selected_count(&self) -> usize {
        (0..self.ddl.len())
            .filter(|&index| self.selected(index))
            .count()
    }

    pub fn pending(&self, mode: Mode) -> bool {
        self.blocked.is_none()
            && (self.selected_count() > 0
                || self.counts.as_ref().is_some_and(|counts| {
                    counts.insert > 0 || mode == Mode::Merge && counts.update > 0
                }))
    }
}

pub struct Plan {
    pair: Pair,
    mode: Mode,
    tables: Vec<TablePlan>,
    payload: Payload,
}

enum Payload {
    Empty,
    Structure(StructurePlan),
    Data(DataPlan),
}

impl Plan {
    /// Selecting a structure change also selects its dependencies; deselecting also deselects dependents.
    pub fn toggle(&mut self, table: usize, index: usize) {
        match &self.payload {
            Payload::Structure(plan) => {
                toggle_with_dependencies(&mut self.tables, plan, table, index)
            }
            Payload::Empty | Payload::Data(_) => {}
        }
    }

    pub fn tables(&self) -> &[TablePlan] {
        &self.tables
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn pair(&self) -> Pair {
        self.pair.clone()
    }

    pub fn into_pair(self) -> Pair {
        self.pair
    }

    pub fn pending(&self) -> bool {
        self.tables.iter().any(|table| table.pending(self.mode))
    }

    /// Read-only preview for export; apply always consumes a reviewed plan.
    pub fn sql(&self) -> String {
        self.statements()
            .iter()
            .map(|sql| format!("{sql};\n"))
            .collect()
    }

    /// Cheap per-frame check for whether export is possible: looks for statements without building SQL.
    pub fn has_sql(&self) -> bool {
        !self.statements().is_empty()
    }

    fn statements(&self) -> Vec<&str> {
        match &self.payload {
            Payload::Structure(plan) => selected_changes(&self.tables)
                .into_iter()
                .filter_map(|index| plan.changes[index].sql.as_deref())
                .collect(),
            // Data plans export review samples only; they do not generate an executable script.
            Payload::Data(_) | Payload::Empty => Vec::new(),
        }
    }

    /// Consume a reviewed plan. Never accept SQL pasted from the UI.
    pub async fn apply(
        self,
        commit: Commit,
        cancel: &CancelToken,
        mut progress: impl Fn(String) + Send,
    ) -> Result<()> {
        check_cancel(cancel)?;
        if !self.pending() {
            return Ok(());
        }
        let mut reporter = ProgressReporter::new(&mut progress);
        match &self.payload {
            Payload::Empty => Ok(()),
            Payload::Structure(plan) => {
                let selected: Vec<_> = selected_changes(&self.tables).into_iter().collect();
                apply_structure(&self.pair, plan, &selected, cancel, &mut reporter).await
            }
            Payload::Data(plan) => {
                let tables = self
                    .tables
                    .iter()
                    .filter(|table| table.pending(self.mode))
                    .map(|table| table.name.as_str())
                    .collect();
                let (pair, mode) = (&self.pair, self.mode);
                apply_data(pair, plan, &tables, mode, commit, cancel, &mut reporter).await
            }
        }
    }
}

impl Pair {
    /// Both connections must be exclusive to this sync job.
    pub async fn new(source: Endpoint, target: Endpoint) -> Result<Self> {
        if source.engine() != target.engine()
            || source.namespace.is_empty()
            || target.namespace.is_empty()
        {
            return Err(Note::SameEngineRequired.into());
        }
        if source.connection.id() == target.connection.id() {
            return Err(Note::SameEndpoint.into());
        }
        let cancel = CancelToken::new();
        let (source_identity, target_identity) = tokio::try_join!(
            engine::identity(&source, &cancel),
            engine::identity(&target, &cancel)
        )?;
        if source_identity == target_identity {
            return Err(Note::SameEndpoint.into());
        }
        Ok(Self {
            source,
            target,
            target_identity,
        })
    }

    pub async fn close(&self) {
        let _ = tokio::join!(
            self.source.connection.close(),
            self.target.connection.close()
        );
    }

    pub async fn target_objects(&self) -> AceResult<Vec<ace_driver::DatabaseObject>> {
        self.target
            .connection
            .list_objects(&self.target.namespace)
            .await
    }

    pub async fn compare(
        &self,
        names: &[String],
        mode: Mode,
        cancel: &CancelToken,
        mut progress: impl Fn(String) + Send,
    ) -> Result<Plan> {
        check_cancel(cancel)?;
        let (tables, payload) = if names.is_empty() {
            (Vec::new(), Payload::Empty)
        } else {
            let mut reporter = ProgressReporter::new(&mut progress);
            reporter.report("");
            if mode == Mode::Structure {
                let plan =
                    structure::compare(&self.source, &self.target, names, cancel, &mut reporter)
                        .await?;
                (structure_tables(names, &plan), Payload::Structure(plan))
            } else {
                let plan = self
                    .compare_data(names, mode, cancel, &mut reporter)
                    .await?;
                (data_tables(names, &plan, mode), Payload::Data(plan))
            }
        };
        check_cancel(cancel)?;
        Ok(Plan {
            pair: self.clone(),
            mode,
            tables,
            payload,
        })
    }

    /// Compare both sides inside read-only snapshots so COUNT and paged scans see the same moment.
    async fn compare_data(
        &self,
        names: &[String],
        mode: Mode,
        cancel: &CancelToken,
        reporter: &mut ProgressReporter<'_>,
    ) -> Result<DataPlan> {
        engine::begin_read_snapshot(&self.source, cancel).await?;
        let result = match engine::begin_read_snapshot(&self.target, cancel).await {
            Ok(()) => {
                let compared =
                    data::compare(&self.source, &self.target, names, mode, cancel, reporter).await;
                let cleanup = engine::end_read_snapshot(&self.target).await;
                compared.and_then(|plan| Ok(cleanup.map(|()| plan)?))
            }
            Err(error) => Err(error.into()),
        };
        let cleanup = engine::end_read_snapshot(&self.source).await;
        result
            .and_then(|plan| Ok(cleanup.map(|()| plan)?))
            .map_err(|error| match error {
                Error::Database(cause) if cause.to_string().contains("ORA-01466") => {
                    Note::TableJustChanged.into()
                }
                error => error,
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangeKind {
    Create,
    Update,
    Delete,
    Unsupported,
}

#[derive(Debug, Clone)]
pub(crate) struct Change {
    pub table: String,
    pub object: String,
    pub kind: ChangeKind,
    pub sql: Option<String>,
    pub destructive: bool,
    pub depends_on: Vec<usize>,
    pub note: Option<Note>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Statement {
    pub sql: String,
    pub params: Vec<Value>,
}

#[derive(Debug)]
pub(crate) struct StructurePlan {
    pub changes: Vec<Change>,
    pub baseline: BTreeMap<String, Option<TableMeta>>,
    pub mysql_escapes: Option<bool>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DataBaseline {
    pub meta: TableMeta,
    pub cascading_updates: bool,
    pub triggers: Vec<TriggerMeta>,
}

fn structure_tables(names: &[String], plan: &StructurePlan) -> Vec<TablePlan> {
    let mut tables: BTreeMap<_, _> = names
        .iter()
        .map(|name| (name.as_str(), TablePlan::new(name)))
        .collect();
    let mut selected = BTreeSet::new();
    for (index, change) in plan.changes.iter().enumerate() {
        let table = tables
            .entry(change.table.as_str())
            .or_insert_with(|| TablePlan::new(&change.table));
        if let Some(sql) = &change.sql {
            if change.destructive || !change.depends_on.iter().all(|id| selected.contains(id)) {
                table.omitted.insert(table.ddl.len());
            } else {
                selected.insert(index);
            }
            table.ddl.push(sql.clone());
            table.change_indices.push(index);
        }
        table.notes.extend(change.note.clone());
        if change.kind == ChangeKind::Unsupported && table.ddl.is_empty() {
            table.blocked = change.note.clone();
        }
    }
    for table in tables.values_mut() {
        if !table.ddl.is_empty() {
            table.blocked = None;
        }
    }
    tables.into_values().collect()
}

fn data_tables(names: &[String], plan: &DataPlan, mode: Mode) -> Vec<TablePlan> {
    names
        .iter()
        .map(|name| {
            let mut table = TablePlan::new(name);
            let summary = plan.tables.get(name);
            if let Some(summary) = summary {
                table.notes.extend(summary.notes.iter().cloned());
            }
            match summary.and_then(|summary| summary.equal) {
                Some(equal) => {
                    let [insert, update, keep] =
                        summary.map_or([0; 3], |summary| summary.counts.map(|n| n as u64));
                    table.counts = Some(Counts {
                        insert,
                        update,
                        keep,
                        equal,
                        examples: summary.map(|s| s.examples.clone()).unwrap_or_default(),
                        insert_sql: summary.and_then(|s| s.samples[0].clone()),
                        update_sql: summary.and_then(|s| s.samples[1].clone()),
                    });
                    table.blocked = summary.and_then(|summary| {
                        let missing_writes = summary.writable[0] < summary.counts[0]
                            || mode == Mode::Merge && summary.writable[1] < summary.counts[1];
                        summary.blocked.clone().or_else(|| {
                            missing_writes
                                .then(|| table.notes.first().cloned())
                                .flatten()
                        })
                    });
                }
                None => table.blocked = table.notes.first().cloned(),
            }
            table
        })
        .collect()
}

fn selected_changes(tables: &[TablePlan]) -> BTreeSet<usize> {
    tables
        .iter()
        .flat_map(|table| {
            table
                .change_indices
                .iter()
                .enumerate()
                .filter(|(index, _)| table.selected(*index))
                .map(|(_, &id)| id)
        })
        .collect()
}

fn toggle_with_dependencies(
    tables: &mut [TablePlan],
    plan: &StructurePlan,
    table: usize,
    index: usize,
) {
    let Some(&id) = tables
        .get(table)
        .and_then(|table| table.change_indices.get(index))
    else {
        return;
    };
    let mut selected = selected_changes(tables);
    if selected.remove(&id) {
        for (id, change) in plan.changes.iter().enumerate() {
            if !change.depends_on.iter().all(|dep| selected.contains(dep)) {
                selected.remove(&id);
            }
        }
    } else {
        let mut required = vec![id];
        while let Some(id) = required.pop() {
            if selected.insert(id) {
                required.extend(&plan.changes[id].depends_on);
            }
        }
    }
    for table in tables {
        table.omitted = table
            .change_indices
            .iter()
            .enumerate()
            .filter(|(_, id)| !selected.contains(id))
            .map(|(index, _)| index)
            .collect();
    }
}

/// Progress updates at most every 100ms, and always on completion.
pub(crate) struct ProgressReporter<'a> {
    completed: u64,
    total: Option<u64>,
    last: Option<Instant>,
    callback: &'a mut (dyn FnMut(String) + Send),
}

impl<'a> ProgressReporter<'a> {
    fn new(callback: &'a mut (dyn FnMut(String) + Send)) -> Self {
        Self {
            completed: 0,
            total: None,
            last: None,
            callback,
        }
    }

    fn set_total(&mut self, total: u64) {
        self.total = Some(total);
        self.report("");
    }

    fn advance(&mut self, units: u64, table: &str) {
        self.completed = self.completed.saturating_add(units);
        self.report(table);
    }

    fn report(&mut self, table: &str) {
        let total = self.total.filter(|total| *total >= self.completed);
        if total != Some(self.completed)
            && self
                .last
                .is_some_and(|time| time.elapsed() < Duration::from_millis(100))
        {
            return;
        }
        self.last = Some(Instant::now());
        let units = match total {
            Some(total) => format!("{}/{total}", self.completed),
            None => self.completed.to_string(),
        };
        (self.callback)(format!("{units} · {table}"));
    }
}

pub(crate) fn check_cancel(cancel: &CancelToken) -> AceResult<()> {
    if cancel.is_cancelled() {
        Err(AceError::Cancelled)
    } else {
        Ok(())
    }
}

/// Stop mid-write. If nothing was committed and the target is unchanged, return cancel as-is; otherwise include committed counts.
fn stopped(
    applied: u64,
    table: &str,
    key: Option<String>,
    outcome: Outcome,
    cause: Error,
) -> Error {
    let unchanged = applied == 0
        && matches!(
            outcome,
            Outcome::Stopped | Outcome::RolledBack(_) | Outcome::NotApplied(_)
        );
    if cause.is_cancelled() && unchanged {
        return cause;
    }
    Error::Apply(Box::new(ApplyFailure {
        applied,
        table: table.to_owned(),
        key,
        outcome,
        cause,
    }))
}

/// Failure outside a write transaction.
fn apply_error(applied: u64, table: &str, cause: impl Into<Error>) -> Error {
    stopped(applied, table, None, Outcome::Stopped, cause.into())
}

async fn prepare_target(pair: &Pair, cancel: &CancelToken) -> Result<()> {
    if pair.target_identity != engine::identity(&pair.target, cancel).await? {
        return Err(Note::TargetChanged.into());
    }
    Ok(engine::prepare_session(&pair.target, cancel).await?)
}

fn stable_structure(mut meta: TableMeta) -> TableMeta {
    meta.auto_increment = None;
    meta.create_sql = None;
    meta
}

async fn apply_structure(
    pair: &Pair,
    plan: &StructurePlan,
    selected: &[usize],
    cancel: &CancelToken,
    reporter: &mut ProgressReporter<'_>,
) -> Result<()> {
    let target = &pair.target;
    validate_selection(plan, selected)?;
    prepare_target(pair, cancel).await?;
    if let Some(escapes) = plan.mysql_escapes {
        if escapes != structure::mysql_escapes(target, cancel).await? {
            return Err(Note::TargetSqlModeChanged.into());
        }
    }
    verify_structure_baseline(target, plan, selected, cancel).await?;
    reporter.set_total(selected.len() as u64);
    for (applied, &index) in selected.iter().enumerate() {
        check_cancel(cancel)?;
        let change = &plan.changes[index];
        let sql = change.sql.as_deref().expect("validated selection");
        target.execute(sql, cancel).await.map_err(|error| {
            // If cancelled mid-statement the server may already have run the DDL (MySQL/Oracle implicit commit); report the outcome as unknown.
            let outcome = match error {
                AceError::Cancelled => Outcome::Unknown,
                _ => Outcome::Stopped,
            };
            stopped(applied as u64, &change.table, None, outcome, error.into())
        })?;
        reporter.advance(1, &change.table);
    }
    Ok(())
}

fn validate_selection(plan: &StructurePlan, selected: &[usize]) -> Result<()> {
    let chosen: BTreeSet<_> = selected.iter().copied().collect();
    for &index in selected {
        let change = plan
            .changes
            .get(index)
            .filter(|change| change.sql.is_some())
            .ok_or_else(|| AceError::msg("A selected change cannot be applied"))?;
        if change
            .depends_on
            .iter()
            .any(|dep| *dep >= index || !chosen.contains(dep))
        {
            return Err(Note::SelectRequiredChanges(change.object.clone()).into());
        }
    }
    Ok(())
}

async fn verify_structure_baseline(
    target: &Endpoint,
    plan: &StructurePlan,
    selected: &[usize],
    cancel: &CancelToken,
) -> Result<()> {
    let tables: BTreeSet<_> = selected
        .iter()
        .map(|index| &plan.changes[*index].table)
        .collect();
    let existing = target.tables().await?;
    for table in tables {
        check_cancel(cancel)?;
        let original = plan
            .baseline
            .get(table)
            .ok_or_else(|| AceError::msg(format!("Missing comparison baseline for {table}")))?;
        let latest = if existing.contains(table) {
            Some(stable_structure(
                structure::table_meta(target, table, cancel).await?,
            ))
        } else {
            None
        };
        if original.clone().map(stable_structure) != latest {
            return Err(Note::TargetTableChanged(table.clone()).into());
        }
    }
    Ok(())
}

async fn apply_data(
    pair: &Pair,
    plan: &DataPlan,
    tables: &BTreeSet<&str>,
    mode: Mode,
    commit: Commit,
    cancel: &CancelToken,
    reporter: &mut ProgressReporter<'_>,
) -> Result<()> {
    let target = &pair.target;
    let writes = |name: &str| {
        plan.tables
            .get(name)
            .map_or(0, |summary| summary.writes(mode))
    };
    let ranges: Vec<_> = plan
        .ranges
        .iter()
        .filter(|range| tables.contains(range.name.as_str()) && writes(&range.name) > 0)
        .collect();
    prepare_target(pair, cancel).await?;
    reporter.set_total(ranges.iter().map(|range| writes(&range.name)).sum());
    let mut applied = 0;
    // Write tables in foreign-key order and re-verify each table baseline only once.
    for range in ranges {
        let name = &range.name;
        verify_data_baseline(target, plan, name, cancel)
            .await
            .map_err(|error| apply_error(applied, name, error))?;
        let mut remaining = range.changes.clone();
        let mut writer = None;
        let mut uncommitted = 0;
        let written = async {
            while !remaining.is_empty() {
                check_cancel(cancel)?;
                let mut operations = plan.read_batch(&mut remaining)?;
                if mode == Mode::Insert {
                    operations.retain(|operation| operation.kind == WriteKind::Insert);
                }
                if operations.is_empty() {
                    continue;
                }
                let (statements, keys): (Vec<_>, Vec<_>) = operations
                    .into_iter()
                    .map(|operation| {
                        (
                            BoundStatement {
                                namespace: target.namespace.clone(),
                                table: name.clone(),
                                sql: operation.statement.sql,
                                params: operation.statement.params,
                            },
                            operation.key,
                        )
                    })
                    .unzip();
                let active = match &mut writer {
                    Some(active) => active,
                    None => writer.insert(
                        target
                            .connection
                            .begin_batch_writer()
                            .await
                            .map_err(|error| apply_error(applied, name, error))?,
                    ),
                };
                if let Err(error) = active.apply(&statements, cancel.child()).await {
                    writer = None;
                    return Err(batch_error(applied, name, &keys, error, commit));
                }
                uncommitted += statements.len() as u64;
                reporter.advance(statements.len() as u64, name);
                if commit == Commit::Batch {
                    if let Err(error) = active.checkpoint().await {
                        writer = None;
                        return Err(batch_error(applied, name, &[], error, commit));
                    }
                    applied += std::mem::take(&mut uncommitted);
                }
            }
            if let Some(finished) = writer.take() {
                finished
                    .commit()
                    .await
                    .map_err(|error| batch_error(applied, name, &[], error, commit))?;
                applied += std::mem::take(&mut uncommitted);
            }
            Ok(())
        }
        .await;
        if let Err(error) = written {
            let rollback = match writer {
                Some(unfinished) => Some(unfinished.rollback().await),
                None => None,
            };
            return Err(match (error, rollback) {
                (Error::Apply(mut failure), Some(Err(rollback))) => {
                    failure.outcome = Outcome::RollbackFailed(rollback);
                    Error::Apply(failure)
                }
                (error @ Error::Apply(_), _) => error,
                (cause, rollback) => {
                    let outcome = match rollback {
                        None => Outcome::Stopped,
                        Some(Ok(())) => Outcome::RolledBack(commit),
                        Some(Err(rollback)) => Outcome::RollbackFailed(rollback),
                    };
                    stopped(applied, name, None, outcome, cause)
                }
            });
        }
        if plan
            .tables
            .get(name)
            .is_some_and(|summary| summary.writable[0] > 0)
        {
            let meta = &plan.baselines[name].meta;
            engine::advance_sequences(target, meta, cancel)
                .await
                .map_err(|error| apply_error(applied, name, error))?;
        }
    }
    Ok(())
}

/// Attach the failing row key when known so the error is easier to locate.
fn batch_error(
    applied: u64,
    table: &str,
    keys: &[String],
    error: BatchError,
    commit: Commit,
) -> Error {
    let key = error
        .statement_index
        .and_then(|index| keys.get(index))
        .filter(|key| !key.is_empty())
        .cloned();
    let outcome = if error.outcome_unknown {
        Outcome::Unknown
    } else if error.statement_index.is_some() {
        Outcome::RolledBack(commit)
    } else {
        Outcome::NotApplied(commit)
    };
    stopped(applied, table, key, outcome, error.error.into())
}

async fn verify_data_baseline(
    target: &Endpoint,
    plan: &DataPlan,
    table: &str,
    cancel: &CancelToken,
) -> Result<()> {
    let original = plan
        .baselines
        .get(table)
        .ok_or_else(|| AceError::msg(format!("Missing comparison baseline for {table}")))?;
    let latest = data::target_baseline(target, table, cancel).await?;
    if stable_structure(original.meta.clone()) != stable_structure(latest.meta)
        || original.cascading_updates != latest.cascading_updates
        || original.triggers != latest.triggers
    {
        return Err(Note::TargetTableChanged(table.to_owned()).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_errors_only_include_a_key_when_the_statement_is_known() {
        let keys = ["id = 11".to_owned(), "id = 12".to_owned()];
        let failure_in = |commit, statement_index, outcome_unknown| {
            batch_error(
                3,
                "items",
                &keys,
                BatchError {
                    statement_index,
                    error: AceError::msg("Database error"),
                    outcome_unknown,
                },
                commit,
            )
            .to_string()
        };
        let failure = |statement_index, outcome_unknown| {
            failure_in(Commit::Batch, statement_index, outcome_unknown)
        };
        assert_eq!(
            failure(Some(1), false),
            "3 ✓ · items: Database error (id = 12; batch rolled back) · Recheck target before retrying"
        );
        assert_eq!(
            failure(None, true),
            "3 ✓ · items: Database error (commit outcome unknown) · Recheck target before retrying"
        );
        assert_eq!(
            failure(Some(5), false),
            "3 ✓ · items: Database error (batch rolled back) · Recheck target before retrying"
        );
        assert_eq!(
            failure_in(Commit::Table, Some(0), false),
            "3 ✓ · items: Database error (id = 11; table rolled back) · Recheck target before retrying"
        );
    }

    #[test]
    fn cancelling_reports_committed_rows_unless_nothing_changed() {
        let cancelled = || Error::from(AceError::Cancelled);
        let rolled_back = Outcome::RolledBack(Commit::Table);
        assert!(stopped(0, "items", None, rolled_back, cancelled()).is_cancelled());
        assert_eq!(
            stopped(2000, "items", None, Outcome::Stopped, cancelled()).to_string(),
            "2000 ✓ · items: cancelled · Recheck target before retrying"
        );
        assert!(matches!(
            stopped(0, "items", None, Outcome::Unknown, cancelled()),
            Error::Apply(_)
        ));
    }

    #[test]
    fn toggling_a_change_follows_its_dependencies() {
        let change = |table: &str, depends_on: Vec<usize>| Change {
            table: table.into(),
            object: table.into(),
            kind: ChangeKind::Create,
            sql: Some(format!("CREATE {table}")),
            destructive: false,
            depends_on,
            note: None,
        };
        let plan = StructurePlan {
            changes: vec![change("parent", vec![]), change("child", vec![0])],
            baseline: BTreeMap::new(),
            mysql_escapes: None,
        };
        let mut tables = structure_tables(&["child".into(), "parent".into()], &plan);
        let [child, parent] = [0, 1];
        toggle_with_dependencies(&mut tables, &plan, parent, 0);
        assert!(!tables[parent].selected(0) && !tables[child].selected(0));
        toggle_with_dependencies(&mut tables, &plan, child, 0);
        assert!(tables[parent].selected(0) && tables[child].selected(0));
    }
}
