/* backup_monitor.sql : lets the service's login read backup history and the suspect-pages list in msdb, and see the
   backup certificate's expiry and last export in master, and nothing else there. Run as a sysadmin, after
   backup_key_setup.sql. sqlcmd variable: ServiceLogin, for example NT SERVICE\tradingd.
   tradingd runs the three queries at the end every 15 minutes and raises an alert when a log backup is over 35 minutes
   old, a full backup of Trading, master or msdb is over 26 hours old, any suspect page is recorded, the certificate is
   missing, its private key was never exported, or it expires within 180 days. */
SET NOCOUNT ON;
USE msdb;
IF DATABASE_PRINCIPAL_ID(N'$(ServiceLogin)') IS NULL
    CREATE USER [$(ServiceLogin)] FOR LOGIN [$(ServiceLogin)];
GRANT SELECT ON dbo.backupset TO [$(ServiceLogin)];
GRANT SELECT ON dbo.suspect_pages TO [$(ServiceLogin)];
GO
USE master;
IF DATABASE_PRINCIPAL_ID(N'$(ServiceLogin)') IS NULL
    CREATE USER [$(ServiceLogin)] FOR LOGIN [$(ServiceLogin)];
-- Without this the login sees no row for the certificate. It shows the expiry and thumbprint, never the private key.
GRANT VIEW DEFINITION ON CERTIFICATE::TradingBackupCert TO [$(ServiceLogin)];
GO
/* The queries tradingd runs (shown here for reference and used by the tests):

SELECT d.name AS DatabaseName, t.type AS BackupType, MAX(b.backup_finish_date) AS LastFinishedLocal,
       DATEDIFF(MINUTE, MAX(b.backup_finish_date), GETDATE()) AS AgeMinutes
FROM (VALUES (N'Trading'), (N'master'), (N'msdb')) AS d(name)
CROSS JOIN (VALUES ('D'), ('L')) AS t(type)
LEFT JOIN msdb.dbo.backupset AS b ON b.database_name = d.name AND b.type = t.type AND b.is_copy_only = 0
WHERE t.type = 'D' OR d.name = N'Trading'
GROUP BY d.name, t.type;

SELECT COUNT(*) AS SuspectPages FROM msdb.dbo.suspect_pages;

SELECT expiry_date, pvt_key_last_backup_date FROM master.sys.certificates WHERE name = N'TradingBackupCert';
*/
