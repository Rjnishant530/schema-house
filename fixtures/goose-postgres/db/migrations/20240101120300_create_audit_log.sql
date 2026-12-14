-- +goose Up
-- +goose ENVSUB ON
CREATE TABLE ${AUDIT_TABLE:-audit_log} (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT REFERENCES users (id),
    action TEXT NOT NULL DEFAULT '${AUDIT_DEFAULT_ACTION:-unknown}'
);
-- +goose ENVSUB OFF

-- +goose Down
-- +goose ENVSUB ON
DROP TABLE ${AUDIT_TABLE:-audit_log};
-- +goose ENVSUB OFF
