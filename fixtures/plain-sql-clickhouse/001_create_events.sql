CREATE TABLE events
(
    id UInt64 COMMENT 'Event id',
    ts DateTime64(3),
    user_id Nullable(UInt64),
    kind LowCardinality(String) DEFAULT 'click',
    day Date MATERIALIZED toDate(ts),
    payload String,
    INDEX kind_idx kind TYPE set(100) GRANULARITY 4,
    CONSTRAINT id_positive CHECK id > 0
)
ENGINE = MergeTree
ORDER BY (id, ts)
COMMENT 'Raw click stream';

ALTER TABLE events ADD INDEX ts_idx ts TYPE minmax GRANULARITY 1;
