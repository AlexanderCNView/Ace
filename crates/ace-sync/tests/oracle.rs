// Created by Codex on 2026-12-08

use ace_core::parse_connection_string;
use ace_driver::{CancelToken, QueryOptions};
use ace_sync::{Commit, Mode, Pair};
use common::{changes, commit_modes, compare, drop_tables, sql, text_keys, Endpoint};

mod common;

async fn endpoint(environment_variable: &str) -> Endpoint {
    let url = std::env::var(environment_variable).expect("configure the isolated Oracle schema");
    let info = parse_connection_string(&url).expect("valid Oracle connection URL");
    let connection = ace_oracle::driver()
        .connect(&info)
        .await
        .expect("connect to isolated Oracle");
    let namespace = connection.current_database().await.unwrap().unwrap();
    Endpoint {
        connection,
        namespace,
    }
}

#[tokio::test]
#[ignore = "requires isolated Oracle schemas and ACE_ORACLE_SYNC_SOURCE/ACE_ORACLE_SYNC_TARGET"]
async fn oracle_structure_data_and_batch_rollback() {
    let source = endpoint("ACE_ORACLE_SYNC_SOURCE").await;
    let target = endpoint("ACE_ORACLE_SYNC_TARGET").await;
    assert_ne!(source.namespace, target.namespace);
    let table = "ACE_SYNC";
    let scope = [table.to_owned()];
    drop_tables(&[&source, &target], &[table]).await;
    let cancel = CancelToken::new();
    let pair = Pair::new(source.clone(), target.clone()).await.unwrap();

    sql(&source, &format!(
        "CREATE TABLE {table} (ID NUMBER(10) NOT NULL, AMOUNT NUMBER(16,4), LABEL VARCHAR2(40 CHAR), PRIMARY KEY (ID))"
    )).await;
    let structure = compare(&pair, &scope, Mode::Structure).await;
    assert!(
        structure.sql().starts_with("CREATE TABLE"),
        "{}",
        structure.sql()
    );
    structure
        .apply(Commit::Batch, &cancel, |_| {})
        .await
        .unwrap();
    let structure = compare(&pair, &scope, Mode::Structure).await;
    assert!(!structure.pending(), "{:?}", structure.tables());

    for statement in [
        format!("INSERT INTO {table} VALUES (1, 11.2500, '新增')"),
        format!("INSERT INTO {table} VALUES (2, 22.1250, NULL)"),
    ] {
        sql(&source, &statement).await;
    }
    for statement in [
        format!("INSERT INTO {table} VALUES (2, 20.0000, 'old')"),
        format!("INSERT INTO {table} VALUES (3, NULL, 'keep')"),
    ] {
        sql(&target, &statement).await;
    }

    let plan = compare(&pair, &scope, Mode::Merge).await;
    assert_eq!(changes(&plan, table), [1, 1, 1]);
    sql(
        &target,
        &format!("UPDATE {table} SET AMOUNT = 21 WHERE ID = 2"),
    )
    .await;
    let conflict = plan
        .apply(Commit::Batch, &cancel, |_| {})
        .await
        .unwrap_err()
        .to_string();
    assert!(
        conflict.contains("(ID = 2; batch rolled back)"),
        "{conflict}"
    );
    assert_eq!(
        sql(
            &target,
            &format!("SELECT COUNT(*) FROM {table} WHERE ID = 1")
        )
        .await[0][0]
            .to_string(),
        "0"
    );
    assert_eq!(
        sql(&target, &format!("SELECT AMOUNT FROM {table} WHERE ID = 2")).await[0][0].to_string(),
        "21"
    );

    let plan = compare(&pair, &scope, Mode::Merge).await;
    assert_eq!(changes(&plan, table), [1, 1, 1]);
    plan.apply(Commit::Batch, &cancel, |_| {}).await.unwrap();
    let unchanged = compare(&pair, &scope, Mode::Merge).await;
    assert_eq!(changes(&unchanged, table), [0, 0, 1]);
    assert!(!unchanged.pending());
    drop_tables(&[&source, &target], &[table]).await;
    source.connection.close().await.unwrap();
    target.connection.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated Oracle schema and ACE_ORACLE_SYNC_SOURCE"]
async fn oracle_duplicates_table_structure_and_optional_rows() {
    use ace_sync::duplicate_oracle_table;

    let endpoint = endpoint("ACE_ORACLE_SYNC_SOURCE").await;
    let fixture = "ACE_COPY";
    let parent = format!("{fixture}_PARENT");
    let source = format!("{fixture}_SOURCE");
    let structure_only = format!("{fixture}_empty");
    let with_rows = format!("{fixture}_data");
    let tables = [&with_rows, &structure_only, &source, &parent].map(String::as_str);
    drop_tables(&[&endpoint], &tables).await;

    sql(
        &endpoint,
        &format!("CREATE TABLE {parent} (ID NUMBER(10) PRIMARY KEY)"),
    )
    .await;
    sql(
        &endpoint,
        &format!(
            "CREATE TABLE {source} (
                ID NUMBER(10),
                PARENT_ID NUMBER(10),
                REF_ID NUMBER(10) NOT NULL,
                LABEL VARCHAR2(40 CHAR) DEFAULT 'new' NOT NULL,
                AMOUNT NUMBER(16,4) DEFAULT 1.25 CHECK (AMOUNT >= 0),
                BODY CLOB,
                CONSTRAINT {fixture}_PK PRIMARY KEY (ID),
                CONSTRAINT {fixture}_UQ UNIQUE (LABEL),
                CONSTRAINT {fixture}_SELF FOREIGN KEY (PARENT_ID) REFERENCES {source} (ID),
                CONSTRAINT {fixture}_REF FOREIGN KEY (REF_ID) REFERENCES {parent} (ID)
            )"
        ),
    )
    .await;
    sql(
        &endpoint,
        &format!("CREATE INDEX {fixture}_IDX ON {source} (REF_ID, AMOUNT)"),
    )
    .await;
    sql(
        &endpoint,
        &format!("COMMENT ON TABLE {source} IS '表副本测试'"),
    )
    .await;
    sql(
        &endpoint,
        &format!("COMMENT ON COLUMN {source}.LABEL IS 'label''s comment'"),
    )
    .await;
    sql(&endpoint, &format!("INSERT INTO {parent} VALUES (9)")).await;
    sql(
        &endpoint,
        &format!("INSERT INTO {source} (ID, REF_ID) VALUES (1, 9)"),
    )
    .await;
    sql(
        &endpoint,
        &format!("INSERT INTO {source} VALUES (2, 1, 9, '复制', 12.3456, '正文')"),
    )
    .await;
    sql(&endpoint, "COMMIT").await;

    duplicate_oracle_table(&endpoint, &source, &structure_only, false)
        .await
        .unwrap();
    duplicate_oracle_table(&endpoint, &source, &with_rows, true)
        .await
        .unwrap();

    for (name, count) in [(&structure_only, "0"), (&with_rows, "2")] {
        let qualified = endpoint
            .connection
            .dialect()
            .qualified_name(Some(&endpoint.namespace), name);
        let row_count = sql(&endpoint, &format!("SELECT COUNT(*) FROM {qualified}")).await;
        assert_eq!(row_count[0][0].to_string(), count);
        let id_checks = sql(
            &endpoint,
            &format!(
                "SELECT COUNT(*) FROM USER_CONSTRAINTS c JOIN USER_CONS_COLUMNS cc
                    ON cc.CONSTRAINT_NAME = c.CONSTRAINT_NAME
                 WHERE c.TABLE_NAME = '{name}' AND c.CONSTRAINT_TYPE = 'C' AND cc.COLUMN_NAME = 'ID'"
            ),
        )
        .await;
        assert_eq!(id_checks[0][0].to_string(), "0");

        let meta = endpoint
            .connection
            .table_meta(&endpoint.namespace, name)
            .await
            .unwrap();
        let label = meta
            .columns
            .iter()
            .find(|column| column.name == "LABEL")
            .unwrap();
        assert_eq!(label.full_type, "VARCHAR2(40 CHAR)");
        assert_eq!(label.default.as_deref(), Some("'new'"));
        assert_eq!(label.comment.as_deref(), Some("label's comment"));
        assert!(!label.nullable);
        assert_eq!(meta.comment.as_deref(), Some("表副本测试"));
        assert!(meta.indexes.iter().any(|index| index.primary
            && index
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .eq(["ID"])));
        assert!(meta.indexes.iter().any(|index| index.unique
            && index
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .eq(["LABEL"])));
        assert!(meta.indexes.iter().any(|index| !index.unique
            && index
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .eq(["REF_ID", "AMOUNT"])));
        assert!(meta
            .foreign_keys
            .iter()
            .any(|key| key.ref_table == *name && key.columns == ["PARENT_ID"]));
        assert!(meta
            .foreign_keys
            .iter()
            .any(|key| key.ref_table == parent && key.columns == ["REF_ID"]));
        let check = endpoint.connection.execute(
            &format!("INSERT INTO {qualified} (ID, REF_ID, LABEL, AMOUNT) VALUES (3, 9, 'invalid', -1)"),
            QueryOptions::default(),
            CancelToken::new(),
        ).await;
        assert!(check.unwrap_err().to_string().contains("ORA-02290"));
        sql(&endpoint, "ROLLBACK").await;
    }

    assert!(
        duplicate_oracle_table(&endpoint, &source, &with_rows, false)
            .await
            .is_err()
    );
    let before = sql(
        &endpoint,
        &format!(
            "SELECT ID, PARENT_ID, REF_ID, LABEL, AMOUNT, DBMS_LOB.SUBSTR(BODY) FROM {source} ORDER BY ID"
        ),
    )
    .await;
    let after = sql(
        &endpoint,
        &format!(
            "SELECT ID, PARENT_ID, REF_ID, LABEL, AMOUNT, DBMS_LOB.SUBSTR(BODY) FROM \"{with_rows}\" ORDER BY ID"
        ),
    )
    .await;
    assert_eq!(before, after);
    drop_tables(&[&endpoint], &tables).await;
    endpoint.connection.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires isolated Oracle schemas and ACE_ORACLE_SYNC_SOURCE/ACE_ORACLE_SYNC_TARGET"]
async fn oracle_table_transactions_roll_back_every_batch_of_the_table() {
    let source = endpoint("ACE_ORACLE_SYNC_SOURCE").await;
    let target = endpoint("ACE_ORACLE_SYNC_TARGET").await;
    commit_modes(&source, &target, "ACE_COMMIT_MODES", |table| {
        format!("INSERT INTO {table} SELECT LEVEL, 'x' FROM DUAL CONNECT BY LEVEL <= 2500")
    })
    .await;
}

#[tokio::test]
#[ignore = "requires isolated Oracle schemas and ACE_ORACLE_SYNC_SOURCE/ACE_ORACLE_SYNC_TARGET"]
async fn oracle_text_keys_stay_aligned_across_pages() {
    let source = endpoint("ACE_ORACLE_SYNC_SOURCE").await;
    let target = endpoint("ACE_ORACLE_SYNC_TARGET").await;
    text_keys(&source, &target, "ACE_TEXT_KEYS", |table| {
        format!(
            "INSERT INTO {table} SELECT DECODE(MOD(LEVEL, 4), 0, 'a', 1, 'B', 2, '中', 'é') || LEVEL, LEVEL
             FROM DUAL CONNECT BY LEVEL <= 2500"
        )
    })
    .await;
}
