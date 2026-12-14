-- migrate:up
CREATE TABLE orders (
    id INTEGER PRIMARY KEY,
    hostile_id INTEGER REFERENCES "</script><script>alert(1)</script>" (id),
    "line sep" TEXT
);

-- migrate:down
DROP TABLE orders;
