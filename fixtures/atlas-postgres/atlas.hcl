# Migrations generated with `atlas migrate diff` (Atlas v1.4.5, arigaio/atlas
# image) against PostgreSQL 17 on 2026-12-09. The `orders_user_index` and
# `keep_created_at` files were written by hand, then `atlas migrate hash`.
# The url's credentials are dummies.
env "local" {
  url = "postgres://app:secret@localhost:5432/app?sslmode=disable"
  dev = "docker://postgres/17/dev"
  migration {
    dir = "file://migrations"
  }
}
