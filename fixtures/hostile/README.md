Hostile inputs for the migration adapters (KTD17, R5).

Committed here: `unsupported-go/` (a Go migration next to SQL files) and
`down-migration/` (an up/down pair: refused as golang-migrate, never applied as plain SQL).

Generated at test time instead of committed (see crates/sh-sources/tests):
an oversized migration file, a non-UTF-8 file, CRLF/BOM copies, and
symlinks or junctions pointing outside the opened folder.
