CREATE SCHEMA sales;
GO
-- The primary key is unnamed: SQL Server generates a random name for it,
-- which introspection reports as no name.
CREATE TABLE sales.orders (
    id BIGINT IDENTITY NOT NULL PRIMARY KEY,
    user_id INT NOT NULL,
    total DECIMAL(12,2) NOT NULL CONSTRAINT CK_orders_total CHECK (total >= 0),
    quantity INT NOT NULL,
    unit_price DECIMAL(12,2) NOT NULL,
    line_total AS (quantity * unit_price) PERSISTED,
    placed_at DATETIME2 NOT NULL,
    note VARCHAR(MAX) NULL,
    CONSTRAINT FK_orders_users FOREIGN KEY (user_id) REFERENCES dbo.users (id) ON DELETE CASCADE
);
GO
CREATE NONCLUSTERED INDEX IX_orders_user_placed ON sales.orders (user_id, placed_at DESC) INCLUDE (total);
CREATE INDEX IX_orders_big ON sales.orders (total) WHERE total > 1000;
GO
