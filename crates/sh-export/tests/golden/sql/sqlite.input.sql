-- Source DDL for the SQLite SQL-export round trip.
CREATE TABLE users (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  email TEXT NOT NULL UNIQUE,
  name TEXT DEFAULT 'anon',
  created_at TEXT DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE posts (
  id INTEGER PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
  title TEXT CHECK (length(title) > 0),
  parent_id INTEGER REFERENCES posts (id)
);
CREATE INDEX posts_user ON posts (user_id);
CREATE UNIQUE INDEX posts_title ON posts (title) WHERE title IS NOT NULL;

-- Cyclic foreign keys: a -> b -> a (SQLite declares both inline).
CREATE TABLE a (id INTEGER PRIMARY KEY, b_id INTEGER REFERENCES b (id));
CREATE TABLE b (id INTEGER PRIMARY KEY, a_id INTEGER REFERENCES a (id));

CREATE VIEW post_titles AS SELECT id, title FROM posts;
