// Created by Claude on 2026-12-14

use crate::Commit;
use ace_core::AceError;
use std::fmt;

/// 给用户看的同步提示。UI 按变体翻译；`Display` 是英文原文，供测试和日志使用。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Note {
    TableMissing,
    InnoDbRequired,
    SqliteOnConflict,
    ColumnsDiffer,
    ColumnMissing(String),
    ColumnDefinition(String),
    ColumnType {
        column: String,
        definition: String,
    },
    ColumnValue(String),
    OracleColumnOptions,
    NoUniqueKey,
    MysqlCharacterKeys,
    OracleCharacterKeys,
    OracleCollation,
    PostgresCollation,
    KeyMissingRows,
    KeyOrder,
    KeyNull,
    KeyValue,
    CircularForeignKeys,
    InsertTrigger,
    UpdateTrigger,
    IdentityInsert,
    IdentityUpdate,
    NoWritableColumns,
    CascadingUpdate,
    GeneratedOnly,
    BaseTable,
    TableFeatures,
    TableOrQuoting,
    TableOptions,
    SourceDefinition,
    SourceIndex,
    TableDefaults,
    IncompleteColumn,
    ColumnChange,
    SqliteNotNullColumn,
    SpecialColumn,
    IndexDefinition,
    SqliteConstraints,
    ForeignKey,
    TargetForeignKey,
    SameEngineRequired,
    SameEndpoint,
    TargetChanged,
    TargetSqlModeChanged,
    /// Oracle 只读事务读不到几秒内刚建或刚改结构的表（ORA-01466）。
    TableJustChanged,
    TargetTableChanged(String),
    SelectRequiredChanges(String),
    /// 驱动或元数据层给出的原文。
    Other(String),
}

impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::ColumnMissing(column) => return write!(f, "Column {column} is missing on the target"),
            Self::ColumnDefinition(column) => return write!(f, "Definitions differ for column {column}"),
            Self::ColumnType { column, definition } => {
                return write!(f, "Unsupported column type {column} ({definition})")
            }
            Self::ColumnValue(column) => {
                return write!(f, "Column {column} contains a value that cannot be synchronized exactly")
            }
            Self::TargetTableChanged(table) => {
                return write!(f, "Target table {table} changed. Compare again before applying")
            }
            Self::SelectRequiredChanges(object) => {
                return write!(f, "Select the required changes for {object}")
            }
            Self::Other(text) => text,
            Self::TableMissing => "Table must exist on both sides",
            Self::InnoDbRequired => "Data synchronization requires InnoDB on both sides",
            Self::SqliteOnConflict => "SQLite ON CONFLICT clauses can silently replace target rows",
            Self::ColumnsDiffer => "The source and target columns differ",
            Self::OracleColumnOptions => "Oracle column collation or generation options differ",
            Self::NoUniqueKey => "No common supported non-null unique key",
            Self::MysqlCharacterKeys => "Character keys require matching MySQL versions and collations",
            Self::OracleCharacterKeys => "Oracle character keys require binary comparison",
            Self::OracleCollation => "Oracle data comparison requires column collation metadata",
            Self::PostgresCollation => {
                "Character keys with a nondeterministic PostgreSQL collation cannot be compared byte by byte"
            }
            Self::KeyMissingRows => "The selected key did not identify every row in the snapshot",
            Self::KeyOrder => "The selected key does not provide a consistent unique sort order",
            Self::KeyNull => "The selected key contains a NULL",
            Self::KeyValue => "The selected key contains an unsupported value",
            Self::CircularForeignKeys => "Circular foreign key dependency",
            Self::InsertTrigger => "Inserting rows would fire an enabled target trigger",
            Self::UpdateTrigger => "Updating rows would fire an enabled target trigger",
            Self::IdentityInsert => "GENERATED ALWAYS identity does not allow inserting source key values",
            Self::IdentityUpdate => "GENERATED ALWAYS identity values cannot be changed",
            Self::NoWritableColumns => "Table has no writable columns",
            Self::CascadingUpdate => "Updating this table may cascade to rows outside the selection",
            Self::GeneratedOnly => "Only generated column values differ",
            Self::BaseTable => "The object is unavailable as a base table on one endpoint.",
            Self::TableFeatures => "The table has structural features outside the supported scope.",
            Self::TableOrQuoting => {
                "The table has unsupported structural features or an incompatible MySQL quoting mode."
            }
            Self::TableOptions => "Table options differ.",
            Self::SourceDefinition => "The source table definition cannot be reproduced in the target.",
            Self::SourceIndex => "A source index definition is incomplete.",
            Self::TableDefaults => {
                "Different table defaults can change the column's character set or collation."
            }
            Self::IncompleteColumn => "The complete column definition is unavailable.",
            Self::ColumnChange => "Changing an existing column requires a manual migration.",
            Self::SqliteNotNullColumn => "SQLite can only add a NOT NULL column with a default value.",
            Self::SpecialColumn => {
                "Generated, invisible, and AUTO_INCREMENT columns require a dedicated migration."
            }
            Self::IndexDefinition => "The index or constraint has an unsupported definition.",
            Self::SqliteConstraints => "SQLite constraints can only change by rebuilding the table.",
            Self::ForeignKey => "The foreign key has unsupported options or references another schema.",
            Self::TargetForeignKey => "The target foreign key has unsupported options.",
            Self::SameEngineRequired => "Select two schemas of the same engine",
            Self::SameEndpoint => "Source and target must differ",
            Self::TargetChanged => "Target changed. Compare again before applying",
            Self::TargetSqlModeChanged => "Target SQL mode changed. Compare again before applying",
            Self::TableJustChanged => "A table definition changed moments ago. Compare again in a few seconds",
        };
        f.write_str(text)
    }
}

/// 写入中途失败后的事务结果。
#[derive(Debug)]
pub enum Outcome {
    /// 失败发生在事务之外（结构语句、复验基线、推进序列）。
    Stopped,
    RolledBack(Commit),
    NotApplied(Commit),
    Unknown,
    RollbackFailed(AceError),
}

#[derive(Debug)]
pub struct ApplyFailure {
    /// 失败前已提交的行数或结构语句数。
    pub applied: u64,
    pub table: String,
    /// 出错行的键，只有确知是哪条语句时才有。
    pub key: Option<String>,
    pub outcome: Outcome,
    pub cause: Error,
}

#[derive(Debug)]
pub enum Error {
    Note(Note),
    Database(AceError),
    Apply(Box<ApplyFailure>),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Database(AceError::Cancelled))
    }
}

impl From<AceError> for Error {
    /// 驱动的 NotSupported 与同步自身的提示同属「不能同步」，比对时一律记为跳过原因。
    fn from(error: AceError) -> Self {
        match error {
            AceError::NotSupported(text) => Self::Note(Note::Other(text)),
            error => Self::Database(error),
        }
    }
}

impl From<Note> for Error {
    fn from(note: Note) -> Self {
        Self::Note(note)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Note(note) => note.fmt(f),
            Self::Database(error) => error.fmt(f),
            Self::Apply(failure) => {
                let ApplyFailure {
                    applied,
                    table,
                    key,
                    outcome,
                    cause,
                } = failure.as_ref();
                write!(f, "{applied} ✓ · {table}: {cause}")?;
                let outcome = match outcome {
                    Outcome::Stopped => None,
                    Outcome::RolledBack(commit) => Some(format!("{} rolled back", commit.unit())),
                    Outcome::NotApplied(commit) => Some(format!("{} not applied", commit.unit())),
                    Outcome::Unknown => Some("commit outcome unknown".to_owned()),
                    Outcome::RollbackFailed(error) => {
                        Some(format!("rollback failed: {error}; commit outcome unknown"))
                    }
                };
                match (key, outcome) {
                    (Some(key), Some(outcome)) => write!(f, " ({key}; {outcome})")?,
                    (None, Some(outcome)) => write!(f, " ({outcome})")?,
                    _ => {}
                }
                f.write_str(" · Recheck target before retrying")
            }
        }
    }
}

impl std::error::Error for Error {}
