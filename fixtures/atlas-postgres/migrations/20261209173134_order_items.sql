-- Modify "orders" table
ALTER TABLE "orders" ADD COLUMN "shipped_at" timestamptz NULL;
-- Create "order_items" table
CREATE TABLE "order_items" (
  "order_id" bigint NOT NULL,
  "sku" text NOT NULL,
  "quantity" integer NOT NULL,
  PRIMARY KEY ("order_id", "sku"),
  CONSTRAINT "order_items_order_id_fkey" FOREIGN KEY ("order_id") REFERENCES "orders" ("id") ON UPDATE NO ACTION ON DELETE CASCADE,
  CONSTRAINT "order_items_quantity_check" CHECK (quantity > 0)
);
