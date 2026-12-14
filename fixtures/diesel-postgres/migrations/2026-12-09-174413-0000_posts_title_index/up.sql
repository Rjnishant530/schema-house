-- CREATE INDEX CONCURRENTLY cannot run inside a transaction, so this
-- migration's metadata.toml sets run_in_transaction = false.
CREATE INDEX CONCURRENTLY posts_user_id_title_idx ON posts (user_id, title);
