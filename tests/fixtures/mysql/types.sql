-- Every MySQL/MariaDB type we display, with edge values. Loads on MySQL 8.0, 8.4 and MariaDB 11.4.
SET SESSION sql_mode = '';
CREATE TABLE types_my (
  id INT PRIMARY KEY, label VARCHAR(40) NOT NULL,
  c_tinyint TINYINT, c_utinyint TINYINT UNSIGNED, c_smallint SMALLINT, c_mediumint MEDIUMINT,
  c_int INT, c_bigint BIGINT, c_ubigint BIGINT UNSIGNED,
  c_decimal DECIMAL(65,30), c_float FLOAT, c_double DOUBLE,
  c_bit BIT(8), c_bool BOOLEAN,
  c_char CHAR(5), c_varchar VARCHAR(255), c_text LONGTEXT, c_binary VARBINARY(16), c_blob LONGBLOB,
  c_enum ENUM('sad','ok','happy'), c_set SET('a','b','c'),
  c_date DATE, c_time TIME(6), c_datetime DATETIME(6), c_timestamp TIMESTAMP NULL, c_year YEAR,
  c_json JSON
) DEFAULT CHARSET = utf8mb4;
INSERT INTO types_my (id, label) VALUES (1, 'all null');
INSERT INTO types_my VALUES
 (2, 'typical', 1, 200, 2, 3, 4, 5, 6, 12.5, 1.5, 2.25, b'10101010', TRUE, 'abc', 'v', 'hello', X'00FF', X'DEADBEEF',
  'ok', 'a,c', '2026-12-06', '11:30:00', '2026-12-06 11:30:00', '2026-12-06 11:30:00', 2026, '{"a": 1}'),
 (3, 'extremes', -128, 255, -32768, -8388608, -2147483648, -9223372036854775808, 18446744073709551615,
  12345678901234567890123456789012345.123456789012345678901234567890, -3.40282e38, 1.7976931348623157e308,
  b'0', FALSE, '', '', 'emoji 😀 rtl שלום tab	here', X'', X'',
  'happy', '', '1000-01-01', '-838:59:59', '9999-12-31 23:59:59.999999', '1970-01-01 00:00:01', 1901,
  '{"big": 123456789012345678901234567890, "deep": {"a": {"b": [1, [2, [3]]]}}}'),
 (4, 'zero dates', 0, 0, 0, 0, 0, 0, 0, -0.0, -0, 0, b'1', NULL, ' ', ' padded ', 'line1\nline2', NULL, NULL,
  'sad', 'a,b,c', '0000-00-00', '838:59:59', '0000-00-00 00:00:00', NULL, 0, 'null');

-- Exact estimates for the catalog snapshot: InnoDB guesses otherwise.
ANALYZE TABLE types_my;
