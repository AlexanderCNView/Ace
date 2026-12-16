use ace_core::{parse_connection_string, EngineKind, Value};
use ace_driver::{CancelToken, QueryOptions};

#[tokio::test]
#[ignore = "requires an Oracle instance and ACE_ORACLE_TEST_URL"]
async fn connects_and_queries_oracle() {
    let url = std::env::var("ACE_ORACLE_TEST_URL").expect("set ACE_ORACLE_TEST_URL");
    let info = parse_connection_string(&url).expect("valid Oracle URL");
    assert_eq!(info.engine, EngineKind::Oracle);

    let connection = ace_oracle::driver().connect(&info).await.unwrap();
    connection.ping().await.unwrap();
    let schema = connection.current_database().await.unwrap().unwrap();
    assert!(!schema.is_empty());
    assert_eq!(
        connection.server_info().await.unwrap().current_database,
        Some(schema.clone())
    );
    let schemas = connection.list_databases().await.unwrap();
    assert!(schemas.contains(&schema), "{schemas:?}");
    assert!(!schemas.iter().any(|name| name == "SYS"), "{schemas:?}");
    connection.list_objects(&schema).await.unwrap();

    let result = connection
        .execute(
            "SELECT 42, 'Ace' FROM SYS.DUAL;",
            QueryOptions {
                max_rows: Some(1),
                ..Default::default()
            },
            CancelToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.columns.len(), 2);
    assert_eq!(result.rows, vec![vec![Value::I64(42), Value::from("Ace")]]);
    connection.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an Oracle instance and ACE_ORACLE_TEST_URL"]
async fn connection_recovers_after_timeouts_and_cancellation() {
    let url = std::env::var("ACE_ORACLE_TEST_URL").expect("set ACE_ORACLE_TEST_URL");
    let info = parse_connection_string(&url).expect("valid Oracle URL");
    let connection = ace_oracle::driver().connect(&info).await.unwrap();
    let probe = || async {
        connection
            .execute(
                "SELECT 1 FROM SYS.DUAL",
                QueryOptions::default(),
                CancelToken::new(),
            )
            .await
            .unwrap()
            .rows
    };

    // After a timeout the driver may disconnect; the next call should reconnect and restore the previously selected schema.
    connection.use_database("SYSTEM").await.unwrap();
    let started = std::time::Instant::now();
    let timed_out = connection
        .execute(
            "BEGIN DBMS_SESSION.SLEEP(5); END;",
            QueryOptions {
                timeout_secs: Some(1),
                ..Default::default()
            },
            CancelToken::new(),
        )
        .await;
    assert!(timed_out.is_err(), "{timed_out:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(4));
    assert_eq!(probe().await, vec![vec![Value::I64(1)]]);
    assert_eq!(
        connection.current_database().await.unwrap().as_deref(),
        Some("SYSTEM")
    );

    let cancel = CancelToken::new();
    let rows = connection.execute(
        "SELECT LEVEL FROM SYS.DUAL CONNECT BY LEVEL <= 2000000",
        QueryOptions::default(),
        cancel.clone(),
    );
    let (result, ()) = tokio::join!(rows, async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        cancel.cancel();
    });
    assert!(result.is_err(), "the scan should stop when cancelled");
    assert_eq!(probe().await, vec![vec![Value::I64(1)]]);
    connection.close().await.unwrap();
}
