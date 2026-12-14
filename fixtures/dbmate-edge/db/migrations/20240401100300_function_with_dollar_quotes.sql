-- migrate:up
CREATE FUNCTION archive_event(p_id integer) RETURNS void
LANGUAGE plpgsql AS $body$
BEGIN
    -- 'GRANT x TO y;' in a body must not be mistaken for a statement.
    INSERT INTO archive.events (id, happened_at) VALUES (p_id, now());
    DELETE FROM public.events WHERE id = p_id;
END;
$body$;

-- migrate:down
DROP FUNCTION archive_event(integer);
