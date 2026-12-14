-- +goose Up
CREATE TABLE t6 (id INT);
-- +goose Down
DROP TABLE t6;
