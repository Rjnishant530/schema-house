-- migrate:up
CREATE TABLE categories (
    id INT NOT NULL AUTO_INCREMENT PRIMARY KEY,
    parent_id INT NULL,
    name VARCHAR(80) NOT NULL,
    CONSTRAINT categories_parent_fk FOREIGN KEY (parent_id)
        REFERENCES categories (id) ON DELETE SET NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;

CREATE TABLE products (
    id INT NOT NULL AUTO_INCREMENT PRIMARY KEY,
    category_id INT NOT NULL,
    sku CHAR(12) NOT NULL,
    name VARCHAR(200) NOT NULL,
    status ENUM('draft', 'active', 'retired') NOT NULL DEFAULT 'draft',
    price_cents INT NOT NULL,
    updated_at DATETIME NULL,
    CONSTRAINT products_sku_unique UNIQUE (sku),
    CONSTRAINT products_price_check CHECK (price_cents >= 0),
    CONSTRAINT products_category_fk FOREIGN KEY (category_id)
        REFERENCES categories (id) ON DELETE RESTRICT ON UPDATE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;

-- migrate:down
DROP TABLE products;
DROP TABLE categories;
