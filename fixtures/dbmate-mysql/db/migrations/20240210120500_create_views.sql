-- migrate:up
CREATE VIEW active_products AS
    SELECT id, sku, name, price_cents FROM products WHERE status = 'active';

-- migrate:down
DROP VIEW active_products;
