-- migrate:up
-- Roles below are managed outside the migrations (by the DBA), except
-- app_writer, which this migration creates itself.
CREATE ROLE app_writer NOLOGIN;

CREATE TABLE reports (
    id integer PRIMARY KEY,
    body text NOT NULL
);

GRANT SELECT ON reports TO reporting_ro, "Analytics Team";
GRANT INSERT, UPDATE ON reports TO app_writer;
ALTER TABLE reports OWNER TO app_owner;
REVOKE ALL ON reports FROM PUBLIC;
GRANT USAGE ON SCHEMA public TO CURRENT_USER;

-- migrate:down
DROP TABLE reports;
DROP ROLE app_writer;
