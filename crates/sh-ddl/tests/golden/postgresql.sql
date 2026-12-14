-- PostgreSQL golden fixture: the statement kinds U16's SQL export emits,
-- plus the ALTER / DROP / RENAME replay paths.
CREATE SCHEMA app;
CREATE TYPE public.mood AS ENUM ('happy', 'sad');
CREATE TYPE app.address AS (street text, zip varchar(10));

CREATE TABLE public.users (
    id bigint GENERATED ALWAYS AS IDENTITY,
    email varchar(255) NOT NULL,
    "displayName" text DEFAULT 'anon',
    mood mood,
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT users_pkey PRIMARY KEY (id),
    CONSTRAINT users_email_key UNIQUE (email),
    CONSTRAINT users_email_check CHECK (email <> '')
);

CREATE TABLE app.orders (
    id serial PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES public.users (id) ON DELETE CASCADE,
    total numeric(10,2),
    note text
);

CREATE TABLE app.order_items (
    order_id integer NOT NULL,
    line integer NOT NULL,
    sku text,
    PRIMARY KEY (order_id, line)
);
ALTER TABLE app.order_items ADD CONSTRAINT order_items_order_fk
    FOREIGN KEY (order_id) REFERENCES app.orders (id) ON UPDATE RESTRICT;

CREATE UNIQUE INDEX users_lower_email_idx ON public.users USING btree (lower(email));
CREATE INDEX orders_user_idx ON app.orders (user_id, id DESC) WHERE total > 0;

COMMENT ON TABLE public.users IS 'People';
COMMENT ON COLUMN public.users.email IS 'Login';

ALTER TABLE app.orders ADD COLUMN status text NOT NULL DEFAULT 'new';
ALTER TABLE app.orders DROP COLUMN note;
ALTER TABLE app.orders ALTER COLUMN total SET NOT NULL;
ALTER TABLE app.orders RENAME COLUMN total TO amount;

CREATE VIEW app.big_orders AS
    SELECT o.id, o.amount, u.email
    FROM app.orders o JOIN public.users u ON u.id = o.user_id
    WHERE o.amount > 100;

CREATE FUNCTION public.touch() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  NEW.created_at := now();
  RETURN NEW;
END;
$$;
CREATE TRIGGER users_touch BEFORE UPDATE ON public.users
    FOR EACH ROW EXECUTE FUNCTION public.touch();
CREATE SEQUENCE app.invoice_seq;

CREATE TABLE public.scratch (id int);
DROP TABLE public.scratch;
CREATE TABLE public.old_name (id int);
ALTER TABLE public.old_name RENAME TO new_name;

INSERT INTO public.users (email) VALUES ('a@example.com');
SET search_path TO app;
CREATE TABLE audit (id int, at timestamptz);
