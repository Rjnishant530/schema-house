CREATE TABLE customers (
    id NUMBER GENERATED ALWAYS AS IDENTITY,
    email VARCHAR2(320 CHAR) NOT NULL,

    display_name VARCHAR2(100),
    created_at TIMESTAMP(6) DEFAULT SYSTIMESTAMP NOT NULL,
    CONSTRAINT customers_pk PRIMARY KEY (id),
    CONSTRAINT customers_email_uq UNIQUE (email)
);

COMMENT ON TABLE customers IS 'Registered accounts.';
COMMENT ON COLUMN customers.email IS 'Login address & contact.';
