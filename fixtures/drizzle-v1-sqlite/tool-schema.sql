-- Tool-parity dump (KTD13), recorded 2026-12-09. See fixtures/tool-parity/README.md.
-- Tool: drizzle-kit 1.0.0-beta.22 with drizzle-orm 1.0.0-beta.22 and better-sqlite3 (npm in image node:22), `drizzle-kit migrate` with out = ./drizzle into a fresh SQLite file
-- Database: SQLite 3.54.1 (bundled with better-sqlite3)
-- Dump: every non-null sqlite_master.sql in rowid order, each followed by ';' (what the sqlite3 shell's .schema prints)

CREATE TABLE "__drizzle_migrations" (
				id INTEGER PRIMARY KEY,
				hash text NOT NULL,
				created_at numeric,
				name text,
				applied_at TEXT
			);
CREATE TABLE `users` (
	`id` integer PRIMARY KEY AUTOINCREMENT,
	`email` text NOT NULL,
	`created_at` integer NOT NULL
, `display_name` text);
CREATE TABLE sqlite_sequence(name,seq);
CREATE UNIQUE INDEX `users_email_key` ON `users` (`email`);
CREATE TABLE `posts` (
	`id` integer PRIMARY KEY AUTOINCREMENT,
	`author_id` integer NOT NULL,
	`title` text NOT NULL,
	`body` text,
	CONSTRAINT `fk_posts_author_id_users_id_fk` FOREIGN KEY (`author_id`) REFERENCES `users`(`id`) ON DELETE CASCADE
);
CREATE INDEX `posts_author_idx` ON `posts` (`author_id`);
