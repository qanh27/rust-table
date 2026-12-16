-- Schema diff: the source, what diff_target.sql should become. Changed
-- tables are made again; none is one another's foreign key points at,
-- which DuckDB can't drop.
CREATE TABLE customers (id INTEGER PRIMARY KEY, name VARCHAR NOT NULL, mobile VARCHAR, email VARCHAR DEFAULT 'none', notes VARCHAR);
COMMENT ON TABLE customers IS 'people';
COMMENT ON COLUMN customers.name IS 'full name';
CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id BIGINT NOT NULL, total DECIMAL(12,2));
CREATE INDEX orders_customer ON orders (customer_id);
CREATE TABLE items (id INTEGER PRIMARY KEY, order_id INTEGER, sku VARCHAR NOT NULL CHECK (sku <> ''));
CREATE VIEW big_orders AS SELECT id, total FROM orders WHERE total > 100;
CREATE MACRO twice(x) AS x * 2;
