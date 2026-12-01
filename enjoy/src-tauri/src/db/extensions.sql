-- Tables the Rust app owns, outside the Sequelize migrations (ADR-030). Every statement is
-- IF NOT EXISTS: this file runs on every open, for new and existing databases alike.
CREATE TABLE IF NOT EXISTS `collections` (
  `id` UUID NOT NULL PRIMARY KEY,
  `kind` VARCHAR(255) NOT NULL,
  `name` VARCHAR(255) NOT NULL,
  `created_at` DATETIME NOT NULL,
  `updated_at` DATETIME NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS `collections_kind_name` ON `collections` (`kind`, `name`);
CREATE TABLE IF NOT EXISTS `collection_items` (
  `collection_id` UUID NOT NULL,
  `target_id` UUID NOT NULL,
  `position` INTEGER NOT NULL,
  `created_at` DATETIME NOT NULL,
  PRIMARY KEY (`collection_id`, `target_id`)
);
CREATE INDEX IF NOT EXISTS `collection_items_target` ON `collection_items` (`target_id`);
-- The language each saved word belongs to, as its primary subtag (`en`, `zh`), so the
-- Vocabulary page lists one learning language at a time (ADR-033).
CREATE TABLE IF NOT EXISTS `local_meaning_languages` (
  `meaning_id` VARCHAR(255) NOT NULL PRIMARY KEY,
  `profile_id` VARCHAR(255) NOT NULL,
  `language` VARCHAR(255) NOT NULL
);
CREATE INDEX IF NOT EXISTS `local_meaning_languages_language` ON `local_meaning_languages` (`profile_id`, `language`);
