//! Structure reading for PostgreSQL-family and SQLite engines: enrich driver metadata with foreign keys, ordinary indexes, and complex-feature flags.

use super::{identifiers, Definition, Key, Table};
use crate::engine::Family;
use crate::Endpoint;
use ace_core::{AceError, AceResult, Value};
use ace_driver::{
    CancelToken, ColumnMeta, Dialect, ForeignKeyMeta, IndexColumn, IndexMeta, TableMeta,
};
use std::collections::{BTreeMap, BTreeSet};

const SEPARATOR: char = '\u{1f}';

pub(super) async fn enrich(
    endpoint: &Endpoint,
    meta: &mut TableMeta,
    cancel: &CancelToken,
) -> AceResult<()> {
    match endpoint.family() {
        Family::Postgres => enrich_postgres(endpoint, meta, cancel).await,
        Family::Sqlite => enrich_sqlite(endpoint, meta, cancel).await,
        Family::Mysql | Family::Oracle => Ok(()),
    }
}

fn text(row: &[Value], index: usize) -> &str {
    row.get(index).and_then(Value::as_str).unwrap_or_default()
}

async fn enrich_postgres(
    endpoint: &Endpoint,
    meta: &mut TableMeta,
    cancel: &CancelToken,
) -> AceResult<()> {
    let table = meta.name.clone();
    const RELATION: &str =
        "(SELECT c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                             WHERE n.nspname = $1::text AND c.relname = $2::text)";

    // format_type puts precision before the time-zone suffix, so the driver-assembled type name cannot be used in DDL as-is.
    let columns = endpoint.query_table(&format!(
            "SELECT attname::text, format_type(atttypid, atttypmod), COALESCE(to_jsonb(a) ->> 'attgenerated', '')
             FROM pg_attribute a WHERE attrelid = {RELATION} AND attnum > 0 AND NOT attisdropped ORDER BY attnum"
        ),
        &table,
        cancel,
    )
    .await?;
    if columns.len() != meta.columns.len() {
        return Err(AceError::msg("Incomplete column metadata"));
    }
    for (column, row) in meta.columns.iter_mut().zip(&columns) {
        if text(row, 0) != column.name {
            return Err(AceError::msg("Column metadata changed"));
        }
        column.full_type = text(row, 1).into();
        if !text(row, 2).is_empty() {
            column.extra = Some("generated".into());
        }
    }

    let foreign_keys = endpoint.query_table(&format!(
            "SELECT con.conname::text, rn.nspname::text, rc.relname::text,
                    string_agg(a.attname::text, chr(31) ORDER BY k.ord),
                    string_agg(ra.attname::text, chr(31) ORDER BY k.ord),
                    CASE WHEN con.condeferrable OR con.confmatchtype = 'f' THEN '?' ELSE con.confupdtype::text END,
                    con.confdeltype::text
             FROM pg_constraint con
             JOIN pg_class rc ON rc.oid = con.confrelid JOIN pg_namespace rn ON rn.oid = rc.relnamespace
             CROSS JOIN LATERAL unnest(con.conkey, con.confkey) WITH ORDINALITY AS k(attnum, refnum, ord)
             JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.attnum
             JOIN pg_attribute ra ON ra.attrelid = con.confrelid AND ra.attnum = k.refnum
             WHERE con.conrelid = {RELATION} AND con.contype = 'f'
             GROUP BY con.oid, con.conname, rn.nspname, rc.relname, con.condeferrable,
                      con.confmatchtype, con.confupdtype, con.confdeltype
             ORDER BY 1"
        ),
        &table,
        cancel,
    )
    .await?;
    let rule = |code: &str| {
        match code {
            "a" => "NO ACTION",
            "r" => "RESTRICT",
            "c" => "CASCADE",
            "n" => "SET NULL",
            "d" => "SET DEFAULT",
            _ => "UNSUPPORTED",
        }
        .to_owned()
    };
    let names = |row: &[Value], index| {
        text(row, index)
            .split(SEPARATOR)
            .map(str::to_owned)
            .collect()
    };
    meta.foreign_keys = foreign_keys
        .iter()
        .map(|row| ForeignKeyMeta {
            name: text(row, 0).into(),
            ref_database: Some(text(row, 1).into()),
            ref_table: text(row, 2).into(),
            columns: names(row, 3),
            ref_columns: names(row, 4),
            on_update: rule(text(row, 5)),
            on_delete: rule(text(row, 6)),
        })
        .collect();

    // Indexes that are not constraints; keep the full definition when CREATE INDEX cannot reproduce them, for diff notes only.
    let indexes = endpoint.query_table(&format!(
            "SELECT ic.relname::text, pg_get_indexdef(i.indexrelid),
                    (i.indpred IS NOT NULL OR i.indexprs IS NOT NULL OR am.amname <> 'btree'
                     OR NOT i.indisvalid OR pg_get_indexdef(i.indexrelid) LIKE '% INCLUDE %')::text,
                    att.attname::text, pg_get_indexdef(i.indexrelid, k.n, true), i.indisunique::text
             FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid
             JOIN pg_am am ON am.oid = ic.relam
             CROSS JOIN LATERAL generate_series(1, i.indnatts) k(n)
             LEFT JOIN pg_attribute att ON att.attrelid = i.indrelid AND att.attnum = i.indkey[k.n - 1]
             WHERE i.indrelid = {RELATION}
               AND NOT EXISTS (SELECT 1 FROM pg_constraint con WHERE con.conindid = i.indexrelid)
             ORDER BY 1, k.n"
        ),
        &table,
        cancel,
    )
    .await?;
    let dialect = endpoint.connection.dialect();
    for row in &indexes {
        let name = text(row, 0);
        let column = text(row, 3);
        let expression = text(row, 4);
        let simple = text(row, 2) == "false"
            && !column.is_empty()
            && (expression == column || expression == dialect.quote_ident(column));
        let index = match meta.indexes.iter().position(|index| index.name == name) {
            Some(position) => &mut meta.indexes[position],
            None => {
                meta.indexes.push(IndexMeta {
                    name: name.into(),
                    primary: false,
                    unique: text(row, 5) == "true",
                    columns: Vec::new(),
                    index_type: "BTREE".into(),
                    comment: None,
                });
                meta.indexes.last_mut().expect("index just added")
            }
        };
        if !simple {
            index.index_type = text(row, 1).into();
        }
        index.columns.push(IndexColumn {
            name: column.into(),
            sub_part: None,
            descending: false,
        });
    }

    let flags = endpoint.query_table(&format!(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint
             WHERE conrelid = {RELATION} AND contype NOT IN ('p', 'u', 'f', 'n')
             UNION ALL SELECT 'complex table' FROM pg_class WHERE oid = {RELATION} AND
               (relkind <> 'r' OR relispartition OR relrowsecurity OR relhasrules OR
                EXISTS (SELECT 1 FROM pg_inherits WHERE inhrelid = pg_class.oid OR inhparent = pg_class.oid))
             ORDER BY 1"
        ),
        &table,
        cancel,
    )
    .await?;
    if !flags.is_empty() {
        let flags: Vec<_> = flags.iter().map(|row| text(row, 0)).collect();
        meta.create_options = Some(flags.join("; "));
    }
    Ok(())
}

async fn enrich_sqlite(
    endpoint: &Endpoint,
    meta: &mut TableMeta,
    cancel: &CancelToken,
) -> AceResult<()> {
    let table = Value::from(meta.name.as_str());
    for index in &mut meta.indexes {
        let name = Value::from(index.name.as_str());
        let parts = endpoint.query("SELECT name, \"desc\", coll FROM pragma_index_xinfo(?) WHERE key = 1 ORDER BY seqno",
            std::slice::from_ref(&name),
            cancel,
        )
        .await?;
        let partial = endpoint
            .query(
                "SELECT partial FROM pragma_index_list(?) WHERE name = ?",
                &[table.clone(), name],
                cancel,
            )
            .await?;
        let mut simple = partial == [vec![Value::I64(0)]] && parts.len() == index.columns.len();
        for (column, part) in index.columns.iter_mut().zip(&parts) {
            column.descending = part.get(1) == Some(&Value::I64(1));
            simple &= text(part, 2) == "BINARY";
        }
        if !simple {
            index.index_type = "complex".into();
        }
    }
    Ok(())
}

pub(super) fn table(meta: TableMeta, dialect: &dyn Dialect, family: Family) -> Table {
    let sqlite = family == Family::Sqlite;
    let create_sql = meta.create_sql.as_deref().unwrap_or("");
    let special = meta
        .create_options
        .as_deref()
        .is_some_and(|flags| !flags.is_empty())
        || sqlite
            && [
                "CHECK",
                "GENERATED",
                "VIRTUAL",
                "WITHOUT ROWID",
                "STRICT",
                "COLLATE",
                "CONFLICT",
                "REFERENCES",
                "AS",
            ]
            .iter()
            .any(|keyword| crate::engine::sqlite_ddl_has_keyword(create_sql, keyword));
    let primary_index = meta.indexes.iter().find(|index| index.primary);
    let primary: Vec<String> = match primary_index {
        Some(index) => index.columns.iter().map(|part| part.name.clone()).collect(),
        None => meta
            .columns
            .iter()
            .filter(|column| column.primary_key)
            .map(|column| column.name.clone())
            .collect(),
    };
    // SQLite AUTOINCREMENT can only appear in a column definition.
    let autoincrement = (sqlite && crate::engine::sqlite_ddl_has_keyword(create_sql, "AUTOINCREMENT"))
        .then(|| primary.first().filter(|_| primary.len() == 1))
        .flatten();

    let columns = meta
        .columns
        .iter()
        .map(|column| {
            let mut sql = definition(dialect, family, column);
            if autoincrement == Some(&column.name) {
                if let Some(sql) = &mut sql {
                    sql.push_str(" PRIMARY KEY AUTOINCREMENT");
                }
            }
            (column.name.clone(), Definition::column(sql, column))
        })
        .collect();

    let mut keys = BTreeMap::new();
    if !primary.is_empty() && autoincrement.is_none() {
        let name = primary_index
            .map(|index| index.name.clone())
            .unwrap_or_default();
        let columns = identifiers(dialect, primary.iter().map(String::as_str));
        let definition = match family {
            Family::Postgres => format!(
                "CONSTRAINT {} PRIMARY KEY ({columns})",
                dialect.quote_ident(&name)
            ),
            _ => format!("PRIMARY KEY ({columns})"),
        };
        keys.insert(
            "primary".to_owned(),
            Key {
                name,
                definition: Definition::from_sql(definition),
                columns: primary,
                descending: Vec::new(),
                is_constraint: true,
                primary: true,
                unique: true,
            },
        );
    }
    for index in meta.indexes.iter().filter(|index| !index.primary) {
        let columns: Vec<_> = index.columns.iter().map(|part| part.name.clone()).collect();
        let descending: Vec<_> = index.columns.iter().map(|part| part.descending).collect();
        let list = identifiers(dialect, columns.iter().map(String::as_str));
        let constraint = match family {
            Family::Postgres => index.index_type == "UNIQUE",
            _ => index.name.starts_with("sqlite_autoindex_"),
        };
        let simple = matches!(index.index_type.as_str(), "BTREE" | "UNIQUE")
            && !columns.is_empty()
            && index
                .columns
                .iter()
                .all(|part| !part.name.is_empty() && part.sub_part.is_none())
            && !(constraint && descending.contains(&true));
        let (identifier, sql) = if constraint {
            let sql = match family {
                Family::Postgres => format!(
                    "CONSTRAINT {} UNIQUE ({list})",
                    dialect.quote_ident(&index.name)
                ),
                _ => format!("UNIQUE ({list})"),
            };
            let identifier = match family {
                Family::Postgres => format!("unique:{}", index.name),
                _ => format!("unique:{list}"),
            };
            (identifier, sql)
        } else {
            let unique = if index.unique { "UNIQUE " } else { "" };
            let order: Vec<_> = descending
                .iter()
                .map(|&desc| if desc { "DESC" } else { "ASC" })
                .collect();
            let sql = format!(
                "{unique}INDEX {} ({list}) {}",
                dialect.quote_ident(&index.name),
                order.join(" ")
            );
            (format!("index:{}", index.name), sql)
        };
        let definition = if simple {
            Definition::from_sql(sql)
        } else {
            Definition::unsupported(format!("{sql} {}", index.index_type))
        };
        keys.insert(
            identifier,
            Key {
                is_constraint: constraint,
                ..Key::index(index, definition)
            },
        );
    }
    Table {
        ordinary: !special && !meta.columns.is_empty(),
        options: Some(String::new()),
        options_display: meta.create_options.clone().unwrap_or_default(),
        meta,
        columns,
        keys,
        unsupported_foreign_keys: BTreeSet::new(),
    }
}

/// DDL only accepts built-in type syntax so custom types from another database are not copied over.
fn builtin(raw: &str) -> bool {
    let mut base = raw.trim().to_ascii_lowercase();
    if let Some(start) = base.find('(') {
        let Some(end) = base.find(')') else {
            return false;
        };
        if end <= start + 1
            || !base[start + 1..end]
                .split(',')
                .all(|n| n.trim().parse::<u32>().is_ok())
        {
            return false;
        }
        base.replace_range(start..=end, "");
    }
    matches!(
        base.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .as_str(),
        "int"
            | "integer"
            | "smallint"
            | "bigint"
            | "tinyint"
            | "mediumint"
            | "real"
            | "double"
            | "double precision"
            | "float"
            | "numeric"
            | "decimal"
            | "bool"
            | "boolean"
            | "char"
            | "varchar"
            | "character varying"
            | "character"
            | "text"
            | "clob"
            | "uuid"
            | "json"
            | "jsonb"
            | "blob"
            | "bytea"
            | "date"
            | "datetime"
            | "timestamp"
            | "time"
            | "time without time zone"
            | "time with time zone"
            | "timestamp without time zone"
            | "timestamp with time zone"
    )
}

fn definition(dialect: &dyn Dialect, family: Family, column: &ColumnMeta) -> Option<String> {
    let postgres = family == Family::Postgres;
    let extra = column.extra.as_deref().unwrap_or_default();
    if !builtin(&column.full_type)
        || !matches!(extra, "" | "identity by default" | "identity always")
        || postgres && (column.collation.is_some() || column.comment.is_some())
    {
        return None;
    }
    let mut sql = format!("{} {}", dialect.quote_ident(&column.name), column.full_type);
    if column.auto_increment && postgres {
        sql.push_str(if extra == "identity always" {
            " GENERATED ALWAYS AS IDENTITY"
        } else {
            " GENERATED BY DEFAULT AS IDENTITY"
        });
    }
    if !column.nullable {
        sql.push_str(" NOT NULL");
    }
    if let Some(default) = column.default.as_deref().filter(|_| !column.auto_increment) {
        sql.push_str(" DEFAULT ");
        sql.push_str(&default_literal(dialect, postgres, column, default)?);
    }
    Some(sql)
}

fn default_literal(
    dialect: &dyn Dialect,
    postgres: bool,
    column: &ColumnMeta,
    default: &str,
) -> Option<String> {
    let upper = default.to_ascii_uppercase();
    let temporal = ["timestamp", "datetime", "date", "time"]
        .iter()
        .any(|kind| column.data_type.to_ascii_lowercase().starts_with(kind));
    if temporal
        && matches!(
            upper.as_str(),
            "CURRENT_TIMESTAMP" | "CURRENT_TIMESTAMP()" | "CURRENT_DATE" | "CURRENT_TIME"
        )
    {
        return Some(default.into());
    }
    if default.parse::<i128>().is_ok() || matches!(upper.as_str(), "TRUE" | "FALSE" | "NULL") {
        return Some(default.into());
    }
    // PostgreSQL displays string defaults as 'value'::type.
    let quoted = match default.rfind("'::").filter(|_| postgres) {
        Some(end) => &default[..=end],
        None => default,
    };
    let inner = quoted.strip_prefix('\'')?.strip_suffix('\'')?;
    if inner.contains('\\') || inner.replace("''", "").contains('\'') {
        return None;
    }
    Some(dialect.quote_string(&inner.replace("''", "'")))
}
