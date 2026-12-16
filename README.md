# rust-table

A fast, native database client for macOS, written in Rust with [GPUI](https://www.gpui.rs).
It works with PostgreSQL, MySQL, MariaDB, SQLite and DuckDB.

![Browsing a table with filters and a sort](assets/screenshots/browse-light.png)

| Dark theme | Reviewing an edit before it runs |
|---|---|
| ![The same view in the dark theme](assets/screenshots/browse-dark.png) | ![The review sheet: the exact UPDATE, guarded by the loaded values](assets/screenshots/review-revision.png) |

![The SQL editor after Run all: a result tab per query, with row counts and timings](assets/screenshots/sql-editor.png)

## What it does

- **Connections**: save connections, or paste a URL (`postgres://…`, `mysql://…`, `sqlite:///path`, `duckdb:///path`).
  TLS and SSH tunnels are supported. Passwords are kept in the macOS Keychain. Each connection
  carries an environment tag (local, dev, production…) that is shown on every window.
- **Browse tables**: tables open in pages of 300 rows, sorted by their key. You can page, count
  the rows, sort by one or more columns, and filter with the filter bar, a raw SQL condition or
  a cell's right-click menu ("Filter rows where city = Sydney"). There is a row detail panel
  and a Structure tab with columns, indexes, keys, constraints, triggers and DDL.
- **Edit safely**: edits are staged, then issued as one revision, inside one transaction. Before
  anything runs you see the exact SQL. Each statement must change exactly one row. With "only
  if unchanged" on, a row that changed since you loaded it is refused and nothing is saved.
- **SQL editor**: syntax highlighting and completion. Run the current statement or all of
  them, with one result tab per statement. You can cancel a running query. Large results stop
  at 10,000 rows, with Load more / Load all.
- **Import and export**: export to CSV, JSON or SQL INSERTs, of a whole table or of the
  filtered view. Import CSV with a column mapping and a preview.
- **Resizable panes**: drag any pane edge; double-click it to reset.

On a 10-million-row table, the first page opens in about 6–30 ms with the server on the same machine. Streaming a
1-million-row result takes about 160–210 ms, depending on the engine.

## Install

1. Build the disk image (see [Build](#build)), open `rust-table-<version>.dmg` and drag
   **rust-table** to **Applications**. It runs on macOS 13 or later, on Apple Silicon or Intel.
2. Builds are ad-hoc signed, not notarized, so macOS blocks the first launch. To allow it,
   either:
   - open **System Settings › Privacy & Security** and click **Open Anyway**; or
   - run `xattr -dr com.apple.quarantine /Applications/rust-table.app`.
3. When macOS asks whether rust-table may use a saved password, click **Always Allow**.

The log is at `~/Library/Logs/rust-table/rust-table.log`. About rust-table shows its location.
Please attach it to bug reports. The log never contains values, passwords or full connection
URLs.

## Build

You need macOS with the Xcode command line tools, and `rustup`. The Rust version is pinned in
`rust-toolchain.toml`.

```sh
cargo run -p rt-app            # run the app
make app-native                # target/app/rust-table.app for this Mac's architecture
make app                       # universal (Apple Silicon + Intel), ad-hoc signed
make dmg                       # target/app/rust-table-<version>.dmg and its .sha256
```

`make app` and `make dmg` need `cargo install cargo-about`, which writes the licence notices
bundled with the app.

## Test

```sh
cargo test --workspace         # unit tests; database tests skip without a test server
```

To run the integration tests against real servers, start the test containers. They are
PostgreSQL 14 and 17, MySQL 8.0 and 8.4, MariaDB 11.4, and two SSH hosts. Then load the test
environment:

```sh
docker compose -f dev/compose.yml up -d
dev/tls-up.sh                  # TLS servers for the TLS tests
source dev/test-env.sh         # sets the RT_TEST_* connection URLs
cargo test --workspace
```

Without `source dev/test-env.sh`, every server test prints "skipping" and the run still passes.
Check that the output has no "skipping" lines.

Performance checks run in release mode. They compare against `dev/perf-baseline.tsv` and fail
when a number is more than 20% worse:

```sh
source dev/test-env.sh
cargo run -p rt-service --example perf --release
```

Before merging, all of these must pass:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
scripts/check-layers.sh
```

## Layout

Crate dependencies point one way only. `scripts/check-layers.sh` enforces it.

```
rt-core  ←  rt-sql  ←  rt-driver  ←  rt-service  ←  rt-app
```

| Crate | Role |
|---|---|
| `rt-core` | Shared types: values, schemas, configs, errors. |
| `rt-sql` | Builds every SQL statement and does all quoting, per dialect. |
| `rt-driver` | Database drivers, TLS and SSH tunnels. |
| `rt-service` | Sessions, jobs, safety checks on writes, import and export. |
| `rt-app` | The GPUI app. This is the only crate that uses GPUI. |
| `rt-testutil` | Test databases and fixtures. |

## Licence

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. The
bundled fonts (Sofia Sans Semi Condensed, Red Hat Mono) are under the SIL Open Font License;
see `crates/rt-app/assets/fonts/`.
