-- Tool-parity dump (KTD13), recorded 2026-12-09. See fixtures/tool-parity/README.md.
-- Tool: sqlx-cli 0.8.6 (sqlite feature, cargo install in image rust:1-bookworm), `sqlx database create` then `sqlx migrate run --source migrations` into a fresh SQLite file
-- Database: SQLite file written by sqlx-cli's bundled SQLite; dumped with SQLite 3.54.1 (better-sqlite3 in image node:22)
-- Dump: every non-null sqlite_master.sql in rowid order, each followed by ';' (what the sqlite3 shell's .schema prints)

CREATE TABLE _sqlx_migrations (
    version BIGINT PRIMARY KEY,
    description TEXT NOT NULL,
    installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    success BOOLEAN NOT NULL,
    checksum BLOB NOT NULL,
    execution_time BIGINT NOT NULL
);
CREATE TABLE users (
    id INTEGER PRIMARY KEY,
    email TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    author_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    body TEXT
);
CREATE INDEX posts_author_idx ON posts (author_id);
