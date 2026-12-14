-- +goose Up
CREATE TABLE t3 (id INT);
-- +goose Down
DROP TABLE t3;
