-- +goose Up
CREATE TABLE t9 (id INT);
-- +goose Down
DROP TABLE t9;
