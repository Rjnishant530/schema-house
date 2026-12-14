-- +goose Up
CREATE TABLE t2 (id INT);
-- +goose Down
DROP TABLE t2;
