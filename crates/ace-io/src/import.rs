use ace_core::{AceError, AceResult, EngineKind, Value};
use ace_driver::{CancelToken, Connection, ObjectKind, QueryOptions, TableMeta};
use ace_sql::split::StatementLexer;
use encoding_rs::Encoding;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CsvFieldMapping {
    pub source_index: usize,
    pub source_name: String,
    pub target_column: Option<String>,
    pub skip: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CsvImportMode {
    Insert,
    Replace,
    Update,
    InsertIgnore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CsvImportOptions {
    pub delimiter: u8,
    pub has_headers: bool,
    pub mode: CsvImportMode,
    pub encoding: String,
    pub create_table: bool,
    pub table_name: String,
    pub mappings: Vec<CsvFieldMapping>,
}

impl Default for CsvImportOptions {
    fn default() -> Self {
        Self {
            delimiter: b',',
            has_headers: true,
            mode: CsvImportMode::Insert,
            encoding: "UTF-8".into(),
            create_table: false,
            table_name: "imported".into(),
            mappings: Vec::new(),
        }
    }
}

pub struct ImportProgress {
    pub statements_done: u64,
    pub rows_done: u64,
    pub errors: Vec<String>,
}

const MAX_CSV_ROW_ERRORS: usize = 100;

#[derive(Debug, Default)]
pub struct CsvImportReport {
    pub inserted: u64,
    pub failed: u64,
    pub errors: Vec<CsvRowError>,
    pub cancelled: bool,
    pub interrupted_line: Option<u64>,
    pub terminal_error: Option<String>,
}

#[derive(Debug)]
pub struct CsvRowError {
    pub line: u64,
    pub error: String,
}

impl CsvImportReport {
    fn record_failure(&mut self, line: u64, error: impl ToString) {
        self.failed += 1;
        if self.errors.len() < MAX_CSV_ROW_ERRORS {
            self.errors.push(CsvRowError {
                line,
                error: error.to_string(),
            });
        }
    }
}

pub async fn import_csv_into(
    conn: &dyn Connection,
    namespace: &str,
    path: &Path,
    options: &CsvImportOptions,
    cancel: CancelToken,
) -> AceResult<CsvImportReport> {
    let mut report = CsvImportReport::default();
    if cancel.is_cancelled() {
        report.cancelled = true;
        return Ok(report);
    }
    if options.create_table || options.mode != CsvImportMode::Insert {
        return Err(AceError::NotSupported(
            "CSV import inserts into an existing table".into(),
        ));
    }
    if !Encoding::for_label(options.encoding.as_bytes())
        .is_some_and(|encoding| encoding == encoding_rs::UTF_8)
    {
        return Err(AceError::NotSupported("CSV import requires UTF-8".into()));
    }
    if matches!(options.delimiter, b'\0' | b'\r' | b'\n' | b'"') {
        return Err(AceError::msg("Invalid CSV delimiter"));
    }
    if options.table_name.is_empty() {
        return Err(AceError::msg("Select a target table"));
    }

    let mut reader = csv::ReaderBuilder::new()
        .delimiter(options.delimiter)
        .has_headers(options.has_headers)
        .from_reader(File::open(path)?);
    let width = if options.has_headers {
        reader
            .headers()
            .map_err(|error| AceError::Io(error.to_string()))?
            .len()
    } else {
        reader
            .byte_headers()
            .map_err(|error| AceError::Io(error.to_string()))?
            .len()
    };
    let exists = conn
        .list_objects(namespace)
        .await?
        .into_iter()
        .any(|object| object.kind == ObjectKind::Table && object.name == options.table_name);
    if !exists {
        return Err(AceError::msg("The CSV target table no longer exists"));
    }
    let table = conn.table_meta(namespace, &options.table_name).await?;
    let mappings = validated_csv_mappings(&options.mappings, width, &table)?;
    let dialect = conn.dialect();
    let engine = conn.info().engine;
    let target = dialect.qualified_name(Some(namespace), &table.name);
    let columns = mappings
        .iter()
        .map(|(_, column)| dialect.quote_ident(column))
        .collect::<Vec<_>>()
        .join(", ");
    let prefix = format!("INSERT INTO {target} ({columns}) VALUES (");
    let bound = match engine {
        EngineKind::Mysql | EngineKind::MariaDb => {
            Some(format!("{prefix}{})", vec!["?"; mappings.len()].join(", ")))
        }
        _ => None,
    };

    let mut record = csv::StringRecord::new();
    loop {
        if cancel.is_cancelled() {
            report.cancelled = true;
            break;
        }
        let line = reader.position().line();
        match reader.read_record(&mut record) {
            Ok(false) => break,
            Ok(true) => {}
            Err(error) if error.is_io_error() => {
                report.terminal_error = Some(error.to_string());
                break;
            }
            Err(error) => {
                report.record_failure(error.position().map_or(line, csv::Position::line), error);
                continue;
            }
        }
        let line = record.position().map_or(line, csv::Position::line);
        let fields: Vec<&str> = mappings.iter().map(|(index, _)| &record[*index]).collect();
        let result = if let Some(statement) = &bound {
            let values = fields
                .iter()
                .map(|field| {
                    if field.is_empty() {
                        Value::Null
                    } else {
                        Value::from(*field)
                    }
                })
                .collect::<Vec<_>>();
            conn.execute_bound(statement, &values, QueryOptions::default(), cancel.child())
                .await
        } else if engine == EngineKind::Oracle {
            let (statement, values) = oracle_csv_insert_statement(&prefix, &fields);
            conn.execute_bound(&statement, &values, QueryOptions::default(), cancel.child())
                .await
        } else {
            let mut statement = prefix.clone();
            for (index, field) in fields.iter().enumerate() {
                if index != 0 {
                    statement.push_str(", ");
                }
                append_csv_literal(&mut statement, engine, field);
            }
            statement.push(')');
            conn.execute_single(&statement, QueryOptions::default(), cancel.child())
                .await
        };
        match result {
            Ok(_) => report.inserted += 1,
            Err(error @ AceError::Query(_)) => report.record_failure(line, error),
            Err(AceError::Cancelled) => {
                report.cancelled = true;
                report.interrupted_line = Some(line);
                break;
            }
            Err(error) => {
                report.interrupted_line = Some(line);
                report.terminal_error = Some(error.to_string());
                break;
            }
        }
    }
    Ok(report)
}

fn validated_csv_mappings<'a>(
    fields: &'a [CsvFieldMapping],
    width: usize,
    table: &TableMeta,
) -> AceResult<Vec<(usize, &'a str)>> {
    let mut sources = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut mappings = Vec::new();
    for field in fields.iter().filter(|field| !field.skip) {
        let target = field
            .target_column
            .as_deref()
            .ok_or_else(|| AceError::msg("Select a target for each mapped column"))?;
        if field.source_index >= width || !sources.insert(field.source_index) {
            return Err(AceError::msg(
                "CSV source columns must exist and be mapped once",
            ));
        }
        if !targets.insert(target) {
            return Err(AceError::msg(
                "A CSV target column is mapped more than once",
            ));
        }
        let writable = table
            .columns
            .iter()
            .find(|column| column.name == target)
            .is_some_and(|column| {
                let extra = column
                    .extra
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                !extra.contains("virtual generated")
                    && !extra.contains("stored generated")
                    && !extra.contains("identity always")
                    && extra != "virtual"
            });
        if !writable {
            return Err(AceError::msg(format!("Invalid CSV target column {target}")));
        }
        mappings.push((field.source_index, target));
    }
    if mappings.is_empty() {
        return Err(AceError::msg("Map at least one CSV column"));
    }
    Ok(mappings)
}

fn append_csv_literal(sql: &mut String, engine: EngineKind, field: &str) {
    if field.is_empty() {
        sql.push_str("NULL");
    } else if engine == EngineKind::Sqlite {
        use std::fmt::Write as _;
        sql.push_str("CAST(X'");
        for byte in field.bytes() {
            let _ = write!(sql, "{byte:02x}");
        }
        sql.push_str("' AS TEXT)");
    } else {
        // Use PostgreSQL E-strings so session escape settings cannot change literal rules.
        sql.push_str("E'");
        for character in field.chars() {
            if matches!(character, '\\' | '\'') {
                sql.push(character);
            }
            sql.push(character);
        }
        sql.push('\'');
    }
}

fn oracle_csv_insert_statement(prefix: &str, fields: &[&str]) -> (String, Vec<Value>) {
    let mut statement = prefix.to_owned();
    let mut values = Vec::new();
    for (index, field) in fields.iter().enumerate() {
        if index != 0 {
            statement.push_str(", ");
        }
        if field.is_empty() {
            statement.push_str("NULL");
        } else {
            values.push(Value::from(*field));
            use std::fmt::Write as _;
            let _ = write!(statement, ":{}", values.len());
        }
    }
    statement.push(')');
    (statement, values)
}

/// Stream a SQL file into individual statements.
pub fn stream_sql_file(path: &Path, encoding_label: &str) -> AceResult<Vec<String>> {
    let mut file = File::open(path).map_err(|e| AceError::Io(e.to_string()))?;
    let mut raw = Vec::new();
    file.read_to_end(&mut raw)
        .map_err(|e| AceError::Io(e.to_string()))?;

    let encoding = Encoding::for_label(encoding_label.as_bytes()).unwrap_or(encoding_rs::UTF_8);
    let (cow, _, _) = encoding.decode(&raw);

    let mut lexer = StatementLexer::new();
    let mut stmts = lexer.push(&cow);
    if let Some(last) = lexer.finish() {
        stmts.push(last);
    }
    Ok(stmts)
}

/// Preview CSV headers and first rows for the field mapper UI.
pub fn preview_csv(
    path: &Path,
    delimiter: u8,
    has_headers: bool,
    max_rows: usize,
) -> AceResult<(Vec<String>, Vec<Vec<String>>)> {
    let file = File::open(path).map_err(|e| AceError::Io(e.to_string()))?;
    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(has_headers)
        .from_reader(BufReader::new(file));

    let headers: Vec<String> = if has_headers {
        rdr.headers()
            .map_err(|e| AceError::Io(e.to_string()))?
            .iter()
            .map(|s| s.to_string())
            .collect()
    } else {
        Vec::new()
    };

    let mut rows: Vec<Vec<String>> = Vec::new();
    for (i, rec) in rdr.records().enumerate() {
        if i >= max_rows {
            break;
        }
        let rec = rec.map_err(|e| AceError::Io(e.to_string()))?;
        rows.push(rec.iter().map(|s| s.to_string()).collect());
    }

    let headers = if headers.is_empty() {
        let width = rows.first().map(|r| r.len()).unwrap_or(0);
        (0..width).map(|i| format!("column_{i}")).collect()
    } else {
        headers
    };

    Ok((headers, rows))
}

pub fn csv_rows_to_insert_sql(
    options: &CsvImportOptions,
    rows: &[Vec<String>],
) -> AceResult<Vec<String>> {
    let cols: Vec<&str> = options
        .mappings
        .iter()
        .filter(|m| !m.skip && m.target_column.is_some())
        .map(|m| m.target_column.as_deref().unwrap())
        .collect();
    if cols.is_empty() {
        return Err(AceError::msg("no target columns mapped"));
    }
    let col_list = cols
        .iter()
        .map(|c| format!("`{}`", c.replace('`', "``")))
        .collect::<Vec<_>>()
        .join(", ");

    let verb = match options.mode {
        CsvImportMode::Insert => "INSERT",
        CsvImportMode::Replace => "REPLACE",
        CsvImportMode::InsertIgnore => "INSERT IGNORE",
        CsvImportMode::Update => "INSERT", // UPDATE via ON DUPLICATE handled by caller
    };

    let mut out = Vec::new();
    for row in rows {
        let vals: Vec<String> = options
            .mappings
            .iter()
            .filter(|m| !m.skip && m.target_column.is_some())
            .map(|m| {
                let raw = row.get(m.source_index).map(|s| s.as_str()).unwrap_or("");
                if raw.is_empty() {
                    "NULL".into()
                } else {
                    format!("'{}'", raw.replace('\\', "\\\\").replace('\'', "''"))
                }
            })
            .collect();
        out.push(format!(
            "{verb} INTO `{}` ({col_list}) VALUES ({})",
            options.table_name,
            vals.join(", ")
        ));
    }
    Ok(out)
}

/// Detect if a file looks like SQL vs CSV by extension / first line.
pub fn detect_import_kind(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "sql" => "sql",
        "csv" | "tsv" | "txt" => "csv",
        "xml" => "xml",
        "json" => "json",
        _ => {
            if let Ok(file) = File::open(path) {
                let mut line = String::new();
                if BufReader::new(file).read_line(&mut line).is_ok() {
                    let t = line.trim_start().to_uppercase();
                    if t.starts_with("INSERT")
                        || t.starts_with("CREATE")
                        || t.starts_with("DROP")
                        || t.starts_with("--")
                    {
                        return "sql";
                    }
                }
            }
            "csv"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oracle_csv_insert_uses_sql_null_literal_for_empty_fields() {
        let prefix = "INSERT INTO \"APP\".\"T\" (\"A\", \"B\", \"C\") VALUES (";
        let (sql, params) = oracle_csv_insert_statement(prefix, &["1", "", "hello"]);
        assert_eq!(
            sql,
            "INSERT INTO \"APP\".\"T\" (\"A\", \"B\", \"C\") VALUES (:1, NULL, :2)"
        );
        assert_eq!(params, vec![Value::from("1"), Value::from("hello")]);

        let (all_null_sql, all_null_params) = oracle_csv_insert_statement(prefix, &["", "", ""]);
        assert_eq!(
            all_null_sql,
            "INSERT INTO \"APP\".\"T\" (\"A\", \"B\", \"C\") VALUES (NULL, NULL, NULL)"
        );
        assert!(all_null_params.is_empty());
    }
}
