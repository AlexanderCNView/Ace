use super::{check_cancel, integer, merge_order, write_change, DataKind, Table, TableWriter};
use crate::{Endpoint, Error, Note, ProgressReporter, Result};
use ace_core::{AceError, AceResult, EngineKind, Value};
use ace_driver::{CancelToken, Row};
use std::cmp::Ordering;
use std::collections::VecDeque;

const PAGE_ROWS: usize = 4096;
const MIN_TABLE_ROWS: u64 = 16_384;
const DETAIL_BYTES: usize = 16 * 1024 * 1024;
const MAX_DETAIL_ROWS: usize = 256;

#[derive(Default)]
pub(super) struct Position {
    pub id: Option<i128>,
    pub rows: u64,
}

pub(super) struct DigestScan<'a> {
    table: &'a Table,
    endpoints: [&'a Endpoint; 2],
    counts: (u64, u64),
    key: usize,
    detail_rows: usize,
}

impl<'a> DigestScan<'a> {
    pub(super) fn for_table(
        table: &'a Table,
        source: &'a Endpoint,
        target: &'a Endpoint,
        counts: (u64, u64),
    ) -> Option<Self> {
        let &[key] = table.keys.as_slice() else {
            return None;
        };
        if source.engine() != EngineKind::Mysql
            || counts.0.min(counts.1) < MIN_TABLE_ROWS
            || table.columns[key].kind != DataKind::Integer
            || table.columns.iter().any(|column| {
                !matches!(
                    column.kind,
                    DataKind::Integer | DataKind::Decimal | DataKind::Text | DataKind::Bytes
                )
            })
        {
            return None;
        }
        let width = super::declared_row_bytes(&table.columns, &[]);
        if !(1024..=DETAIL_BYTES).contains(&width) {
            return None;
        }
        Some(Self {
            table,
            endpoints: [source, target],
            counts,
            key,
            detail_rows: (DETAIL_BYTES / width).clamp(1, MAX_DETAIL_ROWS),
        })
    }

    pub(super) async fn compare(
        self,
        cancel: &CancelToken,
        progress: &mut ProgressReporter<'_>,
        writer: &mut TableWriter<'_>,
    ) -> Result<Option<[Position; 2]>> {
        let mut source = Reader::new(self.endpoints[0], self.table, self.key, self.counts.0);
        let mut target = Reader::new(self.endpoints[1], self.table, self.key, self.counts.1);
        let (left, right) = tokio::join!(source.read_page(cancel), target.read_page(cancel));
        left?;
        right?;
        if !mostly_equal(&source.rows, &target.rows) {
            return Ok(Some([Position::default(), Position::default()]));
        }

        let mut source_ids = Vec::with_capacity(self.detail_rows);
        let mut target_ids = Vec::with_capacity(self.detail_rows);
        let mut compared = 0;
        let mut different = 0;
        let mut reported = 0;
        let fallback = loop {
            check_cancel(cancel)?;
            match (source.needs_page(), target.needs_page()) {
                (true, true) => {
                    // Wait until both queries return their connections before exiting so the read snapshots can roll back.
                    let (left, right) =
                        tokio::join!(source.read_page(cancel), target.read_page(cancel));
                    left?;
                    right?;
                }
                (true, false) => source.read_page(cancel).await?,
                (false, true) => target.read_page(cancel).await?,
                (false, false) => {}
            }

            let has_difference = match merge_order(
                source.rows.front().map(|row| row.id),
                target.rows.front().map(|row| row.id),
            ) {
                Some(Ordering::Less) => {
                    source_ids.push(source.pop().id);
                    true
                }
                Some(Ordering::Greater) => {
                    target_ids.push(target.pop().id);
                    true
                }
                Some(Ordering::Equal) => {
                    let left = source.pop();
                    let right = target.pop();
                    let different = left.digest.is_none() || left.digest != right.digest;
                    if different {
                        source_ids.push(left.id);
                        target_ids.push(right.id);
                    }
                    different
                }
                None => break false,
            };
            if source_ids.len().max(target_ids.len()) == self.detail_rows {
                self.write_details(&source, &target, &source_ids, &target_ids, cancel, writer)
                    .await?;
                source_ids.clear();
                target_ids.clear();
            }
            compared += 1;
            different += usize::from(has_difference);
            if compared == PAGE_ROWS {
                if different * 2 > compared {
                    break true;
                }
                let processed = source.processed.rows + target.processed.rows;
                progress.advance(processed - reported, &self.table.name);
                reported = processed;
                compared = 0;
                different = 0;
            }
        };
        self.write_details(&source, &target, &source_ids, &target_ids, cancel, writer)
            .await?;
        let processed = source.processed.rows + target.processed.rows;
        if processed > reported {
            progress.advance(processed - reported, &self.table.name);
        }
        Ok(fallback.then_some([source.processed, target.processed]))
    }

    async fn write_details(
        &self,
        source: &Reader<'_>,
        target: &Reader<'_>,
        source_ids: &[i128],
        target_ids: &[i128],
        cancel: &CancelToken,
        writer: &mut TableWriter<'_>,
    ) -> Result<()> {
        if source_ids.is_empty() && target_ids.is_empty() {
            return Ok(());
        }
        let (left, right) = tokio::join!(
            source.read_details(source_ids, cancel),
            target.read_details(target_ids, cancel)
        );
        let mut left = source_ids.iter().copied().zip(left?).peekable();
        let mut right = target_ids.iter().copied().zip(right?).peekable();
        let dialect = target.endpoint.connection.dialect();
        while let Some(order) = merge_order(
            left.peek().map(|(id, _)| *id),
            right.peek().map(|(id, _)| *id),
        ) {
            check_cancel(cancel)?;
            let source_row = (order != Ordering::Greater).then(|| left.next().unwrap().1);
            let target_row = (order != Ordering::Less).then(|| right.next().unwrap().1);
            write_change(
                self.table,
                dialect.as_ref(),
                &target.qualified,
                source_row.as_ref(),
                target_row.as_ref(),
                writer,
            )?;
        }
        Ok(())
    }
}

fn mostly_equal(left: &VecDeque<DigestRow>, right: &VecDeque<DigestRow>) -> bool {
    let count = left.len().max(right.len());
    let mut left = left.iter().peekable();
    let mut right = right.iter().peekable();
    let mut matches = 0;
    while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
        match a.id.cmp(&b.id) {
            Ordering::Less => {
                left.next();
            }
            Ordering::Greater => {
                right.next();
            }
            Ordering::Equal => {
                matches += usize::from(a.digest.is_some() && a.digest == b.digest);
                left.next();
                right.next();
            }
        }
    }
    matches * 2 >= count
}

struct DigestRow {
    id: i128,
    digest: Option<[u8; 32]>,
}

struct Reader<'a> {
    endpoint: &'a Endpoint,
    table: &'a Table,
    key: usize,
    key_name: String,
    qualified: String,
    digest_sql: String,
    full_select: String,
    rows: VecDeque<DigestRow>,
    cursor: Option<i128>,
    processed: Position,
    read: u64,
    expected: u64,
    finished: bool,
}

impl<'a> Reader<'a> {
    fn new(endpoint: &'a Endpoint, table: &'a Table, key: usize, expected: u64) -> Self {
        let dialect = endpoint.connection.dialect();
        let qualified = dialect.qualified_name(Some(&endpoint.namespace), &table.name);
        let key_name = dialect.quote_ident(&table.columns[key].name);
        let fields = table.columns.iter().enumerate().filter(|(index, _)| *index != key)
            .map(|(_, column)| {
                let name = dialect.quote_ident(&column.name);
                // Length-prefix fields, encode NULL separately, and preserve trailing spaces and binary values.
                match column.kind {
                    DataKind::Text | DataKind::Bytes => {
                        format!("IFNULL(CONCAT(OCTET_LENGTH({name}), _binary ':', {name}), _binary 'n:')")
                    }
                    _ => format!("IFNULL(CONCAT({name}, _binary ':'), _binary ':')"),
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let digest_sql =
            format!("SELECT {key_name}, UNHEX(SHA2(CONCAT({fields}), 256)) FROM {qualified}");
        let full_select = table
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                format!(
                    "{} AS ace_sync_col_{index}",
                    column.projection(dialect.as_ref())
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        Self {
            endpoint,
            table,
            key,
            key_name,
            qualified,
            digest_sql,
            full_select,
            rows: VecDeque::new(),
            cursor: None,
            processed: Position::default(),
            read: 0,
            expected,
            finished: false,
        }
    }

    fn needs_page(&self) -> bool {
        self.rows.is_empty() && !self.finished
    }

    fn pop(&mut self) -> DigestRow {
        let row = self.rows.pop_front().expect("digest row exists");
        self.processed.id = Some(row.id);
        self.processed.rows += 1;
        row
    }

    async fn read_page(&mut self, cancel: &CancelToken) -> Result<()> {
        let key = &self.key_name;
        let (where_clause, params) = match self.cursor {
            Some(id) => (
                format!(" WHERE {key} > ?"),
                vec![bind_id(id), Value::U64(PAGE_ROWS as u64)],
            ),
            None => (String::new(), vec![Value::U64(PAGE_ROWS as u64)]),
        };
        let sql = format!("{}{where_clause} ORDER BY {key} LIMIT ?", self.digest_sql);
        let rows = self.endpoint.query(&sql, &params, cancel).await?;
        self.finished = rows.len() < PAGE_ROWS;
        let units = rows.len() as u64;
        self.read += units;
        if self.read > self.expected || (self.finished && self.read != self.expected) {
            return Err(Note::KeyMissingRows.into());
        }
        for row in rows {
            let [id, digest]: [Value; 2] = row.try_into().map_err(|_| invalid_digest())?;
            let id = read_id(&id)?;
            if self.cursor.is_some_and(|previous| previous >= id) {
                return Err(Note::KeyOrder.into());
            }
            let digest = match digest {
                Value::Null => None,
                Value::String(digest) => Some(
                    digest
                        .into_bytes()
                        .try_into()
                        .map_err(|_| invalid_digest())?,
                ),
                Value::Bytes(digest) => Some(digest.try_into().map_err(|_| invalid_digest())?),
                _ => return Err(invalid_digest().into()),
            };
            self.cursor = Some(id);
            self.rows.push_back(DigestRow { id, digest });
        }
        Ok(())
    }

    async fn read_details(&self, ids: &[i128], cancel: &CancelToken) -> Result<Vec<Row>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let key = &self.key_name;
        let binds = std::iter::repeat_n("?", ids.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT {} FROM {} WHERE {key} IN ({binds}) ORDER BY {key}",
            self.full_select, self.qualified
        );
        let params: Vec<_> = ids.iter().copied().map(bind_id).collect();
        let rows = self.endpoint.query(&sql, &params, cancel).await?;
        if rows.len() != ids.len() {
            return Err(invalid_details());
        }
        rows.into_iter()
            .zip(ids)
            .map(|(row, &id)| {
                if row.len() != self.table.columns.len() || read_id(&row[self.key])? != id {
                    return Err(invalid_details());
                }
                self.table
                    .columns
                    .iter()
                    .zip(row)
                    .map(|(column, value)| column.parse_data(value))
                    .collect()
            })
            .collect()
    }
}

fn read_id(value: &Value) -> AceResult<i128> {
    integer(value).ok_or_else(invalid_digest)
}

pub(super) fn bind_id(id: i128) -> Value {
    i64::try_from(id)
        .map(Value::I64)
        .unwrap_or_else(|_| Value::U64(id as u64))
}

fn invalid_digest() -> AceError {
    AceError::msg("Invalid row digest returned by MySQL")
}

fn invalid_details() -> Error {
    Error::from(AceError::msg(
        "Could not read the differing rows from the snapshot",
    ))
}
