/* backup_key_check.sql : proves that the certificate files in $(KeyDir) are the server's backup certificate and that
   the password opens the private key, without touching the server's own copy. Loads the files into a scratch database,
   compares thumbprints, signs and verifies a test value with the private key, then drops the scratch database.
   Run as a sysadmin after backup_key_setup.sql, and again whenever you move the files.
   sqlcmd variables: KeyDir (ending in a slash), KeyPassword. Prints PASS or FAIL. */
SET NOCOUNT ON;
USE master;
IF DB_ID(N'TradingKeyCheck') IS NOT NULL DROP DATABASE TradingKeyCheck;
CREATE DATABASE TradingKeyCheck;
GO
USE TradingKeyCheck;
DECLARE @result VARCHAR(200);
BEGIN TRY
    DECLARE @load NVARCHAR(MAX) =
        N'CREATE CERTIFICATE KeyFileCopy FROM FILE = N''$(KeyDir)TradingBackupCert.cer'' ' +
        N'WITH PRIVATE KEY (FILE = N''$(KeyDir)TradingBackupCert.pvk'', DECRYPTION BY PASSWORD = N''$(KeyPassword)'', ' +
        N'ENCRYPTION BY PASSWORD = N''$(KeyPassword)'');';
    EXEC (@load);
    DECLARE @sig VARBINARY(8000) = SIGNBYCERT(CERT_ID(N'KeyFileCopy'), N'trading key check', N'$(KeyPassword)');
    SET @result = CASE
        WHEN (SELECT thumbprint FROM sys.certificates WHERE name = N'KeyFileCopy')
             <> (SELECT thumbprint FROM master.sys.certificates WHERE name = N'TradingBackupCert')
            THEN 'FAIL the files hold a different certificate'
        WHEN @sig IS NULL OR VERIFYSIGNEDBYCERT(CERT_ID(N'KeyFileCopy'), N'trading key check', @sig) <> 1
            THEN 'FAIL the private key could not sign'
        ELSE 'PASS the key files match the server certificate and the password opens the private key' END;
END TRY
BEGIN CATCH
    SET @result = CONCAT('FAIL ', ERROR_NUMBER(), ' ', LEFT(ERROR_MESSAGE(), 150));
END CATCH;
SELECT @result AS KeyCheck;
GO
USE master;
DROP DATABASE TradingKeyCheck;
GO
