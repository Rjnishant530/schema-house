-- Oracle golden fixture (upper-case folding, SQL*Plus `/` terminator).
CREATE TABLE employees (id NUMBER(10) PRIMARY KEY, name VARCHAR2(100) NOT NULL, "mixedCase" NUMBER);
CREATE TABLE hr.depts (id NUMBER PRIMARY KEY, emp_id NUMBER REFERENCES employees(id));
CREATE OR REPLACE PROCEDURE noop IS
BEGIN
  NULL;
END;
/
