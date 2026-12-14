CREATE TABLE audit.events (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES ${flyway:defaultSchema}.users (id),
    happened_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
