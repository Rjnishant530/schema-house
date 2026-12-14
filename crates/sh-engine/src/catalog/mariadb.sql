-- SchemaHouse MariaDB catalog query (U8). Emits ONE JSON document on one line
-- built from flat, ordered lists; the driver assembles the model from them.
--
-- Authored from the MariaDB Knowledge Base (KTD2 clean room):
--   Information Schema tables ... https://mariadb.com/kb/en/information-schema-tables/
--   CHECK_CONSTRAINTS ........... https://mariadb.com/kb/en/information-schema-check_constraints-table/
--   STATISTICS .................. https://mariadb.com/kb/en/information-schema-statistics-table/
--     TABLES, COLUMNS, TABLE_CONSTRAINTS, KEY_COLUMN_USAGE,
--     REFERENTIAL_CONSTRAINTS, CHECK_CONSTRAINTS, STATISTICS, VIEWS,
--     TRIGGERS, ROUTINES, EVENTS
--   JSON_OBJECT ................. https://mariadb.com/kb/en/json_object/
--   GROUP_CONCAT ................ https://mariadb.com/kb/en/group_concat/
--
-- Same output shape as mysql.sql. Differences: CHECK_CONSTRAINTS carries
-- TABLE_NAME (column-level checks are named after their column, so names
-- repeat across tables), and STATISTICS has no EXPRESSION column. Each list is a
-- GROUP_CONCAT(JSON_OBJECT(...) ORDER BY ...). Only the current (fixed,
-- KTD8) database is read, so system schemas are excluded by construction.
SET SESSION group_concat_max_len = 1073741824;
SELECT CONCAT(
    '{"tables":[',
    COALESCE((SELECT GROUP_CONCAT(JSON_OBJECT(
        'name', t.TABLE_NAME,
        'type', t.TABLE_TYPE,
        'comment', t.TABLE_COMMENT)
        ORDER BY t.TABLE_NAME SEPARATOR ',')
      FROM information_schema.TABLES t
      WHERE t.TABLE_SCHEMA = DATABASE()), ''),
    '],"columns":[',
    COALESCE((SELECT GROUP_CONCAT(JSON_OBJECT(
        'table', c.TABLE_NAME,
        'name', c.COLUMN_NAME,
        'position', c.ORDINAL_POSITION,
        'data_type', c.COLUMN_TYPE,
        'nullable', c.IS_NULLABLE,
        'default', c.COLUMN_DEFAULT,
        'extra', c.EXTRA,
        'generation', c.GENERATION_EXPRESSION,
        'comment', c.COLUMN_COMMENT)
        ORDER BY c.TABLE_NAME, c.ORDINAL_POSITION SEPARATOR ',')
      FROM information_schema.COLUMNS c
      WHERE c.TABLE_SCHEMA = DATABASE()), ''),
    '],"constraints":[',
    COALESCE((SELECT GROUP_CONCAT(JSON_OBJECT(
        'table', tc.TABLE_NAME,
        'name', tc.CONSTRAINT_NAME,
        'type', tc.CONSTRAINT_TYPE)
        ORDER BY tc.TABLE_NAME, tc.CONSTRAINT_TYPE, tc.CONSTRAINT_NAME SEPARATOR ',')
      FROM information_schema.TABLE_CONSTRAINTS tc
      WHERE tc.TABLE_SCHEMA = DATABASE()), ''),
    '],"key_columns":[',
    COALESCE((SELECT GROUP_CONCAT(JSON_OBJECT(
        'table', k.TABLE_NAME,
        'constraint', k.CONSTRAINT_NAME,
        'column', k.COLUMN_NAME,
        'position', k.ORDINAL_POSITION,
        'ref_table', k.REFERENCED_TABLE_NAME,
        'ref_column', k.REFERENCED_COLUMN_NAME)
        ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION SEPARATOR ',')
      FROM information_schema.KEY_COLUMN_USAGE k
      WHERE k.TABLE_SCHEMA = DATABASE()), ''),
    '],"referential":[',
    COALESCE((SELECT GROUP_CONCAT(JSON_OBJECT(
        'table', rc.TABLE_NAME,
        'name', rc.CONSTRAINT_NAME,
        'ref_table', rc.REFERENCED_TABLE_NAME,
        'update_rule', rc.UPDATE_RULE,
        'delete_rule', rc.DELETE_RULE)
        ORDER BY rc.TABLE_NAME, rc.CONSTRAINT_NAME SEPARATOR ',')
      FROM information_schema.REFERENTIAL_CONSTRAINTS rc
      WHERE rc.CONSTRAINT_SCHEMA = DATABASE()), ''),
    '],"checks":[',
    COALESCE((SELECT GROUP_CONCAT(JSON_OBJECT(
        'table', cc.TABLE_NAME,
        'name', cc.CONSTRAINT_NAME,
        'clause', cc.CHECK_CLAUSE)
        ORDER BY cc.TABLE_NAME, cc.CONSTRAINT_NAME SEPARATOR ',')
      FROM information_schema.CHECK_CONSTRAINTS cc
      WHERE cc.CONSTRAINT_SCHEMA = DATABASE()), ''),
    '],"index_columns":[',
    COALESCE((SELECT GROUP_CONCAT(JSON_OBJECT(
        'table', s.TABLE_NAME,
        'name', s.INDEX_NAME,
        'position', s.SEQ_IN_INDEX,
        'column', s.COLUMN_NAME,
        'expression', NULL,
        'sub_part', s.SUB_PART,
        'non_unique', s.NON_UNIQUE,
        'index_type', s.INDEX_TYPE)
        ORDER BY s.TABLE_NAME, s.INDEX_NAME, s.SEQ_IN_INDEX SEPARATOR ',')
      FROM information_schema.STATISTICS s
      WHERE s.TABLE_SCHEMA = DATABASE()), ''),
    '],"views":[',
    COALESCE((SELECT GROUP_CONCAT(JSON_OBJECT(
        'name', v.TABLE_NAME,
        'definition', v.VIEW_DEFINITION)
        ORDER BY v.TABLE_NAME SEPARATOR ',')
      FROM information_schema.VIEWS v
      WHERE v.TABLE_SCHEMA = DATABASE()), ''),
    '],"triggers":[',
    COALESCE((SELECT GROUP_CONCAT(JSON_OBJECT(
        'name', tr.TRIGGER_NAME,
        'table', tr.EVENT_OBJECT_TABLE,
        'timing', tr.ACTION_TIMING,
        'event', tr.EVENT_MANIPULATION)
        ORDER BY tr.TRIGGER_NAME SEPARATOR ',')
      FROM information_schema.TRIGGERS tr
      WHERE tr.TRIGGER_SCHEMA = DATABASE()), ''),
    '],"routines":[',
    COALESCE((SELECT GROUP_CONCAT(JSON_OBJECT(
        'name', r.ROUTINE_NAME,
        'type', r.ROUTINE_TYPE)
        ORDER BY r.ROUTINE_TYPE, r.ROUTINE_NAME SEPARATOR ',')
      FROM information_schema.ROUTINES r
      WHERE r.ROUTINE_SCHEMA = DATABASE()), ''),
    '],"events":[',
    COALESCE((SELECT GROUP_CONCAT(JSON_OBJECT(
        'name', e.EVENT_NAME)
        ORDER BY e.EVENT_NAME SEPARATOR ',')
      FROM information_schema.EVENTS e
      WHERE e.EVENT_SCHEMA = DATABASE()), ''),
    ']}') AS catalog;
