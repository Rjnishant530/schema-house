-- CREATE VIEW and CREATE PROCEDURE must each start a batch.
CREATE VIEW sales.order_totals AS
SELECT user_id, SUM(total) AS total
FROM sales.orders
GROUP BY user_id;
GO
CREATE PROCEDURE sales.touch_order @id BIGINT AS
BEGIN
    SET NOCOUNT ON;
    UPDATE sales.orders SET placed_at = SYSUTCDATETIME() WHERE id = @id;
END
GO
CREATE SEQUENCE sales.invoice_numbers AS BIGINT START WITH 1000;
GO
