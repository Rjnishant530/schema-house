-- +goose Up
CREATE TABLE t11 (id INT);
-- +goose Down
DROP TABLE t11;
