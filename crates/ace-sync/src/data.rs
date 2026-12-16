mod digest;
mod key;

use crate::data_plan::{DataPlan, DataPlanBuilder, TableWriter, WriteKind};
use crate::engine::{self, Family};
use crate::{
    check_cancel, structure, DataBaseline, Endpoint, Error, Mode, Note, ProgressReporter, Result,
    Statement,
};
use ace_core::{AceError, AceResult, Value};
use ace_driver::{CancelToken, ColumnMeta, Dialect, Row, TableMeta};
use key::{decode_hex, Decimal, KeyPart};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

const INITIAL_PAGE_ROWS: usize = 256;
const MAX_PAGE_ROWS: usize = 4096;
const PAGE_TARGET_BYTES: usize = 4 * 1024 * 1024;
const MAX_DECLARED_PAGE_BYTES: usize = 32 * 1024 * 1024;

pub(crate) async fn compare(
    source: &Endpoint,
    target: &Endpoint,
    tables: &[String],
    mode: Mode,
    cancel: &CancelToken,
    progress: &mut ProgressReporter<'_>,
) -> Result<DataPlan> {
    let (source_tables, target_tables) = tokio::try_join!(source.tables(), target.tables())?;
    let names = if tables.is_empty() {
        source_tables.union(&target_tables).cloned().collect()
    } else {
        tables.iter().cloned().collect::<BTreeSet<_>>()
    };

    let mut work = Vec::new();
    let mut baseline_by_table = BTreeMap::new();
    let mut builder = DataPlanBuilder::default();
    let mut rows = 0u64;
    for name in names {
        check_cancel(cancel)?;
        if !source_tables.contains(&name) || !target_tables.contains(&name) {
            builder.skip(&name, Note::TableMissing);
            continue;
        }
        let (left, baseline) = tokio::join!(
            structure::table_meta(source, &name, cancel),
            target_baseline(target, &name, cancel),
        );
        let (left, baseline) = (left?, baseline?);
        match Table::prepare(source, target, &left, &baseline, cancel).await {
            Ok(table) => {
                let (left_count, right_count) = tokio::join!(
                    source
                        .connection
                        .count_rows(&source.namespace, &name, None, cancel.child()),
                    target
                        .connection
                        .count_rows(&target.namespace, &name, None, cancel.child()),
                );
                let (left_count, right_count) = (left_count?, right_count?);
                rows = rows.saturating_add(left_count).saturating_add(right_count);
                baseline_by_table.insert(name, baseline);
                work.push((table, left_count, right_count));
            }
            Err(Error::Note(note)) => builder.skip(&name, note),
            Err(error) => return Err(error),
        }
    }
    progress.set_total(rows);
    for (table, left_count, right_count) in &work {
        check_cancel(cancel)?;
        let mut writer = builder.begin_table(&table.name)?;
        match compare_rows(
            table,
            source,
            target,
            (*left_count, *right_count),
            cancel,
            progress,
            &mut writer,
        )
        .await
        {
            Ok(()) => {
                writer.record_equal_rows(*left_count)?;
                writer.commit()?;
            }
            Err(Error::Note(note)) => {
                writer.discard()?;
                builder.skip(&table.name, note);
            }
            Err(error) => return Err(error),
        }
    }
    let mut plan = builder.finish(baseline_by_table);
    order_by_foreign_keys(&mut plan, &work, mode);
    Ok(plan)
}

/// Writes run in foreign-key order; multi-table cycles are blocked during compare so apply does not fail halfway.
fn order_by_foreign_keys(plan: &mut DataPlan, work: &[(Table, u64, u64)], mode: Mode) {
    let parents: HashMap<_, _> = work
        .iter()
        .map(|(table, ..)| (table.name.as_str(), table.parents.as_slice()))
        .collect();
    let nodes: Vec<_> = plan
        .ranges
        .iter()
        .map(|range| Dependency {
            name: &range.name,
            parents: parents
                .get(range.name.as_str())
                .copied()
                .unwrap_or_default(),
            pending: plan
                .tables
                .get(&range.name)
                .is_some_and(|summary| summary.writes(mode) > 0),
        })
        .collect();
    let (order, cyclic) = order_by_dependencies(&nodes);
    let mut ranges: Vec<_> = std::mem::take(&mut plan.ranges)
        .into_iter()
        .map(Some)
        .collect();
    for &index in &cyclic {
        if let Some(summary) = ranges[index]
            .as_ref()
            .and_then(|range| plan.tables.get_mut(&range.name))
        {
            summary.blocked = Some(Note::CircularForeignKeys);
        }
    }
    plan.ranges = order
        .into_iter()
        .chain(cyclic)
        .filter_map(|index| ranges[index].take())
        .collect();
}

struct Dependency<'a> {
    name: &'a str,
    parents: &'a [String],
    pending: bool,
}

/// Order only among parent tables that still need writes; self-references are allowed. Returns (execution order, nodes in a cycle).
fn order_by_dependencies(nodes: &[Dependency<'_>]) -> (Vec<usize>, Vec<usize>) {
    let mut waiting: Vec<_> = (0..nodes.len()).collect();
    let mut order = Vec::with_capacity(waiting.len());
    while !waiting.is_empty() {
        let ready = waiting.iter().position(|&index| {
            let node = &nodes[index];
            !node.pending
                || node.parents.iter().all(|parent| {
                    parent == node.name
                        || !waiting
                            .iter()
                            .any(|&other| nodes[other].pending && nodes[other].name == parent)
                })
        });
        match ready {
            Some(position) => order.push(waiting.remove(position)),
            None => break,
        }
    }
    (order, waiting)
}

struct Table {
    name: String,
    family: Family,
    columns: Vec<Column>,
    keys: Vec<usize>,
    parents: Vec<String>,
    update_has_side_effects: bool,
    trigger_events: BTreeSet<String>,
}

impl Table {
    async fn prepare(
        source: &Endpoint,
        target: &Endpoint,
        left: &TableMeta,
        baseline: &DataBaseline,
        cancel: &CancelToken,
    ) -> Result<Self> {
        let right = &baseline.meta;
        let family = source.family();
        if family == Family::Mysql
            && ![left, right].iter().all(|meta| {
                meta.engine
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case("InnoDB"))
            })
        {
            return Err(Note::InnoDbRequired.into());
        }
        // ON CONFLICT REPLACE silently deletes target rows on unique conflicts, which cannot be detected before writing.
        if family == Family::Sqlite
            && right
                .create_sql
                .as_deref()
                .is_some_and(|sql| engine::sqlite_ddl_has_keyword(sql, "ON CONFLICT"))
        {
            return Err(Note::SqliteOnConflict.into());
        }
        if left.columns.len() != right.columns.len() {
            return Err(Note::ColumnsDiffer.into());
        }
        let target_by_name: HashMap<_, _> = right
            .columns
            .iter()
            .map(|column| (column.name.as_str(), column))
            .collect();
        let mut columns = Vec::new();
        for column in &left.columns {
            let Some(other) = target_by_name.get(column.name.as_str()) else {
                return Err(Note::ColumnMissing(column.name.clone()).into());
            };
            if column.full_type != other.full_type
                || column.nullable != other.nullable
                || column.charset != other.charset
                || column.collation != other.collation
            {
                return Err(Note::ColumnDefinition(column.name.clone()).into());
            }
            let mut compatible = Column::new(family, column)?;
            compatible.on_update = other
                .extra
                .as_deref()
                .is_some_and(|extra| extra.to_ascii_uppercase().contains("ON UPDATE"));
            columns.push(compatible);
        }
        // A SQLite single-column INTEGER PRIMARY KEY is a rowid alias and is never null, even though table_info reports it nullable.
        if family == Family::Sqlite {
            let primary: Vec<_> = left
                .columns
                .iter()
                .filter(|column| column.primary_key)
                .collect();
            if let [key] = primary.as_slice() {
                if key.data_type.eq_ignore_ascii_case("INTEGER") {
                    if let Some(column) = columns.iter_mut().find(|column| column.name == key.name)
                    {
                        column.nullable = false;
                    }
                }
            }
        }
        let oracle_collations = if family == Family::Oracle {
            let left = oracle_column_options(source, left, cancel).await?;
            let right = oracle_column_options(target, right, cancel).await?;
            if left != right {
                return Err(Note::OracleColumnOptions.into());
            }
            for column in &mut columns {
                let options = left
                    .get(&column.name)
                    .ok_or_else(|| AceError::msg("Missing Oracle column options"))?;
                column.generated = options.virtual_column;
                column.generated_always = options.generated_always;
            }
            left
        } else {
            HashMap::new()
        };
        let keys = choose_keys(family, left, right, &columns, &oracle_collations)
            .ok_or(Note::NoUniqueKey)?;

        if family == Family::Mysql && keys.iter().any(|&i| columns[i].kind == DataKind::Text) {
            let left = source.connection.server_info().await?;
            let right = target.connection.server_info().await?;
            if left.version != right.version || left.engine_name != right.engine_name {
                return Err(Note::MysqlCharacterKeys.into());
            }
        }
        if family == Family::Oracle
            && keys.iter().any(|&i| {
                oracle_collations
                    .get(&columns[i].name)
                    .is_some_and(|options| options.collation.as_deref() == Some("USING_NLS_COMP"))
            })
        {
            for endpoint in [source, target] {
                let settings = endpoint
                    .execute(
                        "SELECT value FROM SYS.NLS_SESSION_PARAMETERS WHERE parameter = 'NLS_COMP'",
                        cancel,
                    )
                    .await?;
                if settings
                    .first()
                    .and_then(|row| row.first())
                    .and_then(Value::as_str)
                    != Some("BINARY")
                {
                    return Err(Note::OracleCharacterKeys.into());
                }
            }
        }
        if family == Family::Postgres && keys.iter().any(|&i| columns[i].kind == DataKind::Text) {
            for (endpoint, table) in [(source, left), (target, right)] {
                let loose =
                    postgres_nondeterministic_columns(endpoint, &table.name, cancel).await?;
                if keys.iter().any(|&i| loose.contains(&columns[i].name)) {
                    return Err(Note::PostgresCollation.into());
                }
            }
        }
        let update_has_side_effects = baseline.cascading_updates;
        let trigger_events = baseline
            .triggers
            .iter()
            .flat_map(|trigger| trigger.event.split_ascii_whitespace())
            .map(str::to_ascii_uppercase)
            .collect();
        let parents = right
            .foreign_keys
            .iter()
            .filter(|key| {
                key.ref_database
                    .as_deref()
                    .is_none_or(|schema| schema == target.namespace)
            })
            .map(|key| key.ref_table.clone())
            .collect();
        Ok(Self {
            name: left.name.clone(),
            family,
            columns,
            keys,
            parents,
            update_has_side_effects,
            trigger_events,
        })
    }
}

/// Non-deterministic collations since PG 12 (e.g. case-insensitive ICU) make unique constraints treat different bytes as equal, which conflicts with byte-wise key compare.
/// Read collisdeterministic via to_jsonb: older versions without that column return empty, so no version branching is needed.
async fn postgres_nondeterministic_columns(
    endpoint: &Endpoint,
    table: &str,
    cancel: &CancelToken,
) -> Result<HashSet<String>> {
    let rows = endpoint
        .query_table(
            "SELECT a.attname::text FROM pg_attribute a
             JOIN pg_class c ON c.oid = a.attrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_collation co ON co.oid = a.attcollation
             WHERE n.nspname = $1::text AND c.relname = $2::text AND a.attnum > 0
               AND to_jsonb(co) ->> 'collisdeterministic' = 'false'",
            table,
            cancel,
        )
        .await?;
    Ok(rows
        .iter()
        .filter_map(|row| row.first().and_then(Value::as_str).map(str::to_owned))
        .collect())
}

#[derive(Debug, PartialEq, Eq)]
struct OracleColumnOptions {
    collation: Option<String>,
    virtual_column: bool,
    generated_always: bool,
}

async fn oracle_column_options(
    endpoint: &Endpoint,
    table: &TableMeta,
    cancel: &CancelToken,
) -> Result<HashMap<String, OracleColumnOptions>> {
    let result = endpoint
        .query_table(
            "SELECT c.column_name, c.collation, c.virtual_column, i.generation_type
             FROM SYS.ALL_TAB_COLS c LEFT JOIN SYS.ALL_TAB_IDENTITY_COLS i
             ON c.owner = i.owner AND c.table_name = i.table_name AND c.column_name = i.column_name
             WHERE c.owner = :1 AND c.table_name = :2 AND c.user_generated = 'YES'",
            &table.name,
            cancel,
        )
        .await;
    let rows = match result {
        Ok(rows) => rows,
        Err(AceError::Query(message)) if message.contains("ORA-00904") => {
            return Err(Note::OracleCollation.into());
        }
        Err(error) => return Err(error.into()),
    };
    rows.into_iter()
        .map(|row| {
            let name = row.first().and_then(Value::as_str).ok_or_else(|| {
                AceError::msg("Oracle column metadata did not include a column name")
            })?;
            Ok((
                name.to_owned(),
                OracleColumnOptions {
                    collation: row.get(1).and_then(Value::as_str).map(str::to_owned),
                    virtual_column: row.get(2).and_then(Value::as_str) == Some("YES"),
                    generated_always: row.get(3).and_then(Value::as_str) == Some("ALWAYS"),
                },
            ))
        })
        .collect()
}

pub(crate) async fn target_baseline(
    target: &Endpoint,
    table: &str,
    cancel: &CancelToken,
) -> AceResult<DataBaseline> {
    let meta = structure::table_meta(target, table, cancel).await?;
    let cascading_updates = engine::cascading_updates(target, table, cancel).await?;
    let triggers = engine::triggers(target, table, cancel).await?;
    Ok(DataBaseline {
        meta,
        cascading_updates,
        triggers,
    })
}

fn choose_keys(
    family: Family,
    source: &TableMeta,
    target: &TableMeta,
    columns: &[Column],
    oracle_options: &HashMap<String, OracleColumnOptions>,
) -> Option<Vec<usize>> {
    let candidates = |meta: &TableMeta| {
        let mut indexes = Vec::new();
        let primary: BTreeSet<_> = meta
            .columns
            .iter()
            .filter(|column| column.primary_key)
            .map(|column| column.name.clone())
            .collect();
        if !primary.is_empty() {
            indexes.push((true, primary));
        }
        for index in &meta.indexes {
            if !index.unique
                || index.columns.is_empty()
                || index
                    .columns
                    .iter()
                    .any(|column| column.sub_part.is_some() || column.name.is_empty())
            {
                continue;
            }
            indexes.push((
                index.primary,
                index
                    .columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect(),
            ));
        }
        indexes
    };
    let target_indexes = candidates(target);
    let mut source_indexes = candidates(source);
    source_indexes.sort_by_key(|(primary, keys)| (!primary, keys.len()));
    source_indexes.into_iter().find_map(|(_, names)| {
        if !target_indexes.iter().any(|(_, target)| *target == names) {
            return None;
        }
        let ordered = indexed_key_order(source, target, &names);
        ordered
            .into_iter()
            .map(|name| {
                columns.iter().position(|column| {
                    column.name == name
                        && !column.nullable
                        && match column.kind {
                            DataKind::Integer | DataKind::Decimal | DataKind::Bytes => true,
                            DataKind::Text => match family {
                                Family::Mysql => {
                                    column.collation.is_some() && column.character_length.is_some()
                                }
                                Family::Oracle => {
                                    !column.long_oracle_text()
                                        && oracle_options.get(name).is_some_and(|options| {
                                            matches!(
                                                options.collation.as_deref(),
                                                Some("BINARY" | "USING_NLS_COMP")
                                            )
                                        })
                                }
                                Family::Postgres | Family::Sqlite => true,
                            },
                            DataKind::Float
                            | DataKind::Temporal
                            | DataKind::Boolean
                            | DataKind::Dynamic => false,
                        }
                })
            })
            .collect()
    })
}

fn indexed_key_order<'a>(
    source: &'a TableMeta,
    target: &'a TableMeta,
    names: &'a BTreeSet<String>,
) -> Vec<&'a str> {
    fn ordered_indexes<'a>(meta: &'a TableMeta, names: &BTreeSet<String>) -> Vec<Vec<&'a str>> {
        meta.indexes
            .iter()
            .filter(|index| {
                index.unique
                    && index.columns.len() == names.len()
                    && index.columns.first().is_some_and(|first| {
                        index.columns.iter().all(|column| {
                            column.sub_part.is_none()
                                && column.descending == first.descending
                                && names.contains(&column.name)
                        })
                    })
            })
            .map(|index| {
                index
                    .columns
                    .iter()
                    .map(|column| column.name.as_str())
                    .collect()
            })
            .collect()
    }

    let self_referential = target
        .foreign_keys
        .iter()
        .any(|key| key.ref_table == target.name);
    if names.len() > 1 && !self_referential {
        let target_orders = ordered_indexes(target, names);
        if let Some(order) = ordered_indexes(source, names)
            .into_iter()
            .find(|order| target_orders.contains(order))
        {
            return order;
        }
    }
    names.iter().map(String::as_str).collect()
}

/// Merge two key-ordered streams: when only one side remains it drains first; finish when both are empty.
fn merge_order<T: Ord>(left: Option<T>, right: Option<T>) -> Option<Ordering> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.cmp(&right)),
        (Some(_), None) => Some(Ordering::Less),
        (None, Some(_)) => Some(Ordering::Greater),
        (None, None) => None,
    }
}

fn integer(value: &Value) -> Option<i128> {
    match value {
        Value::I64(value) => Some(i128::from(*value)),
        Value::U64(value) => Some(i128::from(*value)),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DataKind {
    Integer,
    Decimal,
    Float,
    Text,
    Bytes,
    Temporal,
    Boolean,
    /// SQLite columns without a fixed type: read and write the storage class as-is.
    Dynamic,
}

struct Column {
    name: String,
    family: Family,
    kind: DataKind,
    /// PostgreSQL bind parameters are sent as text and CAST to this type.
    cast_type: String,
    nullable: bool,
    precision: Option<u32>,
    scale: Option<u32>,
    collation: Option<String>,
    character_length: Option<u64>,
    projection_bytes: usize,
    generated: bool,
    generated_always: bool,
    on_update: bool,
}

impl Column {
    fn new(family: Family, meta: &ColumnMeta) -> Result<Self> {
        let data_type = meta.data_type.to_ascii_uppercase();
        let kind = match (family, data_type.as_str()) {
            (
                Family::Mysql,
                "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" | "INTEGER" | "BIGINT",
            )
            | (Family::Postgres, "SMALLINT" | "INTEGER" | "BIGINT") => DataKind::Integer,
            (Family::Mysql | Family::Postgres, "DECIMAL" | "NUMERIC")
            | (Family::Oracle, "NUMBER" | "FLOAT") => DataKind::Decimal,
            (Family::Mysql, "FLOAT" | "DOUBLE" | "REAL")
            | (Family::Oracle, "BINARY_FLOAT" | "BINARY_DOUBLE")
            | (Family::Postgres, "REAL" | "DOUBLE PRECISION") => DataKind::Float,
            (
                Family::Mysql,
                "CHAR" | "VARCHAR" | "TINYTEXT" | "TEXT" | "MEDIUMTEXT" | "LONGTEXT" | "ENUM"
                | "SET",
            )
            | (Family::Oracle, "CHAR" | "VARCHAR2")
            | (Family::Postgres, "CHARACTER" | "CHARACTER VARYING" | "TEXT" | "UUID") => {
                DataKind::Text
            }
            (
                Family::Mysql,
                "BINARY" | "VARBINARY" | "TINYBLOB" | "BLOB" | "MEDIUMBLOB" | "LONGBLOB",
            )
            | (Family::Oracle, "RAW")
            | (Family::Postgres, "BYTEA") => DataKind::Bytes,
            (Family::Mysql, "DATE" | "DATETIME" | "TIMESTAMP")
            | (Family::Oracle, "DATE")
            | (
                Family::Postgres,
                "DATE"
                | "TIMESTAMP WITHOUT TIME ZONE"
                | "TIMESTAMP WITH TIME ZONE"
                | "TIME WITHOUT TIME ZONE",
            ) => DataKind::Temporal,
            (Family::Oracle, kind)
                if kind.starts_with("TIMESTAMP") && !kind.contains("TIME ZONE") =>
            {
                DataKind::Temporal
            }
            (Family::Postgres, "BOOLEAN") => DataKind::Boolean,
            (Family::Sqlite, declared) => sqlite_kind(declared),
            _ => {
                return Err(Note::ColumnType {
                    column: meta.name.clone(),
                    definition: meta.full_type.clone(),
                }
                .into())
            }
        };
        let extra = meta.extra.as_deref().unwrap_or_default();
        let generated = extra.contains("VIRTUAL GENERATED")
            || extra.contains("STORED GENERATED")
            || extra == "generated";
        let cast_type = match meta.data_type.as_str() {
            // character without a length is character(1) and truncates.
            "character" => "bpchar".to_owned(),
            other => other.to_owned(),
        };
        Ok(Self {
            name: meta.name.clone(),
            family,
            kind,
            cast_type,
            nullable: meta.nullable,
            precision: meta.numeric_precision,
            scale: meta.numeric_scale,
            collation: meta.collation.clone(),
            character_length: meta.character_maximum_length,
            projection_bytes: declared_projection_bytes(
                kind,
                &data_type,
                &meta.full_type,
                meta.character_maximum_length,
            ),
            generated,
            generated_always: extra == "identity always",
            on_update: false,
        })
    }

    /// Oracle text longer than 500 characters cannot be compared as RAW, so it is hashed instead and cannot be used as a key.
    fn long_oracle_text(&self) -> bool {
        self.family == Family::Oracle
            && self.kind == DataKind::Text
            && self.character_length.is_none_or(|length| length > 500)
    }

    fn projection(&self, dialect: &dyn Dialect) -> String {
        let name = dialect.quote_ident(&self.name);
        match (self.family, self.kind) {
            (Family::Mysql, DataKind::Text) => format!("CONVERT({name} USING utf8mb4)"),
            (Family::Mysql, DataKind::Bytes) => format!("HEX({name})"),
            (Family::Oracle, DataKind::Bytes) => format!("RAWTOHEX({name})"),
            _ => name,
        }
    }

    /// Key expression used for ordering and paging: text keys compare by bytes, matching in-memory merge order.
    fn key_expr(&self, dialect: &dyn Dialect) -> String {
        let name = dialect.quote_ident(&self.name);
        if self.kind != DataKind::Text {
            return name;
        }
        match self.family {
            Family::Mysql => {
                if self
                    .collation
                    .as_deref()
                    .is_some_and(|collation| collation.contains("_0900_"))
                {
                    format!("WEIGHT_STRING({name})")
                } else {
                    let length = self.character_length.unwrap_or_default();
                    format!("WEIGHT_STRING({name} AS CHAR({length}))")
                }
            }
            Family::Oracle => oracle_text_bytes(&name),
            Family::Postgres => format!("convert_to({name}::text, 'UTF8')"),
            Family::Sqlite => format!("{name} COLLATE BINARY"),
        }
    }

    fn key_projection(&self, expression: &str) -> String {
        if !matches!(self.kind, DataKind::Text | DataKind::Bytes) {
            return expression.into();
        }
        match self.family {
            Family::Mysql => format!("HEX({expression})"),
            Family::Oracle => format!("RAWTOHEX({expression})"),
            Family::Postgres => format!("encode({expression}, 'hex')"),
            Family::Sqlite => format!("hex({expression})"),
        }
    }

    fn bound_value(&self, bind: &str) -> String {
        match (self.family, self.kind) {
            (Family::Mysql, DataKind::Decimal) => {
                let precision = self.precision.unwrap_or(65);
                let scale = self.scale.unwrap_or_default();
                format!("CAST({bind} AS DECIMAL({precision},{scale}))")
            }
            (Family::Oracle, DataKind::Decimal) => {
                format!("TO_NUMBER(REPLACE({bind}, '.', SUBSTR(TO_CHAR(0, 'FM0D0'), 2, 1)))")
            }
            (Family::Postgres, _) => format!("CAST({bind}::text AS {})", self.cast_type),
            _ => bind.into(),
        }
    }

    /// Bind text and binary keys as bytes and compare them with key_expr's byte-order expression.
    fn key_bound(&self, bind: &str) -> String {
        if !matches!(self.kind, DataKind::Text | DataKind::Bytes) {
            return self.bound_value(bind);
        }
        match self.family {
            Family::Mysql | Family::Oracle => bind.into(),
            Family::Postgres => format!("CAST({bind}::text AS bytea)"),
            Family::Sqlite => format!("CAST({bind} AS TEXT)"),
        }
    }

    /// Optimistic concurrency predicate: the target row still equals the old values read during compare.
    fn equals_old(&self, name: &str, bind: &str) -> String {
        match (self.family, self.kind) {
            (Family::Mysql, DataKind::Text) => {
                format!("CAST(CONVERT({name} USING utf8mb4) AS BINARY) = CAST({bind} AS BINARY)")
            }
            (Family::Oracle, DataKind::Text) if self.long_oracle_text() => {
                format!("STANDARD_HASH({name}, 'SHA256') = STANDARD_HASH({bind}, 'SHA256')")
            }
            (Family::Oracle, DataKind::Text) => {
                format!("{} = {}", oracle_text_bytes(name), oracle_text_bytes(bind))
            }
            (Family::Sqlite, _) => format!("{name} = {bind} COLLATE BINARY"),
            _ => format!("{name} = {bind}"),
        }
    }

    fn parse_data(&self, value: Value) -> Result<Value> {
        if value.is_null() {
            return Ok(value);
        }
        match (self.kind, value) {
            (DataKind::Decimal, value) => {
                Decimal::read(&value)?;
                Ok(Value::String(value.to_string()))
            }
            (DataKind::Bytes, value @ Value::Bytes(_)) => Ok(value),
            (DataKind::Bytes, value) => Ok(Value::Bytes(decode_hex(&value)?)),
            (DataKind::Text, value @ Value::String(_))
            | (DataKind::Integer, value @ (Value::I64(_) | Value::U64(_)))
            | (DataKind::Boolean, value @ Value::Bool(_))
            | (
                DataKind::Temporal,
                value @ (Value::Date(_) | Value::DateTime(_) | Value::Time(_)),
            )
            | (DataKind::Dynamic, value @ (Value::I64(_) | Value::String(_) | Value::Bytes(_))) => {
                Ok(value)
            }
            (DataKind::Float | DataKind::Dynamic, Value::F64(value)) if value.is_finite() => {
                Ok(Value::F64(value))
            }
            _ => Err(Note::ColumnValue(self.name.clone()).into()),
        }
    }

    fn compare_values(&self, left: &Value, right: &Value) -> bool {
        if left == right {
            return true;
        }
        if self.kind == DataKind::Decimal && !left.is_null() && !right.is_null() {
            return Decimal::read(left).ok() == Decimal::read(right).ok();
        }
        match (left, right) {
            (Value::U64(left), Value::I64(right)) | (Value::I64(right), Value::U64(left)) => {
                u64::try_from(*right).ok() == Some(*left)
            }
            _ => false,
        }
    }
}

/// Classify SQLite by declared-type affinity; only integer and text affinities may be keys.
fn sqlite_kind(declared: &str) -> DataKind {
    if declared.contains("INT") {
        DataKind::Integer
    } else if ["CHAR", "CLOB", "TEXT"]
        .iter()
        .any(|affinity| declared.contains(affinity))
    {
        DataKind::Text
    } else {
        DataKind::Dynamic
    }
}

fn oracle_text_bytes(expression: &str) -> String {
    format!("SYS.UTL_I18N.STRING_TO_RAW({expression}, 'AL32UTF8')")
}

struct Key {
    parts: Vec<KeyPart>,
    values: Vec<Value>,
}

struct Record {
    parts: Vec<KeyPart>,
    data: Row,
}

struct Reader<'a> {
    endpoint: &'a Endpoint,
    table: &'a Table,
    key_columns: Vec<&'a Column>,
    key_exprs: Vec<String>,
    select: String,
    order: String,
    rows: VecDeque<Record>,
    cursor: Option<Key>,
    page_rows: usize,
    max_page_rows: usize,
    read: u64,
    expected: u64,
    finished: bool,
}

impl<'a> Reader<'a> {
    fn new(endpoint: &'a Endpoint, table: &'a Table, expected: u64) -> Self {
        let dialect = endpoint.connection.dialect();
        let name = dialect.qualified_name(Some(&endpoint.namespace), &table.name);
        let key_columns: Vec<_> = table.keys.iter().map(|&i| &table.columns[i]).collect();
        let key_exprs: Vec<_> = key_columns
            .iter()
            .map(|column| column.key_expr(dialect.as_ref()))
            .collect();
        let selection = table
            .columns
            .iter()
            .map(|column| column.projection(dialect.as_ref()))
            .chain(
                key_columns
                    .iter()
                    .zip(&key_exprs)
                    .map(|(column, expr)| column.key_projection(expr)),
            )
            .enumerate()
            .map(|(index, expr)| format!("{expr} AS ace_sync_col_{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let order = key_exprs.join(", ");
        let row_bytes = declared_row_bytes(&table.columns, &key_columns);
        let max_page_rows = (MAX_DECLARED_PAGE_BYTES / row_bytes).clamp(1, MAX_PAGE_ROWS);
        Self {
            endpoint,
            table,
            key_columns,
            key_exprs,
            select: format!("SELECT {selection} FROM {name}"),
            order,
            rows: VecDeque::new(),
            cursor: None,
            page_rows: (PAGE_TARGET_BYTES / row_bytes).clamp(1, INITIAL_PAGE_ROWS),
            max_page_rows,
            read: 0,
            expected,
            finished: false,
        }
    }

    fn resume(&mut self, position: digest::Position) {
        self.read = position.rows;
        self.cursor = position.id.map(|id| Key {
            parts: vec![KeyPart::Integer(id)],
            values: vec![digest::bind_id(id)],
        });
    }

    fn needs_page(&self) -> bool {
        self.rows.is_empty() && !self.finished
    }

    async fn read_page(&mut self, cancel: &CancelToken) -> Result<u64> {
        let dialect = self.endpoint.connection.dialect();
        let family = self.endpoint.family();
        let columns = &self.table.columns;
        let key_columns = &self.key_columns;
        let mut binds = Bindings::new(family);
        let predicate = self.cursor.as_ref().map_or_else(String::new, |cursor| {
            let mut alternatives = Vec::new();
            for last in 0..key_columns.len() {
                let mut terms = Vec::new();
                for i in 0..=last {
                    let marker = binds.push(&cursor.values[i]);
                    let bind = key_columns[i].key_bound(&marker);
                    let op = if i == last { ">" } else { "=" };
                    terms.push(format!("{} {op} {bind}", self.key_exprs[i]));
                }
                alternatives.push(format!("({})", terms.join(" AND ")));
            }
            format!(" WHERE {}", alternatives.join(" OR "))
        });
        let page_limit = if family == Family::Mysql {
            // Bind the page size so the first and later pages both return numeric/temporal types via the MySQL binary protocol.
            format!("LIMIT {}", binds.push(&Value::U64(self.page_rows as u64)))
        } else {
            dialect.limit_offset(self.page_rows, 0)
        };
        let sql = format!(
            "{}{predicate} ORDER BY {} {page_limit}",
            self.select, self.order,
        );
        let rows = self.endpoint.query(&sql, &binds.params, cancel).await?;
        let row_count = rows.len();
        self.finished = row_count < self.page_rows;
        let units = row_count as u64;
        self.read = self.read.saturating_add(units);
        if self.read > self.expected || (self.finished && self.read != self.expected) {
            return Err(Note::KeyMissingRows.into());
        }
        let mut bytes = 0;
        for (index, mut row) in rows.into_iter().enumerate() {
            check_cancel(cancel)?;
            if row.len() != columns.len() + key_columns.len() {
                return Err(AceError::msg("Data query returned an unexpected column count").into());
            }
            bytes += estimated_row_bytes(&row);
            let key_values = row.split_off(columns.len());
            let Key { parts, values } = parse_key(key_columns, key_values)?;
            let previous = self
                .rows
                .back()
                .map(|record| &record.parts)
                .or_else(|| self.cursor.as_ref().map(|key| &key.parts));
            if previous.is_some_and(|previous| previous.as_slice() >= parts.as_slice()) {
                return Err(Note::KeyOrder.into());
            }
            if index + 1 == row_count {
                self.cursor = Some(Key {
                    parts: parts.clone(),
                    values,
                });
            }
            let data = columns
                .iter()
                .zip(row)
                .map(|(column, value)| column.parse_data(value))
                .collect::<Result<_>>()?;
            self.rows.push_back(Record { parts, data });
        }
        self.page_rows = next_page_rows(self.page_rows, row_count, bytes, self.max_page_rows);
        Ok(units)
    }
}

fn declared_projection_bytes(
    kind: DataKind,
    data_type: &str,
    full_type: &str,
    character_length: Option<u64>,
) -> usize {
    let length = match data_type {
        "TINYTEXT" | "TINYBLOB" => u64::from(u8::MAX),
        "TEXT" | "BLOB" => u64::from(u16::MAX),
        "MEDIUMTEXT" | "MEDIUMBLOB" => (1 << 24) - 1,
        "LONGTEXT" | "LONGBLOB" => u64::from(u32::MAX),
        "ENUM" | "SET" => character_length.unwrap_or(0).max(full_type.len() as u64),
        "RAW" => full_type
            .split_once('(')
            .and_then(|(_, length)| length.strip_suffix(')'))
            .and_then(|length| length.parse().ok())
            .unwrap_or(32_767),
        _ => character_length.unwrap_or(u64::from(u16::MAX)),
    };
    let bytes = match kind {
        DataKind::Text => length.saturating_mul(4),
        DataKind::Bytes => length.saturating_mul(2),
        DataKind::Decimal => 160,
        _ => 0,
    };
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

fn declared_row_bytes(columns: &[Column], keys: &[&Column]) -> usize {
    let values = columns.iter().map(|column| {
        column
            .projection_bytes
            .saturating_add(std::mem::size_of::<Value>())
    });
    let key_values = keys.iter().map(|column| {
        // For text keys also read the collation weight and encode it as hex.
        let expansion = match (column.family, column.kind) {
            (Family::Mysql, DataKind::Text) => 64,
            (_, DataKind::Text) => 2,
            _ => 1,
        };
        column
            .projection_bytes
            .saturating_mul(expansion)
            .saturating_add(std::mem::size_of::<Value>() + std::mem::size_of::<KeyPart>())
    });
    values
        .chain(key_values)
        .fold(std::mem::size_of::<Record>(), usize::saturating_add)
}

fn estimated_row_bytes(row: &Row) -> usize {
    std::mem::size_of::<Record>()
        + row
            .iter()
            .map(|value| {
                std::mem::size_of::<Value>()
                    + match value {
                        Value::String(value) => value.len(),
                        Value::Bytes(value) => value.len(),
                        _ => 0,
                    }
            })
            .sum::<usize>()
}

fn next_page_rows(page_rows: usize, row_count: usize, bytes: usize, max_page_rows: usize) -> usize {
    let row_bytes = bytes.div_ceil(row_count.max(1)).max(1);
    (PAGE_TARGET_BYTES / row_bytes).clamp(1, max_page_rows.min(page_rows * 4))
}

fn parse_key(columns: &[&Column], values: Row) -> Result<Key> {
    let mut key = Key {
        parts: Vec::with_capacity(columns.len()),
        values: Vec::with_capacity(columns.len()),
    };
    for (column, value) in columns.iter().zip(values) {
        if value.is_null() {
            return Err(Note::KeyNull.into());
        }
        match column.kind {
            DataKind::Text | DataKind::Bytes => {
                let value = decode_hex(&value)?;
                key.parts.push(KeyPart::Bytes(value.clone()));
                key.values.push(Value::Bytes(value));
            }
            DataKind::Decimal => {
                key.parts.push(KeyPart::Number(Decimal::read(&value)?));
                key.values.push(Value::String(value.to_string()));
            }
            DataKind::Integer => {
                let integer = integer(&value).ok_or(Note::KeyValue)?;
                key.parts.push(KeyPart::Integer(integer));
                key.values.push(value);
            }
            _ => return Err(Note::KeyValue.into()),
        }
    }
    Ok(key)
}

async fn compare_rows(
    table: &Table,
    source: &Endpoint,
    target: &Endpoint,
    counts: (u64, u64),
    cancel: &CancelToken,
    progress: &mut ProgressReporter<'_>,
    writer: &mut TableWriter<'_>,
) -> Result<()> {
    let [source_position, target_position] =
        if let Some(scanner) = digest::DigestScan::for_table(table, source, target, counts) {
            let Some(positions) = scanner.compare(cancel, progress, writer).await? else {
                return Ok(());
            };
            positions
        } else {
            [digest::Position::default(), digest::Position::default()]
        };
    let mut source_rows = Reader::new(source, table, counts.0);
    let mut target_rows = Reader::new(target, table, counts.1);
    source_rows.resume(source_position);
    target_rows.resume(target_position);
    let dialect = target.connection.dialect();
    let qualified = dialect.qualified_name(Some(&target.namespace), &table.name);
    loop {
        check_cancel(cancel)?;
        let units = match (source_rows.needs_page(), target_rows.needs_page()) {
            (true, true) => {
                // Propagate the error only after both sides return their connections so read snapshots can roll back cleanly.
                let (left, right) =
                    tokio::join!(source_rows.read_page(cancel), target_rows.read_page(cancel),);
                left?.saturating_add(right?)
            }
            (true, false) => source_rows.read_page(cancel).await?,
            (false, true) => target_rows.read_page(cancel).await?,
            (false, false) => 0,
        };
        if units > 0 {
            progress.advance(units, &table.name);
        }

        let Some(order) = merge_order(
            source_rows.rows.front().map(|row| &row.parts),
            target_rows.rows.front().map(|row| &row.parts),
        ) else {
            break;
        };
        let (left, right) = match order {
            Ordering::Less => (source_rows.rows.pop_front(), None),
            Ordering::Equal => (source_rows.rows.pop_front(), target_rows.rows.pop_front()),
            Ordering::Greater => (None, target_rows.rows.pop_front()),
        };
        write_change(
            table,
            dialect.as_ref(),
            &qualified,
            left.as_ref().map(|row| &row.data),
            right.as_ref().map(|row| &row.data),
            writer,
        )?;
    }
    Ok(())
}

fn write_change(
    table: &Table,
    dialect: &dyn Dialect,
    qualified: &str,
    source: Option<&Row>,
    target: Option<&Row>,
    writer: &mut TableWriter<'_>,
) -> AceResult<()> {
    let row = source
        .or(target)
        .expect("change requires a source or target row");
    let key = describe_key(table, row);
    let mut bindings = Bindings::new(table.family);
    let (kind, sql) = match (source, target) {
        (Some(source), None) => {
            writer.example(|| format!("+ {key}"));
            (
                WriteKind::Insert,
                insert_statement(table, dialect, qualified, source, &mut bindings),
            )
        }
        (Some(source), Some(target)) => {
            let changed: Vec<_> = table
                .columns
                .iter()
                .zip(source.iter().zip(target))
                .filter(|(column, (source, target))| !column.compare_values(source, target))
                .map(|(column, _)| column.name.as_str())
                .collect();
            if changed.is_empty() {
                return Ok(());
            }
            writer.example(|| format!("~ {key} [{}]", changed.join(", ")));
            (
                WriteKind::Update,
                update_statement(table, dialect, qualified, source, target, &mut bindings),
            )
        }
        (None, Some(_)) => {
            writer.example(|| format!("= {key} (target only)"));
            writer.keep();
            return Ok(());
        }
        (None, None) => unreachable!("change requires a source or target row"),
    };
    writer.push(
        kind,
        sql.map(|sql| {
            (
                Statement {
                    sql,
                    params: bindings.params,
                },
                key,
            )
        }),
    )
}

struct Bindings {
    family: Family,
    params: Vec<Value>,
}

impl Bindings {
    fn new(family: Family) -> Self {
        Self {
            family,
            params: Vec::new(),
        }
    }

    fn push(&mut self, value: &Value) -> String {
        self.params.push(value.clone());
        self.family.bind_marker(self.params.len())
    }

    fn column(&mut self, column: &Column, value: &Value) -> String {
        // Oracle rejects a VARCHAR2-typed NULL bind on BLOB/RAW/JSON/BOOLEAN columns (ORA-00932);
        // emitting a SQL NULL literal is valid for every Oracle column type.
        if self.family == Family::Oracle && value.is_null() {
            return "NULL".into();
        }
        let bind = self.push(value);
        column.bound_value(&bind)
    }
}

fn insert_statement(
    table: &Table,
    dialect: &dyn Dialect,
    qualified: &str,
    row: &Row,
    bindings: &mut Bindings,
) -> std::result::Result<String, Note> {
    if table.trigger_events.contains("INSERT") {
        return Err(Note::InsertTrigger);
    }
    if table.columns.iter().any(|column| column.generated_always) {
        return Err(Note::IdentityInsert);
    }
    let mut names = Vec::new();
    let mut values = Vec::new();
    for (column, value) in table.columns.iter().zip(row) {
        if !column.generated {
            names.push(dialect.quote_ident(&column.name));
            values.push(bindings.column(column, value));
        }
    }
    if names.is_empty() {
        return Err(Note::NoWritableColumns);
    }
    Ok(format!(
        "INSERT INTO {qualified} ({}) VALUES ({})",
        names.join(", "),
        values.join(", ")
    ))
}

fn update_statement(
    table: &Table,
    dialect: &dyn Dialect,
    qualified: &str,
    row: &Row,
    old: &Row,
    bindings: &mut Bindings,
) -> std::result::Result<String, Note> {
    if table.trigger_events.contains("UPDATE") {
        return Err(Note::UpdateTrigger);
    }
    if table.update_has_side_effects {
        return Err(Note::CascadingUpdate);
    }
    let mut assignments = Vec::new();
    for (column, (source, target)) in table.columns.iter().zip(row.iter().zip(old)) {
        if !column.on_update && column.compare_values(source, target) {
            continue;
        }
        if column.generated_always {
            return Err(Note::IdentityUpdate);
        }
        if !column.generated {
            assignments.push(format!(
                "{} = {}",
                dialect.quote_ident(&column.name),
                bindings.column(column, source),
            ));
        }
    }
    if assignments.is_empty() {
        return Err(Note::GeneratedOnly);
    }
    Ok(format!(
        "UPDATE {qualified} SET {} WHERE {}",
        assignments.join(", "),
        old_values(table, dialect, old, bindings),
    ))
}

fn old_values(table: &Table, dialect: &dyn Dialect, row: &Row, bindings: &mut Bindings) -> String {
    table
        .columns
        .iter()
        .zip(row)
        .map(|(column, value)| {
            let name = dialect.quote_ident(&column.name);
            if value.is_null() {
                return format!("{name} IS NULL");
            }
            let bind = bindings.column(column, value);
            column.equals_old(&name, &bind)
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Row key such as `id = 2, code = "A"`; exact numbers are read as text and left unquoted.
fn describe_key(table: &Table, row: &Row) -> String {
    table
        .keys
        .iter()
        .map(|&index| {
            let column = &table.columns[index];
            let value = match (column.kind, &row[index]) {
                (DataKind::Integer | DataKind::Decimal, Value::String(number)) => number.clone(),
                (_, Value::String(text)) => format!("{text:?}"),
                (_, value) => value.to_sql_literal(),
            };
            format!("{} = {value}", column.name)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order<'a>(nodes: &[(&'a str, &[&str], bool)]) -> (Vec<&'a str>, Vec<&'a str>) {
        let parents: Vec<Vec<String>> = nodes
            .iter()
            .map(|(_, parents, _)| parents.iter().map(|p| p.to_string()).collect())
            .collect();
        let deps: Vec<_> = nodes
            .iter()
            .zip(&parents)
            .map(|((name, _, pending), parents)| Dependency {
                name,
                parents,
                pending: *pending,
            })
            .collect();
        let (order, cyclic) = order_by_dependencies(&deps);
        let name = |index: usize| nodes[index].0;
        (
            order.into_iter().map(name).collect(),
            cyclic.into_iter().map(name).collect(),
        )
    }

    #[test]
    fn dependencies_order_pending_parents_first_and_block_cycles() {
        assert_eq!(
            order(&[("child", &["parent"], true), ("parent", &[], true)]),
            (vec!["parent", "child"], vec![])
        );
        assert_eq!(order(&[("tree", &["tree"], true)]), (vec!["tree"], vec![]));
        assert_eq!(
            order(&[("child", &["parent"], true), ("parent", &[], false)]),
            (vec!["child", "parent"], vec![])
        );
        assert_eq!(
            order(&[("a", &["b"], true), ("b", &["a"], true), ("c", &[], true)]),
            (vec!["c"], vec!["a", "b"])
        );
    }
    use ace_driver::{MysqlDialect, OracleDialect, PostgresDialect, SqliteDialect};

    fn column(family: Family, name: &str, kind: DataKind, cast_type: &str) -> Column {
        Column {
            name: name.into(),
            family,
            kind,
            cast_type: cast_type.into(),
            nullable: false,
            precision: None,
            scale: None,
            collation: None,
            character_length: None,
            projection_bytes: 0,
            generated: false,
            generated_always: false,
            on_update: false,
        }
    }

    fn table(family: Family) -> Table {
        Table {
            name: "items".into(),
            family,
            columns: vec![
                column(family, "id", DataKind::Integer, "integer"),
                column(family, "label", DataKind::Text, "character varying"),
                column(family, "amount", DataKind::Decimal, "numeric"),
            ],
            keys: vec![0],
            parents: vec![],
            update_has_side_effects: false,
            trigger_events: BTreeSet::new(),
        }
    }

    #[test]
    fn page_size_grows_for_narrow_rows_and_shrinks_for_wide_rows() {
        assert_eq!(next_page_rows(256, 256, 256 * 128, MAX_PAGE_ROWS), 1024);
        assert_eq!(
            next_page_rows(1024, 1024, 1024 * 128, MAX_PAGE_ROWS),
            MAX_PAGE_ROWS
        );
        assert_eq!(next_page_rows(4096, 4096, 4096 * 32768, MAX_PAGE_ROWS), 128);
        assert_eq!(
            next_page_rows(2, 2, 4 * PAGE_TARGET_BYTES, MAX_PAGE_ROWS),
            1
        );
    }

    #[test]
    fn declared_width_limits_page_growth_even_after_small_values() {
        let mut payload = column(Family::Mysql, "data", DataKind::Bytes, "");
        payload.projection_bytes =
            declared_projection_bytes(DataKind::Bytes, "MEDIUMBLOB", "mediumblob", None);
        let row_bytes = declared_row_bytes(&[payload], &[]);
        let limit = (MAX_DECLARED_PAGE_BYTES / row_bytes).clamp(1, MAX_PAGE_ROWS);
        assert_eq!(limit, 1);
        assert_eq!(next_page_rows(1, 1, 32, limit), 1);
        assert_eq!(
            declared_projection_bytes(DataKind::Text, "SET", "set('a','b')", Some(1)),
            48
        );
    }

    #[test]
    fn mysql_update_binds_old_values_and_preserves_nulls() {
        let table = table(Family::Mysql);
        let mut bindings = Bindings::new(Family::Mysql);
        let old = vec![Value::I64(1), Value::from("Original"), Value::Null];
        let new = vec![Value::I64(1), Value::from("original"), Value::Null];
        let sql =
            update_statement(&table, &MysqlDialect, "items", &new, &old, &mut bindings).unwrap();
        assert_eq!(
            sql,
            "UPDATE items SET `label` = ? WHERE `id` = ? AND CAST(CONVERT(`label` USING utf8mb4) AS BINARY) = CAST(? AS BINARY) AND `amount` IS NULL"
        );
        assert_eq!(
            bindings.params,
            vec![
                Value::from("original"),
                Value::I64(1),
                Value::from("Original")
            ]
        );
    }

    #[test]
    fn oracle_decimal_uses_text_bind_with_session_numeric_separator() {
        let table = table(Family::Oracle);
        let value = Value::from("0.012345678901234567890123");
        let row = vec![Value::I64(1), Value::from("item"), value.clone()];
        let mut bindings = Bindings::new(Family::Oracle);
        let sql = insert_statement(&table, &OracleDialect, "ITEMS", &row, &mut bindings).unwrap();
        assert!(sql.contains("TO_NUMBER(REPLACE(:3, '.', SUBSTR(TO_CHAR(0, 'FM0D0'), 2, 1)))"));
        assert_eq!(bindings.params[2], value);
    }

    #[test]
    fn mysql_update_assigns_auto_updated_columns_even_if_values_match() {
        let mut table = table(Family::Mysql);
        table.columns[2].name = "updated_at".into();
        table.columns[2].kind = DataKind::Temporal;
        table.columns[2].on_update = true;
        let mut bindings = Bindings::new(Family::Mysql);
        let old = vec![Value::I64(1), Value::from("old"), Value::Null];
        let new = vec![Value::I64(1), Value::from("new"), Value::Null];
        let sql =
            update_statement(&table, &MysqlDialect, "items", &new, &old, &mut bindings).unwrap();
        assert!(sql.contains("`updated_at` = ?"));
        assert_eq!(bindings.params[1], Value::Null);
    }

    #[test]
    fn postgres_binds_text_and_casts_to_the_column_type() {
        let table = table(Family::Postgres);
        let mut bindings = Bindings::new(Family::Postgres);
        let old = vec![Value::I64(1), Value::from("old"), Value::from("1.50")];
        let new = vec![Value::I64(1), Value::from("new"), Value::from("1.50")];
        let sql = update_statement(
            &table,
            &PostgresDialect::default(),
            "items",
            &new,
            &old,
            &mut bindings,
        )
        .unwrap();
        assert_eq!(
            sql,
            "UPDATE items SET \"label\" = CAST($1::text AS character varying) WHERE \"id\" = CAST($2::text AS integer) AND \"label\" = CAST($3::text AS character varying) AND \"amount\" = CAST($4::text AS numeric)"
        );
        assert_eq!(table.columns[1].key_bound("$1"), "CAST($1::text AS bytea)");
    }

    #[test]
    fn sqlite_compares_old_text_with_binary_collation() {
        let table = table(Family::Sqlite);
        let mut bindings = Bindings::new(Family::Sqlite);
        let old = vec![Value::I64(1), Value::from("Old"), Value::Null];
        let new = vec![Value::I64(1), Value::from("old"), Value::Null];
        let sql =
            update_statement(&table, &SqliteDialect, "items", &new, &old, &mut bindings).unwrap();
        assert_eq!(
            sql,
            "UPDATE items SET \"label\" = ? WHERE \"id\" = ? COLLATE BINARY AND \"label\" = ? COLLATE BINARY AND \"amount\" IS NULL"
        );
        assert_eq!(sqlite_kind("VARCHAR(20)"), DataKind::Text);
        assert_eq!(sqlite_kind("DATETIME"), DataKind::Dynamic);
    }

    #[test]
    fn oracle_null_uses_sql_null_literal_instead_of_typed_bind() {
        let table = table(Family::Oracle);
        let mut insert_bindings = Bindings::new(Family::Oracle);
        let row = vec![Value::I64(1), Value::Null, Value::Null];
        let insert_sql = insert_statement(
            &table,
            &OracleDialect,
            "\"APP\".\"ITEMS\"",
            &row,
            &mut insert_bindings,
        )
        .unwrap();
        assert_eq!(
            insert_sql,
            "INSERT INTO \"APP\".\"ITEMS\" (\"id\", \"label\", \"amount\") VALUES (:1, NULL, NULL)"
        );
        assert_eq!(insert_bindings.params, vec![Value::I64(1)]);

        let mut update_bindings = Bindings::new(Family::Oracle);
        let old = vec![Value::I64(1), Value::from("old"), Value::from("1.50")];
        let new = vec![Value::I64(1), Value::Null, Value::Null];
        let update_sql = update_statement(
            &table,
            &OracleDialect,
            "\"APP\".\"ITEMS\"",
            &new,
            &old,
            &mut update_bindings,
        )
        .unwrap();
        assert!(update_sql.starts_with(
            "UPDATE \"APP\".\"ITEMS\" SET \"label\" = NULL, \"amount\" = NULL WHERE "
        ));
        assert!(!update_bindings.params.iter().any(Value::is_null));
    }
}
