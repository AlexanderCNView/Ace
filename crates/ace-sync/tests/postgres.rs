use ace_core::parse_connection_string;
use ace_driver::CancelToken;
use ace_sync::{Commit, Mode, Note, Pair};
use common::{changes, commit_modes, compare, drop_tables, sql, text_keys, Endpoint};

mod common;

async fn endpoint(namespace: &str) -> Endpoint {
    let url = std::env::var("ACE_SYNC_TEST_POSTGRES_URL").expect("set ACE_SYNC_TEST_POSTGRES_URL");
    let info = parse_connection_string(&url).unwrap();
    Endpoint {
        connection: ace_postgres::driver().connect(&info).await.unwrap(),
        namespace: namespace.into(),
    }
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL database with ace_src and ace_dst schemas"]
async fn postgres_structure_data_sequences_and_conflicts() {
    let source = endpoint("ace_src").await;
    let target = endpoint("ace_dst").await;
    let (parent, child) = ("sync_parent", "sync_child");
    let scope = [child.to_owned(), parent.to_owned()];
    drop_tables(&[&source, &target], &[child, parent]).await;
    for statement in [
        format!(
            "CREATE TABLE ace_src.{parent} (id serial PRIMARY KEY, label varchar(40) NOT NULL DEFAULT 'x',
             amount numeric(12,4), seen timestamptz, flag boolean NOT NULL DEFAULT false, data bytea, code uuid)"
        ),
        format!("CREATE INDEX {parent}_label ON ace_src.{parent} (label DESC)"),
        format!(
            "CREATE TABLE ace_src.{child} (id integer PRIMARY KEY,
             parent_id integer NOT NULL REFERENCES ace_src.{parent} (id) ON DELETE CASCADE, note text)"
        ),
    ] {
        sql(&source, &statement).await;
    }
    let pair = Pair::new(source.clone(), target.clone()).await.unwrap();
    let structure = compare(&pair, &scope, Mode::Structure).await;
    let preview = structure.sql();
    assert_eq!(preview.matches("CREATE TABLE").count(), 2, "{preview}");
    assert!(
        preview.contains("CREATE INDEX") && preview.contains("FOREIGN KEY"),
        "{preview}"
    );
    structure
        .apply(Commit::Batch, &CancelToken::new(), |_| {})
        .await
        .unwrap();
    let structure = compare(&pair, &scope, Mode::Structure).await;
    assert!(!structure.pending(), "{:?}", structure.tables());

    sql(&source, &format!(
        "INSERT INTO ace_src.{parent} VALUES
         (1, 'a''b', 1.5, '2024-01-02 03:04:05.123456+00', true, '\\x00ff', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'),
         (2, '新增', NULL, NULL, false, NULL, NULL), (3, 'c', -0.0001, '1999-12-31 23:59:59+08', true, '\\x', NULL)"
    )).await;
    sql(
        &source,
        &format!("INSERT INTO ace_src.{child} VALUES (10, 1, 'n'), (11, 3, NULL)"),
    )
    .await;
    sql(
        &target,
        &format!(
            "INSERT INTO ace_dst.{parent} (id, label) VALUES (2, 'old'), (100, 'target only')"
        ),
    )
    .await;

    let plan = compare(&pair, &scope, Mode::Merge).await;
    assert_eq!(changes(&plan, parent), [2, 1, 1]);
    assert_eq!(changes(&plan, child), [2, 0, 0]);
    sql(
        &target,
        &format!("UPDATE ace_dst.{parent} SET label = 'moved' WHERE id = 2"),
    )
    .await;
    let conflict = plan
        .apply(Commit::Batch, &CancelToken::new(), |_| {})
        .await
        .unwrap_err()
        .to_string();
    assert!(conflict.contains("batch rolled back"), "{conflict}");

    let plan = compare(&pair, &scope, Mode::Merge).await;
    plan.apply(Commit::Batch, &CancelToken::new(), |_| {})
        .await
        .unwrap();
    let after = compare(&pair, &scope, Mode::Merge).await;
    assert!(!after.pending(), "{:?}", after.tables());
    let rows = |schema: &str| {
        format!("SELECT id, label, amount::text, seen::text, flag, data, code::text FROM {schema}.{parent} WHERE id < 100 ORDER BY id")
    };
    sql(&source, "SET TIME ZONE 'UTC'").await;
    sql(&target, "SET TIME ZONE 'UTC'").await;
    assert_eq!(
        sql(&source, &rows("ace_src")).await,
        sql(&target, &rows("ace_dst")).await
    );

    // After explicitly inserting key values, sequences must advance past the target table's current maximum.
    let next = sql(
        &target,
        &format!("INSERT INTO ace_dst.{parent} (label) VALUES ('next') RETURNING id"),
    )
    .await;
    assert_eq!(next[0][0].to_string(), "101");
    drop_tables(&[&source, &target], &[child, parent]).await;
    source.connection.close().await.unwrap();
    target.connection.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL database with ace_src and ace_dst schemas"]
async fn postgres_table_transactions_roll_back_every_batch_of_the_table() {
    let (source, target) = (endpoint("ace_src").await, endpoint("ace_dst").await);
    commit_modes(&source, &target, "commit_modes", |table| {
        format!("INSERT INTO {table} SELECT g, 'x' FROM generate_series(1, 2500) g")
    })
    .await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL database with ace_src and ace_dst schemas"]
async fn postgres_text_keys_stay_aligned_across_pages() {
    let (source, target) = (endpoint("ace_src").await, endpoint("ace_dst").await);
    text_keys(&source, &target, "text_keys", |table| {
        format!(
            "INSERT INTO {table} SELECT (ARRAY['a', 'B', '中', 'é'])[1 + g % 4] || g, g
             FROM generate_series(1, 2500) g"
        )
    })
    .await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL database with ace_src and ace_dst schemas"]
async fn postgres_blocks_nondeterministic_collation_keys() {
    let (source, target) = (endpoint("ace_src").await, endpoint("ace_dst").await);
    let table = "loose_keys";
    drop_tables(&[&source, &target], &[table]).await;
    sql(&source, "DROP COLLATION IF EXISTS public.ace_ci").await;
    sql(
        &source,
        "CREATE COLLATION public.ace_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
    )
    .await;
    for end in [&source, &target] {
        sql(
            end,
            &format!(
                "CREATE TABLE {}.{table} (k text COLLATE public.ace_ci PRIMARY KEY)",
                end.namespace
            ),
        )
        .await;
    }
    let pair = Pair::new(source.clone(), target.clone()).await.unwrap();
    let plan = compare(&pair, &[table.to_owned()], Mode::Merge).await;
    assert_eq!(plan.tables()[0].blocked, Some(Note::PostgresCollation));
    drop_tables(&[&source, &target], &[table]).await;
    sql(&source, "DROP COLLATION public.ace_ci").await;
}
