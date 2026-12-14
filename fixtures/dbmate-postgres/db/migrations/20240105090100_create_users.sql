-- migrate:up
CREATE TABLE users (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    email text NOT NULL,
    display_name varchar(80),
    is_admin boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT users_email_key UNIQUE (email),
    CONSTRAINT users_email_check CHECK (position('@' in email) > 1)
);

COMMENT ON TABLE users IS E'Registered accounts.\nOne row per person.';
COMMENT ON COLUMN users.display_name IS 'Shown publicly; may be empty.';

CREATE UNIQUE INDEX users_email_lower_idx ON users (lower(email));

-- migrate:down
DROP TABLE users;
