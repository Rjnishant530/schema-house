-- migrate:up
ALTER TABLE reports ADD COLUMN created_at timestamptz NOT NULL DEFAULT now();
ALTER TABLE reports RENAME COLUMN body TO content;

-- migrate:down
