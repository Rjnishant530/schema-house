CREATE OR REPLACE VIEW order_totals AS
SELECT u.id AS user_id, u.email, COALESCE(SUM(o.total_cents), 0) AS total_cents
FROM users u
LEFT JOIN orders o ON o.user_id = u.id
GROUP BY u.id, u.email;

COMMENT ON VIEW order_totals IS 'Owned by ${reporting_team}';
