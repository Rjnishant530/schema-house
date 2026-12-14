CREATE SCHEMA reporting;
CREATE VIEW reporting.order_totals AS
    SELECT user_id, sum(total) AS total FROM orders GROUP BY user_id;
CREATE SEQUENCE invoice_numbers START 1000;
CREATE INDEX orders_pending_idx ON orders (placed_at) WHERE status = 'pending';
