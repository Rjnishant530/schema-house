-- migrate:up
CREATE FUNCTION set_display_name() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    -- Semicolons and quotes inside a dollar-quoted body; GRANT ... TO nobody;
    IF NEW.display_name IS NULL THEN
        NEW.display_name := split_part(NEW.email, '@', 1);
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER users_set_display_name
    BEFORE INSERT ON users
    FOR EACH ROW EXECUTE FUNCTION set_display_name();

CREATE VIEW sales.order_totals AS
SELECT o.id AS order_id, o.user_id, sum(i.line_total) AS total
FROM sales.orders o
JOIN sales.order_items i ON i.order_id = o.id
GROUP BY o.id, o.user_id;

CREATE MATERIALIZED VIEW sales.daily_revenue AS
SELECT date_trunc('day', placed_at) AS day, sum(total) AS revenue
FROM sales.orders
WHERE status <> 'cancelled'
GROUP BY 1;

CREATE UNIQUE INDEX daily_revenue_day_idx ON sales.daily_revenue (day);

-- migrate:down
DROP MATERIALIZED VIEW sales.daily_revenue;
DROP VIEW sales.order_totals;
DROP TRIGGER users_set_display_name ON users;
DROP FUNCTION set_display_name();
