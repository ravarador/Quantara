/* run_db_tests_steps.sql : the small steps that run_db_tests.ps1 takes around the suites on Windows, kept here as
   plain SQL so that they are tested in this project's container and never typed into a PowerShell string.
   TEST SERVER ONLY. Run as a sysadmin, from master. sqlcmd variables: Step, DbName, ServiceLogin.
     info              one KEY=VALUE line each: SQL Server's version, whether you are a sysadmin, whether ServiceLogin
                       and a database named Trading exist, and the instance's default backup and data folders, where
                       T003 writes its test backups and restores its copy
     drop_stand_ins    drops the stand-in logins tst_svc and tst_svc2, and their users in DbName
     create_stand_ins  creates them, disabled, each with a password made here that nobody sees: they only give
                       service_login.sql names to refuse, and nobody can sign in with them
     db_owner          puts tst_svc's user in db_owner, which service_login.sql must refuse (51131)
     dbcreator         takes it out of db_owner and puts the login in dbcreator, also refused (51130)
     other_login       takes the login out of dbcreator and makes a user tst_svc2 that belongs to no login, refused
                       for the login tst_svc2 (51132)
     not_member        fails unless that user stayed out of app_engine */
SET NOCOUNT ON;
IF N'$(DbName)' = N'Trading' THROW 50000, 'These steps are for a test database only.', 1;
DECLARE @step NVARCHAR(40) = N'$(Step)', @sql NVARCHAR(MAX), @member INT;
IF @step NOT IN (N'info', N'drop_stand_ins', N'create_stand_ins', N'db_owner', N'dbcreator', N'other_login', N'not_member')
    THROW 50000, 'Unknown step.', 1;
IF @step = N'info'
    SELECT Line FROM (VALUES
        (1, CONCAT(N'VERSION=', CONVERT(NVARCHAR(128), SERVERPROPERTY('ProductVersion')), N' ', CONVERT(NVARCHAR(128), SERVERPROPERTY('Edition')))),
        (2, CONCAT(N'SYSADMIN=', IS_SRVROLEMEMBER(N'sysadmin'))),
        (3, CONCAT(N'SERVICE_LOGIN=', IIF(SUSER_ID(N'$(ServiceLogin)') IS NULL, 0, 1))),
        (4, CONCAT(N'TRADING_DB=', IIF(DB_ID(N'Trading') IS NULL, 0, 1))),
        (5, CONCAT(N'BACKUP_PATH=', CONVERT(NVARCHAR(400), SERVERPROPERTY('InstanceDefaultBackupPath')))),
        (6, CONCAT(N'DATA_PATH=', CONVERT(NVARCHAR(400), SERVERPROPERTY('InstanceDefaultDataPath'))))
    ) AS v (n, Line) ORDER BY n;
IF @step = N'drop_stand_ins'
BEGIN
    IF DB_ID(N'$(DbName)') IS NOT NULL
        EXEC (N'USE [$(DbName)]; IF USER_ID(N''tst_svc'') IS NOT NULL DROP USER tst_svc;
                IF USER_ID(N''tst_svc2'') IS NOT NULL DROP USER tst_svc2;');
    IF SUSER_ID(N'tst_svc') IS NOT NULL DROP LOGIN tst_svc;
    IF SUSER_ID(N'tst_svc2') IS NOT NULL DROP LOGIN tst_svc2;
    IF SUSER_ID(N'tst_svc') IS NOT NULL OR SUSER_ID(N'tst_svc2') IS NOT NULL
        THROW 50000, 'The stand-in logins are still there.', 1;
END;
IF @step = N'create_stand_ins'
BEGIN
    SET @sql = CONCAT(
        N'CREATE LOGIN tst_svc WITH PASSWORD = ', QUOTENAME(CONCAT(NEWID(), N'aA1!', NEWID()), N''''), N', CHECK_POLICY = OFF; ',
        N'ALTER LOGIN tst_svc DISABLE; ',
        N'CREATE LOGIN tst_svc2 WITH PASSWORD = ', QUOTENAME(CONCAT(NEWID(), N'aA1!', NEWID()), N''''), N', CHECK_POLICY = OFF; ',
        N'ALTER LOGIN tst_svc2 DISABLE;');
    EXEC (@sql);
    IF (SELECT COUNT(*) FROM sys.sql_logins WHERE name IN (N'tst_svc', N'tst_svc2') AND is_disabled = 1) <> 2
        THROW 50000, 'The stand-in logins must both exist and be disabled.', 1;
END;
IF @step = N'db_owner'
    EXEC (N'USE [$(DbName)]; ALTER ROLE db_owner ADD MEMBER tst_svc;');
IF @step = N'dbcreator'
BEGIN
    EXEC (N'USE [$(DbName)]; ALTER ROLE db_owner DROP MEMBER tst_svc;');
    ALTER SERVER ROLE dbcreator ADD MEMBER tst_svc;
END;
IF @step = N'other_login'
BEGIN
    ALTER SERVER ROLE dbcreator DROP MEMBER tst_svc;
    EXEC (N'USE [$(DbName)]; CREATE USER tst_svc2 WITHOUT LOGIN;');
END;
IF @step = N'not_member'
BEGIN
    EXEC [$(DbName)].sys.sp_executesql N'SET @m = IS_ROLEMEMBER(N''app_engine'', N''tst_svc2'');', N'@m INT OUTPUT', @m = @member OUTPUT;
    IF @member IS NULL OR @member <> 0 THROW 50000, 'FAIL the user tst_svc2 was put in app_engine.', 1;
    SELECT N'PASS and leaves that user out of app_engine' AS Result;
END;
GO
