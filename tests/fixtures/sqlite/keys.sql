-- Row-key cases, plus SQLite specifics: rowid tables, WITHOUT ROWID.
CREATE TABLE k_pk (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL DEFAULT 'x', updated_at TEXT);
CREATE TABLE k_composite (a INTEGER, b TEXT, v TEXT, PRIMARY KEY (a, b)) WITHOUT ROWID;
CREATE TABLE k_unique_notnull (code TEXT NOT NULL UNIQUE, v TEXT);
CREATE TABLE k_unique_nullable (code TEXT UNIQUE, v TEXT);
CREATE TABLE k_none (v TEXT, n INTEGER);
CREATE TABLE k_generated (id INTEGER PRIMARY KEY, price REAL, qty INTEGER, total REAL GENERATED ALWAYS AS (price * qty) STORED);
CREATE VIEW v_pk AS SELECT id, name FROM k_pk;
CREATE TABLE "Mixed Case" ("select" INTEGER PRIMARY KEY, "quo""te" TEXT, "naïve ünïcode" TEXT, "with space" TEXT);
CREATE TRIGGER k_pk_touch AFTER UPDATE ON k_pk BEGIN UPDATE k_pk SET updated_at = datetime('now') WHERE id = NEW.id; END;
INSERT INTO k_pk (name) VALUES ('a'), ('b');
INSERT INTO k_composite VALUES (1, 'x', 'one'), (1, 'y', 'two');
INSERT INTO k_unique_notnull VALUES ('A', '1'), ('B', '2');
INSERT INTO k_unique_nullable VALUES (NULL, 'n'), ('A', 'a');
INSERT INTO k_none VALUES ('dup', 1), ('dup', 1);
INSERT INTO k_generated (id, price, qty) VALUES (1, 2.5, 4);
INSERT INTO "Mixed Case" VALUES (1, 'q', 'é', 's');
