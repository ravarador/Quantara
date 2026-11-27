/* backup_key_setup.sql : one-time. Creates the certificate that encrypts every Trading backup, then writes a copy of it
   and its private key to $(KeyDir). Run as a sysadmin. Safe to re-run: an existing certificate is kept and exported again.
   tradingctl backup init-key wraps this script and asks for the password without echoing it.
   KeyDir must not already hold the two files: SQL Server never overwrites them.
   Move both files and the password OFF this PC (a USB key and your password manager): without them no backup can be
   restored on another PC, and anyone who has them can read your backups.
   sqlcmd variables: KeyDir (folder on the SQL Server machine, ending in a slash), KeyPassword (no single quotes). */
SET NOCOUNT ON;
USE master;
IF NOT EXISTS (SELECT 1 FROM sys.symmetric_keys WHERE name = N'##MS_DatabaseMasterKey##')
BEGIN
    -- The service master key also protects this key, so its own password is never needed on this PC.
    -- Recovery on a new PC uses the certificate files below, not this key.
    DECLARE @mk NVARCHAR(100) = CONCAT(N'Mk!', REPLACE(CONVERT(NVARCHAR(36), NEWID()), N'-', N''), REPLACE(CONVERT(NVARCHAR(36), NEWID()), N'-', N''));
    DECLARE @createMk NVARCHAR(400) = N'CREATE MASTER KEY ENCRYPTION BY PASSWORD = N''' + @mk + N''';';
    EXEC (@createMk);
END;
IF NOT EXISTS (SELECT 1 FROM sys.certificates WHERE name = N'TradingBackupCert')
    CREATE CERTIFICATE TradingBackupCert WITH SUBJECT = N'Trading backup encryption', EXPIRY_DATE = '20361231';
DECLARE @cer NVARCHAR(400) = N'$(KeyDir)TradingBackupCert.cer', @pvk NVARCHAR(400) = N'$(KeyDir)TradingBackupCert.pvk';
DECLARE @export NVARCHAR(MAX) =
    N'BACKUP CERTIFICATE TradingBackupCert TO FILE = N''' + REPLACE(@cer, N'''', N'''''') + N''' ' +
    N'WITH PRIVATE KEY (FILE = N''' + REPLACE(@pvk, N'''', N'''''') + N''', ENCRYPTION BY PASSWORD = N''$(KeyPassword)'');';
BEGIN TRY
    EXEC (@export);
END TRY
BEGIN CATCH
    IF ERROR_NUMBER() = 15240
        THROW 51120, 'Could not write the key files: they may already exist in KeyDir. Use an empty folder.', 1;
    THROW;
END CATCH;
SELECT name, CONVERT(VARCHAR(66), thumbprint, 1) AS thumbprint, expiry_date, pvt_key_encryption_type_desc
FROM sys.certificates WHERE name = N'TradingBackupCert';
GO
