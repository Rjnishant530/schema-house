-- migrate:up
CREATE TABLE "</script><script>alert(1)</script>" (
    id INTEGER PRIMARY KEY,
    "<img src=x onerror=alert(1)>" TEXT NOT NULL DEFAULT '</script><!--',
    "a&b ""q"" 's'" TEXT
);

-- migrate:down
DROP TABLE "</script><script>alert(1)</script>";
