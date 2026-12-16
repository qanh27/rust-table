-- Schema diff: the target, before. diff_source.sql is what it should become.
CREATE TABLE customers (
    id int AUTO_INCREMENT PRIMARY KEY,
    name varchar(100) NOT NULL,
    phone varchar(20),
    legacy int,
    note text
);
CREATE TABLE orders (
    id int AUTO_INCREMENT PRIMARY KEY,
    customer_id int,
    total decimal(10, 2),
    status varchar(20) DEFAULT 'new',
    CONSTRAINT orders_customer FOREIGN KEY (customer_id) REFERENCES customers (id),
    CONSTRAINT orders_total CHECK (total >= 0)
);
CREATE INDEX orders_status ON orders (status);
CREATE TABLE old_stuff (id int PRIMARY KEY);
CREATE VIEW big_orders AS SELECT id, total FROM orders WHERE total > 100;
CREATE VIEW gone AS SELECT 1 AS x;
CREATE FUNCTION add_one(a int) RETURNS int DETERMINISTIC RETURN a + 1;
INSERT INTO customers (name, phone) VALUES ('Ann', '555');
INSERT INTO orders (customer_id, total) VALUES (1, 250);
