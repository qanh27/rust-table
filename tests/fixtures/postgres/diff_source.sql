-- Schema diff: the source, what diff_target.sql should become.
CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
CREATE TYPE size AS ENUM ('s', 'm', 'l');
CREATE TABLE customers (
    id serial PRIMARY KEY,
    full_name text NOT NULL,
    phone varchar(30),
    email text UNIQUE,
    note text,
    feeling mood
);
COMMENT ON TABLE customers IS 'People who buy';
COMMENT ON COLUMN customers.email IS 'Where receipts go';
CREATE TABLE orders (
    id serial PRIMARY KEY,
    customer_id integer NOT NULL REFERENCES customers (id) ON DELETE CASCADE,
    total numeric(12, 2) CHECK (total >= 0 AND total < 1000000),
    status text DEFAULT 'open',
    placed_at timestamptz DEFAULT now()
);
CREATE INDEX orders_placed ON orders (placed_at DESC);
CREATE TABLE items (
    id serial PRIMARY KEY,
    order_id integer REFERENCES orders (id),
    sku text NOT NULL,
    size size
);
CREATE VIEW big_orders AS SELECT id, total, status FROM orders WHERE total > 100;
CREATE VIEW big_items AS SELECT i.id, i.sku FROM items i JOIN big_orders b ON b.id = i.order_id;
CREATE FUNCTION add(a integer, b integer) RETURNS integer LANGUAGE sql AS 'SELECT a + b + 0';
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
CREATE TRIGGER orders_touch BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION touch();
