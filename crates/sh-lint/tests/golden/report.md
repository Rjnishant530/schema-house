## Schema checks (PostgreSQL)

7 open findings: 4 warnings, 3 info.

### Tables without a primary key (`no-primary-key`, warning)

- `` public."odd`name" ``: Table has no primary key.
- `public.orders`: Table has no primary key.

### Foreign keys without an index (`fk-without-index`, warning)

- `public.orders`: Foreign key (customer_id) to public.customers has no index on its columns.

### Foreign keys with mismatched types (`fk-type-mismatch`, warning)

- `public.orders`: Foreign key to public.customers has mismatched types: customer_id integer references id bigint.

### Redundant indexes (`redundant-index`, info)

- `public.accounts`: Index idx_tenant (tenant_id) is a prefix of the primary key (tenant_id, id).

### Isolated tables (`isolated-table`, info)

- `public.accounts`: Table has no foreign key to or from any other table.
- `` public."odd`name" ``: Table has no foreign key to or from any other table.
