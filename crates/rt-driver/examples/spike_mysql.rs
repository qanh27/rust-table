//! Spike D2 (M0-21), MySQL and MariaDB through mysql_async.
//! Run: source dev/test-env.sh && cargo run -p rt-driver --example spike_mysql --release
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Row, Value};

const MILLION: &str = "WITH RECURSIVE s AS (SELECT 0 AS n UNION ALL SELECT n + 1 FROM s WHERE n < 999) \
     SELECT a.n * 1000 + b.n AS id, md5(a.n * 1000 + b.n) AS hash, now() AS at, (a.n * 1000 + b.n) * 1.5 AS num \
     FROM s a CROSS JOIN s b";

fn text(v: &Value) -> String {
    match v {
        Value::NULL => "NULL".into(),
        Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        other => format!("non-text {other:?}"),
    }
}

async fn run(label: &str, url: &str) {
    println!("== {label}");
    let mut conn = Conn::from_url(url).await.unwrap();
    let version: String = conn.query_first("SELECT VERSION()").await.unwrap().unwrap();
    println!(
        "flavour: VERSION() = {version:?}, server_version() = {:?}, MariaDB = {}",
        conn.server_version(),
        version.contains("MariaDB")
    );
    conn.query_drop("CREATE DATABASE IF NOT EXISTS spike; USE spike")
        .await
        .unwrap();
    let mut observer = Conn::from_url(url).await.unwrap();

    // 1+2. Stream 1M rows (text protocol), pause at 300 and look at the server.
    let start = Instant::now();
    let mut result = conn.query_iter(MILLION).await.unwrap();
    let mut rows = 0u64;
    let mut first = None;
    while let Some(_row) = result.next().await.unwrap() {
        rows += 1;
        if first.is_none() {
            first = Some(start.elapsed());
        }
        if rows == 300 {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let state: Vec<(String, Option<String>)> = observer
                .query("SELECT COMMAND, STATE FROM information_schema.PROCESSLIST WHERE INFO LIKE 'WITH RECURSIVE s%'")
                .await
                .unwrap();
            println!("2. backpressure: server (command, state) while paused = {state:?}");
        }
    }
    drop(result);
    println!(
        "1. stream: first row {:.1} ms, {rows} rows in {:.2} s (incl. 1.5 s pause)",
        first.unwrap().as_secs_f64() * 1000.0,
        start.elapsed().as_secs_f64()
    );

    // Cost of dropping a half-read result: read 300 rows, then drop.
    let mut result = conn.query_iter(MILLION).await.unwrap();
    for _ in 0..300 {
        result.next().await.unwrap();
    }
    let t = Instant::now();
    result.drop_result().await.unwrap();
    println!(
        "1b. drop after 300 of 1M rows (driver drains the rest): {:.0} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );

    // 3. Types and origin.
    conn.query_drop(
        "DROP TABLE IF EXISTS spike_t; \
         CREATE TABLE spike_t (id INT PRIMARY KEY, d DECIMAL(65,30), at DATETIME(6), doc JSON, f DOUBLE, b VARBINARY(4)); \
         INSERT INTO spike_t VALUES (1, 12345678901234567890123456789012345.123456789012345678901234567890, '2026-12-06 11:30:00.5', '{\"big\": 123456789012345678901234567890}', 1e308, X'00FF')",
    )
    .await
    .unwrap();
    let mut result = conn
        .query_iter("SELECT id, d, at, doc, f, b, id + 1 AS computed FROM spike_t t")
        .await
        .unwrap();
    for c in result.columns_ref() {
        println!(
            "3. column {:<9} type {:?} org_table {:?} org_name {:?} table alias {:?} schema {:?}",
            c.name_str(),
            c.column_type(),
            c.org_table_str(),
            c.org_name_str(),
            c.table_str(),
            c.schema_str()
        );
    }
    let row: Row = result.next().await.unwrap().unwrap();
    let vals: Vec<String> = (0..row.len())
        .map(|i| text(row.as_ref(i).unwrap()))
        .collect();
    println!("3. text values: {vals:?}");
    drop(result);

    // 4. 3-statement script, 3 result sets.
    let mut result = conn
        .query_iter("SELECT 1 AS a; UPDATE spike_t SET f = f WHERE id = 1; SELECT 'x' AS b, 2 AS c")
        .await
        .unwrap();
    let mut sets = Vec::new();
    loop {
        let cols: Vec<String> = result
            .columns_ref()
            .iter()
            .map(|c| c.name_str().into_owned())
            .collect();
        let n = result.collect::<Row>().await.unwrap().len();
        sets.push(format!(
            "cols {cols:?} rows {n} affected {}",
            result.affected_rows()
        ));
        if result.is_empty() {
            break;
        }
    }
    println!("4. result sets: {sets:?}");

    // 5. Cancel SLEEP(60) with KILL QUERY from a short-lived connection.
    let id = conn.id();
    let url2 = url.to_string();
    let killer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let t = Instant::now();
        let mut k = Conn::from_url(url2.as_str()).await.unwrap();
        k.query_drop(format!("KILL QUERY {id}")).await.unwrap();
        k.disconnect().await.unwrap();
        t.elapsed()
    });
    let t = Instant::now();
    let res: mysql_async::Result<Option<i64>> = conn.query_first("SELECT SLEEP(60)").await;
    let call = killer.await.unwrap();
    println!(
        "5. cancel: ended {:.0} ms after start (kill sent at 200 ms, connect+kill took {:.1} ms), result = {:?}",
        t.elapsed().as_secs_f64() * 1000.0,
        call.as_secs_f64() * 1000.0,
        res
    );
    let alive: Option<i64> = conn.query_first("SELECT 1").await.unwrap();
    println!(
        "5. session still usable after KILL QUERY: {}",
        alive == Some(1)
    );

    // 5b. Kill a half-read stream before dropping it.
    let mut result = conn.query_iter(MILLION).await.unwrap();
    for _ in 0..300 {
        result.next().await.unwrap();
    }
    let mut k = Conn::from_url(url).await.unwrap();
    k.query_drop(format!("KILL QUERY {id}")).await.unwrap();
    let t = Instant::now();
    let dropped = result.drop_result().await;
    println!(
        "1c. KILL QUERY then drop after 300 rows: {:.0} ms, {:?}",
        t.elapsed().as_secs_f64() * 1000.0,
        dropped.err().map(|e| e.to_string())
    );
    let alive: mysql_async::Result<Option<i64>> = conn.query_first("SELECT 1").await;
    println!("1c. session usable after: {:?}", alive);

    // 6. Bind text into typed columns (prepared statement).
    for (col, value) in [
        ("id", "42"),
        ("d", "98765432109876543210.98765432109876543210"),
        ("at", "2026-12-07 09:00:00.25"),
        ("doc", r#"{"k": [1, {"deep": true}]}"#),
    ] {
        let r = conn
            .exec_drop(
                format!("UPDATE spike_t SET {col} = ? WHERE id = ?"),
                (value, "1"),
            )
            .await;
        let back: Option<String> = conn
            .query_first(format!("SELECT CAST({col} AS CHAR) FROM spike_t"))
            .await
            .unwrap();
        println!(
            "6. bind text into {col:<3}: {:?}, reads back {back:?}",
            r.map(|_| "ok")
        );
        if col == "id" {
            conn.query_drop("UPDATE spike_t SET id = 1").await.unwrap();
        }
    }
    conn.query_drop("DROP DATABASE spike").await.unwrap();
    conn.disconnect().await.unwrap();
    observer.disconnect().await.unwrap();
    k.disconnect().await.unwrap();
}

#[tokio::main]
async fn main() {
    for (label, var) in [
        ("MySQL 8.0", "RT_TEST_MYSQL80"),
        ("MySQL 8.4", "RT_TEST_MYSQL84"),
        ("MariaDB 11.4", "RT_TEST_MARIADB114"),
    ] {
        match std::env::var(var) {
            Ok(url) => run(label, &url).await,
            Err(_) => println!("== {label}: {var} unset, skipped"),
        }
    }
}
