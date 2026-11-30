/* T005__backup_encryption.sql : encrypted backups, the key files, the restore drill and what the drill catches.
   TEST SERVER ONLY: it drops and re-creates the backup certificate to prove that the key files alone are enough on a
   new PC, and restores the test database in place. Run as a sysadmin from master, after ops/backup_procs.sql and
   ops/backup_key_setup.sql. sqlcmd variables: DbName (test database), BackupDir and KeyDir (ending in a slash), KeyPassword. */
SET NOCOUNT ON;
IF N'$(DbName)' = N'Trading' THROW 50000, 'T005 is for a test database only.', 1;
GO
CREATE TABLE #r (Id INT IDENTITY PRIMARY KEY, Name NVARCHAR(200) NOT NULL, Ok BIT NOT NULL, Detail NVARCHAR(2000) NULL);
CREATE TABLE #f (k VARCHAR(10) PRIMARY KEY, v NVARCHAR(400) NOT NULL);
INSERT #f VALUES ('thumb', CONVERT(NVARCHAR(400), (SELECT thumbprint FROM master.sys.certificates WHERE name = N'TradingBackupCert'), 1));
INSERT #r (Name, Ok, Detail)
SELECT N'Backup certificate exists, expires 2036-12-31, private key protected by the master key',
       IIF(EXISTS (SELECT 1 FROM master.sys.certificates WHERE name = N'TradingBackupCert' AND expiry_date = '20361231'
                   AND pvt_key_encryption_type = 'MK'), 1, 0), (SELECT v FROM #f WHERE k = 'thumb');
GO
/* ---------------------------------------------------------------- 1. encrypted backups through the procedure */
DECLARE @full NVARCHAR(400), @log NVARCHAR(400);
EXEC master.dbo.usp_TradingBackup @Db = N'$(DbName)', @Type = 'FULL', @Dir = N'$(BackupDir)', @File = @full OUTPUT;
INSERT [$(DbName)].ops.SystemEvent (EventType) VALUES ('T005_MARK1');
EXEC master.dbo.usp_TradingBackup @Db = N'$(DbName)', @Type = 'LOG', @Dir = N'$(BackupDir)', @File = @log OUTPUT;
INSERT #f VALUES ('full', @full), ('log', @log);
INSERT #r (Name, Ok, Detail)
SELECT N'Full and log backups are AES-256 encrypted, compressed (standard compression) and checksummed',
       IIF(COUNT(*) = 2 AND MIN(b.key_algorithm) = 'aes_256' AND MAX(b.key_algorithm) = 'aes_256'
           AND MIN(b.encryptor_type) LIKE 'CERTIFICATE%' AND MIN(b.compression_algorithm) = 'MS_XPRESS' AND MAX(b.compression_algorithm) = 'MS_XPRESS'
           AND MIN(CAST(b.has_backup_checksums AS INT)) = 1, 1, 0),
       CONCAT(COUNT(*), N' sets; ', MIN(b.key_algorithm), N' ', MIN(b.encryptor_type), N' ', MIN(b.compression_algorithm))
FROM msdb.dbo.backupset AS b JOIN msdb.dbo.backupmediafamily AS mf ON mf.media_set_id = b.media_set_id
WHERE mf.physical_device_name IN (@full, @log);
INSERT #r (Name, Ok, Detail)
SELECT N'Backup file names carry the UTC time and sort in backup order',
       IIF(@full LIKE N'%$(DbName)_FULL_20[0-9][0-9][01][0-9][0-3][0-9]_[0-2][0-9][0-5][0-9][0-5][0-9][0-9][0-9][0-9]Z.bak'
           AND @log LIKE N'%$(DbName)_LOG_20%Z.trn' AND SUBSTRING(@full, LEN(N'$(BackupDir)$(DbName)_FULL_') + 1, 19) < SUBSTRING(@log, LEN(N'$(BackupDir)$(DbName)_LOG_') + 1, 19), 1, 0),
       CONCAT(@full, N' | ', @log);
GO
/* ---------------------------------------------------------------- 2. the restore drill on good backups */
DECLARE @e INT = 0, @m NVARCHAR(2000) = NULL;
BEGIN TRY EXEC master.dbo.usp_TradingRestoreDrill @Db = N'$(DbName)'; END TRY
BEGIN CATCH SELECT @e = ERROR_NUMBER(), @m = ERROR_MESSAGE(); END CATCH;
DECLARE @last VARCHAR(24), @json NVARCHAR(MAX);
SELECT TOP (1) @last = EventType, @json = DetailsJson FROM [$(DbName)].ops.SystemEvent ORDER BY Seq DESC;
INSERT #r (Name, Ok, Detail) VALUES (N'Restore drill passes on good backups and records RESTORE_DRILL_OK with one log backup',
       IIF(@e = 0 AND @last = 'RESTORE_DRILL_OK' AND JSON_VALUE(@json, '$.logBackups') = '1', 1, 0), CONCAT(@e, N' ', @m, N' ', @json));
INSERT #r (Name, Ok, Detail) VALUES (N'Restore drill drops its scratch copy', IIF(DB_ID(N'$(DbName)_RestoreDrill') IS NULL, 1, 0), NULL);
GO
/* ---------------------------------------------------------------- 2b. a copy-only backup, as taken before every migration */
DECLARE @copy NVARCHAR(400), @full NVARCHAR(400) = (SELECT v FROM #f WHERE k = 'full');
EXEC master.dbo.usp_TradingBackup @Db = N'$(DbName)', @Type = 'COPY', @Dir = N'$(BackupDir)', @File = @copy OUTPUT;
INSERT #r (Name, Ok, Detail)
SELECT N'A copy-only backup is a full backup marked copy-only, encrypted, compressed and named _COPY_',
       IIF(COUNT(*) = 1 AND MIN(b.type) = 'D' AND MIN(CAST(b.is_copy_only AS INT)) = 1 AND MIN(b.key_algorithm) = 'aes_256'
           AND MIN(b.compression_algorithm) = 'MS_XPRESS' AND @copy LIKE N'%$(DbName)_COPY_20%Z.bak', 1, 0),
       CONCAT(@copy, N' ', MIN(b.type), N' ', MIN(CAST(b.is_copy_only AS INT)))
FROM msdb.dbo.backupset AS b JOIN msdb.dbo.backupmediafamily AS mf ON mf.media_set_id = b.media_set_id
WHERE mf.physical_device_name = @copy;
DECLARE @e INT = 0, @m NVARCHAR(2000) = NULL, @json NVARCHAR(MAX);
BEGIN TRY EXEC master.dbo.usp_TradingRestoreDrill @Db = N'$(DbName)'; END TRY
BEGIN CATCH SELECT @e = ERROR_NUMBER(), @m = ERROR_MESSAGE(); END CATCH;
SELECT TOP (1) @json = DetailsJson FROM [$(DbName)].ops.SystemEvent WHERE EventType LIKE 'RESTORE_DRILL%' ORDER BY Seq DESC;
INSERT #r (Name, Ok, Detail) VALUES (N'The drill ignores the copy-only backup and restores the regular full backup and its log',
       IIF(@e = 0 AND JSON_VALUE(@json, '$.fullBackup') = @full AND JSON_VALUE(@json, '$.logBackups') = '1', 1, 0), CONCAT(@e, N' ', @m, N' ', @json));
GO
/* ---------------------------------------------------------------- 3. tampering after the backup */
CREATE TABLE #audit (Seq BIGINT PRIMARY KEY, DetailsJson NVARCHAR(MAX) NULL, PrevHash BINARY(32) NOT NULL, RowHash BINARY(32) NOT NULL);
INSERT #audit SELECT Seq, DetailsJson, PrevHash, RowHash FROM [$(DbName)].ops.AuditLog;
INSERT #r (Name, Ok, Detail) SELECT N'Test data: the audit log has rows to tamper with', IIF(COUNT(*) >= 3, 1, 0), CONCAT(COUNT(*), N' rows') FROM #audit;
-- 3a. a sysadmin edits one row and leaves the hashes alone
EXEC [$(DbName)].sys.sp_executesql N'DISABLE TRIGGER ops.TR_AuditLog_AppendOnly ON ops.AuditLog;
UPDATE ops.AuditLog SET DetailsJson = N''{"riskPerTradePct":5.0}'' WHERE Seq = (SELECT MIN(Seq) FROM ops.AuditLog);
ENABLE TRIGGER ops.TR_AuditLog_AppendOnly ON ops.AuditLog;';
DECLARE @e INT = 0, @m NVARCHAR(2000) = NULL;
BEGIN TRY EXEC master.dbo.usp_TradingRestoreDrill @Db = N'$(DbName)'; END TRY
BEGIN CATCH SELECT @e = ERROR_NUMBER(), @m = ERROR_MESSAGE(); END CATCH;
INSERT #r (Name, Ok, Detail) VALUES (N'Drill fails (51113) when a live audit row was edited',
       IIF(@e = 51113 AND (SELECT TOP (1) EventType FROM [$(DbName)].ops.SystemEvent ORDER BY Seq DESC) = 'RESTORE_DRILL_FAIL', 1, 0), CONCAT(@e, N' ', @m));
GO
-- 3b. a sysadmin edits the row and recomputes every hash after it, so the live chain verifies again
EXEC [$(DbName)].sys.sp_executesql N'DISABLE TRIGGER ops.TR_AuditLog_AppendOnly ON ops.AuditLog;
DECLARE @prev BINARY(32) = CAST(REPLICATE(CHAR(0), 32) AS BINARY(32)), @s BIGINT = 0;
WHILE 1 = 1
BEGIN
    SELECT TOP (1) @s = Seq FROM ops.AuditLog WHERE Seq > @s ORDER BY Seq;
    IF @@ROWCOUNT = 0 BREAK;
    UPDATE ops.AuditLog SET PrevHash = @prev,
           RowHash = HASHBYTES(''SHA2_256'', ops.fn_AuditCanonical(AuditId, OccurredUtc, Actor, Action, Env, EntityType, EntityId, DetailsJson, @prev))
    WHERE Seq = @s;
    SELECT @prev = RowHash FROM ops.AuditLog WHERE Seq = @s;
END;
ENABLE TRIGGER ops.TR_AuditLog_AppendOnly ON ops.AuditLog;';
DECLARE @bad BIGINT, @rows BIGINT, @h BINARY(32);
EXEC [$(DbName)].ops.usp_VerifyAuditChain @FirstBadSeq = @bad OUTPUT, @RowsChecked = @rows OUTPUT, @LastHash = @h OUTPUT;
INSERT #r (Name, Ok, Detail) VALUES (N'A consistent rewrite passes the live chain check on its own', IIF(@bad IS NULL AND @rows >= 3, 1, 0), CONCAT(N'first bad ', @bad));
DECLARE @e INT = 0, @m NVARCHAR(2000) = NULL;
BEGIN TRY EXEC master.dbo.usp_TradingRestoreDrill @Db = N'$(DbName)'; END TRY
BEGIN CATCH SELECT @e = ERROR_NUMBER(), @m = ERROR_MESSAGE(); END CATCH;
INSERT #r (Name, Ok, Detail) VALUES (N'Drill fails (51114) on the consistent rewrite, because the backup holds the old hashes', IIF(@e = 51114, 1, 0), CONCAT(@e, N' ', @m));
GO
-- 3c. put the original rows back; the drill passes again
EXEC [$(DbName)].sys.sp_executesql N'DISABLE TRIGGER ops.TR_AuditLog_AppendOnly ON ops.AuditLog;
UPDATE a SET DetailsJson = o.DetailsJson, PrevHash = o.PrevHash, RowHash = o.RowHash FROM ops.AuditLog AS a JOIN #audit AS o ON o.Seq = a.Seq;
ENABLE TRIGGER ops.TR_AuditLog_AppendOnly ON ops.AuditLog;';
DECLARE @e INT = 0, @m NVARCHAR(2000) = NULL;
BEGIN TRY EXEC master.dbo.usp_TradingRestoreDrill @Db = N'$(DbName)'; END TRY
BEGIN CATCH SELECT @e = ERROR_NUMBER(), @m = ERROR_MESSAGE(); END CATCH;
INSERT #r (Name, Ok, Detail) VALUES (N'Drill passes again once the original rows are back', IIF(@e = 0, 1, 0), CONCAT(@e, N' ', @m));
GO
/* ---------------------------------------------------------------- 4. a new PC: only the backup files and the key files */
DROP CERTIFICATE TradingBackupCert;
DECLARE @full NVARCHAR(400) = (SELECT v FROM #f WHERE k = 'full'), @e INT = 0, @m NVARCHAR(2000) = NULL;
BEGIN TRY RESTORE VERIFYONLY FROM DISK = @full WITH CHECKSUM; END TRY
BEGIN CATCH SELECT @e = ERROR_NUMBER(), @m = ERROR_MESSAGE(); END CATCH;
INSERT #r (Name, Ok, Detail) VALUES (N'Without the certificate an encrypted backup cannot even be verified', IIF(@e <> 0, 1, 0), CONCAT(@e, N' ', @m));
GO
DECLARE @create NVARCHAR(MAX) = N'CREATE CERTIFICATE TradingBackupCert FROM FILE = N''$(KeyDir)TradingBackupCert.cer''
    WITH PRIVATE KEY (FILE = N''$(KeyDir)TradingBackupCert.pvk'', DECRYPTION BY PASSWORD = N''$(KeyPassword)'');';
EXEC master.sys.sp_executesql @create;
INSERT #r (Name, Ok, Detail)
SELECT N'Certificate re-created from the key files has the same thumbprint',
       IIF(CONVERT(NVARCHAR(400), c.thumbprint, 1) = (SELECT v FROM #f WHERE k = 'thumb'), 1, 0), CONVERT(NVARCHAR(400), c.thumbprint, 1)
FROM master.sys.certificates AS c WHERE c.name = N'TradingBackupCert';
GO
DECLARE @full NVARCHAR(400) = (SELECT v FROM #f WHERE k = 'full'), @log NVARCHAR(400) = (SELECT v FROM #f WHERE k = 'log');
DECLARE @data NVARCHAR(260) = CAST(SERVERPROPERTY('InstanceDefaultDataPath') AS NVARCHAR(260)),
        @logp NVARCHAR(260) = CAST(SERVERPROPERTY('InstanceDefaultLogPath') AS NVARCHAR(260));
DECLARE @mdf NVARCHAR(400) = @data + N'$(DbName)_DR.mdf', @ldf NVARCHAR(400) = @logp + N'$(DbName)_DR_log.ldf';
IF DB_ID(N'$(DbName)_DR') IS NOT NULL DROP DATABASE [$(DbName)_DR];
RESTORE DATABASE [$(DbName)_DR] FROM DISK = @full
    WITH MOVE N'$(DbName)' TO @mdf, MOVE N'$(DbName)_log' TO @ldf, NORECOVERY, CHECKSUM;
RESTORE LOG [$(DbName)_DR] FROM DISK = @log WITH RECOVERY, CHECKSUM;
INSERT #r (Name, Ok, Detail) VALUES (N'Restore from the files alone (no msdb history) brings back the marker',
       IIF(EXISTS (SELECT 1 FROM [$(DbName)_DR].ops.SystemEvent WHERE EventType = 'T005_MARK1'), 1, 0), NULL);
DROP DATABASE [$(DbName)_DR];
GO
/* ---------------------------------------------------------------- 5. restore in place without losing the last minutes */
INSERT [$(DbName)].ops.SystemEvent (EventType) VALUES ('T005_TAIL');
DECLARE @t DATETIME2(3) = SYSUTCDATETIME();
DECLARE @tail NVARCHAR(400) = CONCAT(N'$(BackupDir)$(DbName)_TAIL_', CONVERT(CHAR(8), @t, 112), N'_', REPLACE(REPLACE(CONVERT(CHAR(12), @t, 114), N':', N''), N'.', N''), N'Z.trn');
BACKUP LOG [$(DbName)] TO DISK = @tail
    WITH INIT, NORECOVERY, CHECKSUM, COMPRESSION, ENCRYPTION (ALGORITHM = AES_256, SERVER CERTIFICATE = TradingBackupCert);
INSERT #r (Name, Ok, Detail) SELECT N'Tail-log backup leaves the database RESTORING, so nothing can change after it',
       IIF(state_desc = 'RESTORING', 1, 0), state_desc FROM sys.databases WHERE name = N'$(DbName)';
DECLARE @full NVARCHAR(400) = (SELECT v FROM #f WHERE k = 'full'), @log NVARCHAR(400) = (SELECT v FROM #f WHERE k = 'log');
RESTORE DATABASE [$(DbName)] FROM DISK = @full WITH NORECOVERY, CHECKSUM;
RESTORE LOG [$(DbName)] FROM DISK = @log WITH NORECOVERY, CHECKSUM;
RESTORE LOG [$(DbName)] FROM DISK = @tail WITH RECOVERY, CHECKSUM;
INSERT #r (Name, Ok, Detail) SELECT N'In-place restore with the tail keeps the row written after the last log backup, despite the copy-only backup in between',
       IIF(state_desc = 'ONLINE' AND EXISTS (SELECT 1 FROM [$(DbName)].ops.SystemEvent WHERE EventType = 'T005_TAIL'), 1, 0), state_desc
FROM sys.databases WHERE name = N'$(DbName)';
DECLARE @bad BIGINT, @rows BIGINT, @h BINARY(32);
EXEC [$(DbName)].ops.usp_VerifyAuditChain @FirstBadSeq = @bad OUTPUT, @RowsChecked = @rows OUTPUT, @LastHash = @h OUTPUT;
INSERT #r (Name, Ok, Detail) VALUES (N'Audit chain verifies after the in-place restore', IIF(@bad IS NULL, 1, 0), CONCAT(@rows, N' rows'));
GO
/* ---------------------------------------------------------------- report */
SELECT Id, IIF(Ok = 1, 'PASS', 'FAIL') AS Result, Name, IIF(Ok = 1, NULL, Detail) AS Detail FROM #r ORDER BY Id;
SELECT SUM(CAST(Ok AS INT)) AS Passed, SUM(1 - CAST(Ok AS INT)) AS Failed, COUNT(*) AS Total FROM #r;
IF EXISTS (SELECT 1 FROM #r WHERE Ok = 0) THROW 50002, 'Some backup tests failed.', 1;
GO
