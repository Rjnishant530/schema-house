-- MySQL golden fixture (mysqldump-style header, backticks, AUTO_INCREMENT).
SET NAMES utf8mb4;
/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
DROP TABLE IF EXISTS `users`;
CREATE TABLE `users` (
  `id` int unsigned NOT NULL AUTO_INCREMENT,
  `Email` varchar(255) NOT NULL COMMENT 'login',
  `status` enum('active','disabled') DEFAULT 'active',
  PRIMARY KEY (`id`),
  UNIQUE KEY `users_email_uq` (`Email`),
  KEY `idx_status` (`status`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT='app users';

CREATE TABLE posts (
  id bigint NOT NULL AUTO_INCREMENT PRIMARY KEY,
  user_id int unsigned NOT NULL,
  title varchar(200),
  body text,
  FULLTEXT KEY ft_body (body),
  CONSTRAINT fk_posts_user FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE
);
ALTER TABLE posts ADD COLUMN slug varchar(200) AFTER title;
ALTER TABLE posts MODIFY COLUMN title varchar(250) NOT NULL;
ALTER TABLE posts CHANGE COLUMN body content mediumtext;
CREATE INDEX idx_posts_slug ON posts (slug);
RENAME TABLE posts TO articles;

DELIMITER ;;
CREATE TRIGGER trg BEFORE INSERT ON users FOR EACH ROW BEGIN SET NEW.status = 'active'; END ;;
DELIMITER ;

CREATE VIEW active_users AS SELECT id, `Email` FROM users WHERE status = 'active';
INSERT INTO users (Email) VALUES ('x@example.com');
