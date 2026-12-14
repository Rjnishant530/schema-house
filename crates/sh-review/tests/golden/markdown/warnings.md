## Schema review

- **Base:** `main` (merge-base `a1b2c3d4e5f6`)
- **Head:** working copy of `feature/audit`

**Warning:** Base snapshot is stale: 1 migration at this commit is not in it; 2 migrations at this commit differ from it; migration settings differ

**Warning:** Base snapshot freshness not checked: `db/migrations/*.sql: **not** [read](x)`

**Warning:** 3 migrations not built yet; the review shows the last built schema

**Warning:** The two sides were produced differently (executed versus parse-only; introspector `pg-1` versus `pg-2`); some reported changes may come from that

**Warning:** Base file `schemahouse.toml` holds keys this version does not know; it was read for display only: `` schemahouse.toml: unknown key `tables."public"."a".shade` ``

**Warning:** Several merge-bases; the one with the lowest commit id is used

**Warning:** The repository is a shallow clone; the merge-base may not be where the branch started

**Summary**

- Tables: 1 added, 1 removed, 1 renamed, 0 changed

### → `public.accounts` (renamed from `public.users`, explicit)

- `Rename table public.users → public.accounts (explicit)`

### + `public.audit_log` (added)

- `Add table public.audit_log`

### - `public.legacy_sessions` (removed)

- `Remove table public.legacy_sessions`
