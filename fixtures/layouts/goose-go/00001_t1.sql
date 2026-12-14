-- +goose Up
CREATE TABLE t1 (id INT);
-- +goose Down
DROP TABLE t1;
