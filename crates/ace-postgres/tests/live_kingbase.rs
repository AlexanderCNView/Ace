//! Live KingbaseES check. All connection details come from the environment.
//!
//! Required:
//! - `ACE_KINGBASE_HOST`
//! - `ACE_KINGBASE_USER`
//! - `ACE_KINGBASE_DB`
//! - `ACE_KINGBASE_PASSWORD`
//!
//! Optional: `ACE_KINGBASE_PORT` (defaults to the engine default, 54321),
//! `ACE_KINGBASE_SEARCH_PATH`.
//!
//! Never hard-code host, user, database, or password in this file.
//! The test is ignored by default and returns immediately if any required
//! variable is unset, so `cargo test -- --ignored` is safe without secrets.

use ace_core::{ConnectionInfo, EngineKind};
use ace_driver::Connection;
use ace_postgres::PostgresConnection;

fn required_env(name: &str) -> Result<String, String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(name.to_string()),
    }
}

#[test]
#[ignore]
fn live_kingbase_connect_from_env() {
    let host = match required_env("ACE_KINGBASE_HOST") {
        Ok(v) => v,
        Err(missing) => {
            println!("skipping live Kingbase test: {missing} is unset");
            return;
        }
    };
    let user = match required_env("ACE_KINGBASE_USER") {
        Ok(v) => v,
        Err(missing) => {
            println!("skipping live Kingbase test: {missing} is unset");
            return;
        }
    };
    let database = match required_env("ACE_KINGBASE_DB") {
        Ok(v) => v,
        Err(missing) => {
            println!("skipping live Kingbase test: {missing} is unset");
            return;
        }
    };
    let password = match required_env("ACE_KINGBASE_PASSWORD") {
        Ok(v) => v,
        Err(missing) => {
            println!("skipping live Kingbase test: {missing} is unset");
            return;
        }
    };
    let port: u16 = std::env::var("ACE_KINGBASE_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| ConnectionInfo::default_port_for_engine(EngineKind::Kingbase));
    let search_path = std::env::var("ACE_KINGBASE_SEARCH_PATH")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let info = ConnectionInfo {
        engine: EngineKind::Kingbase,
        host,
        port,
        user,
        password: Some(password),
        database: Some(database),
        search_path,
        ..Default::default()
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async move {
        let conn = PostgresConnection::connect(&info)
            .await
            .unwrap_or_else(|e| panic!("Kingbase connect failed: {e}"));
        conn.ping()
            .await
            .unwrap_or_else(|e| panic!("ping failed: {e}"));
        let server = conn
            .server_info()
            .await
            .unwrap_or_else(|e| panic!("server_info failed: {e}"));
        println!(
            "engine={} version={} user={} db={}",
            server.engine_name,
            server.version,
            server.current_user,
            server.current_database.as_deref().unwrap_or("")
        );
        let dbs = conn
            .list_databases()
            .await
            .unwrap_or_else(|e| panic!("list_databases failed: {e}"));
        println!("databases_count={}", dbs.len());
        let objects = conn
            .list_objects("public")
            .await
            .unwrap_or_else(|e| panic!("list_objects(public) failed: {e}"));
        println!("public_objects={}", objects.len());
        for obj in objects.iter().take(20) {
            println!("  {} {:?}", obj.name, obj.kind);
        }
        if let Some(first) = objects.first() {
            let meta = conn
                .table_meta("public", &first.name)
                .await
                .unwrap_or_else(|e| panic!("table_meta({}) failed: {e}", first.name));
            println!(
                "table_meta {} columns={} indexes={}",
                first.name,
                meta.columns.len(),
                meta.indexes.len()
            );
        }
        let result = conn
            .execute(
                "SELECT current_database(), current_user, current_schema(), current_schemas(true)::text, version()",
                ace_driver::query::QueryOptions::default(),
                ace_driver::query::CancelToken::new(),
            )
            .await
            .unwrap_or_else(|e| panic!("probe query failed: {e}"));
        assert!(!result.rows.is_empty(), "probe query returned no rows");
    });
}
