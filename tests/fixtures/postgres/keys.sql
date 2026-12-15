-- Row-key cases (docs/planning/04-feature-specs.md): which tables are editable.
CREATE TABLE k_pk (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text NOT NULL DEFAULT 'x', updated_at timestamptz DEFAULT now());
CREATE TABLE k_composite (a int, b text, v text, CONSTRAINT k_composite_by_ab PRIMARY KEY (a, b));
CREATE TABLE k_unique_notnull (code text NOT NULL UNIQUE, v text);
CREATE TABLE k_unique_nullable (code text UNIQUE, v text);           -- read-only: key may be NULL
CREATE TABLE k_none (v text, n int);                                 -- read-only: no key
CREATE TABLE k_generated (id int PRIMARY KEY, price numeric, qty int, total numeric GENERATED ALWAYS AS (price * qty) STORED);
CREATE VIEW v_pk AS SELECT id, name FROM k_pk;
CREATE TABLE "Mixed Case" ("select" int PRIMARY KEY, "quo""te" text, "naïve ünïcode" text, "with space" text);
CREATE SCHEMA "other schema";
CREATE TABLE "other schema"."order" (id int PRIMARY KEY, "user" text);
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.updated_at := now(); RETURN NEW; END $$;
CREATE TRIGGER k_pk_touch BEFORE UPDATE ON k_pk FOR EACH ROW EXECUTE FUNCTION touch();
INSERT INTO k_pk (name) VALUES ('a'), ('b');
INSERT INTO k_composite VALUES (1, 'x', 'one'), (1, 'y', 'two');
INSERT INTO k_unique_notnull VALUES ('A', '1'), ('B', '2');
INSERT INTO k_unique_nullable VALUES (NULL, 'n'), ('A', 'a');
INSERT INTO k_none VALUES ('dup', 1), ('dup', 1);
INSERT INTO k_generated (id, price, qty) VALUES (1, 2.5, 4);
INSERT INTO "Mixed Case" VALUES (1, 'q', 'é', 's');
INSERT INTO "other schema"."order" VALUES (1, 'u');
