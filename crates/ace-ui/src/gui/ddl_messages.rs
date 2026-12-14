//! User-facing messages for dialect-aware DDL errors.

use crate::i18n::{t_str, Msg};
use ace_sql::{DdlError, UnsupportedDdl};

pub fn ddl_error_message(err: &DdlError) -> String {
    match err {
        DdlError::SqliteAlterUnsupported => t_str(Msg::SqliteCannotModifyColumn).to_string(),
        DdlError::OracleColumnEditUnsupported => {
            t_str(Msg::OracleColumnEditUnsupported).to_string()
        }
        DdlError::OracleColumnEditRequiresSeparateChanges => {
            t_str(Msg::OracleColumnEditRequiresSeparateChanges).to_string()
        }
        DdlError::Unsupported {
            engine: ace_core::EngineKind::Sqlite,
            operation,
        } => unsupported_ddl_message(*operation),
        other => other.to_string(),
    }
}

fn unsupported_ddl_message(operation: UnsupportedDdl) -> String {
    let msg = match operation {
        UnsupportedDdl::EditStructure => Msg::SqliteCannotModifyColumn,
        UnsupportedDdl::CreateDatabase => Msg::SqliteCannotCreateDatabase,
        UnsupportedDdl::DropDatabase => Msg::SqliteCannotDropDatabase,
        UnsupportedDdl::AddForeignKey => Msg::SqliteCannotAddForeignKey,
        UnsupportedDdl::DropForeignKey => Msg::SqliteCannotDropForeignKey,
        UnsupportedDdl::TableComment => Msg::SqliteCannotAlterTableComment,
        UnsupportedDdl::DropPrimaryKey => Msg::SqliteCannotDropPrimaryKey,
    };
    t_str(msg).to_string()
}

#[cfg(test)]
mod tests {
    use ace_core::EngineKind;
    use ace_sql::{DdlError, UnsupportedDdl};

    use super::*;

    #[test]
    fn maps_sqlite_unsupported_operations() {
        assert_eq!(
            ddl_error_message(&DdlError::SqliteAlterUnsupported),
            t_str(Msg::SqliteCannotModifyColumn)
        );
        assert_eq!(
            ddl_error_message(&DdlError::Unsupported {
                engine: EngineKind::Sqlite,
                operation: UnsupportedDdl::CreateDatabase,
            }),
            t_str(Msg::SqliteCannotCreateDatabase)
        );
        assert_eq!(
            ddl_error_message(&DdlError::Unsupported {
                engine: EngineKind::Sqlite,
                operation: UnsupportedDdl::DropPrimaryKey,
            }),
            t_str(Msg::SqliteCannotDropPrimaryKey)
        );
        assert_eq!(ddl_error_message(&DdlError::EmptyName), "name is required");
    }
}
