# SchemaHouse

A native desktop app (macOS and Windows) that turns the migrations folder in your
git repo into an accurate, arrangeable ER diagram. It replays the migrations into
a throwaway Docker database (SQLite runs in-process), introspects the result, and
saves the diagram next to your code so every teammate sees the same layout.

It also opens `.dbml` files as live diagrams that follow the file as it changes,
exports any diagram as DBML, and writes a `schemahouse.dbml` copy of each
project's schema next to its snapshot so other DBML tools can read it.

## Migration formats

SchemaHouse recognizes a folder's migration tool before reading it. A folder
in a supported format is replayed the way its tool migrates a fresh, empty
database: up migrations only, in the tool's order, with the tool's
transaction settings. Down, undo and rollback scripts never run.

| Format | Recognized by | Applies |
|---|---|---|
| dbmate | `-- migrate:up` sections in `<version>_<name>.sql` files | up sections in version order; `db/schema.sql` for parse-only |
| golang-migrate / sqlx up/down | `<version>_<name>.up.sql` and `.down.sql` files | `.up.sql` files in version order |
| goose | `-- +goose Up` annotations | up sections in version order; `NO TRANSACTION`, `ENVSUB` defaults |
| Prisma (7 and earlier) | `migration_lock.toml` beside `<timestamp>_<name>/migration.sql` | each `migration.sql` in folder order |
| Drizzle | `meta/_journal.json`, or `<timestamp>_<name>/` folders with `migration.sql` and `snapshot.json` | journal order, or folder order |
| Flyway | `flyway.toml` / `flyway.conf`, or `V<version>__<desc>.sql` names; Spring Boot's `src/main/resources/db/migration` is found from the repo root | versioned scripts, then repeatable `R__` scripts, plus once-per-migrate callbacks; placeholders rendered |
| Atlas | `atlas.sum` | `.sql` files in lexical order, honoring `atlas:txmode` and `atlas:delimiter` |
| Diesel | `diesel.toml`, or `<version>_<name>/up.sql` folders | each `up.sql` in folder order; `run_in_transaction` honored |
| Plain SQL | a folder of `.sql` files no tool claims (sqlx's single-file layout included) | every `.sql` file in natural order |

Placeholder values the repo does not define (Flyway `${name}`, goose
`${NAME}` without a default) are asked for once per migrations folder and kept
in local preferences, never in the repo.

These are recognized and **refused by name**; nothing is built from them and
they are never read as plain SQL:

- SQL migrations SchemaHouse cannot read yet: Sqitch, Liquibase, refinery,
  SQLDelight.
- Prisma 8 (`migration.ts` / `ops.json` migrations).
- Code-based migrations, which SchemaHouse never runs: Rails, Django,
  Alembic, Laravel, Entity Framework Core, Ecto, and numbered JavaScript or
  TypeScript migrations. A goose folder with a `.go` migration is refused as a
  whole.
- A supported tool configured for a database SchemaHouse cannot run (Prisma
  `mongodb`, Drizzle `singlestore` or `gel`, a Flyway JDBC URL for H2, DB2,
  Snowflake and similar), and a Flyway configuration with more than one
  migrations location.

SchemaHouse writes `schemahouse.toml`, `schemahouse.snapshot.json` and
`schemahouse.dbml` into the migrations folder for every format. Each tool
ignores them there: none of them is a `.sql` file or a folder. For a Spring
Boot Flyway project they sit in `src/main/resources/db/migration` and are
packaged into the application jar; Flyway only reads `.sql` scripts there, so
they are harmless to it.

Every supported format is checked against its real tool: the fixtures'
`tool-schema.sql` dumps are compared with SchemaHouse's build in
`crates/sh-project/tests/tool_parity.rs` (see
[`fixtures/tool-parity/README.md`](fixtures/tool-parity/README.md)).

Pure Rust, built on [egui/eframe](https://github.com/emilk/egui).

## Focus, paths and viewpoints

On a large schema you can look at only the tables that matter:

- **Focus on a table** shows it with every table within 1 to 3 foreign-key
  hops, in either or both directions, on a temporary canvas. Tables can be
  excluded, and a focus that would hold more than 150 tables asks first.
- **Find path** lists the shortest foreign-key paths between two tables (up to
  10), each step with its join columns, and can avoid tables you mark.
- **Viewpoints** are named table subsets with their own table positions. Save
  a focus or path as one, or create one from the selection. Colour, collapse
  and notes stay shared with the whole diagram; moving tables in a viewpoint
  never moves them anywhere else.

A focus or path is never saved. SVG and PNG export offer the current focus,
path or viewpoint; SQL and DBML export are always the whole schema.

Viewpoints are committed in `schemahouse.toml`, one block per viewpoint and
one per member table, so changes to different viewpoints, or to different
tables of one viewpoint, merge cleanly in git:

```toml
[viewpoints."billing-3f9a"]
name = "Billing"
viewpoint = true

[viewpoints."billing-3f9a".tables."public"."invoices"]
x = 120
y = 40
member = true
```

The id (`billing-3f9a`) never changes; renaming edits only `name`. A file
without viewpoints is written exactly as before. Builds older than viewpoints
refuse a file that has them.

## Command-line tool and shareable viewer

`schemahouse-cli` is a separate headless binary (Linux, macOS and Windows) for
CI. It keeps a diagram created in the app current and exports it, including as
a single-file HTML viewer that anyone can open in a browser:

```sh
schemahouse-cli check db/migrations    # exit 1 when the diagram is stale
schemahouse-cli build db/migrations    # replay new migrations, update the three files
schemahouse-cli export db/migrations --format html --output viewer.html
```

The viewer contains the full schema and its comments; do not host it publicly
unless the schema is meant to be public. Installation, every flag and exit
code, and copy-paste GitHub Actions workflows are in [`docs/cli.md`](docs/cli.md).

## Layout

| Path | Purpose |
|---|---|
| `src/` | The app: thin launcher (`main.rs`), `app/` (shell, state, dialogs), `canvas/` (ER canvas) |
| `crates/sh-model` | Schema model, diagram document, serializers, diff, reconcile |
| `crates/sh-geometry` | Table rects, anchors, edge routes, text metrics |
| `crates/sh-sources` | Migration-format adapters (dbmate, golang-migrate / sqlx up/down, goose, Prisma, Drizzle, Flyway, Atlas, Diesel, plain SQL), dialect inference |
| `crates/sh-ddl` | `sqlparser`-based parse-only DDL replay |
| `crates/sh-engine` | Docker runtime (bollard), sandboxing, dialect drivers, catalog queries |
| `crates/sh-project` | Open, build, watch, drift, conflicts, persistence |
| `crates/sh-layout` | Auto-layout and free-space placement |
| `crates/sh-ai` | Local AI CLI adapters |
| `crates/sh-export` | SVG, PNG and SQL export |
| `crates/sh-dbml` | DBML parser and emitter |
| `crates/sh-pipeline` | Build-and-apply, status and export shared by the app and the CLI |
| `crates/sh-cli` | `schemahouse-cli`, the headless command-line tool (no egui) |

Library crates never depend on egui.

## Development

The toolchain is pinned in `rust-toolchain.toml` (Rust 1.96).

```sh
cargo run                                              # launch the app
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny --workspace check licenses bans             # cargo install --locked cargo-deny
```

Docker integration tests are ignored by default. With Docker running:

```sh
SCHEMAHOUSE_DOCKER_TESTS=1 cargo test --workspace -- --ignored
```

## Clean-room policy

SchemaHouse is open source under the MIT License (see [`LICENSE`](LICENSE)) and contains no ChartDB code,
queries, strings or assets. Read [`docs/clean-room.md`](docs/clean-room.md)
before contributing.
