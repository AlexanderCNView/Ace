//! Database vs schema helpers.
//!
//! MySQL and MariaDB treat a database as the object namespace. PostgreSQL
//! connections are to a database, but tables live in a schema (`public` by
//! default). SQLite objects live in the `main` attachment. Callers should
//! pass [`object_schema`] into metadata and DDL helpers, not a PostgreSQL
//! database name.

use ace_core::EngineKind;

/// Default schema used for object listing and qualification when the session
/// has not selected one explicitly.
pub fn default_schema(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::Postgres | EngineKind::Kingbase => "public",
        EngineKind::Sqlite => "main",
        EngineKind::Mysql | EngineKind::MariaDb | EngineKind::Oracle => "",
    }
}

/// Namespace passed to `list_objects`, `table_meta`, and DDL qualification.
///
/// For PostgreSQL this is a schema (default `public`), never the database
/// name (`datname`). For MySQL/MariaDB it is the database. For SQLite it is
/// always `main`.
pub fn object_schema<'a>(
    engine: EngineKind,
    database: &'a str,
    current_schema: Option<&'a str>,
) -> &'a str {
    match engine {
        EngineKind::Postgres | EngineKind::Kingbase => current_schema
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("public"),
        EngineKind::Sqlite => "main",
        EngineKind::Mysql | EngineKind::MariaDb | EngineKind::Oracle => current_schema
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(database),
    }
}

/// Catalog chosen when a connection first opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialCatalog {
    pub database: String,
    pub schema: String,
}

const MYSQL_SYSTEM_DATABASES: &[&str] =
    &["information_schema", "performance_schema", "mysql", "sys"];

fn is_mysql_system_database(name: &str) -> bool {
    MYSQL_SYSTEM_DATABASES
        .iter()
        .any(|sys| name.eq_ignore_ascii_case(sys))
}

/// Pick the current database and object schema after connecting, without
/// talking to the server beyond the lists already fetched.
pub fn initial_catalog(
    engine: EngineKind,
    requested_database: Option<&str>,
    server_current_database: Option<&str>,
    databases: &[String],
) -> InitialCatalog {
    if engine == EngineKind::Sqlite {
        return InitialCatalog {
            database: "main".into(),
            schema: "main".into(),
        };
    }

    if engine == EngineKind::Oracle {
        let schema = first_nonempty(server_current_database).unwrap_or_default();
        return InitialCatalog {
            database: schema.clone(),
            schema,
        };
    }

    let database = first_nonempty(requested_database)
        .or_else(|| first_nonempty(server_current_database))
        .unwrap_or_else(|| {
            databases
                .iter()
                .find(|d| engine.is_postgres_family() || !is_mysql_system_database(d))
                .or_else(|| databases.first())
                .cloned()
                .unwrap_or_default()
        });

    let schema = match engine {
        EngineKind::Postgres | EngineKind::Kingbase => default_schema(engine).to_string(),
        _ => database.clone(),
    };

    InitialCatalog { database, schema }
}

fn first_nonempty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// True when changing database requires opening a new connection.
pub fn database_switch_reconnects(engine: EngineKind) -> bool {
    engine.is_postgres_family()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oracle_service_is_separate_from_schema() {
        assert_eq!(
            initial_catalog(
                EngineKind::Oracle,
                Some("XEPDB1"),
                Some("HR"),
                &["SYS".into()]
            ),
            InitialCatalog {
                database: "HR".into(),
                schema: "HR".into()
            }
        );
        assert!(!database_switch_reconnects(EngineKind::Oracle));
    }

    #[test]
    fn default_schema_is_public_for_postgres() {
        assert_eq!(default_schema(EngineKind::Postgres), "public");
        assert_eq!(default_schema(EngineKind::Kingbase), "public");
        assert_eq!(default_schema(EngineKind::Sqlite), "main");
        assert_eq!(default_schema(EngineKind::Mysql), "");
        assert_eq!(default_schema(EngineKind::MariaDb), "");
    }

    #[test]
    fn object_schema_does_not_use_postgres_datname() {
        assert_eq!(object_schema(EngineKind::Postgres, "appdb", None), "public");
        assert_eq!(
            object_schema(EngineKind::Postgres, "appdb", Some("")),
            "public"
        );
        assert_eq!(
            object_schema(EngineKind::Postgres, "appdb", Some("sales")),
            "sales"
        );
        assert_eq!(object_schema(EngineKind::Mysql, "shop", None), "shop");
        assert_eq!(
            object_schema(EngineKind::Mysql, "shop", Some("shop")),
            "shop"
        );
        assert_eq!(
            object_schema(EngineKind::Sqlite, "/tmp/app.db", Some("appdb")),
            "main"
        );
    }

    #[test]
    fn initial_catalog_prefers_requested_then_server_then_first_user_db() {
        let dbs = vec![
            "information_schema".into(),
            "mysql".into(),
            "shop".into(),
            "analytics".into(),
        ];
        assert_eq!(
            initial_catalog(EngineKind::Mysql, Some("analytics"), Some("shop"), &dbs),
            InitialCatalog {
                database: "analytics".into(),
                schema: "analytics".into(),
            }
        );
        assert_eq!(
            initial_catalog(EngineKind::Mysql, Some("  "), Some("shop"), &dbs),
            InitialCatalog {
                database: "shop".into(),
                schema: "shop".into(),
            }
        );
        assert_eq!(
            initial_catalog(EngineKind::Mysql, None, None, &dbs),
            InitialCatalog {
                database: "shop".into(),
                schema: "shop".into(),
            }
        );
    }

    #[test]
    fn initial_catalog_postgres_keeps_datname_and_defaults_schema_to_public() {
        let dbs = vec!["postgres".into(), "appdb".into()];
        assert_eq!(
            initial_catalog(EngineKind::Postgres, Some("appdb"), Some("postgres"), &dbs),
            InitialCatalog {
                database: "appdb".into(),
                schema: "public".into(),
            }
        );
        assert_eq!(
            initial_catalog(EngineKind::Postgres, None, Some("appdb"), &dbs),
            InitialCatalog {
                database: "appdb".into(),
                schema: "public".into(),
            }
        );
        assert_eq!(
            initial_catalog(EngineKind::Sqlite, Some("/tmp/db"), None, &[]),
            InitialCatalog {
                database: "main".into(),
                schema: "main".into(),
            }
        );
        assert!(database_switch_reconnects(EngineKind::Postgres));
        assert!(database_switch_reconnects(EngineKind::Kingbase));
        assert!(!database_switch_reconnects(EngineKind::Mysql));
        assert!(!database_switch_reconnects(EngineKind::Sqlite));
    }

    #[test]
    fn postgres_family_db_switch_must_keep_workspace_visible() {
        // UI contract used by AceApp::switch_database: these engines reopen a
        // connection, but the workspace session must stay mounted until the
        // new connection succeeds. Dropping it first flashes the connection
        // (home) screen, which is not intentional.
        for engine in [EngineKind::Postgres, EngineKind::Kingbase] {
            assert!(
                database_switch_reconnects(engine),
                "{engine:?} should reconnect rather than USE a database"
            );
        }
        for engine in [EngineKind::Mysql, EngineKind::MariaDb, EngineKind::Sqlite] {
            assert!(
                !database_switch_reconnects(engine),
                "{engine:?} should switch in place"
            );
        }
    }
}
