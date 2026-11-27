/* T006a__backup_jobs.sql : the SQL Server Agent jobs from ops/backup_jobs.sql really run and the drill passes.
   Ends by printing the first log backup after the latest full backup, which the runner deletes before T006b.
   TEST SERVER ONLY. Run as a sysadmin from master after ops/backup_jobs.sql (DbName = the test database).
   sqlcmd variables: DbName. */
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
/* ---------------------------------------------------------------- 1. the jobs and their schedules */
INSERT #r (Name, Ok, Detail)
SELECT N'Four enabled jobs owned by sa, on this server, with the planned schedules',
       IIF(COUNT(*) = 4, 1, 0), STRING_AGG(CONCAT(j.name, N': ', s.freq_type, N'/', s.freq_interval, N'/', s.freq_subday_type, N'/', s.freq_subday_interval, N'@', s.active_start_time), N'; ')
FROM msdb.dbo.sysjobs AS j
JOIN msdb.dbo.sysjobschedules AS js ON js.job_id = j.job_id
JOIN msdb.dbo.sysschedules AS s ON s.schedule_id = js.schedule_id
JOIN msdb.dbo.sysjobservers AS sv ON sv.job_id = j.job_id AND sv.server_id = 0
WHERE j.enabled = 1 AND s.enabled = 1 AND j.owner_sid = 0x01 AND (
      (j.name = N'Trading - log backup'      AND s.freq_type = 4 AND s.freq_subday_type = 4 AND s.freq_subday_interval = 15)
   OR (j.name = N'Trading - full backup'     AND s.freq_type = 4 AND s.freq_subday_type = 1 AND s.active_start_time = 173000)
   OR (j.name = N'Trading - integrity check' AND s.freq_type = 8 AND s.freq_interval = 64 AND s.active_start_time = 100000)
   OR (j.name = N'Trading - restore drill'   AND s.freq_type = 8 AND s.freq_interval = 1  AND s.active_start_time = 100000));
GO
/* ---------------------------------------------------------------- 2. full, log, drill and integrity jobs succeed */
DECLARE @o INT, @m NVARCHAR(4000), @t0 DATETIME = GETDATE();
EXEC #run_job N'Trading - full backup', @o OUTPUT, @m OUTPUT;
INSERT #r (Name, Ok, Detail) VALUES (N'Full backup job succeeds', IIF(@o = 1, 1, 0), @m);
INSERT #r (Name, Ok, Detail)
SELECT N'It wrote encrypted full backups of the database, master and msdb',
       IIF(COUNT(DISTINCT b.database_name) = 3 AND MIN(b.key_algorithm) = 'aes_256', 1, 0), STRING_AGG(b.database_name, N', ')
FROM msdb.dbo.backupset AS b
WHERE b.type = 'D' AND b.backup_start_date >= DATEADD(SECOND, -2, @t0) AND b.database_name IN (N'$(DbName)', N'master', N'msdb');
GO
INSERT [$(DbName)].ops.SystemEvent (EventType) VALUES ('T006_A');
DECLARE @o INT, @m NVARCHAR(4000);
EXEC #run_job N'Trading - log backup', @o OUTPUT, @m OUTPUT;
INSERT [$(DbName)].ops.SystemEvent (EventType) VALUES ('T006_B');
DECLARE @o2 INT, @m2 NVARCHAR(4000);
EXEC #run_job N'Trading - log backup', @o2 OUTPUT, @m2 OUTPUT;
INSERT #r (Name, Ok, Detail) VALUES (N'Log backup job succeeds twice', IIF(@o = 1 AND @o2 = 1, 1, 0), CONCAT(@m, N' | ', @m2));
GO
DECLARE @o INT, @m NVARCHAR(4000), @last VARCHAR(24), @json NVARCHAR(MAX);
EXEC #run_job N'Trading - restore drill', @o OUTPUT, @m OUTPUT;
SELECT TOP (1) @last = EventType, @json = DetailsJson FROM [$(DbName)].ops.SystemEvent WHERE EventType LIKE 'RESTORE_DRILL%' ORDER BY Seq DESC;
INSERT #r (Name, Ok, Detail) VALUES (N'Restore drill job succeeds and restores the full backup plus at least two logs',
       IIF(@o = 1 AND @last = 'RESTORE_DRILL_OK' AND CAST(JSON_VALUE(@json, '$.logBackups') AS INT) >= 2, 1, 0), CONCAT(@o, N' ', @m, N' ', @json));
GO
DECLARE @o INT, @m NVARCHAR(4000);
EXEC #run_job N'Trading - integrity check', @o OUTPUT, @m OUTPUT;
INSERT #r (Name, Ok, Detail) VALUES (N'Integrity check job succeeds and records CHECKDB_OK',
       IIF(@o = 1 AND (SELECT TOP (1) EventType FROM [$(DbName)].ops.SystemEvent WHERE EventType LIKE 'CHECKDB%' ORDER BY Seq DESC) = 'CHECKDB_OK', 1, 0), @m);
GO
SELECT Id, IIF(Ok = 1, 'PASS', 'FAIL') AS Result, Name, IIF(Ok = 1, NULL, Detail) AS Detail FROM #r ORDER BY Id;
SELECT SUM(CAST(Ok AS INT)) AS Passed, SUM(1 - CAST(Ok AS INT)) AS Failed, COUNT(*) AS Total FROM #r;
IF EXISTS (SELECT 1 FROM #r WHERE Ok = 0) THROW 50003, 'Some backup job tests (part a) failed.', 1;
GO
/* ---------------------------------------------------------------- the file the runner deletes next */
SELECT TOP (1) CONCAT('DELETE_ME|', mf.physical_device_name) AS NextStep
FROM msdb.dbo.backupset AS b JOIN msdb.dbo.backupmediafamily AS mf ON mf.media_set_id = b.media_set_id
CROSS APPLY (SELECT TOP (1) f.last_lsn, f.database_guid FROM msdb.dbo.backupset AS f
             WHERE f.database_name = N'$(DbName)' AND f.type = 'D' AND f.is_copy_only = 0
             ORDER BY f.backup_finish_date DESC, f.backup_set_id DESC) AS latest
-- msdb also remembers earlier databases with the same name, so match the database_guid as the drill does
WHERE b.database_name = N'$(DbName)' AND b.type = 'L' AND b.is_copy_only = 0
  AND b.database_guid = latest.database_guid AND b.last_lsn > latest.last_lsn
ORDER BY b.first_lsn;
GO
