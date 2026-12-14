-- migrate:up
CREATE VIEW open_loans AS
SELECT l.id, b.title, l.borrower
FROM loans l JOIN books b ON b.id = l.book_id
WHERE l.returned_at IS NULL;

CREATE TRIGGER books_no_negative_price
BEFORE UPDATE OF price_cents ON books
WHEN NEW.price_cents < 0
BEGIN
    SELECT RAISE(ABORT, 'price must not be negative');
END;

-- migrate:down
DROP TRIGGER books_no_negative_price;
DROP VIEW open_loans;
