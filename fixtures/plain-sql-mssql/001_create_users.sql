CREATE TABLE dbo.users (
    id INT IDENTITY(1,1) NOT NULL CONSTRAINT PK_users PRIMARY KEY,
    email NVARCHAR(320) NOT NULL CONSTRAINT UQ_users_email UNIQUE,
    display_name NVARCHAR(100) NULL,
    created_at DATETIME2(3) NOT NULL CONSTRAINT DF_users_created DEFAULT (SYSUTCDATETIME())
);
GO
EXEC sp_addextendedproperty
    @name = N'MS_Description', @value = N'Registered accounts.',
    @level0type = N'SCHEMA', @level0name = N'dbo',
    @level1type = N'TABLE', @level1name = N'users';
EXEC sp_addextendedproperty
    @name = N'MS_Description', @value = N'Login address.',
    @level0type = N'SCHEMA', @level0name = N'dbo',
    @level1type = N'TABLE', @level1name = N'users',
    @level2type = N'COLUMN', @level2name = N'email';
GO
