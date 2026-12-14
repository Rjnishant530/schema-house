-- Source DDL for the MySQL SQL-export round trip.
CREATE TABLE users (
  id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
  email VARCHAR(255) NOT NULL COMMENT 'login \\ backslash ''quote''',
  status ENUM('active','banned') NOT NULL DEFAULT 'active',
  `Order` INT,
  bio TEXT,
  PRIMARY KEY (id),
  UNIQUE KEY users_email_uq (email),
  FULLTEXT KEY users_bio_ft (bio)
) ENGINE=InnoDB COMMENT='People';

CREATE TABLE orders (
  id INT NOT NULL AUTO_INCREMENT PRIMARY KEY,
  user_id BIGINT UNSIGNED NOT NULL,
  total DECIMAL(12,2) NOT NULL DEFAULT 0.00,
  KEY orders_user_idx (user_id),
  CONSTRAINT orders_user_fk FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE,
  CONSTRAINT orders_total_chk CHECK (total >= 0)
);
CREATE UNIQUE INDEX orders_total_uq ON orders (total, user_id);

-- Cyclic foreign keys: a -> b -> a.
CREATE TABLE a (id INT PRIMARY KEY, b_id INT);
CREATE TABLE b (id INT PRIMARY KEY, a_id INT, CONSTRAINT b_a_fk FOREIGN KEY (a_id) REFERENCES a (id));
ALTER TABLE a ADD CONSTRAINT a_b_fk FOREIGN KEY (b_id) REFERENCES b (id);

CREATE VIEW big_orders AS SELECT id, total FROM orders WHERE total > 1000;
