-- Schema diff: the source, what diff_target.sql should become.
CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, phone TEXT, email TEXT UNIQUE);
CREATE TABLE orders (
    id INTEGER PRIMARY KEY,
    customer_id INTEGER NOT NULL REFERENCES customers (id) ON DELETE CASCADE,
    total REAL CHECK (total >= 0 AND total < 1000000)
);
CREATE INDEX orders_total ON orders (total);
CREATE INDEX orders_customer ON orders (customer_id) WHERE customer_id > 0;
CREATE TABLE items (id INTEGER PRIMARY KEY, order_id INTEGER REFERENCES orders (id), sku TEXT NOT NULL);
CREATE VIEW big_orders AS SELECT id, total FROM orders WHERE total > 100;
CREATE TRIGGER orders_check BEFORE INSERT ON orders BEGIN SELECT 1; END;
CREATE TRIGGER items_sku AFTER INSERT ON items BEGIN SELECT 2; END;
