CREATE TABLE users
(
    id UInt64,
    email String,
    updated_at DateTime
)
ENGINE = ReplacingMergeTree(updated_at)
ORDER BY id;

CREATE TABLE daily_counts
(
    day Date,
    kind String,
    n UInt64
)
ENGINE = SummingMergeTree
ORDER BY (day, kind);

CREATE MATERIALIZED VIEW daily_counts_mv TO daily_counts AS
SELECT toDate(ts) AS day, kind, count() AS n
FROM events
GROUP BY day, kind;

CREATE VIEW recent_events AS
SELECT id, ts FROM events WHERE ts > now() - INTERVAL 1 DAY;
