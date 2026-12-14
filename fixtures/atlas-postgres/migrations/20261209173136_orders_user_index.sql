-- atlas:txmode none

-- Build the index without locking writes; PostgreSQL refuses this inside a transaction.
CREATE INDEX CONCURRENTLY "orders_user_id_idx" ON "orders" ("user_id");
