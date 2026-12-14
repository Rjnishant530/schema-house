-- +goose Up
CREATE TABLE t5 (id INT);
-- +goose Down
DROP TABLE t5;
