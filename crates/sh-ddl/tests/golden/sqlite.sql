-- SQLite golden fixture (sqlite3 .dump style, the 12-step table rebuild).
PRAGMA foreign_keys=OFF;
BEGIN TRANSACTION;
CREATE TABLE authors (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, bio);
CREATE TABLE books (
  id INTEGER PRIMARY KEY,
  author_id INTEGER REFERENCES authors(id) ON DELETE SET NULL,
  title TEXT NOT NULL UNIQUE,
  "Year" INTEGER CHECK ("Year" > 0)
);
CREATE INDEX books_author ON books(author_id);
CREATE TRIGGER books_ai AFTER INSERT ON books BEGIN
  UPDATE authors SET name = name WHERE id = NEW.author_id;
END;
CREATE TABLE new_authors (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, email TEXT);
INSERT INTO new_authors (id, name) SELECT id, name FROM authors;
DROP TABLE authors;
ALTER TABLE new_authors RENAME TO authors;
ALTER TABLE books ADD COLUMN isbn TEXT;
CREATE VIEW book_titles AS SELECT b.title, a.name AS author FROM books b JOIN authors a ON a.id = b.author_id;
COMMIT;
