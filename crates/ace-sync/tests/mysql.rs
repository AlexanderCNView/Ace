use ace_core::parse_connection_string;
use ace_driver::{CancelToken, QueryOptions};
use ace_sync::{Commit, Mode, Pair};
use common::{apply, changes, commit_modes, compare, drop_tables, sql, text_keys, Endpoint};

mod common;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const DIGITS: &str = "digits AS (
    SELECT 0 AS n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3
    UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6
    UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9
)";

async fn connect(scheme: &str, port: &str, namespace: &str) -> Endpoint {
    let url = format!("{scheme}://root@127.0.0.1:{port}/{namespace}");
    let info = parse_connection_string(&url).unwrap();
    Endpoint {
        connection: ace_mysql::driver().connect(&info).await.unwrap(),
        namespace: namespace.into(),
    }
}

async fn endpoint(port: &str, namespace: &str) -> Endpoint {
    connect("mysql", port, namespace).await
}

/// Shared MySQL/MariaDB sync fixture; returns the source and target databases.
async fn endpoints(scheme: &str, variable: &str) -> (Endpoint, Endpoint) {
    let port = std::env::var(variable).unwrap_or_else(|_| panic!("set {variable}"));
    (
        connect(scheme, &port, "ace_sync_source").await,
        connect(scheme, &port, "ace_sync_target").await,
    )
}

async fn pair(source: &Endpoint, target: &Endpoint) -> Pair {
    Pair::new(source.clone(), target.clone()).await.unwrap()
}

#[tokio::test]
#[ignore = "requires an isolated initialized MySQL instance with ace_sync_source and ace_sync_target databases"]
async fn mysql_sync_preserves_insert_only_and_target_only_rows() {
    let (source, target) = endpoints("mysql", "ACE_SYNC_TEST_MYSQL_PORT").await;
    insert_only_and_target_only_rows(source, target).await;
}

#[tokio::test]
#[ignore = "requires an isolated MariaDB instance with ace_sync_source and ace_sync_target databases"]
async fn mariadb_sync_preserves_insert_only_and_target_only_rows() {
    let (source, target) = endpoints("mariadb", "ACE_SYNC_TEST_MARIADB_PORT").await;
    insert_only_and_target_only_rows(source, target).await;
}

#[tokio::test]
#[ignore = "requires isolated MySQL and MariaDB instances with ace_sync_source and ace_sync_target databases"]
async fn table_transactions_roll_back_every_batch_of_the_table() {
    for (scheme, variable) in [
        ("mysql", "ACE_SYNC_TEST_MYSQL_PORT"),
        ("mariadb", "ACE_SYNC_TEST_MARIADB_PORT"),
    ] {
        let (source, target) = endpoints(scheme, variable).await;
        commit_modes(&source, &target, "commit_modes", |table| {
            format!(
                "INSERT INTO {table} SELECT id, 'x' FROM (WITH {DIGITS}
                 SELECT 1 + a.n + 10*b.n + 100*c.n + 1000*d.n AS id
                 FROM digits a CROSS JOIN digits b CROSS JOIN digits c CROSS JOIN digits d) ids
                 WHERE id <= 2500"
            )
        })
        .await;
    }
}

#[tokio::test]
#[ignore = "requires isolated MySQL and MariaDB instances with ace_sync_source and ace_sync_target databases"]
async fn text_keys_stay_aligned_across_pages() {
    for (scheme, variable) in [
        ("mysql", "ACE_SYNC_TEST_MYSQL_PORT"),
        ("mariadb", "ACE_SYNC_TEST_MARIADB_PORT"),
    ] {
        let (source, target) = endpoints(scheme, variable).await;
        text_keys(&source, &target, "text_keys", |table| {
            format!(
                "INSERT INTO {table} SELECT CONCAT(ELT(1 + id % 4, 'a', 'B', '中', 'é'), id), id
                 FROM (WITH {DIGITS}
                 SELECT 1 + a.n + 10*b.n + 100*c.n + 1000*d.n AS id
                 FROM digits a CROSS JOIN digits b CROSS JOIN digits c CROSS JOIN digits d) ids
                 WHERE id <= 2500"
            )
        })
        .await;
    }
}

async fn insert_only_and_target_only_rows(source: Endpoint, target: Endpoint) {
    let name = "workspace_sync";
    drop_tables(&[&source, &target], &[name]).await;
    let create =
        format!("CREATE TABLE {name} (id INT PRIMARY KEY, payload INT NOT NULL) ENGINE=InnoDB");
    sql(&source, &create).await;
    sql(&target, &create).await;
    sql(
        &source,
        &format!("INSERT INTO {name} VALUES (1, 10), (2, 20), (4, 40)"),
    )
    .await;
    sql(
        &target,
        &format!("INSERT INTO {name} VALUES (1, 100), (3, 30), (4, 40)"),
    )
    .await;

    let pair = pair(&source, &target).await;
    let scope = [name.to_owned()];
    let preview = compare(&pair, &scope, Mode::Insert).await;
    let counts = preview.tables()[0].counts.as_ref().unwrap();
    assert_eq!(
        (counts.insert, counts.update, counts.keep, counts.equal),
        (1, 1, 1, 1)
    );
    apply(preview).await;
    let observe = format!("SELECT payload FROM {name} ORDER BY id");
    let payloads = |rows: Vec<Vec<ace_core::Value>>| {
        rows.into_iter()
            .map(|row| row[0].to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        payloads(sql(&target, &observe).await),
        ["100", "20", "30", "40"]
    );

    let preview = compare(&pair, &scope, Mode::Merge).await;
    assert!(preview.pending());
    apply(preview).await;
    assert_eq!(
        payloads(sql(&target, &observe).await),
        ["10", "20", "30", "40"]
    );
    drop_tables(&[&source, &target], &[name]).await;
    source.connection.close().await.unwrap();
    target.connection.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated initialized MySQL instance with ace_sync_source and ace_sync_target databases"]
async fn compares_applies_and_detects_mysql_conflicts() {
    let (source, target) = endpoints("mysql", "ACE_SYNC_TEST_MYSQL_PORT").await;
    structure_data_and_conflicts(source, target).await;
}

#[tokio::test]
#[ignore = "requires an isolated MariaDB instance with ace_sync_source and ace_sync_target databases"]
async fn compares_applies_and_detects_mariadb_conflicts() {
    let (source, target) = endpoints("mariadb", "ACE_SYNC_TEST_MARIADB_PORT").await;
    structure_data_and_conflicts(source, target).await;
}

async fn structure_data_and_conflicts(source: Endpoint, target: Endpoint) {
    sql(&source, "SET SESSION time_zone = '+00:00'").await;
    sql(&target, "SET SESSION time_zone = '+00:00'").await;
    let name = "accounts";
    drop_tables(&[&source, &target], &[name]).await;
    let scope = [name.to_owned()];
    sql(&source, &format!(
        "CREATE TABLE {name} (account INT NOT NULL, region VARCHAR(12) NOT NULL, balance DECIMAL(20,4) NOT NULL, modified TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP, PRIMARY KEY (account, region), KEY ix_balance (balance)) ENGINE=InnoDB"
    )).await;
    let pair = pair(&source, &target).await;
    let plan = compare(&pair, &scope, Mode::Structure).await;
    assert!(plan.sql().starts_with("CREATE TABLE"), "{}", plan.sql());
    assert!(sql(&target, "SHOW TABLES")
        .await
        .iter()
        .all(|row| row[0].to_string() != name));
    apply(plan).await;
    let after = compare(&pair, &scope, Mode::Structure).await;
    assert!(!after.pending(), "{:?}", after.tables());

    sql(
        &source,
        &format!("INSERT INTO {name} VALUES (1,'a',1234567890123456.1234,'2020-01-01 01:00:00'),(2,'b',50.1001,'2020-01-01 01:00:00')"),
    )
    .await;
    sql(
        &target,
        &format!("INSERT INTO {name} VALUES (1,'a',30,'2020-01-01 01:00:00'),(3,'c',40,'2020-01-01 01:00:00')"),
    )
    .await;
    let matching_rows = (10..310)
        .map(|id| format!("({id},'shared',1,'2020-01-01 01:00:00')"))
        .collect::<Vec<_>>()
        .join(",");
    let insert = format!("INSERT INTO {name} VALUES {matching_rows}");
    sql(&source, &insert).await;
    sql(&target, &insert).await;
    let plan = compare(&pair, &scope, Mode::Merge).await;
    assert_eq!(changes(&plan, name), [1, 1, 1]);
    sql(
        &target,
        &format!("UPDATE {name} SET balance=31, modified=modified WHERE account=1"),
    )
    .await;
    let conflict = plan
        .apply(Commit::Batch, &CancelToken::new(), |_| {})
        .await
        .unwrap_err()
        .to_string();
    assert!(
        conflict.contains("(account = 1, region = \"a\"; batch rolled back)"),
        "{conflict}"
    );
    assert_eq!(
        sql(
            &target,
            &format!("SELECT COUNT(*) FROM {name} WHERE account=2")
        )
        .await[0][0]
            .to_string(),
        "0"
    );
    let repeat = compare(&pair, &scope, Mode::Merge).await;
    assert_eq!(changes(&repeat, name), [1, 1, 1]);
    apply(repeat).await;
    let after = compare(&pair, &scope, Mode::Merge).await;
    assert_eq!(changes(&after, name), [0, 0, 1]);
    assert!(!after.pending());
    drop_tables(&[&source, &target], &[name]).await;
    source.connection.close().await.unwrap();
    target.connection.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated initialized MySQL instance with ace_sync_source and ace_sync_target databases"]
async fn synchronizes_multi_million_row_mysql_tables() {
    let port =
        std::env::var("ACE_SYNC_TEST_MYSQL_PORT").expect("set the isolated test instance port");
    let source = endpoint(&port, "ace_sync_source").await;
    let target = endpoint(&port, "ace_sync_target").await;
    let name = "large_sync";
    drop_tables(&[&source, &target], &[name]).await;
    let scope = [name.to_owned()];
    let create =
        format!("CREATE TABLE {name} (id INT PRIMARY KEY, score INT NOT NULL) ENGINE=InnoDB");
    sql(&source, &create).await;
    sql(&target, &create).await;

    sql(
        &source,
        &format!(
            "INSERT INTO {name} (id, score)
         WITH {DIGITS}
         SELECT 1 + a.n + b.n*10 + c.n*100 + d.n*1000 + e.n*10000 + f.n*100000 + m.n*1000000, 10
         FROM digits a CROSS JOIN digits b CROSS JOIN digits c
         CROSS JOIN digits d CROSS JOIN digits e CROSS JOIN digits f
         CROSS JOIN (SELECT 0 AS n UNION ALL SELECT 1) m"
        ),
    )
    .await;
    sql(
        &target,
        &format!(
            "INSERT INTO {name} SELECT id, IF(id <= 1000000, 20, score)
         FROM ace_sync_source.{name} WHERE id < 2000000"
        ),
    )
    .await;
    sql(&target, &format!("INSERT INTO {name} VALUES (2000001, 20)")).await;
    let started = Instant::now();
    let pair = pair(&source, &target).await;
    let plan = compare(&pair, &scope, Mode::Merge).await;
    eprintln!(
        "Compared 2,000,000 rows on each side in {:?}",
        started.elapsed()
    );
    let counts = [1, 1_000_000, 1];
    assert_eq!(changes(&plan, name), counts);

    let started = Instant::now();
    apply(plan).await;
    eprintln!("Applied 1,000,002 changes in {:?}", started.elapsed());

    let after = compare(&pair, &scope, Mode::Merge).await;
    assert!(!after.pending(), "{:?}", after.tables());
    drop_tables(&[&source, &target], &[name]).await;
    source.connection.close().await.unwrap();
    target.connection.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated initialized MySQL instance with ace_sync_source and ace_sync_target databases"]
async fn synchronizes_million_row_wide_mysql_tables() {
    let port =
        std::env::var("ACE_SYNC_TEST_MYSQL_PORT").expect("set the isolated test instance port");
    let source = endpoint(&port, "ace_sync_source").await;
    let target = endpoint(&port, "ace_sync_target").await;
    let name = "wide_sync";
    drop_tables(&[&source, &target], &[name]).await;
    let scope = [name.to_owned()];
    let integer_columns = (0..48).map(|index| format!("number_{index} INT NOT NULL"));
    let text_columns = (0..12).map(|index| format!("label_{index} VARCHAR(64)"));
    let fields = integer_columns
        .chain(text_columns)
        .collect::<Vec<_>>()
        .join(", ");
    let create = format!(
        "CREATE TABLE {name} (
            id INT PRIMARY KEY, {fields}, payload TEXT NOT NULL,
            fingerprint VARBINARY(64) NOT NULL, amount DECIMAL(18,4) NOT NULL
        ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4"
    );
    sql(&source, &create).await;
    sql(&target, &create).await;

    let integers = (0..48).map(|index| format!("id + {index}"));
    let labels = (0..12).map(|index| format!("RPAD(CONCAT(id, ':', {index}), 40, 'x')"));
    let values = integers.chain(labels).collect::<Vec<_>>().join(", ");
    sql(
        &source,
        &format!(
            "INSERT INTO {name}
             WITH {DIGITS}, ids AS (
                 SELECT 1 + a.n + b.n*10 + c.n*100 + d.n*1000 + e.n*10000 + f.n*100000 AS id
                 FROM digits a CROSS JOIN digits b CROSS JOIN digits c
                 CROSS JOIN digits d CROSS JOIN digits e CROSS JOIN digits f
             )
             SELECT id, {values},
                    REPEAT('项目', IF(id BETWEEN 500001 AND 500256, 8000, 64)),
                    UNHEX(LPAD(HEX(id), 128, '0')), id + 0.1234
             FROM ids ORDER BY id"
        ),
    )
    .await;
    sql(
        &target,
        &format!("INSERT INTO {name} SELECT * FROM ace_sync_source.{name} WHERE id < 1000000"),
    )
    .await;
    sql(
        &target,
        &format!("UPDATE {name} SET id = 1000001 WHERE id = 999999"),
    )
    .await;
    sql(
        &target,
        &format!("UPDATE {name} SET label_0 = NULL, number_1 = -1 WHERE id BETWEEN 1001 AND 2024"),
    )
    .await;
    sql(
        &target,
        &format!(
            "UPDATE {name} SET payload = CONCAT(LEFT(payload, CHAR_LENGTH(payload) - 1), '改')
             WHERE id BETWEEN 500001 AND 500256"
        ),
    )
    .await;
    let started = Instant::now();
    let pair = pair(&source, &target).await;
    let plan = compare(&pair, &scope, Mode::Merge).await;
    eprintln!(
        "Compared 64 columns and 1,000,000 source rows in {:?}",
        started.elapsed()
    );
    let counts = [2, 1_280, 1];
    assert_eq!(changes(&plan, name), counts);

    let started = Instant::now();
    apply(plan).await;
    eprintln!(
        "Applied 1,283 wide-table changes in {:?}",
        started.elapsed()
    );

    let started = Instant::now();
    let after = compare(&pair, &scope, Mode::Merge).await;
    eprintln!("Recompared the wide tables in {:?}", started.elapsed());
    assert!(!after.pending(), "{:?}", after.tables());
    drop_tables(&[&source, &target], &[name]).await;
    source.connection.close().await.unwrap();
    target.connection.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires the seeded wide-table benchmark fixture"]
async fn bench_mysql_wide_compare() {
    let port = std::env::var("ACE_SYNC_TEST_MYSQL_PORT").unwrap();
    let table = std::env::var("ACE_SYNC_TEST_MYSQL_TABLE").unwrap();
    let source = endpoint(&port, "ace_sync_source").await;
    let target = endpoint(&port, "ace_sync_target").await;
    let started = Instant::now();
    let pair = pair(&source, &target).await;
    let plan = compare(&pair, std::slice::from_ref(&table), Mode::Merge).await;
    eprintln!(
        "Wide compare took {:?}, differences {:?}",
        started.elapsed(),
        plan.tables()[0].counts
    );
    source.connection.close().await.unwrap();
    target.connection.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated initialized MySQL instance with ace_sync_source and ace_sync_target databases"]
async fn resumes_full_comparison_after_dense_digest_page() {
    let port =
        std::env::var("ACE_SYNC_TEST_MYSQL_PORT").expect("set the isolated test instance port");
    let source = endpoint(&port, "ace_sync_source").await;
    let target = endpoint(&port, "ace_sync_target").await;
    let name = "dense_digest";
    drop_tables(&[&source, &target], &[name]).await;
    let scope = [name.to_owned()];
    let create = format!(
        "CREATE TABLE {name} (id INT PRIMARY KEY, label VARCHAR(512),
         payload VARBINARY(256) NOT NULL, score INT NOT NULL)
         ENGINE=InnoDB DEFAULT CHARSET=utf8mb4"
    );
    sql(&source, &create).await;
    sql(&target, &create).await;
    sql(
        &source,
        &format!(
            "INSERT INTO {name} WITH {DIGITS}
             SELECT a.n + 10*b.n + 100*c.n + 1000*d.n + 10000*e.n - 4096,
                    'ab', X'63003A', 10
             FROM digits a CROSS JOIN digits b CROSS JOIN digits c
             CROSS JOIN digits d CROSS JOIN digits e WHERE e.n < 2"
        ),
    )
    .await;
    sql(
        &source,
        &format!("UPDATE {name} SET label = NULL WHERE id = -4096"),
    )
    .await;
    sql(
        &target,
        &format!("INSERT INTO {name} SELECT * FROM ace_sync_source.{name}"),
    )
    .await;
    sql(
        &target,
        &format!("UPDATE {name} SET label = '' WHERE id = -4096"),
    )
    .await;
    sql(
        &target,
        &format!("UPDATE {name} SET label = 'a', payload = X'6263003A' WHERE id = -4095"),
    )
    .await;
    sql(
        &target,
        &format!("UPDATE {name} SET label = 'ab ' WHERE id = -4094"),
    )
    .await;
    sql(
        &target,
        &format!("UPDATE {name} SET score = 11 WHERE id >= 0"),
    )
    .await;
    sql(
        &target,
        &format!("UPDATE {name} SET id = 17000 WHERE id = 4096"),
    )
    .await;

    let pair = pair(&source, &target).await;
    let compared = AtomicU64::new(0);
    let plan = pair
        .compare(&scope, Mode::Merge, &CancelToken::new(), |progress| {
            let units = progress.split(['/', ' ']).next().unwrap();
            compared.store(units.parse().unwrap(), Ordering::Relaxed);
        })
        .await
        .unwrap();
    assert_eq!(compared.into_inner(), 40_000);
    assert_eq!(changes(&plan, name), [1, 15_906, 1]);
    apply(plan).await;

    let after = compare(&pair, &scope, Mode::Merge).await;
    assert!(!after.pending(), "{:?}", after.tables());
    drop_tables(&[&source, &target], &[name]).await;
    source.connection.close().await.unwrap();
    target.connection.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated MySQL instance and ACE_SYNC_TEST_MYSQL_PORT"]
async fn mysql_explain_only_executes_one_statement() {
    let port = std::env::var("ACE_SYNC_TEST_MYSQL_PORT").unwrap();
    let endpoint = endpoint(&port, "ace_sync_source").await;
    sql(&endpoint, "SET @ace_explain_marker = 0").await;
    let result = endpoint
        .connection
        .execute_single(
            "EXPLAIN SELECT 1; SET @ace_explain_marker = 1",
            QueryOptions::default(),
            CancelToken::new(),
        )
        .await;
    assert!(result.is_err());
    let marker = sql(&endpoint, "SELECT @ace_explain_marker").await;
    assert_eq!(marker[0][0].to_string(), "0");
    assert!(endpoint
        .connection
        .execute_single(
            "EXPLAIN SELECT 1",
            QueryOptions::default(),
            CancelToken::new()
        )
        .await
        .unwrap()
        .is_result_set());
    endpoint.connection.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated MySQL instance and ACE_SYNC_TEST_MYSQL_PORT"]
async fn mysql_cancels_query_and_caps_retained_rows() {
    let port = std::env::var("ACE_SYNC_TEST_MYSQL_PORT").unwrap();
    let endpoint = endpoint(&port, "ace_sync_source").await;
    let cancel = CancelToken::new();
    let query =
        endpoint
            .connection
            .execute("SELECT SLEEP(10)", QueryOptions::default(), cancel.clone());
    let (result, ()) = tokio::join!(query, async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        cancel.cancel();
    });
    assert!(
        matches!(result, Err(ace_core::AceError::Cancelled)),
        "{result:?}"
    );
    let result = endpoint
        .connection
        .execute(
            &format!("WITH {DIGITS} SELECT a.n FROM digits a CROSS JOIN digits b"),
            QueryOptions {
                max_rows: Some(2),
                ..Default::default()
            },
            CancelToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.rows.len(), 2);
    assert_eq!(sql(&endpoint, "SELECT 42").await[0][0].to_string(), "42");
    endpoint.connection.close().await.unwrap();
}
