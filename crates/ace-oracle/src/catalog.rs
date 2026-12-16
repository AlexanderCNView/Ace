use crate::query_error;
use ace_core::{AceError, AceResult};
use ace_driver::{
    ColumnMeta, DatabaseObject, ForeignKeyMeta, IndexColumn, IndexMeta, ObjectKind, TableMeta,
    TriggerMeta,
};
use oracledb::{Connection, Row, ToDbValue};
use std::collections::HashMap;

pub(crate) struct SessionIdentity {
    pub user: String,
    pub schema: String,
}

pub(crate) fn session_identity(connection: &Connection) -> AceResult<SessionIdentity> {
    let row = connection
        .query_row(
            "SELECT SYS_CONTEXT('USERENV', 'SESSION_USER'), SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM SYS.DUAL",
            &[],
        )
        .map_err(query_error)?;
    Ok(SessionIdentity {
        user: row.get(0).map_err(query_error)?,
        schema: row.get(1).map_err(query_error)?,
    })
}

const BROWSABLE_OBJECTS: &str = "'TABLE', 'VIEW', 'MATERIALIZED VIEW', 'FUNCTION', 'PROCEDURE'";

/// List application users only: probe ALL_USERS with EXISTS so cost does not grow with object count; always keep the current schema.
pub(crate) fn schemas(connection: &Connection) -> AceResult<Vec<String>> {
    let sql = format!(
        "SELECT u.username FROM SYS.ALL_USERS u
         WHERE u.oracle_maintained = 'N' AND EXISTS (
           SELECT 1 FROM SYS.ALL_OBJECTS o
           WHERE o.owner = u.username AND o.object_type IN ({BROWSABLE_OBJECTS})
         )
         UNION SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM SYS.DUAL
         ORDER BY 1"
    );
    select(connection, &sql, &[], |row| row.get(0))
}

pub(crate) fn objects(connection: &Connection, schema: &str) -> AceResult<Vec<DatabaseObject>> {
    let sql = format!(
        "SELECT object_name, object_type
         FROM SYS.ALL_OBJECTS
         WHERE owner = :1 AND object_type IN ({BROWSABLE_OBJECTS})
         ORDER BY object_name, object_type"
    );
    let rows = select(connection, &sql, &[&schema], |row| {
        let kind = match row.get::<&str>(1)? {
            "VIEW" | "MATERIALIZED VIEW" => ObjectKind::View,
            "FUNCTION" => ObjectKind::Function,
            "PROCEDURE" => ObjectKind::Procedure,
            _ => ObjectKind::Table,
        };
        Ok(DatabaseObject {
            name: row.get(0)?,
            kind,
            engine: None,
            rows_estimate: None,
            data_length: None,
            comment: None,
            pinned: false,
        })
    })?;
    Ok(rows)
}

pub(crate) fn table(connection: &Connection, schema: &str, table: &str) -> AceResult<TableMeta> {
    let mut columns = select(
        connection,
        "SELECT c.column_name, c.data_type, c.data_length, c.char_length, c.char_used,
                c.data_precision, c.data_scale, c.nullable, c.identity_column, c.column_id,
                cm.comments,
                CASE WHEN EXISTS (
                  SELECT 1 FROM SYS.ALL_CONSTRAINTS p
                  JOIN SYS.ALL_CONS_COLUMNS pc ON pc.owner = p.owner AND pc.constraint_name = p.constraint_name
                  WHERE p.owner = c.owner AND p.table_name = c.table_name
                    AND p.constraint_type = 'P' AND pc.column_name = c.column_name
                ) THEN 'Y' ELSE 'N' END,
                c.virtual_column, c.hidden_column
         FROM SYS.ALL_TAB_COLS c
         LEFT JOIN SYS.ALL_COL_COMMENTS cm ON cm.owner = c.owner
            AND cm.table_name = c.table_name AND cm.column_name = c.column_name
         WHERE c.owner = :1 AND c.table_name = :2 AND c.user_generated = 'YES'
         ORDER BY c.column_id",
        &[&schema, &table],
        column,
    )?;
    if columns.is_empty() {
        return Err(AceError::Query(format!(
            "Oracle table or view has no visible columns: {schema}.{table}"
        )));
    }
    let defaults = select(
        connection,
        "SELECT column_name, data_default FROM SYS.ALL_TAB_COLUMNS
         WHERE owner = :1 AND table_name = :2 AND default_length > 0",
        &[&schema, &table],
        |row| Ok((row.get::<String>(0)?, row.get::<Option<String>>(1)?)),
    )?;
    let mut defaults: HashMap<_, _> = defaults.into_iter().collect();
    for column in &mut columns {
        column.default = defaults
            .remove(&column.name)
            .flatten()
            .map(|value| value.trim().to_owned());
    }

    let comments = select(
        connection,
        "SELECT comments FROM SYS.ALL_TAB_COMMENTS WHERE owner = :1 AND table_name = :2",
        &[&schema, &table],
        |row| row.get::<Option<String>>(0),
    )?;

    Ok(TableMeta {
        name: table.to_owned(),
        database: schema.to_owned(),
        engine: None,
        charset: None,
        collation: None,
        comment: comments.into_iter().flatten().next(),
        auto_increment: None,
        create_options: None,
        columns,
        indexes: indexes(connection, schema, table)?,
        foreign_keys: foreign_keys(connection, schema, table)?,
        create_sql: None,
    })
}

fn column(row: Row) -> Result<ColumnMeta, oracledb::Error> {
    let data_type: String = row.get(1)?;
    let byte_length: u64 = row.get(2)?;
    let char_length: Option<u64> = row.get(3)?;
    let char_semantics: Option<&str> = row.get(4)?;
    let precision: Option<u32> = row.get(5)?;
    let scale: Option<i32> = row.get(6)?;
    let full_type = match data_type.as_str() {
        "CHAR" | "VARCHAR2" if char_semantics == Some("C") => {
            format!("{data_type}({} CHAR)", char_length.unwrap_or(byte_length))
        }
        "CHAR" | "VARCHAR2" => format!("{data_type}({byte_length} BYTE)"),
        "NCHAR" | "NVARCHAR2" => {
            format!("{data_type}({})", char_length.unwrap_or(byte_length))
        }
        "RAW" => format!("{data_type}({byte_length})"),
        "NUMBER" => match (precision, scale) {
            (Some(precision), Some(scale)) => format!("NUMBER({precision},{scale})"),
            (Some(precision), None) => format!("NUMBER({precision})"),
            (None, Some(scale)) => format!("NUMBER(*,{scale})"),
            (None, None) => data_type.clone(),
        },
        "FLOAT" => match precision {
            Some(precision) => format!("FLOAT({precision})"),
            None => data_type.clone(),
        },
        _ => data_type.clone(),
    };
    Ok(ColumnMeta {
        name: row.get(0)?,
        data_type,
        full_type,
        nullable: row.get::<&str>(7)? == "Y",
        primary_key: row.get::<&str>(11)? == "Y",
        auto_increment: row.get::<Option<&str>>(8)? == Some("YES"),
        default: None,
        extra: if row.get::<&str>(12)? == "YES" {
            Some("VIRTUAL".into())
        } else if row.get::<&str>(13)? == "YES" {
            Some("INVISIBLE".into())
        } else {
            None
        },
        comment: row.get(10)?,
        charset: None,
        collation: None,
        unsigned: false,
        zerofill: false,
        character_maximum_length: char_length.filter(|length| *length > 0),
        numeric_precision: precision,
        numeric_scale: scale.and_then(|scale| u32::try_from(scale).ok()),
        ordinal_position: row.get::<Option<u32>>(9)?.unwrap_or_default(),
    })
}

pub(crate) fn indexes(
    connection: &Connection,
    schema: &str,
    table: &str,
) -> AceResult<Vec<IndexMeta>> {
    let rows = select(
        connection,
        "SELECT i.owner, i.index_name, i.uniqueness, i.index_type, c.column_name, c.descend,
                CASE WHEN EXISTS (
                  SELECT 1 FROM SYS.ALL_CONSTRAINTS p
                  WHERE p.owner = i.table_owner AND p.table_name = i.table_name
                    AND p.constraint_type = 'P' AND p.index_owner = i.owner
                    AND p.index_name = i.index_name
                ) THEN 'Y' ELSE 'N' END
         FROM SYS.ALL_INDEXES i
         JOIN SYS.ALL_IND_COLUMNS c ON c.index_owner = i.owner AND c.index_name = i.index_name
         WHERE i.table_owner = :1 AND i.table_name = :2
         ORDER BY i.owner, i.index_name, c.column_position",
        &[&schema, &table],
        |row| {
            Ok((
                row.get::<String>(0)?,
                IndexMeta {
                    name: row.get(1)?,
                    unique: row.get::<&str>(2)? == "UNIQUE",
                    primary: row.get::<&str>(6)? == "Y",
                    index_type: row.get(3)?,
                    comment: None,
                    columns: Vec::new(),
                },
                IndexColumn {
                    name: row.get(4)?,
                    descending: row.get::<&str>(5)? == "DESC",
                    sub_part: None,
                },
            ))
        },
    )?;
    let mut indexes: Vec<IndexMeta> = Vec::new();
    let mut previous_owner = String::new();
    for (owner, mut index, column) in rows {
        if let Some(previous) = indexes.last_mut() {
            if previous_owner == owner && previous.name == index.name {
                previous.columns.push(column);
                continue;
            }
        }
        previous_owner = owner;
        index.columns.push(column);
        indexes.push(index);
    }
    Ok(indexes)
}

pub(crate) fn foreign_keys(
    connection: &Connection,
    schema: &str,
    table: &str,
) -> AceResult<Vec<ForeignKeyMeta>> {
    let rows = select(
        connection,
        "SELECT fk.constraint_name, fc.column_name, pk.owner, pk.table_name,
                pc.column_name, fk.delete_rule
         FROM SYS.ALL_CONSTRAINTS fk
         JOIN SYS.ALL_CONS_COLUMNS fc ON fc.owner = fk.owner AND fc.constraint_name = fk.constraint_name
         JOIN SYS.ALL_CONSTRAINTS pk ON pk.owner = fk.r_owner AND pk.constraint_name = fk.r_constraint_name
         JOIN SYS.ALL_CONS_COLUMNS pc ON pc.owner = pk.owner AND pc.constraint_name = pk.constraint_name
            AND pc.position = fc.position
         WHERE fk.owner = :1 AND fk.table_name = :2 AND fk.constraint_type = 'R'
         ORDER BY fk.constraint_name, fc.position",
        &[&schema, &table],
        |row| {
            Ok((
                ForeignKeyMeta {
                    name: row.get(0)?,
                    columns: Vec::new(),
                    ref_database: Some(row.get(2)?),
                    ref_table: row.get(3)?,
                    ref_columns: Vec::new(),
                    on_update: "NO ACTION".into(),
                    on_delete: row.get(5)?,
                },
                row.get::<String>(1)?,
                row.get::<String>(4)?,
            ))
        },
    )?;
    let mut keys: Vec<ForeignKeyMeta> = Vec::new();
    for (mut key, col, referenced_col) in rows {
        if let Some(previous) = keys.last_mut().filter(|previous| previous.name == key.name) {
            previous.columns.push(col);
            previous.ref_columns.push(referenced_col);
        } else {
            key.columns.push(col);
            key.ref_columns.push(referenced_col);
            keys.push(key);
        }
    }
    Ok(keys)
}

pub(crate) fn triggers(
    connection: &Connection,
    schema: &str,
    table: &str,
) -> AceResult<Vec<TriggerMeta>> {
    let mut triggers = select(
        connection,
        "SELECT trigger_name, trigger_type, triggering_event, trigger_body, owner
         FROM SYS.ALL_TRIGGERS WHERE table_owner = :1 AND table_name = :2",
        &[&schema, &table],
        |row| {
            Ok(TriggerMeta {
                name: row.get(0)?,
                timing: row.get(1)?,
                event: row.get(2)?,
                statement: row.get::<Option<String>>(3)?.unwrap_or_default(),
                definer: Some(row.get(4)?),
            })
        },
    )?;
    triggers.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(triggers)
}

fn select<T>(
    connection: &Connection,
    sql: &str,
    params: &[&dyn ToDbValue],
    convert: impl FnMut(Row) -> Result<T, oracledb::Error>,
) -> AceResult<Vec<T>> {
    let rows = connection.query(sql, params).map_err(query_error)?;
    let mut convert = convert;
    rows.map(|row| row.and_then(&mut convert))
        .collect::<Result<_, _>>()
        .map_err(query_error)
}
