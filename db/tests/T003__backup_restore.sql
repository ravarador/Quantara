/* T003: nightly full + log backup chain, checksum verification and point-in-time restore. Run as sysadmin.
   sqlcmd variables: DbName (test database), BackupDir and DataDir (folders on the SQL Server machine, ending in a slash). */
SET NOCOUNT ON;
SELECT name, type_desc FROM sys.master_files WHERE database_id = DB_ID(N'$(DbName)');
BACKUP DATABASE [$(DbName)] TO DISK = N'$(BackupDir)$(DbName)_full.bak' WITH INIT, COMPRESSION, CHECKSUM, STATS = 100;
INSERT [$(DbName)].ops.SystemEvent (EventType, DetailsJson) VALUES ('MARKER_A', N'{"t":"before stop point"}');
WAITFOR DELAY '00:00:02';
DECLARE @stopAt DATETIME2(3) = SYSUTCDATETIME();
WAITFOR DELAY '00:00:02';
INSERT [$(DbName)].ops.SystemEvent (EventType, DetailsJson) VALUES ('MARKER_B', N'{"t":"after stop point"}');
BACKUP LOG [$(DbName)] TO DISK = N'$(BackupDir)$(DbName)_log1.trn' WITH INIT, COMPRESSION, CHECKSUM, STATS = 100;
RESTORE VERIFYONLY FROM DISK = N'$(BackupDir)$(DbName)_full.bak' WITH CHECKSUM;
RESTORE VERIFYONLY FROM DISK = N'$(BackupDir)$(DbName)_log1.trn' WITH CHECKSUM;
IF DB_ID(N'$(DbName)Restore') IS NOT NULL DROP DATABASE [$(DbName)Restore];
/* STOPAT is in the server's local time: convert the UTC stop point (a no-op in this UTC container, needed on Windows). */
DECLARE @stopAtLocal DATETIME = CAST(DATEADD(MINUTE, DATEDIFF(MINUTE, SYSUTCDATETIME(), SYSDATETIME()), @stopAt) AS DATETIME);
RESTORE DATABASE [$(DbName)Restore] FROM DISK = N'$(BackupDir)$(DbName)_full.bak'
    WITH MOVE N'$(DbName)' TO N'$(DataDir)$(DbName)Restore.mdf', MOVE N'$(DbName)_log' TO N'$(DataDir)$(DbName)Restore_log.ldf', NORECOVERY, CHECKSUM;
RESTORE LOG [$(DbName)Restore] FROM DISK = N'$(BackupDir)$(DbName)_log1.trn' WITH STOPAT = @stopAtLocal, RECOVERY, CHECKSUM;
SELECT EventType FROM [$(DbName)Restore].ops.SystemEvent WHERE EventType LIKE 'MARKER%' ORDER BY Seq;
SELECT CASE WHEN EXISTS (SELECT 1 FROM [$(DbName)Restore].ops.SystemEvent WHERE EventType = 'MARKER_A')
             AND NOT EXISTS (SELECT 1 FROM [$(DbName)Restore].ops.SystemEvent WHERE EventType = 'MARKER_B')
            THEN 'PASS point-in-time restore' ELSE 'FAIL point-in-time restore' END AS Result;
DBCC CHECKDB (N'$(DbName)Restore') WITH NO_INFOMSGS;
SELECT 'CHECKDB clean' AS Result;
SELECT CONCAT(DATEDIFF(SECOND, @stopAt, SYSUTCDATETIME()), ' s since stop point') AS Info;
GO
/* SQL Server 2025 (major version 17) adds ZSTD backup compression; check it works on this edition. Earlier versions
   have no ZSTD and refuse the whole batch at compile time, which no TRY can catch, so the BACKUP runs through EXEC
   and only on version 17 or later. The scheduled backups use the standard compression instead (B46), since the PC
   runs SQL Server 2022. */
IF CAST(SERVERPROPERTY('ProductMajorVersion') AS INT) >= 17
BEGIN
    BEGIN TRY
        EXEC (N'BACKUP DATABASE [$(DbName)] TO DISK = N''$(BackupDir)$(DbName)_full_zstd.bak'' WITH INIT, COMPRESSION (ALGORITHM = ZSTD), CHECKSUM;');
        SELECT 'ZSTD backup OK' AS Result;
    END TRY
    BEGIN CATCH
        SELECT CONCAT('ZSTD backup failed: ', ERROR_NUMBER(), ' ', ERROR_MESSAGE()) AS Result;
    END CATCH;
END
ELSE
    SELECT CONCAT('ZSTD backup skipped: SQL Server ', CAST(SERVERPROPERTY('ProductVersion') AS NVARCHAR(32)),
                  ' has no ZSTD, which comes with SQL Server 2025') AS Result;
SELECT TOP (3) b.database_name, b.type, CAST(b.backup_size / 1048576.0 AS DECIMAL(9,2)) AS SizeMB,
       CAST(b.compressed_backup_size / 1048576.0 AS DECIMAL(9,2)) AS CompressedMB, b.compression_algorithm, mf.physical_device_name
FROM msdb.dbo.backupset b JOIN msdb.dbo.backupmediafamily mf ON mf.media_set_id = b.media_set_id
WHERE b.database_name = N'$(DbName)' ORDER BY b.backup_finish_date DESC;
GO
