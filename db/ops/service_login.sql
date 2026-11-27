/* service_login.sql : gives the tradingd service its rights in the Trading database, and nothing more: a login for its
   Windows identity and membership of app_engine (Doc 3, 3.13). Run as a sysadmin after the tradingd service exists,
   because the login is the service's virtual account (Doc 11, 11.6). Once the backups are set up (Stage 5's B46),
   run backup_monitor.sql with the same ServiceLogin. Safe to re-run. It stops with an error, before changing
   anything in the database, if the login or user has rights that would get around the append-only rules, or if the
   user belongs to a different login.
   sqlcmd variables: ServiceLogin (NT SERVICE\tradingd), DbName (Trading). */
SET NOCOUNT ON;
USE master;
IF SUSER_ID(N'$(ServiceLogin)') IS NULL
    CREATE LOGIN [$(ServiceLogin)] FROM WINDOWS WITH DEFAULT_DATABASE = [$(DbName)];
IF EXISTS (SELECT 1 FROM sys.server_role_members WHERE member_principal_id = SUSER_ID(N'$(ServiceLogin)'))
    THROW 51130, 'The service login is in a server role. Remove it: the service needs no server rights (Doc 3, 3.13).', 1;
GO
USE [$(DbName)];
IF DATABASE_PRINCIPAL_ID(N'$(ServiceLogin)') IS NULL
    CREATE USER [$(ServiceLogin)] FOR LOGIN [$(ServiceLogin)];
-- A user of the same name left over from a restore can belong to a different login.
IF NOT EXISTS (SELECT 1 FROM sys.database_principals
               WHERE name = N'$(ServiceLogin)' AND sid = SUSER_SID(N'$(ServiceLogin)'))
    THROW 51132, 'The database user of that name belongs to a different login. Drop the user and run this again.', 1;
IF EXISTS (SELECT 1 FROM sys.database_role_members m JOIN sys.database_principals r ON r.principal_id = m.role_principal_id
           WHERE m.member_principal_id = DATABASE_PRINCIPAL_ID(N'$(ServiceLogin)') AND r.name <> N'app_engine')
    THROW 51131, 'The service user is in a database role other than app_engine. Remove it (Doc 3, 3.13).', 1;
IF IS_ROLEMEMBER(N'app_engine', N'$(ServiceLogin)') = 0
    ALTER ROLE app_engine ADD MEMBER [$(ServiceLogin)];
SELECT N'$(ServiceLogin)' AS ServiceLogin, N'$(DbName)' AS DbName, N'app_engine' AS Role;
GO
