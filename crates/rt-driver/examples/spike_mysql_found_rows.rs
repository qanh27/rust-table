//! Spike D2 follow-up: affected rows for an UPDATE that sets the same value.
//! MySQL counts changed rows unless the client asks for found (matched) rows.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder};

#[tokio::main]
async fn main() {
    for var in ["RT_TEST_MYSQL80", "RT_TEST_MYSQL84", "RT_TEST_MARIADB114"] {
        let Ok(url) = std::env::var(var) else {
            continue;
        };
        for found in [false, true] {
            let opts =
                OptsBuilder::from_opts(Opts::from_url(&url).unwrap()).client_found_rows(found);
            let mut c = Conn::new(opts).await.unwrap();
            c.query_drop("CREATE DATABASE IF NOT EXISTS spike_fr; USE spike_fr; DROP TABLE IF EXISTS t; CREATE TABLE t (id INT PRIMARY KEY, v INT); INSERT INTO t VALUES (1, 5)").await.unwrap();
            c.exec_drop("UPDATE t SET v = ? WHERE id = ?", ("5", "1"))
                .await
                .unwrap();
            println!(
                "{var} client_found_rows={found}: same-value UPDATE affected_rows = {}",
                c.affected_rows()
            );
            c.query_drop("DROP DATABASE spike_fr").await.unwrap();
            c.disconnect().await.unwrap();
        }
    }
}
