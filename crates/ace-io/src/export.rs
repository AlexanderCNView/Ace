use ace_core::{AceError, AceResult, Value};
use ace_driver::{CancelToken, Dialect, QueryResult, ResultColumn, Row};
use flate2::write::GzEncoder;
use flate2::Compression;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::NamedTempFile;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Sql,
    Csv,
    Xml,
    Html,
    Dot,
    Json,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub format: ExportFormat,
    pub include_structure: bool,
    pub include_data: bool,
    pub drop_table: bool,
    pub gzip: bool,
    pub batch_insert_size: usize,
    pub encoding: String,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Sql,
            include_structure: true,
            include_data: true,
            drop_table: false,
            gzip: false,
            batch_insert_size: 250,
            encoding: "UTF-8".into(),
        }
    }
}

fn report_export_progress(on_progress: &mut dyn FnMut(u64, u64), done: u64, total: u64) {
    if done == 0 || done == total || done.is_multiple_of(250) {
        on_progress(done, total);
    }
}

pub fn export_query_result(
    path: &Path,
    result: &QueryResult,
    table: Option<&str>,
    dialect: Arc<dyn Dialect>,
    options: &ExportOptions,
) -> AceResult<u64> {
    export_query_result_with_progress(path, result, table, dialect, options, &mut |_, _| {})
}

pub fn export_query_result_with_progress(
    path: &Path,
    result: &QueryResult,
    table: Option<&str>,
    dialect: Arc<dyn Dialect>,
    options: &ExportOptions,
    on_progress: &mut dyn FnMut(u64, u64),
) -> AceResult<u64> {
    let file = File::create(path)?;
    let mut writer: Box<dyn Write> = if options.gzip {
        Box::new(BufWriter::new(GzEncoder::new(file, Compression::default())))
    } else {
        Box::new(BufWriter::new(file))
    };

    let count = write_result(
        &mut writer,
        result,
        table,
        dialect,
        options.format,
        options.batch_insert_size,
        on_progress,
    )?;
    writer.flush()?;
    Ok(count)
}

pub struct AtomicExport {
    path: PathBuf,
    writer: RowWriter<BufWriter<NamedTempFile>>,
}

impl AtomicExport {
    pub fn new(
        path: &Path,
        columns: Vec<ResultColumn>,
        table: Option<&str>,
        dialect: Arc<dyn Dialect>,
        format: ExportFormat,
    ) -> AceResult<Self> {
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let file = NamedTempFile::new_in(directory)?;
        Ok(Self {
            path: path.to_owned(),
            writer: RowWriter::new(BufWriter::new(file), columns, table, dialect, format, 250)?,
        })
    }

    pub fn write_page(
        &mut self,
        rows: &[Row],
        cancel: &CancelToken,
        mut on_progress: impl FnMut(u64),
    ) -> AceResult<()> {
        for row in rows {
            check_export_cancel(cancel)?;
            self.writer.write_row(row)?;
            if self.writer.written.is_multiple_of(250) {
                on_progress(self.writer.written);
            }
        }
        Ok(())
    }

    pub fn finish(self, cancel: &CancelToken) -> AceResult<u64> {
        check_export_cancel(cancel)?;
        let (writer, count) = self.writer.finish()?;
        let file = writer.into_inner().map_err(|error| error.into_error())?;
        file.as_file().sync_all()?;
        check_export_cancel(cancel)?;
        file.persist(self.path).map_err(|error| error.error)?;
        Ok(count)
    }
}

fn check_export_cancel(cancel: &CancelToken) -> AceResult<()> {
    if cancel.is_cancelled() {
        return Err(AceError::Cancelled);
    }
    Ok(())
}

enum ExportOutput<W: Write> {
    Rows(W),
    Csv(Box<csv::Writer<W>>),
}

struct RowWriter<W: Write> {
    output: ExportOutput<W>,
    columns: Vec<ResultColumn>,
    table: String,
    dialect: Arc<dyn Dialect>,
    format: ExportFormat,
    batch: usize,
    written: u64,
}

impl<W: Write> RowWriter<W> {
    fn new(
        mut output: W,
        columns: Vec<ResultColumn>,
        table: Option<&str>,
        dialect: Arc<dyn Dialect>,
        format: ExportFormat,
        batch: usize,
    ) -> AceResult<Self> {
        let table = table.unwrap_or(if format == ExportFormat::Sql {
            "exported_table"
        } else {
            "result"
        });
        let mut written = 0;
        let output = match format {
            ExportFormat::Csv => {
                let mut csv = csv::Writer::from_writer(output);
                csv.write_record(columns.iter().map(|column| &column.name))
                    .map_err(|error| AceError::Io(error.to_string()))?;
                ExportOutput::Csv(Box::new(csv))
            }
            format => {
                match format {
                    ExportFormat::Json => write!(output, "[")?,
                    ExportFormat::Xml => {
                        writeln!(output, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
                        write_xml_open(&mut output, table)?;
                    }
                    ExportFormat::Html => write_html_header(&mut output, table, &columns)?,
                    ExportFormat::Dot => written = write_dot(&mut output, table, &columns)?,
                    ExportFormat::Sql | ExportFormat::Csv => {}
                }
                ExportOutput::Rows(output)
            }
        };
        Ok(Self {
            output,
            columns,
            table: table.to_owned(),
            batch: if dialect.capabilities().multi_row_insert {
                batch.max(1)
            } else {
                1
            },
            dialect,
            format,
            written,
        })
    }

    fn write_row(&mut self, row: &[Value]) -> AceResult<()> {
        let output = match &mut self.output {
            ExportOutput::Csv(csv) => {
                csv.write_record(row.iter().map(value_csv))
                    .map_err(|error| AceError::Io(error.to_string()))?;
                self.written += 1;
                return Ok(());
            }
            ExportOutput::Rows(output) => output,
        };
        match self.format {
            ExportFormat::Json => {
                if self.written != 0 {
                    writeln!(output, ",")?;
                } else {
                    writeln!(output)?;
                }
                let object: serde_json::Map<String, serde_json::Value> = self
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(i, col)| {
                        (
                            col.name.clone(),
                            value_json(row.get(i).unwrap_or(&Value::Null)),
                        )
                    })
                    .collect();
                write!(output, "  ")?;
                serde_json::to_writer(output, &object)?;
            }
            ExportFormat::Xml => write_xml_row(output, &self.columns, row)?,
            ExportFormat::Html => write_html_row(output, self.columns.len(), row)?,
            ExportFormat::Dot | ExportFormat::Csv => return Ok(()),
            ExportFormat::Sql => {
                if self.columns.is_empty() {
                    return Ok(());
                }
                if self.written.is_multiple_of(self.batch as u64) {
                    if self.written != 0 {
                        writeln!(output, ";\n")?;
                    }
                    let cols = self
                        .columns
                        .iter()
                        .map(|col| self.dialect.quote_ident(&col.name))
                        .collect::<Vec<_>>()
                        .join(", ");
                    writeln!(
                        output,
                        "INSERT INTO {} ({cols}) VALUES",
                        self.dialect.quote_ident(&self.table)
                    )?;
                } else {
                    writeln!(output, ",")?;
                }
                let literals = row
                    .iter()
                    .map(|value| self.dialect.format_value(value))
                    .collect::<Vec<_>>();
                write!(output, "  ({})", literals.join(", "))?;
            }
        }
        self.written += 1;
        Ok(())
    }

    fn finish(self) -> AceResult<(W, u64)> {
        let mut output = match self.output {
            ExportOutput::Rows(output) => output,
            ExportOutput::Csv(csv) => csv.into_inner().map_err(|error| error.into_error())?,
        };
        match self.format {
            ExportFormat::Json if self.written == 0 => write!(output, "]")?,
            ExportFormat::Json => write!(output, "\n]")?,
            ExportFormat::Xml => writeln!(output, "</{}>", xml_name(&self.table, "table"))?,
            ExportFormat::Html => writeln!(output, "</tbody></table></body></html>")?,
            ExportFormat::Sql if self.written != 0 => writeln!(output, ";\n")?,
            _ => {}
        }
        Ok((output, self.written))
    }
}

fn write_result(
    w: &mut dyn Write,
    result: &QueryResult,
    table: Option<&str>,
    dialect: Arc<dyn Dialect>,
    format: ExportFormat,
    batch: usize,
    on_progress: &mut dyn FnMut(u64, u64),
) -> AceResult<u64> {
    let mut writer = RowWriter::new(w, result.columns.clone(), table, dialect, format, batch)?;
    if format == ExportFormat::Dot {
        on_progress(0, 1);
        on_progress(1, 1);
        return Ok(1);
    }
    let total = result.rows.len() as u64;
    report_export_progress(on_progress, 0, total);
    for row in &result.rows {
        writer.write_row(row)?;
        report_export_progress(on_progress, writer.written, total);
    }
    let (_, count) = writer.finish()?;
    Ok(count)
}


fn value_csv(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        other => other.to_string(),
    }
}


fn value_json(v: &Value) -> serde_json::Value {
    match v {
        Value::Null => serde_json::Value::Null,
        Value::Bool(b) => serde_json::Value::Bool(*b),
        Value::I64(i) => serde_json::json!(i),
        Value::U64(u) => serde_json::json!(u),
        Value::F64(f) => serde_json::json!(f),
        Value::String(s) => serde_json::Value::String(s.clone()),
        Value::Bytes(b) => serde_json::Value::String(format!("\\x{}", hex_encode(b))),
        Value::Json(j) => j.clone(),
        other => serde_json::Value::String(other.to_string()),
    }
}

fn hex_encode(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}


fn xml_name<'a>(name: &'a str, fallback: &'a str) -> &'a str {
    let mut chars = name.chars();
    if chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
        && chars.all(|c| matches!(c, '_' | '-' | '.') || c.is_alphanumeric())
    {
        name
    } else {
        fallback
    }
}

fn write_xml_open(w: &mut dyn Write, table: &str) -> AceResult<()> {
    let tag = xml_name(table, "table");
    write!(
        w,
        "<{tag} xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\""
    )?;
    if tag != table {
        write!(w, " name=\"{}\"", xml_escape(table))?;
    }
    writeln!(w, ">")?;
    Ok(())
}

fn write_xml_row(w: &mut dyn Write, columns: &[ResultColumn], row: &[Value]) -> AceResult<()> {
    writeln!(w, "  <row>")?;
    for (i, col) in columns.iter().enumerate() {
        let tag = xml_name(&col.name, "column");
        write!(w, "    <{tag}")?;
        if tag != col.name {
            write!(w, " name=\"{}\"", xml_escape(&col.name))?;
        }
        match row.get(i).unwrap_or(&Value::Null) {
            Value::Null => writeln!(w, " xsi:nil=\"true\" />")?,
            value => writeln!(w, ">{}</{tag}>", xml_escape(&value.to_string()))?,
        }
    }
    writeln!(w, "  </row>")?;
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}


fn write_html_header(w: &mut dyn Write, title: &str, columns: &[ResultColumn]) -> AceResult<()> {
    writeln!(
        w,
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{}</title>\
         <style>table{{border-collapse:collapse}}td,th{{border:1px solid #ccc;padding:4px 8px}}\
         th{{background:#f0f0f0}}</style></head><body>",
        xml_escape(title)
    )
    .map_err(|e| AceError::Io(e.to_string()))?;
    writeln!(w, "<h1>{}</h1><table><thead><tr>", xml_escape(title))
        .map_err(|e| AceError::Io(e.to_string()))?;
    for col in columns {
        writeln!(w, "<th>{}</th>", xml_escape(&col.name))
            .map_err(|e| AceError::Io(e.to_string()))?;
    }
    writeln!(w, "</tr></thead><tbody>").map_err(|e| AceError::Io(e.to_string()))?;
    Ok(())
}

fn write_html_row(w: &mut dyn Write, columns: usize, row: &[Value]) -> AceResult<()> {
    write!(w, "<tr>")?;
    for i in 0..columns {
        let value = row.get(i).unwrap_or(&Value::Null);
        write!(w, "<td>{}</td>", xml_escape(&value.to_string()))?;
    }
    writeln!(w, "</tr>")?;
    Ok(())
}

pub fn write_dot(w: &mut dyn Write, table: &str, columns: &[ResultColumn]) -> AceResult<u64> {
    writeln!(w, "digraph {table} {{").map_err(|e| AceError::Io(e.to_string()))?;
    writeln!(w, "  node [shape=record];").map_err(|e| AceError::Io(e.to_string()))?;
    let fields: Vec<String> = columns
        .iter()
        .map(|c| format!("<{}> {}", c.name, c.name))
        .collect();
    writeln!(w, "  {table} [label=\"{{{table}|{}}}\"];", fields.join("|"))
        .map_err(|e| AceError::Io(e.to_string()))?;
    writeln!(w, "}}").map_err(|e| AceError::Io(e.to_string()))?;
    Ok(1)
}



#[cfg(test)]
mod tests {
    use super::*;
    use ace_driver::{MysqlDialect, OracleDialect, PostgresDialect};
    use ace_core::EngineKind;

    fn column(name: &str) -> ResultColumn {
        ResultColumn {
            name: name.to_owned(),
            table: None,
            database: None,
            data_type: "text".to_owned(),
            nullable: true,
            primary_key: false,
            org_name: None,
        }
    }

    #[test]
    fn appends_pages_as_one_document_for_each_desktop_format() {
        let directory = tempfile::tempdir().unwrap();
        let cancel = CancelToken::new();
        let rows = [
            vec![Value::String("one, \"two\"\nthree".into())],
            vec![Value::Null],
        ];
        let result = QueryResult {
            columns: vec![column("a column")],
            rows: rows.to_vec(),
            ..QueryResult::empty()
        };
        for format in [
            ExportFormat::Csv,
            ExportFormat::Json,
            ExportFormat::Xml,
            ExportFormat::Html,
            ExportFormat::Sql,
        ] {
            let path = directory.path().join("export");
            let mut output =
                AtomicExport::new(
                    &path,
                    result.columns.clone(),
                    Some("sample"),
                    Arc::new(MysqlDialect),
                    format,
                )
                .unwrap();
            for row in &rows {
                output
                    .write_page(std::slice::from_ref(row), &cancel, |_| {})
                    .unwrap();
            }
            assert_eq!(output.finish(&cancel).unwrap(), 2);

            let mut expected = Vec::new();
            write_result(
                &mut expected,
                &result,
                Some("sample"),
                Arc::new(MysqlDialect),
                format,
                250,
                &mut |_, _| {},
            )
            .unwrap();
            let actual = std::fs::read(path).unwrap();
            assert_eq!(actual, expected, "{format:?}");
            if format == ExportFormat::Json {
                let value: serde_json::Value = serde_json::from_slice(&actual).unwrap();
                assert_eq!(value[0]["a column"], "one, \"two\"\nthree");
                assert_eq!(value[1]["a column"], serde_json::Value::Null);
            }
        }
    }

    #[test]
    fn cancelled_export_removes_temporary_file_and_preserves_destination() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("export.csv");
        std::fs::write(&path, "previous export").unwrap();
        let cancel = CancelToken::new();
        let mut output =
            AtomicExport::new(
                &path,
                vec![column("a")],
                None,
                Arc::new(MysqlDialect),
                ExportFormat::Csv,
            )
            .unwrap();
        output
            .write_page(&[vec![Value::I64(1)]], &cancel, |_| {})
            .unwrap();
        cancel.cancel();
        assert!(matches!(output.finish(&cancel), Err(AceError::Cancelled)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "previous export");
        assert_eq!(directory.path().read_dir().unwrap().count(), 1);
    }

    fn sql_export(dialect: Arc<dyn Dialect>, rows: Vec<Row>) -> String {
        let result = QueryResult {
            columns: vec![column("id"), column("born")],
            rows,
            ..QueryResult::empty()
        };
        let mut output = Vec::new();
        write_result(
            &mut output,
            &result,
            Some("people"),
            dialect,
            ExportFormat::Sql,
            250,
            &mut |_, _| {},
        )
        .unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn sql_export_follows_the_connection_dialect() {
        let date = chrono::NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
        let rows = vec![
            vec![Value::I64(1), Value::Date(date)],
            vec![Value::String("it's \\".into()), Value::Null],
        ];
        assert_eq!(
            sql_export(Arc::new(OracleDialect), rows.clone()),
            "INSERT INTO \"people\" (\"id\", \"born\") VALUES\n  (1, DATE '2024-02-29');\n\n\
             INSERT INTO \"people\" (\"id\", \"born\") VALUES\n  ('it''s \\', NULL);\n\n"
        );
        assert_eq!(
            sql_export(Arc::new(PostgresDialect::new(EngineKind::Postgres)), rows),
            "INSERT INTO \"people\" (\"id\", \"born\") VALUES\n  (1, '2024-02-29'),\n  ('it''s \\', NULL);\n\n"
        );
    }
}
