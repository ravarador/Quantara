/* T006c__jobs_sa_disabled.sql : on the PC the sa login is disabled (Doc 10, 10.10) but the jobs are owned by sa.
   Checks that the jobs still run, and the drill still passes, while sa is disabled.
   TEST SERVER ONLY. Run as another sysadmin login, from master, after T006b. sqlcmd variables: DbName. */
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
INSERT #r (Name, Ok, Detail)
SELECT N'Running as another sysadmin while sa is disabled',
       IIF(SUSER_SID() <> 0x01 AND IS_SRVROLEMEMBER('sysadmin') = 1 AND p.is_disabled = 1, 1, 0),
       CONCAT(SUSER_SNAME(), N', sa disabled: ', p.is_disabled)
FROM sys.server_principals AS p WHERE p.sid = 0x01;
INSERT #r (Name, Ok, Detail)
SELECT N'The four jobs are still owned by sa', IIF(COUNT(*) = 4, 1, 0), STRING_AGG(name, N', ')
FROM msdb.dbo.sysjobs WHERE name LIKE N'Trading - %' AND owner_sid = 0x01 AND enabled = 1;
GO
DECLARE @o INT, @m NVARCHAR(4000);
EXEC #run_job N'Trading - full backup', @o OUTPUT, @m OUTPUT;
INSERT #r (Name, Ok, Detail) VALUES (N'Full backup job succeeds with sa disabled', IIF(@o = 1, 1, 0), @m);
GO
DECLARE @o INT, @m NVARCHAR(4000);
EXEC #run_job N'Trading - log backup', @o OUTPUT, @m OUTPUT;
INSERT #r (Name, Ok, Detail) VALUES (N'Log backup job succeeds with sa disabled', IIF(@o = 1, 1, 0), @m);
GO
DECLARE @o INT, @m NVARCHAR(4000), @last VARCHAR(24), @json NVARCHAR(MAX);
EXEC #run_job N'Trading - restore drill', @o OUTPUT, @m OUTPUT;
SELECT TOP (1) @last = EventType, @json = DetailsJson FROM [$(DbName)].ops.SystemEvent WHERE EventType LIKE 'RESTORE_DRILL%' ORDER BY Seq DESC;
INSERT #r (Name, Ok, Detail) VALUES (N'Restore drill job succeeds with sa disabled',
       IIF(@o = 1 AND @last = 'RESTORE_DRILL_OK', 1, 0), CONCAT(@o, N' ', @m, N' ', @json));
GO
SELECT Id, IIF(Ok = 1, 'PASS', 'FAIL') AS Result, Name, IIF(Ok = 1, NULL, Detail) AS Detail FROM #r ORDER BY Id;
SELECT SUM(CAST(Ok AS INT)) AS Passed, SUM(1 - CAST(Ok AS INT)) AS Failed, COUNT(*) AS Total FROM #r;
IF EXISTS (SELECT 1 FROM #r WHERE Ok = 0) THROW 50003, 'Some backup job tests (part c) failed.', 1;
GO
