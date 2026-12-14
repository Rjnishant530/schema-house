# Tool-parity dumps (KTD13)

Each migration-tool fixture below has a `tool-schema.sql` at its root: the
schema-only dump of a fresh database after the **real tool** applied the
fixture's migrations. `crates/sh-project/tests/tool_parity.rs` builds the
fixture with SchemaHouse, builds the dump as pasted DDL in the same engine,
and requires the two introspected `SchemaModel`s to be equal.

Recording is manual and is not part of CI. Each dump starts with a comment
header naming the tool, its version, the database image and the dump command.
All recordings were made on 2026-12-09 with Docker Engine 29.4.

## Databases

The databases are SchemaHouse's own pinned default images, so the tool and
SchemaHouse migrate the same server version:

- PostgreSQL: `postgres:17-alpine@sha256:f9cf3e1f0066f0eb0c48707d864f0ac5941e9ff454a072077d97a4d278d07d73` (17.12), user/database `app`.
- MySQL: `mysql:8.4@sha256:8c233bad33d520a7aae1c1e619c3a9775f4a1ba2d463d692fada04ec7f40be00` (8.4.13), database `shop`.
- SQLite: a fresh database file written by the tool.

Dump commands:

- PostgreSQL: `pg_dump -U app -d app --schema-only --no-owner --no-privileges --restrict-key=toolparity`
  (the fixed restrict key keeps the `\restrict` line stable between recordings).
- MySQL: `mysqldump --no-data --skip-dump-date shop`.
- SQLite: every non-null `sqlite_master.sql` in `rowid` order, each followed
  by `;`, which is what the `sqlite3` shell's `.schema` prints. Read with
  `better-sqlite3` (SQLite 3.54.1) in `node:22`.

The tool ran in its own container on a Docker network shared with the
database container; both were removed afterwards.

## Fixtures

| Fixture | Tool and version | How it ran | Values |
|---|---|---|---|
| `golang-migrate-postgres` | golang-migrate v4.18.1 | image `migrate/migrate:v4.18.1`: `migrate -path db/migrations -database postgres://... up` | none |
| `sqlx-sqlite` | sqlx-cli 0.8.6 | `cargo install sqlx-cli --version 0.8.6 --locked --no-default-features --features sqlite,rustls` in `rust:1-bookworm`; `sqlx database create`, then `sqlx migrate run --source migrations` | none |
| `prisma-postgres` | Prisma CLI 7.10.1 | `npm install prisma@7.10.1` in `node:22`; `prisma migrate deploy` with `DATABASE_URL` | none |
| `drizzle-journal-postgres` | drizzle-kit 0.31.11, drizzle-orm 0.45.4, `pg` | npm in `node:22`; `drizzle-kit migrate` with a config giving `dialect: "postgresql"`, `out: "./drizzle"` and the database URL | none |
| `drizzle-v1-sqlite` | drizzle-kit 1.0.0-beta.22, drizzle-orm 1.0.0-beta.22, `better-sqlite3` | npm in `node:22`; `drizzle-kit migrate` with a config giving `dialect: "sqlite"`, `out: "./drizzle"` and a fresh database file | none |
| `flyway-spring-postgres` | Flyway OSS 11.20.3 | image `flyway/flyway:11`: `flyway -locations=filesystem:src/main/resources/db/migration -placeholders.reporting_team=analytics migrate` | `tool-values.toml` (`reporting_team`) |
| `flyway-cli-mysql` | Flyway OSS 11.20.3 | image `flyway/flyway:11`: `flyway -configFiles=flyway.toml -url=jdbc:mysql://...?allowPublicKeyRetrieval=true&useSSL=false migrate` (locations and `table_prefix` from `flyway.toml`) | none (defined in `flyway.toml`) |
| `flyway-schemas-postgres` | Flyway OSS 11.20.3 | image `flyway/flyway:11`: `flyway -configFiles=flyway.toml -url=jdbc:postgresql://... migrate` (`schemas`, `defaultSchema`, locations from `flyway.toml`) | none |
| `atlas-postgres` | Atlas v1.4.5-562f112-canary | image `arigaio/atlas:latest`: `atlas migrate apply --dir file://migrations --url postgres://...?sslmode=disable` (no schema-bound URL) | none |
| `diesel-postgres` | diesel_cli 2.4.1 | `cargo install diesel_cli --version 2.4.1 --locked --no-default-features --features postgres` in `rust:1-bookworm`; `diesel migration run` | none |

Only the URL on the command line differed from the fixture's committed
configuration: the committed URLs and credentials are dummies.

`goose-postgres` has no dump yet: installing the goose CLI in a container
was blocked on the recording machine. To add it, run goose v3
(`goose -dir db/migrations postgres <url> up`, no `AUDIT_*` environment, so
the `ENVSUB` defaults apply) against the PostgreSQL image above, dump with
the command above, and add the fixture to `FIXTURES` in the test.

### `tool-values.toml`

A fixture whose migrations use placeholders the repo does not define commits
a `tool-values.toml` beside its dump: a flat table of string values. The same
values were passed to the tool when recording, and the harness passes them to
the SchemaHouse build as local values. Without the file that build fails with
`NeedsValues`.

## What the harness drops before comparing

Only from the tool side, and only what the tool creates for itself:

- Bookkeeping tables, in any schema: `schema_migrations` (golang-migrate),
  `_sqlx_migrations` (sqlx), `goose_db_version`, `_prisma_migrations`,
  `__drizzle_migrations`, `flyway_schema_history`, `atlas_schema_revisions`,
  `__diesel_schema_migrations`, with any object attached to them.
- Bookkeeping schemas and everything in them: `drizzle` (Drizzle on
  PostgreSQL) and `atlas_schema_revisions` (Atlas without a schema-bound URL).
- For SQLite dumps, the `CREATE TABLE sqlite_sequence(name,seq);` statement is
  removed before replay: SQLite refuses to create that table and creates it
  itself for `AUTOINCREMENT` tables.

Everything else, including functions, triggers, comments and views, must be
equal. The harness also runs the parse-only build of each fixture: it must
replay the same unit ids in the same order as the executed build and produce
the same tables (R14).

## Running

```sh
# SQLite fixtures and the harness checks (no Docker):
cargo test -p sh-project -j 4 --test tool_parity
# Server fixtures as well:
SCHEMAHOUSE_DOCKER_TESTS=1 cargo test -p sh-project -j 4 --test tool_parity -- --include-ignored
```
