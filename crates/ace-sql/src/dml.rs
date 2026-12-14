//! Helpers for Content-view row edits (Sequel Ace style UPDATE/INSERT/DELETE).

use ace_core::{EngineKind, Value};
use ace_driver::dialect::Dialect;
use std::sync::Arc;

/// Typed cell payload produced by specialized field editors or the row editor.
#[derive(Debug, Clone, PartialEq)]
pub enum CellWriteValue {
    Null,
    /// Plain text or scalar value. When `column_type` indicates a textual/date/UUID
    /// column, values are always quoted even if they look numeric or equal `"NULL"`.
    Scalar {
        raw: String,
        column_type: Option<String>,
    },
    /// Validated JSON string. Emits `::json` / `::jsonb` casts on PostgreSQL when known.
    Json {
        text: String,
        column_type: Option<String>,
    },
    /// Raw binary bytes (BLOB / BYTEA / image).
    Bytes(Vec<u8>),
    /// Geometry expressed in WKT (or native PostgreSQL geometric literal) with optional SRID.
    Geometry {
        wkt: String,
        srid: Option<u32>,
        column_type: Option<String>,
    },
}

/// Format a [`CellWriteValue`] as a dialect-appropriate SQL expression.
pub fn format_write_value(dialect: &dyn Dialect, value: &CellWriteValue) -> String {
    match value {
        CellWriteValue::Null => "NULL".into(),
        CellWriteValue::Scalar { raw, column_type } => {
            if let Some(ty) = column_type.as_deref() {
                let lower = ty.to_ascii_lowercase();
                if is_numeric_column_type(&lower) && looks_numeric(raw.trim()) {
                    return raw.trim().to_string();
                }
                if is_boolean_column_type(&lower) {
                    match raw.trim().to_ascii_lowercase().as_str() {
                        "true" | "t" | "1" => {
                            return if dialect.engine().is_postgres_family() {
                                "TRUE".into()
                            } else {
                                "1".into()
                            };
                        }
                        "false" | "f" | "0" => {
                            return if dialect.engine().is_postgres_family() {
                                "FALSE".into()
                            } else {
                                "0".into()
                            };
                        }
                        _ => {}
                    }
                }
                if is_textual_column_type(&lower) {
                    return dialect.quote_string(raw);
                }
            }
            if looks_numeric(raw) {
                raw.clone()
            } else {
                dialect.quote_string(raw)
            }
        }
        CellWriteValue::Json { text, column_type } => {
            let quoted = dialect.quote_string(text);
            if dialect.engine().is_postgres_family() {
                let lower = column_type
                    .as_deref()
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if lower.contains("jsonb") {
                    return format!("{quoted}::jsonb");
                }
                if lower.contains("json") {
                    return format!("{quoted}::json");
                }
            }
            quoted
        }
        CellWriteValue::Bytes(bytes) => dialect.format_value(&Value::Bytes(bytes.clone())),
        CellWriteValue::Geometry {
            wkt,
            srid,
            column_type,
        } => {
            let trimmed = wkt.trim();
            let quoted = dialect.quote_string(trimmed);
            let lower_ty = column_type
                .as_deref()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            match dialect.engine() {
                EngineKind::Mysql | EngineKind::MariaDb => match srid {
                    Some(id) if *id > 0 => format!("ST_GeomFromText({quoted}, {id})"),
                    _ => format!("ST_GeomFromText({quoted})"),
                },
                EngineKind::Postgres | EngineKind::Kingbase => {
                    if is_native_pg_geometry_type(&lower_ty) {
                        quoted
                    } else if lower_ty.contains("geography") {
                        match srid {
                            Some(id) if *id > 0 => {
                                format!("ST_GeogFromText('SRID={id};' || {quoted})")
                            }
                            _ => format!("ST_GeogFromText({quoted})"),
                        }
                    } else {
                        match srid {
                            Some(id) if *id > 0 => format!("ST_GeomFromText({quoted}, {id})"),
                            _ => format!("ST_GeomFromText({quoted})"),
                        }
                    }
                }
                EngineKind::Sqlite | EngineKind::Oracle => quoted,
            }
        }
    }
}

fn is_numeric_column_type(lower: &str) -> bool {
    let base = lower.split('(').next().unwrap_or(lower).trim();
    matches!(
        base,
        "int"
            | "integer"
            | "tinyint"
            | "smallint"
            | "mediumint"
            | "bigint"
            | "int2"
            | "int4"
            | "int8"
            | "serial"
            | "bigserial"
            | "smallserial"
            | "float"
            | "float4"
            | "float8"
            | "double"
            | "double precision"
            | "real"
            | "decimal"
            | "numeric"
            | "number"
            | "year"
    ) || base.starts_with("int ")
        || base.starts_with("bigint ")
        || base.starts_with("smallint ")
        || base.starts_with("tinyint ")
        || base.starts_with("decimal")
        || base.starts_with("numeric")
}

fn is_boolean_column_type(lower: &str) -> bool {
    let base = lower.split('(').next().unwrap_or(lower).trim();
    matches!(base, "bool" | "boolean")
}

fn is_textual_column_type(lower: &str) -> bool {
    lower.contains("char")
        || lower.contains("text")
        || lower.contains("clob")
        || lower.contains("enum")
        || lower.contains("set")
        || lower.contains("uuid")
        || lower.contains("date")
        || lower.contains("time")
        || lower.contains("xml")
        || lower.contains("inet")
        || lower.contains("cidr")
        || lower.contains("macaddr")
}

fn is_native_pg_geometry_type(lower: &str) -> bool {
    let base = lower.split('(').next().unwrap_or(lower).trim();
    matches!(
        base,
        "point" | "line" | "lseg" | "box" | "path" | "polygon" | "circle"
    )
}

/// Build an UPDATE statement modifying one or more columns on a single row,
/// identifying the row using raw typed [`Value`]s so binary/null/special values
/// are formatted accurately per dialect.
pub fn build_update_row_values(
    dialect: &Arc<dyn Dialect>,
    database: &str,
    table: &str,
    assignments: &[(String, CellWriteValue)],
    pk_columns: &[(String, Value)],
    fallback_all_columns: &[(String, Value)],
) -> Result<String, String> {
    if assignments.is_empty() {
        return Err("No columns changed to update".into());
    }
    let target = dialect.qualified_name(Some(database), table);
    let set_parts: Vec<String> = assignments
        .iter()
        .map(|(col, val)| {
            format!(
                "{} = {}",
                dialect.quote_ident(col),
                format_write_value(dialect.as_ref(), val)
            )
        })
        .collect();
    let (keys, add_limit) = if !pk_columns.is_empty() {
        (pk_columns, false)
    } else if !fallback_all_columns.is_empty() {
        (
            fallback_all_columns,
            matches!(dialect.engine(), EngineKind::Mysql | EngineKind::MariaDb),
        )
    } else {
        return Err("Cannot update: unable to identify target row".into());
    };
    let where_parts: Vec<String> = keys
        .iter()
        .map(|(col, val)| match val {
            Value::Null => format!("{} IS NULL", dialect.quote_ident(col)),
            other => format!(
                "{} = {}",
                dialect.quote_ident(col),
                dialect.format_value(other)
            ),
        })
        .collect();
    let limit_suffix = if add_limit { " LIMIT 1" } else { "" };
    Ok(format!(
        "UPDATE {target} SET {} WHERE {}{limit_suffix}",
        set_parts.join(", "),
        where_parts.join(" AND ")
    ))
}

/// Build an INSERT statement from typed [`CellWriteValue`] entries.
pub fn build_insert_values(
    dialect: &Arc<dyn Dialect>,
    database: &str,
    table: &str,
    entries: &[(String, CellWriteValue)],
) -> Result<String, String> {
    if entries.is_empty() {
        return Err("No columns specified for insert".into());
    }
    let target = dialect.qualified_name(Some(database), table);
    let cols = entries
        .iter()
        .map(|(c, _)| dialect.quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let vals = entries
        .iter()
        .map(|(_, v)| format_write_value(dialect.as_ref(), v))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(format!("INSERT INTO {target} ({cols}) VALUES ({vals})"))
}

pub fn sql_literal(raw: &str, is_null: bool) -> String {
    sql_literal_quoted(raw, is_null, |s| format!("'{}'", s.replace('\'', "''")))
}

/// Quote a literal using the active SQL dialect's string escaping.
pub fn sql_literal_dialect(dialect: &dyn Dialect, raw: &str, is_null: bool) -> String {
    sql_literal_quoted(raw, is_null, |s| dialect.quote_string(s))
}

fn sql_literal_quoted(raw: &str, is_null: bool, quote: impl Fn(&str) -> String) -> String {
    if is_null || raw.eq_ignore_ascii_case("NULL") {
        return "NULL".into();
    }
    // Numeric-looking values stay unquoted for convenience; otherwise quote as string.
    if looks_numeric(raw) {
        return raw.to_string();
    }
    quote(raw)
}

fn looks_numeric(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let bytes = s.as_bytes();
    let start = if bytes[0] == b'-' {
        if bytes.len() == 1 {
            return false;
        }
        1
    } else {
        0
    };
    let rest = &bytes[start..];
    // Preserve leading-zero codes like "00123" as strings (only allow "0" or "0.xxx")
    if rest.len() > 1 && rest[0] == b'0' && rest[1] != b'.' {
        return false;
    }
    let mut seen_dot = false;
    let mut seen_digit = false;
    for &b in rest {
        if b == b'.' {
            if seen_dot {
                return false;
            }
            seen_dot = true;
        } else if b.is_ascii_digit() {
            seen_digit = true;
        } else {
            return false;
        }
    }
    seen_digit
}

pub fn build_update_row(
    dialect: &Arc<dyn Dialect>,
    database: &str,
    table: &str,
    set_column: &str,
    new_value: &str,
    set_null: bool,
    pk_columns: &[(String, String, bool)],
    fallback_all_columns: &[(String, String, bool)],
) -> Result<String, String> {
    let target = dialect.qualified_name(Some(database), table);
    let set = format!(
        "{} = {}",
        dialect.quote_ident(set_column),
        sql_literal(new_value, set_null)
    );
    let (keys, add_limit) = if !pk_columns.is_empty() {
        (pk_columns, false)
    } else if !fallback_all_columns.is_empty() {
        (
            fallback_all_columns,
            dialect.engine() == ace_core::EngineKind::Mysql
                || dialect.engine() == ace_core::EngineKind::MariaDb,
        )
    } else {
        return Err("Cannot update: unable to identify target row".into());
    };
    let where_parts: Vec<String> = keys
        .iter()
        .map(|(col, val, is_null)| {
            if *is_null {
                format!("{} IS NULL", dialect.quote_ident(col))
            } else {
                format!("{} = {}", dialect.quote_ident(col), sql_literal(val, false))
            }
        })
        .collect();
    let limit_suffix = if add_limit { " LIMIT 1" } else { "" };
    Ok(format!(
        "UPDATE {target} SET {set} WHERE {}{limit_suffix}",
        where_parts.join(" AND ")
    ))
}

pub fn build_delete_row(
    dialect: &Arc<dyn Dialect>,
    database: &str,
    table: &str,
    pk_columns: &[(String, String, bool)],
    fallback_all_columns: &[(String, String, bool)],
) -> Result<String, String> {
    let target = dialect.qualified_name(Some(database), table);
    let (keys, add_limit) = if !pk_columns.is_empty() {
        (pk_columns, false)
    } else if !fallback_all_columns.is_empty() {
        (
            fallback_all_columns,
            dialect.engine() == ace_core::EngineKind::Mysql
                || dialect.engine() == ace_core::EngineKind::MariaDb,
        )
    } else {
        return Err("Cannot delete: unable to identify target row".into());
    };
    let where_parts: Vec<String> = keys
        .iter()
        .map(|(col, val, is_null)| {
            if *is_null {
                format!("{} IS NULL", dialect.quote_ident(col))
            } else {
                format!("{} = {}", dialect.quote_ident(col), sql_literal(val, false))
            }
        })
        .collect();
    let limit_suffix = if add_limit { " LIMIT 1" } else { "" };
    Ok(format!(
        "DELETE FROM {target} WHERE {}{limit_suffix}",
        where_parts.join(" AND ")
    ))
}

pub fn build_insert_typed(
    dialect: &Arc<dyn Dialect>,
    database: &str,
    table: &str,
    entries: &[(String, String, bool)],
) -> Result<String, String> {
    if entries.is_empty() {
        return Err("No columns specified for insert".into());
    }
    let target = dialect.qualified_name(Some(database), table);
    let cols = entries
        .iter()
        .map(|(c, _, _)| dialect.quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let vals = entries
        .iter()
        .map(|(_, v, is_null)| sql_literal(v, *is_null))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(format!("INSERT INTO {target} ({cols}) VALUES ({vals})"))
}

pub fn build_update(
    dialect: &Arc<dyn Dialect>,
    database: &str,
    table: &str,
    set_column: &str,
    new_value: &str,
    set_null: bool,
    pk_columns: &[(String, String)],
) -> Result<String, String> {
    if pk_columns.is_empty() {
        return Err("Cannot update: table has no primary key".into());
    }
    let target = dialect.qualified_name(Some(database), table);
    let set = format!(
        "{} = {}",
        dialect.quote_ident(set_column),
        sql_literal(new_value, set_null)
    );
    let where_parts: Vec<String> = pk_columns
        .iter()
        .map(|(col, val)| {
            format!(
                "{} = {}",
                dialect.quote_ident(col),
                sql_literal(val, val.eq_ignore_ascii_case("NULL") || val.is_empty())
            )
        })
        .collect();
    Ok(format!(
        "UPDATE {target} SET {set} WHERE {}",
        where_parts.join(" AND ")
    ))
}

pub fn build_delete(
    dialect: &Arc<dyn Dialect>,
    database: &str,
    table: &str,
    pk_columns: &[(String, String)],
) -> Result<String, String> {
    if pk_columns.is_empty() {
        return Err("Cannot delete: table has no primary key".into());
    }
    let target = dialect.qualified_name(Some(database), table);
    let where_parts: Vec<String> = pk_columns
        .iter()
        .map(|(col, val)| {
            format!(
                "{} = {}",
                dialect.quote_ident(col),
                sql_literal(val, val.eq_ignore_ascii_case("NULL") || val.is_empty())
            )
        })
        .collect();
    Ok(format!(
        "DELETE FROM {target} WHERE {}",
        where_parts.join(" AND ")
    ))
}

pub fn build_insert(
    dialect: &Arc<dyn Dialect>,
    database: &str,
    table: &str,
    columns: &[String],
    values: &[String],
) -> Result<String, String> {
    if columns.is_empty() || columns.len() != values.len() {
        return Err("Column/value count mismatch".into());
    }
    let target = dialect.qualified_name(Some(database), table);
    let cols = columns
        .iter()
        .map(|c| dialect.quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let vals = values
        .iter()
        .map(|v| sql_literal(v, v.is_empty() || v.eq_ignore_ascii_case("NULL")))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(format!("INSERT INTO {target} ({cols}) VALUES ({vals})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_driver::dialect::MysqlDialect;
    use std::sync::Arc;

    #[test]
    fn update_sql() {
        let d: Arc<dyn Dialect> = Arc::new(MysqlDialect);
        let sql = build_update(
            &d,
            "app",
            "users",
            "name",
            "Ada",
            false,
            &[("id".into(), "1".into())],
        )
        .unwrap();
        assert_eq!(
            sql,
            "UPDATE `app`.`users` SET `name` = 'Ada' WHERE `id` = 1"
        );
    }

    #[test]
    fn preserves_leading_zero_strings() {
        assert_eq!(sql_literal("00123", false), "'00123'");
        assert_eq!(sql_literal("-", false), "'-'");
        assert_eq!(sql_literal("0", false), "0");
        assert_eq!(sql_literal("0.5", false), "0.5");
        assert_eq!(sql_literal("-42", false), "-42");
    }

    #[test]
    fn null_literal_works_with_empty_value() {
        assert_eq!(sql_literal("", true), "NULL");
        assert_eq!(sql_literal("NULL", false), "NULL");
        assert_eq!(sql_literal("", false), "''");
    }

    #[test]
    fn update_and_delete_fallback_without_pk() {
        let d: Arc<dyn Dialect> = Arc::new(MysqlDialect);
        let all = vec![
            ("name".into(), "Ada".into(), false),
            ("bio".into(), String::new(), true),
        ];
        let u = build_update_row(&d, "app", "notes", "name", "Grace", false, &[], &all).unwrap();
        assert_eq!(
            u,
            "UPDATE `app`.`notes` SET `name` = 'Grace' WHERE `name` = 'Ada' AND `bio` IS NULL LIMIT 1"
        );
        let del = build_delete_row(&d, "app", "notes", &[], &all).unwrap();
        assert_eq!(
            del,
            "DELETE FROM `app`.`notes` WHERE `name` = 'Ada' AND `bio` IS NULL LIMIT 1"
        );
    }

    #[test]
    fn formats_specialized_write_values_across_dialects() {
        use ace_driver::dialect::{PostgresDialect, SqliteDialect};

        let mysql: Arc<dyn Dialect> = Arc::new(MysqlDialect);
        let pg: Arc<dyn Dialect> = Arc::new(PostgresDialect::default());
        let sqlite: Arc<dyn Dialect> = Arc::new(SqliteDialect);

        // Bytes / BLOB
        let bytes = CellWriteValue::Bytes(vec![0x89, 0x50, 0x4E, 0x47]);
        assert_eq!(format_write_value(mysql.as_ref(), &bytes), "X'89504E47'");
        assert_eq!(format_write_value(sqlite.as_ref(), &bytes), "X'89504E47'");
        assert_eq!(
            format_write_value(pg.as_ref(), &bytes),
            "'\\x89504e47'::bytea"
        );

        // JSON
        let jsonb = CellWriteValue::Json {
            text: r#"{"ok":true}"#.into(),
            column_type: Some("jsonb".into()),
        };
        assert_eq!(
            format_write_value(pg.as_ref(), &jsonb),
            r#"'{"ok":true}'::jsonb"#
        );
        assert_eq!(
            format_write_value(mysql.as_ref(), &jsonb),
            r#"'{"ok":true}'"#
        );

        // Geometry
        let pt_wgs84 = CellWriteValue::Geometry {
            wkt: "POINT(116.397 39.908)".into(),
            srid: Some(4326),
            column_type: Some("geometry".into()),
        };
        assert_eq!(
            format_write_value(mysql.as_ref(), &pt_wgs84),
            "ST_GeomFromText('POINT(116.397 39.908)', 4326)"
        );
        assert_eq!(
            format_write_value(pg.as_ref(), &pt_wgs84),
            "ST_GeomFromText('POINT(116.397 39.908)', 4326)"
        );
        assert_eq!(
            format_write_value(sqlite.as_ref(), &pt_wgs84),
            "'POINT(116.397 39.908)'"
        );

        // PostgreSQL native geometric type stays a quoted literal
        let pg_point = CellWriteValue::Geometry {
            wkt: "(1,2)".into(),
            srid: None,
            column_type: Some("point".into()),
        };
        assert_eq!(format_write_value(pg.as_ref(), &pg_point), "'(1,2)'");

        // Multi-column row update with typed values
        let sql = build_update_row_values(
            &pg,
            "public",
            "assets",
            &[
                (
                    "title".into(),
                    CellWriteValue::Scalar {
                        raw: "NULL".into(),
                        column_type: Some("varchar(100)".into()),
                    },
                ),
                ("meta".into(), jsonb),
                ("thumb".into(), bytes),
                ("geom".into(), pt_wgs84),
            ],
            &[("id".into(), Value::I64(42))],
            &[],
        )
        .unwrap();
        assert_eq!(
            sql,
            "UPDATE \"public\".\"assets\" SET \"title\" = 'NULL', \"meta\" = '{\"ok\":true}'::jsonb, \"thumb\" = '\\x89504e47'::bytea, \"geom\" = ST_GeomFromText('POINT(116.397 39.908)', 4326) WHERE \"id\" = 42"
        );
    }
}
