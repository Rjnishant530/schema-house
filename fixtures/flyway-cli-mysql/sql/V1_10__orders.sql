CREATE TABLE ${table_prefix}orders (
    id BIGINT AUTO_INCREMENT PRIMARY KEY,
    customer_id BIGINT NOT NULL,
    product_id BIGINT NOT NULL,
    CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES ${table_prefix}customers (id),
    CONSTRAINT fk_orders_product FOREIGN KEY (product_id) REFERENCES ${table_prefix}products (id)
) ENGINE=InnoDB;
