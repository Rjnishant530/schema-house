-- SchemaHouse PostgreSQL catalog query (U8). Emits ONE JSON document on one
-- line; every list is ordered (names with COLLATE "C", ordinals numerically).
--
-- Authored from the PostgreSQL 17 documentation (KTD2 clean room):
--   System catalogs ......... https://www.postgresql.org/docs/17/catalogs.html
--     pg_namespace, pg_class, pg_attribute, pg_attrdef, pg_constraint, pg_index,
--     pg_am, pg_type, pg_enum, pg_proc, pg_trigger, pg_depend, pg_inherits,
--     pg_extension
--   Information functions ... https://www.postgresql.org/docs/17/functions-info.html
--     format_type, pg_get_expr, pg_get_indexdef, pg_get_viewdef,
--     pg_get_constraintdef, pg_get_triggerdef,
--     pg_get_function_identity_arguments, obj_description, col_description,
--     pg_index_column_has_property ('desc', 'nulls_first': Index Column
--     Properties table)
--   pg_index.indoption ...... https://www.postgresql.org/docs/17/catalog-pg-index.html
--     (per-column flag bits defined by the access method; read through
--     pg_index_column_has_property so the meaning stays the AM's)
--   Index ordering .......... https://www.postgresql.org/docs/17/indexes-ordering.html
--     (ASC defaults to NULLS LAST, DESC to NULLS FIRST)
--   JSON functions .......... https://www.postgresql.org/docs/17/functions-json.html
--
-- Index key columns carry their sort order as PostgreSQL spells it: ` DESC`,
-- plus ` NULLS FIRST` / ` NULLS LAST` only when it is not the direction's
-- default (`created_at DESC`, `created_at DESC NULLS LAST`, `kind NULLS
-- FIRST`), matching cockroach.sql's ` DESC` suffix.
--
-- Excluded: system schemas (pg_catalog, information_schema, pg_toast, temp
-- schemas) and every object that belongs to an extension (pg_depend 'e').
WITH
ext_member AS (
    SELECT d.classid, d.objid
    FROM pg_catalog.pg_depend d
    WHERE d.deptype = 'e'
),
nsp AS (
    SELECT n.oid, n.nspname
    FROM pg_catalog.pg_namespace n
    WHERE n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast')
      AND n.nspname NOT LIKE 'pg\_temp\_%'
      AND n.nspname NOT LIKE 'pg\_toast\_temp\_%'
      AND NOT EXISTS (
          SELECT 1 FROM ext_member e
          WHERE e.classid = 'pg_catalog.pg_namespace'::regclass AND e.objid = n.oid)
),
rel AS (
    SELECT c.oid, c.relname, c.relkind, c.relispartition, n.nspname
    FROM pg_catalog.pg_class c
    JOIN nsp n ON n.oid = c.relnamespace
    WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f')
      AND NOT EXISTS (
          SELECT 1 FROM ext_member e
          WHERE e.classid = 'pg_catalog.pg_class'::regclass AND e.objid = c.oid)
),
unrep AS (
    -- Functions, procedures, aggregates and window functions.
    SELECT CASE p.prokind WHEN 'p' THEN 'procedure' WHEN 'a' THEN 'aggregate'
                          WHEN 'w' THEN 'window_function' ELSE 'function' END AS kind,
           n.nspname AS schema, p.proname AS name,
           NULL::text AS table_schema, NULL::text AS table_name,
           '(' || pg_catalog.pg_get_function_identity_arguments(p.oid) || ')' AS detail
    FROM pg_catalog.pg_proc p
    JOIN nsp n ON n.oid = p.pronamespace
    WHERE NOT EXISTS (
        SELECT 1 FROM ext_member e
        WHERE e.classid = 'pg_catalog.pg_proc'::regclass AND e.objid = p.oid)
    UNION ALL
    -- User triggers (not constraint-internal, not cloned onto partitions).
    SELECT 'trigger', r.nspname, t.tgname, r.nspname, r.relname,
           pg_catalog.pg_get_triggerdef(t.oid, true)
    FROM pg_catalog.pg_trigger t
    JOIN rel r ON r.oid = t.tgrelid
    WHERE NOT t.tgisinternal AND t.tgparentid = 0
    UNION ALL
    -- Sequences not owned by a serial/identity column.
    SELECT 'sequence', n.nspname, c.relname, NULL, NULL, NULL
    FROM pg_catalog.pg_class c
    JOIN nsp n ON n.oid = c.relnamespace
    WHERE c.relkind = 'S'
      AND NOT EXISTS (
          SELECT 1 FROM pg_catalog.pg_depend d
          WHERE d.classid = 'pg_catalog.pg_class'::regclass AND d.objid = c.oid
            AND d.deptype IN ('a', 'i', 'e'))
    UNION ALL
    -- Partitions (the partitioned parent is a table).
    SELECT 'partition', r.nspname, r.relname, pn.nspname, pc.relname,
           pg_catalog.pg_get_expr(c.relpartbound, c.oid)
    FROM rel r
    JOIN pg_catalog.pg_class c ON c.oid = r.oid
    JOIN pg_catalog.pg_inherits i ON i.inhrelid = r.oid
    JOIN pg_catalog.pg_class pc ON pc.oid = i.inhparent
    JOIN pg_catalog.pg_namespace pn ON pn.oid = pc.relnamespace
    WHERE r.relispartition
    UNION ALL
    -- Exclusion constraints.
    SELECT 'exclusion_constraint', r.nspname, con.conname, r.nspname, r.relname,
           pg_catalog.pg_get_constraintdef(con.oid, true)
    FROM pg_catalog.pg_constraint con
    JOIN rel r ON r.oid = con.conrelid
    WHERE con.contype = 'x' AND con.conparentid = 0
    UNION ALL
    -- Domains.
    SELECT 'domain', n.nspname, t.typname, NULL, NULL,
           pg_catalog.format_type(t.typbasetype, t.typtypmod)
    FROM pg_catalog.pg_type t
    JOIN nsp n ON n.oid = t.typnamespace
    WHERE t.typtype = 'd'
      AND NOT EXISTS (
          SELECT 1 FROM ext_member e
          WHERE e.classid = 'pg_catalog.pg_type'::regclass AND e.objid = t.oid)
    UNION ALL
    -- Installed extensions (plpgsql ships with every database).
    SELECT 'extension', n.nspname, x.extname, NULL, NULL, NULL
    FROM pg_catalog.pg_extension x
    JOIN pg_catalog.pg_namespace n ON n.oid = x.extnamespace
    WHERE x.extname <> 'plpgsql'
)
SELECT json_build_object(
    'schemas', (
        SELECT coalesce(json_agg(n.nspname ORDER BY n.nspname COLLATE "C"), '[]'::json)
        FROM nsp n),
    'tables', (
        SELECT coalesce(json_agg(json_build_object(
            'schema', r.nspname,
            'name', r.relname,
            'kind', CASE r.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized_view'
                                   ELSE 'table' END,
            'comment', pg_catalog.obj_description(r.oid, 'pg_class'),
            'view_definition', CASE WHEN r.relkind IN ('v', 'm')
                                    THEN pg_catalog.pg_get_viewdef(r.oid, true) END,
            'columns', (
                SELECT coalesce(json_agg(json_build_object(
                    'name', a.attname,
                    'data_type', pg_catalog.format_type(a.atttypid, a.atttypmod),
                    'not_null', a.attnotnull,
                    'default', CASE WHEN a.attgenerated = ''
                                    THEN pg_catalog.pg_get_expr(ad.adbin, ad.adrelid) END,
                    'generated', CASE WHEN a.attgenerated <> ''
                                      THEN pg_catalog.pg_get_expr(ad.adbin, ad.adrelid) END,
                    'identity', nullif(a.attidentity::text, ''),
                    'comment', pg_catalog.col_description(a.attrelid, a.attnum)
                ) ORDER BY a.attnum), '[]'::json)
                FROM pg_catalog.pg_attribute a
                LEFT JOIN pg_catalog.pg_attrdef ad
                       ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum
                WHERE a.attrelid = r.oid AND a.attnum > 0 AND NOT a.attisdropped),
            'constraints', (
                SELECT coalesce(json_agg(json_build_object(
                    'name', con.conname,
                    'type', con.contype::text,
                    'columns', (
                        SELECT coalesce(json_agg(a.attname ORDER BY k.ord), '[]'::json)
                        FROM unnest(con.conkey) WITH ORDINALITY AS k(attnum, ord)
                        JOIN pg_catalog.pg_attribute a
                          ON a.attrelid = con.conrelid AND a.attnum = k.attnum),
                    'ref_schema', fn.nspname,
                    'ref_table', fc.relname,
                    'ref_columns', (
                        SELECT json_agg(a.attname ORDER BY k.ord)
                        FROM unnest(con.confkey) WITH ORDINALITY AS k(attnum, ord)
                        JOIN pg_catalog.pg_attribute a
                          ON a.attrelid = con.confrelid AND a.attnum = k.attnum),
                    'on_delete', CASE WHEN con.contype = 'f' THEN con.confdeltype::text END,
                    'on_update', CASE WHEN con.contype = 'f' THEN con.confupdtype::text END,
                    'expression', CASE WHEN con.contype = 'c'
                                       THEN pg_catalog.pg_get_expr(con.conbin, con.conrelid) END
                ) ORDER BY con.contype, con.conname COLLATE "C"), '[]'::json)
                FROM pg_catalog.pg_constraint con
                LEFT JOIN pg_catalog.pg_class fc ON fc.oid = con.confrelid
                LEFT JOIN pg_catalog.pg_namespace fn ON fn.oid = fc.relnamespace
                WHERE con.conrelid = r.oid
                  AND con.contype IN ('p', 'u', 'f', 'c')
                  AND con.conparentid = 0),
            'indexes', (
                SELECT coalesce(json_agg(json_build_object(
                    'name', ic.relname,
                    'unique', i.indisunique,
                    'method', am.amname,
                    'predicate', pg_catalog.pg_get_expr(i.indpred, i.indrelid, true),
                    'columns', (
                        SELECT coalesce(json_agg(
                            CASE WHEN i.indkey[k.n - 1] <> 0
                                 THEN (SELECT a.attname::text FROM pg_catalog.pg_attribute a
                                       WHERE a.attrelid = i.indrelid
                                         AND a.attnum = i.indkey[k.n - 1])
                                 ELSE pg_catalog.pg_get_indexdef(i.indexrelid, k.n, true) END
                            || CASE WHEN o.is_desc THEN ' DESC' ELSE '' END
                            || CASE WHEN o.is_desc AND NOT o.nulls_first THEN ' NULLS LAST'
                                    WHEN NOT o.is_desc AND o.nulls_first THEN ' NULLS FIRST'
                                    ELSE '' END
                            ORDER BY k.n), '[]'::json)
                        FROM generate_series(1, i.indnkeyatts) AS k(n)
                        -- Sort order per key column; NULL (no suffix) for
                        -- access methods without ordering (hash, gin, ...).
                        CROSS JOIN LATERAL (
                            SELECT pg_catalog.pg_index_column_has_property(
                                       i.indexrelid, k.n::int, 'desc') AS is_desc,
                                   pg_catalog.pg_index_column_has_property(
                                       i.indexrelid, k.n::int, 'nulls_first') AS nulls_first
                        ) AS o)
                ) ORDER BY ic.relname COLLATE "C"), '[]'::json)
                FROM pg_catalog.pg_index i
                JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid
                JOIN pg_catalog.pg_am am ON am.oid = ic.relam
                WHERE i.indrelid = r.oid
                  AND NOT EXISTS (
                      SELECT 1 FROM pg_catalog.pg_constraint c2
                      WHERE c2.conindid = i.indexrelid AND c2.conrelid = i.indrelid
                        AND c2.contype IN ('p', 'u', 'x')))
        ) ORDER BY r.nspname COLLATE "C", r.relname COLLATE "C"), '[]'::json)
        FROM rel r
        WHERE NOT r.relispartition),
    'enums', (
        SELECT coalesce(json_agg(json_build_object(
            'schema', n.nspname,
            'name', t.typname,
            'values', (
                SELECT coalesce(json_agg(e.enumlabel ORDER BY e.enumsortorder), '[]'::json)
                FROM pg_catalog.pg_enum e
                WHERE e.enumtypid = t.oid)
        ) ORDER BY n.nspname COLLATE "C", t.typname COLLATE "C"), '[]'::json)
        FROM pg_catalog.pg_type t
        JOIN nsp n ON n.oid = t.typnamespace
        WHERE t.typtype = 'e'
          AND NOT EXISTS (
              SELECT 1 FROM ext_member e
              WHERE e.classid = 'pg_catalog.pg_type'::regclass AND e.objid = t.oid)),
    'composites', (
        SELECT coalesce(json_agg(json_build_object(
            'schema', n.nspname,
            'name', t.typname,
            'fields', (
                SELECT coalesce(json_agg(json_build_object(
                    'name', a.attname,
                    'data_type', pg_catalog.format_type(a.atttypid, a.atttypmod)
                ) ORDER BY a.attnum), '[]'::json)
                FROM pg_catalog.pg_attribute a
                WHERE a.attrelid = t.typrelid AND a.attnum > 0 AND NOT a.attisdropped)
        ) ORDER BY n.nspname COLLATE "C", t.typname COLLATE "C"), '[]'::json)
        FROM pg_catalog.pg_type t
        JOIN nsp n ON n.oid = t.typnamespace
        JOIN pg_catalog.pg_class c ON c.oid = t.typrelid
        WHERE t.typtype = 'c' AND c.relkind = 'c'
          AND NOT EXISTS (
              SELECT 1 FROM ext_member e
              WHERE e.classid = 'pg_catalog.pg_type'::regclass AND e.objid = t.oid)),
    'unrepresented', (
        SELECT coalesce(json_agg(json_build_object(
            'kind', u.kind,
            'schema', u.schema,
            'name', u.name,
            'table_schema', u.table_schema,
            'table_name', u.table_name,
            'detail', u.detail
        ) ORDER BY u.kind COLLATE "C", u.schema COLLATE "C", u.name COLLATE "C",
                   u.detail COLLATE "C"), '[]'::json)
        FROM unrep u)
);
