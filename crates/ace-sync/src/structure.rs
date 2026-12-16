mod generic;
mod mysql;
mod oracle;

pub use oracle::duplicate_oracle_table;

use crate::engine::Family;
use crate::{check_cancel, Change, ChangeKind, Endpoint, Note, ProgressReporter, StructurePlan};
use ace_core::{AceResult, Value};
use ace_driver::{
    CancelToken, ColumnMeta, DatabaseObject, Dialect, ForeignKeyMeta, IndexMeta, ObjectKind,
    TableMeta,
};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) async fn compare(
    source: &Endpoint,
    target: &Endpoint,
    tables: &[String],
    cancel: &CancelToken,
    progress: &mut ProgressReporter<'_>,
) -> AceResult<StructurePlan> {
    let (source_objects, target_objects) = tokio::try_join!(
        source.connection.list_objects(&source.namespace),
        target.connection.list_objects(&target.namespace)
    )?;
    check_cancel(cancel)?;
    let source_tables = names(&source_objects, ObjectKind::Table);
    let target_tables = names(&target_objects, ObjectKind::Table);
    let mut source_views = names(&source_objects, ObjectKind::View);
    source_views.extend(names(&source_objects, ObjectKind::MaterializedView));
    let mut target_views = names(&target_objects, ObjectKind::View);
    target_views.extend(names(&target_objects, ObjectKind::MaterializedView));
    let scope: BTreeSet<_> = if tables.is_empty() {
        source_tables.union(&target_tables).copied().collect()
    } else {
        tables.iter().map(String::as_str).collect()
    };
    progress.set_total(scope.len() as u64);

    let family = source.family();
    let (source_escapes, target_escapes) = if family == Family::Mysql {
        tokio::try_join!(mysql_escapes(source, cancel), mysql_escapes(target, cancel))?
    } else {
        (true, true)
    };
    let dialect = target.connection.dialect();
    let mut builder = Builder::default();
    let mut baseline = BTreeMap::new();
    for name in scope {
        check_cancel(cancel)?;
        let source_has_table = source_tables.contains(name);
        let target_has_table = target_tables.contains(name);
        if !source_has_table && !target_has_table
            || source_has_table && !target_has_table && target_views.contains(name)
            || target_has_table && !source_has_table && source_views.contains(name)
        {
            builder.unsupported(name, name, Note::BaseTable);
            progress.advance(1, name);
            continue;
        }
        let (source_table, target_table) = tokio::try_join!(
            read_table(source, name, source_has_table, source_escapes, cancel),
            read_table(target, name, target_has_table, target_escapes, cancel),
        )?;
        let context = TableContext {
            name,
            dialect: dialect.as_ref(),
            family,
            target_namespace: &target.namespace,
            source_namespace: &source.namespace,
        };
        compare_table(
            &context,
            source_table.as_ref(),
            target_table.as_ref(),
            source_escapes == target_escapes,
            &mut builder,
        );
        baseline.insert(name.to_owned(), target_table.map(|table| table.meta));
        progress.advance(1, name);
    }
    Ok(StructurePlan {
        changes: builder.finish(),
        baseline,
        mysql_escapes: (family == Family::Mysql).then_some(target_escapes),
    })
}

pub(crate) async fn mysql_escapes(endpoint: &Endpoint, cancel: &CancelToken) -> AceResult<bool> {
    let rows = endpoint
        .execute("SELECT @@SESSION.sql_mode", cancel)
        .await?;
    let value = rows
        .first()
        .and_then(|row| row.first())
        .and_then(Value::as_str)
        .ok_or_else(|| ace_core::AceError::Query("MySQL session SQL mode is unavailable".into()))?;
    Ok(!value
        .split(',')
        .any(|mode| mode.trim().eq_ignore_ascii_case("NO_BACKSLASH_ESCAPES")))
}

struct Table {
    meta: TableMeta,
    columns: BTreeMap<String, Definition>,
    keys: BTreeMap<String, Key>,
    ordinary: bool,
    options: Option<String>,
    options_display: String,
    unsupported_foreign_keys: BTreeSet<String>,
}

#[derive(Clone, PartialEq, Eq)]
struct Definition {
    display: String,
    sql: Option<String>,
}

impl Definition {
    fn from_sql(sql: impl Into<String>) -> Self {
        let sql = sql.into();
        Self {
            display: sql.clone(),
            sql: Some(sql),
        }
    }

    fn unsupported(display: impl Into<String>) -> Self {
        Self {
            display: display.into(),
            sql: None,
        }
    }

    fn new(sql: String, supported: bool) -> Self {
        if supported {
            Self::from_sql(sql)
        } else {
            Self::unsupported(sql)
        }
    }

    /// When a column definition cannot be generated, keep a descriptive placeholder and mark it unsupported.
    fn column(sql: Option<impl Into<String>>, column: &ColumnMeta) -> Self {
        sql.map(Self::from_sql)
            .unwrap_or_else(|| Self::unsupported(column_description(column)))
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Key {
    name: String,
    definition: Definition,
    columns: Vec<String>,
    /// Parallel to columns; empty means every column is ascending.
    descending: Vec<bool>,
    is_constraint: bool,
    primary: bool,
    unique: bool,
}

impl Key {
    fn index(index: &IndexMeta, definition: Definition) -> Self {
        Self {
            name: index.name.clone(),
            definition,
            columns: index.columns.iter().map(|part| part.name.clone()).collect(),
            descending: index.columns.iter().map(|part| part.descending).collect(),
            is_constraint: false,
            primary: index.primary,
            unique: index.unique,
        }
    }
}

async fn read_table(
    endpoint: &Endpoint,
    name: &str,
    present: bool,
    escape_backslash: bool,
    cancel: &CancelToken,
) -> AceResult<Option<Table>> {
    if !present {
        return Ok(None);
    }
    let meta = table_meta(endpoint, name, cancel).await?;
    let dialect = endpoint.connection.dialect();
    Ok(Some(match endpoint.family() {
        Family::Mysql => mysql_table(meta, escape_backslash),
        Family::Oracle => {
            let details = oracle::details(endpoint, &meta, cancel).await?;
            oracle_table(meta, details, dialect.as_ref())
        }
        family @ (Family::Postgres | Family::Sqlite) => {
            generic::table(meta, dialect.as_ref(), family)
        }
    }))
}

pub(crate) fn names(objects: &[DatabaseObject], kind: ObjectKind) -> BTreeSet<&str> {
    objects
        .iter()
        .filter(|object| object.kind == kind)
        .map(|object| object.name.as_str())
        .collect()
}

/// Table metadata used by sync: driver metadata plus per-engine catalog details. Shared by structure compare, data compare, and pre-apply recheck.
pub(crate) async fn table_meta(
    endpoint: &Endpoint,
    name: &str,
    cancel: &CancelToken,
) -> AceResult<TableMeta> {
    check_cancel(cancel)?;
    let mut meta = endpoint
        .connection
        .table_meta(&endpoint.namespace, name)
        .await?;
    generic::enrich(endpoint, &mut meta, cancel).await?;
    check_cancel(cancel)?;
    Ok(meta)
}

fn mysql_table(meta: TableMeta, escape_backslash: bool) -> Table {
    let parsed = meta
        .create_sql
        .as_deref()
        .and_then(|sql| mysql::parse(sql, escape_backslash));
    let columns = meta
        .columns
        .iter()
        .map(|column| {
            let sql = parsed
                .as_ref()
                .and_then(|parsed| parsed.columns.get(&column.name).copied());
            (column.name.clone(), Definition::column(sql, column))
        })
        .collect();
    let keys = meta
        .indexes
        .iter()
        .map(|index| {
            let definition = parsed
                .as_ref()
                .and_then(|parsed| parsed.indexes.get(&index.name))
                .map(|sql| Definition::from_sql(*sql))
                .unwrap_or_else(|| Definition::unsupported(&index.name));
            (index.name.clone(), Key::index(index, definition))
        })
        .collect();
    let options = parsed
        .as_ref()
        .and_then(|parsed| mysql::ordinary_options(parsed.options, escape_backslash));
    let options_display = options
        .clone()
        .or_else(|| parsed.as_ref().map(|parsed| parsed.options.to_owned()))
        .unwrap_or_default();
    let ordinary = !meta.columns.is_empty()
        && parsed.as_ref().is_some_and(|parsed| {
            !parsed.has_other_constraints
                && parsed.columns.len() == meta.columns.len()
                && parsed.indexes.len() == meta.indexes.len()
                && parsed.foreign_keys == meta.foreign_keys.len()
        })
        && options.is_some();
    Table {
        meta,
        columns,
        keys,
        ordinary,
        options,
        options_display,
        unsupported_foreign_keys: BTreeSet::new(),
    }
}

fn oracle_table(meta: TableMeta, details: oracle::Details, dialect: &dyn Dialect) -> Table {
    let columns = meta
        .columns
        .iter()
        .map(|column| {
            let sql = oracle::column_definition(column, dialect, !column.nullable);
            (column.name.clone(), Definition::column(sql, column))
        })
        .collect();
    let backing_indexes: BTreeSet<_> = details
        .constraints
        .values()
        .filter_map(|key| key.backing_index.as_ref())
        .collect();
    let mut keys = BTreeMap::new();
    for index in &meta.indexes {
        if backing_indexes.contains(&index.name) {
            continue;
        }
        let ordinary = details.ordinary_indexes.contains(&index.name)
            && index.columns.iter().all(|part| {
                part.sub_part.is_none()
                    && !part.descending
                    && meta.columns.iter().any(|column| column.name == part.name)
            });
        let definition = format!(
            "{}INDEX {} ({})",
            if index.unique { "UNIQUE " } else { "" },
            dialect.quote_ident(&index.name),
            identifiers(dialect, index.columns.iter().map(|part| part.name.as_str()))
        );
        keys.insert(
            format!("index:{}", index.name),
            Key::index(index, Definition::new(definition, ordinary)),
        );
    }
    for constraint in details
        .constraints
        .values()
        .filter(|constraint| matches!(constraint.kind.as_str(), "P" | "U"))
    {
        let primary = constraint.kind == "P";
        let name = dialect.quote_ident(&constraint.name);
        let prefix = if constraint.generated {
            String::new()
        } else {
            format!("CONSTRAINT {name} ")
        };
        let definition = format!(
            "{prefix}{} ({})",
            if primary { "PRIMARY KEY" } else { "UNIQUE" },
            identifiers(dialect, constraint.columns.iter().map(String::as_str))
        );
        let identifier = if primary {
            "primary".into()
        } else if constraint.generated {
            format!(
                "unique:{}",
                identifiers(dialect, constraint.columns.iter().map(String::as_str))
            )
        } else {
            format!("unique:{}", constraint.name)
        };
        keys.insert(
            identifier,
            Key {
                name: constraint.name.clone(),
                definition: Definition::new(
                    definition,
                    constraint.ordinary
                        && !constraint.columns.is_empty()
                        && constraint
                            .backing_index
                            .as_ref()
                            .is_some_and(|index| details.ordinary_indexes.contains(index)),
                ),
                columns: constraint.columns.clone(),
                descending: Vec::new(),
                is_constraint: true,
                primary,
                unique: true,
            },
        );
    }
    let foreign_key_count = details
        .constraints
        .values()
        .filter(|constraint| constraint.kind == "R")
        .count();
    let ordinary = details.ordinary_table
        && foreign_key_count == meta.foreign_keys.len()
        && details.constraints.values().all(|constraint| {
            constraint.kind != "C"
                || constraint.generated
                    && constraint.ordinary
                    && constraint.columns.len() == 1
                    && constraint.check.as_deref().is_some_and(|expression| {
                        expression.trim()
                            == format!(
                                "{} IS NOT NULL",
                                dialect.quote_ident(&constraint.columns[0])
                            )
                    })
        });
    let unsupported_foreign_keys = meta
        .foreign_keys
        .iter()
        .filter(|key| {
            details
                .constraints
                .get(&key.name)
                .is_none_or(|constraint| !constraint.ordinary)
        })
        .map(|key| key.name.clone())
        .collect();
    Table {
        meta,
        columns,
        keys,
        ordinary,
        options: Some(String::new()),
        options_display: String::new(),
        unsupported_foreign_keys,
    }
}

fn column_description(column: &ColumnMeta) -> String {
    format!(
        "{} {}{}{}{}",
        column.name,
        column.full_type,
        column
            .default
            .as_deref()
            .map(|value| format!(" DEFAULT {value}"))
            .unwrap_or_default(),
        if column.nullable { "" } else { " NOT NULL" },
        column
            .extra
            .as_deref()
            .map(|value| format!(" {value}"))
            .unwrap_or_default(),
    )
}

fn index_columns(dialect: &dyn Dialect, key: &Key) -> String {
    key.columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let order = if key.descending.get(index) == Some(&true) {
                " DESC"
            } else {
                ""
            };
            format!("{}{order}", dialect.quote_ident(column))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn identifiers<'a>(dialect: &dyn Dialect, columns: impl Iterator<Item = &'a str>) -> String {
    columns
        .map(|column| dialect.quote_ident(column))
        .collect::<Vec<_>>()
        .join(", ")
}

struct TableContext<'a> {
    name: &'a str,
    dialect: &'a dyn Dialect,
    family: Family,
    target_namespace: &'a str,
    source_namespace: &'a str,
}

impl TableContext<'_> {
    fn qualified(&self, table: &str) -> String {
        self.dialect
            .qualified_name(Some(self.target_namespace), table)
    }

    fn qname(&self) -> String {
        self.qualified(self.name)
    }

    fn mysql(&self) -> bool {
        self.family == Family::Mysql
    }

    fn sqlite(&self) -> bool {
        self.family == Family::Sqlite
    }

    /// PostgreSQL and SQLite index names must not be schema-qualified.
    fn index_name(&self, name: &str) -> String {
        match self.family {
            Family::Oracle => self.qualified(name),
            Family::Mysql | Family::Postgres | Family::Sqlite => self.dialect.quote_ident(name),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    DropForeignKey,
    DropKey,
    CreateTable,
    Column,
    AddKey,
    AddForeignKey,
    DropTable,
    Unsupported,
}

struct Entry {
    phase: Phase,
    change: Change,
    referenced_table: Option<String>,
    referenced_columns: Vec<String>,
    columns: Vec<String>,
    replacement: bool,
    after_column: Option<String>,
}

#[derive(Default)]
struct Builder {
    entries: Vec<Entry>,
}

impl Builder {
    fn add(
        &mut self,
        ctx: &TableContext<'_>,
        phase: Phase,
        object: &str,
        kind: ChangeKind,
        sql: String,
        destructive: bool,
    ) -> &mut Entry {
        self.push(
            phase,
            Change {
                table: ctx.name.into(),
                object: object.into(),
                kind,
                sql: Some(sql),
                destructive,
                depends_on: Vec::new(),
                note: None,
            },
        )
    }

    fn push(&mut self, phase: Phase, change: Change) -> &mut Entry {
        self.entries.push(Entry {
            phase,
            change,
            referenced_table: None,
            referenced_columns: Vec::new(),
            columns: Vec::new(),
            replacement: false,
            after_column: None,
        });
        self.entries.last_mut().unwrap()
    }

    fn unsupported(&mut self, table: &str, object: &str, note: Note) {
        self.push(
            Phase::Unsupported,
            Change {
                table: table.into(),
                object: object.into(),
                kind: ChangeKind::Unsupported,
                sql: None,
                destructive: false,
                depends_on: Vec::new(),
                note: Some(note),
            },
        );
    }

    fn finish(mut self) -> Vec<Change> {
        self.entries.sort_by_key(|entry| entry.phase);
        for index in 0..self.entries.len() {
            let deps = (0..index)
                .filter(|previous| requires(&self.entries[index], &self.entries[*previous]))
                .collect();
            self.entries[index].change.depends_on = deps;
        }
        self.entries.into_iter().map(|entry| entry.change).collect()
    }
}

fn requires(entry: &Entry, previous: &Entry) -> bool {
    let same_table = entry.change.table == previous.change.table;
    let same_object = entry.change.object == previous.change.object;
    let same_columns = entry
        .columns
        .iter()
        .any(|column| previous.columns.contains(column));
    let referenced = entry.referenced_table.as_ref() == Some(&previous.change.table);
    let reverse_reference = previous.referenced_table.as_ref() == Some(&entry.change.table);
    let references_columns = referenced
        && entry
            .referenced_columns
            .iter()
            .any(|column| previous.columns.contains(column));
    let referenced_by_columns = reverse_reference
        && previous
            .referenced_columns
            .iter()
            .any(|column| entry.columns.contains(column));
    match (entry.phase, previous.phase) {
        (Phase::DropKey, Phase::DropForeignKey) => {
            same_table && same_columns || referenced_by_columns
        }
        (Phase::Column, Phase::DropKey | Phase::DropForeignKey) => {
            entry.change.destructive && (same_table && same_columns || referenced_by_columns)
        }
        (Phase::Column, Phase::Column) => {
            same_table
                && entry.after_column.as_ref() == Some(&previous.change.object)
                && previous.change.kind == ChangeKind::Create
        }
        (Phase::AddKey, Phase::CreateTable) => same_table,
        (Phase::AddKey, Phase::DropKey) => same_table && same_object && entry.replacement,
        (Phase::AddKey, Phase::Column) => same_table && same_columns,
        (Phase::AddForeignKey, Phase::CreateTable) => same_table || referenced,
        (Phase::AddForeignKey, Phase::AddKey | Phase::Column) => {
            same_table && same_columns || references_columns
        }
        (Phase::AddForeignKey, Phase::DropForeignKey) => {
            same_table && same_object && entry.replacement
        }
        (Phase::DropTable, Phase::DropForeignKey) => reverse_reference && !same_table,
        _ => false,
    }
}

fn compare_table(
    ctx: &TableContext<'_>,
    source: Option<&Table>,
    target: Option<&Table>,
    compatible_literals: bool,
    builder: &mut Builder,
) {
    match (source, target) {
        (Some(source), None) => create_table(ctx, source, compatible_literals, builder),
        (None, Some(target)) => {
            if !target.ordinary {
                builder.unsupported(ctx.name, ctx.name, Note::TableFeatures);
                return;
            }
            for key in &target.meta.foreign_keys {
                drop_fk(ctx, key, builder);
            }
            builder.add(
                ctx,
                Phase::DropTable,
                ctx.name,
                ChangeKind::Delete,
                format!("DROP TABLE {}", ctx.qname()),
                true,
            );
        }
        (Some(source), Some(target)) => {
            if !compatible_literals || !source.ordinary || !target.ordinary {
                builder.unsupported(ctx.name, ctx.name, Note::TableOrQuoting);
                return;
            }
            if source.options_display != target.options_display {
                builder.unsupported(ctx.name, ctx.name, Note::TableOptions);
            }
            compare_columns(ctx, source, target, builder);
            compare_keys(ctx, source, target, builder);
            compare_foreign_keys(ctx, source, Some(target), builder);
        }
        (None, None) => {}
    }
}

fn create_table(
    ctx: &TableContext<'_>,
    source: &Table,
    compatible_literals: bool,
    builder: &mut Builder,
) {
    let parts: Option<Vec<_>> = source
        .meta
        .columns
        .iter()
        .map(|column| source.columns[&column.name].sql.as_deref())
        .collect();
    let Some(mut parts) = parts.filter(|_| source.ordinary && compatible_literals) else {
        builder.unsupported(ctx.name, ctx.name, Note::SourceDefinition);
        return;
    };
    // MySQL AUTO_INCREMENT columns must be indexed in CREATE TABLE; SQLite cannot add constraints afterwards.
    let inline = |key: &Key| ctx.mysql() || ctx.sqlite() && key.is_constraint;
    if source.keys.values().any(inline) {
        let keys: Option<Vec<_>> = source
            .keys
            .values()
            .filter(|key| inline(key))
            .map(|key| key.definition.sql.as_deref())
            .collect();
        let Some(keys) = keys else {
            builder.unsupported(ctx.name, ctx.name, Note::SourceIndex);
            return;
        };
        parts.extend(keys);
    }
    let options = source.options.as_deref().unwrap_or_default();
    let suffix = if options.is_empty() {
        String::new()
    } else {
        format!(" {options}")
    };
    let sql = format!(
        "CREATE TABLE {} (\n  {}\n){suffix}",
        ctx.qname(),
        parts.join(",\n  ")
    );
    builder.add(
        ctx,
        Phase::CreateTable,
        ctx.name,
        ChangeKind::Create,
        sql,
        false,
    );
    for key in source.keys.values().filter(|key| !inline(key)) {
        add_key(ctx, key, false, builder);
    }
    compare_foreign_keys(ctx, source, None, builder);
}

fn compare_columns(ctx: &TableContext<'_>, source: &Table, target: &Table, builder: &mut Builder) {
    let target_meta: BTreeMap<_, _> = target
        .meta
        .columns
        .iter()
        .map(|column| (&column.name, column))
        .collect();
    let mut previous = None;
    for column in &source.meta.columns {
        // Every column becomes the AFTER anchor for the next ADD COLUMN, whether or not this column itself changes.
        let after = previous.replace(column.name.as_str());
        let new = &source.columns[&column.name];
        let old = target.columns.get(&column.name);
        let old_meta = target_meta.get(&column.name).copied();
        if ctx.mysql()
            && source.options_display != target.options_display
            && column.charset.is_some()
            && old_meta.is_none_or(|old| {
                column.charset != old.charset || column.collation != old.collation
            })
        {
            builder.unsupported(ctx.name, &column.name, Note::TableDefaults);
            continue;
        }
        if old == Some(new) {
            continue;
        }
        let Some(definition) = new
            .sql
            .as_deref()
            .filter(|_| old.is_none_or(|value| value.sql.is_some()))
        else {
            builder.unsupported(ctx.name, &column.name, Note::IncompleteColumn);
            continue;
        };
        let sql = if ctx.mysql() {
            if mysql::special_column(column) || old_meta.is_some_and(mysql::special_column) {
                builder.unsupported(ctx.name, &column.name, Note::SpecialColumn);
                continue;
            }
            if old.is_none() {
                let position = after
                    .map(|name| format!(" AFTER {}", ctx.dialect.quote_ident(name)))
                    .unwrap_or_else(|| " FIRST".into());
                format!(
                    "ALTER TABLE {} ADD COLUMN {definition}{position}",
                    ctx.qname()
                )
            } else {
                format!("ALTER TABLE {} MODIFY COLUMN {definition}", ctx.qname())
            }
        } else if let Some(old_meta) = old_meta {
            let change = match ctx.family {
                Family::Oracle => oracle_modify_column(ctx, column, old_meta),
                _ => {
                    builder.unsupported(ctx.name, &column.name, Note::ColumnChange);
                    None
                }
            };
            let Some(change) = change else {
                continue;
            };
            change
        } else if ctx.family == Family::Oracle {
            format!("ALTER TABLE {} ADD ({definition})", ctx.qname())
        } else if ctx.sqlite() && !column.nullable && column.default.is_none() {
            builder.unsupported(ctx.name, &column.name, Note::SqliteNotNullColumn);
            continue;
        } else {
            format!("ALTER TABLE {} ADD COLUMN {definition}", ctx.qname())
        };
        let destructive = match old_meta {
            Some(old) if ctx.mysql() => mysql::column_change_may_convert_rows(column, old),
            Some(old) => {
                !column.full_type.eq_ignore_ascii_case(&old.full_type)
                    || old.nullable && !column.nullable
            }
            None => !column.nullable && column.default.is_none(),
        };
        let kind = if old.is_none() {
            ChangeKind::Create
        } else {
            ChangeKind::Update
        };
        let entry = builder.add(ctx, Phase::Column, &column.name, kind, sql, destructive);
        entry.columns.push(column.name.clone());
        if old.is_none() && ctx.mysql() {
            entry.after_column = after.map(str::to_owned);
        }
    }
    for name in target.columns.keys() {
        if source.columns.contains_key(name) {
            continue;
        }
        builder
            .add(
                ctx,
                Phase::Column,
                name,
                ChangeKind::Delete,
                format!(
                    "ALTER TABLE {} DROP COLUMN {}",
                    ctx.qname(),
                    ctx.dialect.quote_ident(name)
                ),
                true,
            )
            .columns
            .push(name.clone());
    }
}

fn oracle_modify_column(
    ctx: &TableContext<'_>,
    new: &ColumnMeta,
    old: &ColumnMeta,
) -> Option<String> {
    let mut parts = Vec::new();
    if new.full_type != old.full_type {
        parts.push(oracle::type_definition(new)?);
    }
    let mut default = None;
    if oracle::effective_default(new) != oracle::effective_default(old) {
        default = Some(format!(
            "DEFAULT {}",
            oracle::effective_default(new)
                .map(oracle::default_expression)
                .unwrap_or(Some("NULL"))?
        ));
    }
    if let Some(default) = default.as_deref() {
        parts.push(default);
    }
    if new.nullable != old.nullable {
        parts.push(if new.nullable { "NULL" } else { "NOT NULL" });
    }
    (!parts.is_empty()).then(|| {
        format!(
            "ALTER TABLE {} MODIFY ({} {})",
            ctx.qname(),
            ctx.dialect.quote_ident(&new.name),
            parts.join(" ")
        )
    })
}

fn compare_keys(ctx: &TableContext<'_>, source: &Table, target: &Table, builder: &mut Builder) {
    for (identifier, new) in &source.keys {
        let old = target.keys.get(identifier);
        if old.is_some_and(|old| new.definition == old.definition && new.columns == old.columns) {
            continue;
        }
        if new.definition.sql.is_none() || old.is_some_and(|old| old.definition.sql.is_none()) {
            builder.unsupported(ctx.name, &new.name, Note::IndexDefinition);
            continue;
        }
        if ctx.sqlite() && (new.is_constraint || old.is_some_and(|old| old.is_constraint)) {
            builder.unsupported(ctx.name, &new.name, Note::SqliteConstraints);
            continue;
        }
        if let Some(old) = old.filter(|_| ctx.mysql()) {
            let sql = format!(
                "ALTER TABLE {} DROP {}, ADD {}",
                ctx.qname(),
                mysql_drop_target(ctx, old),
                new.definition.sql.as_deref().unwrap()
            );
            builder
                .add(ctx, Phase::AddKey, &new.name, ChangeKind::Update, sql, true)
                .columns = new.columns.clone();
        } else {
            if let Some(old) = old {
                drop_key(ctx, old, Some(&new.name), builder);
            }
            add_key(ctx, new, old.is_some(), builder);
        }
    }
    for (identifier, old) in &target.keys {
        if source.keys.contains_key(identifier) {
            continue;
        }
        if ctx.sqlite() && old.is_constraint {
            builder.unsupported(ctx.name, &old.name, Note::SqliteConstraints);
        } else {
            drop_key(ctx, old, None, builder);
        }
    }
}

fn add_key(ctx: &TableContext<'_>, key: &Key, replacement: bool, builder: &mut Builder) {
    let Some(definition) = key.definition.sql.as_deref() else {
        builder.unsupported(ctx.name, &key.name, Note::IndexDefinition);
        return;
    };
    let sql = if ctx.mysql() || key.is_constraint {
        format!("ALTER TABLE {} ADD {definition}", ctx.qname())
    } else {
        format!(
            "CREATE {}INDEX {} ON {} ({})",
            if key.unique { "UNIQUE " } else { "" },
            ctx.index_name(&key.name),
            ctx.qname(),
            index_columns(ctx.dialect, key)
        )
    };
    let entry = builder.add(
        ctx,
        Phase::AddKey,
        &key.name,
        ChangeKind::Create,
        sql,
        replacement,
    );
    entry.columns.clone_from(&key.columns);
    entry.replacement = replacement;
}

fn drop_key(
    ctx: &TableContext<'_>,
    key: &Key,
    replacement_name: Option<&str>,
    builder: &mut Builder,
) {
    let sql = if ctx.mysql() {
        format!(
            "ALTER TABLE {} DROP {}",
            ctx.qname(),
            mysql_drop_target(ctx, key)
        )
    } else if key.is_constraint {
        let name = ctx.dialect.quote_ident(&key.name);
        format!("ALTER TABLE {} DROP CONSTRAINT {name}", ctx.qname())
    } else {
        format!("DROP INDEX {}", ctx.qualified(&key.name))
    };
    builder
        .add(
            ctx,
            Phase::DropKey,
            replacement_name.unwrap_or(&key.name),
            ChangeKind::Delete,
            sql,
            true,
        )
        .columns
        .clone_from(&key.columns);
}

fn mysql_drop_target(ctx: &TableContext<'_>, key: &Key) -> String {
    if key.primary {
        "PRIMARY KEY".into()
    } else {
        format!("INDEX {}", ctx.dialect.quote_ident(&key.name))
    }
}

fn compare_foreign_keys(
    ctx: &TableContext<'_>,
    source: &Table,
    target: Option<&Table>,
    builder: &mut Builder,
) {
    let old_keys: BTreeMap<_, _> = target
        .into_iter()
        .flat_map(|table| &table.meta.foreign_keys)
        .map(|key| (&key.name, key))
        .collect();
    let new_keys: BTreeSet<_> = source
        .meta
        .foreign_keys
        .iter()
        .map(|key| &key.name)
        .collect();
    for new in &source.meta.foreign_keys {
        let old = old_keys.get(&new.name).copied();
        let new_clause = (!source.unsupported_foreign_keys.contains(&new.name))
            .then(|| fk_clause(ctx, new, ctx.source_namespace))
            .flatten();
        let old_clause = old
            .filter(|key| {
                target.is_some_and(|table| !table.unsupported_foreign_keys.contains(&key.name))
            })
            .and_then(|key| fk_clause(ctx, key, ctx.target_namespace));
        if old.is_some() && new_clause.is_some() && new_clause == old_clause {
            continue;
        }
        let Some(clause) = new_clause else {
            builder.unsupported(ctx.name, &new.name, Note::ForeignKey);
            continue;
        };
        if let Some(old) = old {
            if old_clause.is_none() {
                builder.unsupported(ctx.name, &new.name, Note::TargetForeignKey);
                continue;
            }
            drop_fk(ctx, old, builder);
        }
        let entry = builder.add(
            ctx,
            Phase::AddForeignKey,
            &new.name,
            ChangeKind::Create,
            format!("ALTER TABLE {} ADD {clause}", ctx.qname()),
            old.is_some(),
        );
        entry.referenced_table = Some(new.ref_table.clone());
        entry.referenced_columns.clone_from(&new.ref_columns);
        entry.columns.clone_from(&new.columns);
        entry.replacement = old.is_some();
    }
    for old in old_keys.values() {
        if !new_keys.contains(&old.name) {
            drop_fk(ctx, old, builder);
        }
    }
}

fn fk_clause(ctx: &TableContext<'_>, key: &ForeignKeyMeta, namespace: &str) -> Option<String> {
    if key
        .ref_database
        .as_deref()
        .is_some_and(|database| database != namespace)
        || key.columns.is_empty()
        || key.columns.len() != key.ref_columns.len()
    {
        return None;
    }
    const RULES: [&str; 5] = [
        "CASCADE",
        "SET NULL",
        "RESTRICT",
        "NO ACTION",
        "SET DEFAULT",
    ];
    let (update, delete) = (key.on_update.as_str(), key.on_delete.as_str());
    if !RULES.contains(&update) || !RULES.contains(&delete) {
        return None;
    }
    let rules = match ctx.family {
        Family::Mysql | Family::Postgres => format!(" ON UPDATE {update} ON DELETE {delete}"),
        Family::Oracle if update == "NO ACTION" => match delete {
            "CASCADE" | "SET NULL" => format!(" ON DELETE {delete}"),
            "NO ACTION" => String::new(),
            _ => return None,
        },
        // SQLite cannot add foreign keys afterwards.
        Family::Oracle | Family::Sqlite => return None,
    };
    Some(format!(
        "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}){rules}",
        ctx.dialect.quote_ident(&key.name),
        identifiers(ctx.dialect, key.columns.iter().map(String::as_str)),
        ctx.qualified(&key.ref_table),
        identifiers(ctx.dialect, key.ref_columns.iter().map(String::as_str))
    ))
}

fn drop_fk(ctx: &TableContext<'_>, key: &ForeignKeyMeta, builder: &mut Builder) {
    let kind = if ctx.mysql() {
        "FOREIGN KEY"
    } else {
        "CONSTRAINT"
    };
    let sql = format!(
        "ALTER TABLE {} DROP {kind} {}",
        ctx.qname(),
        ctx.dialect.quote_ident(&key.name)
    );
    let entry = builder.add(
        ctx,
        Phase::DropForeignKey,
        &key.name,
        ChangeKind::Delete,
        sql,
        true,
    );
    if key
        .ref_database
        .as_deref()
        .is_none_or(|database| database == ctx.target_namespace)
    {
        entry.referenced_table = Some(key.ref_table.clone());
        entry.referenced_columns.clone_from(&key.ref_columns);
    }
    entry.columns.clone_from(&key.columns);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_driver::{IndexColumn, IndexMeta, MysqlDialect, OracleDialect};

    fn column(name: &str, position: u32) -> ColumnMeta {
        ColumnMeta {
            name: name.into(),
            data_type: "int".into(),
            full_type: "int".into(),
            nullable: false,
            primary_key: false,
            auto_increment: false,
            default: None,
            extra: None,
            comment: None,
            charset: None,
            collation: None,
            unsigned: false,
            zerofill: false,
            character_maximum_length: None,
            numeric_precision: None,
            numeric_scale: None,
            ordinal_position: position,
        }
    }

    fn mysql_items(database: &str, names: &[&str]) -> Table {
        let columns: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(index, name)| column(name, index as u32 + 1))
            .collect();
        let definitions = names
            .iter()
            .map(|name| format!("\x60{name}\x60 int NOT NULL"))
            .collect::<Vec<_>>()
            .join(",\n");
        mysql_table(
            TableMeta {
                name: "items".into(),
                database: database.into(),
                engine: Some("InnoDB".into()),
                charset: None,
                collation: None,
                comment: None,
                auto_increment: None,
                create_options: None,
                columns,
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
                create_sql: Some(format!(
                    "CREATE TABLE \x60items\x60 (\n{definitions}\n) ENGINE=InnoDB"
                )),
            },
            true,
        )
    }

    #[test]
    fn ordered_additions_track_dependencies_and_deletions_default_off() {
        let source = mysql_items("source", &["id", "first", "second"]);
        let target = mysql_items("target", &["id", "old"]);
        let context = TableContext {
            name: "items",
            dialect: &MysqlDialect,
            family: Family::Mysql,
            target_namespace: "target",
            source_namespace: "source",
        };
        let mut builder = Builder::default();
        compare_table(&context, Some(&source), Some(&target), true, &mut builder);
        let plan = builder.finish();

        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].object, "first");
        assert!(plan[0]
            .sql
            .as_deref()
            .unwrap()
            .starts_with("ALTER TABLE \x60target\x60.\x60items\x60 ADD COLUMN"));
        assert_eq!(plan[1].depends_on, vec![0]);
        assert_eq!(plan[2].object, "old");
        assert!(plan[2].destructive);
    }

    #[test]
    fn mysql_column_conversion_requires_selection_and_generated_edits_stay_unsupported() {
        let mut old = column("name", 1);
        old.charset = Some("utf8mb4".into());
        old.collation = Some("utf8mb4_bin".into());
        let mut new = old.clone();
        new.collation = Some("utf8mb4_general_ci".into());
        assert!(mysql::column_change_may_convert_rows(&new, &old));

        new.collation = old.collation.clone();
        new.default = Some("ALICE".into());
        assert!(!mysql::column_change_may_convert_rows(&new, &old));

        new.extra = Some("STORED GENERATED".into());
        assert!(mysql::special_column(&new));
    }

    #[test]
    fn mysql_create_keeps_auto_increment_key_and_ignores_counter() {
        let mut meta = mysql_items("source", &["id"]).meta;
        meta.columns[0].auto_increment = true;
        meta.indexes.push(IndexMeta {
            name: "PRIMARY".into(),
            columns: vec![IndexColumn {
                name: "id".into(),
                sub_part: None,
                descending: false,
            }],
            unique: true,
            primary: true,
            index_type: "BTREE".into(),
            comment: None,
        });
        meta.create_sql = Some("CREATE TABLE \x60items\x60 (\x60id\x60 int NOT NULL AUTO_INCREMENT, PRIMARY KEY (\x60id\x60)) ENGINE=InnoDB AUTO_INCREMENT=5".into());
        let source = mysql_table(meta, true);
        let context = TableContext {
            name: "items",
            dialect: &MysqlDialect,
            family: Family::Mysql,
            target_namespace: "target",
            source_namespace: "source",
        };
        let mut builder = Builder::default();
        compare_table(&context, Some(&source), None, true, &mut builder);
        let plan = builder.finish();
        let sql = plan[0].sql.as_deref().unwrap();
        assert!(sql.contains("AUTO_INCREMENT,"));
        assert!(sql.contains("PRIMARY KEY (\x60id\x60)"));
        assert!(!sql.contains("AUTO_INCREMENT=5"));
    }

    #[test]
    fn oracle_foreign_keys_target_the_target_owner() {
        let context = TableContext {
            name: "ITEMS",
            dialect: &OracleDialect,
            family: Family::Oracle,
            target_namespace: "DEST",
            source_namespace: "SRC",
        };
        let mut key = ForeignKeyMeta {
            name: "FK_ITEM_USER".into(),
            columns: vec!["USER_ID".into()],
            ref_database: Some("SRC".into()),
            ref_table: "USERS".into(),
            ref_columns: vec!["ID".into()],
            on_update: "NO ACTION".into(),
            on_delete: "CASCADE".into(),
        };
        assert_eq!(
            fk_clause(&context, &key, context.source_namespace).as_deref(),
            Some(
                r#"CONSTRAINT "FK_ITEM_USER" FOREIGN KEY ("USER_ID") REFERENCES "DEST"."USERS" ("ID") ON DELETE CASCADE"#
            )
        );
        key.ref_database = Some("EXTERNAL".into());
        assert!(fk_clause(&context, &key, context.source_namespace).is_none());
    }
}
