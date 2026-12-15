//! Spike D1 (M0-16): what tokio-postgres can do for rust-table.
//! Run: RT_TEST_PG17=postgres://rt:rt@127.0.0.1:54317/postgres cargo run -p rt-driver --example spike_pg --release
//!
//! Checks, each printed with a number or a yes/no:
//! 1. stream 1M rows: time to first row and total, through simple_query_raw (text)
//! 2. backpressure: when the consumer stops, the server waits on ClientWrite
//! 3. text + types: prepare (describe) gives type OIDs and column origin; simple query gives text
//! 4. a 3-statement script gives 3 result sets via simple_query
//! 5. cancel pg_sleep(60) from a cancel token
//! 6. bind a text parameter with a cast into int4, numeric, timestamptz, jsonb
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use futures_util::{StreamExt, pin_mut};
use tokio_postgres::{NoTls, SimpleQueryMessage};

#[tokio::main]
async fn main() {
    let url = std::env::var("RT_TEST_PG17").expect("set RT_TEST_PG17 (see dev/test-env.sh)");
    let (client, conn) = tokio_postgres::connect(&url, NoTls).await.unwrap();
    tokio::spawn(conn);
    let (observer, conn2) = tokio_postgres::connect(&url, NoTls).await.unwrap();
    tokio::spawn(conn2);

    // 1. Stream 1M rows as text.
    let sql = "SELECT g AS id, md5(g::text) AS hash, now() AS at, g * 1.5 AS num FROM generate_series(1, 1000000) g";
    let start = Instant::now();
    let stream = client.simple_query_raw(sql).await.unwrap();
    pin_mut!(stream);
    let mut first = None;
    let mut rows = 0u64;
    let mut paused = false;
    while let Some(msg) = stream.next().await {
        if let SimpleQueryMessage::Row(_) = msg.unwrap() {
            rows += 1;
            if first.is_none() {
                first = Some(start.elapsed());
            }
            // 2. Stop consuming at 300 rows (one grid page) and look at the server.
            if rows == 300 && !paused {
                paused = true;
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let wait = observer
                    .simple_query(
                        "SELECT coalesce(wait_event, '-') FROM pg_stat_activity \
                         WHERE query LIKE 'SELECT g AS id%' AND pid <> pg_backend_pid()",
                    )
                    .await
                    .unwrap();
                let events: Vec<String> = wait
                    .iter()
                    .filter_map(|m| match m {
                        SimpleQueryMessage::Row(r) => r.get(0).map(str::to_string),
                        _ => None,
                    })
                    .collect();
                println!("2. backpressure: server wait_event while paused = {events:?}");
            }
        }
    }
    let total = start.elapsed();
    println!(
        "1. stream: first row {:.1} ms, {rows} rows in {:.2} s (incl. 1.5 s pause)",
        first.unwrap().as_secs_f64() * 1000.0,
        total.as_secs_f64()
    );

    // 3. Describe for types and origins; simple query for text.
    client
        .batch_execute(
            "DROP TABLE IF EXISTS spike_t; \
             CREATE TABLE spike_t (id int4 PRIMARY KEY, n numeric(40,20), at timestamptz, doc jsonb, f float8); \
             INSERT INTO spike_t VALUES (1, 12345678901234567890.12345678901234567890, '2026-12-06 11:30+13', '{\"big\": 123456789012345678901234567890}', 'NaN')",
        )
        .await
        .unwrap();
    let q = "SELECT id, n, at, doc, f, id + 1 AS computed FROM spike_t";
    let t = Instant::now();
    let stmt = client.prepare(q).await.unwrap();
    let describe_ms = t.elapsed().as_secs_f64() * 1000.0;
    for c in stmt.columns() {
        println!(
            "3. column {:<9} type {:<12} oid {:<5} table_oid {:?} attnum {:?}",
            c.name(),
            c.type_().name(),
            c.type_().oid(),
            c.table_oid(),
            c.column_id()
        );
    }
    println!("3. describe round trip: {describe_ms:.2} ms");
    for m in client.simple_query(q).await.unwrap() {
        if let SimpleQueryMessage::Row(r) = m {
            let vals: Vec<_> = (0..r.len())
                .map(|i| r.get(i).unwrap_or("NULL").to_string())
                .collect();
            println!("3. text values: {vals:?}");
        }
    }

    // 4. A 3-statement script: count result sets (RowDescription or CommandComplete boundaries).
    let script = "SELECT 1 AS a; UPDATE spike_t SET f = f WHERE id = 1; SELECT 'x' AS b, 2 AS c";
    let mut sets = Vec::new();
    for m in client.simple_query(script).await.unwrap() {
        match m {
            SimpleQueryMessage::RowDescription(cols) => sets.push(format!(
                "rows({})",
                cols.iter().map(|c| c.name()).collect::<Vec<_>>().join(",")
            )),
            SimpleQueryMessage::CommandComplete(n) => sets.push(format!("done({n})")),
            _ => {}
        }
    }
    println!("4. script messages: {sets:?}");
    let describe_utility = client
        .prepare("UPDATE spike_t SET f = f WHERE id = 1")
        .await
        .map(|s| s.columns().len());
    println!("4. describe of a non-SELECT: {describe_utility:?} columns");
    let describe_multi = client
        .prepare("SELECT 1; SELECT 2")
        .await
        .err()
        .map(|e| e.to_string());
    println!("4. describe of 2 statements in one string: error = {describe_multi:?}");

    // 5. Cancel pg_sleep(60).
    let token = client.cancel_token();
    let sleeper = tokio::spawn({
        let started = Instant::now();
        async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let t = Instant::now();
            token.cancel_query(NoTls).await.unwrap();
            (t.elapsed(), started)
        }
    });
    let t = Instant::now();
    let res = client.simple_query("SELECT pg_sleep(60)").await;
    let (cancel_call, _) = sleeper.await.unwrap();
    println!(
        "5. cancel: query ended {:.0} ms after start (cancel sent at 200 ms, call took {:.1} ms), error code = {:?}",
        t.elapsed().as_secs_f64() * 1000.0,
        cancel_call.as_secs_f64() * 1000.0,
        res.err()
            .and_then(|e| e.code().map(|c| c.code().to_string()))
    );

    // 6. Bind text with a cast.
    for (col, cast, text) in [
        ("id", "int4", "42"),
        ("n", "numeric", "98765432109876543210.98765432109876543210"),
        ("at", "timestamptz", "2026-12-07 09:00:00+11"),
        ("doc", "jsonb", r#"{"k": [1, 2, {"deep": true}]}"#),
    ] {
        let sql = format!(
            "UPDATE spike_t SET {col} = $1::text::{cast} WHERE id = 1 RETURNING {col}::text"
        );
        let res = client.query_one(&sql, &[&text]).await;
        match res {
            Ok(row) => {
                let back: String = row.get(0);
                println!("6. bind {cast:<11} ok, reads back {back}");
                if col == "id" {
                    client
                        .execute("UPDATE spike_t SET id = 1", &[])
                        .await
                        .unwrap();
                }
            }
            Err(e) => println!("6. bind {cast:<11} FAILED: {e}"),
        }
    }
    let direct = client
        .query_one(
            "UPDATE spike_t SET id = $1 WHERE id = 1 RETURNING id",
            &[&"1"],
        )
        .await;
    println!(
        "6. bind &str to int4 without cast: {}",
        match direct {
            Ok(_) => "ok".to_string(),
            Err(e) => format!("error: {e}"),
        }
    );
    client.batch_execute("DROP TABLE spike_t").await.unwrap();
}
