-- +goose Up
CREATE TABLE orders (id INT);

-- +goose Down
DROP TABLE orders;
