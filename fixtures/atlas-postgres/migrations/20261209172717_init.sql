-- Create enum type "order_status"
CREATE TYPE "order_status" AS ENUM ('pending', 'paid', 'shipped');
-- Create "users" table
CREATE TABLE "users" (
  "id" bigserial NOT NULL,
  "email" text NOT NULL,
  "created_at" timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY ("id"),
  CONSTRAINT "users_email_key" UNIQUE ("email")
);
-- Create "orders" table
CREATE TABLE "orders" (
  "id" bigserial NOT NULL,
  "user_id" bigint NOT NULL,
  "status" "order_status" NOT NULL DEFAULT 'pending',
  "total" numeric(10,2) NOT NULL,
  PRIMARY KEY ("id"),
  CONSTRAINT "orders_user_id_fkey" FOREIGN KEY ("user_id") REFERENCES "users" ("id") ON UPDATE NO ACTION ON DELETE CASCADE
);
