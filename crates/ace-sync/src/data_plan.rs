use crate::{DataBaseline, Mode, Note, Statement};
use ace_core::{AceError, AceResult};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::sync::Mutex;

const BATCH_ROWS: usize = 2000;
const BATCH_BYTES: usize = 4 * 1024 * 1024;
const FRAME_HEADER: u64 = size_of::<u64>() as u64;
const EXAMPLES: usize = 6;

/// Write changes: inserts and updates. Target-only rows are counted and never deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum WriteKind {
    Insert,
    Update,
}

#[derive(Debug, Default)]
pub(crate) struct DataTableSummary {
    /// insert / update / keep (target-only)
    pub counts: [usize; 3],
    /// Rows among insert/update for which a statement can be generated
    pub writable: [usize; 2],
    pub notes: BTreeSet<Note>,
    pub blocked: Option<Note>,
    /// First few differing rows for review
    pub examples: Vec<String>,
    /// First insert/update statement sample
    pub samples: [Option<String>; 2],
    /// Rows identical to the source; available only after the full-table compare finishes.
    pub equal: Option<u64>,
}

impl DataTableSummary {
    /// Rows to write in the current mode: insert-only mode excludes updates.
    pub fn writes(&self, mode: Mode) -> u64 {
        let [inserts, updates] = self.writable;
        (inserts + if mode == Mode::Merge { updates } else { 0 }) as u64
    }
}

#[derive(Debug)]
pub(crate) struct DataPlan {
    pub tables: BTreeMap<String, DataTableSummary>,
    pub ranges: Vec<TableRange>,
    pub baselines: BTreeMap<String, DataBaseline>,
    file: Option<Mutex<File>>,
}

#[derive(Debug)]
pub(crate) struct TableRange {
    pub name: String,
    pub changes: Range<u64>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct DataOperation {
    pub kind: WriteKind,
    pub statement: Statement,
    /// Row locator used on error, e.g. `id = 2`.
    pub key: String,
}

impl DataPlan {
    pub fn read_batch(&self, remaining: &mut Range<u64>) -> AceResult<Vec<DataOperation>> {
        let file = self.file.as_ref().ok_or_else(invalid_frame)?;
        let mut file = file
            .lock()
            .map_err(|_| AceError::msg("Could not read synchronization plan"))?;
        let size = read_size(&mut file, remaining.start)?;
        let length = size
            .checked_add(FRAME_HEADER)
            .filter(|length| *length <= remaining.end - remaining.start)
            .ok_or_else(invalid_frame)?;
        let start = remaining.start;
        remaining.start += length;
        let mut bytes = vec![0; usize::try_from(size).map_err(|_| invalid_frame())?];
        file.seek(SeekFrom::Start(start + FRAME_HEADER))?;
        file.read_exact(&mut bytes)?;
        drop(file);

        let operations = serde_json::Deserializer::from_slice(&bytes)
            .into_iter()
            .collect::<Result<Vec<DataOperation>, _>>()?;
        if operations.is_empty() || operations.len() > BATCH_ROWS {
            return Err(invalid_frame());
        }
        Ok(operations)
    }
}

fn read_size(file: &mut File, position: u64) -> AceResult<u64> {
    let mut bytes = [0; size_of::<u64>()];
    file.seek(SeekFrom::Start(position))?;
    file.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn invalid_frame() -> AceError {
    AceError::msg("Invalid synchronization plan data")
}

#[derive(Default)]
pub(crate) struct DataPlanBuilder {
    tables: BTreeMap<String, DataTableSummary>,
    ranges: Vec<TableRange>,
    file: Option<File>,
    position: u64,
}

impl DataPlanBuilder {
    pub fn skip(&mut self, table: &str, note: Note) {
        self.tables
            .entry(table.into())
            .or_default()
            .notes
            .insert(note);
    }

    pub fn begin_table(&mut self, table: &str) -> AceResult<TableWriter<'_>> {
        let file = match &mut self.file {
            Some(file) => file,
            file => file.insert(tempfile::tempfile()?),
        };
        file.seek(SeekFrom::Start(self.position))?;
        Ok(TableWriter {
            name: table.into(),
            summary: DataTableSummary::default(),
            range: self.position..self.position,
            buffer: Vec::new(),
            rows: 0,
            builder: self,
        })
    }

    pub fn finish(self, baselines: BTreeMap<String, DataBaseline>) -> DataPlan {
        DataPlan {
            tables: self.tables,
            ranges: self.ranges,
            baselines,
            file: self.file.map(Mutex::new),
        }
    }
}

pub(crate) struct TableWriter<'a> {
    name: String,
    summary: DataTableSummary,
    range: Range<u64>,
    buffer: Vec<u8>,
    rows: usize,
    builder: &'a mut DataPlanBuilder,
}

impl TableWriter<'_> {
    pub fn record_equal_rows(&mut self, source_rows: u64) -> AceResult<()> {
        let [inserts, updates, _] = self.summary.counts;
        let equal = source_rows
            .checked_sub((inserts + updates) as u64)
            .ok_or_else(invalid_frame)?;
        self.summary.equal = Some(equal);
        Ok(())
    }

    pub fn keep(&mut self) {
        self.summary.counts[2] += 1;
    }

    pub fn example(&mut self, describe: impl FnOnce() -> String) {
        if self.summary.examples.len() < EXAMPLES {
            self.summary.examples.push(describe());
        }
    }

    pub fn push(
        &mut self,
        kind: WriteKind,
        operation: Result<(Statement, String), Note>,
    ) -> AceResult<()> {
        self.summary.counts[kind as usize] += 1;
        let (statement, key) = match operation {
            Ok(operation) => operation,
            Err(note) => {
                self.summary.notes.insert(note);
                return Ok(());
            }
        };
        self.summary.writable[kind as usize] += 1;
        self.summary.samples[kind as usize].get_or_insert_with(|| statement.sql.clone());
        serde_json::to_writer(
            &mut self.buffer,
            &DataOperation {
                kind,
                statement,
                key,
            },
        )?;
        self.buffer.push(b'\n');
        self.rows += 1;
        if self.rows >= BATCH_ROWS || self.buffer.len() >= BATCH_BYTES {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> AceResult<()> {
        if self.rows == 0 {
            return Ok(());
        }
        let file = self
            .builder
            .file
            .as_mut()
            .expect("temporary plan file initialized");
        let size = self.buffer.len() as u64;
        file.write_all(&size.to_le_bytes())?;
        file.write_all(&self.buffer)?;
        self.range.end += size + FRAME_HEADER;
        self.buffer.clear();
        self.rows = 0;
        Ok(())
    }

    pub fn commit(mut self) -> AceResult<()> {
        self.flush()?;
        if self.summary.counts != [0; 3] {
            self.builder.position = self.range.end;
            self.builder.ranges.push(TableRange {
                name: self.name.clone(),
                changes: self.range,
            });
        }
        self.builder.tables.insert(self.name, self.summary);
        Ok(())
    }

    pub fn discard(self) -> AceResult<()> {
        let file = self
            .builder
            .file
            .as_mut()
            .expect("temporary plan file initialized");
        file.set_len(self.builder.position)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_core::Value;

    fn insert(id: u64) -> (Statement, String) {
        (
            Statement {
                sql: "INSERT INTO items (id) VALUES (?)".into(),
                params: vec![Value::U64(id)],
            },
            format!("id = {id}"),
        )
    }

    #[test]
    fn preserves_write_order_across_batches_and_discards_skipped_tables() {
        let mut builder = DataPlanBuilder::default();
        let mut table = builder.begin_table("items").unwrap();
        for id in 0..=BATCH_ROWS as u64 {
            table.push(WriteKind::Insert, Ok(insert(id))).unwrap();
        }
        table.keep();
        table.commit().unwrap();
        let size = builder.position;

        let mut skipped = builder.begin_table("skipped").unwrap();
        for id in 0..BATCH_ROWS as u64 {
            skipped.push(WriteKind::Insert, Ok(insert(id))).unwrap();
        }
        skipped.discard().unwrap();

        let plan = builder.finish(BTreeMap::new());
        assert_eq!(plan.tables.len(), 1);
        assert_eq!(plan.tables["items"].counts, [BATCH_ROWS + 1, 0, 1]);
        let mut remaining = plan.ranges[0].changes.clone();
        let mut batches = Vec::new();
        while !remaining.is_empty() {
            let batch = plan.read_batch(&mut remaining).unwrap();
            batches.push(batch.len());
            assert!(batch
                .iter()
                .all(|operation| operation.kind == WriteKind::Insert
                    && operation.key == format!("id = {}", operation.statement.params[0])));
        }
        assert_eq!(batches, [BATCH_ROWS, 1]);
        let file = plan.file.unwrap().into_inner().unwrap();
        assert_eq!(file.metadata().unwrap().len(), size);
    }
}
