CREATE OR REPLACE VIEW order_totals AS
SELECT customer_id, SUM(total) AS total
FROM orders
GROUP BY customer_id;

CREATE SEQUENCE invoice_numbers START WITH 1000;

CREATE OR REPLACE PROCEDURE touch_order (p_id IN NUMBER) AS
BEGIN
    UPDATE orders SET placed_at = SYSDATE WHERE id = p_id;
END;
/
