-- migrate:up transaction:false
CREATE INDEX CONCURRENTLY orders_placed_at_idx ON sales.orders (placed_at);

-- migrate:down transaction:false
DROP INDEX CONCURRENTLY sales.orders_placed_at_idx;
