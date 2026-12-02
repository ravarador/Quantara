//! `tradingd.toml`: the infrastructure settings, read once at start (Doc 2's sample; Doc 11, 11.6). Trading settings,
//! such as limits, live in the database instead (`ops.SettingsVersion`), where they are versioned and audited.
//!
//! The file is checked strictly: an unknown key is refused, so a typo can't leave a setting at its default, and every
//! broken rule is reported at once.

use crate::secrets::DpapiScope;
use serde::Deserialize;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

/// Where the service reads its settings, so it needs no arguments (Doc 11, 11.7).
pub const DEFAULT_PATH: &str = r"C:\ProgramData\Trading\tradingd.toml";

/// The 90 market data lines the hub may use, less SPY, QQQ and USD.CAD (Doc 2).
pub const MAX_SYMBOLS: u32 = 87;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub server: Server,
    pub database: Database,
    pub ibkr: Ibkr,
    pub market_data: MarketData,
    pub paths: Paths,
    #[serde(default)]
    pub secrets: Secrets,
    /// Added with the backups (Stage 5's B46); without it the service watches no backup copy.
    #[serde(default)]
    pub backup: Option<Backup>,
    /// `[virtual]`, added with the Virtual day (Stage 5's B54). Without it, or with `enabled = false`, the service
    /// trades nothing and makes no AI calls.
    #[serde(default, rename = "virtual")]
    pub virtual_day: VirtualDay,
}

/// `[virtual]`: whether the service runs the Virtual account's trading day (Doc 5, 5.1).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VirtualDay {
    #[serde(default)]
    pub enabled: bool,
    /// Lets Virtual, and only Virtual, run on IBKR's free delayed prices (about 15 minutes old) when the account
    /// has no live US stock data for the API. Off unless set: without it, a delayed price stops entries. Refused
    /// with the live Gateway enabled or supplying prices, so real orders never follow old prices.
    #[serde(default)]
    pub delayed_prices: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub listen: SocketAddr,
    pub allowed_hosts: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Database {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub auth: DbAuth,
    pub encryption: DbEncryption,
}

/// Only the service's own Windows identity: no database password is ever stored (Doc 10, 10.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DbAuth {
    Integrated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DbEncryption {
    Required,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ibkr {
    pub paper: Gateway,
    pub live: Gateway,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gateway {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub order_client_id: i32,
    pub data_client_id: Option<i32>,
    /// The account code every order is checked against (Doc 8).
    pub expected_account: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketData {
    /// Which Gateway login supplies prices.
    pub session: Session,
    pub max_symbols: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Session {
    Paper,
    Live,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    /// The service's own files: `tradingd.toml`, `secrets.dpapi` and the DPAPI self-test.
    pub data: PathBuf,
    pub logs: PathBuf,
    pub secrets: PathBuf,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secrets {
    /// `user` unless the DPAPI check fails under the service account; then `machine` (Doc 10, 10.3).
    #[serde(default)]
    pub dpapi_scope: DpapiScope,
}

/// How old the backup copy's status file may be before the backup alert, unless the file says otherwise.
pub const COPY_STALE_MINUTES: u32 = 20;

/// `[backup]` (Doc 11, 11.10).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backup {
    /// Written every 5 minutes by the copy task (Doc 11, 11.9), read by tradingd for the backup alert. Left out
    /// until there is a copy off the PC: the health page then says nothing copies the backups off it.
    #[serde(default)]
    pub copy_status: Option<PathBuf>,
    #[serde(default = "copy_stale_minutes")]
    pub copy_stale_minutes: u32,
    /// The backups on this PC, whose disk the Disk check measures (Doc 10, 10.5).
    pub backup_dir: PathBuf,
}

fn copy_stale_minutes() -> u32 {
    COPY_STALE_MINUTES
}

#[derive(Debug)]
pub enum ConfigError {
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
    Parse {
        path: PathBuf,
        error: String,
    },
    Invalid {
        path: PathBuf,
        problems: Vec<String>,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Read { path, error } => {
                write!(f, "can't read {}: {error}", path.display())
            }
            ConfigError::Parse { path, error } => {
                write!(f, "{} is not valid: {error}", path.display())
            }
            ConfigError::Invalid { path, problems } => {
                write!(
                    f,
                    "{} has {} problem(s): {}",
                    path.display(),
                    problems.len(),
                    problems.join("; ")
                )
            }
        }
    }
}

impl std::error::Error for ConfigError {}

impl Database {
    /// For logs: where, never how.
    pub fn describe(&self) -> String {
        format!("{}:{}/{}", self.host, self.port, self.database)
    }
}

/// Reads and checks the file.
pub fn load(path: &Path) -> Result<Config, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|error| ConfigError::Read {
        path: path.into(),
        error,
    })?;
    parse(&text, path)
}

/// Parses and checks `text`; `path` is only for messages.
pub fn parse(text: &str, path: &Path) -> Result<Config, ConfigError> {
    let c: Config = toml::from_str(text).map_err(|e| ConfigError::Parse {
        path: path.into(),
        error: e.to_string(),
    })?;
    let problems = c.problems();
    if problems.is_empty() {
        Ok(c)
    } else {
        Err(ConfigError::Invalid {
            path: path.into(),
            problems,
        })
    }
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Absolute on this OS, or a Windows drive path (`C:\...`), so the shipped example also checks on Linux.
fn is_absolute(p: &Path) -> bool {
    if p.is_absolute() {
        return true;
    }
    let b = p.as_os_str().as_encoded_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

impl Config {
    /// Every broken rule, in words. Empty means the file is usable.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let listen = self.server.listen;
        if !listen.ip().is_loopback() {
            out.push(format!(
                "[server] listen must be a loopback address such as 127.0.0.1:8740, not {listen}"
            ));
        }
        if self.server.allowed_hosts.is_empty() {
            out.push(
                "[server] allowed_hosts must list at least one host, such as \"127.0.0.1:8740\""
                    .into(),
            );
        }
        for h in &self.server.allowed_hosts {
            match h.rsplit_once(':') {
                Some((host, port))
                    if is_loopback_host(host.trim_matches(['[', ']']))
                        && port == listen.port().to_string() => {}
                _ => out.push(format!(
                    "[server] allowed_hosts entry {h:?} must be a loopback host with port {}",
                    listen.port()
                )),
            }
        }
        let db = &self.database;
        if !is_loopback_host(&db.host) {
            out.push(format!("[database] host must be 127.0.0.1 or localhost, where SQL Server listens (Doc 11, 11.5), not {:?}", db.host));
        }
        if db.port == 0 {
            out.push("[database] port can't be 0".into());
        }
        if db.database.is_empty()
            || !db
                .database
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            out.push(format!(
                "[database] database must be a plain name such as Trading, not {:?}",
                db.database
            ));
        }
        let gateways = [("paper", &self.ibkr.paper), ("live", &self.ibkr.live)];
        let mut ids = Vec::new();
        for (name, g) in gateways {
            if !is_loopback_host(&g.host) {
                out.push(format!(
                    "[ibkr.{name}] host must be on this PC (127.0.0.1), not {:?}",
                    g.host
                ));
            }
            if g.port == 0 {
                out.push(format!("[ibkr.{name}] port can't be 0"));
            }
            let code = &g.expected_account;
            if code.len() < 2
                || code.len() > 20
                || !code
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            {
                out.push(format!("[ibkr.{name}] expected_account must be an IBKR account code such as DU1234567, not {code:?}"));
            } else if name == "paper" && !code.starts_with('D') {
                out.push(format!("[ibkr.paper] expected_account {code:?} is not a paper account code, which starts with D"));
            } else if name == "live" && code.starts_with('D') {
                out.push(format!(
                    "[ibkr.live] expected_account {code:?} is a paper account code"
                ));
            }
            ids.push((format!("[ibkr.{name}] order_client_id"), g.order_client_id));
            if let Some(d) = g.data_client_id {
                ids.push((format!("[ibkr.{name}] data_client_id"), d));
            }
        }
        if self.ibkr.paper.port == self.ibkr.live.port {
            out.push(format!(
                "[ibkr.paper] and [ibkr.live] use the same port {}; each login has its own Gateway",
                self.ibkr.paper.port
            ));
        }
        for (i, (a, x)) in ids.iter().enumerate() {
            for (b, y) in &ids[i + 1..] {
                if x == y {
                    out.push(format!(
                        "{a} and {b} are both {x}; every connection needs its own client id"
                    ));
                }
            }
        }
        let data_gateway = match self.market_data.session {
            Session::Paper => ("paper", &self.ibkr.paper),
            Session::Live => ("live", &self.ibkr.live),
        };
        if data_gateway.1.data_client_id.is_none() {
            out.push(format!(
                "[market_data] session is {0:?}, but [ibkr.{0}] has no data_client_id",
                data_gateway.0
            ));
        }
        if self.virtual_day.delayed_prices {
            if self.market_data.session == Session::Live {
                out.push(
                    "[virtual] delayed_prices needs [market_data] session = \"paper\": the live session's prices \
                     are never delayed ones"
                        .to_string(),
                );
            }
            if self.ibkr.live.enabled {
                out.push(
                    "[virtual] delayed_prices can't be on while [ibkr.live] is enabled: real orders never follow \
                     delayed prices"
                        .to_string(),
                );
            }
        }
        if !(1..=MAX_SYMBOLS).contains(&self.market_data.max_symbols) {
            out.push(format!(
                "[market_data] max_symbols must be 1 to {MAX_SYMBOLS}, not {}",
                self.market_data.max_symbols
            ));
        }
        for (key, p) in [
            ("data", &self.paths.data),
            ("logs", &self.paths.logs),
            ("secrets", &self.paths.secrets),
        ] {
            if !is_absolute(p) {
                out.push(format!(
                    "[paths] {key} must be a full path such as C:\\ProgramData\\Trading, not {:?}",
                    p.display().to_string()
                ));
            }
        }
        if let Some(b) = &self.backup {
            for (key, p) in [
                ("copy_status", b.copy_status.as_ref()),
                ("backup_dir", Some(&b.backup_dir)),
            ]
            .into_iter()
            .filter_map(|(k, p)| Some((k, p?)))
            {
                if !is_absolute(p) {
                    out.push(format!(
                        "[backup] {key} must be a full path such as C:\\TradingBackup, not {:?}",
                        p.display().to_string()
                    ));
                }
            }
            // The copy runs every 5 minutes: less than two runs would alert on one slow copy.
            if !(10..=1440).contains(&b.copy_stale_minutes) {
                out.push(format!(
                    "[backup] copy_stale_minutes must be 10 to 1440, not {}",
                    b.copy_stale_minutes
                ));
            }
        }
        out
    }

    /// The folder whose disk the Disk check measures: the backups' folder once there is one, else the service's own.
    pub fn disk_path(&self) -> &Path {
        self.backup
            .as_ref()
            .map_or(&self.paths.data, |b| &b.backup_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shipped example, `config/tradingd.example.toml`, which is Doc 2's sample.
    const EXAMPLE: &str = include_str!("../../../config/tradingd.example.toml");

    fn with(edit: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let mut t = EXAMPLE.to_string();
        for (old, new) in edit {
            assert_eq!(t.matches(old).count(), 1, "{old:?} once in the example");
            t = t.replace(old, new);
        }
        parse(&t, Path::new("tradingd.toml"))
    }

    fn problems(edit: &[(&str, &str)]) -> String {
        match with(edit) {
            Err(e) => e.to_string(),
            Ok(_) => String::new(),
        }
    }

    #[test]
    fn the_shipped_example_is_valid_and_reads_as_written() {
        let c = with(&[]).unwrap();
        assert_eq!(c.server.listen.to_string(), "127.0.0.1:8740");
        assert_eq!(c.database.describe(), "127.0.0.1:1433/Trading");
        assert_eq!(c.database.auth, DbAuth::Integrated);
        assert_eq!(c.ibkr.paper.port, 4002);
        assert_eq!(c.ibkr.live.port, 4001);
        assert!(!c.ibkr.live.enabled);
        assert_eq!(c.market_data.session, Session::Paper);
        assert_eq!(c.paths.data, PathBuf::from(r"C:\ProgramData\Trading"));
        assert_eq!(
            c.paths.secrets,
            PathBuf::from(r"C:\ProgramData\Trading\secrets.dpapi")
        );
        assert_eq!(c.secrets.dpapi_scope, DpapiScope::User);
        assert!(c.backup.is_none(), "added with the backups, in B46");
        assert_eq!(c.disk_path(), Path::new(r"C:\ProgramData\Trading"));
        assert!(
            !c.virtual_day.enabled,
            "the Virtual day is off until you turn it on"
        );
    }

    #[test]
    fn delayed_prices_are_for_virtual_on_the_paper_session_with_live_off() {
        let v = "\n[virtual]\nenabled = true\ndelayed_prices = true\n";
        let on = parse(&format!("{EXAMPLE}{v}"), Path::new("t")).unwrap();
        assert!(on.virtual_day.delayed_prices);
        let off = parse(
            &format!("{EXAMPLE}\n[virtual]\nenabled = true\n"),
            Path::new("t"),
        )
        .unwrap();
        assert!(!off.virtual_day.delayed_prices, "off unless set");
        // Never with the live Gateway trading, or supplying the prices.
        let live_on = EXAMPLE.replacen("enabled = false", "enabled = true", 1);
        assert_ne!(live_on, EXAMPLE);
        let e = parse(&format!("{live_on}{v}"), Path::new("t"))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("can't be on while [ibkr.live] is enabled"),
            "{e}"
        );
        let live_session = EXAMPLE.replacen("session = \"paper\"", "session = \"live\"", 1);
        assert_ne!(live_session, EXAMPLE);
        let e = parse(&format!("{live_session}{v}"), Path::new("t"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("needs [market_data] session = \"paper\""), "{e}");
    }

    #[test]
    fn the_virtual_section_turns_the_day_on_and_nothing_else_goes_in_it() {
        let on = parse(
            &format!("{EXAMPLE}\n[virtual]\nenabled = true\n"),
            Path::new("t"),
        )
        .unwrap();
        assert!(on.virtual_day.enabled);
        let off = parse(&format!("{EXAMPLE}\n[virtual]\n"), Path::new("t")).unwrap();
        assert!(!off.virtual_day.enabled);
        let typo = parse(
            &format!("{EXAMPLE}\n[virtual]\nenable = true\n"),
            Path::new("t"),
        );
        assert!(
            typo.unwrap_err()
                .to_string()
                .contains("unknown field `enable`")
        );
    }

    /// Doc 11, 11.10's section, as the backups' setup adds it.
    const BACKUP: &str = "[backup]\ncopy_status = 'C:\\ProgramData\\Trading\\status\\backup-copy.json'\ncopy_stale_minutes = 20\nbackup_dir = 'C:\\TradingBackup'\n";

    #[test]
    fn the_backup_section_reads_as_doc_11_writes_it_and_is_checked() {
        let c = parse(&format!("{EXAMPLE}\n{BACKUP}"), Path::new("tradingd.toml")).unwrap();
        let b = c.backup.as_ref().unwrap();
        assert_eq!(
            b.copy_status,
            Some(PathBuf::from(
                r"C:\ProgramData\Trading\status\backup-copy.json"
            ))
        );
        assert_eq!(b.copy_stale_minutes, 20);
        assert_eq!(c.disk_path(), Path::new(r"C:\TradingBackup"));
        let without = BACKUP.replace("copy_stale_minutes = 20\n", "");
        let c = parse(&format!("{EXAMPLE}\n{without}"), Path::new("tradingd.toml")).unwrap();
        assert_eq!(c.backup.unwrap().copy_stale_minutes, COPY_STALE_MINUTES);
        let bad = BACKUP
            .replace("= 20", "= 5")
            .replace("'C:\\TradingBackup'", "'TradingBackup'");
        let e = parse(&format!("{EXAMPLE}\n{bad}"), Path::new("tradingd.toml"))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("[backup] copy_stale_minutes must be 10 to 1440, not 5"),
            "{e}"
        );
        assert!(e.contains("[backup] backup_dir must be a full path"), "{e}");
        // Before there is a copy off the PC: the backups' folder alone.
        let no_copy = BACKUP.replace(
            "copy_status = 'C:\\ProgramData\\Trading\\status\\backup-copy.json'\n",
            "",
        );
        assert_ne!(no_copy, BACKUP);
        let c = parse(&format!("{EXAMPLE}\n{no_copy}"), Path::new("tradingd.toml")).unwrap();
        assert_eq!(c.backup.as_ref().unwrap().copy_status, None);
        assert_eq!(c.disk_path(), Path::new(r"C:\TradingBackup"));
        let e = parse(
            &format!(
                "{EXAMPLE}\n{}",
                BACKUP.replace("'C:\\ProgramData\\Trading\\status", "'status")
            ),
            Path::new("tradingd.toml"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("[backup] copy_status must be a full path"),
            "{e}"
        );
        let typo = BACKUP.replace("backup_dir", "backups_dir");
        let e = parse(&format!("{EXAMPLE}\n{typo}"), Path::new("tradingd.toml"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("unknown field `backups_dir`"), "{e}");
    }

    #[test]
    fn the_machine_scope_fallback_is_one_setting() {
        let c = with(&[("dpapi_scope = \"user\"", "dpapi_scope = \"machine\"")]).unwrap();
        assert_eq!(c.secrets.dpapi_scope, DpapiScope::Machine);
        assert!(
            problems(&[("dpapi_scope = \"user\"", "dpapi_scope = \"both\"")])
                .contains("unknown variant")
        );
    }

    #[test]
    fn a_misspelt_key_or_section_is_refused() {
        assert!(
            problems(&[("max_symbols = 45", "max_symbol = 45")])
                .contains("unknown field `max_symbol`")
        );
        assert!(
            problems(&[("[market_data]", "[marketdata]")]).contains("unknown field `marketdata`")
        );
    }

    #[test]
    fn anything_but_the_services_windows_login_is_refused() {
        assert!(
            problems(&[("auth = \"integrated\"", "auth = \"sql\"")])
                .contains("unknown variant `sql`")
        );
        assert!(
            problems(&[("encryption = \"required\"", "encryption = \"off\"")])
                .contains("unknown variant `off`")
        );
        assert!(
            problems(&[(
                "auth = \"integrated\"",
                "auth = \"integrated\"\npassword = \"x\""
            )])
            .contains("unknown field `password`")
        );
    }

    #[test]
    fn the_dashboard_and_database_stay_on_this_pc() {
        assert!(
            problems(&[("listen = \"127.0.0.1:8740\"", "listen = \"0.0.0.0:8740\"")])
                .contains("loopback address")
        );
        assert!(
            problems(&[("\"localhost:8740\"", "\"myhost:8740\"")])
                .contains("\"myhost:8740\" must be a loopback host")
        );
        assert!(
            problems(&[("\"localhost:8740\"", "\"localhost:8741\"")]).contains("with port 8740")
        );
        assert!(
            problems(&[(
                "host = \"127.0.0.1\"\nport = 1433",
                "host = \"10.0.0.5\"\nport = 1433"
            )])
            .contains("[database] host")
        );
        assert!(
            with(&[
                ("listen = \"127.0.0.1:8740\"", "listen = \"[::1]:8740\""),
                ("\"127.0.0.1:8740\", \"localhost:8740\"", "\"[::1]:8740\"")
            ])
            .is_ok()
        );
    }

    #[test]
    fn account_codes_and_client_ids_are_checked() {
        assert!(
            problems(&[("\"DU0000000\"", "\"U1234567\"")]).contains("not a paper account code")
        );
        assert!(problems(&[("\"U0000000\"", "\"DU1234567\"")]).contains("is a paper account code"));
        assert!(
            problems(&[("\"DU0000000\"", "\"du123\"")]).contains("must be an IBKR account code")
        );
        assert!(
            problems(&[("order_client_id = 21", "order_client_id = 11")]).contains("are both 11")
        );
        assert!(
            problems(&[("data_client_id = 12", "data_client_id = 11")]).contains("are both 11")
        );
        assert!(
            problems(&[("order_client_id = 21", "order_client_id = 12")]).contains("are both 12")
        );
        assert!(problems(&[("port = 4001", "port = 4002")]).contains("the same port 4002"));
        assert!(
            problems(&[("session = \"paper\"", "session = \"live\"")])
                .contains("[ibkr.live] has no data_client_id")
        );
    }

    #[test]
    fn limits_and_paths_are_checked() {
        assert!(problems(&[("max_symbols = 45", "max_symbols = 88")]).contains("1 to 87"));
        assert!(with(&[("max_symbols = 45", "max_symbols = 87")]).is_ok());
        assert!(with(&[("max_symbols = 45", "max_symbols = 1")]).is_ok());
        assert!(problems(&[("max_symbols = 45", "max_symbols = 0")]).contains("1 to 87"));
        let p = problems(&[(r"logs = 'C:\ProgramData\Trading\logs'", "logs = 'logs'")]);
        assert!(p.contains("[paths] logs must be a full path"), "{p}");
    }

    #[test]
    fn every_problem_is_reported_at_once() {
        let p = problems(&[
            ("max_symbols = 45", "max_symbols = 0"),
            ("listen = \"127.0.0.1:8740\"", "listen = \"0.0.0.0:8740\""),
        ]);
        assert!(
            p.contains("problem(s)") && p.contains("loopback") && p.contains("1 to 87"),
            "{p}"
        );
    }

    #[test]
    fn a_missing_file_says_where_it_looked() {
        let e = load(Path::new("/no/such/tradingd.toml"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("/no/such/tradingd.toml"), "{e}");
    }
}
