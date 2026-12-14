-- +goose Up
CREATE TABLE t10 (id INT);
-- +goose Down
DROP TABLE t10;
