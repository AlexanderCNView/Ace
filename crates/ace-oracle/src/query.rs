use crate::query_error;
use ace_core::{AceError, AceResult, Value};
use ace_driver::{CancelToken, QueryResult, ResultColumn};
use chrono::{Datelike, NaiveDate, Timelike};
use oracledb::{
    Connection, JsonValue, Lob, Metadata, OracleIntervalDS, OracleIntervalYM, OracleTimestamp, Row,
    Statement, ToDbValue, Vector, DB_TYPE_BFILE, DB_TYPE_BINARY_DOUBLE, DB_TYPE_BINARY_FLOAT,
    DB_TYPE_BINARY_INTEGER, DB_TYPE_BLOB, DB_TYPE_BOOLEAN, DB_TYPE_CLOB, DB_TYPE_INTERVAL_DS,
    DB_TYPE_INTERVAL_YM, DB_TYPE_JSON, DB_TYPE_NCLOB, DB_TYPE_NUMBER, DB_TYPE_VECTOR,
};
use serde_json::Value as Json;
use std::io::Read;
use std::time::Instant;

pub(crate) fn check_cancelled(cancel: &CancelToken) -> AceResult<()> {
    if cancel.is_cancelled() {
        return Err(AceError::Cancelled);
    }
    Ok(())
}

pub(crate) fn execute_bound(
    connection: &Connection,
    sql: &str,
    values: &[Value],
    max_rows: Option<usize>,
    autocommit: bool,
    cancel: &CancelToken,
) -> AceResult<QueryResult> {
    let started = Instant::now();
    let mut result = QueryResult::empty();
    let sql = sql.trim();
    let without_terminator = sql.strip_suffix(';').map(str::trim_end).unwrap_or(sql);
    if without_terminator.eq_ignore_ascii_case("COMMIT") {
        connection.commit().map_err(query_error)?;
    } else if without_terminator.eq_ignore_ascii_case("ROLLBACK") {
        connection.rollback().map_err(query_error)?;
    } else {
        let params = oracle_params(values)?;
        let params: Vec<_> = params.iter().map(|value| value.as_ref()).collect();
        let mut statement = prepare(connection, sql)?;
        // PL/SQL needs a trailing semicolon; ordinary SQL must drop the client terminator.
        if sql != without_terminator && !statement.is_plsql() {
            statement = prepare(connection, without_terminator)?;
        }
        if statement.is_query() {
            let rows = statement.query(&params).map_err(query_error)?;
            let metadata = rows.columns().to_vec();
            result.columns = metadata.iter().map(result_column).collect();
            check_cancelled(cancel)?;
            let mut rows = rows.take(max_rows.unwrap_or(usize::MAX));
            loop {
                check_cancelled(cancel)?;
                let Some(row) = rows.next() else {
                    break;
                };
                let mut row = row.map_err(query_error)?;
                result.rows.push(
                    metadata
                        .iter()
                        .enumerate()
                        .map(|(index, column)| read_value(&mut row, index, column))
                        .collect::<AceResult<_>>()?,
                );
            }
        } else {
            result.affected_rows = statement
                .execute(&params)
                .map_err(query_error)?
                .rows_affected();
            // Match other engines' autocommit behaviour; sync batch writers own their own transaction boundaries.
            if autocommit && (statement.is_dml() || statement.is_plsql()) {
                connection.commit().map_err(query_error)?;
            }
        }
    }
    result.duration_ms = started.elapsed().as_millis() as u64;
    Ok(result)
}

fn oracle_params(values: &[Value]) -> AceResult<Vec<Box<dyn ToDbValue>>> {
    values
        .iter()
        .map(|value| {
            let param: Box<dyn ToDbValue> = match value {
                Value::Null => Box::new(oracledb::DB_TYPE_VARCHAR),
                Value::Bool(value) => Box::new(*value),
                Value::I64(value) => Box::new(*value),
                Value::U64(value) => Box::new(*value),
                Value::F64(value) if value.is_finite() => Box::new(*value),
                Value::String(value) => Box::new(value.clone()),
                Value::Bytes(value) => Box::new(value.clone()),
                Value::Date(date) => Box::new(OracleTimestamp::new_date(
                    oracle_year(date.year())?,
                    date.month() as u8,
                    date.day() as u8,
                )),
                Value::Time(time) => Box::new(time.format("%H:%M:%S%.f").to_string()),
                Value::DateTime(date) => Box::new(OracleTimestamp::new_timestamp(
                    oracle_year(date.year())?,
                    date.month() as u8,
                    date.day() as u8,
                    date.hour() as u8,
                    date.minute() as u8,
                    date.second() as u8,
                    date.nanosecond(),
                )),
                Value::Json(json) => Box::new(json.to_string()),
                _ => return Err(AceError::Query("Unsupported Oracle bind value".into())),
            };
            Ok(param)
        })
        .collect()
}

fn oracle_year(year: i32) -> AceResult<i16> {
    i16::try_from(year).map_err(|_| AceError::Query("Date year is out of range".into()))
}

fn prepare(connection: &Connection, sql: &str) -> AceResult<Statement> {
    connection
        .statement(sql)
        .and_then(|statement| statement.fetch_lobs().build())
        .map_err(query_error)
}

fn result_column(column: &Metadata) -> ResultColumn {
    ResultColumn {
        name: column.name().to_owned(),
        data_type: column.data_type(),
        nullable: column.nullable(),
        table: None,
        database: None,
        org_name: None,
        primary_key: false,
    }
}

fn read_value(row: &mut Row, index: usize, column: &Metadata) -> AceResult<Value> {
    let data_type = column.db_type();
    if data_type == DB_TYPE_BLOB || data_type == DB_TYPE_CLOB || data_type == DB_TYPE_NCLOB {
        let Some(mut lob) = row.take::<Option<Lob>>(index).map_err(query_error)? else {
            return Ok(Value::Null);
        };
        if data_type == DB_TYPE_BLOB {
            let mut bytes = Vec::new();
            lob.read_to_end(&mut bytes)?;
            return Ok(Value::Bytes(bytes));
        }
        let mut text = String::new();
        lob.read_to_string(&mut text)?;
        return Ok(Value::String(text));
    }
    if data_type == DB_TYPE_BFILE {
        return Ok(match row.take::<Option<Lob>>(index).map_err(query_error)? {
            Some(_) => Value::String("<BFILE>".into()),
            None => Value::Null,
        });
    }

    read_scalar(row, index, column).map_err(query_error)
}

fn read_scalar(row: &Row, index: usize, column: &Metadata) -> Result<Value, oracledb::Error> {
    let data_type = column.db_type();
    let value = if data_type == DB_TYPE_NUMBER {
        row.get::<Option<String>>(index)?.map(exact_number)
    } else if data_type == DB_TYPE_BINARY_INTEGER {
        row.get::<Option<i64>>(index)?.map(Value::I64)
    } else if data_type == DB_TYPE_BINARY_FLOAT {
        row.get::<Option<f32>>(index)?
            .map(|value| Value::F64(f64::from(value)))
    } else if data_type == DB_TYPE_BINARY_DOUBLE {
        row.get::<Option<f64>>(index)?.map(Value::F64)
    } else if data_type == DB_TYPE_BOOLEAN {
        row.get::<Option<bool>>(index)?.map(Value::Bool)
    } else if data_type.is_date_type() {
        row.get::<Option<OracleTimestamp>>(index)?.map(timestamp)
    } else if data_type.is_binary_type() {
        row.get::<Option<Vec<u8>>>(index)?.map(Value::Bytes)
    } else if data_type == DB_TYPE_INTERVAL_DS {
        row.get::<Option<OracleIntervalDS>>(index)?
            .map(|value| Value::String(value.to_string()))
    } else if data_type == DB_TYPE_INTERVAL_YM {
        row.get::<Option<OracleIntervalYM>>(index)?
            .map(|value| Value::String(value.to_string()))
    } else if data_type == DB_TYPE_JSON {
        row.get::<Option<JsonValue>>(index)?
            .map(|value| Value::Json(convert_json(value)))
    } else if data_type == DB_TYPE_VECTOR {
        row.get::<Option<Vector>>(index)?
            .map(|value| Value::String(format!("{value:?}")))
    } else {
        row.get::<Option<String>>(index)?.map(Value::String)
    };
    Ok(value.unwrap_or(Value::Null))
}

fn exact_number(value: String) -> Value {
    if let Ok(n) = value.parse::<i64>() {
        Value::I64(n)
    } else if let Ok(n) = value.parse::<u64>() {
        Value::U64(n)
    } else {
        // NUMBER decimal precision may exceed f64; keep the original text.
        Value::String(value)
    }
}

fn timestamp(value: OracleTimestamp) -> Value {
    if !value.is_utc() {
        let date = NaiveDate::from_ymd_opt(
            i32::from(value.year()),
            u32::from(value.month()),
            u32::from(value.day()),
        );
        if let Some(date_time) = date.and_then(|date| {
            date.and_hms_nano_opt(
                u32::from(value.hour()),
                u32::from(value.minute()),
                u32::from(value.second()),
                value.nanoseconds(),
            )
        }) {
            return Value::DateTime(date_time);
        }
    }
    Value::String(value.to_string())
}

fn convert_json(value: JsonValue) -> Json {
    match value {
        JsonValue::BinaryDouble(value) => Json::from(value),
        JsonValue::BinaryFloat(value) => Json::from(value),
        JsonValue::Boolean(value) => Json::Bool(value),
        JsonValue::IntervalDS(value) => Json::String(value.to_string()),
        JsonValue::IntervalYM(value) => Json::String(value.to_string()),
        JsonValue::JsonArray(values) => Json::Array(values.into_iter().map(convert_json).collect()),
        JsonValue::JsonId(value) | JsonValue::Raw(value) => Json::String(hex::encode(value)),
        JsonValue::JsonObject(values) => Json::Object(
            values
                .into_iter()
                .map(|(key, value)| (key, convert_json(value)))
                .collect(),
        ),
        JsonValue::Null => Json::Null,
        JsonValue::Number(value) => {
            let text = value.to_string();
            text.parse().map(Json::Number).unwrap_or(Json::String(text))
        }
        JsonValue::String(value) => Json::String(value),
        JsonValue::Timestamp(value) => Json::String(value.to_string()),
        JsonValue::Vector(value) => Json::String(format!("{value:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oracle_number_preserves_large_integers_and_decimal_precision() {
        assert_eq!(exact_number("42".into()), Value::I64(42));
        assert_eq!(
            exact_number("18446744073709551615".into()),
            Value::U64(u64::MAX)
        );
        let decimal = "123456789012345678901234567890.12345678";
        assert_eq!(exact_number(decimal.into()), Value::String(decimal.into()));
    }

    #[test]
    fn oracle_params_accepts_time_and_json_values() {
        let time = chrono::NaiveTime::from_hms_opt(12, 34, 56).unwrap();
        let values = [
            Value::Null,
            Value::Time(time),
            Value::Json(serde_json::json!({"k": 1})),
        ];
        assert_eq!(oracle_params(&values).unwrap().len(), 3);
    }
}
