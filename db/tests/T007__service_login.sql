/* T007__service_login.sql : checks what ops/service_login.sql leaves behind. On the PC the login is the Windows
   virtual account NT SERVICE\tradingd; here a SQL login stands in for it, created before the script runs, so the
   script's CREATE LOGIN ... FROM WINDOWS line is the one part not run here (Doc 11).
   TEST SERVER ONLY. Run as a sysadmin, from master, after service_login.sql ran twice for ServiceLogin.
   sqlcmd variables: DbName, ServiceLogin. */
SET NOCOUNT ON;
IF N'$(DbName)' = N'Trading' THROW 50000, 'T007 is for a test database only.', 1;
GO
CREATE TABLE #r (Id INT IDENTITY PRIMARY KEY, Name NVARCHAR(200) NOT NULL, Ok BIT NOT NULL, Detail NVARCHAR(4000) NULL);
GO
USE [$(DbName)];
DECLARE @users INT = (SELECT COUNT(*) FROM sys.database_principals WHERE name = N'$(ServiceLogin)' AND sid = SUSER_SID(N'$(ServiceLogin)'));
INSERT #r (Name, Ok, Detail) VALUES (N'One database user, mapped to the service login', IIF(@users = 1, 1, 0), CONCAT(@users, N' users'));
DECLARE @roles NVARCHAR(400) = (SELECT STRING_AGG(r.name, N',') FROM sys.database_role_members m
    JOIN sys.database_principals r ON r.principal_id = m.role_principal_id
    WHERE m.member_principal_id = DATABASE_PRINCIPAL_ID(N'$(ServiceLogin)'));
INSERT #r (Name, Ok, Detail) VALUES (N'Member of app_engine and of no other database role, after two runs', IIF(@roles = N'app_engine', 1, 0), @roles);
DECLARE @srv INT = (SELECT COUNT(*) FROM sys.server_role_members WHERE member_principal_id = SUSER_ID(N'$(ServiceLogin)'));
INSERT #r (Name, Ok, Detail) VALUES (N'In no server role', IIF(@srv = 0, 1, 0), CONCAT(@srv, N' server roles'));
GO
USE [$(DbName)];
DECLARE @read BIT = 0, @schema BIT = 0, @audit BIT = 0, @e NVARCHAR(4000);
EXECUTE AS LOGIN = N'$(ServiceLogin)';
BEGIN TRY
    DECLARE @n INT = (SELECT COUNT(*) FROM ref.Instrument);
    SET @read = 1;
END TRY BEGIN CATCH SET @e = ERROR_MESSAGE(); END CATCH;
BEGIN TRY
    EXEC (N'CREATE TABLE ref.T007Probe (Id INT);');
END TRY BEGIN CATCH SET @schema = IIF(ERROR_NUMBER() = 262, 1, 0); SET @e = CONCAT(@e, N' ', ERROR_NUMBER(), N' ', ERROR_MESSAGE()); END CATCH;
BEGIN TRY
    EXEC (N'DELETE TOP (1) FROM ops.AuditLog;');
END TRY BEGIN CATCH SET @audit = IIF(ERROR_NUMBER() = 229, 1, 0); SET @e = CONCAT(@e, N' ', ERROR_NUMBER(), N' ', ERROR_MESSAGE()); END CATCH;
REVERT;
INSERT #r (Name, Ok, Detail) VALUES (N'As the service: reads ref.Instrument', @read, @e);
INSERT #r (Name, Ok, Detail) VALUES (N'As the service: CREATE TABLE is refused (error 262)', @schema, @e);
INSERT #r (Name, Ok, Detail) VALUES (N'As the service: DELETE on the audit log is refused (error 229)', @audit, @e);
IF OBJECT_ID(N'ref.T007Probe') IS NOT NULL DROP TABLE ref.T007Probe;
GO
SELECT Id, IIF(Ok = 1, 'PASS', 'FAIL') AS Result, Name, IIF(Ok = 1, NULL, Detail) AS Detail FROM #r ORDER BY Id;
SELECT SUM(CAST(Ok AS INT)) AS Passed, SUM(1 - CAST(Ok AS INT)) AS Failed, COUNT(*) AS Total FROM #r;
IF EXISTS (SELECT 1 FROM #r WHERE Ok = 0) THROW 50003, 'Some service login tests failed.', 1;
GO
