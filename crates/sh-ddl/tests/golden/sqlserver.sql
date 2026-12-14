-- SQL Server golden fixture (GO batches, brackets, IDENTITY, sp_rename).
CREATE TABLE dbo.Customers (Id INT IDENTITY(1,1) NOT NULL PRIMARY KEY, Name NVARCHAR(100) NOT NULL)
GO
CREATE TABLE [sales].[Orders] (
    [Id] INT NOT NULL,
    CustomerId INT NOT NULL,
    CONSTRAINT PK_Orders PRIMARY KEY ([Id]),
    CONSTRAINT FK_Orders_Customers FOREIGN KEY (CustomerId) REFERENCES dbo.Customers (Id)
)
GO
EXEC sp_rename 'dbo.Customers', 'Clients';
GO
