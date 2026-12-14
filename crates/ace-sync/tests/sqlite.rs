// Created by worker on 2026-12-14

use ace_core::{ConnectionInfo, EngineKind, Value};
use ace_driver::CancelToken;
use ace_sync::{Commit, Error, Mode, Note, Pair, Plan};
use common::{apply, sql, text_keys, Endpoint};

mod common;
use std::sync::Arc;

async fn db() -> Endpoint {
    let info = ConnectionInfo {
        engine: EngineKind::Sqlite,
        database: Some(":memory:".into()),
        ..Default::default()
    };
    Endpoint {
        connection: Arc::new(ace_sqlite::SqliteConnection::connect(&info).await.unwrap()),
        namespace: "main".into(),
    }
}
async fn plan(p: &Pair, m: Mode) -> Plan {
    p.compare(&["order".into()], m, &CancelToken::new(), |_| {})
        .await
        .unwrap()
}
#[tokio::test]
async fn structure_then_data() {
    let (a, b) = (db().await, db().await);
    let p = Pair::new(a.clone(), b.clone()).await.unwrap();
    sql(
        &a,
        "CREATE TABLE [order](id INTEGER PRIMARY KEY AUTOINCREMENT, [desc] TEXT, payload BLOB)",
    )
    .await;
    sql(&a, "CREATE INDEX ix ON [order]([desc] DESC)").await;
    let mut preview = plan(&p, Mode::Structure).await;
    assert_eq!(preview.tables()[0].ddl.len(), 2);
    preview.toggle(0, 0);
    assert!(!preview.pending());
    assert!(preview.sql().is_empty());
    preview.toggle(0, 1);
    assert!(preview.sql().contains("CREATE TABLE"));
    assert!(preview.sql().contains("CREATE INDEX"));
    assert!(b.connection.list_objects("main").await.unwrap().is_empty());
    apply(preview).await;
    assert!(!plan(&p, Mode::Structure).await.pending());
    sql(&a, "ALTER TABLE [order] ADD COLUMN note TEXT").await;
    apply(plan(&p, Mode::Structure).await).await;
    sql(&a,"WITH RECURSIVE s(x) AS (VALUES(-10) UNION ALL SELECT x+1 FROM s WHERE x<320) INSERT INTO [order] SELECT x,'a''b',X'00FFFF',NULL FROM s").await;
    sql(
        &b,
        "INSERT INTO [order] VALUES (3,'different',NULL,''),(400,'keep',NULL,NULL)",
    )
    .await;
    let preview = plan(&p, Mode::Insert).await;
    let c = preview.tables()[0].counts.as_ref().unwrap();
    assert_eq!((c.insert, c.update, c.keep), (330, 1, 1));
    assert!(c
        .insert_sql
        .as_ref()
        .unwrap()
        .contains("VALUES (?, ?, ?, ?)"));
    assert!(!c.update_sql.as_ref().unwrap().contains("different"));
    apply(preview).await;
    assert!(!plan(&p, Mode::Insert).await.pending());
    assert!(plan(&p, Mode::Merge).await.pending());
    apply(plan(&p, Mode::Merge).await).await;
    assert!(!plan(&p, Mode::Merge).await.pending());
    assert_eq!(
        sql(&b, "SELECT [desc],payload,note FROM [order] WHERE id=3").await[0],
        vec![
            Value::String("a'b".into()),
            Value::Bytes(vec![0, 255, 255]),
            Value::Null
        ]
    );
    assert_eq!(
        sql(&b, "SELECT [desc] FROM [order] WHERE id=400").await[0][0].as_str(),
        Some("keep")
    );
}

#[tokio::test]
async fn conflicts_cancellation_and_rollback() {
    let (a, b) = (db().await, db().await);
    let p = Pair::new(a.clone(), b.clone()).await.unwrap();
    for end in [&a, &b] {
        sql(
            end,
            "CREATE TABLE [order](id INTEGER PRIMARY KEY,v TEXT UNIQUE)",
        )
        .await;
        sql(
            end,
            "CREATE TABLE replaced(id INTEGER PRIMARY KEY,v TEXT UNIQUE ON CONFLICT REPLACE)",
        )
        .await;
    }
    sql(&a, "INSERT INTO [order] VALUES(1,'a'),(2,'b')").await;
    let stale = plan(&p, Mode::Merge).await;
    sql(&b, "INSERT INTO [order] VALUES(3,'b')").await;
    let error = stale
        .apply(Commit::Batch, &Default::default(), |_| {})
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("(id = 2; batch rolled back)"), "{error}");
    assert_eq!(
        sql(&b, "SELECT id FROM [order]").await,
        vec![vec![Value::I64(3)]]
    );
    let replaced = p
        .compare(
            &["replaced".into()],
            Mode::Merge,
            &CancelToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(replaced.tables()[0].blocked, Some(Note::SqliteOnConflict));
    let token = CancelToken::new();
    token.cancel();
    assert!(plan(&p, Mode::Insert)
        .await
        .apply(Commit::Batch, &token, |_| {})
        .await
        .is_err_and(|error| error.is_cancelled()));
    sql(
        &b,
        "CREATE TRIGGER tr AFTER INSERT ON [order] BEGIN SELECT 1; END",
    )
    .await;
    assert_eq!(
        plan(&p, Mode::Insert).await.tables()[0].blocked,
        Some(Note::InsertTrigger)
    );
}

#[tokio::test]
async fn rejects_same_connection_and_missing_key() {
    let (a, b) = (db().await, db().await);
    assert!(matches!(
        Pair::new(a.clone(), a.clone()).await,
        Err(Error::Note(Note::SameEndpoint))
    ));
    for e in [&a, &b] {
        sql(e, "CREATE TABLE [order](v TEXT)").await;
    }
    let p = Pair::new(a, b).await.unwrap();
    let t = plan(&p, Mode::Merge).await;
    assert!(!t.pending());
    assert_eq!(t.tables()[0].blocked, Some(Note::NoUniqueKey));
}

#[tokio::test]
async fn foreign_keys_are_ordered_and_cycles_are_blocked() {
    let (a, b) = (db().await, db().await);
    for e in [&a, &b] {
        for ddl in [
            "CREATE TABLE parent(id INTEGER PRIMARY KEY)",
            "CREATE TABLE child(id INTEGER PRIMARY KEY,p INTEGER REFERENCES parent(id))",
            "CREATE TABLE tree(id INTEGER PRIMARY KEY,p INTEGER REFERENCES tree(id))",
            "CREATE TABLE ping(id INTEGER PRIMARY KEY,q INTEGER REFERENCES pong(id))",
            "CREATE TABLE pong(id INTEGER PRIMARY KEY,q INTEGER REFERENCES ping(id))",
        ] {
            sql(e, ddl).await;
        }
    }
    for dml in [
        "INSERT INTO parent VALUES(1)",
        "INSERT INTO child VALUES(2,1)",
        "INSERT INTO tree VALUES(1,NULL)",
        "INSERT INTO ping VALUES(1,NULL)",
        "INSERT INTO pong VALUES(1,NULL)",
    ] {
        sql(&a, dml).await;
    }
    let p = Pair::new(a, b.clone()).await.unwrap();
    let names = ["child", "tree", "ping", "parent", "pong"].map(String::from);
    let preview = p
        .compare(&names, Mode::Insert, &Default::default(), |_| {})
        .await
        .unwrap();
    let position = |name: &str| {
        preview
            .tables()
            .iter()
            .position(|t| t.name == name)
            .unwrap()
    };
    let blocked = |name: &str| preview.tables()[position(name)].blocked.clone();
    assert_eq!([blocked("tree"), blocked("child")], [None, None]);
    let cycle = Some(Note::CircularForeignKeys);
    assert_eq!([blocked("ping"), blocked("pong")], [cycle.clone(), cycle]);
    apply(preview).await;
    assert_eq!(sql(&b, "SELECT p FROM child").await[0][0], Value::I64(1));
    assert_eq!(sql(&b, "SELECT id FROM tree").await[0][0], Value::I64(1));
    assert!(sql(&b, "SELECT * FROM ping").await.is_empty());
}

#[tokio::test]
async fn stale_ddl_is_not_executed() {
    let (a, b) = (db().await, db().await);
    let p = Pair::new(a.clone(), b.clone()).await.unwrap();
    sql(
        &a,
        "CREATE TABLE [order](id INTEGER PRIMARY KEY, title TEXT)",
    )
    .await;
    sql(&b, "CREATE TABLE [order](id INTEGER PRIMARY KEY)").await;
    let preview = plan(&p, Mode::Structure).await;
    sql(&b, "ALTER TABLE [order] ADD COLUMN private TEXT").await;
    assert!(preview
        .apply(Commit::Batch, &Default::default(), |_| {})
        .await
        .is_err());
    assert_eq!(
        b.connection
            .table_meta("main", "order")
            .await
            .unwrap()
            .columns
            .len(),
        2
    );
}

#[tokio::test]
async fn table_transactions_roll_back_every_batch_of_the_table() {
    let (a, b) = (db().await, db().await);
    let p = Pair::new(a.clone(), b.clone()).await.unwrap();
    for end in [&a, &b] {
        sql(end, "CREATE TABLE [order](id INTEGER PRIMARY KEY, v TEXT)").await;
    }
    sql(
        &a,
        "WITH RECURSIVE n(id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM n WHERE id < 2500)
         INSERT INTO [order] SELECT id, 'x' FROM n",
    )
    .await;
    let count = |end: Endpoint| async move {
        sql(&end, "SELECT COUNT(*) FROM [order]").await[0][0].clone()
    };
    for (commit, kept, unit) in [(Commit::Table, 1, "table"), (Commit::Batch, 2001, "batch")] {
        sql(&b, "DELETE FROM [order]").await;
        let preview = plan(&p, Mode::Insert).await;
        sql(&b, "INSERT INTO [order] VALUES(2400, 'conflict')").await;
        let error = preview
            .apply(commit, &CancelToken::new(), |_| {})
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("{unit} rolled back")), "{error}");
        assert_eq!(count(b.clone()).await, Value::I64(kept));
    }
}

#[tokio::test]
async fn text_keys_stay_aligned_across_pages() {
    let (a, b) = (db().await, db().await);
    text_keys(&a, &b, "text_keys", |table| {
        format!(
            "WITH RECURSIVE n(id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM n WHERE id < 2500)
             INSERT INTO {table} SELECT
                 (CASE id % 4 WHEN 0 THEN 'a' WHEN 1 THEN 'B' WHEN 2 THEN '中' ELSE 'é' END) || id, id
             FROM n"
        )
    })
    .await;
}
