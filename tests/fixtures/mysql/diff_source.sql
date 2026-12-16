-- Schema diff: the source, what diff_target.sql should become.
CREATE TABLE customers (
    id int AUTO_INCREMENT PRIMARY KEY,
    full_name varchar(100) NOT NULL,
    phone varchar(30),
    email varchar(200) COMMENT 'Where receipts go',
    note text,
    CONSTRAINT customers_email UNIQUE (email)
) COMMENT = 'People who buy';
CREATE TABLE orders (
    id int AUTO_INCREMENT PRIMARY KEY,
    customer_id int NOT NULL,
    total decimal(12, 2),
    status varchar(20) DEFAULT 'open',
    placed_at datetime DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT orders_customer FOREIGN KEY (customer_id) REFERENCES customers (id) ON DELETE CASCADE,
    CONSTRAINT orders_total CHECK (total >= 0 AND total < 1000000)
);
CREATE INDEX orders_placed ON orders (placed_at DESC);
CREATE TABLE items (
    id int AUTO_INCREMENT PRIMARY KEY,
    order_id int,
    sku varchar(40) NOT NULL,
    CONSTRAINT items_order FOREIGN KEY (order_id) REFERENCES orders (id)
);
CREATE VIEW big_orders AS SELECT id, total, status FROM orders WHERE total > 100;
CREATE VIEW big_items AS SELECT i.id, i.sku FROM items i JOIN big_orders b ON b.id = i.order_id;
CREATE FUNCTION add_one(a int) RETURNS int DETERMINISTIC RETURN a + 2;
CREATE TRIGGER items_sku BEFORE INSERT ON items FOR EACH ROW SET NEW.sku = UPPER(NEW.sku);
