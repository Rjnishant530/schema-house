-- +goose Up
CREATE TABLE t8 (id INT);
-- +goose Down
DROP TABLE t8;
