//! tradingctl: the admin commands (Doc 14, 14.5). It runs as you, from an administrator prompt, and works on the
//! database directly under your Windows login. It can't trade: it never links the engine, the API, the broker
//! adapter, the AI crate, the account actors or the notifier (Doc 14, 14.3). It stores no secrets, because the
//! service couldn't read a DPAPI blob made under your account (Doc 10, 10.3).

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
Usage:
  tradingctl migrate [--config FILE] [--db-dir FOLDER]
      Apply the V###__name.sql files in FOLDER that the database doesn't have yet, in order, each in one
      transaction. Refuses if an applied file changed. FOLDER defaults to db next to tradingctl.exe.
  tradingctl --version

FILE defaults to C:\\ProgramData\\Trading\\tradingd.toml, for the database's address.";

/// The build, for `--version`: the release script sets TRADING_COMMIT (Doc 14, 14.8).
fn version() -> String {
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
    let c = ops::config::load(config)?;
    Ok(store::Settings {
        host: c.database.host.clone(),
        port: c.database.port,
        database: c.database.database.clone(),
        login: login(),
        application_name: "tradingctl".into(),
    })
}

/// Your Windows login. A debug build, and only a debug build, can be pointed at a test server's SQL login instead,
/// so its tests can run against this project's SQL Server container; a release build has no such path.
fn login() -> store::Login {
    #[cfg(debug_assertions)]
    if let Ok(user) = std::env::var("TRADING_TEST_SQL_LOGIN") {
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
    let s = settings(&o.config)?;
    let dir = match o.db_dir {
        Some(d) => d,
        None => installed_db_dir()?,
    };
    println!("Database {}, migrations in {}", s.describe(), dir.display());
    let mut c = connect(&s).await?;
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

async fn run(args: Vec<String>) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("migrate") => migrate(&args[1..]).await,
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

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("tradingctl: can't start: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run(args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tradingctl: {e:#}");
            ExitCode::FAILURE
        }
    }
}
