-- migrate:up
CREATE INDEX products_name_prefix_idx ON products (name(40));
CREATE INDEX orders_user_placed_idx ON orders (user_id, placed_at);
CREATE FULLTEXT INDEX products_name_fulltext ON products (name);

-- migrate:down
DROP INDEX products_name_fulltext ON products;
DROP INDEX orders_user_placed_idx ON orders;
DROP INDEX products_name_prefix_idx ON products;
