-- SchemaHouse ClickHouse catalog query (U9). Emits ONE JSON document
-- (FORMAT JSON: {"meta": ..., "data": [rows], ...}) whose rows are a flat,
-- ordered list of catalog objects tagged by `kind`; the driver assembles the
-- model from them.
--
-- Authored from the ClickHouse documentation (KTD2 clean room):
--   system.tables ................. https://clickhouse.com/docs/operations/system-tables/tables
--   system.columns ................ https://clickhouse.com/docs/operations/system-tables/columns
--   system.data_skipping_indices .. https://clickhouse.com/docs/operations/system-tables/data_skipping_indices
--   system.dictionaries ........... https://clickhouse.com/docs/operations/system-tables/dictionaries
--   system.functions .............. https://clickhouse.com/docs/operations/system-tables/functions
--   FORMAT JSON ................... https://clickhouse.com/docs/interfaces/formats/JSON
--   currentDatabase() ............. https://clickhouse.com/docs/sql-reference/functions/other-functions#currentdatabase
--
-- Only the current (fixed, KTD8) database is read. Inner tables of
-- materialized views (`.inner*`) are storage details and are skipped.
SELECT kind, table, name, position, type, default_kind, expression, comment,
       engine, engine_full, primary_key, sorting_key, create_query
FROM (
    SELECT 'table' AS kind, t.name AS table, t.name AS name, toUInt32(0) AS position,
           '' AS type, '' AS default_kind, t.as_select AS expression, t.comment AS comment,
           t.engine AS engine, t.engine_full AS engine_full, t.primary_key AS primary_key,
           t.sorting_key AS sorting_key, t.create_table_query AS create_query
    FROM system.tables AS t
    WHERE t.database = currentDatabase()
      AND NOT t.is_temporary
      AND NOT startsWith(t.name, '.inner')
    UNION ALL
    SELECT 'column', c.table, c.name, toUInt32(c.position), c.type, c.default_kind,
           c.default_expression, c.comment, '', '', '', '', ''
    FROM system.columns AS c
    WHERE c.database = currentDatabase()
      AND NOT startsWith(c.table, '.inner')
    UNION ALL
    SELECT 'index', i.table, i.name, toUInt32(0), i.type_full, '', i.expr, '',
           '', '', '', '', toString(i.granularity)
    FROM system.data_skipping_indices AS i
    WHERE i.database = currentDatabase()
    UNION ALL
    SELECT 'function', '', f.name, toUInt32(0), '', '', '', '', '', '', '', '', f.create_query
    FROM system.functions AS f
    WHERE f.origin = 'SQLUserDefined'
)
ORDER BY kind, table, position, name
SETTINGS output_format_json_quote_64bit_integers = 0
FORMAT JSON;
