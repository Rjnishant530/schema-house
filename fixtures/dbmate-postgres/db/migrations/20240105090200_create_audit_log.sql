-- migrate:up
-- A quoted, mixed-case table: "AuditLog" and auditlog are different tables.
CREATE TABLE "AuditLog" (
    "Id" bigserial PRIMARY KEY,
    "UserId" bigint REFERENCES users (id) ON DELETE SET NULL,
    "Action" text NOT NULL,
    "Payload" jsonb NOT NULL DEFAULT '{}'::jsonb,
    "LoggedAt" timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX "AuditLog_UserId_idx" ON "AuditLog" USING btree ("UserId", "LoggedAt" DESC);

-- migrate:down
DROP TABLE "AuditLog";
