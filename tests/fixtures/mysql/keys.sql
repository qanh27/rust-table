-- Row-key cases. Loads on MySQL 8.0, 8.4 and MariaDB 11.4.
CREATE TABLE k_pk (id BIGINT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(40) NOT NULL DEFAULT 'x', updated_at TIMESTAMP NULL);
CREATE TABLE k_composite (a INT, b VARCHAR(10), v TEXT, PRIMARY KEY (a, b));
CREATE TABLE k_unique_notnull (code VARCHAR(10) NOT NULL UNIQUE, v TEXT);
CREATE TABLE k_unique_nullable (code VARCHAR(10) UNIQUE, v TEXT);
CREATE TABLE k_none (v TEXT, n INT);
CREATE TABLE k_generated (id INT PRIMARY KEY, price DECIMAL(10,2), qty INT, total DECIMAL(12,2) AS (price * qty) STORED);
CREATE VIEW v_pk AS SELECT id, name FROM k_pk;
CREATE TABLE `Mixed Case` (`select` INT PRIMARY KEY, `quo``te` TEXT, `naïve ünïcode` TEXT, `with space` TEXT) DEFAULT CHARSET = utf8mb4;
CREATE TRIGGER k_pk_touch BEFORE UPDATE ON k_pk FOR EACH ROW SET NEW.updated_at = NOW();
INSERT INTO k_pk (name) VALUES ('a'), ('b');
INSERT INTO k_composite VALUES (1, 'x', 'one'), (1, 'y', 'two');
INSERT INTO k_unique_notnull VALUES ('A', '1'), ('B', '2');
INSERT INTO k_unique_nullable VALUES (NULL, 'n'), ('A', 'a');
INSERT INTO k_none VALUES ('dup', 1), ('dup', 1);
INSERT INTO k_generated (id, price, qty) VALUES (1, 2.5, 4);
INSERT INTO `Mixed Case` VALUES (1, 'q', 'é', 's');
