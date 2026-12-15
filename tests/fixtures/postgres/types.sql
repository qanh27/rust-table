-- Every Postgres type we display, with edge values (docs/planning/07-testing.md).
-- One row per case; `label` says what the row exercises.
CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
CREATE TABLE types_pg (
  id          int PRIMARY KEY,
  label       text NOT NULL,
  c_smallint  smallint, c_int int, c_bigint bigint,
  c_numeric   numeric(40,20), c_real real, c_double double precision,
  c_money     money,
  c_text      text, c_varchar varchar(20), c_char char(5),
  c_bytea     bytea, c_bool boolean,
  c_date      date, c_time time, c_timetz timetz, c_ts timestamp, c_tstz timestamptz, c_interval interval,
  c_uuid      uuid, c_json json, c_jsonb jsonb,
  c_int_arr   int[], c_text_2d text[][],
  c_enum      mood, c_int4range int4range, c_tstzrange tstzrange,
  c_inet      inet, c_cidr cidr, c_macaddr macaddr,
  c_point     point, c_bit bit(4), c_varbit varbit(8), c_xml xml, c_oid oid
);
INSERT INTO types_pg (id, label) VALUES (1, 'all null');
INSERT INTO types_pg VALUES
 (2, 'typical', 1, 2, 3, 12.5, 1.5, 2.25, '12.34', 'hello', 'v', 'abc', '\x00ff', true,
  '2026-12-06', '11:30:00', '11:30:00+13', '2026-12-06 11:30:00', '2026-12-06 11:30:00+13', '1 day 02:03:04',
  'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '{"a":1}', '{"a":1}', '{1,2,3}', '{{a,b},{c,d}}',
  'ok', '[1,10)', '[2026-01-01 00:00+00,2026-02-01 00:00+00)', '192.168.0.1/24', '10.0.0.0/8', '08:00:2b:01:02:03',
  '(1.5,2.5)', B'1010', B'101', '<a>1</a>', 42),
 (3, 'extremes', -32768, -2147483648, -9223372036854775808,
  12345678901234567890.12345678901234567890, 'NaN', '-Infinity', '-92233720368547758.08',
  E'emoji \U0001F600 rtl שלום tab\there', '', 'x', '\x', false,
  '4713-01-01 BC', '24:00:00', '00:00:00-1559', '0001-01-01 00:00:00', 'infinity', '-178000000 years',
  '00000000-0000-0000-0000-000000000000', '{"big": 123456789012345678901234567890, "dup": 1, "dup": 2}',
  '{"deep": {"a": {"b": {"c": [1, [2, [3]]]}}}}', '{1,NULL,3}', '{}',
  'happy', 'empty', '(,)', '::1', '2001:db8::/32', 'ff:ff:ff:ff:ff:ff',
  '(-0,1e300)', B'0000', B'', '<x/>', 0),
 (4, 'floats', 0, 0, 0, -0.0, '-0', 'Infinity', '0', 'line1
line2', ' padded ', ' ', '\xdeadbeef', NULL,
  '294276-12-31', '00:00:00.000001', NULL, '2026-03-08 02:30:00', '2026-04-05 02:30:00+10', '0',
  NULL, '[]', 'null', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
CREATE TABLE wide_pg AS SELECT g AS id, md5(g::text) AS a, g * 1.5 AS b FROM generate_series(1, 1000) g;
