-- migrate:up
CREATE TABLE books (
    id INTEGER PRIMARY KEY,
    author_id INTEGER NOT NULL REFERENCES authors (id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    isbn TEXT,
    price_cents INTEGER NOT NULL DEFAULT 0,
    price_dollars REAL GENERATED ALWAYS AS (price_cents / 100.0) VIRTUAL,
    CONSTRAINT books_price_check CHECK (price_cents >= 0),
    CONSTRAINT books_isbn_unique UNIQUE (isbn)
);

CREATE INDEX books_author_idx ON books (author_id);
CREATE INDEX books_title_lower_idx ON books (lower(title));

-- migrate:down
DROP TABLE books;
