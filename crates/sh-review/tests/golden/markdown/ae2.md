## Schema review

- **Base:** `trunk` (merge-base `a1b2c3d4e5f6`)
- **Head:** working copy of `feature/audit`

**Summary**

- Tables: 1 added, 1 removed, 1 renamed, 0 changed

### → `public.accounts` (renamed from `public.users`, explicit)

- `Rename table public.users → public.accounts (explicit)`

### + `public.audit_log` (added)

- `Add table public.audit_log`

### - `public.legacy_sessions` (removed)

- `Remove table public.legacy_sessions`
