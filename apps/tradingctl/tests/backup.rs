//! `tradingctl backup init-key` and `check-key`, `restore --to-latest` and the copy-only backup before a migration
//! (Doc 10, 10.7 and 10.8; Stage 5, B46), against the test server, with a scripted person in place of the console.
//!
//! The backup files go to a folder of their own under the server's default backup folder, which SQL Server makes and
//! empties again. Two kinds of test, because the backup key is the server's own:
//!
//! * The key test exports the server's backup certificate with a test password, so it runs only where
//!   TRADING_TEST_SQL_BACKUPS=1 says the server is a throw-away one, as in this project's container. Like T005 and
//!   T006 it never runs against the SQL Server on your PC (Doc 13, 13.4).
//! * The restore and migrate tests back up and restore their own database only. They install the procedures and the
//!   certificate where TRADING_TEST_SQL_BACKUPS=1, and elsewhere run once the backups are set up (Doc 11, 11.8),
//!   saying so and passing when they aren't.

mod common;

use common::{TestDb, config, random_password, settings};
use ops::secrets::Secret;
use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::process::Command;
use store::backups;
use tradingctl::backup;
use tradingctl::terminal::Terminal;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Visible,
    Hidden,
}

use Shown::{Hidden, Visible};

/// A person who types the scripted answers in order, and what the command showed them.
struct Script {
    answers: VecDeque<(Shown, String)>,
    screen: Vec<String>,
}

impl Script {
    fn new(answers: &[(Shown, &str)]) -> Script {
        Script {
            answers: answers.iter().map(|(s, a)| (*s, a.to_string())).collect(),
            screen: Vec::new(),
        }
    }

    fn screen(&self) -> String {
        self.screen.join("\n")
    }

    fn finished(&self) {
        assert!(
            self.answers.is_empty(),
            "{} answers were never asked for",
            self.answers.len()
        );
    }
}

impl Terminal for Script {
    fn visible(&mut self, prompt: &str) -> io::Result<String> {
        self.screen.push(prompt.to_string());
        match self.answers.pop_front() {
            Some((Visible, a)) => {
                self.screen.push(a.clone());
                Ok(a)
            }
            other => panic!("{prompt:?} asked for a visible answer, and the script has {other:?}"),
        }
    }

    fn hidden(&mut self, prompt: &str) -> io::Result<Secret> {
        self.screen.push(prompt.to_string());
        match self.answers.pop_front() {
            Some((Hidden, a)) => Ok(Secret::new(a)),
            other => panic!("{prompt:?} asked for a hidden answer, and the script has {other:?}"),
        }
    }

    fn say(&mut self, text: &str) {
        self.screen.push(text.to_string());
    }
}

fn throwaway_server() -> bool {
    std::env::var("TRADING_TEST_SQL_BACKUPS").as_deref() == Ok("1")
}

async fn master() -> store::Client {
    store::connect(&settings("master"))
        .await
        .expect("connect to master")
}

async fn sql(c: &mut store::Client, text: &str) {
    c.simple_query(text)
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
}

/// A new, empty folder for this test's files on the SQL Server machine, made by SQL Server under its default backup
/// folder. Ends in a slash.
async fn server_dir(c: &mut store::Client, tag: &str) -> String {
    let row = c
        .simple_query("SELECT CAST(SERVERPROPERTY('InstanceDefaultBackupPath') AS NVARCHAR(260));")
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap();
    let base = backups::with_slash(row.get::<&str, _>(0).unwrap());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let dir = backups::with_slash(&format!(
        "{base}tradingctl-tests-{tag}-{}-{nanos}",
        std::process::id()
    ));
    c.execute("EXEC master.sys.xp_create_subdir @P1;", &[&dir.as_str()])
        .await
        .unwrap();
    dir
}

/// Deletes the files in `dir`, as SQL Server: the test's backups and key files never stay behind.
async fn empty_server_dir(dir: &str) {
    let mut c = master().await;
    let all = format!("{dir}*");
    if let Err(e) = c
        .execute("EXEC master.sys.xp_delete_files @P1;", &[&all.as_str()])
        .await
    {
        eprintln!("couldn't empty {dir}: {e}");
    }
}

/// The server's own master key and backup certificate are made once, by whichever test gets there first. Each of
/// them checks and then creates, so two tests at once on a server that has neither both try to make the master key,
/// and the second fails with error 15578. The key test and the set-up below take this lock first.
static SERVER_KEY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The backup procedures and certificate: installed here on a throw-away server, and otherwise only checked for, so
/// the test passes and says it was skipped until Doc 11, 11.8 has run.
async fn backups_ready(c: &mut store::Client) -> bool {
    if throwaway_server() {
        let _key = SERVER_KEY.lock().await;
        let text = std::fs::read_to_string(common::repo_db().join("ops/backup_procs.sql")).unwrap();
        for b in store::migrate::split_batches(&text).unwrap() {
            sql(c, &b).await;
        }
        sql(
            c,
            "DECLARE @mk NVARCHAR(400) = N'CREATE MASTER KEY ENCRYPTION BY PASSWORD = N''Mk!'
                 + REPLACE(CONVERT(NVARCHAR(36), NEWID()), N'-', N'') + N''';';
             IF NOT EXISTS (SELECT 1 FROM sys.symmetric_keys WHERE name = N'##MS_DatabaseMasterKey##') EXEC (@mk);
             IF CERT_ID(N'TradingBackupCert') IS NULL
                 CREATE CERTIFICATE TradingBackupCert WITH SUBJECT = N'Trading backup encryption', EXPIRY_DATE = '20361231';",
        )
        .await;
        return true;
    }
    let ready = backups::procedures_installed(c).await.unwrap()
        && backups::certificate(c).await.unwrap().is_some();
    if !ready {
        eprintln!(
            "skipped: this server has no backup procedures or certificate yet (Doc 11, 11.8), and it isn't marked \
             throw-away with TRADING_TEST_SQL_BACKUPS=1"
        );
    }
    ready
}

async fn scalar_i32(c: &mut store::Client, text: &str, p: &str) -> i32 {
    c.query(text, &[&p])
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .and_then(|r| r.get::<i32, _>(0))
        .unwrap()
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn init_key_writes_both_files_checks_them_and_never_overwrites_them() {
    if !throwaway_server() {
        eprintln!(
            "skipped: it exports the server's own backup key, so it runs only on a throw-away server \
             (TRADING_TEST_SQL_BACKUPS=1)"
        );
        return;
    }
    let _key = SERVER_KEY.lock().await;
    let mut c = master().await;
    let dir = server_dir(&mut c, "key").await;
    let (pw, other) = (random_password(), random_password());

    // A refused password, then two that don't match, then the right one twice.
    let mut t = Script::new(&[
        (Hidden, "too short"),
        (Hidden, &pw),
        (Hidden, &other),
        (Hidden, &pw),
        (Hidden, &pw),
    ]);
    let done = backup::init_key(&mut c, &mut t, dir.trim_end_matches(['/', '\\']))
        .await
        .unwrap();
    t.finished();
    let s = t.screen();
    assert!(
        !s.contains(&pw) && !s.contains(&other),
        "a password was shown"
    );
    assert!(
        s.contains("The password needs at least 12 characters; it has 9."),
        "{s}"
    );
    assert!(s.contains("The two key passwords don't match."), "{s}");
    assert!(
        s.contains(&format!("Wrote {dir}TradingBackupCert.cer")),
        "{s}"
    );
    assert!(
        s.contains(&format!("Wrote {dir}TradingBackupCert.pvk")),
        "{s}"
    );
    assert!(
        s.contains(&format!(
            "Checked: the files hold the certificate (thumbprint {}, expires 2036-12-31)",
            done.certificate.thumbprint
        )),
        "{s}"
    );
    assert!(s.ends_with(backup::MOVE_THEM), "{s}");
    assert_eq!(done.certificate.expiry, "2036-12-31");
    assert!(
        done.certificate.thumbprint.starts_with("0x") && done.certificate.thumbprint.len() == 42
    );
    assert!(
        done.certificate.last_export.is_some(),
        "master records the export"
    );
    assert_eq!(
        backups::key_files_present(&mut c, &dir).await.unwrap(),
        done.files
    );

    // A second run is refused before any password is asked, and the files stay as they are.
    let mut t = Script::new(&[]);
    let e = backup::init_key(&mut c, &mut t, &dir)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.starts_with(&format!("nothing was changed: {dir}TradingBackupCert.cer and {dir}TradingBackupCert.pvk exists already")),
        "{e}"
    );

    // The check: the right password passes, a wrong one fails, and so do another certificate's files.
    let mut t = Script::new(&[(Hidden, &pw)]);
    backup::check_key(&mut c, &mut t, &dir).await.unwrap();
    assert!(
        t.screen().contains("PASS the key files in"),
        "{}",
        t.screen()
    );
    let mut t = Script::new(&[(Hidden, &other)]);
    let e = backup::check_key(&mut c, &mut t, &dir)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(e, "FAIL the password doesn't open the private key");
    let elsewhere = server_dir(&mut c, "otherkey").await;
    let [cer, pvk] = backups::key_files(&elsewhere);
    c.execute(
        "IF CERT_ID(N'OtherCert') IS NOT NULL DROP CERTIFICATE OtherCert;
         CREATE CERTIFICATE OtherCert WITH SUBJECT = N'other', EXPIRY_DATE = '20361231';
         DECLARE @s NVARCHAR(MAX) = N'BACKUP CERTIFICATE OtherCert TO FILE = N''' + @P1 + N''' WITH PRIVATE KEY (FILE = N'''
             + @P2 + N''', ENCRYPTION BY PASSWORD = N''' + @P3 + N''');';
         EXEC (@s);
         DROP CERTIFICATE OtherCert;",
        &[&cer.as_str(), &pvk.as_str(), &pw.as_str()],
    )
    .await
    .unwrap();
    let mut t = Script::new(&[(Hidden, &pw)]);
    let e = backup::check_key(&mut c, &mut t, &elsewhere)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(
        e,
        "FAIL the files hold a different certificate from this server's TradingBackupCert"
    );
    let left = scalar_i32(
        &mut c,
        "SELECT COUNT(*) FROM sys.databases WHERE name LIKE @P1;",
        "TradingKeyCheck%",
    )
    .await;
    assert_eq!(left, 0, "the scratch databases are dropped");
    empty_server_dir(&dir).await;
    empty_server_dir(&elsewhere).await;
}

/// Waits until nothing but this connection uses `db`: a dropped connection's session can take a moment to end.
async fn until_unused(c: &mut store::Client, db: &str) {
    for _ in 0..100 {
        let n = scalar_i32(
            c,
            "SELECT COUNT(*) FROM sys.dm_exec_sessions WHERE database_id = DB_ID(@P1) AND session_id <> @@SPID;",
            db,
        )
        .await;
        if n == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{db} is still in use");
}

async fn events(db: &TestDb) -> Vec<String> {
    let mut c = db.admin().await;
    c.simple_query("SELECT EventType FROM ops.SystemEvent ORDER BY Seq;")
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<&str, _>(0).unwrap().to_string())
        .collect()
}

async fn mark(db: &TestDb, event: &str) {
    db.admin()
        .await
        .execute(
            "INSERT ops.SystemEvent (EventType) VALUES (@P1);",
            &[&event],
        )
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn restore_to_latest_brings_back_the_last_row_and_the_audit_chain_verifies() {
    let mut c = master().await;
    if !backups_ready(&mut c).await {
        return;
    }
    let db = TestDb::create("restore").await;
    let dir = server_dir(&mut c, "restore").await;
    let name = db.name.clone();
    // An audit row, so there is a chain to verify, then the backups as the jobs take them.
    let hash = ops::passwords::hash(&Secret::new(random_password())).unwrap();
    store::tables::create_user(&mut db.admin().await, "tester", &hash, &hash)
        .await
        .unwrap();
    backups::backup(&mut c, &name, backups::Kind::Full, &dir)
        .await
        .unwrap();
    mark(&db, "T_AFTER_FULL").await;
    backups::backup(&mut c, &name, backups::Kind::Log, &dir)
        .await
        .unwrap();
    // The last row, which only the tail-log backup holds.
    mark(&db, "T_LAST").await;

    // The service's backup monitor reads both, and copy-only backups don't count.
    let m = backups::monitor(&mut c, &name).await.unwrap();
    let age = |kind| {
        m.ages
            .iter()
            .find(|a| a.database == name && a.kind == kind)
            .and_then(|a| a.age_minutes)
    };
    assert!(matches!(age(backups::Kind::Full), Some(0..=1)), "{m:?}");
    assert!(matches!(age(backups::Kind::Log), Some(0..=1)), "{m:?}");
    assert_eq!(
        m.ages.len(),
        4,
        "full backups of the database, master and msdb, and its log backups: {m:?}"
    );
    assert!(m.certificate.is_some(), "{m:?}");

    // Refused while anything else uses the database, with nothing changed.
    let held = db.admin().await;
    let mut t = Script::new(&[]);
    let e = backup::restore_to_latest(&mut c, &mut t, &name, Path::new(&dir))
        .await
        .unwrap_err();
    let e = format!("{e:#}");
    assert!(
        e.contains(&format!(
            "nothing was changed: The database {name} is in use by tradingctl-tests"
        )),
        "{e}"
    );
    assert!(e.contains("Stop tradingd first (net stop tradingd)"), "{e}");
    drop(held);
    until_unused(&mut c, &name).await;

    // Anything but the database's name stops it.
    let mut t = Script::new(&[(Visible, "yes")]);
    let r = backup::restore_to_latest(&mut c, &mut t, &name, Path::new(&dir))
        .await
        .unwrap();
    assert!(r.is_none());
    assert!(
        t.screen().ends_with("Stopped: nothing was changed."),
        "{}",
        t.screen()
    );
    assert!(
        t.screen().contains(&format!(
            "This restores {name} to its latest moment: a tail-log backup into {dir}, then the full backup of {dir}{name}_FULL_"
        )),
        "{}",
        t.screen()
    );
    assert!(
        t.screen()
            .contains(", 1 log backup(s) after it (the last from "),
        "{}",
        t.screen()
    );

    let mut t = Script::new(&[(Visible, &name)]);
    let r = backup::restore_to_latest(&mut c, &mut t, &name, Path::new(&dir))
        .await
        .unwrap()
        .unwrap();
    t.finished();
    assert_eq!(r.log_backups, 2, "the log backup and the tail");
    assert!(
        r.tail_backup.starts_with(&format!("{dir}{name}_LOG_")) && r.tail_backup.ends_with("Z.trn"),
        "the tail is named as a log backup, so the copy takes it: {}",
        r.tail_backup
    );
    assert!(backupfiles::parse(r.tail_backup.rsplit(['/', '\\']).next().unwrap()).is_some());
    assert!(r.audit_rows >= 1);
    let s = t.screen();
    assert!(
        s.contains("CHECKDB passed, and the audit chain verifies over"),
        "{s}"
    );
    assert!(
        s.ends_with(
            "Start the service again: net start tradingd. It reconciles before anything trades."
        ),
        "{s}"
    );

    let e = events(&db).await;
    let at = |what: &str| {
        e.iter()
            .position(|x| x == what)
            .unwrap_or_else(|| panic!("{what} not in {e:?}"))
    };
    assert!(
        at("T_AFTER_FULL") < at("T_LAST") && at("T_LAST") < at("RESTORED_TO_LATEST"),
        "{e:?}"
    );
    let mut a = db.admin().await;
    let row = a
        .simple_query(
            "DECLARE @b BIGINT, @r BIGINT, @h BINARY(32);
             EXEC ops.usp_VerifyAuditChain @FirstBadSeq = @b OUTPUT, @RowsChecked = @r OUTPUT, @LastHash = @h OUTPUT;
             SELECT IIF(@b IS NULL, 1, 0), @r, DATABASEPROPERTYEX(DB_NAME(), 'Status');",
        )
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get::<i32, _>(0), Some(1), "the audit chain verifies");
    assert_eq!(row.get::<i64, _>(1), Some(r.audit_rows));
    drop(a);

    // A second restore follows the chain through the first one's tail, and loses nothing either.
    mark(&db, "T_SECOND").await;
    until_unused(&mut c, &name).await;
    let mut t = Script::new(&[(Visible, &name)]);
    let r2 = backup::restore_to_latest(&mut c, &mut t, &name, Path::new(&dir))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r2.log_backups, 3, "{}", t.screen());
    let e = events(&db).await;
    assert_eq!(
        e.iter().filter(|x| *x == "RESTORED_TO_LATEST").count(),
        2,
        "{e:?}"
    );
    assert!(e.contains(&"T_SECOND".to_string()), "{e:?}");
    drop(db);
    empty_server_dir(&dir).await;
}

fn tradingctl(args: &[&str]) -> (bool, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_tradingctl"))
        .args(args)
        .output()
        .unwrap();
    (
        o.status.success(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

async fn copy_only_backups(c: &mut store::Client, db: &str) -> i32 {
    scalar_i32(
        c,
        "SELECT COUNT(*) FROM msdb.dbo.backupset WHERE database_name = @P1 AND type = 'D' AND is_copy_only = 1;",
        db,
    )
    .await
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn migrate_takes_a_copy_only_backup_before_it_applies_anything() {
    let mut c = master().await;
    if !backups_ready(&mut c).await {
        return;
    }
    let db = TestDb::create("migrate").await;
    let dir = server_dir(&mut c, "migrate").await;
    let d = tempfile::tempdir().unwrap();
    let files = d.path().join("db");
    std::fs::create_dir(&files).unwrap();
    // The test database has every migration of the repository, so the folder holds them all, and the probes come next.
    for m in store::migrate::scan(&common::repo_db()).unwrap() {
        let name = m.file.file_name().unwrap().to_owned();
        std::fs::copy(&m.file, files.join(name)).unwrap();
    }
    std::fs::write(
        files.join("V005__probe.sql"),
        "CREATE TABLE dbo.B46Probe (Id INT NOT NULL);\n",
    )
    .unwrap();
    let cfg = config(d.path(), &db.name);
    let args = [
        "migrate",
        "--config",
        cfg.to_str().unwrap(),
        "--db-dir",
        files.to_str().unwrap(),
    ];

    let plain = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(
        &cfg,
        format!(
            "{plain}\n[backup]\nbackup_dir = '{}'\n",
            dir.trim_end_matches(['/', '\\'])
        ),
    )
    .unwrap();
    let (ok, out, err) = tradingctl(&args);
    assert!(ok, "{out}{err}");
    let first = out.find("Copy-only backup first: ").expect(&out);
    let copy_file =
        out[first..].lines().next().unwrap()["Copy-only backup first: ".len()..].to_string();
    let applied = out.find("V005 probe: applied").expect(&out);
    assert!(first < applied, "the backup comes first: {out}");
    assert!(
        out.contains(&format!("Copy-only backup first: {dir}{}_COPY_", db.name)),
        "{out}"
    );
    assert_eq!(copy_only_backups(&mut c, &db.name).await, 1);

    // Nothing pending: no backup.
    let (ok, out, _) = tradingctl(&args);
    assert!(
        ok && out.contains("Nothing to apply") && !out.contains("backup"),
        "{out}"
    );
    assert_eq!(copy_only_backups(&mut c, &db.name).await, 1);

    // A failed backup stops the migration, with nothing applied: here the "folder" is the first backup's file.
    std::fs::write(
        files.join("V006__probe.sql"),
        "CREATE TABLE dbo.B46Probe3 (Id INT NOT NULL);\n",
    )
    .unwrap();
    let gone = copy_file;
    std::fs::write(&cfg, format!("{plain}\n[backup]\nbackup_dir = '{gone}'\n")).unwrap();
    let (ok, out, err) = tradingctl(&args);
    assert!(!ok, "{out}");
    assert!(
        err.contains("nothing was migrated: the copy-only backup before it failed"),
        "{err}"
    );
    assert!(!out.contains("V005"), "{out}");

    // Without a [backup] section: said, and migrated.
    std::fs::write(&cfg, &plain).unwrap();
    let (ok, out, err) = tradingctl(&args);
    assert!(ok, "{out}{err}");
    assert!(
        out.contains("No backup first: tradingd.toml has no [backup] section yet"),
        "{out}"
    );
    assert!(out.contains("V006 probe: applied"), "{out}");
    assert_eq!(copy_only_backups(&mut c, &db.name).await, 1);
    drop(db);
    empty_server_dir(&dir).await;
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn the_service_login_reads_the_monitor_with_only_what_backup_monitor_sql_grants() {
    if !throwaway_server() {
        eprintln!(
            "skipped: it makes a login of its own, so it runs only on a throw-away server (TRADING_TEST_SQL_BACKUPS=1)"
        );
        return;
    }
    let mut c = master().await;
    assert!(backups_ready(&mut c).await);
    let login = format!("tst_monitor_{}", std::process::id());
    let pw = random_password();
    c.simple_query(format!(
        "IF SUSER_ID(N'{login}') IS NOT NULL DROP LOGIN [{login}];
         CREATE LOGIN [{login}] WITH PASSWORD = N'{pw}', CHECK_POLICY = OFF;"
    ))
    .await
    .unwrap()
    .into_results()
    .await
    .unwrap();
    let text = std::fs::read_to_string(common::repo_db().join("ops/backup_monitor.sql"))
        .unwrap()
        .replace("$(ServiceLogin)", &login);
    for b in store::migrate::split_batches(&text).unwrap() {
        sql(&mut c, &b).await;
    }
    let mut s = settings("master");
    s.login = store::Login::Sql {
        user: login.clone(),
        password: pw,
    };
    let mut m = store::connect(&s).await.unwrap();
    let r = backups::monitor(&mut m, "Trading").await.unwrap();
    assert_eq!(r.ages.len(), 4, "{r:?}");
    assert!(
        r.certificate.is_some(),
        "the grant shows the certificate: {r:?}"
    );
    // And nothing else: job history is out of its reach.
    let e = m
        .simple_query("SELECT COUNT(*) FROM msdb.dbo.sysjobhistory;")
        .await
        .err()
        .map(|e| store::StoreError::from(e).code());
    assert_eq!(e, Some(Some(229)), "SELECT permission denied");
    drop(m);
    c.simple_query(format!(
        "USE msdb; DROP USER [{login}]; USE master; DROP USER [{login}]; DROP LOGIN [{login}];"
    ))
    .await
    .unwrap()
    .into_results()
    .await
    .unwrap();
}
