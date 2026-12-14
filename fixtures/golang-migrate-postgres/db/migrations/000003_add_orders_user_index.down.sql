ALTER TABLE users DROP COLUMN display_name;
DROP INDEX IF EXISTS orders_user_id_idx;
DROP TABLE users CASCADE;
