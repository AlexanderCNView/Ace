// Created by reader on 2026-12-09

use super::{column_definition, details, Details};
use crate::structure::identifiers;
use crate::Endpoint;
use ace_core::{AceError, AceResult, EngineKind, Value};
use ace_driver::{CancelToken, Dialect, QueryOptions, TableMeta};
use std::collections::{BTreeMap, BTreeSet};

const COPY_STEP_TIMEOUT_SECS: u64 = 60 * 60;

pub async fn duplicate_oracle_table(
    endpoint: &Endpoint,
    from: &str,
    to: &str,
    copy_content: bool,
) -> AceResult<()> {
    if endpoint.engine() != EngineKind::Oracle {
        return Err(unsupported("Oracle table duplication"));
    }
    if endpoint.namespace.is_empty() || from.is_empty() || to.is_empty() || from == to {
        return Err(AceError::msg("Choose a schema and distinct table names"));
    }
    let dialect = endpoint.connection.dialect();
    let schema = &endpoint.namespace;
    let owner = dialect.quote_string(schema);
    let source = dialect.quote_string(from);
    let target = dialect.quote_string(to);
    if exists(
        endpoint,
        &format!(
            "SELECT 1 FROM SYS.ALL_OBJECTS WHERE OWNER = {owner} AND OBJECT_NAME = {target}
             AND OBJECT_TYPE IN ('TABLE','VIEW','MATERIALIZED VIEW','SEQUENCE','SYNONYM',
                                 'PROCEDURE','FUNCTION','PACKAGE','TYPE')"
        ),
    )
    .await?
    {
        return Err(AceError::msg(format!(
            "Oracle destination {to} already exists"
        )));
    }
    let meta = endpoint.connection.table_meta(schema, from).await?;
    let details = details(endpoint, &meta, &CancelToken::new()).await?;
    if !details.ordinary_table {
        return Err(unsupported("Oracle table storage or table type"));
    }
    validate_source(endpoint, &owner, &source).await?;
    let checks = read_checks(endpoint, &owner, &source).await?;
    let storage = read_storage(endpoint, &owner, &source).await?;
    let mut names = ObjectNames::new(endpoint).await?;
    let mut staging = names.next();
    if staging == to {
        staging = names.next();
    }
    let staging = dialect.qualified_name(Some(schema), &staging);
    let source = SourceTable {
        meta,
        details,
        checks,
        storage,
    };
    let (create, steps) = duplicate_statements(
        dialect.as_ref(),
        &source,
        &staging,
        copy_content,
        &mut names,
    )?;
    endpoint
        .execute(&create, &CancelToken::new())
        .await
        .map_err(|error| {
            AceError::msg(format!("Create Oracle staging table {staging}: {error}"))
        })?;
    let options = QueryOptions {
        timeout_secs: Some(COPY_STEP_TIMEOUT_SECS),
        ..QueryOptions::default()
    };
    let result = async {
        for step in steps {
            endpoint
                .connection
                .execute(&step, options.clone(), CancelToken::new())
                .await?;
        }
        endpoint
            .execute(
                &format!(
                    "ALTER TABLE {staging} RENAME TO {}",
                    dialect.quote_ident(to)
                ),
                &CancelToken::new(),
            )
            .await?;
        Ok(())
    }
    .await;
    if let Err(error) = result {
        if let Err(cleanup) = endpoint
            .execute(&format!("DROP TABLE {staging} PURGE"), &CancelToken::new())
            .await
        {
            return Err(AceError::msg(format!(
                "{error}. Failed to remove Oracle staging table {staging}: {cleanup}"
            )));
        }
        return Err(error);
    }
    Ok(())
}

async fn validate_source(endpoint: &Endpoint, owner: &str, table: &str) -> AceResult<()> {
    let features = endpoint
        .execute(
            &format!(
                "SELECT 'external table' FROM SYS.ALL_EXTERNAL_TABLES
               WHERE OWNER = {owner} AND TABLE_NAME = {table}
             UNION ALL
             SELECT 'materialized view' FROM SYS.ALL_MVIEWS
               WHERE OWNER = {owner} AND MVIEW_NAME = {table}
             UNION ALL
             SELECT 'read-only table or table collation' FROM SYS.ALL_TABLES
               WHERE OWNER = {owner} AND TABLE_NAME = {table}
                 AND (READ_ONLY = 'YES' OR DEFAULT_COLLATION <> 'USING_NLS_COMP')
             UNION ALL
             SELECT 'schema default collation' FROM SYS.ALL_USERS
               WHERE USERNAME = {owner} AND DEFAULT_COLLATION <> 'USING_NLS_COMP'
             UNION ALL
             SELECT 'column default or collation' FROM SYS.ALL_TAB_COLS
               WHERE OWNER = {owner} AND TABLE_NAME = {table} AND USER_GENERATED = 'YES'
                 AND (DEFAULT_ON_NULL = 'YES' OR COLLATION <> 'USING_NLS_COMP')
             UNION ALL
             SELECT 'encrypted column' FROM SYS.ALL_ENCRYPTED_COLUMNS
               WHERE OWNER = {owner} AND TABLE_NAME = {table}
             UNION ALL
             SELECT 'encrypted LOB' FROM SYS.ALL_LOBS
               WHERE OWNER = {owner} AND TABLE_NAME = {table} AND ENCRYPT = 'YES'
             UNION ALL
             SELECT 'table trigger' FROM SYS.ALL_TRIGGERS
               WHERE TABLE_OWNER = {owner} AND TABLE_NAME = {table}
             UNION ALL
             SELECT 'row security policy' FROM SYS.ALL_POLICIES
               WHERE OBJECT_OWNER = {owner} AND OBJECT_NAME = {table}
             UNION ALL
             SELECT 'constraint type' FROM SYS.ALL_CONSTRAINTS
               WHERE OWNER = {owner} AND TABLE_NAME = {table}
                 AND CONSTRAINT_TYPE NOT IN ('P','U','R','C')"
            ),
            &CancelToken::new(),
        )
        .await?;
    if let Some(feature) = features.first().and_then(|row| row.first()) {
        return Err(unsupported(format!(
            "Oracle source table contains {feature}"
        )));
    }
    Ok(())
}

async fn read_checks(
    endpoint: &Endpoint,
    owner: &str,
    table: &str,
) -> AceResult<BTreeMap<String, String>> {
    endpoint
        .execute(
            &format!(
                "SELECT CONSTRAINT_NAME, SEARCH_CONDITION
             FROM SYS.ALL_CONSTRAINTS WHERE OWNER = {owner} AND TABLE_NAME = {table}
             AND CONSTRAINT_TYPE = 'C'"
            ),
            &CancelToken::new(),
        )
        .await?
        .iter()
        .map(|row| {
            let name = row.first().and_then(Value::as_str);
            let condition = row.get(1).and_then(Value::as_str);
            name.zip(condition)
                .map(|(name, condition)| (name.to_owned(), condition.to_owned()))
                .ok_or_else(|| unsupported("incomplete Oracle CHECK definition"))
        })
        .collect()
}

#[derive(Default)]
struct Tablespaces {
    table: String,
    indexes: BTreeMap<String, String>,
    lobs: BTreeMap<String, String>,
}

async fn read_storage(endpoint: &Endpoint, owner: &str, table: &str) -> AceResult<Tablespaces> {
    let result = endpoint
        .execute(
            &format!(
                "SELECT 'TABLE', TABLE_NAME, TABLESPACE_NAME FROM SYS.ALL_TABLES
               WHERE OWNER = {owner} AND TABLE_NAME = {table}
             UNION ALL
             SELECT 'INDEX', INDEX_NAME, TABLESPACE_NAME FROM SYS.ALL_INDEXES
               WHERE OWNER = {owner} AND TABLE_OWNER = {owner} AND TABLE_NAME = {table}
                 AND INDEX_TYPE = 'NORMAL'
             UNION ALL
             SELECT 'LOB', COLUMN_NAME, TABLESPACE_NAME FROM SYS.ALL_LOBS
               WHERE OWNER = {owner} AND TABLE_NAME = {table}"
            ),
            &CancelToken::new(),
        )
        .await?;
    let mut storage = Tablespaces::default();
    for row in &result {
        let field = |index: usize| row.get(index).and_then(Value::as_str);
        match (field(0), field(1), field(2)) {
            (Some("TABLE"), _, Some(space)) => storage.table = space.to_owned(),
            (Some("INDEX"), Some(name), Some(space)) => {
                storage.indexes.insert(name.to_owned(), space.to_owned());
            }
            (Some("LOB"), Some(name), Some(space)) => {
                storage.lobs.insert(name.to_owned(), space.to_owned());
            }
            _ => return Err(unsupported("incomplete Oracle tablespace metadata")),
        }
    }
    if storage.table.is_empty() {
        return Err(unsupported("missing Oracle source tablespace"));
    }
    Ok(storage)
}

struct SourceTable {
    meta: TableMeta,
    details: Details,
    checks: BTreeMap<String, String>,
    storage: Tablespaces,
}

fn duplicate_statements(
    dialect: &dyn Dialect,
    source: &SourceTable,
    staging: &str,
    copy_content: bool,
    names: &mut ObjectNames,
) -> AceResult<(String, Vec<String>)> {
    let SourceTable {
        meta,
        details,
        checks,
        storage,
    } = source;
    let schema = &meta.database;
    let mut not_null_columns = BTreeSet::new();
    let mut inline_checks = BTreeSet::new();
    for constraint in details
        .constraints
        .values()
        .filter(|item| item.kind == "C" && item.ordinary)
    {
        if let [column] = constraint.columns.as_slice() {
            let condition = format!("{} IS NOT NULL", dialect.quote_ident(column));
            if checks
                .get(&constraint.name)
                .is_some_and(|check| check.trim() == condition)
                && meta
                    .columns
                    .iter()
                    .any(|item| item.name == *column && !item.nullable)
            {
                not_null_columns.insert(column.as_str());
                inline_checks.insert(constraint.name.as_str());
            }
        }
    }
    let columns = meta
        .columns
        .iter()
        .map(|column| {
            let not_null = !column.nullable
                && (!column.primary_key || not_null_columns.contains(column.name.as_str()));
            column_definition(column, dialect, not_null)
                .ok_or_else(|| unsupported(format!("Oracle column definition {}", column.name)))
        })
        .collect::<AceResult<Vec<_>>>()?;
    let mut create = format!(
        "CREATE TABLE {staging} ({}) TABLESPACE {}",
        columns.join(", "),
        dialect.quote_ident(&storage.table),
    );
    for (column, space) in &storage.lobs {
        create.push_str(&format!(
            " LOB ({}) STORE AS (TABLESPACE {})",
            dialect.quote_ident(column),
            dialect.quote_ident(space),
        ));
    }
    let mut steps = Vec::new();
    if copy_content {
        let source = dialect.qualified_name(Some(schema), &meta.name);
        let names = identifiers(
            dialect,
            meta.columns.iter().map(|column| column.name.as_str()),
        );
        steps.push(format!(
            "INSERT INTO {staging} ({names}) SELECT {names} FROM {source}"
        ));
    }
    let mut indexes = BTreeMap::new();
    for index in &meta.indexes {
        if index.index_type == "LOB" {
            continue;
        }
        if !details.ordinary_indexes.contains(&index.name)
            || index.columns.is_empty()
            || index.columns.iter().any(|part| {
                part.sub_part.is_some()
                    || part.descending
                    || !meta.columns.iter().any(|column| column.name == part.name)
            })
            || indexes.contains_key(&index.name)
        {
            return Err(unsupported(format!(
                "Oracle index definition {}",
                index.name
            )));
        }
        let name = dialect.qualified_name(Some(schema), &names.next());
        let columns = identifiers(dialect, index.columns.iter().map(|part| part.name.as_str()));
        let unique = if index.unique { "UNIQUE " } else { "" };
        let space = storage.indexes.get(&index.name).ok_or_else(|| {
            unsupported(format!("missing Oracle index tablespace {}", index.name))
        })?;
        let space = dialect.quote_ident(space);
        steps.push(format!(
            "CREATE {unique}INDEX {name} ON {staging} ({columns}) TABLESPACE {space}"
        ));
        indexes.insert(index.name.clone(), name);
    }
    let mut foreign_keys = Vec::new();
    for constraint in details.constraints.values() {
        let unsupported_constraint =
            || unsupported(format!("Oracle constraint definition {}", constraint.name));
        if !constraint.ordinary {
            return Err(unsupported_constraint());
        }
        let name = dialect.quote_ident(&names.next());
        let columns = identifiers(dialect, constraint.columns.iter().map(String::as_str));
        let clause = match constraint.kind.as_str() {
            "P" | "U" if !constraint.columns.is_empty() => {
                let kind = if constraint.kind == "P" {
                    "PRIMARY KEY"
                } else {
                    "UNIQUE"
                };
                let index = constraint
                    .backing_index
                    .as_ref()
                    .and_then(|name| indexes.get(name))
                    .ok_or_else(unsupported_constraint)?;
                format!("{kind} ({columns}) USING INDEX {index}")
            }
            "C" => {
                let check = checks
                    .get(&constraint.name)
                    .ok_or_else(unsupported_constraint)?;
                if inline_checks.contains(constraint.name.as_str()) {
                    continue;
                }
                format!("CHECK (\n{check}\n)")
            }
            "R" => {
                let key = meta
                    .foreign_keys
                    .iter()
                    .find(|key| key.name == constraint.name)
                    .ok_or_else(unsupported_constraint)?;
                let owner = key
                    .ref_database
                    .as_deref()
                    .ok_or_else(unsupported_constraint)?;
                if key.columns.is_empty()
                    || key.columns.len() != key.ref_columns.len()
                    || key.on_update != "NO ACTION"
                {
                    return Err(unsupported_constraint());
                }
                let rule = match key.on_delete.as_str() {
                    "CASCADE" => " ON DELETE CASCADE",
                    "SET NULL" => " ON DELETE SET NULL",
                    "NO ACTION" => "",
                    _ => return Err(unsupported_constraint()),
                };
                let referenced = if owner == schema && key.ref_table == meta.name {
                    staging.to_owned()
                } else {
                    dialect.qualified_name(Some(owner), &key.ref_table)
                };
                let ref_columns = identifiers(dialect, key.ref_columns.iter().map(String::as_str));
                foreign_keys.push(format!(
                    "ALTER TABLE {staging} ADD CONSTRAINT {name} FOREIGN KEY ({columns}) \
                     REFERENCES {referenced} ({ref_columns}){rule}"
                ));
                continue;
            }
            _ => return Err(unsupported_constraint()),
        };
        steps.push(format!(
            "ALTER TABLE {staging} ADD CONSTRAINT {name} {clause}"
        ));
    }
    steps.extend(foreign_keys);
    if let Some(comment) = &meta.comment {
        let comment = dialect.quote_string(comment);
        steps.push(format!("COMMENT ON TABLE {staging} IS {comment}"));
    }
    for column in &meta.columns {
        if let Some(comment) = &column.comment {
            let name = dialect.quote_ident(&column.name);
            let comment = dialect.quote_string(comment);
            steps.push(format!("COMMENT ON COLUMN {staging}.{name} IS {comment}"));
        }
    }
    Ok((create, steps))
}

struct ObjectNames {
    prefix: String,
    next: usize,
}

impl ObjectNames {
    async fn new(endpoint: &Endpoint) -> AceResult<Self> {
        let result = endpoint
            .execute(
                "SELECT SUBSTR(RAWTOHEX(STANDARD_HASH(SYS_GUID(), 'SHA256')), 1, 20) FROM SYS.DUAL",
                &CancelToken::new(),
            )
            .await?;
        let guid = result
            .first()
            .and_then(|row| row.first())
            .and_then(Value::as_str)
            .filter(|value| value.len() == 20 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(|| AceError::msg("Oracle did not return a valid object name identifier"))?;
        Ok(Self {
            prefix: format!("ACE_{guid}"),
            next: 0,
        })
    }

    fn next(&mut self) -> String {
        self.next += 1;
        format!("{}_{:05X}", self.prefix, self.next)
    }
}

async fn exists(endpoint: &Endpoint, sql: &str) -> AceResult<bool> {
    Ok(!endpoint.execute(sql, &CancelToken::new()).await?.is_empty())
}

fn unsupported(reason: impl Into<String>) -> AceError {
    AceError::NotSupported(reason.into())
}
