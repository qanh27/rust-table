-- SQLite storage classes and declared types we display, with edge values.
CREATE TABLE types_lite (
  id INTEGER PRIMARY KEY, label TEXT NOT NULL,
  c_int INTEGER, c_real REAL, c_text TEXT, c_blob BLOB, c_numeric NUMERIC,
  c_bool BOOLEAN, c_date DATE, c_datetime DATETIME, c_json JSON, c_any ANY, c_untyped
);
INSERT INTO types_lite (id, label) VALUES (1, 'all null');
INSERT INTO types_lite VALUES
 (2, 'typical', 42, 1.5, 'hello', X'00FF', 12.5, 1, '2026-12-06', '2026-12-06 11:30:00', '{"a":1}', 'x', 7),
 (3, 'extremes', -9223372036854775808, 1.7976931348623157e308, 'emoji 😀 rtl שלום', X'', 123456789012345678901234567890,
  0, '-4713-11-24', '9999-12-31 23:59:59.999', '{"big": 123456789012345678901234567890}', X'DEADBEEF', 'mixed'),
 (4, 'affinity mix', '12', '3.0', 12, 'not a blob', 'abc', 'yes', 20261206, 1733480400, 'null', 1.0, NULL),
 (5, 'floats', 0, -0.0, '', NULL, 0.1, NULL, NULL, NULL, '[]', 9e999, -9e999);
