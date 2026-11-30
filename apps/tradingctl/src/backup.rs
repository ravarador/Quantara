//! `tradingctl backup init-key`, `backup check-key` and `restore --to-latest` (Doc 10, 10.7 and 10.8; Stage 5, B46),
//! and the copy-only backup that `tradingctl migrate` takes first.
//!
//! They work on SQL Server directly, connected to `master` under your Windows login. The key password is asked for
//! through a [`Terminal`], never shown, never read from a file, a pipe or the command line, and reaches SQL Server only
//! as a query parameter. `backup copy` and `backup prune` are backupfiles' commands and need no database.

use crate::terminal::Terminal;
use crate::user::{TRIES, ask_twice};
use anyhow::{Context, Result, bail};
use ops::passwords;
use std::path::Path;
use store::backups::{self, Kind};
use store::{Client, StoreError};

/// What `init-key` tells you once the files are written and checked.
pub const MOVE_THEM: &str = "\
Now move both files off this PC: to a USB key, or as attachments in your password manager. Keep the password in your
password manager. Without the files and the password no backup can be restored on another PC, and anyone who has
them can read your backups (Doc 10, 10.8). Then delete the files from this PC.";

/// Exports the backup certificate and its private key to `dir`, then proves the files and the password open it.
/// Refused before the password is asked when `dir` holds either file already.
pub async fn init_key(
    c: &mut Client,
    t: &mut dyn Terminal,
    dir: &str,
) -> Result<backups::Exported> {
    let dir = backups::with_slash(dir);
    let present = backups::key_files_present(c, &dir).await?;
    if !present.is_empty() {
        bail!(
            "nothing was changed: {} exists already, and SQL Server never overwrites a key file. Use an empty \
             folder, or move the old files away first",
            present.join(" and ")
        );
    }
    match backups::certificate(c).await? {
        Some(cert) => t.say(&format!(
            "SQL Server has the backup certificate already (thumbprint {}, expires {}): it is exported again, with \
             the password you choose now.",
            cert.thumbprint, cert.expiry
        )),
        None => t.say("SQL Server has no backup certificate yet: it is made now, and expires on 31 Dec 2036."),
    }
    for _ in 0..TRIES {
        let password = ask_twice(
            t,
            "key password",
            &format!(
                "{} to {} characters",
                passwords::MIN_PASSWORD_CHARS,
                passwords::MAX_PASSWORD_CHARS
            ),
            passwords::check_password,
        )?;
        match backups::export_key(c, &dir, password.expose()).await {
            Ok(done) => {
                backups::check_key(c, &dir, password.expose())
                    .await
                    .context("the key files were written but don't check out")?;
                for f in &done.files {
                    t.say(&format!("Wrote {f}"));
                }
                t.say(&format!(
                    "Checked: the files hold the certificate (thumbprint {}, expires {}) and the password opens its \
                     private key.",
                    done.certificate.thumbprint, done.certificate.expiry
                ));
                t.say(MOVE_THEM);
                return Ok(done);
            }
            Err(e) if e.code() == Some(backups::PASSWORD_POLICY) => t.say(
                "Windows' password policy refused that password: use a longer one, with upper and lower case letters, \
                 digits and symbols.",
            ),
            Err(e) if e.code() == Some(backups::FILE_EXISTS) => bail!(
                "nothing was written: SQL Server couldn't write the key files in {dir}. They may exist already, or \
                 SQL Server's account may not be allowed to write there"
            ),
            Err(e) => return Err(e).context("exporting the backup key"),
        }
    }
    bail!("no key files were written: {TRIES} passwords were refused")
}

/// Proves that the key files in `dir` are this server's backup certificate and that the password opens them.
pub async fn check_key(c: &mut Client, t: &mut dyn Terminal, dir: &str) -> Result<()> {
    let dir = backups::with_slash(dir);
    let password = t
        .hidden("The key password (not shown as you type): ")
        .context("reading the key password")?;
    match backups::check_key(c, &dir, password.expose()).await {
        Ok(()) => {
            t.say(&format!(
                "PASS the key files in {dir} match this server's backup certificate and the password opens the \
                 private key."
            ));
            Ok(())
        }
        Err(StoreError::Refused(why)) => bail!("FAIL {why}"),
        Err(e) => Err(e).context("checking the backup key"),
    }
}

/// R3, the restore on this PC to the latest moment (Doc 10, 10.7): shows what will be restored, asks you to type the
/// database's name, then runs it. Refused, with nothing changed, while tradingd or anything else uses the database.
pub async fn restore_to_latest(
    c: &mut Client,
    t: &mut dyn Terminal,
    db: &str,
    dir: &Path,
) -> Result<Option<backups::Restored>> {
    let dir = backups::with_slash(&dir.display().to_string());
    let plan = backups::restore_plan(c, db, &dir)
        .await
        .map_err(refused)
        .context("nothing was changed")?;
    t.say(&format!(
        "This restores {db} to its latest moment: a tail-log backup into {dir}, then the full backup of {} ({}), \
         {} log backup(s) after it{} and the tail, then CHECKDB and the audit chain check.",
        plan.full_backup,
        plan.full_finished,
        plan.log_backups,
        plan.last_log_finished
            .as_ref()
            .map(|l| format!(" (the last from {l})"))
            .unwrap_or_default()
    ));
    let typed = t
        .visible(&format!(
            "Type {db} to restore it, or anything else to stop: "
        ))
        .context("reading your answer")?;
    if typed.trim() != db {
        t.say("Stopped: nothing was changed.");
        return Ok(None);
    }
    let r = backups::restore_to_latest(c, db, &dir)
        .await
        .map_err(refused)?;
    t.say(&format!(
        "Restored {db} from {} and {} log backup(s), the tail {} included, in {} s. CHECKDB passed, and the audit \
         chain verifies over {} row(s).",
        r.full_backup, r.log_backups, r.tail_backup, r.seconds, r.audit_rows
    ));
    t.say("Start the service again: net start tradingd. It reconciles before anything trades.");
    Ok(Some(r))
}

/// SQL Server's own words for the refusals the procedure raises, without the "SQL Server:" in front.
fn refused(e: StoreError) -> anyhow::Error {
    match (e.code(), e.server_message()) {
        (Some(51101..=51102 | 51130..=51135), Some(m)) => anyhow::anyhow!("{m}"),
        _ => e.into(),
    }
}

/// What `tradingctl migrate` does before applying anything (Doc 10, 10.8): a copy-only backup into `dir` when a file
/// is pending and the database holds earlier ones. A failed backup stops the migration, with nothing applied.
pub async fn before_migrating(
    c: &mut Client,
    db: &str,
    dir: Option<&Path>,
    pending: usize,
    applied: usize,
) -> Result<Option<String>> {
    if pending == 0 {
        return Ok(None);
    }
    if applied == 0 {
        println!("No backup first: the database is empty until its first migration.");
        return Ok(None);
    }
    let Some(dir) = dir else {
        println!(
            "No backup first: tradingd.toml has no [backup] section yet (Doc 11, 11.10), so there is nowhere to put one."
        );
        return Ok(None);
    };
    if !backups::procedures_installed(c).await? {
        bail!(
            "nothing was migrated: tradingd.toml has a [backup] section, but the backup procedures aren't installed. \
             Run db\\ops\\backup_procs.sql first (Doc 11, 11.8)"
        );
    }
    let dir = backups::with_slash(&dir.display().to_string());
    let file = backups::backup(c, db, Kind::Copy, &dir)
        .await
        .context("nothing was migrated: the copy-only backup before it failed")?;
    println!("Copy-only backup first: {file}");
    Ok(Some(file))
}
