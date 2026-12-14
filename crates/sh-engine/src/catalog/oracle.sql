-- SchemaHouse Oracle catalog query (U9), run by SQL*Plus. Builds ONE JSON
-- document (JSON_OBJECT / JSON_ARRAYAGG ... RETURNING CLOB, every list
-- ordered) and prints it as framed chunks, one per row: `|<chunk>|`. The
-- frame keeps SQL*Plus from trimming or wrapping anything; the driver
-- strips it and concatenates the chunks (KTD5 sqlplus guardrails).
--
-- Authored from the Oracle Database 23ai documentation (KTD2 clean room):
--   Static data dictionary views .. https://docs.oracle.com/en/database/oracle/oracle-database/23/refrn/static-data-dictionary-views.html
--     DBA_USERS, DBA_TABLES, DBA_VIEWS, DBA_MVIEWS, DBA_MVIEW_LOGS, DBA_TAB_COLS,
--     DBA_TAB_IDENTITY_COLS, DBA_TAB_COMMENTS, DBA_COL_COMMENTS, DBA_MVIEW_COMMENTS,
--     DBA_CONSTRAINTS, DBA_CONS_COLUMNS, DBA_INDEXES, DBA_IND_COLUMNS,
--     DBA_IND_EXPRESSIONS, DBA_OBJECTS, DBA_TRIGGERS, DBA_TAB_PARTITIONS
--   SQL/JSON generation ........... https://docs.oracle.com/en/database/oracle/oracle-database/23/adjsn/generation.html
--   WITH plsql_declarations ....... https://docs.oracle.com/en/database/oracle/oracle-database/23/sqlrf/SELECT.html
--   DBMS_LOB.SUBSTR ............... https://docs.oracle.com/en/database/oracle/oracle-database/23/arpls/DBMS_LOB.html
--   SQL*Plus SET .................. https://docs.oracle.com/en/database/oracle/oracle-database/23/sqpug/SET-system-variable-summary.html
--
-- LONG dictionary columns (defaults, view text, index expressions, MV
-- queries) are read through WITH-clause PL/SQL functions, which can fetch a
-- LONG into a PL/SQL variable (up to 32,760 bytes).
--
-- Scope: users that Oracle does not maintain (ORACLE_MAINTAINED = 'N'),
-- except PDBADMIN. Constraint names Oracle generated (SYS_C...) are emitted
-- as null so builds are deterministic.
WHENEVER SQLERROR EXIT FAILURE
WHENEVER OSERROR EXIT FAILURE
SET ECHO OFF
SET FEEDBACK OFF
SET HEADING OFF
SET VERIFY OFF
SET DEFINE OFF
SET PAGESIZE 0
SET LINESIZE 32767
SET LONG 2000000000
SET LONGCHUNKSIZE 32767
SET TRIMOUT ON
SET TRIMSPOOL ON
SET TAB OFF
SET SERVEROUTPUT OFF
ALTER SESSION SET NLS_SORT = BINARY;
ALTER SESSION SET NLS_COMP = BINARY;
WITH
FUNCTION sh_col_default(p_owner VARCHAR2, p_table VARCHAR2, p_column VARCHAR2) RETURN CLOB IS
    v LONG;
BEGIN
    SELECT c.data_default INTO v FROM dba_tab_cols c
    WHERE c.owner = p_owner AND c.table_name = p_table AND c.column_name = p_column;
    RETURN RTRIM(v, ' ' || CHR(10) || CHR(13));
EXCEPTION WHEN OTHERS THEN RETURN NULL;
END;
FUNCTION sh_view_text(p_owner VARCHAR2, p_view VARCHAR2) RETURN CLOB IS
    v LONG;
BEGIN
    SELECT w.text INTO v FROM dba_views w WHERE w.owner = p_owner AND w.view_name = p_view;
    RETURN v;
EXCEPTION WHEN OTHERS THEN RETURN NULL;
END;
FUNCTION sh_mview_query(p_owner VARCHAR2, p_mview VARCHAR2) RETURN CLOB IS
    v LONG;
BEGIN
    SELECT m.query INTO v FROM dba_mviews m WHERE m.owner = p_owner AND m.mview_name = p_mview;
    RETURN v;
EXCEPTION WHEN OTHERS THEN RETURN NULL;
END;
FUNCTION sh_ind_expr(p_owner VARCHAR2, p_index VARCHAR2, p_pos NUMBER) RETURN CLOB IS
    v LONG;
BEGIN
    SELECT e.column_expression INTO v FROM dba_ind_expressions e
    WHERE e.index_owner = p_owner AND e.index_name = p_index AND e.column_position = p_pos;
    RETURN v;
EXCEPTION WHEN OTHERS THEN RETURN NULL;
END;
sh_users AS (
    SELECT u.username
    FROM dba_users u
    WHERE u.oracle_maintained = 'N' AND u.username <> 'PDBADMIN'
),
sh_rels AS (
    SELECT t.owner, t.table_name AS name, 'table' AS kind
    FROM dba_tables t
    JOIN sh_users su ON su.username = t.owner
    WHERE t.nested = 'NO' AND t.secondary = 'N' AND t.dropped = 'NO'
      AND (t.iot_type IS NULL OR t.iot_type = 'IOT')
      AND NOT EXISTS (SELECT 1 FROM dba_mviews m
                      WHERE m.owner = t.owner AND m.container_name = t.table_name)
      AND NOT EXISTS (SELECT 1 FROM dba_mview_logs l
                      WHERE l.log_owner = t.owner AND l.log_table = t.table_name)
    UNION ALL
    SELECT v.owner, v.view_name, 'view'
    FROM dba_views v
    JOIN sh_users su ON su.username = v.owner
    UNION ALL
    SELECT m.owner, m.mview_name, 'materialized_view'
    FROM dba_mviews m
    JOIN sh_users su ON su.username = m.owner
),
sh_cons AS (
    SELECT c.owner, c.table_name, c.constraint_name, c.constraint_type, c.generated,
           c.search_condition_vc, c.delete_rule, c.r_owner, c.r_constraint_name,
           c.index_owner, c.index_name
    FROM dba_constraints c
    JOIN sh_users su ON su.username = c.owner
    WHERE c.constraint_type IN ('P', 'U', 'R', 'C')
      AND c.table_name NOT LIKE 'BIN$%'
),
sh_unrep AS (
    SELECT LOWER(o.object_type) AS kind, o.owner AS schema_name, o.object_name AS name,
           tr.table_owner AS table_schema, tr.table_name AS table_name,
           CASE WHEN tr.trigger_name IS NOT NULL
                THEN tr.trigger_type || ' ' || tr.triggering_event END AS detail
    FROM dba_objects o
    JOIN sh_users su ON su.username = o.owner
    LEFT JOIN dba_triggers tr ON o.object_type = 'TRIGGER'
                             AND tr.owner = o.owner AND tr.trigger_name = o.object_name
    WHERE o.object_type IN ('PROCEDURE', 'FUNCTION', 'PACKAGE', 'TYPE', 'SYNONYM',
                            'SEQUENCE', 'TRIGGER')
      AND NOT (o.object_type = 'SEQUENCE' AND o.object_name LIKE 'ISEQ$$\_%' ESCAPE '\')
      AND o.object_name NOT LIKE 'BIN$%'
    UNION ALL
    SELECT 'partition', p.table_owner, p.partition_name, p.table_owner, p.table_name, NULL
    FROM dba_tab_partitions p
    JOIN sh_users su ON su.username = p.table_owner
),
sh_doc AS (
    SELECT /*+ MATERIALIZE */ JSON_OBJECT(
        'schemas' VALUE (
            SELECT JSON_ARRAYAGG(su.username ORDER BY su.username RETURNING CLOB)
            FROM sh_users su) FORMAT JSON,
        'tables' VALUE (
            SELECT JSON_ARRAYAGG(JSON_OBJECT(
                'schema' VALUE r.owner,
                'name' VALUE r.name,
                'kind' VALUE r.kind,
                'comment' VALUE CASE r.kind
                    WHEN 'materialized_view' THEN (
                        SELECT mc.comments FROM dba_mview_comments mc
                        WHERE mc.owner = r.owner AND mc.mview_name = r.name)
                    ELSE (
                        SELECT tc.comments FROM dba_tab_comments tc
                        WHERE tc.owner = r.owner AND tc.table_name = r.name) END,
                'view_definition' VALUE CASE r.kind
                    WHEN 'view' THEN sh_view_text(r.owner, r.name)
                    WHEN 'materialized_view' THEN sh_mview_query(r.owner, r.name) END,
                'columns' VALUE (
                    SELECT JSON_ARRAYAGG(JSON_OBJECT(
                        'name' VALUE c.column_name,
                        'data_type' VALUE CASE
                            WHEN c.data_type IN ('VARCHAR2', 'CHAR') THEN
                                c.data_type || '(' || c.char_length
                                || CASE c.char_used WHEN 'C' THEN ' CHAR' END || ')'
                            WHEN c.data_type IN ('NVARCHAR2', 'NCHAR') THEN
                                c.data_type || '(' || c.char_length || ')'
                            WHEN c.data_type = 'NUMBER' THEN
                                CASE
                                    WHEN c.data_precision IS NULL AND c.data_scale IS NULL
                                        THEN 'NUMBER'
                                    WHEN c.data_precision IS NULL
                                        THEN 'NUMBER(*,' || c.data_scale || ')'
                                    WHEN c.data_scale = 0
                                        THEN 'NUMBER(' || c.data_precision || ')'
                                    ELSE 'NUMBER(' || c.data_precision || ',' || c.data_scale || ')'
                                END
                            WHEN c.data_type = 'FLOAT' THEN 'FLOAT(' || c.data_precision || ')'
                            WHEN c.data_type = 'RAW' THEN 'RAW(' || c.data_length || ')'
                            WHEN c.data_type_owner IS NOT NULL AND c.data_type_owner <> 'SYS'
                                AND c.data_type_owner <> 'PUBLIC'
                                THEN c.data_type_owner || '.' || c.data_type
                            ELSE c.data_type
                        END,
                        'nullable' VALUE CASE c.nullable WHEN 'N' THEN 'false' ELSE 'true' END
                            FORMAT JSON,
                        'default' VALUE CASE
                            WHEN c.virtual_column = 'NO' AND ic.generation_type IS NULL
                                 AND c.default_length > 0
                            THEN sh_col_default(c.owner, c.table_name, c.column_name) END,
                        'generated' VALUE CASE WHEN c.virtual_column = 'YES'
                            THEN sh_col_default(c.owner, c.table_name, c.column_name) END,
                        'identity' VALUE ic.generation_type,
                        'comment' VALUE cc.comments
                        RETURNING CLOB)
                        ORDER BY c.column_id RETURNING CLOB)
                    FROM dba_tab_cols c
                    LEFT JOIN dba_tab_identity_cols ic
                           ON ic.owner = c.owner AND ic.table_name = c.table_name
                          AND ic.column_name = c.column_name
                    LEFT JOIN dba_col_comments cc
                           ON cc.owner = c.owner AND cc.table_name = c.table_name
                          AND cc.column_name = c.column_name
                    WHERE c.owner = r.owner AND c.table_name = r.name
                      AND c.hidden_column = 'NO' AND c.user_generated = 'YES') FORMAT JSON,
                'constraints' VALUE (
                    SELECT JSON_ARRAYAGG(JSON_OBJECT(
                        'name' VALUE CASE WHEN k.generated = 'USER NAME' THEN k.constraint_name END,
                        'type' VALUE k.constraint_type,
                        'expression' VALUE CASE k.constraint_type
                            WHEN 'C' THEN k.search_condition_vc END,
                        'on_delete' VALUE CASE k.constraint_type WHEN 'R' THEN k.delete_rule END,
                        'ref_schema' VALUE rk.owner,
                        'ref_table' VALUE rk.table_name,
                        'columns' VALUE (
                            SELECT JSON_ARRAYAGG(kc.column_name ORDER BY kc.position RETURNING CLOB)
                            FROM dba_cons_columns kc
                            WHERE kc.owner = k.owner AND kc.constraint_name = k.constraint_name
                              AND kc.table_name = k.table_name) FORMAT JSON,
                        'ref_columns' VALUE (
                            SELECT JSON_ARRAYAGG(rc.column_name ORDER BY rc.position RETURNING CLOB)
                            FROM dba_cons_columns rc
                            WHERE rc.owner = rk.owner AND rc.constraint_name = rk.constraint_name
                              AND rc.table_name = rk.table_name) FORMAT JSON
                        RETURNING CLOB)
                        ORDER BY k.constraint_type, k.constraint_name RETURNING CLOB)
                    FROM sh_cons k
                    LEFT JOIN dba_constraints rk
                           ON k.constraint_type = 'R' AND rk.owner = k.r_owner
                          AND rk.constraint_name = k.r_constraint_name
                    WHERE k.owner = r.owner AND k.table_name = r.name
                      AND NOT (k.constraint_type = 'C' AND EXISTS (
                          SELECT 1 FROM dba_cons_columns nc
                          WHERE nc.owner = k.owner AND nc.constraint_name = k.constraint_name
                            AND nc.table_name = k.table_name
                            AND k.search_condition_vc = '"' || nc.column_name || '" IS NOT NULL'))
                ) FORMAT JSON,
                'indexes' VALUE (
                    SELECT JSON_ARRAYAGG(JSON_OBJECT(
                        'name' VALUE i.index_name,
                        'unique' VALUE CASE i.uniqueness WHEN 'UNIQUE' THEN 'true' ELSE 'false' END
                            FORMAT JSON,
                        'method' VALUE i.index_type,
                        'columns' VALUE (
                            SELECT JSON_ARRAYAGG(
                                CASE WHEN e.column_position IS NOT NULL
                                     THEN sh_ind_expr(i.owner, i.index_name, ixc.column_position)
                                     ELSE TO_CLOB(ixc.column_name) END
                                || CASE ixc.descend WHEN 'DESC' THEN ' DESC' END
                                ORDER BY ixc.column_position RETURNING CLOB)
                            FROM dba_ind_columns ixc
                            LEFT JOIN dba_ind_expressions e
                                   ON e.index_owner = ixc.index_owner
                                  AND e.index_name = ixc.index_name
                                  AND e.column_position = ixc.column_position
                            WHERE ixc.index_owner = i.owner AND ixc.index_name = i.index_name)
                            FORMAT JSON
                        RETURNING CLOB)
                        ORDER BY i.index_name RETURNING CLOB)
                    FROM dba_indexes i
                    WHERE i.table_owner = r.owner AND i.table_name = r.name
                      AND i.index_type NOT IN ('LOB', 'IOT - TOP', 'CLUSTER')
                      AND i.index_name NOT LIKE 'BIN$%'
                      AND NOT EXISTS (
                          SELECT 1 FROM dba_constraints pk
                          WHERE pk.owner = i.table_owner AND pk.table_name = i.table_name
                            AND pk.constraint_type IN ('P', 'U')
                            AND pk.index_owner = i.owner AND pk.index_name = i.index_name)
                ) FORMAT JSON
                RETURNING CLOB)
                ORDER BY r.owner, r.name RETURNING CLOB)
            FROM sh_rels r) FORMAT JSON,
        'unrepresented' VALUE (
            SELECT JSON_ARRAYAGG(JSON_OBJECT(
                'kind' VALUE u.kind,
                'schema' VALUE u.schema_name,
                'name' VALUE u.name,
                'table_schema' VALUE u.table_schema,
                'table_name' VALUE u.table_name,
                'detail' VALUE u.detail
                RETURNING CLOB)
                ORDER BY u.kind, u.schema_name, u.name, u.table_name RETURNING CLOB)
            FROM sh_unrep u) FORMAT JSON
        RETURNING CLOB) AS doc
    FROM dual
),
sh_chunks AS (
    SELECT LEVEL AS n
    FROM dual
    CONNECT BY LEVEL <= (SELECT CEIL(NVL(DBMS_LOB.GETLENGTH(d.doc), 0) / 998) FROM sh_doc d)
)
SELECT '|' || DBMS_LOB.SUBSTR(d.doc, 998, (k.n - 1) * 998 + 1) || '|'
FROM sh_doc d CROSS JOIN sh_chunks k
ORDER BY k.n
/
EXIT
