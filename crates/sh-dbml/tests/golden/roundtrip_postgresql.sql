-- Round-trip source for DBML export (parsed with sh-ddl, emitted, re-parsed).
CREATE SCHEMA library;
CREATE TYPE genre AS ENUM ('fiction', 'non-fiction', 'kids'' corner');
CREATE TYPE money_pair AS (amount numeric, currency char(3));

CREATE TABLE library.authors (
  id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  full_name text NOT NULL,
  "Born" date,
  bio text DEFAULT 'n/a',
  rating real DEFAULT 2.5 CHECK (rating BETWEEN 0 AND 5)
);
COMMENT ON TABLE library.authors IS 'Writers; some are prolific';
COMMENT ON COLUMN library.authors.full_name IS 'As printed on covers';

CREATE TABLE books (
  isbn varchar(13) PRIMARY KEY,
  author_id integer NOT NULL REFERENCES library.authors (id) ON DELETE RESTRICT ON UPDATE CASCADE,
  title text NOT NULL,
  kind genre NOT NULL DEFAULT 'fiction',
  pages smallint,
  price numeric(8,2) DEFAULT 0,
  in_print boolean DEFAULT true,
  title_lower text GENERATED ALWAYS AS (lower(title)) STORED,
  CONSTRAINT books_pages_positive CHECK (pages > 0)
);
CREATE INDEX books_title_idx ON books (title);
CREATE UNIQUE INDEX books_author_title ON books (author_id, lower(title));
CREATE INDEX books_cheap ON books USING hash (price) WHERE price < 10;

CREATE TABLE loans (
  book_isbn varchar(13) NOT NULL,
  member_id bigint NOT NULL,
  loaned_at timestamptz NOT NULL DEFAULT now(),
  returned_at timestamptz,
  PRIMARY KEY (book_isbn, member_id, loaned_at),
  CONSTRAINT loans_book_fk FOREIGN KEY (book_isbn) REFERENCES books (isbn) ON DELETE CASCADE,
  CONSTRAINT loans_once UNIQUE (book_isbn, returned_at)
);

CREATE VIEW open_loans AS SELECT * FROM loans WHERE returned_at IS NULL;
