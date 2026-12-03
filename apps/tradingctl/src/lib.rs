//! tradingctl: the admin commands (Doc 14, 14.5). It runs as you, from an administrator prompt, and works on the
//! database directly under your Windows login. It can't trade: it never links the engine, the API, the broker
//! adapter, the AI crate, the account actors or the notifier (Doc 14, 14.3). It stores no secrets, because the
//! service couldn't read a DPAPI blob made under your account (Doc 10, 10.3).
//!
//! * [`migrate`](run): `tradingctl migrate` (Doc 3, 3.14), with a copy-only backup first (Doc 10, 10.8).
//! * [`user`]: your dashboard user, password and PIN (Doc 10, 10.2), asked for through a [`terminal::Terminal`].
//! * [`account`]: `tradingctl account add-virtual`, the Virtual account, its bot and its first limits, and
//!   `add-paper` and `add-live`, the Paper and Live accounts a promotion puts its bot in.
//! * [`backup`]: the backup key and the restore to the latest moment (Doc 10, 10.7 and 10.8). `backup copy` and
//!   `backup prune` are backupfiles' commands, run by [`files_command`] before anything else.

pub mod account;
pub mod backup;
pub mod terminal;
pub mod user;

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub const USAGE: &str = "\
Usage:
  tradingctl migrate [--config FILE] [--db-dir FOLDER]
      Apply the V###__name.sql files in FOLDER that the database doesn't have yet, in order, each in one
      transaction. Refuses if an applied file changed. FOLDER defaults to db next to tradingctl.exe.
  tradingctl user create [--config FILE]
      Create your dashboard user. Asks for a username, then for the password and the PIN, each twice.
  tradingctl user reset [--config FILE]
      Set a new password and PIN, for when you've forgotten one. Clears the failed sign-ins and the PIN lockout.
  tradingctl user set-pin [--config FILE]
      Set a new PIN only, and clear the PIN lockout.
  tradingctl account add-virtual --capital CAD [--name NAME] [--bot NAME] [--config FILE | --db HOST:PORT/DATABASE]
      Make the Virtual account with CAD of starting capital, its bot and Doc 7's Virtual limits, with an audit row.
      NAME defaults to Virtual and the bot to Momentum. Refuses if a Virtual account exists already. --db names the
      database instead of reading it from FILE, such as --db 127.0.0.1:1433/Trading.
  tradingctl account add-paper --code DU1234567 --equity CAD [--name NAME] [--config FILE | --db HOST:PORT/DATABASE]
      Make the Paper account for IBKR's paper account code, with Doc 7's Paper limits and an audit row. CAD is the
      paper account's equity as IBKR shows it: only the limits' order cap is worked out from it. NAME defaults to
      Paper. It makes no bot: a Paper bot comes from promoting your Virtual bot on the dashboard. Refuses a code
      that isn't DU and digits, and a code an account has already.
  tradingctl account add-live --code U1234567 --equity CAD [--name NAME] [--config FILE | --db HOST:PORT/DATABASE]
      The same for IBKR's live account code, with the same limits as Paper. NAME defaults to Live. It makes no bot:
      a Live bot comes from promoting your Paper bot. Refuses a code that isn't U and digits.
  tradingctl backup init-key KEYFOLDER [--config FILE]
      Export the backup certificate and its private key to KEYFOLDER as TradingBackupCert.cer and .pvk, under a
      password you choose, asked for twice. Makes the certificate first if SQL Server has none. Refuses if either
      file is there already. Then checks that the files and the password open the key.
  tradingctl backup check-key KEYFOLDER [--config FILE]
      Check that the key files in KEYFOLDER are this server's backup certificate and that the password opens them.
  tradingctl backup copy FROM TO [--settle-seconds N] [--status FILE] [--log FILE]
      Copy the finished backups in FROM that TO lacks, each checked byte for byte before it gets its name. Never
      deletes. --status writes the status file tradingd reads.
  tradingctl backup prune FOLDER --keep-days N [--monthly-firsts M] [--dry-run] [--log FILE]
      Delete the backups past N days, always keeping every moment of the last N days restorable, and the first full
      backup of each of the last M months. --dry-run only lists them.
  tradingctl restore --to-latest [--config FILE]
      With tradingd stopped: a tail-log backup into [backup] backup_dir, then the latest full backup, every log after
      it and the tail, restored in place, then CHECKDB and the audit chain check (Doc 10, 10.7, R3). Shows the plan
      and asks you to type the database's name first.
  tradingctl --version

FILE defaults to C:\\ProgramData\\Trading\\tradingd.toml, for the database's address. The user commands and the key
commands need a console window: the password and PIN are never shown as you type them, never read from a file, a
pipe or the command line, and only their Argon2id hashes are kept. backup copy and prune touch no database.";

/// The build, for `--version`: the release script sets TRADING_COMMIT (Doc 14, 14.8).
pub fn version() -> String {
    format!(
        "tradingctl {} (commit {}, features: none)",
        env!("CARGO_PKG_VERSION"),
        option_env!("TRADING_COMMIT").unwrap_or("dev")
    )
}

struct Options {
    config: PathBuf,
    db_dir: Option<PathBuf>,
}

fn parse_options(args: &[String], allow_db_dir: bool) -> Result<Options> {
    let mut o = Options {
        config: PathBuf::from(ops::config::DEFAULT_PATH),
        db_dir: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .with_context(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--config" => o.config = PathBuf::from(value("--config")?),
            "--db-dir" if allow_db_dir => o.db_dir = Some(PathBuf::from(value("--db-dir")?)),
            other => bail!("unknown option {other:?}\n\n{USAGE}"),
        }
    }
    Ok(o)
}

/// The database's address from tradingd.toml, and your Windows login.
fn settings(config: &Path) -> Result<store::Settings> {
    Ok(settings_from(&ops::config::load(config)?))
}

fn settings_from(c: &ops::config::Config) -> store::Settings {
    store::Settings {
        host: c.database.host.clone(),
        port: c.database.port,
        database: c.database.database.clone(),
        login: login(),
        application_name: "tradingctl".into(),
    }
}

/// Your Windows login. A debug build, and only a debug build, can be pointed at a test server's SQL login instead,
/// so its tests can run against this project's SQL Server container; a release build has no such path.
/// `TRADING_TEST_SQL_LOGIN=windows` means your Windows login, as in the other crates' tests.
fn login() -> store::Login {
    #[cfg(debug_assertions)]
    if let Ok(user) = std::env::var("TRADING_TEST_SQL_LOGIN")
        && user != "windows"
    {
        eprintln!(
            "tradingctl (debug build): using the test login {user:?} from TRADING_TEST_SQL_LOGIN"
        );
        return store::Login::Sql {
            user,
            password: std::env::var("TRADING_TEST_SQL_PASSWORD").unwrap_or_default(),
        };
    }
    store::Login::Windows
}

/// The `db` folder next to the program, as installed in `C:\Program Files\Trading\` (Doc 11, 11.6).
fn installed_db_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("can't find where tradingctl is")?;
    Ok(exe.parent().context("tradingctl has no folder")?.join("db"))
}

async fn connect(s: &store::Settings) -> Result<store::Client> {
    match store::connect(s).await {
        Ok(c) => Ok(c),
        Err(e) if e.code() == Some(4060) => bail!(
            "the database {} doesn't exist yet on {}:{}. Create it first with db\\00__create_database.sql \
             (Doc 11, 11.8)",
            s.database,
            s.host,
            s.port
        ),
        Err(e) => Err(e).with_context(|| format!("can't connect to {}", s.describe())),
    }
}

async fn migrate(args: &[String]) -> Result<()> {
    let o = parse_options(args, true)?;
    let config = ops::config::load(&o.config)?;
    let s = settings_from(&config);
    let dir = match o.db_dir {
        Some(d) => d,
        None => installed_db_dir()?,
    };
    println!("Database {}, migrations in {}", s.describe(), dir.display());
    let mut c = connect(&s).await?;
    // The copy-only backup first, when there is something to apply (Doc 10, 10.8). A changed or missing file is
    // refused by the run itself, before anything is applied, so it takes no backup.
    let files = store::migrate::scan(&dir)?;
    let before = store::migrate::applied(&mut c).await?;
    let problems = store::migrate::compare(&files, &before);
    if problems
        .iter()
        .all(|p| matches!(p, store::migrate::Problem::Pending { .. }))
    {
        backup::before_migrating(
            &mut c,
            &s.database,
            config.backup.as_ref().map(|b| b.backup_dir.as_path()),
            problems.len(),
            before.len(),
        )
        .await?;
    }
    let r = store::migrate::run(&mut c, &dir).await?;
    for (version, name, batches) in &r.applied {
        println!("V{version:03} {name}: applied, {batches} batches");
    }
    if r.applied.is_empty() {
        println!(
            "Nothing to apply: {} migration(s) already applied",
            r.already
        );
    } else {
        println!("{} applied, {} already applied", r.applied.len(), r.already);
    }
    Ok(())
}

/// `tradingctl user create | reset | set-pin`. The console comes first, so without one nothing else happens.
async fn user_command(args: &[String]) -> Result<()> {
    let Some((which, rest)) = args.split_first() else {
        bail!("user needs create, reset or set-pin\n\n{USAGE}");
    };
    if !matches!(which.as_str(), "create" | "reset" | "set-pin") {
        bail!("unknown user command {which:?}\n\n{USAGE}");
    }
    let o = parse_options(rest, false)?;
    let mut t = terminal::Console::open()?;
    let s = settings(&o.config)?;
    println!("Database {}", s.describe());
    let mut c = connect(&s).await?;
    match which.as_str() {
        "create" => user::create(&mut c, &mut t).await?,
        "reset" => user::reset(&mut c, &mut t).await?,
        _ => user::set_pin(&mut c, &mut t).await?,
    };
    Ok(())
}

/// `--db HOST:PORT/DATABASE`, such as `127.0.0.1:1433/Trading`.
fn parse_db(s: &str) -> Result<(String, u16, String)> {
    let bad = || {
        anyhow::anyhow!("--db takes HOST:PORT/DATABASE, such as 127.0.0.1:1433/Trading, not {s:?}")
    };
    let (server, database) = s.split_once('/').ok_or_else(bad)?;
    let (host, port) = server.rsplit_once(':').ok_or_else(bad)?;
    let port: u16 = port.parse().map_err(|_| bad())?;
    if host.is_empty() || database.is_empty() || database.contains(['/', ';', '[', ']']) {
        return Err(bad());
    }
    Ok((host.to_string(), port, database.to_string()))
}

/// `tradingctl account add-virtual`, `add-paper` and `add-live`. Everything is checked before the database is
/// reached.
async fn account_command(args: &[String]) -> Result<()> {
    let Some((which, rest)) = args.split_first() else {
        bail!("account needs add-virtual, add-paper or add-live\n\n{USAGE}");
    };
    let (paper, live) = match which.as_str() {
        "add-virtual" => (false, false),
        "add-paper" => (true, false),
        "add-live" => (true, true),
        _ => bail!("unknown account command {which:?}\n\n{USAGE}"),
    };
    let mut name = match (paper, live) {
        (_, true) => "Live",
        (true, false) => "Paper",
        _ => "Virtual",
    }
    .to_string();
    let (mut bot, mut capital, mut code, mut equity) = (None, None, None, None);
    let (mut config, mut db) = (PathBuf::from(ops::config::DEFAULT_PATH), None);
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let mut value = |n: &str| {
            it.next()
                .cloned()
                .with_context(|| format!("{n} needs a value"))
        };
        match a.as_str() {
            "--name" => name = value("--name")?,
            "--bot" if !paper => bot = Some(value("--bot")?),
            "--capital" if !paper => capital = Some(value("--capital")?),
            "--code" if paper => code = Some(value("--code")?),
            "--equity" if paper => equity = Some(value("--equity")?),
            "--config" => config = PathBuf::from(value("--config")?),
            "--db" => db = Some(parse_db(&value("--db")?)?),
            other => bail!("unknown option {other:?} for account {which}\n\n{USAGE}"),
        }
    }
    enum Ask {
        Virtual(account::Virtual),
        Paper(account::Paper),
        Live(account::Paper),
    }
    let ask = if live {
        let Some(code) = code else {
            bail!(
                "account add-live needs --code, IBKR's live account code, such as --code U1234567"
            );
        };
        let Some(equity) = equity else {
            bail!(
                "account add-live needs --equity, the live account's equity in CAD as IBKR shows it, such as \
                 --equity 25000. Only the limits' order cap is worked out from it"
            );
        };
        Ask::Live(account::check_live(&name, &code, &equity)?)
    } else if paper {
        let Some(code) = code else {
            bail!(
                "account add-paper needs --code, IBKR's paper account code, such as --code DU1234567"
            );
        };
        let Some(equity) = equity else {
            bail!(
                "account add-paper needs --equity, the paper account's equity in CAD as IBKR shows it, such as \
                 --equity 100000. Only the limits' order cap is worked out from it"
            );
        };
        Ask::Paper(account::check_paper(&name, &code, &equity)?)
    } else {
        let Some(capital) = capital else {
            bail!(
                "account add-virtual needs --capital, the starting capital in CAD, such as --capital 25000"
            );
        };
        let bot = bot.unwrap_or_else(|| "Momentum".to_string());
        Ask::Virtual(account::check(&name, &capital, &bot)?)
    };
    let s = match db {
        Some((host, port, database)) => store::Settings {
            host,
            port,
            database,
            login: login(),
            application_name: "tradingctl".into(),
        },
        None => settings(&config)
            .context("give the database with --db 127.0.0.1:1433/Trading instead")?,
    };
    println!("Database {}", s.describe());
    let mut c = connect(&s).await?;
    match ask {
        Ask::Virtual(v) => {
            let made = account::add_virtual(&mut c, &v, &account::who()).await?;
            println!(
                "Made the Virtual account {:?} with CAD {} of starting capital, its bot {:?} (status CREATED), and \
                 Doc 7's Virtual limits, in effect now. Account {}, bot {}.",
                v.name,
                v.starting_cad,
                v.bot_name,
                uuid_text(made.account_id),
                uuid_text(made.bot_id)
            );
        }
        Ask::Paper(v) => {
            let made = account::add_paper(&mut c, &v, &account::who()).await?;
            println!(
                "Made the Paper account {:?} for IBKR's {} with Doc 7's Paper limits, in effect now, the order cap \
                 worked out from CAD {} of equity. It has no bot: promote your Virtual bot on the dashboard's \
                 Promote page to put one in it. Account {}.",
                v.name,
                v.broker_code,
                v.equity_cad,
                uuid_text(made)
            );
        }
        Ask::Live(v) => {
            let made = account::add_live(&mut c, &v, &account::who()).await?;
            println!(
                "Made the Live account {:?} for IBKR's {} with the Paper and Live limits, in effect now, the order \
                 cap worked out from CAD {} of equity. It has no bot: promote your Paper bot on the dashboard's \
                 Promote page to put one in it. Account {}.",
                v.name,
                v.broker_code,
                v.equity_cad,
                uuid_text(made)
            );
        }
    }
    Ok(())
}

/// A u128 id as SQL Server writes a UNIQUEIDENTIFIER.
fn uuid_text(id: u128) -> String {
    let h = format!("{id:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// `tradingctl backup init-key | check-key KEYFOLDER`, on a connection to master. The console comes first.
async fn key_command(args: &[String]) -> Result<()> {
    let Some((which, rest)) = args.split_first() else {
        bail!("backup needs init-key, check-key, copy or prune\n\n{USAGE}");
    };
    if !matches!(which.as_str(), "init-key" | "check-key") {
        bail!("unknown backup command {which:?}\n\n{USAGE}");
    }
    let Some((folder, rest)) = rest.split_first().filter(|(f, _)| !f.starts_with("--")) else {
        bail!("backup {which} needs the key folder, such as C:\\TradingKeys\\\n\n{USAGE}");
    };
    let o = parse_options(rest, false)?;
    let mut t = terminal::Console::open()?;
    let mut s = settings(&o.config)?;
    s.database = "master".into();
    println!("SQL Server {}", s.describe());
    let mut c = connect(&s).await?;
    if which == "init-key" {
        backup::init_key(&mut c, &mut t, folder).await?;
    } else {
        backup::check_key(&mut c, &mut t, folder).await?;
    }
    Ok(())
}

/// `tradingctl restore --to-latest`, on a connection to master: the database itself may be what is damaged.
async fn restore_command(args: &[String]) -> Result<()> {
    let Some((how, rest)) = args.split_first().filter(|(h, _)| *h == "--to-latest") else {
        bail!("restore needs --to-latest, the only restore it does (Doc 10, 10.7, R3)\n\n{USAGE}");
    };
    let _ = how;
    let o = parse_options(rest, false)?;
    let mut t = terminal::Console::open()?;
    let config = ops::config::load(&o.config)?;
    let Some(b) = config.backup.as_ref() else {
        bail!(
            "tradingd.toml has no [backup] section, so there is no backup folder for the tail-log backup (Doc 11, 11.10)"
        );
    };
    let mut s = settings_from(&config);
    let db = std::mem::replace(&mut s.database, "master".into());
    println!("SQL Server {}", s.describe());
    let mut c = connect(&s).await?;
    backup::restore_to_latest(&mut c, &mut t, &db, &b.backup_dir).await?;
    Ok(())
}

/// `tradingctl backup copy | prune`, which touch no database: backupfiles' command line, with its exit codes (0
/// done, 1 something failed, 2 a usage error). `None` for every other command line.
pub fn files_command(args: &[String]) -> Option<ExitCode> {
    match args {
        [b, cmd, ..] if b == "backup" && (cmd == "copy" || cmd == "prune") => {
            Some(backupfiles::cli::exit_code(&args[1..], USAGE))
        }
        _ => None,
    }
}

/// Runs one command line, without the program name.
pub async fn run(args: Vec<String>) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("migrate") => migrate(&args[1..]).await,
        Some("user") => user_command(&args[1..]).await,
        Some("account") => account_command(&args[1..]).await,
        Some("backup") => key_command(&args[1..]).await,
        Some("restore") => restore_command(&args[1..]).await,
        Some("--version") if args.len() == 1 => {
            println!("{}", version());
            Ok(())
        }
        Some("help" | "--help" | "-h") => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => bail!("unknown command {other:?}\n\n{USAGE}"),
        None => bail!("no command given\n\n{USAGE}"),
    }
}
