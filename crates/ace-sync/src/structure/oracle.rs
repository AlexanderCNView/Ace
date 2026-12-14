// Created by worker on 2026-12-05

use crate::Endpoint;
use ace_core::{AceError, AceResult, Value};
use ace_driver::{CancelToken, ColumnMeta, Dialect, TableMeta};
use std::collections::{BTreeMap, BTreeSet};

mod duplicate;
pub use duplicate::duplicate_oracle_table;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Constraint {
    pub kind: String,
    pub name: String,
    pub columns: Vec<String>,
    pub backing_index: Option<String>,
    pub ordinary: bool,
    pub generated: bool,
    pub check: Option<String>,
}

pub(super) struct Details {
    pub constraints: BTreeMap<String, Constraint>,
    pub ordinary_table: bool,
    pub ordinary_indexes: BTreeSet<String>,
}

pub(super) async fn details(
    endpoint: &Endpoint,
    table: &TableMeta,
    cancel: &CancelToken,
) -> AceResult<Details> {
    let dialect = endpoint.connection.dialect();
    let owner = dialect.quote_string(&endpoint.namespace);
    let name = dialect.quote_string(&table.name);
    let result = endpoint
        .execute(
            &format!(
                "SELECT c.CONSTRAINT_NAME, c.CONSTRAINT_TYPE, c.INDEX_NAME,
                        c.STATUS, c.VALIDATED, c.DEFERRABLE, cc.COLUMN_NAME, c.GENERATED,
                        c.SEARCH_CONDITION_VC
                   FROM SYS.ALL_CONSTRAINTS c
                   LEFT JOIN SYS.ALL_CONS_COLUMNS cc ON cc.OWNER = c.OWNER
                    AND cc.CONSTRAINT_NAME = c.CONSTRAINT_NAME
                   WHERE c.OWNER = {owner} AND c.TABLE_NAME = {name}
                    AND c.CONSTRAINT_TYPE IN ('P', 'U', 'R', 'C')
                   ORDER BY c.CONSTRAINT_NAME, cc.POSITION"
            ),
            cancel,
        )
        .await?;
    let mut constraints = BTreeMap::new();
    for row in result {
        let field = |index: usize| row.get(index).and_then(Value::as_str);
        let key =
            field(0).ok_or_else(|| AceError::Query("Oracle constraint name is missing".into()))?;
        let constraint = constraints
            .entry(key.to_owned())
            .or_insert_with(|| Constraint {
                kind: field(1).unwrap_or_default().into(),
                name: key.into(),
                columns: Vec::new(),
                backing_index: field(2).map(str::to_owned),
                ordinary: field(3) == Some("ENABLED")
                    && field(4) == Some("VALIDATED")
                    && field(5) == Some("NOT DEFERRABLE"),
                generated: field(7) == Some("GENERATED NAME"),
                check: field(8).map(str::to_owned),
            });
        if let Some(column) = field(6) {
            constraint.columns.push(column.into());
        }
    }
    let ordinary_table = endpoint
        .execute(
            &format!(
                "SELECT COUNT(*) FROM SYS.ALL_TABLES
                  WHERE OWNER = {owner} AND TABLE_NAME = {name}
                    AND TEMPORARY = 'N' AND PARTITIONED = 'NO'
                    AND IOT_TYPE IS NULL AND CLUSTER_NAME IS NULL AND NESTED = 'NO'
                    AND SECONDARY = 'N'"
            ),
            cancel,
        )
        .await?
        .first()
        .and_then(|row| row.first())
        .is_some_and(|value| value.to_string() == "1");
    let indexes = endpoint
        .execute(
            &format!(
                "SELECT INDEX_NAME FROM SYS.ALL_INDEXES
                   WHERE TABLE_OWNER = {owner} AND OWNER = {owner} AND TABLE_NAME = {name}
                     AND INDEX_TYPE = 'NORMAL' AND PARTITIONED = 'NO'
                     AND STATUS = 'VALID' AND VISIBILITY = 'VISIBLE'"
            ),
            cancel,
        )
        .await?;
    let ordinary_indexes = indexes
        .iter()
        .filter_map(|row| row.first().and_then(Value::as_str).map(str::to_owned))
        .collect();
    Ok(Details {
        constraints,
        ordinary_table,
        ordinary_indexes,
    })
}

pub(super) fn column_definition(
    column: &ColumnMeta,
    dialect: &dyn Dialect,
    not_null: bool,
) -> Option<String> {
    if column.auto_increment
        || column.ordinal_position == 0
        || column.extra.as_ref().is_some_and(|value| !value.is_empty())
    {
        return None;
    }
    let mut definition = format!(
        "{} {}",
        dialect.quote_ident(&column.name),
        type_definition(column)?
    );
    if let Some(default) = effective_default(column) {
        definition.push_str(" DEFAULT ");
        definition.push_str(default_expression(default)?);
    }
    if not_null {
        definition.push_str(" NOT NULL");
    }
    Some(definition)
}

pub(super) fn effective_default(column: &ColumnMeta) -> Option<&str> {
    column
        .default
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.eq_ignore_ascii_case("NULL"))
}

pub(super) fn type_definition(column: &ColumnMeta) -> Option<&str> {
    let full = column.full_type.trim();
    let data_type = column.data_type.trim().to_ascii_uppercase();
    if !matches!(
        data_type.split('(').next()?.trim(),
        "VARCHAR2"
            | "NVARCHAR2"
            | "CHAR"
            | "NCHAR"
            | "NUMBER"
            | "FLOAT"
            | "BINARY_FLOAT"
            | "BINARY_DOUBLE"
            | "DATE"
            | "TIMESTAMP"
            | "TIMESTAMP WITH TIME ZONE"
            | "TIMESTAMP WITH LOCAL TIME ZONE"
            | "RAW"
            | "CLOB"
            | "NCLOB"
            | "BLOB"
    ) || !full
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b" _(),-*".contains(&byte))
    {
        return None;
    }
    Some(full)
}

pub(super) fn default_expression(default: &str) -> Option<&str> {
    let default = default.trim();
    let upper = default.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "NULL"
            | "SYSDATE"
            | "SYSTIMESTAMP"
            | "CURRENT_DATE"
            | "CURRENT_TIMESTAMP"
            | "LOCALTIMESTAMP"
    ) || (!default.is_empty()
        && default
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b".+-eE".contains(&byte))
        && default.parse::<f64>().is_ok())
        || is_quoted_literal(default)
    {
        return Some(default);
    }
    let (function, precision) = upper.split_once('(')?;
    if matches!(function, "CURRENT_TIMESTAMP" | "LOCALTIMESTAMP")
        && precision
            .strip_suffix(')')
            .and_then(|precision| precision.parse::<u8>().ok())
            .is_some_and(|precision| precision <= 9)
    {
        return Some(default);
    }
    None
}

fn is_quoted_literal(default: &str) -> bool {
    let quoted = default.strip_prefix('N').unwrap_or(default);
    let Some(inside) = quoted
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
    else {
        return false;
    };
    let mut chars = inside.chars();
    while let Some(ch) = chars.next() {
        if ch == '\'' && chars.next() != Some('\'') {
            return false;
        }
    }
    true
}
