-- +goose Up
CREATE TABLE t4 (id INT);
-- +goose Down
DROP TABLE t4;
