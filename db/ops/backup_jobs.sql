/* backup_jobs.sql : creates or replaces the four SQL Server Agent jobs for $(DbName). Run as a sysadmin after
   backup_procs.sql and backup_key_setup.sql, then start "Trading - full backup" once, because a log backup needs a
   full backup first. Times are the PC's local time (Eastern). Agent jobs run even when tradingd is stopped.
   sqlcmd variables: DbName, BackupDir (folder on the SQL Server machine, ending in a slash). */
SET NOCOUNT ON;
USE msdb;
DECLARE @jobs TABLE (n INT IDENTITY PRIMARY KEY, name SYSNAME, cmd NVARCHAR(MAX), retries INT, descr NVARCHAR(512),
                     freq_type INT, freq_interval INT, subday_type INT, subday_interval INT, start_time INT);
INSERT @jobs (name, cmd, retries, descr, freq_type, freq_interval, subday_type, subday_interval, start_time) VALUES
 (N'Trading - log backup',
  N'EXEC master.dbo.usp_TradingBackup @Db = N''$(DbName)'', @Type = ''LOG'', @Dir = N''$(BackupDir)'';',
  2, N'Every 15 minutes, all day (NFR-5).', 4, 1, 4, 15, 0),
 (N'Trading - full backup',
  N'EXEC master.dbo.usp_TradingBackup @Db = N''$(DbName)'', @Type = ''FULL'', @Dir = N''$(BackupDir)'';
EXEC master.dbo.usp_TradingBackup @Db = N''master'', @Type = ''FULL'', @Dir = N''$(BackupDir)'';
EXEC master.dbo.usp_TradingBackup @Db = N''msdb'', @Type = ''FULL'', @Dir = N''$(BackupDir)'';',
  1, N'Daily at 5:30 PM, after the AI window and the end-of-day reconciliation. Also backs up master (it holds the certificate) and msdb (job history).', 4, 1, 1, 0, 173000),
 (N'Trading - integrity check',
  N'EXEC master.dbo.usp_TradingIntegrityCheck @Db = N''$(DbName)'';',
  0, N'Saturdays at 10:00 AM: DBCC CHECKDB.', 8, 64, 1, 0, 100000),
 (N'Trading - restore drill',
  N'EXEC master.dbo.usp_TradingRestoreDrill @Db = N''$(DbName)'';',
  0, N'Sundays at 10:00 AM: restores the latest backups into a scratch copy and checks it.', 8, 1, 1, 0, 100000);

DECLARE @i INT = 1, @name SYSNAME, @cmd NVARCHAR(MAX), @retries INT, @descr NVARCHAR(512),
        @ft INT, @fi INT, @st INT, @si INT, @start INT, @owner SYSNAME = SUSER_SNAME(0x01);
WHILE @i <= (SELECT COUNT(*) FROM @jobs)
BEGIN
    SELECT @name = name, @cmd = cmd, @retries = retries, @descr = descr, @ft = freq_type, @fi = freq_interval,
           @st = subday_type, @si = subday_interval, @start = start_time FROM @jobs WHERE n = @i;
    IF EXISTS (SELECT 1 FROM dbo.sysjobs WHERE name = @name)
        EXEC dbo.sp_delete_job @job_name = @name, @delete_unused_schedule = 1;
    EXEC dbo.sp_add_job @job_name = @name, @owner_login_name = @owner, @description = @descr;
    EXEC dbo.sp_add_jobstep @job_name = @name, @step_name = N'Run', @subsystem = N'TSQL', @database_name = N'master',
         @command = @cmd, @retry_attempts = @retries, @retry_interval = 1;
    EXEC dbo.sp_add_schedule @schedule_name = @name, @freq_type = @ft, @freq_interval = @fi, @freq_subday_type = @st,
         @freq_subday_interval = @si, @freq_recurrence_factor = 1, @active_start_time = @start;
    EXEC dbo.sp_attach_schedule @job_name = @name, @schedule_name = @name;
    EXEC dbo.sp_add_jobserver @job_name = @name, @server_name = N'(local)';
    SET @i += 1;
END;
SELECT j.name, s.freq_type, s.freq_interval, s.freq_subday_type, s.freq_subday_interval, s.active_start_time
FROM dbo.sysjobs AS j JOIN dbo.sysjobschedules AS js ON js.job_id = j.job_id JOIN dbo.sysschedules AS s ON s.schedule_id = js.schedule_id
WHERE j.name LIKE N'Trading - %' ORDER BY j.name;
GO
