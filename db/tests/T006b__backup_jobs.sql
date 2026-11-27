/* T006b__backup_jobs.sql : after the runner deleted one log backup file, the log job still succeeds but the weekly
   restore drill fails and says which file; a new full backup fixes it. Then checks what the service login can read.
   TEST SERVER ONLY. Run as a sysadmin from master after T006a and ops/backup_monitor.sql (ServiceLogin = tst_monitor).
   sqlcmd variables: DbName, Deleted (the file the runner removed). */
SET NOCOUNT ON;
IF N'$(DbName)' = N'Trading' THROW 50000, 'T006 is for a test database only.', 1;
GO
CREATE TABLE #r (Id INT IDENTITY PRIMARY KEY, Name NVARCHAR(200) NOT NULL, Ok BIT NOT NULL, Detail NVARCHAR(4000) NULL);
GO
/* Starts a job and waits for its outcome: 1 succeeded, 0 failed, -1 timed out. */
CREATE PROCEDURE #run_job @name SYSNAME, @outcome INT OUTPUT, @message NVARCHAR(4000) = NULL OUTPUT, @timeoutSec INT = 240
AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @id UNIQUEIDENTIFIER = (SELECT job_id FROM msdb.dbo.sysjobs WHERE name = @name);
    DECLARE @before INT = ISNULL((SELECT MAX(instance_id) FROM msdb.dbo.sysjobhistory WHERE job_id = @id), 0),
            @t0 DATETIME2(3) = SYSUTCDATETIME();
    SELECT @outcome = NULL, @message = NULL;
    EXEC msdb.dbo.sp_start_job @job_id = @id;
    WHILE @outcome IS NULL
    BEGIN
        WAITFOR DELAY '00:00:01';
        SELECT TOP (1) @outcome = run_status FROM msdb.dbo.sysjobhistory
        WHERE job_id = @id AND step_id = 0 AND instance_id > @before ORDER BY instance_id DESC;
        IF @outcome IS NULL AND DATEDIFF(SECOND, @t0, SYSUTCDATETIME()) > @timeoutSec SET @outcome = -1;
    END;
    SELECT TOP (1) @message = message FROM msdb.dbo.sysjobhistory
    WHERE job_id = @id AND step_id = 1 AND instance_id > @before ORDER BY instance_id DESC;
END;
GO
/* ---------------------------------------------------------------- 3. a log backup file is missing */
DECLARE @o INT, @m NVARCHAR(4000);
EXEC #run_job N'Trading - log backup', @o OUTPUT, @m OUTPUT;
INSERT #r (Name, Ok, Detail) VALUES (N'Later log backups still succeed, so the backup job alone shows nothing wrong', IIF(@o = 1, 1, 0), @m);
DECLARE @o2 INT, @m2 NVARCHAR(4000), @last VARCHAR(24), @json NVARCHAR(MAX);
EXEC #run_job N'Trading - restore drill', @o2 OUTPUT, @m2 OUTPUT;
SELECT TOP (1) @last = EventType, @json = DetailsJson FROM [$(DbName)].ops.SystemEvent WHERE EventType LIKE 'RESTORE_DRILL%' ORDER BY Seq DESC;
INSERT #r (Name, Ok, Detail) VALUES (N'Restore drill job fails and names the missing log backup',
       IIF(@o2 = 0 AND @last = 'RESTORE_DRILL_FAIL' AND JSON_VALUE(@json, '$.step') LIKE N'%$(Deleted)', 1, 0), CONCAT(@o2, N' ', @json));
GO
DECLARE @o INT, @m NVARCHAR(4000), @o2 INT, @m2 NVARCHAR(4000);
EXEC #run_job N'Trading - full backup', @o OUTPUT, @m OUTPUT;
EXEC #run_job N'Trading - restore drill', @o2 OUTPUT, @m2 OUTPUT;
INSERT #r (Name, Ok, Detail) VALUES (N'A new full backup starts a good chain and the drill passes again', IIF(@o = 1 AND @o2 = 1, 1, 0), CONCAT(@m, N' | ', @m2));
GO
/* ---------------------------------------------------------------- 4. what the service login can and cannot read */
CREATE TABLE #status (DatabaseName SYSNAME, BackupType CHAR(1), LastFinishedLocal DATETIME NULL, AgeMinutes INT NULL);
DECLARE @suspect INT = NULL, @e1 INT = 0, @e2 INT = 0, @e3 INT = 0, @x INT;
EXECUTE AS LOGIN = N'tst_monitor';
BEGIN TRY
    INSERT #status
    SELECT d.name, t.type, MAX(b.backup_finish_date), DATEDIFF(MINUTE, MAX(b.backup_finish_date), GETDATE())
    FROM (VALUES (N'$(DbName)'), (N'master'), (N'msdb')) AS d(name)
    CROSS JOIN (VALUES ('D'), ('L')) AS t(type)
    LEFT JOIN msdb.dbo.backupset AS b ON b.database_name = d.name AND b.type = t.type AND b.is_copy_only = 0
    WHERE t.type = 'D' OR d.name = N'$(DbName)'
    GROUP BY d.name, t.type;
    SELECT @suspect = COUNT(*) FROM msdb.dbo.suspect_pages;
END TRY
BEGIN CATCH SET @e1 = ERROR_NUMBER(); END CATCH;
BEGIN TRY SELECT TOP (1) @x = instance_id FROM msdb.dbo.sysjobhistory; END TRY BEGIN CATCH SET @e2 = ERROR_NUMBER(); END CATCH;
BEGIN TRY EXEC (N'SELECT TOP (1) Seq FROM [$(DbName)].ops.AuditLog;'); END TRY BEGIN CATCH SET @e3 = ERROR_NUMBER(); END CATCH;
REVERT;
DECLARE @certRows INT, @certExported DATETIME, @certExpiry DATETIME, @certRowsNoGrant INT;
EXECUTE AS LOGIN = N'tst_monitor';
SELECT @certRows = COUNT(*), @certExported = MAX(pvt_key_last_backup_date), @certExpiry = MAX(expiry_date)
FROM master.sys.certificates WHERE name = N'TradingBackupCert';
REVERT;
REVOKE VIEW DEFINITION ON CERTIFICATE::TradingBackupCert FROM tst_monitor;
EXECUTE AS LOGIN = N'tst_monitor';
SELECT @certRowsNoGrant = COUNT(*) FROM master.sys.certificates WHERE name = N'TradingBackupCert';
REVERT;
GRANT VIEW DEFINITION ON CERTIFICATE::TradingBackupCert TO tst_monitor;
INSERT #r (Name, Ok, Detail)
SELECT N'Service login reads backup ages: 4 rows, each under 10 minutes old, no suspect pages',
       IIF(@e1 = 0 AND COUNT(*) = 4 AND MAX(AgeMinutes) < 10 AND @suspect = 0, 1, 0),
       CONCAT(@e1, N' ', STRING_AGG(CONCAT(DatabaseName, N' ', BackupType, N' ', AgeMinutes), N'; '))
FROM #status;
INSERT #r (Name, Ok, Detail) VALUES (N'Service login cannot read job history (229)', IIF(@e2 = 229, 1, 0), CONCAT(N'got ', @e2));
INSERT #r (Name, Ok, Detail) VALUES (N'Monitor login cannot open the trading database (916)', IIF(@e3 = 916, 1, 0), CONCAT(N'got ', @e3));
INSERT #r (Name, Ok, Detail) VALUES (N'Service login sees the certificate expiry and its last key export, and only with the grant',
       IIF(@certRows = 1 AND @certExported IS NOT NULL AND @certExpiry = '20361231' AND @certRowsNoGrant = 0, 1, 0),
       CONCAT(@certRows, N' ', @certExported, N' ', @certExpiry, N' without grant: ', @certRowsNoGrant));
GO
SELECT Id, IIF(Ok = 1, 'PASS', 'FAIL') AS Result, Name, IIF(Ok = 1, NULL, Detail) AS Detail FROM #r ORDER BY Id;
SELECT SUM(CAST(Ok AS INT)) AS Passed, SUM(1 - CAST(Ok AS INT)) AS Failed, COUNT(*) AS Total FROM #r;
IF EXISTS (SELECT 1 FROM #r WHERE Ok = 0) THROW 50003, 'Some backup job tests (part b) failed.', 1;
GO
