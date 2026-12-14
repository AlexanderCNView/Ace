// Created by Claude on 2026-12-14

//! 各引擎 live 测试共用的辅助函数。
#![allow(dead_code)]

use ace_core::Value;
use ace_driver::{CancelToken, QueryOptions};
use ace_sync::{Commit, Error, Mode, Note, Pair, Plan};
use std::time::Duration;

pub use ace_sync::Endpoint;

pub async fn sql(endpoint: &Endpoint, statement: &str) -> Vec<Vec<Value>> {
    endpoint
        .connection
        .execute(statement, QueryOptions::default(), CancelToken::new())
        .await
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
        .rows
}

/// live 测试用固定表名：开始前清掉上次中断留下的同名表，结束时再删除。有外键时子表排在前面。
pub async fn drop_tables(endpoints: &[&Endpoint], tables: &[&str]) {
    for endpoint in endpoints {
        for table in tables {
            let name = endpoint
                .connection
                .dialect()
                .qualified_name(Some(&endpoint.namespace), table);
            sql(endpoint, &format!("DROP TABLE IF EXISTS {name}")).await;
        }
    }
}

/// Oracle 刚建的表要过一两秒才能在只读事务里读到，期间按提示稍后重试。
pub async fn compare(pair: &Pair, scope: &[String], mode: Mode) -> Plan {
    loop {
        match pair.compare(scope, mode, &CancelToken::new(), |_| {}).await {
            Err(Error::Note(Note::TableJustChanged)) => {
                tokio::time::sleep(Duration::from_millis(500)).await
            }
            result => return result.unwrap(),
        }
    }
}

/// 2500 行按 2000 行一批写入，第 2400 行与目标冲突：整表事务全部回滚，只剩冲突行；按批提交保留第一批。
pub async fn commit_modes(
    source: &Endpoint,
    target: &Endpoint,
    table: &str,
    fill: impl Fn(&str) -> String,
) {
    let name = |end: &Endpoint| {
        end.connection
            .dialect()
            .qualified_name(Some(&end.namespace), table)
    };
    let (from, to) = (name(source), name(target));
    drop_tables(&[source, target], &[table]).await;
    for (end, name) in [(source, &from), (target, &to)] {
        sql(
            end,
            &format!("CREATE TABLE {name} (id INT PRIMARY KEY, v VARCHAR(10))"),
        )
        .await;
    }
    sql(source, &fill(&from)).await;
    let pair = Pair::new(source.clone(), target.clone()).await.unwrap();
    let scope = [table.to_owned()];
    for (commit, kept, unit) in [
        (Commit::Table, "1", "table"),
        (Commit::Batch, "2001", "batch"),
    ] {
        sql(target, &format!("DELETE FROM {to}")).await;
        let preview = compare(&pair, &scope, Mode::Insert).await;
        sql(
            target,
            &format!("INSERT INTO {to} VALUES (2400, 'conflict')"),
        )
        .await;
        let error = preview
            .apply(commit, &CancelToken::new(), |_| {})
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("{unit} rolled back")), "{error}");
        let count = sql(target, &format!("SELECT COUNT(*) FROM {to}")).await;
        assert_eq!(count[0][0].to_string(), kept, "{commit:?}");
    }
    drop_tables(&[source, target], &[table]).await;
}

pub async fn apply(plan: Plan) {
    plan.apply(Commit::Batch, &CancelToken::new(), |_| {})
        .await
        .unwrap()
}

/// insert / update / keep
pub fn changes(plan: &Plan, table: &str) -> [u64; 3] {
    let table = plan
        .tables()
        .iter()
        .find(|candidate| candidate.name == table)
        .unwrap();
    assert_eq!(table.blocked, None, "{table:?}");
    let counts = table.counts.as_ref().unwrap();
    [counts.insert, counts.update, counts.keep]
}

/// 文本主键跨多页比对：大小写与多字节字符混排时，两端扫描顺序必须一致，否则会把同一行误判为新增或更新。
/// `fill` 写入 2500 行 (k, v)，k = 前缀 || v，前缀按 v % 4 取 'a'、'B'、'中'、'é'。
pub async fn text_keys(
    source: &Endpoint,
    target: &Endpoint,
    table: &str,
    fill: impl Fn(&str) -> String,
) {
    let name = |end: &Endpoint| {
        end.connection
            .dialect()
            .qualified_name(Some(&end.namespace), table)
    };
    let (from, to) = (name(source), name(target));
    drop_tables(&[source, target], &[table]).await;
    for (end, name) in [(source, &from), (target, &to)] {
        sql(
            end,
            &format!("CREATE TABLE {name} (k VARCHAR(20) NOT NULL PRIMARY KEY, v INT)"),
        )
        .await;
    }
    sql(source, &fill(&from)).await;
    let pair = Pair::new(source.clone(), target.clone()).await.unwrap();
    let scope = [table.to_owned()];
    // insert / update / equal
    let counts = |plan: &Plan| {
        let counts = plan.tables()[0].counts.as_ref().unwrap();
        [counts.insert, counts.update, counts.equal]
    };
    apply(compare(&pair, &scope, Mode::Insert).await).await;
    assert_eq!(
        counts(&compare(&pair, &scope, Mode::Merge).await),
        [0, 0, 2500]
    );

    sql(source, &format!("UPDATE {from} SET v = -1 WHERE v = 7")).await;
    sql(target, &format!("DELETE FROM {to} WHERE v = 9")).await;
    let plan = compare(&pair, &scope, Mode::Merge).await;
    assert_eq!(counts(&plan), [1, 1, 2498]);
    apply(plan).await;
    assert_eq!(
        counts(&compare(&pair, &scope, Mode::Merge).await),
        [0, 0, 2500]
    );
    drop_tables(&[source, target], &[table]).await;
}
