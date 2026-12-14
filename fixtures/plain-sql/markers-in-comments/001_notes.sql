-- Ported from the old MySQL schema: was `notes` with AUTO_INCREMENT, ENGINE=InnoDB.
/* TODO: switch to JSONB and TIMESTAMPTZ once we move to PostgreSQL; PRAGMA, MergeTree */
CREATE TABLE notes (
    id INTEGER PRIMARY KEY,
    body VARCHAR(200) DEFAULT 'uses `backticks`, ::casts and $$ in text',
    "JSONB" VARCHAR(10)
);
