-- Round-trip source for DBML export (MySQL).
CREATE TABLE `members` (
  `id` BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
  `email` VARCHAR(190) NOT NULL,
  `nick` VARCHAR(40) DEFAULT 'guest',
  `level` ENUM('basic','gold') NOT NULL DEFAULT 'basic',
  PRIMARY KEY (`id`),
  UNIQUE KEY `members_email` (`email`)
) ENGINE=InnoDB COMMENT='Club members';
CREATE TABLE `visits` (
  `id` INT NOT NULL AUTO_INCREMENT,
  `member_id` BIGINT UNSIGNED NOT NULL,
  `visited_on` DATE NOT NULL,
  PRIMARY KEY (`id`),
  KEY `visits_member` (`member_id`, `visited_on`),
  CONSTRAINT `visits_member_fk` FOREIGN KEY (`member_id`) REFERENCES `members` (`id`) ON DELETE CASCADE
) ENGINE=InnoDB;
CREATE TABLE `tags` (
  `member_id` BIGINT UNSIGNED NOT NULL,
  `tag` VARCHAR(30) NOT NULL,
  PRIMARY KEY (`member_id`, `tag`),
  CONSTRAINT `tags_member_fk` FOREIGN KEY (`member_id`) REFERENCES `members` (`id`)
);
