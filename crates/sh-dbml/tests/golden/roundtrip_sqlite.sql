-- Round-trip source for DBML export (SQLite).
CREATE TABLE folders (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  parent_id INTEGER REFERENCES folders (id) ON DELETE CASCADE,
  name TEXT NOT NULL DEFAULT 'untitled'
);
CREATE TABLE files (
  id INTEGER PRIMARY KEY,
  folder_id INTEGER NOT NULL REFERENCES folders (id),
  name TEXT NOT NULL,
  size INTEGER CHECK (size >= 0),
  UNIQUE (folder_id, name)
);
CREATE INDEX files_name ON files (name);
CREATE TABLE file_tags (
  file_id INTEGER NOT NULL REFERENCES files (id),
  tag TEXT NOT NULL,
  PRIMARY KEY (file_id, tag)
) WITHOUT ROWID;
