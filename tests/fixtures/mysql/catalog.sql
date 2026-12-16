-- Catalog shapes keys.sql and types.sql don't have: foreign keys (composite,
-- actions, cross-database is not used), named and unnamed unique keys,
-- checks, prefix/DESC/fulltext indexes, comments, a JSON column, routines and
-- a trigger. Loads on MySQL 8.0, 8.4 and MariaDB 11.4.
CREATE TABLE parent (
  id INT PRIMARY KEY,
  code VARCHAR(20) NOT NULL UNIQUE COMMENT 'Business key',
  region VARCHAR(20) NOT NULL,
  CONSTRAINT parent_region_code UNIQUE (region, code)
) COMMENT = 'Parents; one per code';
CREATE TABLE child (
  id INT AUTO_INCREMENT PRIMARY KEY,
  parent_id INT,
  parent_code VARCHAR(20),
  region VARCHAR(20), code VARCHAR(20),
  email VARCHAR(255),
  body TEXT,
  doc JSON,
  state ENUM('new', 'done') NOT NULL DEFAULT 'new',
  created_at DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3),
  qty INT NOT NULL DEFAULT 0 CHECK (qty >= 0),
  CONSTRAINT child_parent FOREIGN KEY (parent_id) REFERENCES parent (id) ON DELETE CASCADE,
  CONSTRAINT child_parent_code FOREIGN KEY (parent_code) REFERENCES parent (code) ON UPDATE SET NULL,
  FOREIGN KEY (region, code) REFERENCES parent (region, code),
  CONSTRAINT child_email_shape CHECK (email LIKE '%@%'),
  INDEX child_email_prefix (email(10), parent_id DESC),
  FULLTEXT INDEX child_body (body)
);
CREATE VIEW child_parent AS SELECT c.id, p.code FROM child c JOIN parent p ON p.id = c.parent_id;
CREATE FUNCTION add_one(a INT) RETURNS INT DETERMINISTIC RETURN a + 1;
CREATE PROCEDURE reset_qty() UPDATE child SET qty = 0;
CREATE TRIGGER child_qty BEFORE INSERT ON child FOR EACH ROW SET NEW.qty = GREATEST(NEW.qty, 0);
INSERT INTO parent VALUES (1, 'c1', 'r1'), (2, 'c2', 'r2');
ANALYZE TABLE parent;
