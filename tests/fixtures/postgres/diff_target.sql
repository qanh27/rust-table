-- Schema diff: the target, before. diff_source.sql is what it should become.
CREATE TYPE mood AS ENUM ('sad', 'ok');
CREATE TABLE customers (
    id serial PRIMARY KEY,
    name text NOT NULL,
    phone varchar(20),
    legacy integer,
    note text
);
CREATE TABLE orders (
    id serial PRIMARY KEY,
    customer_id integer REFERENCES customers (id),
    total numeric(10, 2) CHECK (total >= 0),
    status text DEFAULT 'new'
);
CREATE INDEX orders_status ON orders (status);
CREATE TABLE old_stuff (id integer PRIMARY KEY);
CREATE VIEW big_orders AS SELECT id, total FROM orders WHERE total > 100;
CREATE VIEW gone AS SELECT 1 AS x;
CREATE FUNCTION add(a integer, b integer) RETURNS integer LANGUAGE sql AS 'SELECT a + b';
INSERT INTO customers (name, phone) VALUES ('Ann', '555');
INSERT INTO orders (customer_id, total) VALUES (1, 250);
