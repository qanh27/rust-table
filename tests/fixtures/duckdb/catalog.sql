-- DuckDB's catalog shapes: keys (single, composite, unique), foreign keys
-- to a primary and a unique key, CHECK, defaults, a generated column, an
-- expression index, comments, an enum, nested types, a second schema, a
-- view and macros. (A foreign key can't cross schemas in DuckDB.)
CREATE TYPE mood AS ENUM ('sad', 'ok', 'it''s fine');
CREATE TABLE parent (
  id INTEGER PRIMARY KEY,
  code VARCHAR NOT NULL UNIQUE,
  region VARCHAR NOT NULL,
  UNIQUE (region, code)
);
CREATE TABLE child (
  id BIGINT PRIMARY KEY,
  parent_id INTEGER REFERENCES parent (id),
  parent_code VARCHAR REFERENCES parent (code),
  qty INTEGER NOT NULL DEFAULT 0 CHECK (qty >= 0),
  price DECIMAL(12,2),
  total DECIMAL(14,2) GENERATED ALWAYS AS (qty * price) VIRTUAL,
  feeling mood,
  tags VARCHAR[],
  info STRUCT(a INTEGER, b VARCHAR),
  made TIMESTAMP DEFAULT current_timestamp
);
COMMENT ON TABLE child IS 'line items';
COMMENT ON COLUMN child.qty IS 'how many';
CREATE INDEX child_parent ON child (parent_id);
CREATE INDEX "child lower(code)" ON child (lower(parent_code), qty);
CREATE TABLE pair (a INTEGER, b INTEGER, note VARCHAR, PRIMARY KEY (a, b));
CREATE TABLE "with ""quotes"" [and] brackets" ("a,b" VARCHAR PRIMARY KEY, "(x)" INTEGER UNIQUE);
CREATE TABLE no_key (v DOUBLE, f FLOAT, u UUID, b BLOB);
CREATE SCHEMA extra;
CREATE TABLE extra.topic (id INTEGER PRIMARY KEY, title VARCHAR);
CREATE TABLE extra.note (id INTEGER PRIMARY KEY, topic_id INTEGER REFERENCES extra.topic (id), body VARCHAR);
CREATE SEQUENCE extra.ids START 10;
CREATE VIEW child_parent AS SELECT c.id, p.code FROM child c JOIN parent p ON p.id = c.parent_id;
CREATE MACRO twice(x) AS x * 2;
CREATE MACRO kids(p) AS TABLE SELECT * FROM child WHERE parent_id = p;
