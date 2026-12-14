-- SchemaHouse SQL Server catalog query (U9). Emits ONE JSON document via
-- FOR JSON; sqlcmd prints it split into rows of about 2,033 characters,
-- which the driver concatenates (KTD5). Every list is ordered with a binary
-- collation so the output is deterministic.
--
-- Authored from the SQL Server documentation (KTD2 clean room):
--   Catalog views ........ https://learn.microsoft.com/en-us/sql/relational-databases/system-catalog-views/catalog-views-transact-sql
--     sys.schemas, sys.objects, sys.tables, sys.views, sys.columns, sys.types,
--     sys.computed_columns, sys.identity_columns, sys.default_constraints,
--     sys.key_constraints, sys.indexes, sys.index_columns, sys.foreign_keys,
--     sys.foreign_key_columns, sys.check_constraints, sys.sql_modules,
--     sys.extended_properties, sys.triggers, sys.sequences, sys.synonyms
--   FOR JSON ............. https://learn.microsoft.com/en-us/sql/relational-databases/json/format-query-results-as-json-with-for-json-sql-server
--   Nested FOR JSON ...... https://learn.microsoft.com/en-us/sql/relational-databases/json/format-nested-json-output-with-path-mode-sql-server
--   MS_Description ....... https://learn.microsoft.com/en-us/sql/relational-databases/system-stored-procedures/sp-addextendedproperty-transact-sql
--
-- Scope: dbo plus user-created schemas (schema_id 5..16383 are user
-- schemas; 2-4 are guest, INFORMATION_SCHEMA and sys; 16384+ are the fixed
-- database-role schemas), objects not shipped by Microsoft. Constraint names
-- SQL Server generated (is_system_named, e.g. PK__t__3213E83F...) contain a
-- random part, so they are emitted as null to keep builds deterministic.
SET NOCOUNT ON;
WITH user_schemas AS (
    SELECT s.schema_id, s.name
    FROM sys.schemas AS s
    WHERE s.schema_id = 1 OR (s.schema_id BETWEEN 5 AND 16383)
),
rels AS (
    SELECT o.object_id, o.name, o.type, s.name AS schema_name
    FROM sys.objects AS o
    JOIN user_schemas AS s ON s.schema_id = o.schema_id
    WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0
)
SELECT
    (SELECT s.name AS [name]
       FROM user_schemas AS s
       ORDER BY s.name COLLATE Latin1_General_BIN2
       FOR JSON PATH) AS [schemas],
    (SELECT
        r.schema_name AS [schema],
        r.name AS [name],
        CASE r.type WHEN 'V' THEN 'view' ELSE 'table' END AS [kind],
        CAST((SELECT TOP (1) ep.value FROM sys.extended_properties AS ep
              WHERE ep.class = 1 AND ep.major_id = r.object_id AND ep.minor_id = 0
                AND ep.name = N'MS_Description') AS nvarchar(max)) AS [comment],
        CASE r.type WHEN 'V' THEN OBJECT_DEFINITION(r.object_id) END AS [view_definition],
        (SELECT
            c.name AS [name],
            CASE
                WHEN t.is_user_defined = 1 THEN t.name
                WHEN t.name IN ('varchar', 'char', 'varbinary', 'binary')
                    THEN t.name + '(' + CASE WHEN c.max_length = -1 THEN 'max'
                                             ELSE CAST(c.max_length AS varchar(10)) END + ')'
                WHEN t.name IN ('nvarchar', 'nchar')
                    THEN t.name + '(' + CASE WHEN c.max_length = -1 THEN 'max'
                                             ELSE CAST(c.max_length / 2 AS varchar(10)) END + ')'
                WHEN t.name IN ('decimal', 'numeric')
                    THEN t.name + '(' + CAST(c.precision AS varchar(10)) + ','
                         + CAST(c.scale AS varchar(10)) + ')'
                WHEN t.name IN ('datetime2', 'time', 'datetimeoffset')
                    THEN t.name + '(' + CAST(c.scale AS varchar(10)) + ')'
                ELSE t.name
            END AS [data_type],
            c.is_nullable AS [nullable],
            dc.definition AS [default],
            c.is_identity AS [identity],
            cc.definition AS [generated],
            CAST((SELECT TOP (1) ep.value FROM sys.extended_properties AS ep
                  WHERE ep.class = 1 AND ep.major_id = c.object_id AND ep.minor_id = c.column_id
                    AND ep.name = N'MS_Description') AS nvarchar(max)) AS [comment]
         FROM sys.columns AS c
         JOIN sys.types AS t ON t.user_type_id = c.user_type_id
         LEFT JOIN sys.default_constraints AS dc ON dc.object_id = c.default_object_id
         LEFT JOIN sys.computed_columns AS cc
                ON cc.object_id = c.object_id AND cc.column_id = c.column_id
         WHERE c.object_id = r.object_id
         ORDER BY c.column_id
         FOR JSON PATH) AS [columns],
        (SELECT
            CASE WHEN kc.is_system_named = 0 THEN kc.name END AS [name],
            kc.type AS [type],
            (SELECT col.name AS [name]
               FROM sys.index_columns AS ic
               JOIN sys.columns AS col ON col.object_id = ic.object_id AND col.column_id = ic.column_id
               WHERE ic.object_id = kc.parent_object_id AND ic.index_id = kc.unique_index_id
                 AND ic.is_included_column = 0
               ORDER BY ic.key_ordinal
               FOR JSON PATH) AS [columns]
         FROM sys.key_constraints AS kc
         WHERE kc.parent_object_id = r.object_id
         ORDER BY kc.type, kc.name COLLATE Latin1_General_BIN2
         FOR JSON PATH) AS [keys],
        (SELECT
            CASE WHEN fk.is_system_named = 0 THEN fk.name END AS [name],
            rs.name AS [ref_schema],
            ro.name AS [ref_table],
            fk.delete_referential_action AS [on_delete],
            fk.update_referential_action AS [on_update],
            (SELECT pc.name AS [name], rc.name AS [ref]
               FROM sys.foreign_key_columns AS fkc
               JOIN sys.columns AS pc
                 ON pc.object_id = fkc.parent_object_id AND pc.column_id = fkc.parent_column_id
               JOIN sys.columns AS rc
                 ON rc.object_id = fkc.referenced_object_id AND rc.column_id = fkc.referenced_column_id
               WHERE fkc.constraint_object_id = fk.object_id
               ORDER BY fkc.constraint_column_id
               FOR JSON PATH) AS [columns]
         FROM sys.foreign_keys AS fk
         JOIN sys.objects AS ro ON ro.object_id = fk.referenced_object_id
         JOIN sys.schemas AS rs ON rs.schema_id = ro.schema_id
         WHERE fk.parent_object_id = r.object_id
         ORDER BY fk.name COLLATE Latin1_General_BIN2
         FOR JSON PATH) AS [foreign_keys],
        (SELECT CASE WHEN ck.is_system_named = 0 THEN ck.name END AS [name],
                ck.definition AS [expression]
         FROM sys.check_constraints AS ck
         WHERE ck.parent_object_id = r.object_id
         ORDER BY ck.name COLLATE Latin1_General_BIN2
         FOR JSON PATH) AS [checks],
        (SELECT
            i.name AS [name],
            i.is_unique AS [unique],
            i.type_desc AS [method],
            i.filter_definition AS [predicate],
            (SELECT col.name + CASE WHEN ic.is_descending_key = 1 THEN ' DESC' ELSE '' END AS [name]
               FROM sys.index_columns AS ic
               JOIN sys.columns AS col ON col.object_id = ic.object_id AND col.column_id = ic.column_id
               WHERE ic.object_id = i.object_id AND ic.index_id = i.index_id
                 -- columnstore indexes (types 5, 6) list their columns as included
                 AND (ic.is_included_column = 0 OR i.type IN (5, 6))
               ORDER BY ic.key_ordinal, ic.index_column_id
               FOR JSON PATH) AS [columns]
         FROM sys.indexes AS i
         WHERE i.object_id = r.object_id AND i.type > 0 AND i.name IS NOT NULL
           AND i.is_primary_key = 0 AND i.is_unique_constraint = 0
           AND i.is_hypothetical = 0
         ORDER BY i.name COLLATE Latin1_General_BIN2
         FOR JSON PATH) AS [indexes]
     FROM rels AS r
     ORDER BY r.schema_name COLLATE Latin1_General_BIN2, r.name COLLATE Latin1_General_BIN2
     FOR JSON PATH) AS [tables],
    (SELECT u.kind AS [kind], u.schema_name AS [schema], u.name AS [name],
            u.table_schema AS [table_schema], u.table_name AS [table_name], u.detail AS [detail]
     FROM (
        SELECT CASE o.type WHEN 'P' THEN 'procedure' WHEN 'TR' THEN 'trigger'
                           WHEN 'SO' THEN 'sequence' WHEN 'SN' THEN 'synonym'
                           ELSE 'function' END AS kind,
               s.name AS schema_name, o.name AS name,
               ps.name AS table_schema, po.name AS table_name,
               CASE o.type WHEN 'SN' THEN (SELECT sn.base_object_name FROM sys.synonyms AS sn
                                            WHERE sn.object_id = o.object_id)
                           WHEN 'SO' THEN (SELECT TYPE_NAME(sq.user_type_id) FROM sys.sequences AS sq
                                            WHERE sq.object_id = o.object_id)
                           ELSE o.type_desc END AS detail
        FROM sys.objects AS o
        JOIN user_schemas AS s ON s.schema_id = o.schema_id
        LEFT JOIN sys.objects AS po ON po.object_id = o.parent_object_id AND o.type = 'TR'
        LEFT JOIN sys.schemas AS ps ON ps.schema_id = po.schema_id
        WHERE o.is_ms_shipped = 0
          AND o.type IN ('P', 'PC', 'FN', 'IF', 'TF', 'FS', 'FT', 'AF', 'TR', 'SO', 'SN')
        UNION ALL
        SELECT 'type', s.name, t.name, NULL, NULL,
               CASE WHEN t.is_table_type = 1 THEN 'TABLE TYPE' ELSE TYPE_NAME(t.system_type_id) END
        FROM sys.types AS t
        JOIN user_schemas AS s ON s.schema_id = t.schema_id
        WHERE t.is_user_defined = 1
     ) AS u
     ORDER BY u.kind COLLATE Latin1_General_BIN2, u.schema_name COLLATE Latin1_General_BIN2,
              u.name COLLATE Latin1_General_BIN2
     FOR JSON PATH) AS [unrepresented]
FOR JSON PATH, WITHOUT_ARRAY_WRAPPER;
