-- migrate:up
PRAGMA foreign_keys = ON;

CREATE TABLE editions (
    book_id INTEGER NOT NULL REFERENCES books (id),
    edition_no INTEGER NOT NULL,
    published_on TEXT,
    PRIMARY KEY (book_id, edition_no)
);

CREATE TABLE loans (
    id INTEGER PRIMARY KEY,
    book_id INTEGER NOT NULL,
    edition_no INTEGER NOT NULL,
    borrower TEXT NOT NULL,
    returned_at TEXT,
    FOREIGN KEY (book_id, edition_no) REFERENCES editions (book_id, edition_no) ON DELETE RESTRICT
);

-- Only open loans are looked up by borrower.
CREATE INDEX loans_open_idx ON loans (borrower) WHERE returned_at IS NULL;

-- migrate:down
DROP TABLE loans;
DROP TABLE editions;
