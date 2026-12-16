-- Schema diff: the target, before. diff_source.sql is what it should become.
CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, phone TEXT, legacy INTEGER);
CREATE TABLE orders (
    id INTEGER PRIMARY KEY,
    customer_id INTEGER REFERENCES customers (id),
    total REAL CHECK (total >= 0)
);
CREATE INDEX orders_total ON orders (total);
CREATE TABLE old_stuff (id INTEGER PRIMARY KEY);
CREATE VIEW gone AS SELECT 1 AS x;
CREATE TRIGGER orders_check BEFORE INSERT ON orders BEGIN SELECT 1; END;
INSERT INTO customers (name, phone) VALUES ('Ann', '555');
INSERT INTO orders (customer_id, total) VALUES (1, 250);
