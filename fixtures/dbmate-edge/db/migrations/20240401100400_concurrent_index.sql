-- migrate:up transaction:false
CREATE INDEX CONCURRENTLY reports_created_at_idx ON reports (created_at);

-- migrate:down transaction:false
DROP INDEX CONCURRENTLY reports_created_at_idx;
