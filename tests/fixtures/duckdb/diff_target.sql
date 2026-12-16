-- Schema diff: the target, before. diff_source.sql is what it should become.
CREATE TABLE customers (id INTEGER PRIMARY KEY, name VARCHAR NOT NULL, phone VARCHAR, legacy INTEGER);
CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER, total DOUBLE);
CREATE INDEX orders_total ON orders (total);
CREATE TABLE old_stuff (id INTEGER PRIMARY KEY);
CREATE VIEW gone AS SELECT 1 AS x;
CREATE MACRO old_m(x) AS x + 1;
INSERT INTO customers VALUES (1, 'Ann', '555', 7);
