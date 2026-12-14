-- migrate:up
-- This file starts with a UTF-8 byte-order mark.
CREATE TABLE "café" (
    id integer PRIMARY KEY,
    "naïve name" text NOT NULL
);

-- A table whose name contains a dot, and the same name in two schemas.
CREATE TABLE "weird.name" (id integer PRIMARY KEY);
CREATE SCHEMA archive;
CREATE TABLE archive.events (id integer PRIMARY KEY, happened_at timestamptz);
CREATE TABLE public.events (id integer PRIMARY KEY, archived_id integer REFERENCES archive.events (id));

-- migrate:down
DROP TABLE public.events;
DROP TABLE archive.events;
DROP SCHEMA archive;
DROP TABLE "weird.name";
DROP TABLE "café";
