-- Catalog shapes keys.sql and types.sql don't have: foreign keys (named
-- parent columns, implicit parent key, composite, actions), unique constraints,
-- partial and expression indexes, a virtual-table-free WITHOUT ROWID parent.
CREATE TABLE parent (id INTEGER PRIMARY KEY, code TEXT NOT NULL, region TEXT NOT NULL, UNIQUE (code), UNIQUE (region, code));
CREATE TABLE child (
  id INTEGER PRIMARY KEY,
  parent_id INTEGER REFERENCES parent ON DELETE CASCADE,
  parent_code TEXT,
  region TEXT, code TEXT,
  email TEXT,
  deleted_at TEXT,
  qty INTEGER NOT NULL DEFAULT 0 CHECK (qty >= 0),
  FOREIGN KEY (parent_code) REFERENCES parent (code) ON UPDATE SET NULL,
  FOREIGN KEY (region, code) REFERENCES parent (region, code)
);
CREATE UNIQUE INDEX child_email_live ON child (email) WHERE deleted_at IS NULL;
CREATE INDEX "child lower(email)" ON child (lower(email), "parent_id" DESC);
CREATE TABLE "with ""quotes"" [and] brackets" ("a,b" TEXT PRIMARY KEY, "(x)" INTEGER UNIQUE) WITHOUT ROWID;
CREATE VIEW child_parent AS SELECT c.id, p.code FROM child c JOIN parent p ON p.id = c.parent_id;
CREATE TRIGGER child_qty BEFORE INSERT ON child BEGIN SELECT 1; END;
