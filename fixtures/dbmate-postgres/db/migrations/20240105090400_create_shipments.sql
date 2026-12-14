-- migrate:up
CREATE TABLE sales.shipments (
    id serial PRIMARY KEY,
    order_id bigint NOT NULL,
    line_no integer NOT NULL,
    carrier text NOT NULL,
    shipped_at timestamptz NOT NULL DEFAULT now(),
    delivered_at timestamptz,
    CONSTRAINT shipments_item_fkey FOREIGN KEY (order_id, line_no)
        REFERENCES sales.order_items (order_id, line_no)
        ON DELETE CASCADE ON UPDATE RESTRICT
);

-- Only undelivered shipments are searched by date.
CREATE INDEX shipments_pending_idx ON sales.shipments (shipped_at) WHERE delivered_at IS NULL;
CREATE INDEX shipments_carrier_hash_idx ON sales.shipments USING hash (carrier);

-- migrate:down
DROP TABLE sales.shipments;
