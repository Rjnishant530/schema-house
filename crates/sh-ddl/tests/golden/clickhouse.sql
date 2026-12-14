-- ClickHouse golden fixture.
CREATE TABLE events (
    id UInt64,
    name String,
    note Nullable(String),
    ts DateTime DEFAULT now()
) ENGINE = MergeTree ORDER BY (id, ts);
CREATE TABLE kv (k String, v String) ENGINE = MergeTree PRIMARY KEY k ORDER BY k;
