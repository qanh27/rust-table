//! Spike D2 (M0-21), SQLite through rusqlite on a dedicated thread.
//! Run: cargo run -p rt-driver --example spike_sqlite --release
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

use rusqlite::types::ValueRef;

const MILLION: &str = "WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < 1000000) \
                       SELECT n AS id, hex(randomblob(8)) AS hash, datetime('now') AS at, n * 1.5 AS num FROM s";

fn text(v: ValueRef<'_>) -> String {
    match v {
        ValueRef::Null => "NULL".into(),
        ValueRef::Integer(i) => i.to_string(),
        // Shortest text that round-trips (ADR-006): Rust's Display for f64.
        ValueRef::Real(f) => f.to_string(),
        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
        ValueRef::Blob(b) => format!("<{} bytes>", b.len()),
    }
}

fn main() {
    let path = std::env::temp_dir().join("rt_spike.sqlite");
    let _ = std::fs::remove_file(&path);

    // 1+2. Stream 1M rows from a session thread through a bounded channel (capacity 1000).
    let (tx, rx) = sync_channel::<Vec<String>>(1000);
    let (handle_tx, handle_rx) = sync_channel(1);
    let p = path.clone();
    let sent = Arc::new(AtomicU64::new(0));
    let sent_w = sent.clone();
    let start = Instant::now();
    let worker = std::thread::spawn(move || {
        let conn = rusqlite::Connection::open(&p).unwrap();
        handle_tx.send(conn.get_interrupt_handle()).unwrap();
        let mut stmt = conn.prepare(MILLION).unwrap();
        let n = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        let mut produced = 0u64;
        while let Some(row) = rows.next().unwrap() {
            let vals = (0..n).map(|i| text(row.get_ref(i).unwrap())).collect();
            if tx.send(vals).is_err() {
                break; // consumer gone: stop reading
            }
            produced += 1;
            sent_w.store(produced, Ordering::Relaxed);
        }
        produced
    });
    let _interrupt = handle_rx.recv().unwrap();
    let mut first = None;
    let mut rows = 0u64;
    while let Ok(_row) = rx.recv() {
        rows += 1;
        if first.is_none() {
            first = Some(start.elapsed());
        }
        if rows == 300 {
            std::thread::sleep(Duration::from_millis(1000));
            // The producer can be at most 300 + channel capacity ahead.
            println!(
                "2. backpressure: after a 1 s pause the producer has sent {} rows (300 read + capacity 1000)",
                sent.load(Ordering::Relaxed)
            );
        }
    }
    println!(
        "1. stream: first row {:.1} ms, {} rows in {:.2} s (incl. 1 s pause), producer sent {}",
        first.unwrap().as_secs_f64() * 1000.0,
        rows,
        start.elapsed().as_secs_f64(),
        worker.join().unwrap()
    );

    let conn = rusqlite::Connection::open(&path).unwrap();
    // 3. Declared types and origin (needs the `column_metadata` feature).
    conn.execute_batch(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, n NUMERIC, at DATETIME, doc JSON, f REAL, b BLOB, x); \
         INSERT INTO t VALUES (1, 12345678901234567890, '2026-12-06 11:30:00', '{\"big\": 123456789012345678901234567890}', 0.1, X'00FF', 'any');",
    )
    .unwrap();
    let mut stmt = conn
        .prepare("SELECT id, n, at, doc, f, b, x, id + 1 AS computed FROM t AS alias")
        .unwrap();
    let decls: Vec<Option<String>> = stmt
        .columns()
        .map(|c| c.decl_type().map(str::to_string))
        .collect();
    for (c, decl) in stmt.columns_with_metadata().zip(decls) {
        println!(
            "3. column {:<9} decl {:?} table {:?} origin {:?} db {:?}",
            c.name(),
            decl,
            c.table_name(),
            c.origin_name(),
            c.database_name()
        );
    }
    let vals: Vec<String> = stmt
        .query_row([], |r| {
            Ok((0..8).map(|i| text(r.get_ref(i).unwrap())).collect())
        })
        .unwrap();
    println!("3. values: {vals:?}");
    drop(stmt);

    // 4. Multi-statement: rusqlite prepares one statement at a time; the tail is ours to split.
    let script = "SELECT 1 AS a; UPDATE t SET f = f WHERE id = 1; SELECT 'x' AS b, 2 AS c";
    let mut sets = Vec::new();
    for sql in script.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let mut st = conn.prepare(sql).unwrap();
        if st.column_count() == 0 {
            sets.push(format!("changes {}", st.execute([]).unwrap()));
        } else {
            let n = st.query_map([], |_| Ok(())).unwrap().count();
            sets.push(format!("rows {n}"));
        }
    }
    println!("4. per-statement results (split by us, rt-sql::split in the real code): {sets:?}");
    let multi = conn
        .prepare("SELECT 1; SELECT 2")
        .map(|_| "prepared first only")
        .map_err(|e| e.to_string());
    println!("4. prepare of two statements: {multi:?}");

    // 5. Interrupt a long query from another thread.
    let handle = conn.get_interrupt_handle();
    let killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        handle.interrupt();
    });
    let t = Instant::now();
    let res: rusqlite::Result<i64> = conn.query_row(
        "WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s) SELECT count(*) FROM s",
        [],
        |r| r.get(0),
    );
    killer.join().unwrap();
    println!(
        "5. interrupt: ended {:.0} ms after start (sent at 200 ms), {:?}",
        t.elapsed().as_secs_f64() * 1000.0,
        res.err().map(|e| e.to_string())
    );

    // 6. Bind text into typed columns: SQLite applies column affinity.
    conn.execute(
        "UPDATE t SET n = ?1, f = ?2 WHERE id = 1",
        ["98765432109876543210", "0.30000000000000004"],
    )
    .unwrap();
    let back: (String, String, String, String) = conn
        .query_row(
            "SELECT typeof(n), CAST(n AS TEXT), typeof(f), CAST(f AS TEXT) FROM t",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    println!(
        "6. bind text: n -> {} {}, f -> {} {}",
        back.0, back.1, back.2, back.3
    );
    println!(
        "6. changes() after same-value UPDATE: {}",
        conn.execute("UPDATE t SET x = x WHERE id = 1", []).unwrap()
    );
    println!(
        "7. autocommit (transaction status) = {}",
        conn.is_autocommit()
    );
    conn.execute_batch("BEGIN").unwrap();
    println!("7. after BEGIN autocommit = {}", conn.is_autocommit());
    let _ = std::fs::remove_file(&path);
}
