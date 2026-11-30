/* backup_procs.sql : the backup, integrity-check and restore-drill procedures that the SQL Server Agent jobs call.
   They live in master so they survive a restore of the Trading database. Run as a sysadmin; safe to re-run.
   Every backup is compressed (the standard compression, which SQL Server 2022 has in every edition used here), checksummed, encrypted with the TradingBackupCert
   certificate (backup_key_setup.sql) and verified right after it is written. Type COPY is a copy-only full backup,
   taken before every migration: it never changes the log chain, and the restore drill ignores it. */
USE master;
GO
CREATE OR ALTER PROCEDURE dbo.usp_TradingBackup
    @Db SYSNAME, @Type VARCHAR(4), @Dir NVARCHAR(260), @File NVARCHAR(400) = NULL OUTPUT
AS
BEGIN
    SET NOCOUNT ON;
    IF @Type NOT IN ('FULL', 'LOG', 'COPY') THROW 51100, 'Type must be FULL, LOG or COPY.', 1;
    IF DB_ID(@Db) IS NULL THROW 51101, 'No such database.', 1;
    IF RIGHT(@Dir, 1) NOT IN (N'\', N'/') THROW 51102, 'Dir must end in a slash.', 1;
    DECLARE @t DATETIME2(3) = SYSUTCDATETIME();
    -- UTC time to the millisecond in the name, so names sort in backup order and never collide.
    SET @File = CONCAT(@Dir, @Db, N'_', @Type, N'_', CONVERT(CHAR(8), @t, 112), N'_',
                       REPLACE(REPLACE(CONVERT(CHAR(12), @t, 114), N':', N''), N'.', N''), N'Z', IIF(@Type = 'LOG', N'.trn', N'.bak'));
    IF @Type = 'FULL'
        BACKUP DATABASE @Db TO DISK = @File
            WITH INIT, CHECKSUM, COMPRESSION,
                 ENCRYPTION (ALGORITHM = AES_256, SERVER CERTIFICATE = TradingBackupCert);
    ELSE IF @Type = 'COPY'
        BACKUP DATABASE @Db TO DISK = @File
            WITH COPY_ONLY, INIT, CHECKSUM, COMPRESSION,
                 ENCRYPTION (ALGORITHM = AES_256, SERVER CERTIFICATE = TradingBackupCert);
    ELSE
        BACKUP LOG @Db TO DISK = @File
            WITH INIT, CHECKSUM, COMPRESSION,
                 ENCRYPTION (ALGORITHM = AES_256, SERVER CERTIFICATE = TradingBackupCert);
    RESTORE VERIFYONLY FROM DISK = @File WITH CHECKSUM;
END;
GO
CREATE OR ALTER PROCEDURE dbo.usp_TradingIntegrityCheck @Db SYSNAME
AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @t0 DATETIME2(3) = SYSUTCDATETIME(), @sql NVARCHAR(MAX), @d NVARCHAR(MAX);
    BEGIN TRY
        DBCC CHECKDB (@Db) WITH NO_INFOMSGS, ALL_ERRORMSGS;
        SET @d = (SELECT DATEDIFF(SECOND, @t0, SYSUTCDATETIME()) AS seconds FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
        SET @sql = N'INSERT ' + QUOTENAME(@Db) + N'.ops.SystemEvent (EventType, DetailsJson) VALUES (''CHECKDB_OK'', @d);';
        EXEC sys.sp_executesql @sql, N'@d NVARCHAR(MAX)', @d = @d;
    END TRY
    BEGIN CATCH
        SET @d = (SELECT ERROR_NUMBER() AS error, ERROR_MESSAGE() AS message FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
        BEGIN TRY
            SET @sql = N'INSERT ' + QUOTENAME(@Db) + N'.ops.SystemEvent (EventType, DetailsJson) VALUES (''CHECKDB_FAIL'', @d);';
            EXEC sys.sp_executesql @sql, N'@d NVARCHAR(MAX)', @d = @d;
        END TRY
        BEGIN CATCH
            -- A damaged database may refuse the insert too; the job still fails and suspect_pages is monitored.
        END CATCH;
        THROW;
    END CATCH;
END;
GO
/* Restores the latest full backup of @Db and every log backup after it into a scratch copy, as msdb recorded them,
   then checks the copy: DBCC CHECKDB, the audit hash chain in the copy, the audit chain in the live database, and that
   the live chain still contains the copy's last audit hash (so rows rewritten after the backup are caught).
   Records RESTORE_DRILL_OK or RESTORE_DRILL_FAIL in @Db.ops.SystemEvent and drops the copy. */
CREATE OR ALTER PROCEDURE dbo.usp_TradingRestoreDrill @Db SYSNAME
AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @drill SYSNAME = @Db + N'_RestoreDrill', @t0 DATETIME2(3) = SYSUTCDATETIME(), @step NVARCHAR(400) = N'start';
    DECLARE @dataPath NVARCHAR(260) = CAST(SERVERPROPERTY('InstanceDefaultDataPath') AS NVARCHAR(260)),
            @logPath  NVARCHAR(260) = CAST(SERVERPROPERTY('InstanceDefaultLogPath') AS NVARCHAR(260));
    DECLARE @fullId INT, @fullFile NVARCHAR(260), @fullLast NUMERIC(25, 0), @dbGuid UNIQUEIDENTIFIER;
    DECLARE @sql NVARCHAR(MAX), @moves NVARCHAR(MAX), @n INT = 0, @i INT = 1, @f NVARCHAR(260), @lastLog DATETIME;
    DECLARE @bad BIGINT, @rows BIGINT, @hash BINARY(32), @maxSeq BIGINT, @liveBad BIGINT, @liveRows BIGINT, @liveLast BINARY(32), @liveAtSeq BINARY(32);
    DECLARE @logs TABLE (n INT IDENTITY(1, 1) PRIMARY KEY, f NVARCHAR(260) NOT NULL, firstLsn NUMERIC(25, 0) NOT NULL,
                         lastLsn NUMERIC(25, 0) NOT NULL, finished DATETIME NOT NULL);
    BEGIN TRY
        SET @step = N'find the latest full backup';
        SELECT TOP (1) @fullId = b.backup_set_id, @fullFile = mf.physical_device_name, @fullLast = b.last_lsn, @dbGuid = b.database_guid
        FROM msdb.dbo.backupset AS b JOIN msdb.dbo.backupmediafamily AS mf ON mf.media_set_id = b.media_set_id
        WHERE b.database_name = @Db AND b.type = 'D' AND b.is_copy_only = 0
        ORDER BY b.backup_finish_date DESC, b.backup_set_id DESC;
        IF @fullId IS NULL THROW 51110, 'No full backup of this database is recorded in msdb.', 1;

        IF DB_ID(@drill) IS NOT NULL BEGIN SET @sql = N'DROP DATABASE ' + QUOTENAME(@drill) + N';'; EXEC (@sql); END;
        SET @step = CONCAT(N'restore full ', @fullFile);
        SELECT @moves = STRING_AGG(CONVERT(NVARCHAR(MAX),
                   N'MOVE N''' + REPLACE(bf.logical_name, N'''', N'''''') + N''' TO N''' +
                   REPLACE(IIF(bf.file_type = 'L', @logPath, @dataPath) + @drill + N'_' + CAST(bf.file_number AS NVARCHAR(10)) +
                           IIF(bf.file_type = 'L', N'.ldf', N'.mdf'), N'''', N'''''') + N''''), N', ')
        FROM msdb.dbo.backupfile AS bf WHERE bf.backup_set_id = @fullId AND bf.is_present = 1;
        SET @sql = N'RESTORE DATABASE ' + QUOTENAME(@drill) + N' FROM DISK = N''' + REPLACE(@fullFile, N'''', N'''''') +
                   N''' WITH ' + @moves + N', NORECOVERY, CHECKSUM;';
        EXEC (@sql);

        SET @step = N'list the log backups after the full backup';
        INSERT @logs (f, firstLsn, lastLsn, finished)
        SELECT mf.physical_device_name, b.first_lsn, b.last_lsn, b.backup_finish_date
        FROM msdb.dbo.backupset AS b JOIN msdb.dbo.backupmediafamily AS mf ON mf.media_set_id = b.media_set_id
        WHERE b.database_name = @Db AND b.type = 'L' AND b.is_copy_only = 0 AND b.database_guid = @dbGuid AND b.last_lsn > @fullLast
        ORDER BY b.first_lsn, b.backup_set_id;
        SET @n = @@ROWCOUNT;
        IF EXISTS (SELECT 1 FROM @logs WHERE n = 1 AND firstLsn > @fullLast)
           OR EXISTS (SELECT 1 FROM @logs AS a JOIN @logs AS p ON p.n = a.n - 1 WHERE a.firstLsn <> p.lastLsn)
            THROW 51111, 'The log backup chain after the latest full backup has a gap.', 1;
        WHILE @i <= @n
        BEGIN
            SELECT @f = f, @lastLog = finished FROM @logs WHERE n = @i;
            SET @step = CONCAT(N'restore log ', @i, N' of ', @n, N': ', @f);
            SET @sql = N'RESTORE LOG ' + QUOTENAME(@drill) + N' FROM DISK = N''' + REPLACE(@f, N'''', N'''''') + N''' WITH NORECOVERY, CHECKSUM;';
            EXEC (@sql);
            SET @i += 1;
        END;
        SET @step = N'recover the copy';
        SET @sql = N'RESTORE DATABASE ' + QUOTENAME(@drill) + N' WITH RECOVERY;';
        EXEC (@sql);

        SET @step = N'DBCC CHECKDB on the copy';
        DBCC CHECKDB (@drill) WITH NO_INFOMSGS;

        SET @step = N'verify the audit chains';
        SET @sql = N'EXEC ' + QUOTENAME(@drill) + N'.ops.usp_VerifyAuditChain @FirstBadSeq = @b OUTPUT, @RowsChecked = @r OUTPUT, @LastHash = @h OUTPUT; '
                 + N'SELECT @m = MAX(Seq) FROM ' + QUOTENAME(@drill) + N'.ops.AuditLog;';
        EXEC sys.sp_executesql @sql, N'@b BIGINT OUTPUT, @r BIGINT OUTPUT, @h BINARY(32) OUTPUT, @m BIGINT OUTPUT',
             @b = @bad OUTPUT, @r = @rows OUTPUT, @h = @hash OUTPUT, @m = @maxSeq OUTPUT;
        SET @sql = N'EXEC ' + QUOTENAME(@Db) + N'.ops.usp_VerifyAuditChain @FirstBadSeq = @b OUTPUT, @RowsChecked = @r OUTPUT, @LastHash = @h OUTPUT; '
                 + N'SELECT @a = RowHash FROM ' + QUOTENAME(@Db) + N'.ops.AuditLog WHERE Seq = @m;';
        EXEC sys.sp_executesql @sql, N'@b BIGINT OUTPUT, @r BIGINT OUTPUT, @h BINARY(32) OUTPUT, @m BIGINT, @a BINARY(32) OUTPUT',
             @b = @liveBad OUTPUT, @r = @liveRows OUTPUT, @h = @liveLast OUTPUT, @m = @maxSeq, @a = @liveAtSeq OUTPUT;
        IF @bad IS NOT NULL THROW 51112, 'The audit chain in the restored copy does not verify.', 1;
        IF @liveBad IS NOT NULL THROW 51113, 'The audit chain in the live database does not verify.', 1;
        IF @maxSeq IS NOT NULL AND (@liveAtSeq IS NULL OR @liveAtSeq <> @hash)
            THROW 51114, 'The live audit chain no longer contains the backup''s last audit row: rows were rewritten or removed.', 1;

        SET @step = N'record the result';
        DECLARE @ok NVARCHAR(MAX) = (SELECT @fullFile AS fullBackup, @n AS logBackups, @lastLog AS lastLogFinishedLocal,
                                            @rows AS auditRowsInCopy, @liveRows AS auditRowsLive,
                                            DATEDIFF(SECOND, @t0, SYSUTCDATETIME()) AS seconds
                                     FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
        SET @sql = N'DROP DATABASE ' + QUOTENAME(@drill) + N';';
        EXEC (@sql);
        SET @sql = N'INSERT ' + QUOTENAME(@Db) + N'.ops.SystemEvent (EventType, DetailsJson) VALUES (''RESTORE_DRILL_OK'', @d);';
        EXEC sys.sp_executesql @sql, N'@d NVARCHAR(MAX)', @d = @ok;
    END TRY
    BEGIN CATCH
        -- BACKUP and RESTORE report only their last message here (often 3013), so the step says where it failed.
        DECLARE @err NVARCHAR(MAX) = (SELECT ERROR_NUMBER() AS error, ERROR_MESSAGE() AS message, @step AS step
                                      FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
        BEGIN TRY
            IF DB_ID(@drill) IS NOT NULL BEGIN SET @sql = N'DROP DATABASE ' + QUOTENAME(@drill) + N';'; EXEC (@sql); END;
            SET @sql = N'INSERT ' + QUOTENAME(@Db) + N'.ops.SystemEvent (EventType, DetailsJson) VALUES (''RESTORE_DRILL_FAIL'', @d);';
            EXEC sys.sp_executesql @sql, N'@d NVARCHAR(MAX)', @d = @err;
        END TRY
        BEGIN CATCH
        END CATCH;
        THROW;
    END CATCH;
END;
GO
/* R3, a restore on this PC to the latest moment (Doc 10, 10.7), behind tradingctl restore --to-latest. With @DryRun = 1
   it only checks and returns the plan. Otherwise: a tail-log backup WITH NORECOVERY into @Dir, named as a log backup
   so the copy off the PC takes it too; the latest regular full backup, every log after it in order and the tail,
   restored in place; then CHECKDB and the audit chain check, and a RESTORED_TO_LATEST event. Everything that can be
   checked is checked before the tail-log backup, because after it the database stays RESTORING until the end.
   Errors: 51130 the database isn't ready for it (not ONLINE, not FULL recovery, or in use), 51131 no full backup,
   51132 a gap in the log chain, 51133 a backup file is missing, 51134 a step after the tail failed, and 51135 the
   audit chain of the restored database doesn't verify. */
CREATE OR ALTER PROCEDURE dbo.usp_TradingRestoreToLatest @Db SYSNAME, @Dir NVARCHAR(260), @DryRun BIT = 1
AS
BEGIN
    SET NOCOUNT ON;
    DECLARE @t0 DATETIME2(3) = SYSUTCDATETIME(), @step NVARCHAR(600) = N'start', @state NVARCHAR(60), @model NVARCHAR(60);
    DECLARE @fullId INT, @fullFile NVARCHAR(260), @fullLast NUMERIC(25, 0), @dbGuid UNIQUEIDENTIFIER, @fullFinished DATETIME;
    DECLARE @sql NVARCHAR(MAX), @n INT = 0, @i INT = 1, @f NVARCHAR(260), @users NVARCHAR(MAX), @missing NVARCHAR(MAX);
    DECLARE @tail NVARCHAR(400), @bad BIGINT, @rows BIGINT, @hash BINARY(32), @t DATETIME2(3);
    DECLARE @logs TABLE (n INT IDENTITY(1, 1) PRIMARY KEY, f NVARCHAR(260) NOT NULL, firstLsn NUMERIC(25, 0) NOT NULL,
                         lastLsn NUMERIC(25, 0) NOT NULL, finished DATETIME NOT NULL);
    IF RIGHT(@Dir, 1) NOT IN (N'\', N'/') THROW 51102, 'Dir must end in a slash.', 1;
    SELECT @state = state_desc, @model = recovery_model_desc FROM sys.databases WHERE name = @Db;
    IF @state IS NULL THROW 51101, 'No such database.', 1;
    IF @state <> N'ONLINE'
    BEGIN
        SET @sql = CONCAT(N'The database ', @Db, N' is ', @state, N', not ONLINE, so no tail-log backup can be taken: restore it by hand (Doc 10, 10.7).');
        THROW 51130, @sql, 1;
    END;
    IF @model <> N'FULL'
    BEGIN
        SET @sql = CONCAT(N'The database ', @Db, N' uses the ', @model, N' recovery model, which keeps no log chain to restore.');
        THROW 51130, @sql, 1;
    END;
    SELECT @users = STRING_AGG(CONVERT(NVARCHAR(MAX), CONCAT(ISNULL(NULLIF(s.program_name, N''), N'a program with no name'), N' (', s.login_name, N')')), N', ')
    FROM sys.dm_exec_sessions AS s WHERE s.database_id = DB_ID(@Db) AND s.session_id <> @@SPID;
    IF @users IS NOT NULL
    BEGIN
        SET @sql = CONCAT(N'The database ', @Db, N' is in use by ', @users, N'. Stop tradingd first (net stop tradingd) and close anything else using it.');
        THROW 51130, @sql, 1;
    END;

    SELECT TOP (1) @fullId = b.backup_set_id, @fullFile = mf.physical_device_name, @fullLast = b.last_lsn, @dbGuid = b.database_guid,
           @fullFinished = b.backup_finish_date
    FROM msdb.dbo.backupset AS b JOIN msdb.dbo.backupmediafamily AS mf ON mf.media_set_id = b.media_set_id
    WHERE b.database_name = @Db AND b.type = 'D' AND b.is_copy_only = 0
      AND b.database_guid = (SELECT TOP (1) database_guid FROM msdb.dbo.backupset WHERE database_name = @Db ORDER BY backup_set_id DESC)
    ORDER BY b.backup_finish_date DESC, b.backup_set_id DESC;
    IF @fullId IS NULL THROW 51131, 'No full backup of this database is recorded in msdb.', 1;
    INSERT @logs (f, firstLsn, lastLsn, finished)
    SELECT mf.physical_device_name, b.first_lsn, b.last_lsn, b.backup_finish_date
    FROM msdb.dbo.backupset AS b JOIN msdb.dbo.backupmediafamily AS mf ON mf.media_set_id = b.media_set_id
    WHERE b.database_name = @Db AND b.type = 'L' AND b.is_copy_only = 0 AND b.database_guid = @dbGuid AND b.last_lsn > @fullLast
    ORDER BY b.first_lsn, b.backup_set_id;
    SET @n = @@ROWCOUNT;
    IF EXISTS (SELECT 1 FROM @logs WHERE n = 1 AND firstLsn > @fullLast)
       OR EXISTS (SELECT 1 FROM @logs AS a JOIN @logs AS p ON p.n = a.n - 1 WHERE a.firstLsn <> p.lastLsn)
        THROW 51132, 'The log backup chain after the latest full backup has a gap.', 1;
    SELECT @missing = STRING_AGG(CONVERT(NVARCHAR(MAX), x.f), N', ')
    FROM (SELECT @fullFile AS f UNION ALL SELECT f FROM @logs) AS x
    CROSS APPLY sys.dm_os_file_exists(x.f) AS e WHERE e.file_exists = 0;
    IF @missing IS NOT NULL
    BEGIN
        SET @sql = CONCAT(N'Backup files are missing: ', @missing);
        THROW 51133, @sql, 1;
    END;
    IF @DryRun = 1
    BEGIN
        SELECT @fullFile AS FullBackup, CONVERT(VARCHAR(19), @fullFinished, 120) AS FullFinishedLocal, @n AS LogBackups,
               (SELECT CONVERT(VARCHAR(19), MAX(finished), 120) FROM @logs) AS LastLogFinishedLocal;
        RETURN;
    END;

    BEGIN TRY
        SET @t = SYSUTCDATETIME();
        SET @tail = CONCAT(@Dir, @Db, N'_LOG_', CONVERT(CHAR(8), @t, 112), N'_', REPLACE(REPLACE(CONVERT(CHAR(12), @t, 114), N':', N''), N'.', N''), N'Z.trn');
        SET @step = CONCAT(N'the tail-log backup to ', @tail);
        SET @sql = N'BACKUP LOG ' + QUOTENAME(@Db) + N' TO DISK = N''' + REPLACE(@tail, N'''', N'''''') + N''' WITH INIT, NORECOVERY, CHECKSUM, COMPRESSION, '
                 + N'ENCRYPTION (ALGORITHM = AES_256, SERVER CERTIFICATE = TradingBackupCert);';
        EXEC (@sql);
        INSERT @logs (f, firstLsn, lastLsn, finished) VALUES (@tail, 0, 0, GETDATE());
        SET @n += 1;
        SET @step = CONCAT(N'restore the full backup ', @fullFile);
        SET @sql = N'RESTORE DATABASE ' + QUOTENAME(@Db) + N' FROM DISK = N''' + REPLACE(@fullFile, N'''', N'''''') + N''' WITH NORECOVERY, CHECKSUM;';
        EXEC (@sql);
        WHILE @i <= @n
        BEGIN
            SELECT @f = f FROM @logs WHERE n = @i;
            SET @step = CONCAT(N'restore log ', @i, N' of ', @n, N': ', @f);
            SET @sql = N'RESTORE LOG ' + QUOTENAME(@Db) + N' FROM DISK = N''' + REPLACE(@f, N'''', N'''''') + N''' WITH '
                     + IIF(@i = @n, N'RECOVERY', N'NORECOVERY') + N', CHECKSUM;';
            EXEC (@sql);
            SET @i += 1;
        END;
        SET @step = N'DBCC CHECKDB';
        DBCC CHECKDB (@Db) WITH NO_INFOMSGS;
        SET @step = N'the audit chain check';
        SET @sql = N'EXEC ' + QUOTENAME(@Db) + N'.ops.usp_VerifyAuditChain @FirstBadSeq = @b OUTPUT, @RowsChecked = @r OUTPUT, @LastHash = @h OUTPUT;';
        EXEC sys.sp_executesql @sql, N'@b BIGINT OUTPUT, @r BIGINT OUTPUT, @h BINARY(32) OUTPUT', @b = @bad OUTPUT, @r = @rows OUTPUT, @h = @hash OUTPUT;
    END TRY
    BEGIN CATCH
        SET @sql = CONCAT(N'The restore stopped at ', @step, N': ', ERROR_NUMBER(), N' ', ERROR_MESSAGE(),
                          IIF(@tail IS NULL OR @step LIKE N'the tail-log backup%', N'',
                              CONCAT(N' The database is left RESTORING. The files to restore by hand, in order: ', @fullFile, N', ',
                                     (SELECT STRING_AGG(CONVERT(NVARCHAR(MAX), f), N', ') WITHIN GROUP (ORDER BY n) FROM @logs), N'.')));
        THROW 51134, @sql, 1;
    END CATCH;
    IF @bad IS NOT NULL
    BEGIN
        SET @sql = CONCAT(N'The audit chain of the restored database does not verify, from row ', @bad, N'.');
        THROW 51135, @sql, 1;
    END;
    DECLARE @ok NVARCHAR(MAX) = (SELECT @fullFile AS fullBackup, @n AS logBackups, @tail AS tailBackup, @rows AS auditRows,
                                        DATEDIFF(SECOND, @t0, SYSUTCDATETIME()) AS seconds
                                 FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
    SET @sql = N'INSERT ' + QUOTENAME(@Db) + N'.ops.SystemEvent (EventType, DetailsJson) VALUES (''RESTORED_TO_LATEST'', @d);';
    EXEC sys.sp_executesql @sql, N'@d NVARCHAR(MAX)', @d = @ok;
    SELECT @fullFile AS FullBackup, @n AS LogBackups, @tail AS TailBackup, @rows AS AuditRows, DATEDIFF(SECOND, @t0, SYSUTCDATETIME()) AS Seconds;
END;
GO
