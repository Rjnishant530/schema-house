-- migrate:up
DELIMITER //
CREATE TRIGGER products_touch_updated_at
BEFORE UPDATE ON products
FOR EACH ROW
BEGIN
    SET NEW.updated_at = NOW();
END//

CREATE PROCEDURE archive_retired_products()
BEGIN
    DELETE FROM products WHERE status = 'retired';
END//
DELIMITER ;

-- migrate:down
DROP PROCEDURE archive_retired_products;
DROP TRIGGER products_touch_updated_at;
