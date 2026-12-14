-- +goose Up
CREATE TABLE users (id INT);

-- +goose Down
DROP TABLE users;
