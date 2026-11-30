//! The backups' side of SQL Server (Doc 10, 10.7 and 10.8), for tradingctl and the service's backup monitor: the
//! backup key, a backup through `master.dbo.usp_TradingBackup`, the restore to the latest moment (R3) through
//! `master.dbo.usp_TradingRestoreToLatest`, and the monitor's three queries.
//!
//! Everything here but [`monitor`] runs on a connection to `master` as a sysadmin. A key password reaches SQL Server
//! only as a parameter, never in the text of a batch, and no message here holds it.

use crate::{Client, StoreError};

/// The certificate every backup is encrypted with (db/ops/backup_key_setup.sql).
pub const CERTIFICATE: &str = "TradingBackupCert";
/// Its expiry, as the setup creates it: never renewed (Doc 10, 10.8).
pub const CERTIFICATE_EXPIRY: &str = "20361231";

/// SQL Server's error when a key file exists already: BACKUP CERTIFICATE never overwrites one.
pub const FILE_EXISTS: u32 = 15240;
/// SQL Server's error when Windows' password policy refuses a key password.
pub const PASSWORD_POLICY: u32 = 15118;
/// SQL Server's error when a password doesn't open a private key file.
pub const WRONG_PASSWORD: u32 = 15465;

/// The two key files in `dir`, which ends in a slash.
pub fn key_files(dir: &str) -> [String; 2] {
    [
        format!("{dir}{CERTIFICATE}.cer"),
        format!("{dir}{CERTIFICATE}.pvk"),
    ]
}

/// `dir` with the slash SQL Server's paths need at the end: a backslash unless the path uses forward slashes.
pub fn with_slash(dir: &str) -> String {
    if dir.ends_with(['\\', '/']) {
        dir.to_string()
    } else if dir.contains('/') && !dir.contains('\\') {
        format!("{dir}/")
    } else {
        format!("{dir}\\")
    }
}

/// The backup certificate as master holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Certificate {
    /// `0x` and 40 hex digits.
    pub thumbprint: String,
    /// `yyyy-mm-dd`.
    pub expiry: String,
    /// When its private key was last exported, `yyyy-mm-dd hh:mm:ss` local, or `None` if never.
    pub last_export: Option<String>,
}

/// The certificate, if master has one.
pub async fn certificate(c: &mut Client) -> Result<Option<Certificate>, StoreError> {
    let row = c
        .query(
            "SELECT CONVERT(VARCHAR(66), thumbprint, 1), CONVERT(CHAR(10), expiry_date, 23), \
             CONVERT(VARCHAR(19), pvt_key_last_backup_date, 120) \
             FROM master.sys.certificates WHERE name = @P1;",
            &[&CERTIFICATE],
        )
        .await?
        .into_row()
        .await?;
    Ok(row.map(|r| Certificate {
        thumbprint: r.get::<&str, _>(0).unwrap_or_default().to_string(),
        expiry: r.get::<&str, _>(1).unwrap_or_default().to_string(),
        last_export: r.get::<&str, _>(2).map(str::to_string),
    }))
}

/// Which of the two key files exist in `dir` on the SQL Server machine, as SQL Server sees them.
pub async fn key_files_present(c: &mut Client, dir: &str) -> Result<Vec<String>, StoreError> {
    let mut present = Vec::new();
    for f in key_files(dir) {
        let row = c
            .query(
                "SELECT CAST(file_exists AS INT) FROM sys.dm_os_file_exists(@P1);",
                &[&f.as_str()],
            )
            .await?
            .into_row()
            .await?;
        if row.and_then(|r| r.get::<i32, _>(0)) == Some(1) {
            present.push(f);
        }
    }
    Ok(present)
}

/// What [`export_key`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exported {
    /// The certificate was made now; otherwise the existing one was exported.
    pub created: bool,
    pub certificate: Certificate,
    pub files: [String; 2],
}

/// backup_key_setup.sql: the database master key and the certificate if master lacks them, the folder if it is
/// missing, then both key files, the private key encrypted with `password`. SQL Server writes the files, under its
/// own account, and refuses ([`FILE_EXISTS`]) to overwrite either. Run [`check_key`] afterwards.
pub async fn export_key(c: &mut Client, dir: &str, password: &str) -> Result<Exported, StoreError> {
    let files = key_files(dir);
    let row = c
        .query(
            "SET NOCOUNT ON;
             DECLARE @created BIT = 0;
             IF NOT EXISTS (SELECT 1 FROM master.sys.symmetric_keys WHERE name = N'##MS_DatabaseMasterKey##')
             BEGIN
                 -- The service master key also protects this key, so its own password is never needed on this PC.
                 DECLARE @mk NVARCHAR(400) = N'CREATE MASTER KEY ENCRYPTION BY PASSWORD = N''Mk!' +
                     REPLACE(CONVERT(NVARCHAR(36), NEWID()), N'-', N'') + REPLACE(CONVERT(NVARCHAR(36), NEWID()), N'-', N'') + N''';';
                 EXEC master.sys.sp_executesql @mk;
             END;
             IF NOT EXISTS (SELECT 1 FROM master.sys.certificates WHERE name = N'TradingBackupCert')
             BEGIN
                 EXEC master.sys.sp_executesql
                     N'CREATE CERTIFICATE TradingBackupCert WITH SUBJECT = N''Trading backup encryption'', EXPIRY_DATE = ''20361231'';';
                 SET @created = 1;
             END;
             EXEC master.sys.xp_create_subdir @P1;
             DECLARE @export NVARCHAR(MAX) =
                 N'BACKUP CERTIFICATE TradingBackupCert TO FILE = N''' + REPLACE(@P2, N'''', N'''''') + N''' ' +
                 N'WITH PRIVATE KEY (FILE = N''' + REPLACE(@P3, N'''', N'''''') + N''', ' +
                 N'ENCRYPTION BY PASSWORD = N''' + REPLACE(@P4, N'''', N'''''') + N''');';
             EXEC master.sys.sp_executesql @export;
             SELECT @created;",
            &[&dir, &files[0].as_str(), &files[1].as_str(), &password],
        )
        .await?
        .into_row()
        .await?;
    let created = row.and_then(|r| r.get::<bool, _>(0)).unwrap_or(false);
    let certificate = certificate(c)
        .await?
        .ok_or(StoreError::Shape("the backup certificate after its export"))?;
    Ok(Exported {
        created,
        certificate,
        files,
    })
}

/// backup_key_check.sql: proves that the key files in `dir` hold master's backup certificate and that `password`
/// opens their private key, by loading them into a scratch database, comparing thumbprints and signing a test value.
/// The server's own copy is never touched, and the scratch database is dropped afterwards, also after a failure.
/// `Err(Refused)` says what is wrong with the files or the password.
pub async fn check_key(c: &mut Client, dir: &str, password: &str) -> Result<(), StoreError> {
    c.simple_query(
        "USE master; IF DB_ID(N'TradingKeyCheck') IS NOT NULL DROP DATABASE TradingKeyCheck; \
         CREATE DATABASE TradingKeyCheck;",
    )
    .await?
    .into_results()
    .await?;
    let result = check_in_scratch(c, dir, password).await;
    let dropped = async {
        c.simple_query("USE master; DROP DATABASE TradingKeyCheck;")
            .await?
            .into_results()
            .await?;
        Ok::<(), StoreError>(())
    }
    .await;
    result.and(dropped)
}

async fn check_in_scratch(c: &mut Client, dir: &str, password: &str) -> Result<(), StoreError> {
    let [cer, pvk] = key_files(dir);
    c.simple_query("USE TradingKeyCheck;")
        .await?
        .into_results()
        .await?;
    let loaded = c
        .execute(
            "DECLARE @load NVARCHAR(MAX) =
                 N'CREATE CERTIFICATE KeyFileCopy FROM FILE = N''' + REPLACE(@P1, N'''', N'''''') + N''' ' +
                 N'WITH PRIVATE KEY (FILE = N''' + REPLACE(@P2, N'''', N'''''') + N''', ' +
                 N'DECRYPTION BY PASSWORD = N''' + REPLACE(@P3, N'''', N'''''') + N''', ' +
                 N'ENCRYPTION BY PASSWORD = N''' + REPLACE(@P3, N'''', N'''''') + N''');';
             EXEC (@load);",
            &[&cer.as_str(), &pvk.as_str(), &password],
        )
        .await;
    if let Err(e) = loaded {
        let e = StoreError::from(e);
        return Err(StoreError::Refused(match e.code() {
            Some(WRONG_PASSWORD) => "the password doesn't open the private key".into(),
            _ => format!("the key files in {dir} can't be loaded: {e}"),
        }));
    }
    let row = c
        .query(
            "DECLARE @sig VARBINARY(8000) = SIGNBYCERT(CERT_ID(N'KeyFileCopy'), N'trading key check', @P1);
             SELECT CASE
                 WHEN (SELECT thumbprint FROM sys.certificates WHERE name = N'KeyFileCopy')
                      <> (SELECT thumbprint FROM master.sys.certificates WHERE name = N'TradingBackupCert')
                     OR NOT EXISTS (SELECT 1 FROM master.sys.certificates WHERE name = N'TradingBackupCert')
                     THEN 'the files hold a different certificate from this server''s TradingBackupCert'
                 WHEN @sig IS NULL OR VERIFYSIGNEDBYCERT(CERT_ID(N'KeyFileCopy'), N'trading key check', @sig) <> 1
                     THEN 'the private key could not sign'
                 ELSE '' END;",
            &[&password],
        )
        .await?
        .into_row()
        .await?;
    match row.as_ref().and_then(|r| r.get::<&str, _>(0)) {
        Some("") => Ok(()),
        Some(why) => Err(StoreError::Refused(why.to_string())),
        None => Err(StoreError::Shape("the key check's answer")),
    }
}

/// What a backup is: the regular full, a log, or the copy-only full taken before a migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Full,
    Log,
    Copy,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Full => "FULL",
            Kind::Log => "LOG",
            Kind::Copy => "COPY",
        }
    }
}

/// One backup of `db` into `dir` (ending in a slash) through `master.dbo.usp_TradingBackup`: checksummed,
/// compressed, encrypted and verified. Returns the file's full name.
pub async fn backup(c: &mut Client, db: &str, kind: Kind, dir: &str) -> Result<String, StoreError> {
    let row = c
        .query(
            "SET NOCOUNT ON; DECLARE @f NVARCHAR(400);
             EXEC master.dbo.usp_TradingBackup @Db = @P1, @Type = @P2, @Dir = @P3, @File = @f OUTPUT;
             SELECT @f;",
            &[&db, &kind.as_str(), &dir],
        )
        .await?
        .into_row()
        .await?;
    row.and_then(|r| r.get::<&str, _>(0).map(str::to_string))
        .ok_or(StoreError::Shape("the backup's file name"))
}

/// Whether the backup procedures are installed (db/ops/backup_procs.sql).
pub async fn procedures_installed(c: &mut Client) -> Result<bool, StoreError> {
    let row = c
        .simple_query("SELECT IIF(OBJECT_ID(N'master.dbo.usp_TradingBackup', N'P') IS NULL, 0, 1);")
        .await?
        .into_row()
        .await?;
    Ok(row.and_then(|r| r.get::<i32, _>(0)) == Some(1))
}

/// What a restore to the latest moment will restore: checked, and nothing changed yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestorePlan {
    pub full_backup: String,
    /// `yyyy-mm-dd hh:mm:ss`, the server's local time.
    pub full_finished: String,
    pub log_backups: i32,
    pub last_log_finished: Option<String>,
}

/// What a restore to the latest moment did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restored {
    pub full_backup: String,
    /// The log backups restored, the tail-log backup included.
    pub log_backups: i32,
    pub tail_backup: String,
    pub audit_rows: i64,
    pub seconds: i32,
}

/// The checks of [`restore_to_latest`] without the restore: the database is ONLINE, in FULL recovery and used by
/// nobody else, and its latest full backup and every log after it are recorded and present.
pub async fn restore_plan(c: &mut Client, db: &str, dir: &str) -> Result<RestorePlan, StoreError> {
    let row = c
        .query(
            "EXEC master.dbo.usp_TradingRestoreToLatest @Db = @P1, @Dir = @P2, @DryRun = 1;",
            &[&db, &dir],
        )
        .await?
        .into_row()
        .await?
        .ok_or(StoreError::Shape("the restore plan"))?;
    Ok(RestorePlan {
        full_backup: row.get::<&str, _>(0).unwrap_or_default().to_string(),
        full_finished: row.get::<&str, _>(1).unwrap_or_default().to_string(),
        log_backups: row.get::<i32, _>(2).unwrap_or_default(),
        last_log_finished: row.get::<&str, _>(3).map(str::to_string),
    })
}

/// R3 (Doc 10, 10.7): a tail-log backup into `dir`, then the latest full backup, every log after it and the tail,
/// restored in place, then CHECKDB and the audit chain check. On a failure after the tail-log backup the database is
/// left RESTORING, and the error (51134) lists the files to restore by hand.
pub async fn restore_to_latest(
    c: &mut Client,
    db: &str,
    dir: &str,
) -> Result<Restored, StoreError> {
    let row = c
        .query(
            "EXEC master.dbo.usp_TradingRestoreToLatest @Db = @P1, @Dir = @P2, @DryRun = 0;",
            &[&db, &dir],
        )
        .await?
        .into_row()
        .await?
        .ok_or(StoreError::Shape("the restore's result"))?;
    Ok(Restored {
        full_backup: row.get::<&str, _>(0).unwrap_or_default().to_string(),
        log_backups: row.get::<i32, _>(1).unwrap_or_default(),
        tail_backup: row.get::<&str, _>(2).unwrap_or_default().to_string(),
        audit_rows: row.get::<i64, _>(3).unwrap_or_default(),
        seconds: row.get::<i32, _>(4).unwrap_or_default(),
    })
}

/// How long ago the newest regular backup of one database finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupAge {
    pub database: String,
    pub kind: Kind,
    /// `None` when msdb records none.
    pub age_minutes: Option<i32>,
}

/// The backup certificate, as the monitor sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertificateState {
    /// `yyyy-mm-dd`.
    pub expiry: String,
    pub days_left: i32,
    /// Whether its private key was ever exported (tradingctl backup init-key).
    pub exported: bool,
}

/// What the monitor's three queries read (Doc 10, 10.8; db/ops/backup_monitor.sql).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// The full backups of `db`, master and msdb, and the log backups of `db`.
    pub ages: Vec<BackupAge>,
    pub suspect_pages: i32,
    /// `None` when master has no backup certificate, or the login can't see it.
    pub certificate: Option<CertificateState>,
}

/// The monitor's three queries, with only the rights backup_monitor.sql grants the service's login: the newest
/// regular backups, the suspect pages, and the certificate. Copy-only backups don't count.
pub async fn monitor(c: &mut Client, db: &str) -> Result<Reading, StoreError> {
    let rows = c
        .query(
            "SELECT d.name, t.type, DATEDIFF(MINUTE, MAX(b.backup_finish_date), GETDATE())
             FROM (VALUES (@P1), (N'master'), (N'msdb')) AS d(name)
             CROSS JOIN (VALUES ('D'), ('L')) AS t(type)
             LEFT JOIN msdb.dbo.backupset AS b ON b.database_name = d.name AND b.type = t.type AND b.is_copy_only = 0
             WHERE t.type = 'D' OR d.name = @P1
             GROUP BY d.name, t.type
             ORDER BY t.type, IIF(d.name = @P1, 0, 1), d.name;",
            &[&db],
        )
        .await?
        .into_first_result()
        .await?;
    let ages = rows
        .iter()
        .map(|r| BackupAge {
            database: r.get::<&str, _>(0).unwrap_or_default().to_string(),
            kind: if r.get::<&str, _>(1) == Some("L") {
                Kind::Log
            } else {
                Kind::Full
            },
            age_minutes: r.get::<i32, _>(2),
        })
        .collect();
    let suspect = c
        .simple_query("SELECT COUNT(*) FROM msdb.dbo.suspect_pages;")
        .await?
        .into_row()
        .await?
        .and_then(|r| r.get::<i32, _>(0))
        .unwrap_or_default();
    let cert = c
        .query(
            "SELECT CONVERT(CHAR(10), expiry_date, 23), DATEDIFF(DAY, GETDATE(), expiry_date),
                    IIF(pvt_key_last_backup_date IS NULL, 0, 1)
             FROM master.sys.certificates WHERE name = @P1;",
            &[&CERTIFICATE],
        )
        .await?
        .into_row()
        .await?
        .map(|r| CertificateState {
            expiry: r.get::<&str, _>(0).unwrap_or_default().to_string(),
            days_left: r.get::<i32, _>(1).unwrap_or_default(),
            exported: r.get::<i32, _>(2) == Some(1),
        });
    Ok(Reading {
        ages,
        suspect_pages: suspect,
        certificate: cert,
    })
}
