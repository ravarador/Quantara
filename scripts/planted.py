"""Planted-bug runs (Doc 13, 13.11): plants one bug at a time in a crate and checks that its tests catch it.

Each case changes one or more files, runs the crate's tests, and restores every file and Cargo.lock, even on Ctrl+C.
A case counts as caught only when the tests fail, and, where the case names the message it expects, the output
contains that message, so a failure for some other reason (a build error, say) isn't counted as a catch.

Run from anywhere, on a clean working tree:
    python3 -I scripts/planted.py archcheck         one crate
    python3 -I scripts/planted.py ops D5 PW1        only those cases, by id
    python3 -I scripts/planted.py --list            the crates it knows
Exits 1 when any case is missed.
"""
import os, pathlib, shutil, signal, subprocess, sys

ROOT = pathlib.Path(__file__).resolve().parent.parent


def case(name, edits, test, expect=None, env=None, same=None):
    """edits: [(file, old, new)], each old must occur exactly once in its file. env: extra variables for the test.
    same: why the change can't alter any result (Doc 13, 13.11); such a case counts when the tests still pass."""
    return {"name": name, "edits": edits, "test": test, "expect": expect, "env": env, "same": same}


# The release script stamps the commit into each program (Doc 14, 14.8); these cases build with a stamp, so a
# program that ignores it fails its version test.
STAMP = {"TRADING_COMMIT": "0123456789ab"}


ARCH_TEST = ["cargo", "test", "-q", "-p", "archcheck"]
ARCH_LIB = "crates/archcheck/src/lib.rs"
ARCH_RULES = "crates/archcheck/tests/boundaries.rs"


OPS_TEST = ["cargo", "test", "-q", "-p", "ops"]
PW = "crates/ops/src/passwords.rs"
CFG = "crates/ops/src/config.rs"
SELF = "crates/ops/src/selftest.rs"
SEC = "crates/ops/src/secrets.rs"
F = "crates/ops/src/files.rs"


STORE_TEST = ["cargo", "test", "-q", "-p", "store", "--", "--include-ignored"]
MIG = "crates/store/src/migrate.rs"
# ai.[Call] rows, this month's spend and the cap (B53), on SQL Server.
SAI = "crates/store/src/ai.rs"
STORE_AI = ["cargo", "test", "-q", "-p", "store", "--test", "sqlserver", "--", "--include-ignored", "ai_calls"]
TAB = "crates/store/src/tables.rs"


TRADINGD_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--", "--include-ignored"]
TD = "apps/tradingd/src/lib.rs"
# The engine's call records as ai.[Call] rows (B53).
TDAI = "apps/tradingd/src/ai_calls.rs"
TRADINGD_LIB = ["cargo", "test", "-q", "-p", "tradingd", "--lib"]
# The Virtual day (B54): the runner, its SQL Server store, and the service starting it.
TDD = "apps/tradingd/src/day.rs"
TDS = "apps/tradingd/src/day_sql.rs"
DAY_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--test", "day"]
DAY_SQL_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--test", "day_sql", "--", "--include-ignored"]
DAY_SERVICE_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--test", "service", "--", "--include-ignored", "with_virtual"]


# B63: the promotion check and record, at its three levels.
PROMO_API = ["cargo", "test", "-q", "-p", "api", "--test", "promotions"]
PROMO_API_SQL = ["cargo", "test", "-q", "-p", "api", "--test", "sqlserver", "--", "--include-ignored", "the_promotion_check"]
PROMO_STORE = ["cargo", "test", "-q", "-p", "store", "--test", "sqlserver", "--", "--include-ignored", "a_promotions_evidence"]
AP = "crates/api/src/promotions.rs"
ASQL = "crates/api/src/sql.rs"
SP = "crates/store/src/promotion.rs"


TRADINGCTL_TEST = ["cargo", "test", "-q", "-p", "tradingctl", "--", "--include-ignored"]
# tradingctl account add-virtual, and the store function behind it.
ACCT_TEST = ["cargo", "test", "-q", "-p", "tradingctl", "--test", "account", "--", "--include-ignored"]
CA = "apps/tradingctl/src/account.rs"
SACC = "crates/store/src/accounts.rs"
CU = "apps/tradingctl/src/user.rs"
CT = "apps/tradingctl/src/terminal.rs"
CL = "apps/tradingctl/src/lib.rs"


TRADINGTASK_TEST = ["cargo", "test", "-q", "-p", "tradingtask"]
TT = "apps/tradingtask/src/main.rs"


# The backups (B46). backupfiles' own tests, and its command line as tradingctl and tradingtask carry it.
BACKUPFILES_TEST = ["cargo", "test", "-q", "--no-fail-fast", "-p", "backupfiles", "-p", "tradingtask",
                    "-p", "tradingctl", "--test", "backup_files", "--test", "cli", "--test", "files", "--test", "props",
                    "--lib"]
BF = "crates/backupfiles/src/lib.rs"
BFC = "crates/backupfiles/src/cli.rs"
# The backup key, the restore and the copy-only backup, on the test server, which these tests may treat as throw-away.
CB = "apps/tradingctl/src/backup.rs"
BPROCS = "db/ops/backup_procs.sql"
BACKUP_SQL_TEST = ["cargo", "test", "-q", "-p", "tradingctl", "--test", "backup", "--", "--include-ignored"]
THROWAWAY = {"TRADING_TEST_SQL_BACKUPS": "1"}


DOMAIN_TEST = ["cargo", "test", "-q", "-p", "domain"]
DENV = "crates/domain/src/env.rs"
DIDS = "crates/domain/src/ids.rs"
DMKT = "crates/domain/src/market.rs"
DMON = "crates/domain/src/money.rs"
DORD = "crates/domain/src/order.rs"
DSTR = "crates/domain/src/strategy.rs"


TESTKIT_TEST = ["cargo", "test", "-q", "-p", "testkit"]
KCLK = "crates/testkit/src/clock.rs"
KDAY = "crates/testkit/src/days.rs"
KFEED = "crates/testkit/src/feed.rs"
KBRK = "crates/testkit/src/broker.rs"


EXEC_TEST = ["cargo", "test", "-q", "-p", "execution"]
# Only the compile-fail programs, so a run-time test that fails first can't take the credit.
EXEC_UI = EXEC_TEST + ["--test", "compile_fail"]
# The fault-injection build: its own tests, and the crash drills with the feature's AbortAt.
EXEC_FI = EXEC_TEST + ["--features", "fault-injection"]
XACT = "crates/execution/src/actor.rs"
XSIM = "crates/execution/src/sim.rs"
XOUT = "crates/execution/src/outbox.rs"
XFLT = "crates/execution/src/fault.rs"
PORTS = "crates/ports/src/lib.rs"
XLED = "crates/execution/src/ledger.rs"
IBORD = "crates/broker-ibkr/src/orders.rs"
IBADP = "crates/broker-ibkr/src/adapter.rs"
RZ_TEST = ["cargo", "test", "-q", "-p", "broker-ibkr", "--lib", "--test", "adapter"]
LC_TEST = ["cargo", "test", "-q", "-p", "execution", "--lib", "ledger"]
# The ledger's own tests: its unit tests, worked examples, the ledger property and the five synthetic days.
XLED_TEST = EXEC_TEST + ["--lib", "--test", "ledger", "--test", "ledger_props", "--test", "ledger_days"]

# The AI contract (B28).
AI_TEST = ["cargo", "test", "-q", "-p", "ai"]
# The unit tests alone, the spend-cap tests alone, and the 10,000-answer fuzz test alone.
AI_UNIT = AI_TEST + ["--lib"]
AI_BUDGET = AI_TEST + ["--test", "budget"]
AI_FUZZ = AI_TEST + ["--test", "fuzz"]
AV = "crates/ai/src/validate.rs"
ACAT = "crates/ai/src/catalogue.rs"
ASCH = "crates/ai/src/schema.rs"
AJSON = "crates/ai/src/json.rs"
AREQ = "crates/ai/src/request.rs"
ACOST = "crates/ai/src/cost.rs"
ABUD = "crates/ai/src/budget.rs"
# The Messages API client (B53), against its stand-in server.
ACL = "crates/ai/src/client.rs"
AI_CLIENT = AI_TEST + ["--test", "client"]
# trybuild's words when a program that must not compile does.
COMPILED = "Expected test case to fail to compile, but it succeeded"


CAL_TEST = ["cargo", "test", "-q", "-p", "calendar"]
CDATA = "crates/calendar/data/xnys.toml"
CLIB = "crates/calendar/src/lib.rs"
CFILE = "crates/calendar/src/file.rs"
CSCH = "crates/calendar/src/schedule.rs"


RISK_TEST = ["cargo", "test", "-q", "-p", "risk"]
RL = "crates/risk/src/lib.rs"
RS = "crates/risk/src/sizing.rs"


STRAT_TEST = ["cargo", "test", "-q", "-p", "strategy"]
# Every behaviour plant also changes a pinned code hash; skip that test so the behaviour tests have to catch it.
STRAT_BEHAVIOUR = STRAT_TEST + ["--", "--skip", "each_versions_code_is_pinned"]
STRAT_PIN = STRAT_TEST + ["--test", "catalogue"]
PINNED = "a strategy's code changed"
SO = "crates/strategy/src/strategies/orb.rs"
ST_VWAP = "crates/strategy/src/strategies/vwap_reclaim.rs"
ST = "crates/strategy/src/strategies/trend_pullback.rs"
SB = "crates/strategy/src/strategies/breakout_swing.rs"
SC = "crates/strategy/src/common.rs"
SI = "crates/strategy/src/indicators.rs"
ST_LIB = "crates/strategy/src/lib.rs"


SIM_TEST = ["cargo", "test", "-q", "-p", "sim"]
SIME = "crates/sim/src/engine.rs"
SIMC = "crates/sim/src/costs.rs"
SIMB = "crates/sim/src/bars.rs"


GATES_TEST = ["cargo", "test", "-q", "-p", "gates"]
GL = "crates/gates/src/lib.rs"


# The engine (B29): its unit tests, the rule tests and the five synthetic days.
ENGINE_TEST = ["cargo", "test", "-q", "-p", "engine"]
# B65: backtests on the engine, and the acceptance test against the service's loop.
BT_TEST = ["cargo", "test", "-q", "-p", "engine", "--lib", "--test", "backtest"]
EBT = "crates/engine/src/backtest.rs"
# B65: the backtest route, in memory.
ABT_TEST = ["cargo", "test", "-q", "-p", "api", "--lib", "--test", "backtests"]
ABT = "crates/api/src/backtests.rs"
EBOT = "crates/engine/src/bot.rs"
EMON = "crates/engine/src/monitor.rs"
EENG = "crates/engine/src/engine.rs"
EDESK = "crates/engine/src/desk.rs"
EENTRY = "crates/engine/src/entry.rs"
EVENUE = "crates/engine/src/venue.rs"
XACTOR = "crates/execution/src/actor.rs"
PD_TEST = ["cargo", "test", "-q", "-p", "engine", "--test", "paper_desk"]
XACTOR_TEST = ["cargo", "test", "-q", "-p", "execution", "--test", "actor"]
PY_TEST = ["cargo", "test", "-q", "-p", "engine", "--test", "paper_day"]
# A Paper account's books (the Paper desk stage, part 3): needs TRADING_TEST_SQL_LOGIN and its password.
PB_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--test", "paper_books", "--", "--include-ignored"]
TBOOK = "apps/tradingd/src/book.rs"
SBOOK = "crates/store/src/book.rs"
SBORD = "crates/store/src/broker_order.rs"
TLOG = "apps/tradingd/src/broker_log.rs"
TPAP = "apps/tradingd/src/paper.rs"
TPSQL = "apps/tradingd/src/paper_sql.rs"
PRUN_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--lib", "--test", "paper_run"]
PSQL_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--test", "paper_books", "--", "--include-ignored", "the_paper_day_reads"]
PSHARE_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--test", "day", "a_paper_day_beside"]
ESCH = "crates/engine/src/schedule.rs"
ESNAP = "crates/engine/src/snapshot.rs"
ESUP = "crates/engine/src/supervisor.rs"
EUNI = "crates/engine/src/universe.rs"
# The Claude advisor and the prompt's facts (B53).
ECL = "crates/engine/src/claude.rs"
EPR = "crates/engine/src/prompt.rs"


# The audit chain in Rust (B29): its unit tests, and the SQL Server test that compares it with the database's.
AUD = "crates/ops/src/audit.rs"
AUD_SQL = ["cargo", "test", "-q", "-p", "store", "--test", "sqlserver", "--", "--include-ignored", "the_audit_chain"]


# The API (B40). Its SQL Server tests check the store's dashboard functions too.
API_TEST = ["cargo", "test", "-q", "-p", "api", "--", "--include-ignored"]
AS = "crates/api/src/server.rs"
AR = "crates/api/src/routes.rs"
AA = "crates/api/src/auth.rs"
AW = "crates/api/src/ws.rs"
AB = "crates/api/src/backend.rs"
AQ = "crates/api/src/sql.rs"
AT = "crates/api/src/types.rs"
SV = "crates/store/src/views.rs"
AST = "crates/api/src/status.rs"
# The limits (B42): the API's rules, the database calls, and the in-memory backend's copy of the trigger.
AL = "crates/api/src/limits.rs"
SL = "crates/store/src/limits.rs"
# The journal and the review (B42): the store's queries, the money and the figures, and the routes.
SJ = "crates/store/src/journal.rs"
RV = "crates/api/src/review.rs"
# The stocks, watchlists and approvals (B42): the store's queries, the routes, and the chart's figures.
SS = "crates/store/src/stocks.rs"
AK = "crates/api/src/stocks.rs"
# The store's queries are checked by the store's own SQL Server test and by the API's, so both run.
STOCKS_TEST = ["cargo", "test", "-q", "-p", "store", "-p", "api", "--", "--include-ignored"]
# The alerts and the secrets (B43): the API's routes and loop, ops.AlertLog's queries, and the alert center itself.
ALR = "crates/api/src/alerts.rs"
SAL = "crates/store/src/alerts.rs"
ALERT_SQL_TEST = STOCKS_TEST
NT = "crates/notify/src/lib.rs"
NOTIFY_TEST = ["cargo", "test", "-q", "-p", "notify"]
# Telegram and the halts (B43 part 2): the API's Telegram loop and routes against the fake Bot API, the halts and
# their routes, the 1-second halt in Virtual; the store's rows through the API's SQL Server test; the Bot API client.
TGS = "crates/api/src/telegram.rs"
AH = "crates/api/src/halts.rs"
SHS = "crates/store/src/halts.rs"
NTG = "crates/notify/src/telegram.rs"
OHS = "crates/ops/src/halts.rs"
EDRV = "crates/engine/src/driver.rs"

# The market data hub (B51): its decisions, its runner on scripted parts, and SQL Server through StoreSink.
MD_TEST = ["cargo", "test", "-q", "-p", "marketdata", "--", "--include-ignored"]
MD_HUB = "crates/marketdata/src/hub.rs"
MD_RUN = "crates/marketdata/src/run.rs"
MD_SINK = "crates/marketdata/src/sink.rs"
MD_SCAN = "crates/marketdata/src/scanner.rs"
MD_EARN = "crates/marketdata/src/earnings.rs"
BI_SCAN = "crates/broker-ibkr/src/scan.rs"
CAL_EARN = "crates/calendar/src/earnings.rs"
# The scanner list, earnings dates and corporate actions (B52): the API on memory and on SQL Server, and fx.
ASC = "crates/api/src/scanner.rs"
SCAN_SQL_TEST = ["cargo", "test", "-q", "-p", "api", "--test", "sqlserver", "--", "--include-ignored", "the_scanner_earnings"]
STORE_SCAN_TEST = ["cargo", "test", "-q", "-p", "store", "--test", "sqlserver", "--", "--include-ignored", "the_scanner_earnings"]
SSCAN = "crates/store/src/scanner.rs"
SEARN = "crates/store/src/earnings.rs"
FX_TEST = ["cargo", "test", "-q", "-p", "fx"]
FXAV = "crates/fx/src/alphavantage.rs"
TG_TEST = ["cargo", "test", "-q", "-p", "api", "--lib", "--test", "telegram", "--test", "telegram_logs", "--test", "halts",
           "--test", "halt_in_virtual"]
HALT_SQL_TEST = ["cargo", "test", "-q", "-p", "api", "--test", "sqlserver", "--", "--include-ignored",
                 "halts_and_the_telegram_chat"]
# The heartbeat, the backup alert and low disk (B43 part 3): the API's loops against the fake healthchecks.io and a
# status file, the ping client, the Disk check's measure, and its loop and the heartbeat's environments in tradingd.
AHB = "crates/api/src/heartbeat.rs"
ABK = "crates/api/src/backups.rs"
AST = "crates/api/src/status.rs"
AAL = "crates/api/src/alerts.rs"
NHB = "crates/notify/src/heartbeat.rs"
ODK = "crates/ops/src/disk.rs"
# --no-fail-fast: the unit tests catch some of these too, and the integration tests named must still run.
WATCH_TEST = ["cargo", "test", "-q", "--no-fail-fast", "-p", "api", "--lib", "--test", "heartbeat",
              "--test", "heartbeat_logs", "--test", "backups", "--test", "alerts"]
DISK_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--lib", "--test", "disk"]
# Live arming (B44; ENV-5; criterion 9): ops' arming, the API's routes and 5:00 PM loop, the Live desk in front of the
# stand-in broker, and Settings' readable secrets (Doc 11's check 1). The desk's tests are the API's, which may use
# the engine.
OAR = "crates/ops/src/arming.rs"
AAR = "crates/api/src/arming.rs"
ELV = "crates/engine/src/live.rs"
ARM_TEST = ["cargo", "test", "-q", "--no-fail-fast", "-p", "api", "--test", "live_arming", "--test", "alerts",
            "--test", "halts"]
# The browser tests (B41): ui/e2e in Playwright, against crates/api/examples/e2e.rs. PLANTED_BROWSER picks the
# project: chromium here, with PW_CHROMIUM_PATH; chrome or msedge on the PC.
NPM = shutil.which("npm") or "npm"
BROWSER_TEST = [NPM, "--prefix", "ui", "run", "-s", "e2e", "--", f"--project={os.environ.get('PLANTED_BROWSER', 'chromium')}"]
CSS = "ui/src/styles.css"
UC = "ui/src/api/client.ts"
# The spike's naive file handler (spikes/apicheck/mutate_ui_files.py), in place of ServeDir.
NAIVE_FILES = """Router::new().fallback({
            let ui = ui.clone();
            move |uri: axum::http::Uri| async move {
                let rel = uri.path().trim_start_matches('/').replace("%2e", ".").replace("%2f", "/");
                let page = std::fs::read_to_string(ui.join("index.html")).unwrap();
                let file = std::fs::read_to_string(ui.join(&rel));
                let ctype = if rel.ends_with(".js") && file.is_ok() { "text/javascript" } else { "text/html; charset=utf-8" };
                (StatusCode::OK, [(header::CONTENT_TYPE, ctype)], file.unwrap_or(page))
            }
        }),"""


def dep(crate_toml, line):
    """Adds a dependency line under [dependencies], which `cargo new` left empty."""
    return (crate_toml, "[dependencies]\n", "[dependencies]\n" + line + "\n")


# broker-ibkr (B50): the spike's adapter, its scripted-Gateway tests and the stand-in Gateway on 127.0.0.1.
BI_TEST = ["cargo", "test", "-q", "-p", "broker-ibkr", "--lib", "--test", "adapter", "--test", "wire_gateway",
           "--test", "bars_props", "--test", "pacing_props", "--test", "ticks_props", "--test", "wire_feed",
           "--test", "paper_connect", "--test", "wire_scanner"]
# Paper orders (B61): the adapter's tests and the whole broker sessions.
# The sessions moved to engine in B62, with the reconciliation rules they check.
BI_ORDERS_TEST = ["sh", "-c", "cargo test -q -p broker-ibkr --lib --test adapter --test wire_gateway"
                  " && cargo test -q -p engine --test broker_sessions"]
# Reconciliation, stops and cash in the engine (B62).
RECON_TEST = ["cargo", "test", "-q", "-p", "engine", "--lib", "--test", "broker_sessions"]
API_RECON = "crates/api/src/recon.rs"
API_RECON_TEST = ["cargo", "test", "-q", "-p", "api", "--lib", "--test", "reconciliation"]
API_RECON_SQL = ["cargo", "test", "-q", "-p", "api", "--test", "sqlserver", "the_reconciliation_screen", "--", "--include-ignored"]
RECON_SQL = ["cargo", "test", "-q", "-p", "store", "--test", "sqlserver", "reconciliation_runs", "--",
             "--include-ignored"]
E_RECONCILER = "crates/engine/src/reconciler.rs"
S_RECON = "crates/store/src/recon.rs"
BI_SNAPSHOT = "crates/broker-ibkr/src/snapshot.rs"
# The shadow simulator and the calibration report (B64).
E_SHADOW = "crates/engine/src/shadow.rs"
SIM_CAL = "crates/sim/src/calibration.rs"
API_CAL = "crates/api/src/calibration.rs"
API_BACKEND = "crates/api/src/backend.rs"
API_SQL = "crates/api/src/sql.rs"
S_SHADOW = "crates/store/src/shadow.rs"
SHADOW_TEST = ["cargo", "test", "-q", "-p", "engine", "--lib", "shadow"]
SIM_CAL_TEST = ["cargo", "test", "-q", "-p", "sim", "--lib", "calibration"]
API_CAL_TEST = ["cargo", "test", "-q", "-p", "api", "--lib", "--test", "calibration"]
SHADOW_SQL = ["sh", "-c", "cargo test -q -p store --test sqlserver shadow_rows -- --include-ignored"
              " && cargo test -q -p api --test sqlserver the_calibration -- --include-ignored"]
# The market data feed and the Paper checks (B51).
BI_STREAM = "crates/broker-ibkr/src/stream.rs"
BI_FEED = "crates/broker-ibkr/src/feed.rs"
BI_PAPER = "crates/broker-ibkr/src/paper.rs"
BI_ADAPTER = "crates/broker-ibkr/src/adapter.rs"
BI_BARS = "crates/broker-ibkr/src/bars.rs"
BI_CASH = "crates/engine/src/cash.rs"
BI_CODES = "crates/broker-ibkr/src/codes.rs"
BI_CONNECT = "crates/broker-ibkr/src/connect.rs"
BI_ENV = "crates/broker-ibkr/src/env.rs"
BI_HEALTH = "crates/broker-ibkr/src/health.rs"
BI_LIVE_GATEWAY = "crates/broker-ibkr/src/live_gateway.rs"
BI_ORDERS = "crates/broker-ibkr/src/orders.rs"
BI_PACING = "crates/broker-ibkr/src/pacing.rs"
BI_PROTECT = "crates/engine/src/protect.rs"
BI_RECONCILE = "crates/engine/src/reconcile.rs"
BI_SETTINGS = "crates/broker-ibkr/src/settings.rs"
BI_TICKS = "crates/broker-ibkr/src/ticks.rs"

# The cash plan's morning USD.CAD order (Phase 4 part 6).
CP_FX = "crates/broker-ibkr/src/fx.rs"
CP_PLAN = "crates/engine/src/cashplan.rs"
CP_ENGINE = "crates/engine/src/engine.rs"
CP_LEDGER = "crates/execution/src/ledger.rs"
CP_STORE = "crates/store/src/cash_plan.rs"
CP_API = "crates/api/src/cash_plan.rs"
CP_UI = "ui/src/components/CashPlan.tsx"
CP_BI_TEST = ["cargo", "test", "-q", "-p", "broker-ibkr", "--lib", "--test", "fx", "--test", "wire_gateway"]
CP_ENGINE_TEST = ["cargo", "test", "-q", "-p", "engine", "--lib", "--test", "cash_plan"]
CP_LEDGER_TEST = ["cargo", "test", "-q", "-p", "execution", "--test", "ledger"]
CP_STORE_TEST = ["cargo", "test", "-q", "-p", "store", "--lib", "cash_plan"]
CP_API_TEST = ["cargo", "test", "-q", "-p", "api", "--lib", "--test", "cash_plan"]
CP_UI_TEST = [NPM, "--prefix", "ui", "test", "--silent", "--", "src/components/CashPlan.test.tsx"]

# The Live day (built ahead of B80).
SC_DESK = "crates/engine/src/desk.rs"
SC_ENGINE = "crates/engine/src/engine.rs"
SC_TEST = ["cargo", "test", "-q", "-p", "engine", "--test", "stop_confirm", "--test", "paper_day", "--test", "paper_desk"]
HOLD_BOT = "crates/engine/src/bot.rs"
HOLD_ENGINE = "crates/engine/src/engine.rs"
HOLD_DRIVER = "crates/engine/src/driver.rs"
HOLD_DAY = "apps/tradingd/src/day.rs"
HOLD_PAPER = "apps/tradingd/src/paper.rs"
HOLD_API = "crates/api/src/holds.rs"
HOLD_RECON = "crates/api/src/recon.rs"
HOLD_STORE = "crates/store/src/recon.rs"
HOLD_ENGINE_TEST = ["cargo", "test", "-q", "-p", "engine", "--lib", "--test", "five_days"]
HOLD_DAY_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--test", "day", "--test", "paper_run"]
HOLD_API_TEST = ["cargo", "test", "-q", "-p", "api", "--test", "holds"]
HOLD_SQL_TEST = ["cargo", "test", "-q", "-p", "api", "--test", "sqlserver", "reconciliation_screen_on_real", "--", "--include-ignored"]
LD_DESK = "crates/engine/src/desk.rs"
LD_ENGINE = "crates/engine/src/engine.rs"
LD_PAPER = "apps/tradingd/src/paper.rs"
LD_LIB = "apps/tradingd/src/lib.rs"
LD_DAY = "apps/tradingd/src/day.rs"
LD_CTL = "apps/tradingctl/src/account.rs"
LD_ACCOUNTS = "crates/store/src/accounts.rs"
LD_TABLES = "crates/store/src/tables.rs"
LD_ENGINE_TEST = ["cargo", "test", "-q", "-p", "engine", "--test", "live_day"]
LD_DAY_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--lib", "--test", "paper_run", "--test", "day"]
LD_CTL_TEST = ["cargo", "test", "-q", "-p", "tradingctl", "--test", "account"]
LD_SQL_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--test", "paper_books", "live", "--", "--include-ignored"]


SIM_MODEL = "crates/sim/src/model.rs"
SIM_STORE = "crates/store/src/simulator.rs"
SIM_BOOK = "crates/store/src/book.rs"
SIM_ENGINE = "crates/engine/src/engine.rs"
SIM_DESK = "crates/engine/src/desk.rs"
SIM_SHADOW = "crates/engine/src/shadow.rs"
SIM_VENUE = "crates/engine/src/venue.rs"
SIM_DRIVER = "crates/engine/src/driver.rs"
SIM_DAY = "apps/tradingd/src/day.rs"
SIM_DAY_SQL = "apps/tradingd/src/day_sql.rs"
SIM_PAPER_SQL = "apps/tradingd/src/paper_sql.rs"
SIM_BOOKS = "apps/tradingd/src/book.rs"
SIM_LOG = "apps/tradingd/src/broker_log.rs"
SIM_API = "crates/api/src/simulator.rs"
API_CAL = "crates/api/src/calibration.rs"
SIM_UNIT_TEST = ["cargo", "test", "-q", "-p", "sim", "--lib", "model"]
SIM_STORE_TEST = ["cargo", "test", "-q", "-p", "store", "--lib", "simulator"]
SIM_ENGINE_TEST = ["cargo", "test", "-q", "-p", "engine", "--lib", "--test", "five_days"]
SIM_DAY_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--test", "day"]
SIM_SQL_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--test", "day_sql", "--test", "paper_books", "--", "--include-ignored"]
SIM_API_TEST = ["cargo", "test", "-q", "-p", "api", "--test", "simulator", "--test", "calibration"]

# IBKR's Tiered plan, refused entries, balances put right, the market's label, and a start during the day.
CM_REGIME = "crates/engine/src/regime.rs"
CM_PROMPT = "crates/engine/src/prompt.rs"
CM_BALANCES = "apps/tradingd/src/balances.rs"
CM_STRATEGIES = "crates/store/src/strategies.rs"
CM_LIB_TEST = ["cargo", "test", "-q", "-p", "engine", "--lib"]
CM_MARKET_TEST = ["cargo", "test", "-q", "-p", "engine", "--test", "market"]
CM_DAYS_TEST = ["cargo", "test", "-q", "-p", "engine", "--test", "five_days"]
CM_DESK_TEST = ["cargo", "test", "-q", "-p", "engine", "--lib", "--test", "paper_desk"]
CM_FEED_TEST = ["cargo", "test", "-q", "-p", "marketdata", "--lib", "--test", "runner"]
CM_BALANCES_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--lib", "balances"]
CM_BALANCES_SQL_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--test", "balances_sql", "--", "--include-ignored"]

# A stock held keeps its prices, history and dates though its approval has ended.
HP_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--no-fail-fast", "--lib", "--test", "day", "--test", "paper_run", "--", "held"]
# Trend Pullback's second version: a strong stock's pullback while the market rises, held for up to 60 sessions.
ST2 = "crates/strategy/src/strategies/trend_pullback_v2.rs"
ERUN = "crates/engine/src/runner.rs"
LH_TEST = ["cargo", "test", "-q", "-p", "engine", "--lib", "--test", "longer_hold"]
LH_LISTS = ["cargo", "test", "-q", "-p", "strategy", "-p", "ai", "--lib", "--test", "catalogue"]
# The same hold on a Paper account, through the stand-in IBKR.
LH_PAPER_TEST = ["cargo", "test", "-q", "-p", "engine", "--test", "paper_longer_hold"]
# The wide search for it: the most traded stocks, their strength, and the strong ones in a pullback.
MD_STRONG = "crates/marketdata/src/strength.rs"
WS_TEST = ["cargo", "test", "-q", "-p", "marketdata", "--test", "strength"]
WS_WIRE_TEST = ["cargo", "test", "-q", "-p", "broker-ibkr", "--test", "wire_scanner"]
WS_DAY_TEST = ["cargo", "test", "-q", "-p", "tradingd", "--no-fail-fast", "--lib", "--test", "day", "--", "search", "strong_stock"]


CASES = {
    "archcheck": [
        # The checker itself (the spike's 11).
        case("A1 dev dependencies counted as shipped", [(ARCH_LIB, ".filter(|(_, k)| *k != Kind::Dev)", ".filter(|(_, k)| true || *k != Kind::Dev)")], ARCH_TEST),
        case("A2 the owner rule ignores who may use it", [(ARCH_LIB, "if uses && !allowed.contains(&m.as_str()) {", "if uses && false {")], ARCH_TEST),
        case("A3 only direct dependencies followed", [(ARCH_LIB, "                    queue.push_back(d);", "                    if p == from { queue.push_back(d); }")], ARCH_TEST),
        case("A4 a misspelt pure crate skipped quietly", [(ARCH_LIB, '            out.push(format!("{p} is listed as pure but is not in the workspace"));\n', "")], ARCH_TEST),
        case("A5 build dependencies ignored", [(ARCH_LIB, ".filter(|(_, k)| *k != Kind::Dev)", ".filter(|(_, k)| *k == Kind::Normal)")], ARCH_TEST),
        case("A6 chain printed backwards", [(ARCH_LIB, "                chain.reverse();\n", "")], ARCH_TEST),
        case("A7 the test reads dev edges as normal", [(ARCH_RULES, 'Some("dev") => Kind::Dev,', 'Some("dev") => Kind::Normal,')], ARCH_TEST),
        case("A8 the test drops build edges", [(ARCH_RULES, 'Some("build") => Kind::Build,', 'Some("build") => Kind::Dev,')], ARCH_TEST),
        case("A9 never rules not checked", [(ARCH_LIB, "    for (from, targets) in rules.never {", "    for (from, targets) in rules.never.iter().take(0) {")], ARCH_TEST),
        case("A10 a never rule for a misspelt crate skipped quietly", [(ARCH_LIB, '            out.push(format!(\n                "{from} has a never rule but is not in the workspace"\n            ));\n', "")], ARCH_TEST),
        case("A11 a test-only crate gets the general message", [(ARCH_LIB, "out.push(if allowed.is_empty() {", "out.push(if false {")], ARCH_TEST),
        # Forbidden dependencies planted in the real workspace (B03's done-when).
        case("P1 risk reads the database", [dep("crates/risk/Cargo.toml", 'store = { path = "../store" }')], ARCH_TEST,
             "risk must not reach store: risk -> store"),
        case("P2 domain pulls in Tokio, which every pure crate reaching domain would then reach",
             [dep("crates/domain/Cargo.toml", 'tokio = "1.54.1"')], ARCH_TEST, "domain must not reach tokio: domain -> tokio"),
        case("P3 the AI crate uses the database", [dep("crates/ai/Cargo.toml", 'store = { path = "../store" }')], ARCH_TEST,
             "ai must never reach store: ai -> store"),
        case("P4 the AI crate reaches the broker through notify",
             [dep("crates/notify/Cargo.toml", 'broker-ibkr = { path = "../broker-ibkr" }'), dep("crates/ai/Cargo.toml", 'notify = { path = "../notify" }')],
             ARCH_TEST, "ai must never reach broker-ibkr: ai -> notify -> broker-ibkr"),
        case("P5 tradingctl links the engine", [dep("apps/tradingctl/Cargo.toml", 'engine = { path = "../../crates/engine" }')], ARCH_TEST,
             "tradingctl must never reach engine: tradingctl -> engine"),
        case("P6 the engine ships with testkit", [dep("crates/engine/Cargo.toml", 'testkit = { path = "../testkit" }')], ARCH_TEST,
             "engine depends on testkit, which is for tests only (a dev-dependency)"),
        case("P7 the backup task links the database", [dep("apps/tradingtask/Cargo.toml", 'store = { path = "../../crates/store" }')], ARCH_TEST,
             "tradingtask must not reach store: tradingtask -> store"),
        case("P8 a library sets up logging", [dep("crates/marketdata/Cargo.toml", 'tracing-subscriber = "0.3.23"')], ARCH_TEST,
             "marketdata depends on tracing-subscriber, which only tradingd, tradingctl may use"),
        case("P9 store reaches up to the engine", [dep("crates/store/Cargo.toml", 'engine = { path = "../engine" }')], ARCH_TEST,
             "store must never reach engine: store -> engine"),
    ],
    "domain": [
        case("N1 mixed-case environment text accepted", [(DENV, '"PAPER" => Some(Env::Paper),', '"PAPER" | "Paper" => Some(Env::Paper),')], DOMAIN_TEST, '"Paper"'),
        case("N2 Paper orders kept off the broker", [(DENV, "!matches!(self, Env::Virtual)", "matches!(self, Env::Live)")], DOMAIN_TEST),
        case("N3 the Paper marker names Live", [(DENV, "impl EnvKind for Paper {\n    const ENV: Env = Env::Paper;", "impl EnvKind for Paper {\n    const ENV: Env = Env::Live;")], DOMAIN_TEST),
        case("N4 an id's middle groups printed swapped", [(DIDS, "        (raw >> 80) as u16,\n        (raw >> 64) as u16,", "        (raw >> 64) as u16,\n        (raw >> 80) as u16,")], DOMAIN_TEST),
        case("N5 an id with a plus sign accepted", [(DIDS, "        || !groups\n            .iter()\n            .all(|g| g.bytes().all(|b| b.is_ascii_hexdigit()))\n", "")], DOMAIN_TEST, "+1234567"),
        case("N6 an id's group lengths not checked", [(DIDS, "if lengths != [8, 4, 4, 4, 12]", "if lengths.len() != 5")], DOMAIN_TEST),
        case("N7 lower-case letters after the first accepted", [(DMKT, "bytes.all(|b| b.is_ascii_uppercase() ||", "bytes.all(|b| b.is_ascii_alphabetic() ||")], DOMAIN_TEST, '"Aapl"'),
        case("N8 a lower-case first letter accepted", [(DMKT, "bytes.next().is_some_and(|b| b.is_ascii_uppercase())", "bytes.next().is_some_and(|b| b.is_ascii_alphabetic())")], DOMAIN_TEST, '"aAPL"'),
        case("N9 a 17-character symbol accepted", [(DMKT, "text.len() <= 16", "text.len() <= 17")], DOMAIN_TEST, "ABCDEFGHIJKLMNOPQ"),
        case("N10 a bar known at its start", [(DMKT, "            MarketEvent::Bar(b) => b.end(),", "            MarketEvent::Bar(b) => b.start,")], DOMAIN_TEST),
        case("N11 a close above the high accepted", [(DMKT, "            && self.high >= self.open.max(self.close)\n", "            && self.high >= self.open\n")], DOMAIN_TEST, "close above the high"),
        case("N12 dollars added to Canadian dollars", [(DMON, "        self.same_currency(other)?;\n        Ok(Money::new(self.amount + other.amount", "        Ok(Money::new(self.amount + other.amount")], DOMAIN_TEST),
        case("N13 a zero quantity accepted", [(DORD, "if qty <= Decimal::ZERO {", "if qty < Decimal::ZERO {")], DOMAIN_TEST),
        case("N14 a zero price accepted", [(DORD, ".filter(|p| *p <= Decimal::ZERO)", ".filter(|p| *p < Decimal::ZERO)")], DOMAIN_TEST),
        case("N15 a good-till-cancelled entry accepted", [(DORD, "if purpose == Purpose::Entry && tif != TimeInForce::Day {", "if purpose == Purpose::Entry && tif != TimeInForce::Day && qty > Decimal::from(1_000_000) {")], DOMAIN_TEST),
        case("N16 a limit order accepted as the protective stop", [(DORD, "if purpose == Purpose::Stop && order_type.stop_price().is_none() {", "if purpose == Purpose::Stop && order_type == OrderType::Market {")], DOMAIN_TEST),
        case("N17 a flatten buys", [(DORD, "            Purpose::Entry => Side::Buy,", "            Purpose::Entry | Purpose::Flatten => Side::Buy,")], DOMAIN_TEST),
        case("N18 a parameter at its maximum refused", [(DSTR, "value > self.max", "value >= self.max")], DOMAIN_TEST, "3.0"),
        case("N19 the step grid counted from zero", [(DSTR, "!((value - self.min) % self.step).is_zero()", "!(value % self.step).is_zero()")], DOMAIN_TEST, "the grid starts at the minimum"),
        case("N20 the step grid ignored", [(DSTR, "if self.step > Decimal::ZERO && !((value - self.min) % self.step).is_zero() {", "if self.step < Decimal::ZERO {")], DOMAIN_TEST),
        case("N21 0 accepted for every parameter", [(DSTR, "if self.zero_means_off && value.is_zero() {", "if value.is_zero() {")], DOMAIN_TEST),
        case("N22 0 refused where it turns the feature off", [(DSTR, "if self.zero_means_off && value.is_zero() {", "if false && self.zero_means_off && value.is_zero() {")], DOMAIN_TEST),
    ],
    "testkit": [
        case("K1 advance goes back", [(KCLK, "            by >= Duration::zero(),\n", "            by >= Duration::days(-1),\n")], TESTKIT_TEST),
        case("K2 advance_to goes back", [(KCLK, "assert!(to >= *now,", "assert!(to >= *now - Duration::days(1),")], TESTKIT_TEST),
        case("K3 a different generator", [(KDAY, "self.0.wrapping_add(0x9e37_79b9_7f4a_7c15)", "self.0.wrapping_add(0x9e37_79b9_7f4a_7c17)")], TESTKIT_TEST),
        case("K4 a different stock hash", [(KDAY, "bytes.iter().fold(0xcbf2_9ce4_8422_2325,", "bytes.iter().fold(0xcbf2_9ce4_8422_2327,")], TESTKIT_TEST),
        case("K5 every stock on one random stream", [(KDAY, "Rng(self.seed ^ fnv1a(s.symbol.as_str().as_bytes())),", "Rng(self.seed),")], TESTKIT_TEST, "each stock has its own stream"),
        case("K6 a day seeded from the wall clock", [(KDAY, "Rng(self.seed ^ fnv1a(s.symbol.as_str().as_bytes())),", "Rng(self.seed ^ fnv1a(s.symbol.as_str().as_bytes()) ^ std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64),")], TESTKIT_TEST),
        case("K7 halts ignored", [(KDAY, "if s.halts.iter().any(|(from, to)| *from < end && start < *to) {", "if s.halts.iter().any(|(from, to)| *from < end && start < *to && false) {")], TESTKIT_TEST),
        case("K8 bars that only touch a halt dropped", [(KDAY, "*from < end && start < *to", "*from <= end && start <= *to")], TESTKIT_TEST),
        case("K9 a partial last bar kept", [(KDAY, "let bars = (self.close - self.open).num_seconds() / i64::from(self.bar_seconds);", "let bars = ((self.close - self.open).num_seconds() + i64::from(self.bar_seconds) - 1) / i64::from(self.bar_seconds);")], TESTKIT_TEST),
        case("K10 the ask below the bid", [(KDAY, "ask: cents(bid + spread),", "ask: cents(bid - spread),")], TESTKIT_TEST),
        case("K11 a quote stamped at its bar's start", [(KDAY, "                    at: end,\n", "                    at: start,\n")], TESTKIT_TEST),
        case("K12 the next bar doesn't open at the last close", [(KDAY, "                *price = p;\n", "")], TESTKIT_TEST),
        case("K13 the feed sends a stock's events newest first", [(KFEED, "        for e in events {\n            tx.try_send", "        for e in events.iter().rev() {\n            tx.try_send")], TESTKIT_TEST),
        case("K14 an unknown stock gets an empty feed", [(KFEED, '            .ok_or_else(|| FeedError(format!("no prices scripted for {symbol}")))?;', "            .map(|v| v.as_slice())\n            .unwrap_or(&[]);")], TESTKIT_TEST),
        case("K15 a subscription not logged", [(KFEED, "            .push(FeedCall::Subscribe(symbol.clone()));", "            .retain(|_| true);")], TESTKIT_TEST),
        case("K16 the broker's replies used last first", [(KBRK, ".pop_front();", ".pop_back();")], TESTKIT_TEST),
        case("K17 a hanging broker answers", [(KBRK, "Some(Reply::Hang) => std::future::pending().await,", 'Some(Reply::Hang) => Err(AdapterError::Unavailable("hang".into())),')], TESTKIT_TEST),
        case("K18 the broker forgets what it was sent", [(KBRK, "        self.sent.lock().unwrap().push(intent.clone());\n", "")], TESTKIT_TEST),
        case("K19 running out of replies accepts the order", [(KBRK, '            None => panic!("ScriptedBroker: no reply scripted for intent {}", intent.id),', "            None => Ok(SubmitAck {\n                env: E::ENV,\n                intent: intent.id,\n            }),")], TESTKIT_TEST),
        case("K20 cancelled orders reported as working", [(KBRK, "status: if cancels.contains(&intent) {", "status: if cancels.contains(&intent) && false {")], TESTKIT_TEST),
        case("K21 a refused order reported as at the broker", [(KBRK, "            Some(Reply::Reject { code, message }) => Err(AdapterError::Rejected { code, message }),", "            Some(Reply::Reject { code, message }) => {\n                self.accepted.lock().unwrap().push(intent.id);\n                Err(AdapterError::Rejected { code, message })\n            }")], TESTKIT_TEST),
        case("K22 cancels not logged", [(KBRK, "        self.cancels.lock().unwrap().push(intent);\n", "        let _ = intent;\n")], TESTKIT_TEST),
        case("K23 recorded executions not reported", [(KBRK, "        Ok(self.executions.lock().unwrap().clone())", "        Ok(Vec::new())")], TESTKIT_TEST),
        case("K24 an accepted order forgotten at a restart", [(KBRK, "                self.accepted.lock().unwrap().push(intent.id);\n", "")], TESTKIT_TEST),
    ],
    "execution": [
        # The compile-time checks: each plant makes a program in tests/ui compile that must not.
        case("X1 Virtual made a broker environment", [(DENV, "impl BrokerEnv for Paper {}\n", "impl BrokerEnv for Paper {}\nimpl BrokerEnv for Virtual {}\n")], EXEC_UI, COMPILED),
        case("X2 the simulator serves Paper too", [(XSIM, "    async fn executions(&self) -> Result<Vec<Execution>, AdapterError> {\n        Ok(self.state.lock().unwrap().executions.clone())\n    }\n}\n", "    async fn executions(&self) -> Result<Vec<Execution>, AdapterError> {\n        Ok(self.state.lock().unwrap().executions.clone())\n    }\n}\n\nimpl ExecutionAdapter<domain::Paper> for SimAdapter {\n    async fn submit(&self, intent: &OrderIntent<domain::Paper>) -> Result<SubmitAck, AdapterError> {\n        let v = OrderIntent::<Virtual> {\n            id: intent.id,\n            account: domain::AccountId::from_u128(intent.account.as_u128()),\n            bot: intent.bot.clone(),\n            symbol: intent.symbol.clone(),\n            spec: intent.spec.clone(),\n            risk_decision: intent.risk_decision,\n        };\n        <Self as ExecutionAdapter<Virtual>>::submit(self, &v).await\n    }\n    async fn cancel(&self, intent: IntentId) -> Result<(), AdapterError> {\n        <Self as ExecutionAdapter<Virtual>>::cancel(self, intent).await\n    }\n    async fn orders(&self) -> Result<Vec<BrokerOrder>, AdapterError> {\n        <Self as ExecutionAdapter<Virtual>>::orders(self).await\n    }\n    async fn executions(&self) -> Result<Vec<Execution>, AdapterError> {\n        <Self as ExecutionAdapter<Virtual>>::executions(self).await\n    }\n}\n")], EXEC_UI, COMPILED),
        case("XF6 the abort hook in the normal build", [(XFLT, '#[cfg(feature = "fault-injection")]\n#[derive(Debug, Clone, Copy)]\npub struct AbortAt', '#[derive(Debug, Clone, Copy)]\npub struct AbortAt'), (XFLT, '#[cfg(feature = "fault-injection")]\nimpl AbortAt {', 'impl AbortAt {'), (XFLT, '#[cfg(feature = "fault-injection")]\nimpl Faults for AbortAt {', 'impl Faults for AbortAt {')], EXEC_UI, COMPILED),
        # Sending.
        case("X3 another account's order sent", [(XACT, "if intent.account != self.account {", "if intent.account != self.account && intent.bot.is_some() {")], EXEC_TEST, "no reply scripted"),
        case("X4 the broker's refusal reworded", [(XACT, "let _ = self.set_state(intent.id, IntentState::Rejected).await;\n                Err(PlaceError::Adapter(e))", "let _ = self.set_state(intent.id, IntentState::Rejected).await;\n                Err(PlaceError::Adapter(AdapterError::Unavailable(e.to_string())))")], EXEC_TEST),
        case("X5 the simulator answers as Paper", [(XSIM, "                env: domain::Env::Virtual,", "                env: domain::Env::Paper,")], EXEC_TEST),
        case("X6 the simulator forgets its orders", [(XSIM, "            st.sent.push(intent.clone());\n", "")], EXEC_TEST),
        case("X7 the actor names the wrong environment", [(XACT, "    pub fn env(&self) -> Env {\n        E::ENV", "    pub fn env(&self) -> Env {\n        Env::Virtual")], EXEC_TEST),
        case("X8 the wrong-account error names them the other way round", [(XACT, "                actor: self.account,\n                intent: intent.account,", "                actor: intent.account,\n                intent: self.account,")], EXEC_TEST),
        # Save before acting, and the three crash points (Doc 2; Doc 13, 13.7).
        case("X9 the intent saved only after it is sent", [(XACT, "        self.outbox.save(intent).await.map_err(PlaceError::Outbox)?;\n", ""), (XACT, "            Ok(ack) => {\n                self.faults.at(FaultPoint::AfterHandOff);", "            Ok(ack) => {\n                let _ = self.outbox.save(intent).await;\n                self.faults.at(FaultPoint::AfterHandOff);")], EXEC_TEST),
        case("X10 no crash point after the commit", [(XACT, "        self.faults.at(FaultPoint::AfterOutboxCommit);\n        match self.adapter.submit(intent).await {", "        match self.adapter.submit(intent).await {")], EXEC_TEST),
        case("X11 the hand-off point before the hand-off", [(XACT, "        self.faults.at(FaultPoint::AfterOutboxCommit);\n        match self.adapter.submit(intent).await {\n            Ok(ack) => {\n                self.faults.at(FaultPoint::AfterHandOff);\n", "        self.faults.at(FaultPoint::AfterOutboxCommit);\n        self.faults.at(FaultPoint::AfterHandOff);\n        match self.adapter.submit(intent).await {\n            Ok(ack) => {\n")], EXEC_TEST),
        case("X12 the first-fill point before the fill is committed", [(XACT, "                match self.outbox.record_execution(&e).await {\n                    Ok(true) => {\n                        if !self.first_fill_seen {\n                            self.first_fill_seen = true;\n                            self.faults.at(FaultPoint::AfterFirstFill);\n                        }\n", "                if !self.first_fill_seen {\n                    self.first_fill_seen = true;\n                    self.faults.at(FaultPoint::AfterFirstFill);\n                }\n                match self.outbox.record_execution(&e).await {\n                    Ok(true) => {\n")], EXEC_TEST),
        case("X13 a fill reported twice applied twice", [(XACT, "                if self.applied.contains(&e.exec_id) {\n                    return;\n                }\n", ""), (XACT, "        if !self.applied.insert(e.exec_id.clone()) {\n            return;\n        }\n", "        self.applied.insert(e.exec_id.clone());\n"), (XOUT, "        if m.executions.iter().any(|x| x.exec_id == e.exec_id) {\n            return Ok(false);\n        }\n", "")], EXEC_TEST),
        case("X14 the actor forgets which fills it applied", [(XACT, "                if self.applied.contains(&e.exec_id) {\n                    return;\n                }\n", ""), (XACT, "        if !self.applied.insert(e.exec_id.clone()) {\n            return;\n        }\n", "        self.applied.insert(e.exec_id.clone());\n")], EXEC_TEST, same="the outbox refuses an exec id it already has, and only a new one is applied"),
        case("X15 a fill reported again at a restart counted as new", [(XACT, "            if self.applied.contains(&e.exec_id) {\n                report.fills_already_applied += 1;\n                continue;\n            }\n", "")], EXEC_TEST),
        case("X16 a restart adopts nothing", [(XACT, "                (IntentState::Saved, Some(_)) => {\n                    report.adopted.push(id);\n                    Some(IntentState::Sent)\n                }\n", "                (IntentState::Saved, Some(_)) => {\n                    report.never_sent.push(id);\n                    Some(IntentState::NeverSent)\n                }\n")], EXEC_TEST),
        case("X17 a restart sends again what the broker never got", [(XACT, "                (IntentState::Saved, None) => {\n                    report.never_sent.push(id);\n                    Some(IntentState::NeverSent)\n                }\n", "                (IntentState::Saved, None) => {\n                    let again = self.intents[&id].0.clone();\n                    let _ = self.adapter.submit(&again).await;\n                    report.adopted.push(id);\n                    Some(IntentState::Sent)\n                }\n")], EXEC_TEST),
        case("X18 an order the broker cancelled adopted as working", [(XACT, "                (IntentState::Saved, Some(BrokerStatus::Cancelled)) => {\n                    report.adopted.push(id);\n                    Some(IntentState::Cancelled)\n                }\n", "")], EXEC_TEST),
        case("X19 a sent order cancelled while down kept as sent", [(XACT, "                (IntentState::Sent, Some(BrokerStatus::Cancelled)) => Some(IntentState::Cancelled),\n", "")], EXEC_TEST),
        case("X20 positions not rebuilt from the outbox", [(XACT, "        for e in &saved.executions {\n            self.apply(e).await;\n        }\n", "")], EXEC_TEST),
        case("X21 the outbox not told an order was sent", [(XACT, "if self.set_state(intent.id, IntentState::Sent).await.is_err() {", "if self.set_state(intent.id, IntentState::Saved).await.is_err() {")], EXEC_TEST),
        case("X22 an outbox failure after sending doesn't halt", [(XACT, "                if self.set_state(intent.id, IntentState::Sent).await.is_err() {\n                    self.halted = true;\n                }", "                let _ = self.set_state(intent.id, IntentState::Sent).await;")], EXEC_TEST),
        case("X23 a fill applied without being committed", [(XACT, "                    Err(_) => self.halted = true,", "                    Err(_) => self.apply(&e).await,")], EXEC_TEST),
        case("X24 a refusal left as saved", [(XACT, "                let _ = self.set_state(intent.id, IntentState::Rejected).await;\n", "")], EXEC_TEST),
        # Fills, cancels and positions.
        case("X25 the broker's cancel ignored", [(XACT, "                if status == BrokerStatus::Cancelled\n", "                if status == BrokerStatus::Unknown\n")], EXEC_TEST),
        case("X26 a filled order marked cancelled by a late confirmation", [(XACT, "                    && self.state(intent).is_some_and(IntentState::working)\n", "")], EXEC_TEST),
        case("X27 a sale adds shares", [(XACT, "            Side::Sell => *held -= e.qty,", "            Side::Sell => *held += e.qty,")], EXEC_TEST),
        case("X28 a part fill marks the order filled", [(XACT, "        if *done >= qty {", "        if *done > Decimal::ZERO {")], EXEC_TEST),
        case("X29 a fill for an unknown order not counted", [(XACT, "            self.unknown_fills += 1;\n", "")], EXEC_TEST),
        # Halts and the inboxes (Doc 2).
        case("X30 a halt cancels nothing", [(XACT, "        for id in working {", "        for id in working.into_iter().filter(|_| false) {")], EXEC_TEST),
        case("X31 a halt cancels stops and exits too", [(XACT, "i.spec.purpose() == Purpose::Entry && *s == IntentState::Sent", "i.spec.purpose() != Purpose::Flatten && *s == IntentState::Sent")], EXEC_TEST),
        case("X32 a halt refuses exits too", [(XACT, "        if self.halted && intent.spec.purpose() == Purpose::Entry {", "        if self.halted {")], EXEC_TEST),
        case("X33 a halt doesn't stop entries", [(XACT, "        if self.halted && intent.spec.purpose() == Purpose::Entry {", "        if self.halted && intent.spec.purpose() == Purpose::Flatten {")], EXEC_TEST),
        case("X34 entries read before exits and halts", [(XACT, "                Some(EntryMsg(intent, reply)) = entries.recv() => {\n                    let r = self.place(&intent).await;\n                    let _ = reply.send(r);\n                }\n                else => break,", "                else => break,"), (XACT, "                biased;\n", "                biased;\n                Some(EntryMsg(intent, reply)) = entries.recv() => {\n                    let r = self.place(&intent).await;\n                    let _ = reply.send(r);\n                }\n")], EXEC_TEST),
        case("X35 the broker's news read after entries", [(XACT, "                Some(e) = events.recv() => self.on_event(e).await,\n                Some(EntryMsg(intent, reply)) = entries.recv() => {\n                    let r = self.place(&intent).await;\n                    let _ = reply.send(r);\n                }\n", "                Some(EntryMsg(intent, reply)) = entries.recv() => {\n                    let r = self.place(&intent).await;\n                    let _ = reply.send(r);\n                }\n                Some(e) = events.recv() => self.on_event(e).await,\n")], EXEC_TEST, same="nothing the actor does with an entry depends on its fills yet, and settle applies waiting fills before it answers; B29's risk check reads positions through settle"),
        case("X36 a full entry inbox reported as suspended", [(XACT, "Err(mpsc::error::TrySendError::Full(_)) => Err(PlaceError::Busy),", "Err(mpsc::error::TrySendError::Full(_)) => Err(PlaceError::Suspended),")], EXEC_TEST),
        case("X37 the entry inbox larger than Doc 2's", [(XACT, "pub const ENTRY_INBOX: usize = 256;", "pub const ENTRY_INBOX: usize = 1024;")], EXEC_TEST),
        case("X38 the broker inbox smaller than Doc 2's", [(XACT, "pub const BROKER_INBOX: usize = 4096;", "pub const BROKER_INBOX: usize = 256;")], EXEC_TEST),
        case("X39 the actor stops when the adapter's events end", [(XACT, "                Some(e) = events.recv() => self.on_event(e).await,", "                e = events.recv() => match e {\n                    Some(e) => self.on_event(e).await,\n                    None => break,\n                },")], EXEC_TEST),
        case("X40 settle answers before applying the waiting fills", [(XACT, "                        while let Ok(e) = events.try_recv() {\n                            self.on_event(e).await;\n                        }\n", "")], EXEC_TEST),
        case("X41 the view not kept up to date", [(XACT, "                *v = now;\n", "                let _ = &now;\n")], EXEC_TEST),
        # Supervision (Doc 2): a panic suspends only its own account, and says why.
        case("X42 a panic's reason lost", [(XACT, "                Err(e) if e.is_panic() => {", "                Err(e) if e.is_panic() && false => {")], EXEC_TEST),
        case("X43 a panic leaves the account looking alive", [(XACT, "            view.send_modify(|v| v.status = end);", "            let _ = end;")], EXEC_TEST, "not suspended"),
        # The fault-injection build refuses Live; the normal build doesn't.
        case("X44 the normal build refuses Live", [(XACT, "if crate::fault::fault_injection_build() && E::ENV == Env::Live {", "if E::ENV == Env::Live {")], EXEC_TEST),
        case("X45 the fault-injection build starts Live", [(XACT, "if crate::fault::fault_injection_build() && E::ENV == Env::Live {", "if crate::fault::fault_injection_build() && E::ENV == Env::Paper {")], EXEC_FI),
        # The outbox.
        case("XO1 an intent saved twice", [(XOUT, "        if m.intents.contains_key(&intent.id) {", "        if m.intents.contains_key(&intent.id) && false {")], EXEC_TEST),
        case("XO2 intents read back by id, not as saved", [(XOUT, "intents: m.order.iter().map(|id| m.intents[id].clone()).collect(),", "intents: m.intents.values().cloned().collect(),")], EXEC_TEST),
        case("XO3 a state for an unknown intent accepted", [(XOUT, 'None => Err(OutboxError(format!("intent {id} was never saved"))),', "None => Ok(()),")], EXEC_TEST),
        case("XO4 an exec id recorded twice", [(XOUT, "        if m.executions.iter().any(|x| x.exec_id == e.exec_id) {\n            return Ok(false);\n        }\n", "")], EXEC_TEST),
        case("XO5 a filled intent still working", [(XOUT, "matches!(self, IntentState::Saved | IntentState::Sent)", "matches!(self, IntentState::Saved | IntentState::Sent | IntentState::Filled)")], EXEC_TEST),
        # The crash points.
        case("XF1 a point renamed", [(XFLT, 'FaultPoint::AfterHandOff => "after_hand_off",', 'FaultPoint::AfterHandOff => "after_handoff",')], EXEC_TEST),
        case("XF2 any name read as a point", [(XFLT, "FaultPoint::ALL.into_iter().find(|p| p.name() == name)", "FaultPoint::ALL.into_iter().find(|p| name.contains(p.name()) || !name.is_empty())")], EXEC_TEST),
        case("XF3 the normal build's hook aborts", [(XFLT, "    fn at(&self, _point: FaultPoint) {}", "    fn at(&self, _point: FaultPoint) {\n        std::process::abort();\n    }")], EXEC_TEST),
        case("XF4 the abort hook also ends at the commit", [(XFLT, "        if point == self.0 {\n            std::process::abort();", "        if point == self.0 || point == FaultPoint::AfterOutboxCommit {\n            std::process::abort();")], EXEC_FI),
        case("XF5 the point read from another variable", [(XFLT, 'std::env::var("TRADING_FAULT")', 'std::env::var("TRADING_FAULTS")')], EXEC_FI, "not an abort"),
        case("XF7 the fault-injection build says it isn't one", [(XFLT, '    cfg!(feature = "fault-injection")\n}', "    false\n}")], EXEC_FI),
        # The simulator's adapter.
        case("XS1 the clock moves only its own stock", [(XSIM, "            Input::Open { .. } | Input::Close { .. } | Input::Clock { .. } => {", "            Input::Open { .. } | Input::Close { .. } => {")], EXEC_TEST),
        case("XS2 a stock met after the open starts closed", [(XSIM, "            if open {", "            if open && false {")], EXEC_TEST),
        case("XS3 a market buy priced to sell", [(XSIM, "                engine::Side::Buy => FAR_BUY,", "                engine::Side::Buy => FAR_SELL,")], EXEC_TEST),
        case("XS4 stop-limits taken as stops", [(XSIM, '            OrderType::StopLimit { .. } => {\n                return Err(AdapterError::Rejected {\n                    code: 0,\n                    message: "the simulator takes market, limit and stop orders".into(),\n                });\n            }\n', "            OrderType::StopLimit { stop, .. } => Kind::Stop(stop),\n")], EXEC_TEST),
        case("XS5 the simulator's refusal ignored", [(XSIM, "        let refused = out.iter().find_map(|o| match o {", "        let refused: Option<&str> = None;\n        let _ = out.iter().find_map(|o| match o {")], EXEC_TEST),
        case("XS6 another order's refusal refuses this one", [(XSIM, "            Output::Rejected { id: r, why, .. } if *r == id => Some(*why),", "            Output::Rejected { why, .. } => Some(*why),")], EXEC_TEST),
        case("XS7 a submit's news lost", [(XSIM, "        let events = st.events(out);\n        self.queue(&mut st, events);\n        match refused {", "        let _ = st.events(out);\n        match refused {")], EXEC_TEST),
        case("XS8 news dropped when the inbox is full", [(XSIM, "                Err(TrySendError::Full(e)) => {\n                    st.undelivered.push_front(e);\n                    return;\n                }", "                Err(TrySendError::Full(_)) => {\n                    return;\n                }")], EXEC_TEST),
        case("XS9 waiting news delivered newest first", [(XSIM, "            if let Some(e) = st.undelivered.pop_front() {", "            if let Some(e) = st.undelivered.pop_back() {")], EXEC_TEST),
        case("XS10 a filled order never reported filled", [(XSIM, "                    if wanted.is_some_and(|q| done >= q) {", "                    if wanted.is_some_and(|q| done >= q) && false {")], EXEC_TEST),
        case("XS11 exec ids repeat", [(XSIM, "                    self.next_exec += 1;\n", "")], EXEC_TEST),
        case("XS12 market data out of order accepted", [(XSIM, "        if t < self.now {", "        if t < self.now && false {")], EXEC_TEST),
        case("XS13 orders taken as market data", [(XSIM, '            Input::Submit { .. }\n            | Input::Bracket { .. }\n            | Input::Modify { .. }\n            | Input::Cancel { .. } => {\n                return Err(AdapterError::Unavailable(\n                    "orders go through submit and cancel".into(),\n                ));\n            }\n', "")], EXEC_TEST),
        case("XS14 the same intent sent twice", [(XSIM, "        if st.intents.contains_key(&intent.id) {", "        if st.intents.contains_key(&intent.id) && false {")], EXEC_TEST),
        # The ledger (B27): its rules, projections, budgets, conversions, journal and check.
        case('XL1 a zero row allowed', [(XLED, '        if amount.is_zero() {\n            return false;\n        }\n', '')], XLED_TEST),
        case('XL2 a commission that pays money in', [(XLED, '            EntryKind::Buy | EntryKind::Commission | EntryKind::FxFee | EntryKind::Withdrawal => {', '            EntryKind::Commission => true,\n            EntryKind::Buy | EntryKind::FxFee | EntryKind::Withdrawal => {')], XLED_TEST),
        case('XL3 a dividend that names nothing', [(XLED, '            EntryKind::Dividend => matches!(link, Link::CorporateAction(_)),', '            EntryKind::Dividend => true,')], XLED_TEST),
        case("XL4 a broker sync in Virtual's rules", [(XLED, '            EntryKind::BrokerSync => env != Env::Virtual,', '            EntryKind::BrokerSync => true,')], XLED_TEST),
        case('XL5 rows written without the sign check', [(XLED, '        if !kind.sign_allows(amount) {\n            return refuse', '        if false && !kind.sign_allows(amount) {\n            return refuse')], XLED_TEST),
        case('XL6 rows not rounded', [(XLED, '        let amount = round4(amount);\n', '')], XLED_TEST),
        case('XL7 rows numbered from 0', [(XLED, '        let seq = self.entries.len() as u64 + 1;', '        let seq = self.entries.len() as u64;')], XLED_TEST),
        case('XL8 USD rows added to the CAD', [(XLED, '            Currency::Usd => self.usd += amount,', '            Currency::Usd => self.cad += amount,')], XLED_TEST),
        case('XL9 a repeated fill counted twice', [(XLED, '        if self.exec_ids.contains(&fill.exec_id) {\n            return Ok(false);', '        if false && self.exec_ids.contains(&fill.exec_id) {\n            return Ok(false);')], XLED_TEST),
        case('XL10 more sold than held', [(XLED, '        if fill.side == Side::Sell && fill.qty > held {', '        if fill.side == Side::Sell && fill.qty > held + Decimal::ONE {')], XLED_TEST),
        case('XL11 a buy taken as an exit', [(XLED, '            (Why::Entry(_), Side::Buy) | (Why::Exit(_), Side::Sell) => {}', '            (Why::Entry(_), Side::Buy) | (Why::Exit(_), Side::Sell) | (Why::Exit(_), Side::Buy) => {}')], XLED_TEST),
        case('XL12 no commission row', [(XLED, '        if commission > Decimal::ZERO {\n            self.push(', '        if commission < Decimal::ZERO {\n            self.push(')], XLED_TEST),
        case('XL13 the average cost without the commission', [(XLED, '                let cost = p.qty * p.avg_cost + value + commission;', '                let cost = p.qty * p.avg_cost + value;')], XLED_TEST),
        case('XL14 the cost base in USD', [(XLED, '                p.acb_cad += (value + commission) * fill.usd_cad;', '                p.acb_cad += value + commission;')], XLED_TEST),
        case('XL15 a sale keeps the whole cost base', [(XLED, '                p.acb_cad -= p.acb_cad * fill.qty / p.qty;\n', '')], XLED_TEST),
        case('XL16 a sold-out position stays', [(XLED, '                if gone {\n                    self.positions.remove(&fill.symbol);\n                }', '                if gone && false {\n                    self.positions.remove(&fill.symbol);\n                }')], XLED_TEST),
        case('XL17 a partly filled entry keeps its whole reservation', [(XLED, '            r.filled += fill.qty;', '            r.filled += Decimal::ZERO;')], XLED_TEST),
        case('XL18 a filled entry keeps its reservation', [(XLED, '            if r.filled >= r.qty {\n                self.reservations.remove(&i);', '            if r.filled > r.qty {\n                self.reservations.remove(&i);')], XLED_TEST),
        case("XL19 marks don't move the journal's low and high", [(XLED, '        if let Some(p) = self.positions.get(symbol) {\n            let t = &mut self.trades[p.trade];\n            t.low = t.low.min(price);\n            t.high = t.high.max(price);\n        }\n', '')], XLED_TEST),
        case('XL20 a stock not marked yet is worth nothing', [(XLED, '            .map(|(s, p)| p.qty * self.marks.get(s).copied().unwrap_or(p.avg_cost))', '            .map(|(s, p)| p.qty * self.marks.get(s).copied().unwrap_or(Decimal::ZERO))')], XLED_TEST),
        case('XL21 a conversion without the cash', [(XLED, '        if self.cash(fx.from) < need {', '        if self.cash(fx.from) < need - Decimal::ONE {')], XLED_TEST),
        case("XL22 a conversion's fee not counted in what it needs", [(XLED, '            + if fx.fee_currency == fx.from {\n                fx.fee', '            + if fx.fee_currency != fx.from {\n                fx.fee')], XLED_TEST),
        case('XL23 no FX fee row', [(XLED, '        if fx.fee > Decimal::ZERO {\n            self.push(', '        if fx.fee < Decimal::ZERO {\n            self.push(')], XLED_TEST),
        case("XL24 a conversion's amounts not rounded first", [(XLED, '        fx.to_amount = round4(fx.to_amount);\n', '')], XLED_TEST),
        case('XL25 bots with more than 100% between them', [(XLED, '        if others + pct > Decimal::ONE_HUNDRED {', '        if others + pct > Decimal::ONE_HUNDRED * Decimal::TWO {')], XLED_TEST),
        case("XL26 a bot's positions not committed", [(XLED, '            .filter(|p| p.bot == Some(bot))\n', '            .filter(|p| p.bot == Some(bot) && false)\n')], XLED_TEST),
        case("XL27 a bot's working entries not committed", [(XLED, '            .filter(|r| r.bot == Some(bot))\n', '            .filter(|r| r.bot == Some(bot) && false)\n')], XLED_TEST),
        case('XL28 reserved USD spent again', [(XLED, '        let mut usd = self.usd - self.reserved_usd();', '        let mut usd = self.usd;')], XLED_TEST),
        case("XL29 the conversion's fee left out of what CAD can buy", [(XLED, '            usd += self.cad / (quote.ask * (Decimal::ONE + fee_rate));', '            usd += self.cad / quote.ask;')], XLED_TEST),
        case('XL30 a bot spends more than the account has', [(XLED, '            .max(Decimal::ZERO)\n            .min(account)', '            .max(Decimal::ZERO)')], XLED_TEST),
        case('XL31 a bot without an allocation spends freely', [(XLED, '        let pct = self.allocations.get(&bot).copied().unwrap_or(Decimal::ZERO);', '        let pct = self.allocations.get(&bot).copied().unwrap_or(Decimal::ONE_HUNDRED);')], XLED_TEST),
        case('XL32 a reservation over budget', [(XLED, '        let available = self.available_usd(r.bot, budget, None);\n        let need = r.usd();\n        if need > available {', '        let available = self.available_usd(r.bot, budget, None);\n        let need = r.usd();\n        if need > available * Decimal::TWO {')], XLED_TEST),
        case('XL33 a released reservation stays', [(XLED, '        self.reservations.remove(&intent)\n    }', '        self.reservations.get(&intent).cloned()\n    }')], XLED_TEST),
        case('XL34 check ignores the CAD', [(XLED, '        if r.cad != self.cad {', '        if false {')], XLED_TEST),
        case('XL35 check ignores the USD', [(XLED, '        if r.usd != self.usd {', '        if false {')], XLED_TEST),
        case('XL36 check ignores positions', [(XLED, '        if held != r.positions {', '        if false {')], XLED_TEST),
        case('XL37 check ignores the journal', [(XLED, '        if closed != r.closed_net_usd {', '        if false {')], XLED_TEST),
        case('XL38 check ignores the numbering', [(XLED, '            if e.seq != i as u64 + 1 {', '            if false {')], XLED_TEST),
        case('XL39 check ignores the rules', [(XLED, '            if !e.kind.sign_allows(e.amount)\n                || !e.kind.link_allows(&e.link)\n                || !e.kind.env_allows(E::ENV)\n            {', '            if false {')], XLED_TEST),
        case('XL40 the recomputation leaves out commissions', [(XLED, '                .filter(|e| e.link == Link::Execution(f.exec_id.clone()))', '                .filter(|e| e.link == Link::Execution(f.exec_id.clone()) && e.kind != EntryKind::Commission)')], XLED_TEST),
        case('XL41 the net without fees', [(XLED, '    let net = gross - t.fees_usd;', '    let net = gross;')], XLED_TEST),
        case('XL42 trading P&L in USD', [(XLED, '        trading_pnl_cad: round4(net * fill.usd_cad),', '        trading_pnl_cad: round4(net),')], XLED_TEST),
        case('XL43 nothing held overnight', [(XLED, '        held_overnight: fill.session > t.opened_session,', '        held_overnight: false,')], XLED_TEST),
        case('XL44 the worst move from the high', [(XLED, '        mae_pct: pct(t.low).min(Decimal::ZERO),', '        mae_pct: pct(t.high).min(Decimal::ZERO),')], XLED_TEST),
        case('XL45 the holding time not kept', [(XLED, '        holding_minutes: (fill.at - t.opened_at).num_minutes(),', '        holding_minutes: 0,')], XLED_TEST),
        case('XL46 a withdrawal takes reserved USD', [(XLED, '            Currency::Usd => self.usd - self.reserved_usd(),', '            Currency::Usd => self.usd,')], XLED_TEST),
        case('XL47 a reset with positions open', [(XLED, '        if !self.positions.is_empty() || !self.reservations.is_empty() {', '        if !self.reservations.is_empty() {')], XLED_TEST),
        case('XL48 a reset with entries working', [(XLED, '        if !self.positions.is_empty() || !self.reservations.is_empty() {', '        if !self.positions.is_empty() {')], XLED_TEST),
        case('XL49 a reset that leaves USD', [(XLED, '        for currency in [Currency::Cad, Currency::Usd] {\n            let held = self.cash(currency);', '        for currency in [Currency::Cad] {\n            let held = self.cash(currency);')], XLED_TEST),
        case('XL50 a reset to nothing', [(XLED, '        if round4(starting_cad) <= Decimal::ZERO {', '        if round4(starting_cad) < Decimal::ZERO {')], XLED_TEST),
        case('XL51 a conversion when USD is already free', [(XLED, '        if need <= free {\n            self.reserve(intent, r, budget)?;', '        if need <= free && false {\n            self.reserve(intent, r, budget)?;')], XLED_TEST),
        case('XL52 a conversion on a stale quote', [(XLED, '        if now - quote.at > MAX_FX_QUOTE_AGE {', '        if now - quote.at > MAX_FX_QUOTE_AGE * 10 {')], XLED_TEST),
        case('XL53 a conversion with no ask', [(XLED, '        if quote.ask <= Decimal::ZERO {\n            return Err(LedgerError::StaleRate(', '        if quote.ask < Decimal::ZERO {\n            return Err(LedgerError::StaleRate(')], XLED_TEST),
        case("XL54 a conversion past the bot's budget", [(XLED, '        let available = self.available_usd(r.bot, budget, Some((quote, fee_rate)));\n        if need > available {', '        let available = self.available_usd(r.bot, budget, Some((quote, fee_rate)));\n        if need > available * Decimal::TWO {')], XLED_TEST),
        case('XL55 the conversion buys all of it, not what is short', [(XLED, '        let usd = up_to_cent(need - free);', '        let usd = up_to_cent(need);')], XLED_TEST),
        case('XL56 the conversion rounds down', [(XLED, '        let usd = up_to_cent(need - free);', '        let usd = (need - free).round_dp_with_strategy(2, RoundingStrategy::ToNegativeInfinity);')], XLED_TEST),
        case("XL57 the conversion's rate from the wrong side", [(XLED, '            rate: (usd / buy.cad).round_dp(8),', '            rate: (buy.cad / usd).round_dp(8),')], XLED_TEST),
        case('XL58 the conversion not tied to its order', [(XLED, '            reason: FxReason::AutoForOrder,\n            intent: Some(intent),', '            reason: FxReason::AutoForOrder,\n            intent: None,')], XLED_TEST),
        case('XL59 a converted entry not reserved', [(XLED, '        })?;\n        self.reservations.insert(intent, r);\n        Ok(Some(id))', '        })?;\n        let _ = r;\n        Ok(Some(id))')], XLED_TEST),
        case("XL60 a fill's value rounded to the cent", [(XLED, '        let value = round4(self.qty * self.price);', '        let value = (self.qty * self.price).round_dp(2);')], XLED_TEST),
        case("XL61 pretend money in every environment", [(XLED, "impl Ledger<Virtual> {", "impl<E: EnvKind> Ledger<E> {")], EXEC_UI, COMPILED),
        case("XL62 broker syncs in Virtual", [(XLED, "impl<E: BrokerEnv> Ledger<E> {", "impl<E: EnvKind> Ledger<E> {")], EXEC_UI, COMPILED),
    ],
    # The adapter port's forwarding through an Arc, which the engine uses to share one adapter; the execution
    # crate's tests exercise it.
    "ports": [
        case("P1 an Arc'd adapter forwards no cancels", [(PORTS, "        (**self).cancel(intent)", "        let _ = intent;\n        std::future::ready(Ok(()))")], EXEC_TEST),
        case("P2 an Arc'd adapter reports no orders", [(PORTS, "        (**self).orders()", "        std::future::ready(Ok(Vec::new()))")], EXEC_TEST),
        case("P3 an Arc'd adapter reports no executions", [(PORTS, "        (**self).executions()", "        std::future::ready(Ok(Vec::new()))")], EXEC_TEST),
        case("P4 an Arc'd adapter accepts without sending", [(PORTS, "        (**self).submit(intent)", "        std::future::ready(Ok(SubmitAck {\n            env: E::ENV,\n            intent: intent.id,\n        }))")], EXEC_TEST),
    ],
    # The AI contract (B28): the validator, catalogue, schemas, ordered JSON, request, cost and spend cap.
    "ai": [
        case('AI1 an unknown stock accepted', [(AV, '        if !universe.contains(&symbol) {', '        if false && !universe.contains(&symbol) {')], AI_TEST),
        case('AI2 a stock assigned twice', [(AV, '        if !seen.insert(symbol.clone()) {\n            c.add(\n                &at,\n                "A02_DUPLICATE_SYMBOL",', '        if !seen.insert(symbol.clone()) && false {\n            c.add(\n                &at,\n                "A02_DUPLICATE_SYMBOL",')], AI_TEST),
        case('AI3 an unknown strategy taken as the first', [(AV, '        } else if let Some(spec) = cx.catalogue.find(&code) {', '        } else if let Some(spec) = cx.catalogue.find(&code).or(cx.catalogue.specs().first()) {')], AI_TEST),
        case('AI4 NO_TRADE with parameters', [(AV, '        let strategy = if code == NO_TRADE {\n            if !a.params.is_empty() {', '        let strategy = if code == NO_TRADE {\n            if false {')], AI_TEST),
        case('AI5 a parameter from another strategy', [(AV, '                let Some(p) = spec.param(&name) else {', '                let Some(p) = spec.param(&name).or_else(|| cx.catalogue.specs().iter().find_map(|s| s.param(&name))) else {')], AI_TEST),
        case('AI6 a parameter given twice', [(AV, '                if !given.insert(p.name()) {', '                if !given.insert(p.name()) && false {')], AI_TEST),
        case('AI7 whole numbers not exact', [(AV, '            if !raw.fract().is_zero() {', '            if false {')], AI_TEST),
        case('AI8 decimals not rounded', [(AV, '            raw.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)', '            raw')], AI_TEST),
        case('AI9 decimals rounded half to even', [(AV, '            raw.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)', '            raw.round_dp_with_strategy(2, RoundingStrategy::MidpointNearestEven)')], AI_TEST),
        case('AI10 0 taken as off everywhere', [(AV, '        if r.zero_means_off && value.is_zero() {', '        if value.is_zero() {')], AI_TEST),
        case('AI11 the range one step too wide', [(AV, '        if value < r.min || value > r.max {', '        if value < r.min || value > r.max + r.step {')], AI_TEST),
        case('AI12 no step check', [(AV, '        if r.step > Decimal::ZERO && !((value - r.min) % r.step).is_zero() {', '        if false {')], AI_TEST),
        case('AI13 the grid from 0, not the minimum', [(AV, '!((value - r.min) % r.step).is_zero()', '!(value % r.step).is_zero()')], AI_TEST),
        case('AI14 a confidence above 1', [(AV, '            Some(c) if c >= Decimal::ZERO && c <= Decimal::ONE => c', '            Some(c) if c >= Decimal::ZERO => c')], AI_TEST),
        case('AI15 an empty explanation', [(AV, '        if e.is_empty() {', '        if false {')], AI_TEST),
        case('AI16 the morning answer need not cover every stock', [(AV, '    if cx.purpose == Purpose::Morning {', '    if false {')], AI_TEST),
        case('AI17 a position not held', [(AV, '        if !held.contains(&symbol) {', '        if false {')], AI_TEST),
        case('AI18 an unknown action taken as a hold', [(AV, '            "HOLD" => false,', '            _ => false,')], AI_TEST),
        case('AI19 the hold-or-exit answer need not cover every position', [(AV, '    if matches!(cx.purpose, Purpose::Morning | Purpose::HoldExit) {', '    if matches!(cx.purpose, Purpose::Morning) {')], AI_TEST),
        case('AI20 hold ranks counting the exits', [(AV, '            next_rank += 1;\n            Some(next_rank - 1)', '            next_rank += 1;\n            Some(i + 1)')], AI_TEST),
        case("AI21 a list that wasn't asked for", [(AV, '    if raw.assignments.is_some() != cx.expects_assignments() {', '    if raw.assignments.is_none() && cx.expects_assignments() {')], AI_TEST),
        case('AI22 a null list taken as no list', [(AV, '    #[serde(default, deserialize_with = "present")]\n    assignments:', '    #[serde(default)]\n    assignments:')], AI_TEST),
        case('AI23 a string taken as a number', [(AV, "    t.starts_with(|c: char| c == '-' || c.is_ascii_digit())", '    t.starts_with(|_: char| true)')], AI_TEST),
        case('AI24 numbers read as binary floats', [(AV, "    if text.contains(['e', 'E']) {\n        Decimal::from_scientific(text).ok()\n    } else {\n        Decimal::from_str(text).ok()\n    }", '    let _ = Decimal::from_str;\n    rust_decimal::prelude::FromPrimitive::from_f64(text.parse::<f64>().ok()?)')], AI_TEST),
        case('AI25 the summary not clipped', [(AV, '            summary: clip(&raw.summary, MAX_SUMMARY_CHARS),\n            assignments,', '            summary: raw.summary.clone(),\n            assignments,')], AI_TEST),
        case('AI26 explanations clipped at 1,000', [(AV, 'pub const MAX_EXPLANATION_CHARS: usize = 400;', 'pub const MAX_EXPLANATION_CHARS: usize = 1000;')], AI_TEST),
        case('AI27 a review topic not on the list', [(AV, '        match REVIEW_TOPICS.iter().find(|t| **t == topic) {', '        match REVIEW_TOPICS.iter().find(|t| **t == topic).or(Some(&"OTHER")) {')], AI_TEST),
        case('AI28 a review of an unknown strategy', [(AV, '        match cat.find(&code) {', '        match cat.find(&code).or(cat.specs().first()) {')], AI_TEST),
        case('AF1 the range one step too wide, fuzz test only', [(AV, '        if value < r.min || value > r.max {', '        if value < r.min || value > r.max + r.step {')], AI_FUZZ),
        case('AF2 no step check, fuzz test only', [(AV, '        if r.step > Decimal::ZERO && !((value - r.min) % r.step).is_zero() {', '        if false {')], AI_FUZZ),
        case('AF3 no morning coverage, fuzz test only', [(AV, '    if cx.purpose == Purpose::Morning {', '    if false {')], AI_FUZZ),
        case('AF4 an unknown strategy taken as the first, fuzz test only', [(AV, '        } else if let Some(spec) = cx.catalogue.find(&code) {', '        } else if let Some(spec) = cx.catalogue.find(&code).or(cx.catalogue.specs().first()) {')], AI_FUZZ),
        case('AI30 every parameter rounded as a decimal', [(ACAT, '                let whole = [r.step, r.min, r.max].iter().all(|x| x.fract().is_zero());', '                let whole = false;')], AI_TEST),
        case('AI31 a parameter without a meaning', [(ACAT, '                let Some(meaning) = meaning else {', '                let Some(meaning) = meaning.or(Some("")) else {')], AI_UNIT),
        case('AI32 codes without their version', [(ACAT, '            let model_code = format!("{}_V{}", info.code, info.version);', '            let model_code = info.code.to_string();')], AI_TEST),
        case('AI33 NO_TRADE left out of the schema', [(ACAT, '        codes.push(NO_TRADE);', '')], AI_TEST),
        case('AI34 parameter names repeated in the schema', [(ACAT, '        names.dedup();', '')], AI_UNIT),
        case('AI35 a step finer than a cent', [(ACAT, '                if r.step < cent || !(r.step % cent).is_zero() {', '                if false {')], AI_UNIT),
        case('AI40 objects that allow other keys', [(ASCH, '        ("additionalProperties", Json::from(false)),', '        ("additionalProperties", Json::from(true)),')], AI_TEST),
        case('AI41 hold-or-exit with assignments', [(ASCH, '    if !hold_exit && !assignable.is_empty() {', '    if !assignable.is_empty() {')], AI_TEST),
        case('AI42 stock lists not normalised', [(ASCH, '    let assignable = normalise_symbols(assignable);', '    let assignable = assignable.to_vec();')], AI_TEST),
        case('AI45 the linter misses unsupported keywords', [(ASCH, '        if UNSUPPORTED.contains(&key.as_str()) {', '        if false {')], AI_UNIT),
        case('AI46 the linter misses reasoning', [(ASCH, '                if REASONING_WORDS.iter().any(|w| lower.contains(w)) {', '                if false {')], AI_UNIT),
        case('AI47 the linter misses optional properties', [(ASCH, '                if !required.contains(&name.as_str()) {', '                if false {')], AI_UNIT),
        case('AI43 objects written in reverse', [(AJSON, '                let mut map = s.serialize_map(Some(pairs.len()))?;\n                for (k, v) in pairs {', '                let mut map = s.serialize_map(Some(pairs.len()))?;\n                for (k, v) in pairs.iter().rev() {')], AI_UNIT),
        case('AI44 a key set twice appears twice', [(AJSON, '            match pairs.iter_mut().find(|(k, _)| k == key) {', '            match None::<&mut (String, Json)> {')], AI_UNIT),
        case('AI50 a sampling parameter sent', [(AREQ, '        ("max_tokens", Json::from(s.max_tokens)),', '        ("max_tokens", Json::from(s.max_tokens)),\n        ("temperature", Json::from(0u32)),')], AI_UNIT),
        case('AI51 the fallback header without fallback', [(AREQ, '    if s.fallback {\n        h.push(', '    if true {\n        h.push(')], AI_UNIT),
        case('AI52 the hash of a re-sorted body', [(AREQ, '    Sha256::digest(body.to_text().as_bytes()).into()', '    Sha256::digest(serde_json::to_string(&body.to_value()).unwrap().as_bytes()).into()')], AI_UNIT),
        case('AI53 text from before the fallback', [(AREQ, '        .map_or(0, |i| i + 1);', '        .map_or(0, |_| 0);')], AI_UNIT),
        case('AI54 a cut-off answer read as whole', [(AREQ, '        "max_tokens" => return Reply::Truncated,', '        "max_tokens" => {}')], AI_UNIT),
        case('AI60 fallback attempts not charged', [(ACOST, '        Some(its) if !its.is_empty() => its', '        Some(its) if false && !its.is_empty() => its')], AI_UNIT),
        case('AI61 an unknown model charged at the lowest prices', [(ACOST, '            .max()', '            .min()')], AI_UNIT),
        case('AI62 any suffix taken as a date', [(ACOST, '            .map(|date| date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()))', '            .map(|_| true)')], AI_UNIT),
        case('AI63 the worst case at the input price', [(ACOST, 'per_million(input_tokens, p.input.max(write))', 'per_million(input_tokens, p.input)')], AI_TEST),
        case('AI64 every cache write at the 1-hour price', [(ACOST, '            per_million(c.ephemeral_5m_input_tokens, p.write_5m)', '            per_million(c.ephemeral_5m_input_tokens, p.write_1h)')], AI_UNIT),
        case('AI65 cache reads at the input price', [(ACOST, 'per_million(read, p.read)', 'per_million(read, p.input)')], AI_UNIT),
        case('AI70 calls running not counted', [(ABUD, '                .filter(|(m, _)| *m == self.month)', '                .filter(|_| false)')], AI_BUDGET),
        case('AI71 a call that fits exactly refused', [(ABUD, '        if committed + worst > cap {', '        if committed + worst >= cap {')], AI_BUDGET),
        case("AI72 the cap without the call's worst case", [(ABUD, '        if committed + worst > cap {', '        if committed > cap {')], AI_BUDGET),
        case('AI73 the month in UTC', [(ABUD, '    let et = at.with_timezone(&New_York);', '    let et = at;')], AI_BUDGET),
        case('AI74 the spend kept into the new month', [(ABUD, '            self.spent = Decimal::ZERO;\n', '')], AI_BUDGET),
        case("AI75 last month's call counted this month", [(ABUD, '        if permit.month != self.month {\n            return Vec::new();\n        }\n', '')], AI_BUDGET),
        case('AI76 alerts raised again after a restart', [(ABUD, '        c.alerted = c.passed();', '        c.alerted = 0;')], AI_BUDGET),
        case("AI77 the first alert at the second's level", [(ABUD, 'self.spent >= self.policy.at_pct(self.policy.alerts[self.alerted])', 'self.spent >= self.policy.at_pct(self.policy.alerts[1])')], AI_BUDGET),
        case('AI78 the least at stake keeps its calls', [(ABUD, '            .max_by_key(|e| stake(*e))', '            .min_by_key(|e| stake(*e))')], AI_BUDGET),
        case("AI79 Virtual's hold-or-exit call given way", [(ABUD, '        let essential = matches!(call.purpose, Purpose::Morning | Purpose::HoldExit);', '        let essential = matches!(call.purpose, Purpose::Morning);')], AI_BUDGET),
        case('AI80 Virtual gives way from the first alert', [(ABUD, 'committed >= self.policy.at_pct(self.policy.alerts[1])', 'committed >= self.policy.at_pct(self.policy.alerts[0])')], AI_BUDGET),
        case('AI82 a timeout booked at nothing', [(ABUD, '        self.book(permit, worst, now)', '        let _ = worst;\n        self.book(permit, Decimal::ZERO, now)')], AI_BUDGET),
        case('AI83 a negative cost given back', [(ABUD, '        self.spent += cost_usd.max(Decimal::ZERO);', '        self.spent += cost_usd;')], AI_BUDGET),
        case('AI84 a cap above USD 1,000', [(ABUD, '            || cap_usd > Decimal::from(1000)\n', '')], AI_BUDGET),
        case('AI85 a cap with fractions of a cent', [(ABUD, '            || cap_usd.round_dp(2) != cap_usd\n', '')], AI_BUDGET),
        case('AI86 a raised cap leaves the alerts spent', [(ABUD, '        self.alerted = self.passed();', '')], AI_BUDGET),
        case('AI87 every skip alerts', [(ABUD, '            let first = !self.cap_alerted;', '            let first = true;')], AI_BUDGET),
        case('AI88 a negative worst case lowers the commitment', [(ABUD, '        let worst = call.worst_usd.max(Decimal::ZERO);', '        let worst = call.worst_usd;')], AI_BUDGET),
        # The Messages API client (B53), against a stand-in server.
        case('AC1 the key sent as a bearer token', [(ACL, '            .header("x-api-key", self.key.expose());', '            .header("authorization", self.key.expose());')], AI_CLIENT),
        case('AC2 a 429 not retried', [(ACL, '                            None => matches!(status, 408 | 409 | 429) || status >= 500,\n                        } && !spend_limit;', '                            None => matches!(status, 408 | 409) || status >= 500,\n                        } && !spend_limit;')], AI_CLIENT),
        case("AC3 x-should-retry: false ignored", [(ACL, '            Some("false") => Some(false),', '            Some("false") => None,')], AI_CLIENT),
        case('AC4 the monthly spend limit retried', [(ACL, '                        } && !spend_limit;', '                        };')], AI_CLIENT),
        case('AC5 a request lost after sending is sent again', [(ACL, '                    ex.ended = Ended::Timeout(m);\n                    None', '                    ex.ended = Ended::Timeout(m);\n                    Some(self.retry.backoff(tries))')], AI_CLIENT),
        case('AC6 retry-after ignored', [(ACL, '                            (true, Some(after)) => Some(after),', '                            (true, Some(_)) => Some(self.retry.backoff(tries)),')], AI_CLIENT),
        case('AC7 a retry-after over a minute followed', [(ACL, '                            (true, Some(after)) if after > self.retry.max_retry_after => None,', '                            (true, Some(after)) if false && after > self.retry.max_retry_after => None,')], AI_CLIENT),
        case('AC8 a refusal or a cut-off answer billed nothing', [(ACL, '            (None, Ended::Http { .. }) => Billing::Nothing,', '            (None, _) => Billing::Nothing,')], AI_CLIENT),
        case('AC9 the request id read from the wrong header', [(ACL, 'let request_id = header("request-id")', 'let request_id = header("x-request-id")')], AI_CLIENT),
        case('AC10 an answer of any size kept', [(ACL, '                    if body.len() + chunk.len() > MAX_BYTES {', '                    if false && body.len() + chunk.len() > MAX_BYTES {')], AI_CLIENT),
        case('AC11 the fallback beta sent without fallbacks', [(AREQ, '    if s.fallback {\n        h.push(("anthropic-beta", FALLBACK_BETA));', '    if true {\n        h.push(("anthropic-beta", FALLBACK_BETA));')], AI_CLIENT),
        case('AC12 count_tokens sent max_tokens', [(AREQ, '    b.remove("max_tokens");\n', '')], AI_CLIENT),
        case('AC13 the correction before the facts', [(AREQ, '            Json::object([("type", Json::from("text")), ("text", Json::from(user))]),\n            Json::object([("type", Json::from("text")), ("text", Json::from(fix))]),', '            Json::object([("type", Json::from("text")), ("text", Json::from(fix))]),\n            Json::object([("type", Json::from("text")), ("text", Json::from(user))]),')], AI_CLIENT),
        case('AC14 a timeout recorded as an HTTP error', [(ACL, '            Ended::Timeout(_) => "TIMEOUT",', '            Ended::Timeout(_) => "HTTP_ERROR",')], AI_CLIENT),
        case('AC15 a key with a space or newline accepted', [(ACL, '.any(|b| !(0x21..=0x7e).contains(&b))', '.any(|b| !(0x00..=0x7e).contains(&b))')], AI_CLIENT),
        case("AC16 the budget month from midnight UTC", [(ABUD, '        New_York\n            .with_ymd_and_hms(y, m, 1, 0, 0, 0)', '        Utc\n            .with_ymd_and_hms(y, m, 1, 0, 0, 0)')], AI_BUDGET),
    ],
    "calendar": [
        # The file against NYSE's list.
        case("C1 Thanksgiving 2026 left out", [(CDATA, '    { date = "2026-11-26", name = "Thanksgiving Day" },\n', "")], CAL_TEST),
        case("C2 an early close NYSE doesn't have", [(CDATA, '    { date = "2026-12-24", close = "13:00", name = "Christmas Eve" },\n', '    { date = "2026-12-24", close = "13:00", name = "Christmas Eve" },\n    { date = "2027-07-02", close = "13:00", name = "Made up" },\n')], CAL_TEST),
        case("C3 Good Friday 2027 a day early", [(CDATA, '"2027-03-26", name = "Good Friday"', '"2027-03-25", name = "Good Friday"')], CAL_TEST),
        case("C4 the options' 1:15 close used for stocks", [(CDATA, '{ date = "2026-11-27", close = "13:00"', '{ date = "2026-11-27", close = "13:15"')], CAL_TEST),
        case("C5 Eastern time without daylight saving", [(CDATA, 'time_zone = "America/New_York"', 'time_zone = "EST"')], CAL_TEST),
        # Days and times.
        case("C6 Saturdays get a session", [(CLIB, "if matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {", "if matches!(date.weekday(), Weekday::Sun) {")], CAL_TEST),
        case("C7 the exchange date taken in UTC", [(CLIB, "at.with_timezone(&self.tz).date_naive()", "at.date_naive()")], CAL_TEST),
        case("C8 a time in a clock change resolved quietly", [(CLIB, "        .single()\n", "        .earliest()\n")], CAL_TEST, "23:30:00 is not a single time"),
        case("C9 the next session can be the same day", [(CLIB, "    pub fn next_session(&self, date: NaiveDate) -> Result<&Session, CalendarError> {\n        let mut d = date;\n", "    pub fn next_session(&self, date: NaiveDate) -> Result<&Session, CalendarError> {\n        let mut d = date - Days::new(1);\n")], CAL_TEST),
        case("C10 weekends written to the table", [(CLIB, "Day::Weekend(_) => return None,", "Day::Weekend(_) => (SessionType::Holiday, None, None),")], CAL_TEST),
        case("C11 an early close stored as regular", [(CLIB, "if self.early_close.is_some() {", "if self.early_close.is_some() && self.date.day() == 0 {")], CAL_TEST),
        case("C12 entries allowed at the cutoff", [(CSCH, "self.open <= at && at < self.entry_cutoff", "self.open <= at && at <= self.entry_cutoff")], CAL_TEST),
        case("C13 entries allowed before the open", [(CSCH, "self.open <= at && at < self.entry_cutoff", "self.morning_evaluation <= at && at < self.entry_cutoff")], CAL_TEST),
        case("C14 the cutoff fixed at 15:45", [(CSCH, "entry_cutoff: s.close - min(self.entry_cutoff_minutes),", "entry_cutoff: s.open + min(375),")], CAL_TEST),
        case("C15 the hold-or-exit call fixed at 15:30", [(CSCH, "let hold_or_exit = s.close - min(self.hold_or_exit_minutes);", "let hold_or_exit = s.open + min(360);")], CAL_TEST),
        case("C16 the hold-or-exit call uses the cutoff's minutes", [(CSCH, "let hold_or_exit = s.close - min(self.hold_or_exit_minutes);", "let hold_or_exit = s.close - min(self.entry_cutoff_minutes);")], CAL_TEST),
        case("C17 the after-close work at the close", [(CSCH, "after_close: s.close + min(5),", "after_close: s.close,")], CAL_TEST),
        case("C18 the hourly checks start at the open", [(CSCH, "let mut t = s.open + min(30);", "let mut t = s.open;")], CAL_TEST),
        case("C19 a zero-minute schedule accepted", [(CSCH, "if !(1..=MAX_BEFORE_CLOSE_MINUTES).contains(&m) {", "if !(0..=MAX_BEFORE_CLOSE_MINUTES).contains(&m) {")], CAL_TEST),
        case("C20 a schedule past 2 hours accepted", [(CSCH, "const MAX_BEFORE_CLOSE_MINUTES: u32 = 120;", "const MAX_BEFORE_CLOSE_MINUTES: u32 = 180;")], CAL_TEST),
        # The file's checks.
        case("C21 a lower-case calendar code accepted", [(CFILE, "b.is_ascii_uppercase() || b.is_ascii_digit()", "b.is_ascii_alphanumeric()")], CAL_TEST),
        case("C22 a 17-character version accepted", [(CFILE, "(1..=16).contains(&raw.version.len())", "(1..=17).contains(&raw.version.len())")], CAL_TEST),
        case("C23 a loosely written date accepted", [(CFILE, '        .filter(|d| d.format("%Y-%m-%d").to_string() == text)\n', "")], CAL_TEST),
        case("C24 a loosely written time accepted", [(CFILE, '        .filter(|t| t.format("%H:%M").to_string() == text)\n', "")], CAL_TEST),
        case("C25 a regular session of exactly 3 hours refused", [(CFILE, "if close - open < MIN_SESSION {", "if close - open <= MIN_SESSION {")], CAL_TEST),
        case("C26 a short early close accepted", [(CFILE, "if t - open < MIN_SESSION {", "if t - open < TimeDelta::hours(1) {")], CAL_TEST),
        case("C27 an early close at the regular close accepted", [(CFILE, "if t >= close {", "if t > close {")], CAL_TEST),
        case("C28 a holiday on a Saturday accepted", [(CFILE, "if matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {", "if matches!(d.weekday(), Weekday::Sun) {")], CAL_TEST),
        case("C29 a date after the range accepted", [(CFILE, "if d < first || d > last {", "if d < first {")], CAL_TEST),
        case("C30 a holiday listed twice accepted", [(CFILE, "if holidays.insert(d, name).is_some() {", "if holidays.insert(d, name).is_some() && d.year() < 0 {")], CAL_TEST),
        case("C31 a holiday that is also an early close accepted", [(CFILE, "if holidays.contains_key(&d) {", "if holidays.contains_key(&d) && d < first {")], CAL_TEST),
        # Earnings dates (B52; Doc 8, 8.11): a date you entered wins, and which releases come before the next open.
        case("CE1 a fetched date near yours kept", [(CAL_EARN, "                    .any(|m| (r.date - *m).num_days().abs() <= MANUAL_COVERS_DAYS)", "                    .any(|m| r.date == *m)")], CAL_TEST),
        case("CE2 a release after today's close not before the next open", [(CAL_EARN, "                matches!(r.timing, Timing::AfterClose | Timing::Unknown)", "                matches!(r.timing, Timing::Unknown)")], CAL_TEST),
        case("CE3 unknown timing on the next session not before its open", [(CAL_EARN, "                matches!(r.timing, Timing::BeforeOpen | Timing::Unknown)", "                matches!(r.timing, Timing::BeforeOpen)")], CAL_TEST),
    ],
    "risk": [
        # Entry rules, each on the side of its boundary that should fail.
        case("Q1 an order for another environment", [(RL, "    if e.env != a.env {\n", "    if e.env != a.env && e.qty < Decimal::ZERO {\n")], RISK_TEST),
        case("Q2 a fractional quantity", [(RL, "    if e.qty < Decimal::ONE || !e.qty.fract().is_zero() {", "    if e.qty < Decimal::ONE {")], RISK_TEST),
        case("Q3 a stop at the entry price", [(RL, "e.stop_usd >= e.limit_usd", "e.stop_usd > e.limit_usd")], RISK_TEST),
        case("Q4 no exchange rate passes", [(RL, '        return Err("no exchange rate or equity".into());', "        return Ok(V::Pass);")], RISK_TEST),
        case("Q5 low disk space ignored", [(RL, '        (h.disk_ok, "disk space"),\n', "")], RISK_TEST),
        case("Q6 Live entries without arming", [(RL, "if c.account.env == Env::Live && !c.account.live_armed {", "if c.account.env == Env::Live && !c.account.live_armed && c.account.halted {")], RISK_TEST),
        case("Q7 a halt ignored outside Live", [(RL, "    if c.account.halted {\n", "    if c.account.halted && c.account.env == Env::Live {\n")], RISK_TEST),
        case("Q8 a paused bot enters", [(RL, "if c.account.bot_status != BotStatus::Running {", "if c.account.bot_status == BotStatus::Stopped {")], RISK_TEST),
        case("Q9 the drawdown limit refused at the limit", [(RL, "if mul(a.trading_equity_cad, H)? < mul(", "if mul(a.trading_equity_cad, H)? <= mul(")], RISK_TEST),
        case("Q10 the drawdown latch ignored", [(RL, "    if a.drawdown_latched {\n", "    if a.drawdown_latched && a.halted {\n")], RISK_TEST),
        case("Q11 the daily loss leaves out this trade's risk", [(RL, "    let worst = sub(a.day_trading_pnl_cad, planned_loss)?;", "    let worst = a.day_trading_pnl_cad;\n    let _ = planned_loss;")], RISK_TEST),
        case("Q12 the daily loss refused at the limit", [(RL, "    )? < Decimal::ZERO\n", "    )? <= Decimal::ZERO\n")], RISK_TEST),
        case("Q13 an entry at the cutoff", [(RL, "    if c.now >= cutoff {", "    if c.now > cutoff {")], RISK_TEST),
        case("Q14 an entry a minute before the open", [(RL, "    if c.now < s.open {", "    if c.now < s.open - TimeDelta::minutes(1) {")], RISK_TEST),
        case("Q15 an intraday entry after the hold-or-exit call", [(RL, "    if c.entry.horizon == Horizon::Intraday {", "    if c.entry.horizon == Horizon::Intraday && l.max_holding_days > 99 {")], RISK_TEST),
        case("Q16 the hold-or-exit minute itself counted as before", [(RL, "    if c.now < s.hold_decision_at {", "    if c.now <= s.hold_decision_at {")], RISK_TEST),
        case("Q17 earnings ignored for a late entry", [(RL, "if c.stock.earnings_before_next_open == Some(true) && !l.hold_through_earnings {", "if c.stock.earnings_before_next_open == Some(true) && !l.hold_through_earnings && l.allow_weekend_holds && !l.allow_weekend_holds {")], RISK_TEST),
        case("Q18 overnight exposure refused at the limit", [(RL, "        > mul(l.max_overnight_exposure_pct, a.equity_cad)?", "        >= mul(l.max_overnight_exposure_pct, a.equity_cad)?")], RISK_TEST),
        case("Q19 an unapproved stock", [(RL, "    if !s.approved_today {", "    if !s.approved_today && s.blocked {")], RISK_TEST),
        case("Q20 adding to a position", [(RL, "    if s.has_position {", "    if s.has_position && s.entered_today {")], RISK_TEST),
        case("Q21 working entries not counted as positions", [(RL, "u64::from(a.open_positions) + u64::from(a.working_entries) + 1", "u64::from(a.open_positions) + 1")], RISK_TEST),
        case("Q22 trades per day one too many", [(RL, "let after = u64::from(c.account.entries_today) + 1;", "let after = u64::from(c.account.entries_today);")], RISK_TEST),
        case("Q23 order rate one too many", [(RL, "let after = u64::from(c.account.actions_last_60s) + 1;", "let after = u64::from(c.account.actions_last_60s);")], RISK_TEST),
        case("Q24 a stale quote", [(RL, "    if age > c.settings.max_quote_age {", "    if age > c.settings.max_quote_age * 2 {")], RISK_TEST),
        case("Q25 a quote from the future", [(RL, "    if age < -c.settings.max_quote_age {", "    if age < -c.settings.max_quote_age * 100 {")], RISK_TEST),
        case("Q26 a crossed quote", [(RL, "    if q.bid <= Decimal::ZERO || q.ask < q.bid {", "    if q.bid <= Decimal::ZERO {")], RISK_TEST),
        case("Q27 the minimum price refused at the minimum", [(RL, "    if c.entry.limit_usd < c.limits.min_price_usd {", "    if c.entry.limit_usd <= c.limits.min_price_usd {")], RISK_TEST),
        case("Q28 the spread measured against the sum, not the mid", [(RL, "Decimal::new(20_000, 0)", "Decimal::new(10_000, 0)")], RISK_TEST),
        case("Q29 the trade's risk in USD compared with CAD equity", [(RL, "    let risk_cad = mul3(e.qty, sub(e.limit_usd, e.stop_usd)?, a.usd_cad)?;", "    let risk_cad = mul3(e.qty, sub(e.limit_usd, e.stop_usd)?, Decimal::ONE)?;")], RISK_TEST),
        case("Q30 the position size refused at the limit", [(RL, "    if mul(v, H)? > mul(c.limits.max_position_pct, c.account.equity_cad)? {", "    if mul(v, H)? >= mul(c.limits.max_position_pct, c.account.equity_cad)? {")], RISK_TEST),
        case("Q31 a dollar over the order cap", [(RL, "    if v > c.limits.max_order_value_cad {", "    if v > c.limits.max_order_value_cad + Decimal::ONE {")], RISK_TEST),
        case("Q32 the strategy's existing exposure ignored", [(RL, "    let after = add(c.account.strategy_exposure_cad, value_cad(c)?)?;", "    let after = value_cad(c)?;")], RISK_TEST),
        case("Q33 cash without the commission", [(RL, "    let need = add(\n        mul(c.entry.qty, c.entry.limit_usd)?,\n        c.entry.entry_commission_usd,\n    )?;", "    let need = mul(c.entry.qty, c.entry.limit_usd)?;")], RISK_TEST),
        case("Q34 the volume share refused at the limit", [(RL, "    if mul(c.entry.qty, H)? > mul(c.limits.max_participation_pct, c.stock.median_1m_volume)? {", "    if mul(c.entry.qty, H)? >= mul(c.limits.max_participation_pct, c.stock.median_1m_volume)? {")], RISK_TEST),
        # The runner.
        case("Q35 the last failure reported, not the first", [(RL, "        if outcome != Outcome::Pass && first.is_none() {", "        if outcome != Outcome::Pass {")], RISK_TEST),
        case("Q36 a rule that errors counted as a pass", [(RL, "            Err(m) => (Outcome::Error, m),", "            Err(m) => (Outcome::Pass, m),")], RISK_TEST),
        # Exit rules.
        case("Q37 one share of oversell allowed", [(RL, "    if sells > x.position_qty {", "    if sells > x.position_qty + Decimal::ONE {")], RISK_TEST),
        case("Q38 other working sells ignored", [(RL, "    let sells = add(x.qty, x.other_working_sells)?;", "    let sells = x.qty;")], RISK_TEST),
        case("Q39 a stop moved down a dollar", [(RL, "Some((old, new)) if new < old =>", "Some((old, new)) if new < old - Decimal::ONE =>")], RISK_TEST),
        case("Q40 a halt blocks exits", [(RL, "fn x01_no_oversell(c: &ExitCtx) -> Calc<V> {\n", 'fn x01_no_oversell(c: &ExitCtx) -> Calc<V> {\n    if c.account.halted {\n        return fail("halted");\n    }\n')], RISK_TEST),
        # The hold-or-exit time.
        case("Q41 the overnight plan keeps the weakest", [(RL, "a.rank.cmp(&b.rank)", "b.rank.cmp(&a.rank)")], RISK_TEST),
        case("Q42 the overnight cap refused at the cap", [(RL, ".is_some_and(|t| t <= cap)", ".is_some_and(|t| t < cap)")], RISK_TEST),
        case("Q43 one holding day too many", [(RL, "    if day >= l.max_holding_days {", "    if day > l.max_holding_days {")], RISK_TEST),
        case("Q44 weekend holds ignored at the decision", [(RL, "    if break_next && !l.allow_weekend_holds {", "    if break_next && !l.allow_weekend_holds && day == 0 {")], RISK_TEST),
        # Limits as the database checks them.
        case("Q45 a limit refused at its maximum", [(RL, "if !lo_ok || v > hi {", "if !lo_ok || v >= hi {")], RISK_TEST),
        case("Q46 one decimal place too many accepted", [(RL, "if v.normalize().scale() > dp {", "if v.normalize().scale() > dp + 1 {")], RISK_TEST),
        # Sizing.
        case("Q47 no commission minimum", [(RS, "let by_share = (self.per_share_usd * qty).max(self.min_usd);", "let by_share = self.per_share_usd * qty;")], RISK_TEST),
        case("Q48 no commission cap", [(RS, "        (by_share.min(cap) + self.passed_on_per_share_usd * qty)", "        let _ = cap;\n        (by_share + self.passed_on_per_share_usd * qty)")], RISK_TEST),
        case("Q49 the risk budget left in CAD", [(RS, "    i.equity_cad * i.risk_per_trade_pct / Decimal::ONE_HUNDRED / i.usd_cad\n", "    i.equity_cad * i.risk_per_trade_pct / Decimal::ONE_HUNDRED\n")], RISK_TEST),
        case("Q50 the volume cap doubled", [(RS, '("share of volume", floor_shares(i.liquidity_cap_shares)),', '("share of volume", floor_shares(i.liquidity_cap_shares * Decimal::TWO)),')], RISK_TEST),
        case("Q51 cash checked without the commission", [(RS, "|q: Decimal| q * i.entry_usd + i.commission.one_side(q, i.entry_usd) <= i.available_usd;", "|q: Decimal| q * i.entry_usd <= i.available_usd;")], RISK_TEST),
        case("Q52 one share fewer than cash allows", [(RS, "        qty = lo;\n", "        qty = lo - Decimal::ONE;\n")], RISK_TEST),
        case("Q53 costs refused at their limit", [(RS, "round_trip_cost_usd * hundred > i.max_cost_share_of_reward_pct * reward_usd", "round_trip_cost_usd * hundred >= i.max_cost_share_of_reward_pct * reward_usd")], RISK_TEST),
        case("Q54 an overflow in sizing escapes", [(RS, "pub fn size(i: &SizingInput) -> Sizing {\n", "pub fn size(i: &SizingInput) -> Sizing {\n    if i.equity_cad > Decimal::ZERO {\n        return size_unguarded(i);\n    }\n")], RISK_TEST),
    ],
    "ops": [
        # The lint rules for unsafe code (Doc 14, 14.4).
        case("L1 unsafe code outside the DPAPI module", [(F, "    std::fs::rename(&tmp, path)\n}", "    unsafe {}\n    std::fs::rename(&tmp, path)\n}")],
             OPS_TEST, "usage of an `unsafe` block"),
        case("L2 the DPAPI module without its allow, checked for Windows", [(SEC, "#[cfg(windows)]\n#[allow(unsafe_code)]\npub mod dpapi {", "#[cfg(windows)]\npub mod dpapi {")],
             ["cargo", "check", "-q", "-p", "ops", "--target", "x86_64-pc-windows-gnu"], "usage of an `unsafe` block"),
        # Passwords and the PIN.
        case("PW1 one character too few accepted", [(PW, "if n < MIN_PASSWORD_CHARS {", "if n < MIN_PASSWORD_CHARS - 1 {")], OPS_TEST),
        case("PW2 one character too many accepted", [(PW, "if n > MAX_PASSWORD_CHARS {", "if n > MAX_PASSWORD_CHARS + 1 {")], OPS_TEST),
        case("PW3 a repeated character accepted", [(PW, "if chars.all(|c| Some(c) == first) {", "if false && chars.all(|c| Some(c) == first) {")], OPS_TEST),
        case("PW4 fewer Argon2 passes", [(PW, "const T_COST: u32 = 2;", "const T_COST: u32 = 1;")], OPS_TEST),
        case("PW5 Argon2i or Argon2d hashes accepted as Argon2id", [(PW, 'phc.starts_with("$argon2id$")', 'phc.starts_with("$argon2")')], OPS_TEST),
        case("PW6 verify ignores the result", [(PW, "Ok(h) => argon2()", "Ok(h) => true || argon2()")], OPS_TEST),
        case("PW7 a PIN with other characters accepted", [(PW, "if !p.chars().all(|c| c.is_ascii_digit()) {", "if !p.chars().all(|c| c.is_ascii_alphanumeric()) {")], OPS_TEST),
        case("PW8 a 13-digit PIN accepted", [(PW, "if !(MIN_PIN_DIGITS..=MAX_PIN_DIGITS).contains(&n) {", "if !(MIN_PIN_DIGITS..=MAX_PIN_DIGITS + 1).contains(&n) {")], OPS_TEST),
        case("PW9 a 5-digit PIN accepted", [(PW, "if !(MIN_PIN_DIGITS..=MAX_PIN_DIGITS).contains(&n) {", "if !(MIN_PIN_DIGITS - 1..=MAX_PIN_DIGITS).contains(&n) {")], OPS_TEST),
        case("PW10 descending runs accepted", [(PW, "if steps.iter().all(|&s| s == 1) || steps.iter().all(|&s| s == -1) {", "if steps.iter().all(|&s| s == 1) {")], OPS_TEST),
        case("PW11 the PIN may equal the password", [(PW, "if password.expose() == pin.expose() {", "if password.expose() == pin.expose() && false {")], OPS_TEST),
        case("PW12 the PIN may equal the password known by its hash", [(PW, "    if verify(pin, password_hash) {", "    if verify(pin, password_hash) && false {")], OPS_TEST),
        # The username (B12).
        case("UN1 a two-character username accepted", [(PW, "if !(MIN_USERNAME_CHARS..=MAX_USERNAME_CHARS).contains(&n) {", "if !(MIN_USERNAME_CHARS - 1..=MAX_USERNAME_CHARS).contains(&n) {")], OPS_TEST),
        case("UN2 a 33-character username accepted", [(PW, "if !(MIN_USERNAME_CHARS..=MAX_USERNAME_CHARS).contains(&n) {", "if !(MIN_USERNAME_CHARS..=MAX_USERNAME_CHARS + 1).contains(&n) {")], OPS_TEST),
        case("UN3 a space accepted", [(PW, "matches!(c, '.' | '_' | '-')", "matches!(c, '.' | '_' | '-' | ' ')")], OPS_TEST),
        case("UN4 letters beyond A to Z accepted", [(PW, ".all(|c| c.is_ascii_alphanumeric() || matches!", ".all(|c| c.is_alphanumeric() || matches!")], OPS_TEST),
        case("UN5 a digit first accepted", [(PW, "if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {", "if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) {")], OPS_TEST),
        # tradingd.toml.
        case("C1 unknown keys accepted in [market_data]", [(CFG, "#[derive(Debug, Deserialize)]\n#[serde(deny_unknown_fields)]\npub struct MarketData {", "#[derive(Debug, Deserialize)]\npub struct MarketData {")], OPS_TEST),
        case("C2 the dashboard may listen beyond this PC", [(CFG, "if !listen.ip().is_loopback() {", "if listen.ip().is_multicast() {")], OPS_TEST),
        case("C3 the database may be on another machine", [(CFG, "if !is_loopback_host(&db.host) {", "if db.host.is_empty() {")], OPS_TEST),
        case("C4 a live account code accepted for paper", [(CFG, "} else if name == \"paper\" && !code.starts_with('D') {", "} else if name == \"paper\" && code.is_empty() {")], OPS_TEST),
        case("C5 neighbouring client ids not compared", [(CFG, "for (b, y) in &ids[i + 1..] {", "for (b, y) in ids.iter().skip(i + 2) {")], OPS_TEST),
        case("C6 the data session's client id not checked", [(CFG, "if data_gateway.1.data_client_id.is_none() {", "if data_gateway.1.data_client_id.is_some() && false {")], OPS_TEST),
        case("C7 87 symbols refused", [(CFG, "if !(1..=MAX_SYMBOLS).contains(&self.market_data.max_symbols) {", "if !(1..MAX_SYMBOLS).contains(&self.market_data.max_symbols) {")], OPS_TEST),
        case("C8 relative paths accepted", [(CFG, "if !is_absolute(p) {", "if p.as_os_str().is_empty() {")], OPS_TEST),
        # The DPAPI self-test.
        case("D1 a different value passes", [(SELF, "if hex(&Sha256::digest(&plain[..])) == saved.sha256 {", "if hex(&Sha256::digest(&plain[..])) != saved.sha256 || true {")], OPS_TEST),
        case("D2 a scope change goes unnoticed", [(SELF, "if saved.scope != scope {", "if false {")], OPS_TEST),
        case("D3 a damaged file is replaced", [(SELF, "        Ok(f) => f,\n        Err(e) => {\n            return fail(format!(\n                \"{} is damaged ({e}); it was left as it is\",",
                                                    "        Ok(f) => f,\n        Err(_) if true => return create(&file, protector, scope, now_utc, random, None),\n        Err(e) => {\n            return fail(format!(\n                \"{} is damaged ({e}); it was left as it is\",")], OPS_TEST),
        case("D4 the test value is never randomised", [(SELF, "if let Err(e) = random(&mut value[..]) {", "if let Err(e) = Ok::<(), String>(()) {")], OPS_TEST),
        case("D5 a future file version accepted", [(SELF, "if saved.version != 1 {", "if saved.version > 2 {")], OPS_TEST),
        # Files, secrets and the spike's own modules.
        case("F1 the temporary file is copied and left behind", [(F, "    std::fs::rename(&tmp, path)", "    std::fs::copy(&tmp, path).map(|_| ())")], OPS_TEST),
        case("S1 a secret prints its value", [(SEC, 'f.write_str("Secret(***)")', 'write!(f, "Secret({})", &*self.0)')], OPS_TEST),
        case("S2 any secret name accepted", [(SEC, "if KNOWN.contains(&name) {", "if !name.is_empty() {")], OPS_TEST),
        case("S3 a damaged secrets file overwritten", [(SEC, "        let mut f = self.load()?;\n        let blob", "        let mut f = self.load().unwrap_or(FileV1 { version: 1, entries: BTreeMap::new() });\n        let blob")], OPS_TEST),
        case("S4 remove reports a secret it didn't have", [(SEC, "        Ok(removed)\n", "        let _ = removed;\n        Ok(true)\n")], OPS_TEST),
        case("H1 the account check lives ten times longer", [("crates/ops/src/health.rs", "Check::Account(_) => 5_000,", "Check::Account(_) => 50_000,")], OPS_TEST),
        case("H2 sending orders without the database", [("crates/ops/src/health.rs", "let mut v = vec![Check::Database, Check::Account(env)];", "let mut v = vec![Check::Account(env)];")], OPS_TEST),
        case("H3 security alerts never reach Telegram", [("crates/ops/src/alerts.rs", '"security" => r(Severity::Warning, Some(0), None),', '"security" => r(Severity::Warning, None, None),')], OPS_TEST),
        case("W1 the watchdog fires at the limit instead of after it", [("crates/ops/src/watchdog.rs", "(age > limit_ms).then_some(age)", "(age >= limit_ms).then_some(age)")], OPS_TEST),
        case("B1 back-off below its floor", [("crates/ops/src/backoff.rs", ".clamp(self.min_ms, self.cap_ms)", ".min(self.cap_ms)")], OPS_TEST),
        # The halts (B43 part 2): ALL covers every environment, the first halt's time stays, Telegram only halts.
        case("OH1 ALL doesn't halt an environment", [(OHS, '        [Scope::All, Scope::Env(env)]\n            .into_iter()', '        [Scope::Env(env)]\n            .into_iter()')], OPS_TEST),
        case("OH2 a second halt replaces the first's time", [(OHS, '                self.halts.entry(scope).or_insert(halt);', '                self.halts.insert(scope, halt);')], OPS_TEST),
        case('OH3 Telegram may resume', [(OHS, '        Actor::Telegram => action == Action::Halt,', '        Actor::Telegram => true,')], OPS_TEST),
        # The Disk check's measure (B43 part 3; Doc 10, 10.5) and the [backup] section (Doc 11, 11.10).
        case('DK1 exactly 15% free is degraded', [(ODK, '    } else if tenths < DEGRADED_BELOW_TENTHS {', '    } else if tenths <= DEGRADED_BELOW_TENTHS {')], OPS_TEST, expect='under_15_percent_is_degraded'),
        case('DK2 down only under 4%', [(ODK, '    if tenths < DOWN_BELOW_TENTHS {', '    if tenths < DOWN_BELOW_TENTHS - 10 {')], OPS_TEST, expect='under_15_percent_is_degraded'),
        case("DK3 the backup folder measured, which the service can't open", [(ODK, '    if out.as_os_str().is_empty() {', '    if true {')], OPS_TEST, expect='the_drive_root_is_measured'),
        case('DK4 the share free worked out in 64 bits', [(ODK, '    let tenths = u64::try_from(u128::from(s.free) * 1000 / u128::from(s.total)).unwrap_or(1000);', '    let tenths = s.free * 1000 / s.total;')], OPS_TEST, expect='under_15_percent_is_degraded'),
        case('BC1 a stale time out of range accepted', [(CFG, '            if !(10..=1440).contains(&b.copy_stale_minutes) {', '            if !(1..=100_000).contains(&b.copy_stale_minutes) {')], OPS_TEST, expect='the_backup_section_reads_as_doc_11_writes_it'),
        # Live arming (B44): ARM LIVE exactly, until the next 5:00 PM in New York.
        case('OA1 the confirmation in any case', [(OAR, '    typed == CONFIRM\n', '    typed.eq_ignore_ascii_case(CONFIRM)\n')], OPS_TEST, expect='only_arm_live_exactly_confirms'),
        case('OA2 arming at 5:00 PM ends at once', [(OAR, '            if at > now {', '            if at >= now {')], OPS_TEST, expect='arming_ends_at_the_next_five_pm'),
        case('OA3 still armed at 5:00 PM', [(OAR, '        self.armed.as_ref().filter(|a| now < a.until_utc)', '        self.armed.as_ref().filter(|a| now <= a.until_utc)')], OPS_TEST, expect='every_start_is_disarmed'),
        case('OA4 arming ends at 4:00 PM', [(OAR, 'NaiveTime::from_hms_opt(17, 0, 0)', 'NaiveTime::from_hms_opt(16, 0, 0)')], OPS_TEST, expect='arming_ends_at_the_next_five_pm'),
        case("OA5 5:00 PM in UTC, not New York", [(OAR, '        if let Some(at) = New_York\n            .from_local_datetime(&date.and_time(DISARM_AT_NEW_YORK))\n            .single()', '        if let Some(at) = Utc\n            .from_local_datetime(&date.and_time(DISARM_AT_NEW_YORK))\n            .single()')], OPS_TEST, expect='arming_ends_at_the_next_five_pm'),
    ],
    "store": [
        # The migration runner's file checks.
        case("M1 a GO inside a block comment accepted", [(MIG, "            if let Some(what) = open_construct(&lex) {\n                return Err(format!(\n                    \"line {}: GO inside",
                                                          "            if let Some(what) = open_construct(&lex).filter(|_| false) {\n                return Err(format!(\n                    \"line {}: GO inside")], STORE_TEST),
        case("M2 nested block comments not counted", [(MIG, "self.block_depth += 1;", "self.block_depth = 1;")], STORE_TEST),
        case("M3 a doubled quote ends the string", [(MIG, "self.in_string = c != b'\\'';", "self.in_string = false;")], STORE_TEST),
        case("M4 a line comment doesn't end the line's lexing", [(MIG, "(b'-', Some(b'-')) => return,", "(b'-', Some(b'-')) => i += 2,")], STORE_TEST),
        case("M5 a misnamed migration skipped quietly", [(MIG, "if !file_name.starts_with(['V', 'v']) {", "if !file_name.starts_with('V') || !file_name.contains(\"__\") {")], STORE_TEST),
        case("M6 a gap in the versions accepted", [(MIG, "if m.version != expected {", "if m.version < expected {")], STORE_TEST),
        case("M7 a changed checksum ignored", [(MIG, "Some(m) if m.checksum.as_slice() != a.checksum.as_slice() => {", "Some(m) if false && m.checksum.as_slice() != a.checksum.as_slice() => {")], STORE_TEST),
        case("M8 an applied version without a file ignored", [(MIG, "            None => out.push(Problem::Missing {\n                version: a.version,\n                name: a.name.clone(),\n            }),",
                                                                 "            None => {}")], STORE_TEST),
        # Against SQL Server.
        case("M9 the service starts with a pending migration", [(MIG, "    if problems.is_empty() {", "    if problems.iter().all(|p| matches!(p, Problem::Pending { .. })) {")], STORE_TEST),
        case("M10 the checksum never recorded", [(MIG, '"INSERT ops.SchemaVersion (Version, Name, Checksum) VALUES (@P1, @P2, @P3)"', '"SELECT @P1, @P2, @P3"')], STORE_TEST),
        case("M11 a migration outside a transaction", [(MIG, 'c.simple_query("SET XACT_ABORT ON; BEGIN TRANSACTION;")', 'c.simple_query("SET XACT_ABORT ON;")')], STORE_TEST),
        case("G1 the pool hands out an open transaction", [("crates/store/src/conn.rs", "        if open == 0 {\n            Ok(())", "        if open >= 0 {\n            Ok(())")], STORE_TEST),
        case("U1 a second user allowed", [(TAB, "IF EXISTS (SELECT 1 FROM ops.AppUser)", "IF 1 = 0")], STORE_TEST),
        case("U2 reset leaves the PIN lockout", [(TAB, "FailedPinCount = 0,\n             PinLockedUntilUtc = NULL WHERE UserId = @id;", "FailedPinCount = 0\n             WHERE UserId = @id;")], STORE_TEST),
        case("U3 a PIN change not audited", [(TAB, "EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'PIN_SET'", "IF 1 = 0 EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'PIN_SET'")], STORE_TEST),
        # Earnings dates in ref.EarningsEvent (B52).
        case("SE1 a fetch overwrites the date you entered", [(SEARN, "         WHERE NOT EXISTS (SELECT 1 FROM ref.EarningsEvent e WHERE e.InstrumentId = r.InstrumentId\n             AND e.EventDate = r.EventDate);", "         WHERE NOT EXISTS (SELECT 1 FROM ref.EarningsEvent e WHERE e.InstrumentId = r.InstrumentId\n             AND e.EventDate = r.EventDate AND e.Source = 'ALPHAVANTAGE');")], STORE_SCAN_TEST),
        case("SE2 a fetched date can be withdrawn as yours", [(SEARN, "             WHERE e.InstrumentId = @P2 AND e.EventDate = @P3 AND e.Source = 'MANUAL');", "             WHERE e.InstrumentId = @P2 AND e.EventDate = @P3);")], STORE_SCAN_TEST),
        # ai.[Call] rows, this month's spend and the cap (B53).
        case("SA1 a call saved twice", [(SAI, "IF NOT EXISTS (SELECT 1 FROM ai.[Call] WHERE AiCallId = @P1)", "IF 1 = 1")], STORE_AI),
        case("SA2 the month's spend counts the next month's first call", [(SAI, "WHERE StartedUtc >= @P1 AND StartedUtc < @P2;", "WHERE StartedUtc >= @P1 AND StartedUtc <= @P2;")], STORE_AI),
        case("SA3 the oldest cap in force", [(SAI, "ORDER BY EffectiveFromUtc DESC, Seq DESC;", "ORDER BY EffectiveFromUtc ASC, Seq DESC;")], STORE_AI),
        case("SA4 the trigger note not cut to its column", [(SAI, "clip(&r.trigger_note, 200)", "clip(&r.trigger_note, 4000)")], STORE_AI),
    ],
    "api": [
        # The Alpha Vantage key in Settings (B54).
        case("AV1 any text taken as an Alpha Vantage key", [("crates/api/src/alerts.rs", "(8..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric())", "(1..=64).contains(&value.len())")], ["cargo", "test", "-q", "-p", "api", "--test", "alerts"], expect="alpha_vantage"),
        # The dashboard files: the spike's 4 (spikes/apicheck/mutate_ui_files.py), now in the API's own router.
        case("U1 client routes get a 404", [(AS, ".fallback(ServeFile::new(", ".not_found_service(ServeFile::new(")], API_TEST),
        case("U2 no API fallback, so unknown API routes get the page", [(AS, "        .fallback(no_such_route)\n", "")], API_TEST),
        case("U3 a hand-written file handler instead of ServeDir", [(AS, """Router::new()
            .fallback_service(ServeDir::new(ui).fallback(ServeFile::new(ui.join("index.html")))),""", NAIVE_FILES)], API_TEST),
        case("U4 serves the install folder instead of its ui subfolder", [(AS, "ServeDir::new(ui)", "ServeDir::new(ui.parent().unwrap())")], API_TEST),
        case("U5 /api/ gets the page", [(AS, '        .route("/api/", any(no_such_route))\n', "")], API_TEST),
        # The pipeline (Doc 4, 4.2).
        case("H1 no Host allowlist", [(AS, "    let app = if with_host_check {", "    let app = if with_host_check && false {")], API_TEST),
        case("H2 the Host matched without its port", [(AS, "cfg.allowed_hosts.iter().any(|h| h == host)", "cfg.allowed_hosts.iter().any(|h| host.split(':').next() == h.split(':').next())")], API_TEST),
        case("C1 no CSRF layer", [(AS, "        .layer(tower_http::csrf::CsrfLayer::new());", ";")], API_TEST),
        case("B1 a 640 KB body limit", [(AS, "pub const BODY_LIMIT: usize = 64 * 1024;", "pub const BODY_LIMIT: usize = 640 * 1024;")], API_TEST),
        case("X1 a loose Content-Security-Policy", [(AS, "\"default-src 'self'; frame-ancestors 'none'\"", "\"default-src *\"")], API_TEST),
        case("X2 API answers cached", [(AS, "        .layer(middleware::from_fn(no_store))\n", "")], API_TEST),
        case("X3 no rate limit", [(AS, "    if st.rate.allow() {", "    if st.rate.allow() || true {")], API_TEST),
        case("X4 a burst of 60", [(AA, "pub const REQUEST_BURST: u64 = 50;", "pub const REQUEST_BURST: u64 = 60;")], API_TEST),
        case("K1 the cookie readable by scripts", [(AR, ".http_only(true)", ".http_only(false)")], API_TEST),
        case("K2 the cookie sent from other sites' links", [(AR, ".same_site(SameSite::Strict)", ".same_site(SameSite::Lax)")], API_TEST),
        # Sign-in (Doc 4, 4.8; Doc 10, 10.2).
        case("L1 slowed sign-ins still checked", [(AR, "st.sign_ins.lock().unwrap().check(now)", "st.sign_ins.lock().unwrap().check(now + std::time::Duration::from_secs(86_400))")], API_TEST),
        case("L2 six wrong sign-ins a minute", [(AA, "pub const SIGN_INS_PER_WINDOW: usize = 5;", "pub const SIGN_INS_PER_WINDOW: usize = 6;")], API_TEST),
        case("L3 the wait never grows", [(AA, ".saturating_mul(2u32.saturating_pow(self.slowdowns))", ".saturating_mul(1)")], API_TEST),
        case("L4 the right password with another username", [(AR, "(known, known && ok)", "(known, ok)")], API_TEST),
        case("L5 the slow-down not recorded", [(AR, "st.backend.sign_in_failed(who, slowed).await?;", "st.backend.sign_in_failed(who, false).await?;")], API_TEST),
        case("L6 a wrong username counted as the user's", [(AR, "let who = user.as_ref().filter(|_| known)", "let who = user.as_ref().filter(|_| true)")], API_TEST),
        # Sessions.
        case("S1 sessions last 13 hours", [(AA, "Duration::from_secs(12 * 3600);", "Duration::from_secs(13 * 3600);")], API_TEST),
        case("S2 3 idle hours", [(AA, "Duration::from_secs(2 * 3600);", "Duration::from_secs(3 * 3600);")], API_TEST),
        case("S3 a request isn't activity", [(AA, "                if activity {\n                    s.seen = now;\n                }\n", "")], API_TEST),
        case("S4 a new password keeps the other sessions", [(AR, "    st.sessions.end_others(&a.session);\n", "")], API_TEST),
        case("S5 tradingctl user reset ends no session", [(AS, "                st.sessions.end_all();\n", "")], API_TEST),
        case("S6 signing out leaves the session", [(AR, "    st.sessions.end(&a.session);\n    (\n        jar.remove", "    (\n        jar.remove")], API_TEST),
        case("S7 an ended session's WebSocket stays open", [(AW, "if changed.is_err() || sessions.peek(&session).is_none() {", "if changed.is_err() {")], API_TEST),
        # The PIN (Doc 4, 4.3).
        case("P1 a lockout not checked first", [(AR, "    if let Some(until) = u.pin_locked() {\n        return Err(ApiError::PinLocked { until });\n    }\n", "")], API_TEST),
        case("P2 six wrong PINs", [(AA, "pub const PIN_LOCK_AFTER: i32 = 5;", "pub const PIN_LOCK_AFTER: i32 = 6;")], API_TEST),
        case("P3 a 10-minute lockout", [(AA, "pub const PIN_LOCK_MINUTES: i32 = 15;", "pub const PIN_LOCK_MINUTES: i32 = 10;")], API_TEST),
        case("P4 a right PIN leaves the count", [(AR, "        st.backend.pin_right(&u.username).await?;\n", "")], API_TEST),
        case("P5 still locked at the end time", [(AB, "self.pin_locked_until.filter(|u| *u > self.db_now)", "self.pin_locked_until.filter(|u| *u >= self.db_now)")], API_TEST),
        case("P6 a missing PIN taken as a wrong one", [(AR, "let pin = pin.ok_or(ApiError::PinRequired)?;", "let pin = pin.unwrap_or_default();")], API_TEST),
        case("P7 a new PIN may equal the password", [(AR, "        passwords::check_pin_differs_from_hash(&p, &password_hash)?;\n", "")], API_TEST),
        case("P8 a new password may equal the PIN", [(AR, "        if passwords::verify(&p, &pin_hash) {", "        if false {")], API_TEST),
        case("P9 password changes skip the PIN", [(AR, "    let u = require_pin(&st, &a, req.pin).await?;\n    let pin_hash", "    let _ = &req.pin;\n    let u = current_user(&st, &a).await?;\n    let pin_hash")], API_TEST),
        # Environments (ENV-2).
        case("E1 an account read without its environment", [(SV, "WHERE Env = @P1 AND AccountId = @P2;", "WHERE (Env = @P1 OR 1 = 1) AND AccountId = @P2;")], API_TEST),
        case("E2 the same, and the handler trusts it", [(SV, "WHERE Env = @P1 AND AccountId = @P2;", "WHERE (Env = @P1 OR 1 = 1) AND AccountId = @P2;"),
             (AR, "        Some(a) if a.env == env => Ok(Json(a)),", "        Some(a) => Ok(Json(a)),")], API_TEST),
        case("E3 a mismatch reported as not found", [(AR, "Ok(Some(owner)) if owner != env => {", "Ok(Some(owner)) if owner != env && false => {")], API_TEST),
        case("E4 environments in any case", [(AR, "Env::parse(text).ok_or_else", "Env::parse(&text.to_lowercase()).ok_or_else")], API_TEST),
        case("E5 an intent's owner looked up among accounts", [(SV, '"SELECT Env FROM trd.OrderIntent WHERE IntentId = @P1;"', '"SELECT Env FROM trd.Account WHERE AccountId = @P1;"')], API_TEST),
        case("E6 an order read without its environment", [(SV, "WHERE i.Env = @P1 AND i.IntentId = @P2;", "WHERE (i.Env = @P1 OR 1 = 1) AND i.IntentId = @P2;")], API_TEST),
        # The WebSocket (Doc 4, 4.5).
        case("W1 no Origin check", [(AR, "if !st.config.allowed_origins().iter().any(|o| o == origin) {", "if false {")], API_TEST),
        case("W2 a connection that falls behind stays open", [(AW, 'return c.close(CLOSE_BEHIND, "fell behind; refetch and reconnect").await;', "continue;")], API_TEST),
        case("W3 quotes not throttled", [(AW, "let due = last_quote.get(&sym).is_none_or(|t| t.elapsed() >= QUOTE_EVERY);", "let due = true;")], API_TEST),
        case("W4 quotes for every symbol", [(AW, ".filter(|s| symbols.contains(s))", ".filter(|_| true)")], API_TEST),
        case("W5 seq never moves", [(AW, "        self.seq += 1;\n", "")], API_TEST),
        case("W6 the oldest waiting quote wins", [(AW, "                                waiting.insert(sym, ev);", "                                waiting.entry(sym).or_insert(ev);")], API_TEST),
        # Answers and the database.
        case("R1 a database error's cause sent to the browser", [(AR, "BackendError::Failed(m) => ApiError::internal(m),", "BackendError::Failed(m) => ApiError::validation(StatusCode::INTERNAL_SERVER_ERROR, m),")], API_TEST),
        case("R2 a database that isn't there called a bug", [(AQ, "StoreError::Db(_) | StoreError::Io(_) | StoreError::Timeout(_) => {\n            BackendError::Unavailable(e.to_string())", "StoreError::Db(_) | StoreError::Io(_) | StoreError::Timeout(_) => {\n            BackendError::Failed(e.to_string())")], API_TEST),
        case("R3 a quantity typed as a number for the dashboard", [(AT, '    pub side: String,\n    #[ts(type = "string")]\n    #[serde(with = "rust_decimal::serde::str")]\n    pub qty: Decimal,', '    pub side: String,\n    #[ts(type = "number")]\n    #[serde(with = "rust_decimal::serde::str")]\n    pub qty: Decimal,')], API_TEST),
        case("D1 the sixth wrong PIN locks", [(TAB, "         IF @n >= @P2\n", "         IF @n > @P2\n")], API_TEST),
        case("D2 the count kept through a lockout", [(TAB, "UPDATE ops.AppUser SET FailedPinCount = 0, PinLockedUntilUtc = @until WHERE UserId = @id;", "UPDATE ops.AppUser SET PinLockedUntilUtc = @until WHERE UserId = @id;")], API_TEST),
        case("D3 a sign-in leaves the failed count", [(TAB, "UPDATE ops.AppUser SET FailedLoginCount = 0, LastLoginUtc = SYSUTCDATETIME() WHERE UserId = @id;", "UPDATE ops.AppUser SET LastLoginUtc = SYSUTCDATETIME() WHERE UserId = @id;")], API_TEST),
        case("D4 the reset watch reads PIN_SET", [(AQ, 'tables::latest_audit_seq(c, "USER_RESET")', 'tables::latest_audit_seq(c, "PIN_SET")')], API_TEST),
        case("D5 no PIN_LOCKED row", [(TAB, "             {locked}\n", "             IF 1 = 0 BEGIN {locked} END;\n")], API_TEST),
        case("D6 the lockout by the app's clock, an hour off", [(TAB, "SET @until = DATEADD(MINUTE, @P3, SYSUTCDATETIME());", "SET @until = DATEADD(MINUTE, @P3 + 60, SYSUTCDATETIME());")], API_TEST),
        # The health page's status (B41; Doc 10, 10.5).
        case("ST1 the status without a session", [(AR, "pub async fn status<B: Backend>(State(st): State<Api<B>>, _a: Authed)", "pub async fn status<B: Backend>(State(st): State<Api<B>>)")], API_TEST),
        case("ST2 a check nobody reported shown as healthy", [(AST, "        None => (CheckState::Missing, None, None),", "        None => (CheckState::Healthy, None, None),")], API_TEST),
        case("ST3 a report past its limit still fresh", [(AST, "            let state = if age > ttl {", "            let state = if age > ttl * 2 {")], API_TEST),
        case("ST4 a report from the future taken as fresh", [(AST, "        Some((_, at)) if at > now => (CheckState::FromTheFuture, None, None),\n", "")], API_TEST),
        case("ST5 only the first reason a gate is blocked", [(AST, "            reasons: why\n                .iter()\n", "            reasons: why\n                .iter()\n                .take(1)\n")], API_TEST),
        case("ST6 a down check without its cause", [(AST, "                Status::Degraded(m) | Status::Down(m) => Some(m.clone()),", "                Status::Degraded(_) | Status::Down(_) => None,")], API_TEST),
        # The audit page (B41; Doc 10, 10.4).
        case("AP1 the audit log without a session", [(AR, "    _a: Authed,\n    q: Result<Query<AuditQuery>, QueryRejection>,", "    q: Result<Query<AuditQuery>, QueryRejection>,")], API_TEST),
        case("AP2 no cursor to the older rows", [(AR, "    let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);", "    let more = false;")], API_TEST),
        case("AP3 the cursor's own row again on SQL Server", [(SV, "WHERE @P2 IS NULL OR Seq < @P2 ORDER BY Seq DESC;", "WHERE @P2 IS NULL OR Seq <= @P2 ORDER BY Seq DESC;")], API_TEST),
        case("AP4 the same in memory", [(AB, ".filter(|e| before.is_none_or(|b| e.seq < b))", ".filter(|e| before.is_none_or(|b| e.seq <= b))")], API_TEST),
        case("AP5 a page of 5,000 rows", [(AR, "pub const AUDIT_PAGE_MAX: i64 = 500;", "pub const AUDIT_PAGE_MAX: i64 = 5000;")], API_TEST),
        case("AP6 a cursor of 0 taken", [(AR, '.map(|t| positive("before", t, i64::MAX))', '.map(|t| t.parse::<i64>().map_err(|_| ApiError::validation(StatusCode::BAD_REQUEST, "before")))')], API_TEST),
        case("AP7 hashes in lower case, unlike the 5:00 PM anchor", [(AQ, "                    row_hash: ops::audit::hex(&r.row_hash),", "                    row_hash: ops::audit::hex(&r.row_hash).to_lowercase(),")], API_TEST),
        case("AP8 the chain check a GET, which the CSRF layer lets through", [(AS, '.route("/v1/audit/verify", post(routes::audit_verify::<B>))', '.route("/v1/audit/verify", get(routes::audit_verify::<B>).post(routes::audit_verify::<B>))')], API_TEST),
        case("AP9 a broken chain reported as whole", [(AR, "        first_bad_seq: c.first_bad,", "        first_bad_seq: None,")], API_TEST),
        # The limits (B42; Doc 7, 7.7): what waits, what takes the PIN, and what the database writes.
        case("LM1 a Paper or Live raise applied at once", [(AL, "    let waits = broker && !loosened.is_empty();", "    let waits = false && !loosened.is_empty();")], API_TEST),
        case("LM2 Live treated as Virtual", [(AL, "    let broker = env != Env::Virtual;", "    let broker = env == Env::Paper;")], API_TEST),
        case("LM3 a mixed change waits whole, its lowerings too", [(AL, "    } else if tightened.is_empty() && !waiting {", "    } else if !waiting {")], API_TEST),
        case("LM4 a raise saved while another waits leaves that one waiting", [(AL, "    } else if tightened.is_empty() && !waiting {", "    } else if tightened.is_empty() {")], API_TEST),
        case("LM5 the set that starts now takes the raises too", [(AL, "        for key in &tightened {", "        for key in tightened.iter().chain(&loosened) {")], API_TEST),
        case("LM6 the minimum price's column misnamed", [(AL, '"minPriceUsd", "MinPrice",', '"minPriceUsd", "MinPriceUsd",')], API_TEST),
        case("LM7 one limit's value read from another's field", [(AL, "    spec!(dec max_drawdown_pct,", "    spec!(dec max_daily_loss_pct,")], API_TEST),
        case("LM8 an exclusive minimum taken as inclusive", [(AL, "    let above = if s.min_exclusive { d > lo } else { d >= lo };", "    let above = d >= lo;")], API_TEST),
        case("LM9 decimal places not checked", [(AL, "    if d.normalize().scale() > s.decimals {", "    if d.normalize().scale() > s.decimals + 6 {")], API_TEST),
        case("LM10 decimals taken as JSON numbers", [(AL, "            .as_str()\n            .and_then(plain_decimal)", "            .as_str()\n            .map(str::to_string)\n            .or_else(|| v.as_f64().map(|f| f.to_string()))\n            .and_then(|t| plain_decimal(&t))")], API_TEST),
        case("LM11 a raise without the PIN", [(AR, "        if plan.needs_pin && !pin_checked {", "        if false && plan.needs_pin && !pin_checked {")], API_TEST),
        case("LM12 lowering asks for the PIN, so it fails while PIN actions are locked", [(AL, "        needs_pin: waits,", "        needs_pin: broker,")], API_TEST),
        case("LM13 a first Paper set without the PIN", [(AL, "            needs_pin: broker,", "            needs_pin: false,")], API_TEST),
        case("LM14 a raise waits exactly 15 minutes, which the trigger refuses 2% of the time", [(SL, "pub const COOLING_OFF_MS: i64 = 905_000;", "pub const COOLING_OFF_MS: i64 = 900_000;")], API_TEST),
        case("LM15 a change worked out on limits that moved since is saved", [(SL, "IF ISNULL(@cur, 0) <> ISNULL(@P4, 0) OR ISNULL(@last, 0) <> ISNULL(@P5, 0)", "IF 1 = 0")], API_TEST),
        case("LM16 no audit row in the database", [(SL, "         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'LIMITS_CHANGED', @Env = @P3,\n             @EntityType = 'RiskLimitSet', @EntityId = @entity, @DetailsJson = @d;\n", "")], API_TEST),
        case("LM17 a replaced raise still shown as waiting, from the database", [(SL, "(r.Seq > ISNULL(cur.Seq, 0) AND r.EffectiveFromUtc > @now)", "(r.EffectiveFromUtc > @now)")], API_TEST),
        case("LM18 every environment's limits read for one", [(SL, "WHERE r.Env = @P1 AND (", "WHERE @P1 = @P1 AND (")], API_TEST),
        case("LM19 a replaced raise still shown as waiting, in memory", [(AB, "|| (s.seq > cur.unwrap_or(0) && s.effective_from_utc > db_now)", "|| s.effective_from_utc > db_now")], API_TEST),
        case("LM20 a change that lost a race refused instead of worked out again", [(AR, "        let Some(written) = st.backend.save_limits(&write).await? else {\n            continue;\n        };", "        let Some(written) = st.backend.save_limits(&write).await? else {\n            return Err(ApiError::internal(\"raced\"));\n        };")], API_TEST),
        case("LM21 a replaced raise not reported", [(AR, "            replaced_pending: !waiting.is_empty(),", "            replaced_pending: false,")], API_TEST),
        case("LM22 202 for a change that applies now", [(AR, "        let status = if cooling_off {", "        let status = if true {")], API_TEST),
        case("LM23 a reason of any length", [(AR, ".is_some_and(|r| r.chars().count() > REASON_MAX)", ".is_some_and(|r| r.chars().count() > REASON_MAX * 10)")], API_TEST),
        case("LM24 the audit row without what changed", [(AR, '            "changes": changes,', '            "changes": serde_json::json!({}),')], API_TEST),
        # The journal and the review (B42): what the SQL keeps, the in-memory backend's copy of it, the money to the
        # cent, the figures, the groups and the days, the export, and the routes' checks. Criterion 10 is the first
        # line of defence: the review's totals must equal the journal's for every filter.
        case("RV1 the SQL keeps every strategy", [(SJ, "AND (@P4 IS NULL OR s.Code = @P4)", "AND (@P4 IS NULL OR s.Code = @P4 OR 1 = 1)")], API_TEST),
        case("RV2 the SQL keeps the other stocks", [(SJ, "AND (@P5 IS NULL OR i.Symbol = @P5)", "AND (@P5 IS NULL OR i.Symbol <> @P5)")], API_TEST),
        case("RV3 the SQL keeps open trades", [(SJ, "WHERE t.Env = @P1 AND t.ClosedUtc IS NOT NULL", "WHERE t.Env = @P1")], API_TEST),
        case("RV4 the SQL's last day of equity left out", [(SJ, "d.AsOfDate <= @P3", "d.AsOfDate < @P3")], API_TEST),
        case("RV5 the SQL's first close kept from the day before", [(SJ, "(@P2 IS NULL OR t.ClosedUtc >= @P2)", "(@P2 IS NULL OR t.ClosedUtc >= DATEADD(hour, -6, @P2))")], API_TEST),
        case("RV6 the in-memory backend keeps every strategy", [(AB, ".is_none_or(|s| t.strategy.as_ref() == Some(s))", ".is_none_or(|_| true)")], API_TEST),
        case("RV7 the in-memory backend keeps a close at midnight after the last day", [(AB, "q.closed_before.is_none_or(|b| t.closed_utc < b)", "q.closed_before.is_none_or(|b| t.closed_utc <= b)")], API_TEST),
        case("RV8 session dates in UTC", [(RV, "    t.with_timezone(&New_York).date_naive()\n", "    t.date_naive()\n")], API_TEST),
        case("RV9 the last day left out", [(RV, "to.map(|d| day_start(d.succ_opt().unwrap_or(d))),", "to.map(day_start),")], API_TEST),
        case("RV10 days that start at midnight UTC", [(RV, "        .from_local_datetime(&midnight)\n        .earliest()\n        .map_or_else(|| midnight.and_utc(), |t| t.with_timezone(&Utc))", "        .from_local_datetime(&midnight)\n        .earliest()\n        .map_or_else(|| midnight.and_utc(), |_| midnight.and_utc())")], API_TEST),
        case("RV11 halves rounded to even", [(RV, "    let mut r = d.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);", "    let mut r = d.round_dp_with_strategy(2, RoundingStrategy::MidpointNearestEven);")], API_TEST),
        case("RV12 a trade's CAD result not rounded, so the totals add fractions of cents", [(RV, "        (Some(cad), _) => Some(cents(cad)),", "        (Some(cad), _) => Some(cad),")], API_TEST),
        case("RV13 a trade that broke even counted as a loss", [(RV, "                } else if n < Decimal::ZERO {\n                    t.losses", "                } else {\n                    t.losses")], API_TEST),
        case("RV14 a CAD stock with no CAD result", [(RV, '        (None, "CAD") => Some(cents(t.net_pnl)),', '        (None, "CAD") => None,')], API_TEST),
        case("RV15 a USD trade's fees not converted", [(RV, "        (_, Some(rate)) => Some(cents(t.fees * rate)),", "        (_, Some(rate)) => Some(cents(t.fees + rate - rate)),")], API_TEST),
        case("RV16 the drawdown measured from the first trade, not from zero", [(RV, "let (mut running, mut peak, mut deepest) = (Decimal::ZERO, Decimal::ZERO, cents(Decimal::ZERO));", "let (mut running, mut peak, mut deepest) = (Decimal::ZERO, Decimal::MIN, cents(Decimal::ZERO));")], API_TEST),
        case("RV17 the profit factor upside down", [(RV, "        profit_factor: ratio(win, -loss, 2),", "        profit_factor: ratio(-loss, win, 2),")], API_TEST),
        case("RV18 the win rate counts trades with no CAD result", [(RV, "    let priced = Decimal::from(totals.trades - totals.without_cad);", "    let priced = Decimal::from(totals.trades);")], API_TEST),
        case("RV19 a strategy's versions in one group", [(RV, "            (Some(code), Some(v)) => (\n                0,\n                format!(\"{code} v{v}\"),", "            (Some(code), Some(v)) => (\n                0,\n                code.clone(),")], API_TEST),
        case("RV20 the weekday of entry in UTC", [(RV, "            let day = r.opened_utc.with_timezone(&New_York).weekday();", "            let day = r.opened_utc.weekday();")], API_TEST),
        case("RV21 each day's result by its UTC date", [(RV, "        days.entry(r.session_date).or_default().push(r);", "        days.entry(r.closed_utc.date_naive()).or_default().push(r);")], API_TEST),
        case("RV22 trades in order of entry, not of close", [(RV, "    trades.sort_by_key(|t| (t.closed_utc, t.trade_id));", "    trades.sort_by_key(|t| (t.opened_utc, t.trade_id));")], API_TEST),
        case("RV23 a formula in the CSV not defused", [(RV, "    let s = if s.starts_with(['=', '+', '-', '@', '\\t', '\\r']) {", "    let s = if s.starts_with(['+', '-', '@', '\\t', '\\r']) {")], API_TEST),
        case("RV24 quotes in the CSV not doubled", [(RV, "        format!(\"\\\"{}\\\"\", s.replace('\"', \"\\\"\\\"\"))", "        format!(\"\\\"{}\\\"\", s.replace('\"', \"'\"))")], API_TEST),
        case("RV25 more than 20,000 trades cut short instead of refused", [(AR, "    if trades.len() > MAX_TRADES {\n        return Err(ApiError::Validation {", "    trades.truncate(MAX_TRADES);\n    if trades.len() > MAX_TRADES {\n        return Err(ApiError::Validation {")], API_TEST),
        case("RV26 another environment's trades passed on", [(AR, "    if let Some(t) = trades.iter().find(|t| t.env != env) {", "    if let Some(t) = trades.iter().find(|t| t.env != env && false) {")], API_TEST),
        case("RV32 another environment's days passed on", [(AR, "    if let Some(d) = days.iter().find(|d| d.env != env) {", "    if let Some(d) = days.iter().find(|d| d.env != env && false) {")], API_TEST),
        case("RV27 the review skips the stock filter", [(AR, "    let filters = trade_filters(&q)?;\n    let group_by", "    let filters = TradeFilters { symbol: None, ..trade_filters(&q)? };\n    let group_by")], API_TEST),
        case("RV28 the equity curve's last day ignored", [(AR, "    let days = st.backend.days(env, from, to).await?;", "    let days = st.backend.days(env, from, None).await?;")], API_TEST),
        case("RV29 dates the wrong way round taken", [(AR, "    if let (Some(f), Some(t)) = (from, to)\n        && f > t\n", "    if let (Some(f), Some(t)) = (from, to)\n        && f > t\n        && false\n")], API_TEST),
        case("RV30 a lower-case filter refused instead of raised", [(AR, "    let up = text.to_ascii_uppercase();", "    let up = text.to_string();")], API_TEST),
        case("RV31 the export's file name ends on the first day", [(AR, '        span(filters.to, "now")', '        span(filters.from, "now")')], API_TEST),
        # The stocks, watchlists and approvals (B42; UNI-1 to UNI-3, UNI-6): what the search finds, what a watchlist
        # may touch (nothing but itself), each approval kept to its environment and its day, the audit rows, and the
        # chart's bars and averages.
        case('UN1 the search finds delisted stocks', [(SS, "WHERE i.SecType = 'STK' AND i.IsActive = 1\n           AND (i.Symbol LIKE", "WHERE i.SecType = 'STK'\n           AND (i.Symbol LIKE")], STOCKS_TEST),
        case('UN2 the search finds currencies, in memory', [(AB, '                .filter(|s| s.sec_type == "STK" && s.active)\n                .filter_map(', '                .filter(|s| s.active)\n                .filter_map(')], API_TEST),
        case('UN3 a name matched only from its start', [(SS, "OR i.Name LIKE '%' + @P1 + '%' ESCAPE", "OR i.Name LIKE @P1 + '%' ESCAPE")], STOCKS_TEST),
        case('UN4 a % in the search matches anything', [(SS, "        if matches!(c, '\\\\' | '%' | '_' | '[') {", "        if matches!(c, '\\\\' | '_' | '[') {")], STOCKS_TEST),
        case('UN5 names before symbols that start with the text', [(AB, '                    } else if symbol.starts_with(&lower) {\n                        1\n', '                    } else if symbol.starts_with(&lower) {\n                        3\n')], API_TEST),
        case('UN6 more matches never said', [(AK, '    let more = stocks.len() > SEARCH_LIMIT;', '    let more = false;')], API_TEST),
        case('UN7 a search of any length', [(AK, '    if text.chars().count() > MAX_QUERY {', '    if text.chars().count() > MAX_QUERY * 4 {')], API_TEST),
        case('UN8 a stock in euros added', [(AK, '    if !matches!(currency.as_str(), "USD" | "CAD") {', '    if currency.len() != 3 {')], API_TEST),
        case('UN9 the same stock added twice, in memory', [(AB, '            if taken {\n                return Ok(None);\n            }\n            let stock = Stock {', '            if taken && false {\n                return Ok(None);\n            }\n            let stock = Stock {')], API_TEST),
        case('UN10 a stock added with no audit row in the database', [(SS, "         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'INSTRUMENT_ADDED', @EntityType = 'Instrument',\n             @EntityId = @id, @DetailsJson = @d;\n", '')], STOCKS_TEST),
        case('UN11 two watchlists whose names differ only in case', [(AB, 'fn same_name(a: &str, b: &str) -> bool {\n    a.to_lowercase() == b.to_lowercase()', 'fn same_name(a: &str, b: &str) -> bool {\n    a == b')], API_TEST),
        case("UN12 taking off a stock that isn't on the list refused", [(AK, '        ListChange::Done | ListChange::Unchanged => Ok(StatusCode::NO_CONTENT),', '        ListChange::Done => Ok(StatusCode::NO_CONTENT),\n        ListChange::Unchanged => Err(ApiError::NotFound("stock")),')], API_TEST),
        case('UN13 taking a stock off a list revokes its approvals', [(AB, '            l.items.retain(|(i, _)| *i != instrument);\n            if l.items.len() == before {\n                return Ok(ListChange::Unchanged);\n            }\n', '            l.items.retain(|(i, _)| *i != instrument);\n            if l.items.len() == before {\n                return Ok(ListChange::Unchanged);\n            }\n            m.universe.retain(|e| e.instrument_id != instrument);\n')], API_TEST),
        case("UN14 another environment's approvals listed, from the database", [(SS, '         WHERE u.Env = @P1 AND u.RevokedUtc IS NULL\n', '         WHERE u.RevokedUtc IS NULL\n')], STOCKS_TEST),
        case("UN15 a day's approval shown on every day", [(SS, "AND (u.Scope = 'STANDING' OR u.TradingDate = @day)", "AND (u.Scope = 'STANDING' OR u.TradingDate IS NOT NULL)")], STOCKS_TEST),
        case('UN16 revoked approvals still listed, in memory', [(AB, '                        && e.revoked_utc.is_none()\n                        && e.day.is_none_or(|d| d == day)', '                        && e.day.is_none_or(|d| d == day)')], API_TEST),
        case('UN17 Trade without Monitor let through to the database', [(AK, '    if can_trade && !can_monitor {\n        return Err(refused(vec![(', '    if can_trade && !can_monitor && false {\n        return Err(refused(vec![(')], API_TEST),
        case("UN18 another environment's bot approved for, in the database", [(SS, 'IF NOT EXISTS (SELECT 1 FROM trd.Bot WHERE BotId = @P3 AND Env = @P2) THROW', 'IF NOT EXISTS (SELECT 1 FROM trd.Bot WHERE BotId = @P3) THROW')], STOCKS_TEST),
        case("UN19 another environment's bot approved for, in memory", [(AB, '                .any(|b| b.bot_id == a.bot_id && b.env == a.env)', '                .any(|b| b.bot_id == a.bot_id)')], API_TEST),
        case("UN20 another environment's bot called missing", [(AK, '        Approved::NoSuchBot => Err(missing(&st, env, IdKind::Bot, req.bot_id, "bot").await),', '        Approved::NoSuchBot => Err(ApiError::NotFound("bot")),')], API_TEST),
        case('UN21 a day that has passed approved, in the database', [(SS, 'IF @P5 IS NOT NULL AND @P5 < {TODAY} THROW', 'IF @P5 IS NOT NULL AND @P5 < DATEADD(DAY, -1, {TODAY}) THROW')], STOCKS_TEST),
        case('UN22 a day that has passed approved, in memory', [(AB, '            if a.day.is_some_and(|d| d < crate::review::session_date(t)) {', '            if a.day.is_some_and(|d| d < crate::review::session_date(t).pred_opt().unwrap()) {')], API_TEST),
        case("UN23 New York's date taken as UTC's in the database", [(SS, 'format!("CAST({utc} AT TIME ZONE \'UTC\' AT TIME ZONE \'Eastern Standard Time\' AS DATE)")', 'format!("CAST({utc} AS DATE)")')], STOCKS_TEST),
        case('UN24 the same approval twice, in memory', [(AB, '            if in_force {\n                return Ok(Approved::Already);', '            if in_force && false {\n                return Ok(Approved::Already);')], API_TEST),
        case('UN25 a revoked approval still counted as in force', [(AB, '                    && e.day == a.day\n                    && e.revoked_utc.is_none()', '                    && e.day == a.day')], API_TEST),
        case("UN26 another environment's approval changed, in the database", [(SS, 'WHERE u.UniverseEntryId = @P3 AND u.Env = @P2 AND u.RevokedUtc IS NULL;', 'WHERE u.UniverseEntryId = @P3 AND u.RevokedUtc IS NULL;')], STOCKS_TEST),
        case("UN27 another environment's approval revoked, in memory", [(AB, '                .find(|e| e.entry_id == entry && e.env == env && e.revoked_utc.is_none())', '                .find(|e| e.entry_id == entry && e.revoked_utc.is_none())')], API_TEST),
        case('UN28 a revoked approval revoked again, in the database', [(SS, 'WHERE u.UniverseEntryId = @P3 AND u.Env = @P2 AND u.RevokedUtc IS NULL);', 'WHERE u.UniverseEntryId = @P3 AND u.Env = @P2);')], STOCKS_TEST),
        case("UN29 the audit row's 'from' is the new value", [(SS, '@m AS [canMonitor.from], CAST(@P4 AS BIT) AS [canMonitor.to],', 'CAST(@P4 AS BIT) AS [canMonitor.from], CAST(@P4 AS BIT) AS [canMonitor.to],')], STOCKS_TEST),
        case('UN30 an unchanged permission audited', [(SS, '         IF @m <> @P4 OR @t <> @P5\n', '         IF 1 = 1\n')], STOCKS_TEST),
        case("UN31 an approval's environment not looked up for a mismatch", [(SV, '        Kind::UniverseEntry => "SELECT Env FROM trd.UniverseEntry WHERE UniverseEntryId = @P1;",', '        Kind::UniverseEntry => "SELECT Env FROM trd.UniverseEntry WHERE 1 = 0 AND UniverseEntryId = @P1;",')], API_TEST),
        case('UN32 the averages never drop the oldest close', [(AK, '        if i >= n {\n            sum -= closes[i - n];\n        }\n', '')], API_TEST),
        case('UN33 only the shown bars fetched, so the first averages are missing', [(AK, '    let limit = i64::try_from(shown + SMA_LONG - 1).unwrap_or(i64::MAX);', '    let limit = i64::try_from(shown).unwrap_or(i64::MAX);')], API_TEST),
        case('UN34 a 49-bar average called the 50', [(AK, 'const SMA_LONG: usize = 50;', 'const SMA_LONG: usize = 49;')], API_TEST),
        case('UN35 each change measured from the first bar', [(AK, '            let before = i.checked_sub(1).map(|p| closes[p]);', '            let before = i.checked_sub(1).map(|_| closes[0]);')], API_TEST),
        case('UN36 the oldest bars kept, in memory', [(AB, '            v.sort_by_key(|b| std::cmp::Reverse(b.start_utc));\n            v.truncate(', '            v.sort_by_key(|b| b.start_utc);\n            v.truncate(')], API_TEST),
        case('UN37 the oldest bars kept, from the database', [(SS, '             ORDER BY {start} DESC) newest', '             ORDER BY {start}) newest')], STOCKS_TEST),
        case("UN38 the last day's bars left out", [(AK, '        Some(d) => start(d.succ_opt().unwrap_or(d)),\n        None => match i {', '        Some(d) => start(d),\n        None => match i {')], API_TEST),
        case("UN39 today's daily bar left out", [(AK, '            Interval::OneDay => start(review::session_date(now).succ_opt().unwrap_or_default()),', '            Interval::OneDay => start(review::session_date(now)),')], API_TEST),
        case("UN40 minute bars by UTC's day", [(AK, '        _ => review::day_start(d),\n    };', '        _ => d.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc(),\n    };')], API_TEST),
        case('UN41 dates the wrong way round give an empty chart', [(AK, '        && f > t\n    {\n        return Err(ApiError::Validation {\n            status: StatusCode::BAD_REQUEST,\n            detail: format!("from ({f}) is after to ({t})"),', '        && f > t\n        && false\n    {\n        return Err(ApiError::Validation {\n            status: StatusCode::BAD_REQUEST,\n            detail: format!("from ({f}) is after to ({t})"),')], API_TEST),
        case('UN42 a symbol with two listings charted from its first', [(AK, '    match all.len() {\n        0 => Err(ApiError::NotFound("stock")),', '    match all.len().min(1) {\n        0 => Err(ApiError::NotFound("stock")),')], API_TEST),
        case('UN43 the exchange asked for ignored', [(AK, '            .is_none_or(|e| s.exchange.eq_ignore_ascii_case(e))', '            .is_none_or(|_| true)')], API_TEST),
        case('UN44 a quote said to be there', [(AK, '        available: false,\n        reason: Some(NO_QUOTES.into()),', '        available: true,\n        reason: Some(NO_QUOTES.into()),')], API_TEST),
        case('UN45 more bars never said', [(AK, '        more: stored.len() > shown,', '        more: false,')], API_TEST),
        # The alerts and the secrets (B43; Doc 10, 10.3 and 10.9).
        case("AL1 the header's alert checks keep a dashboard left open signed in", [(AR, "let username = st.sessions.peek(&session).ok_or(ApiError::AuthRequired)?;\n        Ok(Watching { username })", "let username = st.sessions.touch(&session).ok_or(ApiError::AuthRequired)?;\n        Ok(Watching { username })")], API_TEST),
        case("AL2 an acknowledgement never saved", [(ALR, "let w = a.acknowledged_utc.map(|at| Write::Ack(a.id, at));", "let w: Option<Write> = None;")], API_TEST),
        case("AL3 an alert dropped while the database is away", [(ALR, "Err(crate::backend::BackendError::Unavailable(_)) => return,", "Err(crate::backend::BackendError::Unavailable(_)) => {\n                pending.pop_front();\n            }")], API_TEST),
        case("AL4 the history from before the start never loaded", [(ALR, "seeded = seed(&st).await;", "seeded = true;")], API_TEST),
        case("AL5 a check gone quiet raises nothing", [(ALR, "        CheckState::Stale => (\n            key,\n            true,", "        CheckState::Stale => (\n            key,\n            false,")], API_TEST),
        case("AL6 the market data alert under the check's own name, so its rule isn't found", [(ALR, '        "marketData" => "feed".to_string(),\n', '')], API_TEST),
        case("AL7 a degraded check raises nothing", [(ALR, "let holds = row.state == CheckState::Degraded;", "let holds = false;")], API_TEST),
        case("AL8 a secret stored without the PIN", [(ALR, "    let u = require_pin(&st, &a, req.pin).await?;\n    let before = in_vault(v.clone(), move |v| v.get(name)).await?;\n    let at", "    let _ = &req.pin;\n    let u = crate::routes::current_user(&st, &a).await?;\n    let before = in_vault(v.clone(), move |v| v.get(name)).await?;\n    let at"), (AR, "async fn current_user<B: Backend>", "pub(crate) async fn current_user<B: Backend>")], API_TEST),
        case("AL9 a bot token too short to be one accepted", [(ALR, "&& rest.len() >= 30", "&& rest.len() >= 3")], API_TEST),
        case("AL10 a secret with a space accepted", [(ALR, "value.chars().any(|c| c.is_whitespace() || c.is_control())", "value.chars().any(|c| c.is_control())")], API_TEST),
        case("AL11 a stored secret kept when its audit row fails", [(ALR, "if let Err(e) = st.backend.secret_changed(&u.username, name, true).await {\n        restore(v, name, before).await;", "if let Err(e) = st.backend.secret_changed(&u.username, name, true).await {\n        let _ = (v, before);")], API_TEST),
        case("AL12 no alert when a secret is stored", [(ALR, '    st.alerts\n        .event("security.secret", None, &changed_message(name, true));\n', '')], API_TEST),
        case("AL13 removing a secret that isn't stored said done", [(ALR, '    if before.is_none() {\n        return Err(ApiError::NotFound("stored secret"));\n    }\n', '')], API_TEST),
        case("AL14 a refused value repeated in the refusal", [(ALR, '        detail: m,\n        fields: vec!["value".into()],', '        detail: format!("{m} ({})", value.expose()),\n        fields: vec!["value".into()],')], API_TEST),
        case("AL15 a reset alerted under another key", [(AS, '                st.alerts.event(\n                    "security.user_reset",', '                st.alerts.event(\n                    "security.pin_set",')], API_TEST),
        case("AL16 a set-pin from before the start alerted", [(AS, "if matches!(seen_pin, Some(before) if before != latest) {", "if seen_pin.is_none_or(|before| before != latest) {")], API_TEST),
        case("AL17 a PIN lockout alerted under another key", [(AR, '            st.alerts.event(\n                "security.pin_locked",', '            st.alerts.event(\n                "security.pin_wrong",')], API_TEST),
        case("AL18 slowed sign-ins alerted under another key", [(AR, '            st.alerts.event(\n                "security.sign_in_slowed",', '            st.alerts.event(\n                "security.sign_in",')], API_TEST),
        case("AL19 the same alert saved twice in the database", [(SAL, "IF NOT EXISTS (SELECT 1 FROM ops.AlertLog WHERE AlertId = @P1)", "IF 1 = 1")], ALERT_SQL_TEST),
        case("AL20 a second acknowledgement moves the first one's time", [(SAL, "WHERE AlertId = @P1 AND AcknowledgedUtc IS NULL;", "WHERE AlertId = @P1;")], ALERT_SQL_TEST),
        case("AL21 the oldest alerts loaded instead of the newest", [(SAL, "FROM ops.AlertLog ORDER BY Seq DESC;", "FROM ops.AlertLog ORDER BY Seq;")], ALERT_SQL_TEST),
        case("AL22 a stored secret audited as removed", [(SAL, 'let action = if stored {\n        "SECRET_STORED"', 'let action = if !stored {\n        "SECRET_STORED"')], ALERT_SQL_TEST),
        # Telegram and the halts (B43 part 2).
        case('TG1 commands from any chat count', [(TGS, '    if tg.with(|g| g.chat.as_ref().map(|c| c.chat_id)) != Some(chat_id) {', '    if false {')], TG_TEST, expect='halt_and_status_answer_your_chat_alone'),
        case('TG2 a group connects as the chat', [(TGS, '        && m.chat.kind == "private"\n', '')], TG_TEST, expect='your_chat_connects_with_the_pin'),
        case('TG3 a code that works twice', [(TGS, '                    g.chat_loaded = true;\n                    g.pairing = None;\n                });\n                tracing::warn!(event = "TELEGRAM_CONNECTED"', '                    g.chat_loaded = true;\n                });\n                tracing::warn!(event = "TELEGRAM_CONNECTED"')], TG_TEST, expect='a_code_connects_for_10_minutes_and_not_after'),
        case('TG4 an expired code still connects', [(TGS, '    let pairing = tg.with(|g| {\n        let now = Utc::now();\n        if g.pairing.as_ref().is_some_and(|p| p.expires_utc <= now) {', '    let pairing = tg.with(|g| {\n        let now = Utc::now();\n        if g.pairing.as_ref().is_some_and(|p| p.expires_utc <= now - chrono::Duration::days(1)) {')], TG_TEST, expect='a_code_connects_for_10_minutes_and_not_after'),
        case('TG5 a code without the PIN', [(TGS, '    let u = require_pin(&st, &a, req.pin).await?;\n    let Some(token) = read_token(&st).await else {', '    let _ = req.pin;\n    let u = st.backend.user().await?.ok_or(ApiError::AuthRequired)?;\n    let Some(token) = read_token(&st).await else {')], TG_TEST, expect='your_chat_connects_with_the_pin'),
        case('TG6 the offset not moved past the update handled', [(TGS, 'offset = offset.max(u.update_id + 1);', 'offset = offset.max(u.update_id);')], TG_TEST, expect='halt_on_telegram_stops_virtual_entries_within_one_second'),
        case('TG7 one 409 raises the security alert', [(TGS, '                    _ => {\n                        g.conflict_since = Some(Instant::now());\n                        false\n                    }', '                    _ => {\n                        g.conflict_since = Some(Instant::now());\n                        g.conflict_raised = true;\n                        true\n                    }')], TG_TEST, expect='one_conflict_is_a_restart'),
        case('TG8 the conflict alert raised at every 409', [(TGS, 'Some(t) if t.elapsed() <= CONFLICT_WINDOW && !g.conflict_raised => {', 'Some(t) if t.elapsed() <= CONFLICT_WINDOW => {')], TG_TEST, expect='one_conflict_is_a_restart'),
        case('TG9 no second between messages', [(TGS, 'pub const SEND_GAP: Duration = Duration::from_secs(1);', 'pub const SEND_GAP: Duration = Duration::from_millis(0);')], TG_TEST, expect='alerts_go_out_at_most_one_a_second'),
        case('TG10 waiting alerts sent one by one', [(TGS, '                    text.push_str(t);\n                    ids.push(*id);\n                }', '                    text.push_str(t);\n                    ids.push(*id);\n                    break;\n                }')], TG_TEST, expect='alerts_go_out_at_most_one_a_second'),
        case('TG11 account codes sent to Telegram as they are', [(TGS, '    let message = mask_accounts(&a.message);', '    let message = a.message.clone();')], TG_TEST, expect='alerts_go_out_at_most_one_a_second'),
        case('TG12 no TelegramStatus saved for a sent alert', [(TGS, '                queue.drain(..taken.min(queue.len()));\n                mark(&st, &ids, TelegramStatus::Sent).await;', '                queue.drain(..taken.min(queue.len()));')], TG_TEST, expect='alerts_go_out_at_most_one_a_second'),
        case('TG13 a refused alert tried again for ever', [(TGS, 'fn transient(e: &TgError) -> bool {\n    matches!(e, TgError::Network(_) | TgError::RetryAfter(_))', 'fn transient(e: &TgError) -> bool {\n    matches!(e, TgError::Network(_) | TgError::RetryAfter(_) | TgError::Api { .. })')], TG_TEST, expect='alerts_go_out_at_most_one_a_second'),
        case('TG14 alerts sent with no chat connected wait for ever', [(TGS, '                    if loaded || bot.is_none() {', '                    if bot.is_none() {')], TG_TEST, expect='without_a_chat_alerts_stay_on_the_dashboard'),
        case("TG15 a refused token's alert kept once Telegram takes it", [(TGS, '                        g.problem = None;\n                    });\n                    st.alerts.condition(REFUSED_KEY, None, false, "");', '                        g.problem = None;\n                    });')], TG_TEST, expect='a_refused_token_is_an_alert'),
        case('TG16 the token logged through a Debug that shows it', [(TGS, '            tg.with(|g| {\n                g.bot = Some(bot);', '            tracing::debug!(?bot, "a new Telegram client");\n            tg.with(|g| {\n                g.bot = Some(bot);'), (NTG, '        write!(f, "Bot {{ base: {:?}, token: *** }}", self.base)', '        write!(f, "Bot {{ base: {:?}, token: {} }}", self.base, self.token.expose())')], TG_TEST, expect='the token was logged'),
        case('TG17 disconnecting without the PIN', [(TGS, '    let u = require_pin(&st, &a, req.pin).await?;\n    let tg = &st.telegram;\n    let Some(chat) = tg.chat() else {', '    let _ = req.pin;\n    let u = st.backend.user().await?.ok_or(ApiError::AuthRequired)?;\n    let tg = &st.telegram;\n    let Some(chat) = tg.chat() else {')], TG_TEST, expect='your_chat_connects_with_the_pin'),
        case('TG18 /halt halts Virtual only', [(TGS, '        None | Some("all") => Some(Scope::All),', '        None | Some("all") => Some(Scope::Env(HealthEnv::Virtual)),')], TG_TEST, expect='a_command_is_read_without_the_bot_s_name_and_in_any_case'),
        case('HA1 a halt that takes the PIN', [(AH, '    halt(\n        &st,\n        scope_of(req.scope),\n        Actor::User,\n        reason,\n        &a.username,\n        "dashboard",\n    )\n    .await;', '    if require_pin(&st, &a, None).await.is_ok() {\n        halt(&st, scope_of(req.scope), Actor::User, reason, &a.username, "dashboard").await;\n    }')], TG_TEST, expect='halting_needs_a_session_but_no_pin'),
        case('HA2 a resume without the PIN', [(AH, '    let u = require_pin(&st, &a, req.pin).await?;\n    let scope = scope_of(req.scope);', '    let _ = req.pin;\n    let u = st.backend.user().await?.ok_or(ApiError::AuthRequired)?;\n    let scope = scope_of(req.scope);')], TG_TEST, expect='resuming_takes_the_pin'),
        case('HA3 a resume saved before the halts waiting', [(AH, '    flush(&st).await;\n    if !st.halts.saved() {\n        return Err(ApiError::DbUnavailable);\n    }\n', '')], TG_TEST, expect='saved_before_any_resume'),
        case('HA4 older rows overwrite a halt since the start', [(AH, '            if !g.touched.contains(&r.scope) {', '            if true {')], TG_TEST, expect='what_happened_since_wins'),
        case('HA5 a halt dropped while the database is away', [(AH, '            Err(BackendError::Unavailable(_)) => return,', '            Err(BackendError::Unavailable(_)) => {}')], TG_TEST, expect='the_database_away'),
        case("HA6 a halted environment's entries gate left open", [(AH, '            g.entries.open = false;\n', '')], TG_TEST, expect='the_health_page_shows_a_halted_environment'),
        case('HA7 halting a halted scope writes it again', [(AH, '        if st.halts.current().get(scope).is_some() {\n            return g.pending.is_empty();\n        }\n', '')], TG_TEST, expect='applies_at_once'),
        case("HA8 a resume of a scope that isn't halted written anyway", [(AH, '    if st.halts.current().get(scope).is_none() {\n        return Ok(Json(view(&st.halts.current(), true)));\n    }\n', '')], TG_TEST, expect='resuming_takes_the_pin_and_lifts_that_scope_alone'),
        case("SH1 a halt's audit row without the halt's id", [(SHS, "@EntityType = 'TradingHalt', @EntityId = @id,", "@EntityType = 'TradingHalt', @EntityId = NULL,")], HALT_SQL_TEST, expect='halts_and_the_telegram_chat_on_real_rows'),
        case('SH2 disconnecting forgets every other setting', [(SHS, "JSON_MODIFY(ISNULL(@old, N'{}'), '$.telegram', NULL)", "N'{}'")], HALT_SQL_TEST, expect='halts_and_the_telegram_chat_on_real_rows'),
        case("SH3 a halt for ALL audited as Virtual's", [(SHS, "DECLARE @env VARCHAR(7) = CASE WHEN @P1 = 'ALL' THEN NULL ELSE @P1 END;", "DECLARE @env VARCHAR(7) = CASE WHEN @P1 = 'ALL' THEN 'VIRTUAL' ELSE @P1 END;")], HALT_SQL_TEST, expect='halts_and_the_telegram_chat_on_real_rows'),
        case("SH4 a sent alert's status not saved in ops.AlertLog", [(SHS, 'SET TelegramStatus = @P2 WHERE AlertId = @P1 AND TelegramStatus IS NULL;', 'SET TelegramStatus = @P2 WHERE AlertId = @P1 AND TelegramStatus IS NOT NULL;')], HALT_SQL_TEST, expect='halts_and_the_telegram_chat_on_real_rows'),
        # The heartbeat (B43 part 3; NOT-2): at once, every interval, /fail only for real suspensions in market hours.
        case('HB1 storing the URL waits for the next interval', [(AHB, '        self.wake.notify_one();\n', '')], WATCH_TEST, expect='storing_the_url_pings_at_once'),
        case('HB2 /fail as soon as entries are suspended', [(AHB, '            .filter(|(_, (since, _))| now.duration_since(*since) >= after)', '            .filter(|_| true)')], WATCH_TEST, expect='entries_suspended_long_enough'),
        case('HB3 /fail out of market hours', [(AHB, '                    let why: Vec<String> = if (hb.market_open)(utc) {', '                    let why: Vec<String> = if true {')], WATCH_TEST, expect='entries_suspended_long_enough'),
        case('HB4 a check nobody reports counted as a suspension', [(AST, '                    .filter(|(_, w)| *w != Why::Missing)', '                    .filter(|_| true)')], WATCH_TEST, expect='a_halt_a_check_nobody_reports'),
        case('HB5 every environment watched, in use or not', [(AHB, '        for env in &hb.envs {', '        for env in &[HealthEnv::Virtual, HealthEnv::Paper, HealthEnv::Live] {')], WATCH_TEST, expect='a_halt_a_check_nobody_reports'),
        case('HB6 account codes in the /fail ping', [(AHB, '                            .map(|w| crate::telegram::mask_accounts(w))', '                            .map(String::clone)')], WATCH_TEST, expect='a_halt_a_check_nobody_reports'),
        case("HB7 a check healthchecks.io doesn't know waits for 3 misses", [(AHB, '                    let warn = matches!(r, Err(PingError::UnknownCheck)) || misses >= MISSES;', '                    let warn = misses >= MISSES;')], WATCH_TEST, expect='a_check_healthchecks_io_doesnt_know'),
        case('HB8 one miss warns', [(AHB, '                    let warn = matches!(r, Err(PingError::UnknownCheck)) || misses >= MISSES;', '                    let warn = matches!(r, Err(PingError::UnknownCheck)) || misses >= 1;')], WATCH_TEST, expect='a_check_healthchecks_io_doesnt_know'),
        case('HB9 the ping URL logged with a miss', [(AHB, 'tracing::warn!(event = "HEARTBEAT_MISSED", detail = %e, misses,', 'tracing::warn!(event = "HEARTBEAT_MISSED", detail = %e, url = %url.expose(), misses,')], WATCH_TEST, expect='the ping URL was logged'),
        case('HB10 a removed URL still shown as set up', [(AHB, '                    *hb.view.lock().unwrap() = HeartbeatView::default();\n', '')], WATCH_TEST, expect='removing the URL shows at once'),
        case("HB11 the /fail ping doesn't say why", [(AHB, '                        why.join("\\n")', '                        String::from("failing")')], WATCH_TEST, expect='entries_suspended_long_enough'),
        case('HB12 a failure pinged as a plain ping', [(AHB, 'let r = pinger.ping(&hb.route(url.expose(), failing), &body).await;', 'let r = pinger.ping(&hb.route(url.expose(), false), &body).await;')], WATCH_TEST, expect='entries_suspended_long_enough'),
        # The backup alert (B43 part 3; Doc 11, 11.10 and its check 9).
        case('BK1 one failed copy alerts at once', [(ABK, '                    Some(since) if now - since >= w.fail_after => {', '                    Some(since) => {')], WATCH_TEST, expect='check_9'),
        case("BK2 a copy that stopped running isn't an alert", [(ABK, '                    _ if age > w.stale => Some(format!(', '                    _ if false => Some(format!(')], WATCH_TEST, expect='a_copy_that_stopped_running'),
        case("BK3 a good copy doesn't end the run of failures", [(ABK, '                if s.ok {\n                    self.failing_since = None;\n                } else if', '                if s.ok {\n                } else if')], WATCH_TEST, expect='check_9'),
        case('BK4 a missing file alerts as the service starts', [(ABK, '                let problem = (now - self.started > w.stale).then(|| {', '                let problem = true.then(|| {')], WATCH_TEST, expect='a_copy_that_stopped_running'),
        case('BK5 a status file of another version read anyway', [(ABK, '    if s.version != 1 {', '    if s.version > 2 {')], WATCH_TEST, expect='a_copy_that_stopped_running'),
        case("BK6 more of the copy's errors repeated", [(ABK, 'pub const MAX_ERRORS_SHOWN: usize = 3;', 'pub const MAX_ERRORS_SHOWN: usize = 5;')], WATCH_TEST, expect='check_9'),
        case('BK7 the backup alert never raised', [(ABK, '            .condition(ALERT_KEY, None, holds, v.problem.as_deref().unwrap_or(""));', '            .condition(ALERT_KEY, None, false, v.problem.as_deref().unwrap_or(""));')], WATCH_TEST, expect='check_9'),
        # Low disk (B43 part 3; Doc 10, 10.5 and 10.9): disk_low, on Telegram, not the dashboard-only warning.
        case('DL1 low disk only a dashboard warning', [(AAL, '        CheckState::Degraded if row.key == "disk" => (', '        CheckState::Degraded if row.key == "nothing" => (')], WATCH_TEST, expect='a_disk_under_15_percent'),
        # The backup monitor (B46; Doc 10, 10.8): msdb's backups, the suspect pages and the certificate.
        case('BM1 a log backup 35 minutes old alerts', [(ABK, '        Some(m) if m <= LOG_MAX_MINUTES => {}', '        Some(m) if m < LOG_MAX_MINUTES => {}')], WATCH_TEST, expect='the_monitor_is_quiet'),
        case("BM2 master's and msdb's full backups not checked", [(ABK, '    for db in [database, "master", "msdb"] {', '    for db in [database] {')], WATCH_TEST, expect='the_monitor_is_quiet'),
        case('BM3 suspect pages ignored', [(ABK, '    if r.suspect_pages > 0 {', '    if r.suspect_pages > 2 {')], WATCH_TEST, expect='the_monitor_is_quiet'),
        case('BM4 a key never exported not named', [(ABK, '            if !c.exported {', '            if false {')], WATCH_TEST, expect='the_certificate_missing'),
        case('BM5 before the first log backup, an alert', [(ABK, '    match log.or(full) {', '    match log {')], WATCH_TEST, expect='before_the_first_log_backup'),
        case("BM6 a database that's down raises the backup alert too", [(ABK, '            Err(crate::backend::BackendError::Unavailable(_)) => {', '            Err(crate::backend::BackendError::Unavailable(_)) if false => {')], WATCH_TEST, expect='the_backup_monitor_raises_the_alert'),
        case('BM7 the monitor never raises the alert', [(ABK, '            MONITOR_ALERT_KEY,\n            None,\n            holds,', '            MONITOR_ALERT_KEY,\n            None,\n            false,')], WATCH_TEST, expect='the_backup_monitor_raises_the_alert'),
        # Live arming (B44; criterion 9) and whether the service can read each secret (Doc 11's check 1).
        case('AM1 ARM LIVE not checked', [(AAR, '    if !ops::arming::confirmed(&req.confirm) {', '    if false {')], ARM_TEST, expect='arming_takes_a_session_arm_live_typed_exactly_and_the_pin'),
        case('AM2 the PIN checked before ARM LIVE', [(AAR, '    if !ops::arming::confirmed(&req.confirm) {\n        return Err(ApiError::fields(\n            format!("type {} exactly to arm Live", ops::arming::CONFIRM),\n            vec!["confirm".into()],\n        ));\n    }\n    let u = require_pin(&st, &a, req.pin).await?;', '    let u = require_pin(&st, &a, req.pin).await?;\n    if !ops::arming::confirmed(&req.confirm) {\n        return Err(ApiError::fields(\n            format!("type {} exactly to arm Live", ops::arming::CONFIRM),\n            vec!["confirm".into()],\n        ));\n    }')], ARM_TEST, expect='arming_takes_a_session_arm_live_typed_exactly_and_the_pin'),
        case('AM3 an arming saved before the disarms waiting', [(AAR, '    flush(&st).await;\n    if !st.arming.saved() {\n        return Err(ApiError::DbUnavailable);\n    }\n', '')], ARM_TEST, expect='saved_before_the_next_arming'),
        case('AM4 a disarm dropped while the database is away', [(AAR, '            Err(BackendError::Unavailable(_)) => return,', '            Err(BackendError::Unavailable(_)) => {}')], ARM_TEST, expect='disarming_applies_with_the_database_away'),
        case("AM5 Live's entries gate open while disarmed", [(AAR, '            g.entries.open = false;\n            g.entries.reasons.push(NOT_ARMED.to_string());\n', '')], ARM_TEST, expect='the_live_entries_gate_is_closed_until_live_is_armed'),
        case('AM6 5:00 PM never disarms', [(AAR, '        if expired {', '        if false {')], ARM_TEST, expect='after_five_pm'),
        case("AM7 5:00 PM's disarm written as yours", [(AAR, '            disarm(&st, Actor::System, "", Disarm::FivePm).await;', '            disarm(&st, Actor::User, "", Disarm::FivePm).await;')], ARM_TEST, expect='after_five_pm'),
        case('AM8 a start comes back armed', [(AAR, '        let (tx, _) = watch::channel(Arming::disarmed());', '        let (tx, _) = watch::channel({\n            let mut a = Arming::disarmed();\n            a.arm("restart", clock());\n            a\n        });')], ARM_TEST, expect='comes_back_disarmed'),
        case("AM9 the view says armed after 5:00 PM", [(AAR, '    let armed = a.armed(now);', '    let armed = a.armed(now).or(a.expired(now));')], ARM_TEST, expect='after_five_pm'),
        case('AM10 arming without its audit row', [(AAR, '    st.backend\n        .record_arming(&ArmingWrite {\n            armed: true,', '    let _ = st.backend;\n    let _ = (ArmingWrite {\n            armed: true,'), (AAR, '            reason: "",\n        })\n        .await?;', '            reason: "",\n        });')], ARM_TEST, expect='arming_takes_a_session_arm_live_typed_exactly_and_the_pin'),
        case("AS1 a secret the service can't read shown as readable", [(ALR, '        readable: found.map(|(_, _, r)| *r),', '        readable: found.map(|_| true),')], ARM_TEST, expect='settings_says_whether_the_service_can_still_read_each_secret'),
        case('AS2 readable said of a secret not stored', [(ALR, '        readable: found.map(|(_, _, r)| *r),', '        readable: Some(found.is_some_and(|(_, _, r)| *r)),')], ARM_TEST, expect='never_shown_again'),
        case("AS3 a secret that can't be read shown as not stored", [(ALR, '                        (name, at, readable)\n', '                        (name, if readable { at } else { String::new() }, readable)\n')], ARM_TEST, expect='settings_says_whether_the_service_can_still_read_each_secret'),
        # The Live desk (B44): every Live order between the risk check and the stand-in broker.
        case("EL1 the caller's word that Live is armed", [(ELV, '        account.live_armed = self.armed(now);\n', '')], ARM_TEST, expect='criterion_9'),
        case('EL2 exits refused while disarmed', [(ELV, '            return Err(Refused::Risk(rule));\n        }\n        self.actor.place(intent).await.map_err(Refused::Place)\n    }\n}', '            return Err(Refused::Risk(rule));\n        }\n        if !self.armed(Utc::now()) {\n            return Err(Refused::Risk(NOT_ARMED));\n        }\n        self.actor.place(intent).await.map_err(Refused::Place)\n    }\n}')], ARM_TEST, expect='criterion_9'),
        case('EL3 an entry sent as an exit', [(ELV, '        if purpose == Purpose::Entry {\n            return Err(Refused::WrongPurpose(purpose));', '        if purpose == Purpose::Entry && false {\n            return Err(Refused::WrongPurpose(purpose));')], ARM_TEST, expect='criterion_9'),
        case("EL4 an approval of fewer shares sent anyway", [(ELV, '            risk::Decision::Approve { qty, .. } if qty < intent.spec.qty() => {', '            risk::Decision::Approve { qty, .. } if qty < intent.spec.qty() && false => {')], ARM_TEST, same="risk::run approves the quantity it is given, and the desk gives it the intent's, so the branch can't be taken until a rule sizes down"),
        # The scanner list, earnings dates and corporate actions (B52).
        case("SC1 an approval from the list past the universe cap", [(AB, "            if can_monitor\n                && let Some(cap) = universe_full(m, s.stock.instrument_id, s.trading_date)", "            if false\n                && let Some(cap) = universe_full(m, s.stock.instrument_id, s.trading_date)")], API_TEST),
        case("SC2 a past day's suggestion approved", [(AB, "            if s.trading_date < crate::review::session_date(t) {\n                return Ok(Decided::PastDay);", "            if false {\n                return Ok(Decided::PastDay);")], API_TEST),
        case("SC3 an earnings date entered for a past day", [(AB, "            if date < crate::review::session_date(t) {\n                return Ok(EarningsChange::PastDay);", "            if false {\n                return Ok(EarningsChange::PastDay);")], API_TEST),
        case("SC4 a universe cap of 0 saved", [(ASC, "    if !(1..=MAX_CAP).contains(&req.universe_cap) {", "    if !(0..=MAX_CAP).contains(&req.universe_cap) {")], API_TEST),
        case("SC5 the universe cap's change not audited", [(ASC, '                "UNIVERSE_CAP_CHANGED",\n', '                "SCANNER_SETTINGS_CHANGED",\n')], API_TEST),
        case("SC6 a split ratio of 1 accepted", [(ASC, "                Some(r) if r <= Decimal::ZERO || r == Decimal::ONE => p.push((", "                Some(r) if r <= Decimal::ZERO => p.push((")], API_TEST),
        case("SC7 a dividend in another currency accepted", [(ASC, '            if !matches!(currency.as_deref(), Some("USD" | "CAD")) {', '            if currency.is_none() {')], API_TEST),
        case("SC8 the cap not checked on SQL Server's approvals from the list", [(SSCAN, "         DECLARE @capday DATE = @day;\n         {cap}\n", "         DECLARE @capday DATE = @day;\n")], SCAN_SQL_TEST),
        case("SC9 a past day's suggestion approved on SQL Server", [(SSCAN, "         IF @day < {today} THROW {PAST_DAY}, 'That day has passed.', 1;\n         IF NOT EXISTS (SELECT 1 FROM trd.Bot WHERE BotId = @bot AND Env = @P2)", "         IF @day < DATEADD(DAY, -3650, {today}) THROW {PAST_DAY}, 'That day has passed.', 1;\n         IF NOT EXISTS (SELECT 1 FROM trd.Bot WHERE BotId = @bot AND Env = @P2)")], SCAN_SQL_TEST),
    ],
    "notify": [
        # The alert center (B43; Doc 10, 10.9): what needs you, what reaches Telegram, and what the history keeps.
        case("N1 a condition that holds forgotten, so it is raised again each time", [(NT, "                g.holding.insert(key.to_string(), a.id);\n", "")], NOTIFY_TEST),
        case("N2 a security event never sent to Telegram", [(NT, "        if rule.telegram_after_ms.is_some() {", "        if false {")], NOTIFY_TEST),
        case("N3 a second acknowledgement moves the time", [(NT, "        if a.acknowledged_utc.is_some() {\n            return Some(a.clone());\n        }\n", "")], NOTIFY_TEST),
        case("N4 an acknowledged condition taken off the list while it holds", [(NT, "Kind::Condition => !self.earlier && self.cleared_utc.is_none(),", "Kind::Condition => !self.earlier && self.cleared_utc.is_none() && self.acknowledged_utc.is_none(),")], NOTIFY_TEST),
        case("N5 the list by time only", [(NT, "            rank(b.severity)\n                .cmp(&rank(a.severity))\n                .then(b.raised_utc.cmp(&a.raised_utc))", "            b.raised_utc\n                .cmp(&a.raised_utc)\n                .then(rank(a.severity).cmp(&rank(a.severity)))")], NOTIFY_TEST),
        case("N6 the history drops an alert that needs you", [(NT, "            // The oldest that no longer needs you goes; with every one active, the list grows instead.\n            match self.recent.iter().rposition(|a| !a.is_active()) {", "            // The oldest that no longer needs you goes; with every one active, the list grows instead.\n            match self.recent.iter().rposition(|_| true) {")], NOTIFY_TEST),
        case("N7 a condition from before the restart still said to need you", [(NT, "            if a.kind == Kind::Condition {\n                a.earlier = true;\n            }\n", "")], NOTIFY_TEST),
        case("N8 the alerts from before the restart put first", [(NT, "            g.recent.push_back(a);", "            g.recent.push_front(a);")], NOTIFY_TEST),
        case("N9 a condition clearing not passed on", [(NT, "                if let Some(a) = &cleared {\n                    g.send(Change::Cleared(a.clone()));\n                }\n", "")], NOTIFY_TEST),
        case("N10 Telegram never told a condition cleared", [(NT, "                g.telegram(notices, cleared.as_ref());", "                g.telegram(notices, None);")], NOTIFY_TEST),
        case("N11 a long message kept whole", [(NT, "        message: clip(message),", "        message: message.to_string(),")], NOTIFY_TEST),
        case("N12 a condition's new text kept whole", [(NT, "                let text = clip(message);", "                let text = message.to_string();")], NOTIFY_TEST),
        case("N13 a condition's new text ignored", [(NT, "                    a.message = text;", "                    let _ = text;")], NOTIFY_TEST),
        case("N14 an alert loaded twice after a restart", [(NT, "            if g.find(a.id).is_some() {\n                continue;\n            }\n", "")], NOTIFY_TEST),
        case("N15 the kind the database gives trusted over the key's", [(NT, "            a.kind = kind_of(&a.key);\n", "")], NOTIFY_TEST),
        # The Bot API client (B43 part 2): the token never leaves in a message or a Debug.
        case('TN1 an error that keeps the URL with the token', [(NTG, '    let e = e.without_url();\n', '')], NOTIFY_TEST, expect='an_error_after_connecting_never_holds_the_token_either'),
        case("TN2 the bot's Debug shows the token", [(NTG, '        write!(f, "Bot {{ base: {:?}, token: *** }}", self.base)', '        write!(f, "Bot {{ base: {:?}, token: {} }}", self.base, self.token.expose())')], NOTIFY_TEST, expect='the_token_never_prints'),
        # The healthchecks.io client (B43 part 3): its answers, and the URL never in an error.
        case('NH1 a ping error that keeps the URL', [(NHB, '    let e = e.without_url();\n', '')], NOTIFY_TEST, expect='an_error_never_holds_the_url'),
        case("NH2 a check healthchecks.io doesn't know read as a refusal", [(NHB, '            404 => Err(PingError::UnknownCheck),', '            404 => Err(PingError::Refused(404)),')], NOTIFY_TEST, expect='a_ping_posts_its_body'),
        case('NH3 a long body sent whole', [(NHB, '        let body: String = body.chars().take(MAX_BODY).collect();', '        let body: String = body.to_string();')], NOTIFY_TEST, expect='a_long_body_is_cut'),
        case('NH4 /fail not added', [(NHB, '        format!("{url}/fail")', '        url.to_string()')], NOTIFY_TEST, expect='a_failure_goes_to_the_same_url'),
    ],
    "tradingd": [
        case("S1 a DPAPI failure logged as info", [(TD, 'error!(event, scope = w.scope.as_str(), detail = %detail, "DPAPI self-test failed")', 'info!(event, scope = w.scope.as_str(), detail = %detail, "DPAPI self-test failed")')], TRADINGD_TEST),
        case("S2 the self-test result never recorded", [(TD, '        (\n            event,\n            json!({ "scope": w.scope.as_str(), "detail": detail }).to_string(),\n        ),\n', "")], TRADINGD_TEST),
        case("S3 a mismatched schema retried instead of refused", [(TD, "            return Err(End::Refused(m));", "            return Err(End::Failed(StoreError::Refused(m)));")], TRADINGD_TEST),
        case("S4 the schema check skipped", [(TD, "store::migrate::verify(&mut c, files)", "async { Ok::<(), StoreError>(()) }")], TRADINGD_TEST),
        case("S5 a stop waits on the connection attempt", [(TD, "let mut c = step(stop, Duration::MAX, store::connect(&w.database)).await?;", "let mut c = store::connect(&w.database).await.map_err(End::Failed)?;")], TRADINGD_TEST),
        case("S6 every failed attempt logged", [(TD, ".is_none_or(|t| t.elapsed() >= UNAVAILABLE_LOG_EVERY)", ".is_none_or(|t| t.elapsed() >= Duration::ZERO)")], TRADINGD_TEST),
        case("S7 a slow heartbeat still reported OK", [(TD, "Some(t) if t > SLOW_BEAT => (", "Some(t) if t > SLOW_BEAT && false => (")], TRADINGD_TEST),
        case("S8 a stop not recorded", [(TD, '        tables::record_event(c, "SERVICE_STOPPED", None, None),', "        async { Ok::<(), StoreError>(()) },")], TRADINGD_TEST),
        case("S9 an empty db folder not refused at once", [(TD, "Ok(f) if !f.is_empty() => f,", "Ok(f) if !f.is_empty() || true => f,")], TRADINGD_TEST),
        case("S10 a stop seen where there is none", [(TD, "let _ = stop.wait_for(|s| *s).await;", "let _ = stop.wait_for(|s| !*s).await;")], TRADINGD_TEST),
        case("S11 the version line drops the commit", [(TD, '"tradingd {} (commit {}, features: none)",', '"tradingd {} (build {}, features: none)",')], TRADINGD_TEST),
        case("S12 heartbeats written as another component", [(TD, 'pub const COMPONENT: &str = "tradingd";', 'pub const COMPONENT: &str = "tradingd-svc";')], TRADINGD_TEST),
        case("S13 the version line ignores the release's commit", [(TD, 'option_env!("TRADING_COMMIT").unwrap_or("dev")', '"dev"')],
             ["cargo", "test", "-q", "-p", "tradingd", "--test", "service", "version"], env=STAMP),
        # A stop during a heartbeat (found in B24).
        case("S14 a stop cuts off the heartbeat in flight", [(TD, "finished: matches!(tokio::time::timeout(STOP_BEAT_GRACE, &mut beat).await, Ok(Ok(Ok(_)))),", "finished: false,")], TRADINGD_TEST),
        case("S15 a stop waits as long as the heartbeat takes", [(TD, "tokio::time::timeout(STOP_BEAT_GRACE, &mut beat)", "tokio::time::timeout(Duration::from_secs(30), &mut beat)")], TRADINGD_TEST),
        # The API in the service (B40).
        case("S16 the API never started", [(TD, "        Some(a) => Some(ApiServer::start(a, &w.database, monitor.clone()).await?),", "        Some(_) => None::<ApiServer>,")], TRADINGD_TEST),
        case("S17 a taken port not refused", [(TD, "                return Err(Refusal::Listen(m));", "                return Err(Refusal::Install(m));")], TRADINGD_TEST),
        case("S18 the API left running after a stop", [(TD, "    if let Some(server) = server {\n        server.stop().await;\n    }\n", "    std::mem::forget(server);\n")], TRADINGD_TEST),
        case("S19 the API without the Host allowlist", [(TD, "api::router(state.clone(), true)", "api::router(state.clone(), false)")], TRADINGD_TEST),
        case("S20 a good heartbeat reported as degraded", [(TD, "            _ => ops::health::Status::Healthy,\n", "            _ => ops::health::Status::Degraded(\"planted\".into()),\n")], TRADINGD_TEST),
        # The Disk check in the service, and the heartbeat's environments (B43 part 3).
        case('TDK1 an unreadable disk stops the check', [(TD, '            Ok(Err(e)) if e.kind() == std::io::ErrorKind::Unsupported => {', '            Ok(Err(e)) if e.kind() != std::io::ErrorKind::Unsupported => {')], DISK_TEST, expect='the_disk_check_follows'),
        case('TDK2 a disk nothing measures checked forever', [(TD, '"the Disk check isn\'t measured here");\n                return;\n', '"the Disk check isn\'t measured here");\n')], DISK_TEST, expect='where_nothing_measures'),
        case('TDK3 an unreadable disk only degraded', [(TD, '                    ops::health::Status::Down(format!(\n                        "the free space on {}\'s disk', '                    ops::health::Status::Degraded(format!(\n                        "the free space on {}\'s disk')], DISK_TEST, expect='the_disk_check_follows'),
        case("TDK4 Paper's Gateway setting read as Live's", [(TD, '    if config.ibkr.paper.enabled {', '    if config.ibkr.live.enabled {')], DISK_TEST, expect='the_heartbeat_watches_virtual'),
        # The backups the service watches (B46).
        case("TDB1 no backup monitor without a copy off the PC", [(TD, "        None => api::backups::Backups::default(),\n    };\n    watched.monitoring(&config.database.database)", "        None => return api::backups::Backups::default(),\n    };\n    watched.monitoring(&config.database.database)")], DISK_TEST, expect='the_backups_are_watched'),
        # The engine's call records as ai.[Call] rows (B53).
        case("TA1 the request id not saved", [(TDAI, "        provider_request_id: ex.and_then(|x| x.request_id.clone()),", "        provider_request_id: None,")], TRADINGD_LIB),
        case("TA2 a blank trigger saved as an empty string", [(TDAI, "        trigger_note: (!rec.trigger.is_empty()).then(|| rec.trigger.clone()),", "        trigger_note: Some(rec.trigger.clone()),")], TRADINGD_LIB),
        case("TA3 a call's row ends when it began", [(TDAI, "            f.max(rec.at + took)", "            f.max(rec.at)")], TRADINGD_LIB),
        # The Virtual day (B54).
        case("TD2 the AI calls' rows dropped", [(TDD, "                store.save_call(&call_row(c, id, bot_id, ENV)).await", "                Ok::<(), String>(()).map(|()| drop(call_row(c, id, bot_id, ENV)))")], DAY_TEST, expect="a_whole_virtual_day"),
        case("TD3 a row the database refused dropped instead of kept", [(TDD, "                        \"the Virtual day's rows wait for the database\"\n                    );\n                }\n                return;", "                        \"the Virtual day's rows wait for the database\"\n                    );\n                }\n                pending.pop_front();\n                return;")], DAY_TEST, expect="the Suspended state was saved"),
        case("TD4 no new connection after the Gateway's session ends", [(TDD, "        let Some(why) = why else { return };", "        let Some(why) = why.filter(|_| false) else { return };")], DAY_TEST, expect="a_whole_virtual_day"),
        case("TD5 entries sized before the first USD.CAD quote", [(TDD, "HubEvent::Health(Status::Healthy) if !self.fx_seen => Some(Input::Report(", "HubEvent::Health(Status::Healthy) if !self.fx_seen && false => Some(Input::Report(")], TRADINGD_LIB, expect="usd_cad_is_the_rate"),
        case("TD6 a stock's missing daily bars never fetched from IBKR", [(TDD, "    let Some(feed) = feed else {\n        return Ok((h, false, false));", "    let Some(feed) = feed.filter(|_| false) else {\n        return Ok((h, false, false));")], DAY_TEST, expect="a_whole_virtual_day"),
        case("TD7 the events missed before a start alerted one by one", [(TDD, "                match missed_before(a, started) {", "                match None::<String> {")], DAY_SERVICE_TEST, expect="with_virtual_turned_on"),
        case("TD8 the scanner never run", [(TDD, "            if scanned != Some(day) && t >= p.scanner && t < p.hold_or_exit {", "            if scanned != Some(day) && t >= p.scanner && t < p.scanner {")], DAY_TEST, expect="a_whole_virtual_day"),
        case("TD9 the day started without [virtual]", [(TD, "    if !config.virtual_day.enabled {\n        return None;", "    if config.virtual_day.enabled && false {\n        return None;")], TRADINGD_LIB, expect="the_virtual_day_runs_only_when_turned_on"),
        case("TD10 another bot's approvals read", [(TDS, "            .filter(|e| e.bot_id == bot)", "            .filter(|e| e.bot_id == bot || bot != 0)")], DAY_SQL_TEST, expect="the_virtual_day_reads_and_writes"),
    ],
    "tradingctl": [
        # The user commands (B12): how they ask, what they check, and what they store.
        case("T1 a new password or PIN asked for with a visible prompt", [(CU, '.hidden(&format!("New {what}, {rule} (not shown as you type): "))', '.visible(&format!("New {what}, {rule} (not shown as you type): ")).map(Secret::new)')], TRADINGCTL_TEST),
        case("T2 the second entry asked for with a visible prompt", [(CU, '.hidden(&format!("The same {what} again: "))', '.visible(&format!("The same {what} again: ")).map(Secret::new)')], TRADINGCTL_TEST),
        case("T3 the two entries not compared", [(CU, "if again.expose() != first.expose() {", "if again.expose() != first.expose() && false {")], TRADINGCTL_TEST),
        case("T4 the password rules skipped", [(CU, "        passwords::check_password,\n", "        |_: &Secret| Ok(()),\n")], TRADINGCTL_TEST),
        case("T5 the new PIN may equal the new password", [(CU, "let pin = ask_pin(t, |pin| passwords::check_pin_differs(&password, pin))?;", "let pin = ask_pin(t, |_| Ok(()))?;")], TRADINGCTL_TEST),
        case("T6 set-pin takes the password as the PIN", [(CU, "passwords::check_pin_differs_from_hash(pin, &user.password_hash)", "Ok(())")], TRADINGCTL_TEST),
        case("T7 the password's hash stored as the PIN's", [(CU, "Ok((passwords::hash(&password)?, passwords::hash(&pin)?))", "Ok((passwords::hash(&password)?, passwords::hash(&password)?))")], TRADINGCTL_TEST),
        case("T8 create asks before checking for a user", [(CU, "if let Some(u) = tables::users(c).await?.first() {", "if let Some(u) = tables::users(c).await?.first().filter(|_| false) {")], TRADINGCTL_TEST),
        case("T9 a fourth try", [(CU, "pub const TRIES: usize = 3;", "pub const TRIES: usize = 4;")], TRADINGCTL_TEST),
        case("T10 no console needed", [(CT, "if !io::stdin().is_terminal() {", "if io::stdin().is_terminal() && false {")], TRADINGCTL_TEST),
        case("T11 spaces kept around the username", [(CU, "let name = typed.trim();", "let name = typed.as_str();")], TRADINGCTL_TEST),
        case("T12 a refused value shown with its reason", [(CU, "            t.say(&e.to_string());\n            continue;", "            t.say(&format!(\"{e} ({})\", first.expose()));\n            continue;")], TRADINGCTL_TEST),
        case("T13 the console shows what is typed", [(CT, "rpassword::prompt_password(prompt).map(Secret::new)", "rpassword::prompt_password_with_config(prompt, rpassword::ConfigBuilder::new().password_feedback_partial_mask('*', 128).build()).map(Secret::new)")], TRADINGCTL_TEST),
        case("T14 the console reads hidden answers with echo on", [(CT, "rpassword::prompt_password(prompt).map(Secret::new)", "{ let _ = rpassword::read_password; self.visible(prompt).map(Secret::new) }")], TRADINGCTL_TEST),
        case("T15 reset keeps the old PIN", [(CU, "tables::reset_user(c, &password_hash, &pin_hash)", "tables::reset_user(c, &password_hash, &user.pin_hash)")], TRADINGCTL_TEST),
        # Its build stamp (B11).
        case("T16 the version line ignores the release's commit", [(CL, 'option_env!("TRADING_COMMIT").unwrap_or("dev")', '"dev"')],
             ["cargo", "test", "-q", "-p", "tradingctl", "--test", "cli", "version"], env=STAMP),
        # The backup key, the restore and the copy-only backup (B46), on the test server.
        case("TB1 init-key asks for a password before checking for the files", [(CB, "    if !present.is_empty() {", "    if false {")], BACKUP_SQL_TEST, env=THROWAWAY, expect="init_key_writes_both_files"),
        case("TB2 the key password shown", [(CB, 't.say(&format!("Wrote {f}"));', 't.say(&format!("Wrote {f} with {}", password.expose()));')], BACKUP_SQL_TEST, env=THROWAWAY, expect="a password was shown"),
        case("TB3 the restore runs on any answer", [(CB, "    if typed.trim() != db {", "    if typed.trim() == \"never\" {")], BACKUP_SQL_TEST, env=THROWAWAY, expect="restore_to_latest_brings_back"),
        case("TB4 no copy-only backup before a migration", [(CB, "    if pending == 0 {", "    if pending > 0 {")], BACKUP_SQL_TEST, env=THROWAWAY, expect="migrate_takes_a_copy_only_backup"),
        case("TB5 a regular full backup before a migration, not a copy-only one", [(CB, "backups::backup(c, db, Kind::Copy, &dir)", "backups::backup(c, db, Kind::Full, &dir)")], BACKUP_SQL_TEST, env=THROWAWAY, expect="migrate_takes_a_copy_only_backup"),
        case("TB6 a failed copy-only backup doesn't stop the migration", [(CB, '        .context("nothing was migrated: the copy-only backup before it failed")?;', '        .unwrap_or_default();')], BACKUP_SQL_TEST, env=THROWAWAY, expect="migrate_takes_a_copy_only_backup"),
        case("TB7 the restore runs while tradingd uses the database", [(BPROCS, "    IF @users IS NOT NULL\n", "    IF @users IS NOT NULL AND 1 = 0\n")], BACKUP_SQL_TEST, env=THROWAWAY, expect="restore_to_latest_brings_back"),
        case("TB8 the tail-log backup not restored, losing the last row", [(BPROCS, "        SET @n += 1;\n", "")], BACKUP_SQL_TEST, env=THROWAWAY, expect="restore_to_latest_brings_back"),
        case("TB9 the tail named so the copy off the PC skips it", [(BPROCS, "SET @tail = CONCAT(@Dir, @Db, N'_LOG_',", "SET @tail = CONCAT(@Dir, @Db, N'_TAIL_',")], BACKUP_SQL_TEST, env=THROWAWAY, expect="restore_to_latest_brings_back"),
        # tradingctl account add-virtual (before B54).
        case("AA1 a second Virtual account allowed", [(SACC, "IF EXISTS (SELECT 1 FROM trd.Account WHERE Env = 'VIRTUAL')", "IF 1 = 0")], ACCT_TEST),
        case("AA2 the Paper and Live limits for a Virtual account", [(CA, "risk::Limits::virtual_defaults(v.starting_cad)", "risk::Limits::broker_defaults(v.starting_cad)")], ACCT_TEST),
        case("AA3 the audit row under another name", [(SACC, "@Action = 'ACCOUNT_CREATED', @Env = 'VIRTUAL'", "@Action = 'ACCOUNT_ADDED', @Env = 'VIRTUAL'")], ACCT_TEST),
        case("AA4 a capital to the tenth of a cent", [(CA, "cad.scale() > 2", "cad.scale() > 3")], ACCT_TEST),
        case("AA5 a capital with thousands commas refused", [(CA, ".replace(',', \"\")", ".replace(';', \"\")")], ACCT_TEST),
        case("AA6 a capital of 0 accepted", [(CA, "if cad <= Decimal::ZERO ||", "if cad < Decimal::ZERO ||")], ACCT_TEST),
    ],
    "promotion": [
        # B63 (ENV-6; Doc 12, 12.9): what counts as evidence.
        case("PR1 a session the service started in counts", [(AP, "                && !f.service_starts.iter().any(|t| open < t && t < close)\n", "")], PROMO_API),
        case("PR2 a session with a halt in it counts", [(AP, "                && !halted_during(f, *open, *close)\n", "")], PROMO_API),
        case("PR3 sessions before the count count", [(AP, "            *open >= f.counted_from\n", "            true\n")], PROMO_API),
        case("PR4 a trade without a CAD figure counts as zero", [(AP, 't.net_cad.ok_or("a closed trade has no figure in CAD")?', "t.net_cad.unwrap_or_default()")], PROMO_API),
        case("PR5 backups nobody watches taken as fresh", [(AP, "        _ => None,\n    };\n    let answers", "        _ => Some(0),\n    };\n    let answers")], PROMO_API),
        case("PR6 the backup's age not grown by the time since it was read", [(AP, "(Some(m), Some(s)) => Some(up(i64::from(m) + s)),", "(Some(m), Some(_)) => Some(up(i64::from(m))),")], PROMO_API, same="the tests read the monitor within the minute, so the time since is 0 either way"),
        case("PR7 a broken audit chain passes", [(AP, "audit_bad_rows: u32::from(chain.first_bad.is_some()),", "audit_bad_rows: 0,")], PROMO_API),
        case("PR8 answers for Live taken as given", [(AP, "            == Some(true)\n", "            != Some(false)\n")], PROMO_API),
        case("PR9 another environment's plan runs count", [(AP, '.filter(|r| r.kind == "PAPER_PLAN" && r.env == source)', '.filter(|r| r.kind == "PAPER_PLAN")')], PROMO_API),
        case("PR10 a PC check's first run decides, not its latest", [(AP, '            .rev()\n            .find(|r| r.kind == "PC_CHECK" && r.test_no == n)', '            .find(|r| r.kind == "PC_CHECK" && r.test_no == n)')], PROMO_API),
        # The routes.
        case("PR11 promoting with a wrong PIN", [(AR, "    if verify(pin, u.pin_hash.clone()).await? {", "    if verify(pin, u.pin_hash.clone()).await? || true {")], PROMO_API),
        case("PR12 a blocked promotion asks for the PIN first", [(AP, """    let (Some(source), Some(target), true) =
        (checked.source.clone(), checked.target, checked.view.allowed)
    else {
        return Ok(refused(checked.view));
    };
    let user = require_pin(&st, &a, req.pin).await?;""", """    let user = require_pin(&st, &a, req.pin).await?;
    let (Some(source), Some(target), true) =
        (checked.source.clone(), checked.target, checked.view.allowed)
    else {
        return Ok(refused(checked.view));
    };""")], PROMO_API),
        case("PR13 the check where the promotion is written always says yes", [(AP, "        Ok(v) if v.allowed() => Some(v.to_json()),", "        Ok(v) => Some(v.to_json()),")], PROMO_API),
        case("PR14 a bot already promoted not said by the check", [(AP, "            .any(|t| t.promoted_from == Some(b.bot_id))", "            .any(|_| false)")], PROMO_API),
        case("PR15 a suspended account taken as a target", [(AP, '        .filter(|a| a.status == "ACTIVE")\n', "")], PROMO_API),
        case("PR16 only the gate's items block, not what is in the way outside it", [(AP, "        allowed: allowed && problems.is_empty(),", "        allowed,")], PROMO_API),
        case("PR17 the check takes any account as the target", [(AP, "            found.then_some(id)", "            Some(id)")], PROMO_API, same="the problem is still listed, so the verdict isn't allowed and the target is never used"),
        # The SQL backend: one transaction, committed only when the promotion was written.
        case("PR18 a blocked promotion's transaction committed", [(ASQL, "            _ => promotion::rollback(c).await,", "            _ => promotion::commit(c).await,")], PROMO_API_SQL, same="a blocked promotion has written nothing by then, so committing and rolling back leave the same rows"),
        case("PR19 the database's open-difference refusal reported as a bug", [(ASQL, """            Some(547) if e.to_string().contains("CK_Promotion_NoOpenDiffs") => {
                Ok(Promoted::OpenDifference)
            }
""", "")], PROMO_API_SQL),
        case("PR20 the judge not asked", [(ASQL, "    let Some(gate_json) = judge(&facts) else {", "    let Some(gate_json) = judge(&facts).or(Some(\"{}\".into())) else {")], PROMO_API_SQL),
        # The database's reads and the write.
        case("PR21 resolved differences counted as open", [(SP, "                    WHERE r.Env = @P3 AND d.ResolvedUtc IS NULL),", "                    WHERE r.Env = @P3),")], PROMO_STORE),
        case("PR22 acknowledged Critical alerts counted", [(SP, "WHERE Severity = 'CRITICAL' AND AcknowledgedUtc IS NULL),", "WHERE Severity = 'CRITICAL'),")], PROMO_STORE),
        case("PR23 open trades counted as round trips", [(SP, "AND ClosedUtc IS NOT NULL AND OpenedUtc >= @P3", "AND OpenedUtc >= @P3")], PROMO_STORE),
        case("PR24 trades from before the count counted", [(SP, "AND ClosedUtc IS NOT NULL AND OpenedUtc >= @P3", "AND ClosedUtc IS NOT NULL AND @P3 IS NOT NULL")], PROMO_STORE),
        case("PR25 a failed restore drill taken as the last good one", [(SP, "WHERE EventType = 'RESTORE_DRILL_OK');", "WHERE EventType LIKE 'RESTORE_DRILL%');")], PROMO_STORE),
        case("PR26 a bot promoted twice", [(SP, "         IF EXISTS (SELECT 1 FROM trd.Bot WHERE PromotedFromBotId = @P1 AND Env = @P4)", "         IF 1 = 0")], PROMO_STORE),
        case("PR27 an AI assignment copied as the AI's", [(SP, "CASE ca.Source WHEN 'AI' THEN 'USER' ELSE ca.Source END", "ca.Source")], PROMO_STORE),
        case("PR28 revoked universe entries copied", [(SP, "             WHERE u.BotId = @P1 AND u.Env = @P2 AND u.RevokedUtc IS NULL\n", "             WHERE u.BotId = @P1 AND u.Env = @P2 AND 1 = 1\n")], PROMO_STORE),
        case("PR29 past days of the universe copied", [(SP, "               AND (u.Scope = 'STANDING' OR u.TradingDate >= CAST(SYSUTCDATETIME() AS DATE));", "               AND (u.Scope = 'STANDING' OR u.TradingDate IS NOT NULL);")], PROMO_STORE),
        case("PR30 a promotion written outside a transaction", [(SP, "         IF @@TRANCOUNT = 0 THROW 51249, 'A promotion is written inside its transaction.', 1;\n", "")], PROMO_STORE),
        case("PR31 a promotion into a suspended account", [(SP, "WHERE AccountId = @P3 AND Env = @P4 AND Status = 'ACTIVE')", "WHERE AccountId = @P3 AND Env = @P4)")], PROMO_STORE),
        case("PR32 the audit row under another name", [(SP, "@Action = 'BOT_PROMOTED'", "@Action = 'PROMOTED'")], PROMO_STORE),
        # tradingctl account add-paper.
        case("PR33 a live account code taken for Paper", [(CA, 'let digits = code.strip_prefix("DU").unwrap_or("");', 'let digits = code.strip_prefix("DU").or_else(|| code.strip_prefix("U")).unwrap_or("");')], ACCT_TEST),
        case("PR34 the same broker account added twice", [(SACC, "         IF EXISTS (SELECT 1 FROM trd.Account WHERE BrokerAccountCode = @P2)", "         IF 1 = 0")], ACCT_TEST),
        case("PR35 the Virtual limits for a Paper account", [(CA, "risk::Limits::broker_defaults(v.equity_cad)", "risk::Limits::virtual_defaults(v.equity_cad)")], ACCT_TEST),
        case("PR36 a Paper account made with a bot", [(SACC, "         INSERT trd.Account (AccountId, Env, Name, BrokerAccountCode) VALUES (@a, 'PAPER', @P1, @P2);", "         INSERT trd.Account (AccountId, Env, Name, BrokerAccountCode) VALUES (@a, 'PAPER', @P1, @P2);\n         INSERT trd.Bot (AccountId, Env, Name) VALUES (@a, 'PAPER', N'Momentum');")], ACCT_TEST),
        case("PR37 a lower-case code stored as typed", [(CA, "let code = code.trim().to_ascii_uppercase();", "let code = code.trim().to_string();")], ACCT_TEST),
        case("PR38 add-paper's audit row under another name", [(SACC, "@Action = 'ACCOUNT_CREATED', @Env = 'PAPER'", "@Action = 'ACCOUNT_ADDED', @Env = 'PAPER'")], ACCT_TEST),
    ],
    "tradingtask": [
        # Phase 0's command line (B11): the version line the release script checks, and nothing else accepted.
        case("TT1 the version line ignores the release's commit", [(TT, 'option_env!("TRADING_COMMIT").unwrap_or("dev")', '"dev"')], TRADINGTASK_TEST, env=STAMP),
        case("TT2 the version line drops the features", [(TT, '"tradingtask {} (commit {}, features: none)",', '"tradingtask {} (commit {})",')], TRADINGTASK_TEST, env=STAMP),
        case("TT3 arguments after --version accepted", [(TT, 'if args.len() == 1 && args[0] == "--version" {', 'if args.first().is_some_and(|a| a == "--version") {')], TRADINGTASK_TEST, env=STAMP),
        # The backup commands (B46): backupfiles' command line, with the task's own usage.
        case("TT4 the commands never reach backupfiles", [(TT, "backupfiles::cli::exit_code(&args, USAGE)", "backupfiles::cli::exit_code(&args[..0], USAGE)")], TRADINGTASK_TEST, env=STAMP),
        case("TT5 the usage leaves out --version", [(TT, '  tradingtask prune <dir> --keep-days N [--monthly-firsts M] [--dry-run] [--log FILE]\n  tradingtask --version";', '  tradingtask prune <dir> --keep-days N [--monthly-firsts M] [--dry-run] [--log FILE]";')], TRADINGTASK_TEST, env=STAMP),
    ],
    "backupfiles": [
        # The backupfiles spike's 45 planted bugs (spikes/backupfiles/mutate_backupfiles.py), now in the crate.
        # Prune: the restore window, the cut-off, the monthly firsts, the order.
        case("P1 the restore window starts at the oldest full backup", [(BF, "*e = (*e).max(b.utc_ms);", "*e = (*e).min(b.utc_ms);")], BACKUPFILES_TEST),
        case("P2 the window starts at the newest full backup", [(BF, "            if b.utc_ms < cutoff {", "            if b.utc_ms < now_ms {")], BACKUPFILES_TEST),
        case("P3 the last full backup of a month kept as its first", [(BF, "*f = (*f).min(b.utc_ms);", "*f = (*f).max(b.utc_ms);")], BACKUPFILES_TEST),
        case("P4 a file exactly at the cut-off deleted", [(BF, "let young = b.utc_ms >= cutoff;", "let young = b.utc_ms > cutoff;")], BACKUPFILES_TEST),
        case("P5 copy-only backups kept in the window", [(BF, "let in_window = b.kind != Kind::Copy\n", "let in_window = true\n")], BACKUPFILES_TEST),
        case("P6 one database's window used for all", [(BF, "                    .get(b.db.as_str())\n                    .is_some_and(|&ws| b.utc_ms >= ws);", "                    .values()\n                    .max()\n                    .is_some_and(|&ws| b.utc_ms >= ws);")], BACKUPFILES_TEST),
        case("P7 a 13th monthly first kept", [(BF, "&& now_month - b.month < i64::from(p.monthly_firsts)", "&& now_month - b.month <= i64::from(p.monthly_firsts)")], BACKUPFILES_TEST),
        case("P8 every full backup of a kept month kept", [(BF, "&& first_in_month.get(&(b.db.as_str(), b.month)) == Some(&b.utc_ms);", "&& first_in_month.contains_key(&(b.db.as_str(), b.month));")], BACKUPFILES_TEST),
        case("P9 deletions not oldest first", [(BF, "    out.sort();\n", "")], BACKUPFILES_TEST),
        # Parsing.
        case("N1 the 31st of every month accepted", [(BF, "d > days_in_month(y, mo)", "d > 31")], BACKUPFILES_TEST),
        case("N2 hour 24 accepted", [(BF, "h > 23", "h > 24")], BACKUPFILES_TEST),
        case("N3 a date with other characters accepted", [(BF, "|| !all_digits(date) ", "")], BACKUPFILES_TEST),
        case("N4 a time with other characters accepted", [(BF, "|| !all_digits(time)", "")], BACKUPFILES_TEST),
        case("N5 29 February 2100 accepted", [(BF, "2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,", "2 if y % 4 == 0 => 29,")], BACKUPFILES_TEST),
        case("N6 29 February 2000 refused", [(BF, "2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,", "2 if y % 4 == 0 && y % 100 != 0 => 29,")], BACKUPFILES_TEST),
        case("N7 the calendar off by a month", [(BF, "let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;", "let m = if mp < 9 { mp + 3 } else { mp - 9 } as u32;")], BACKUPFILES_TEST),
        case("N8 a name without its Z accepted", [(BF, "let stem = stem.strip_suffix('Z')?;", "let stem = stem.strip_suffix('Z').unwrap_or(stem);")], BACKUPFILES_TEST),
        case("N9 a copy-only backup with any extension accepted", [(BF, '("COPY", "bak") => Kind::Copy,', '("COPY", _) => Kind::Copy,')], BACKUPFILES_TEST),
        # Copy.
        case("C1 a backup still being written copied", [(BF, ".filter(|(_, f)| now_ms - f.modified_ms >= settle_ms)", ".filter(|(_, f)| now_ms - f.modified_ms >= 0)")], BACKUPFILES_TEST),
        case("C2 a damaged copy of the wrong size never repaired", [(BF, ".filter(|(_, f)| have.get(f.name.as_str()) != Some(&f.len))", ".filter(|(_, f)| !have.contains_key(f.name.as_str()))")], BACKUPFILES_TEST),
        case("C3 copies not oldest first", [(BF, "    v.sort();\n    v.into_iter().map(|(_, n)| n).collect()", "    v.into_iter().map(|(_, n)| n).collect()")], BACKUPFILES_TEST),
        case("C4 folders listed as files", [(BF, "if !md.is_file() {", "if md.is_symlink() {")], BACKUPFILES_TEST),
        case("C5 a copy never compared with its source", [(BF, "    if !same_content(&src, &part)? {", "    if false && !same_content(&src, &part)? {")], BACKUPFILES_TEST),
        case("C6 the temporary copy left behind", [(BF, "    fs::rename(&part, &dst)?;", "    fs::copy(&part, &dst)?;")], BACKUPFILES_TEST),
        case("C7 a file that can't be copied not reported", [(BF, "            Err(e) => r.errors.push(format!(\"{name}: {e}\")),\n        }\n    }\n    Ok(r)\n}\n\n/// Deletes", "            Err(_) => {}\n        }\n    }\n    Ok(r)\n}\n\n/// Deletes")], BACKUPFILES_TEST),
        case("C8 a dry run deletes", [(BF, "        if dry_run {", "        if false {")], BACKUPFILES_TEST),
        # The status file.
        case("J1 a quote in an error breaks the JSON", [(BF, "'\"' => o.push_str(\"\\\\\\\"\"),", "'\"' => o.push('\"'),")], BACKUPFILES_TEST),
        case("J2 a line break in an error breaks the JSON", [(BF, "c if (c as u32) < 0x20 =>", "c if (c as u32) < 0x0a =>")], BACKUPFILES_TEST),
        case("J3 a failed copy written as ok", [(BF, "        errors.is_empty(),\n", "        true,\n")], BACKUPFILES_TEST),
        # The command line.
        case("M1 no settling time by default", [(BFC, ".unwrap_or(120)", ".unwrap_or(0)")], BACKUPFILES_TEST),
        case("M2 a status file that can't be written not reported", [(BFC, 'out.errors.push(format!("status file {path}: {e}"));', "let _ = e;")], BACKUPFILES_TEST),
        case("M3 --keep-days 0 accepted", [(BFC, "    if p.keep_days == 0 {", "    if false {")], BACKUPFILES_TEST),
        case("M4 an unknown copy option ignored", [(BFC, 'a.check_known(&["--settle-seconds", "--status", "--log"])?;', 'let _ = a.check_known(&["--settle-seconds", "--status", "--log"]);')], BACKUPFILES_TEST),
        case("M5 an unknown prune option ignored", [(BFC, 'a.check_known(&["--keep-days", "--monthly-firsts", "--dry-run", "--log"])?;', 'let _ = a.check_known(&["--keep-days", "--monthly-firsts", "--dry-run", "--log"]);')], BACKUPFILES_TEST),
        case("M6 a failed run ends with success", [(BFC, "Ok(false) => ExitCode::from(1),", "Ok(false) => ExitCode::SUCCESS,")], BACKUPFILES_TEST),
        case("M7 --dry-run ignored", [(BFC, 'let dry = a.flag("--dry-run");', "let dry = false;")], BACKUPFILES_TEST),
        case("M8 an unplugged drive is a usage error", [(BFC, 'Err(e) => out.errors.push(format!("{dir}: {e}")),', 'Err(e) => return Err(e.to_string()),')], BACKUPFILES_TEST),
        case("M9 the log overwritten", [(BFC, '.append(true)', '.append(false)')], BACKUPFILES_TEST),
        case("M10 a log that can't be written not reported", [(BFC, 'out.errors.push(format!("log file {path}: {e}"));', "let _ = e;")], BACKUPFILES_TEST),
        case("M11 errors left out of the log", [(BFC, '.chain(out.errors.iter().map(|e| format!("error {e}\\n")))', '.chain(std::iter::empty::<String>())')], BACKUPFILES_TEST),
        # tradingctl's side of it.
        case("BF1 tradingctl backup copy not run", [(CL, '[b, cmd, ..] if b == "backup" && (cmd == "copy" || cmd == "prune") => {', '[b, cmd, ..] if b == "backup" && cmd == "nothing" => {')], BACKUPFILES_TEST),
    ],
    "browser": [
        # The spike's 7 browser plants (spikes/apicheck/mutate_browser.py), now against the real API, with the PIN
        # plant on the PIN change; the spike's limit plants, the PIN and the cooling-off, are BR12 and BR13.
        case("BR1 no CSRF layer", [(AS, "        .layer(tower_http::csrf::CsrfLayer::new());", ";")], BROWSER_TEST, expect="a page from another site cannot use your session"),
        case("BR2 no Host allowlist", [(AS, "    let app = if with_host_check {", "    let app = if with_host_check && false {")], BROWSER_TEST, expect="a DNS-rebinding page is stopped by the Host allowlist"),
        case("BR3 the cookie readable by scripts", [(AR, ".http_only(true)", ".http_only(false)")], BROWSER_TEST, expect="signing in sets a session cookie that page scripts cannot read"),
        case("BR4 the cookie sent from other sites' links", [(AR, ".same_site(SameSite::Strict)", ".same_site(SameSite::Lax)")], BROWSER_TEST, expect="signing in sets a session cookie that page scripts cannot read"),
        case("BR5 no WebSocket Origin check", [(AR, "if !st.config.allowed_origins().iter().any(|o| o == origin) {", "if false {")], BROWSER_TEST, expect="the live-update socket serves the dashboard and refuses other pages"),
        case("BR6 a PIN change without the PIN", [(AR, "    let u = require_pin(&st, &a, req.pin).await?;\n    let password_hash", "    let _ = &req.pin;\n    let u = current_user(&st, &a).await?;\n    let password_hash")], BROWSER_TEST, expect="changing the PIN needs the current PIN"),
        case("BR7 signing out leaves the session", [(AR, "    st.sessions.end(&a.session);\n    (\n        jar.remove", "    (\n        jar.remove")], BROWSER_TEST, expect="signing out ends the session"),
        # The dashboard itself: what only a real browser shows (ENV-7).
        case("BR8 the Live banner scrolls away", [(CSS, ".live-banner {\n  position: sticky;", ".live-banner {\n  position: static;")], BROWSER_TEST, expect="the Live banner stays on screen while the page scrolls"),
        case("BR9 Paper in Virtual's colour", [(CSS, ".shell-paper {\n  --env: var(--paper);", ".shell-paper {\n  --env: var(--virtual);")], BROWSER_TEST, expect="every page shows its environment, in all three"),
        case("BR10 Zod's eval probe, which breaks the page's security policy", [(UC, "z.config({ jitless: true })", "z.config({ jitless: false })")], BROWSER_TEST, expect="every page shows its environment, in all three"),
        case("BR11 the stylesheet left out of the build", [("ui/src/main.tsx", "import './styles.css'\n", "")], BROWSER_TEST, expect="every page shows its environment, in all three"),
        # The limits (B42).
        case("BR12 a Paper raise without the PIN", [(AR, "        if plan.needs_pin && !pin_checked {", "        if false && plan.needs_pin && !pin_checked {")], BROWSER_TEST, expect="a Paper raise needs the right PIN and starts 15 minutes later"),
        case("BR13 a Paper raise applied at once", [(AL, "    let waits = broker && !loosened.is_empty();", "    let waits = false && !loosened.is_empty();")], BROWSER_TEST, expect="a Paper raise needs the right PIN and starts 15 minutes later"),
        case("BR14 Live saves without asking to confirm", [("ui/src/pages/Settings.tsx", "    if (env === 'live' && !confirming) {", "    if (env === 'paper' && !confirming) {")], BROWSER_TEST, expect="a Live raise asks to confirm and for the PIN"),
        # The journal and the review (B42).
        case("BR15 the review shows its first group's totals", [("ui/src/pages/Review.tsx", "<TotalsLine env={env} totals={data.total.totals}", "<TotalsLine env={env} totals={data.groups[0]?.stats.totals ?? data.total.totals}")], BROWSER_TEST, expect="criterion 10: for every filter typed into the journal"),
        case("BR16 the CSV link without the filters", [("ui/src/pages/Journal.tsx", "href={withQuery(`/api/v1/env/${env}/trades.csv`, query)}", "href={`/api/v1/env/${env}/trades.csv`}")], BROWSER_TEST, expect="the CSV export holds the journal"),
        case("BR17 the charts' height capped, so the drawing no longer fills its box", [(CSS, "  height: auto;\n  touch-action: pan-y;", "  height: auto;\n  max-height: 160px;\n  touch-action: pan-y;")], BROWSER_TEST, expect="the charts draw under the Content-Security-Policy"),
        case("BR18 the menu doesn't wrap on a phone", [(CSS, ".menu {\n  flex-wrap: wrap;\n}", ".menu {\n  flex-wrap: nowrap;\n}")], BROWSER_TEST, expect="at phone width neither page scrolls sideways"),
        case("BR19 the chart drawn at a fixed width, so its text shrinks on a phone", [("ui/src/components/Charts.tsx", "      if (w > 0) setWidth(Math.max(280, w))", "      if (w > 0) setWidth(WIDTH)")], BROWSER_TEST, expect="at phone width neither page scrolls sideways"),
        # The stock screens (B42).
        case('BR20 the search finds currencies', [(AB, '                .filter(|s| s.sec_type == "STK" && s.active)\n                .filter_map(', '                .filter(|s| s.active)\n                .filter_map(')], BROWSER_TEST, expect='the search finds stocks by symbol and by name, and never a delisted stock or a currency'),
        case('BR21 the same stock added twice', [(AB, '            if taken {\n                return Ok(None);\n            }\n            let stock = Stock {', '            if taken && false {\n                return Ok(None);\n            }\n            let stock = Stock {')], BROWSER_TEST, expect='a stock added by hand is found by the search at once, and a second time is refused'),
        case('BR22 taking a stock off a list revokes its approvals', [(AB, '            l.items.retain(|(i, _)| *i != instrument);\n            if l.items.len() == before {\n                return Ok(ListChange::Unchanged);\n            }\n', '            l.items.retain(|(i, _)| *i != instrument);\n            if l.items.len() == before {\n                return Ok(ListChange::Unchanged);\n            }\n            m.universe.retain(|e| e.instrument_id != instrument);\n')], BROWSER_TEST, expect='a watchlist takes stocks on and off, and taking one off changes no approval, trade or account'),
        case('BR23 the Trade box flicks back while its change is on its way', [('ui/src/pages/Stocks.tsx', '  const shown = asked ?? entry\n', '  const shown = entry\n')], BROWSER_TEST, expect='an approval is made, its Trade permission changed, and revoked'),
        case("BR24 another environment's approvals listed", [(AB, '                    (m.ignore_env || e.env == env)\n', '                    (m.ignore_env || e.env == env || e.env != env)\n')], BROWSER_TEST, expect='an approval is made, its Trade permission changed, and revoked, each in its own environment'),
        case('BR25 a Live revoke without asking', [('ui/src/pages/Stocks.tsx', "onClick={() => (env === 'live' ? setConfirming(true) : revoke.mutate())}", 'onClick={() => revoke.mutate()}')], BROWSER_TEST, expect='revoking in Live asks first'),
        case("BR26 a candle colour's token misnamed, so rising candles are black", [('ui/src/components/Charts.tsx', "                      fill={up ? 'var(--viz-up)' : 'var(--viz-down)'}\n", "                      fill={up ? 'var(--viz-rise)' : 'var(--viz-down)'}\n")], BROWSER_TEST, expect='Apple’s chart draws its stored bars under the Content-Security-Policy'),
        case('BR27 the bars fetched for the averages charted too', [(AK, '        bars: chart(&stored, shown),', '        bars: chart(&stored, stored.len()),')], BROWSER_TEST, expect='Apple’s chart draws its stored bars under the Content-Security-Policy'),
        case("BR28 minute bars at UTC's time", [('ui/src/components/Charts.tsx', "  return interval === '1d' ? utc.slice(0, 10) : newYork(utc).slice(0, interval === '5s' ? 19 : 16)", "  return interval === '1d' ? utc.slice(0, 10) : utc.replace('T', ' ').slice(0, interval === '5s' ? 19 : 16)")], BROWSER_TEST, expect='Apple’s chart draws its stored bars under the Content-Security-Policy'),
        case('BR29 a symbol with two listings charted from its first', [(AK, '    match all.len() {\n        0 => Err(ApiError::NotFound("stock")),', '    match all.len().min(1) {\n        0 => Err(ApiError::NotFound("stock")),')], BROWSER_TEST, expect='a symbol with two listings asks which one'),
        case("BR30 the stock forms don't wrap on a phone", [(CSS, '.stock form.inline {\n  display: flex;\n  flex-wrap: wrap;', '.stock form.inline {\n  display: flex;\n  flex-wrap: nowrap;')], BROWSER_TEST, expect='at phone width neither stock page scrolls sideways'),
        # The alerts and the secrets (B43).
        case("BR31 the header never asks for the alerts", [("ui/src/components/Shell.tsx", "const alerts = useAlerts(user !== null)", "const alerts = useAlerts(false)")], BROWSER_TEST, expect="Paper’s Gateway being down is an alert, counted in the header on every page"),
        case("BR32 a health check's alert without its environment", [(ALR, "        let env = row.env.map(health_env);\n        for (key, holds, message)", "        let env: Option<ops::health::Env> = row.env.map(health_env).filter(|_| false);\n        for (key, holds, message)")], BROWSER_TEST, expect="Paper’s Gateway being down is an alert, counted in the header on every page"),
        case("BR33 a secret shown as it is typed", [("ui/src/components/Secrets.tsx", '              type="password"\n              autoComplete="off"\n              spellCheck', '              type="text"\n              autoComplete="off"\n              spellCheck')], BROWSER_TEST, expect="storing the Telegram token takes the PIN, never comes back"),
        case("BR34 no alert when a secret is stored", [(ALR, '    st.alerts\n        .event("security.secret", None, &changed_message(name, true));\n', '')], BROWSER_TEST, expect="storing the Telegram token takes the PIN, never comes back"),
        case("BR35 the history squeezed into a sliver on a phone", [(CSS, "  .alert-history,\n  .alert-history tbody,\n  .alert-history tr,\n  .alert-history td {\n    display: block;\n  }\n", "")], BROWSER_TEST, expect="the alerts and the secrets fit a phone"),
        case("BR36 the secret boxes wider than a phone", [(CSS, ".secret input {\n  width: 100%;", ".secret input {\n  width: 420px;")], BROWSER_TEST, expect="the alerts and the secrets fit a phone"),
        case('BR37 no halt banner', [('ui/src/components/Shell.tsx', '      {user !== null && <HaltBanner env={env} />}\n', '')], BROWSER_TEST, expect='applies within a second, shows on every page'),
        case('BR38 the link to the bot without the code', [('ui/src/components/Telegram.tsx', '              <a href={t.pairing.link} target="_blank" rel="noopener noreferrer">', '              <a href={`https://t.me/${(t.bot ?? \'\').slice(1)}`} target="_blank" rel="noopener noreferrer">')], BROWSER_TEST, expect='connecting your chat takes the PIN'),
        case('BR39 the Halt panel over the page on a phone', [(CSS, '  .halt-panel {\n    position: static;\n    width: auto;', '  .halt-panel {\n    position: absolute;\n    left: 40px;\n    width: 26rem;')], BROWSER_TEST, expect='fits a phone'),
        # The Reconciliation page (the Paper desk stage, part 5).
        case('BR40 the menu without the Reconciliation page', [('ui/src/components/Shell.tsx', "            <NavLink to={`/${env}/reconciliation`}>Reconciliation</NavLink>\n", "")], BROWSER_TEST, expect='settled on the page, step by step'),
        case('BR41 a resolved difference is only hidden, not saved', [('crates/api/src/backend.rs', "            s.open.retain(|d| d.diff_id != diff.as_u128());\n            if s.open.len() == before {\n                return Ok(false);\n            }", "            if !s.open.iter().any(|d| d.diff_id == diff.as_u128()) {\n                return Ok(false);\n            }\n            let _ = before;")], BROWSER_TEST, expect='settled on the page, step by step'),
    ],
    "gates": [
        # The spike's 47 (Doc 12, 12.9), with its ids.
        case('G1 shown items block the promotion', [(GL, 'self.items.iter().all(|i| i.kind == Kind::Shown || i.passed)', 'self.items.iter().all(|i| i.passed)')], GATES_TEST),
        case('G2 one passed hard item allows it', [(GL, 'self.items.iter().all(|i| i.kind == Kind::Shown || i.passed)', 'self.items.iter().any(|i| i.kind == Kind::Hard && i.passed)')], GATES_TEST),
        case('G3 shown items listed as blocking', [(GL, '.filter(|i| i.kind == Kind::Hard && !i.passed)', '.filter(|i| !i.passed)')], GATES_TEST),
        case('G4 the stored JSON always says allowed', [(GL, '            self.allowed(),\n', '            true,\n')], GATES_TEST),
        case('G5 a quote in a detail not escaped', [(GL, '\'"\' => out.push_str("\\\\\\""),', '\'"\' => out.push(\'"\'),')], GATES_TEST),
        case('G6 control characters escaped only below newline', [(GL, 'c if (c as u32) < 0x20 =>', 'c if (c as u32) < 0x0a =>')], GATES_TEST),
        case('T1 a threshold above its maximum accepted', [(GL, 'if v < lo || v > hi {', 'if v < lo {')], GATES_TEST),
        case('T2 a threshold at its minimum refused', [(GL, 'if v < lo || v > hi {', 'if v <= lo || v > hi {')], GATES_TEST),
        case('M1 a trip that breaks even counted as a win', [(GL, '        if net > 0 {\n', '        if net >= 0 {\n')], GATES_TEST),
        case('M2 losses counted as gains', [(GL, 'm.gross_loss_cents = m.gross_loss_cents.saturating_sub(net);', 'm.gross_loss_cents = m.gross_loss_cents.saturating_add(net);')], GATES_TEST),
        case('M3 the one-tick cost rounded down', [(GL, 'saturating_add(999_999) / 1_000_000', 'saturating_add(0) / 1_000_000')], GATES_TEST),
        case('M4 a negative share count not ignored', [(GL, 'let usd_cents = i128::from(t.shares.max(0));', 'let usd_cents = i128::from(t.shares);')], GATES_TEST),
        case('M5 the one-tick-worse result never charged', [(GL, 'm.one_tick_worse_cents = m.net_cents.saturating_sub(tick_cost);', 'm.one_tick_worse_cents = m.net_cents;')], GATES_TEST),
        case('M6 no losses passes the profit factor without a gain', [(GL, '        return m.gross_win_cents > 0;\n', '        return true;\n')], GATES_TEST),
        case('M7 a profit factor exactly at the bar refused', [(GL, 'm.gross_win_cents.saturating_mul(1000) >= m.gross_loss_cents', 'm.gross_win_cents.saturating_mul(1000) > m.gross_loss_cents')], GATES_TEST),
        case('M8 every exit but the target counted as a stop', [(GL, '        if t.exit == Exit::Stop {\n', '        if t.exit != Exit::Target {\n')], GATES_TEST),
        case('C1 a check exactly at its age limit refused', [(GL, 'matches!(v, Some(n) if n <= max)', 'matches!(v, Some(n) if n < max)')], GATES_TEST),
        case('C2 a missing check passes', [(GL, 'matches!(v, Some(n) if n <= max)', 'v.is_none_or(|n| n <= max)')], GATES_TEST),
        case('C3 bad audit rows ignored', [(GL, 'within(ops.audit_checked_min_ago, MAX_AUDIT_AGE_MIN) && ops.audit_bad_rows == 0,', 'within(ops.audit_checked_min_ago, MAX_AUDIT_AGE_MIN),')], GATES_TEST),
        case('C4 one open reconciliation difference allowed', [(GL, '            ops.open_recon_diffs == 0,\n', '            ops.open_recon_diffs <= 1,\n')], GATES_TEST),
        case('C5 open Critical alerts ignored', [(GL, '            ops.open_critical_alerts == 0,\n', '            true,\n')], GATES_TEST),
        case('C6 ledger mismatches ignored', [(GL, '            ops.ledger_mismatches == 0,\n', '            true,\n')], GATES_TEST),
        case("C7 the restore drill's age ignored", [(GL, '        && within(ops.drill_ok_days_ago, MAX_DRILL_DAYS);', ';')], GATES_TEST),
        case('C8 a Developer edition refused again', [(GL, '            !ops.sql_edition.trim().is_empty(),', '            !ops.sql_edition.trim().is_empty() && !ops.sql_edition.contains("Developer"),')], GATES_TEST),
        case('C9 an empty SQL Server edition accepted', [(GL, '            !ops.sql_edition.trim().is_empty(),', '            true,')], GATES_TEST),
        case('V1 Virtual sessions not required', [(GL, 'ev.sessions_running >= th.vp_sessions && m.trips >= th.vp_trips,', 'm.trips >= th.vp_trips,')], GATES_TEST),
        case('V2 Virtual trips exactly at the minimum refused', [(GL, 'ev.sessions_running >= th.vp_sessions && m.trips >= th.vp_trips,', 'ev.sessions_running >= th.vp_sessions && m.trips > th.vp_trips,')], GATES_TEST),
        case('L1 a test number outside the plan counted', [(GL, 'if (1..=PLAN_TESTS).contains(&r.test) {', 'if r.test <= PLAN_TESTS && r.test > 0 || r.test == 22 {')], GATES_TEST),
        case("L2a a same-day failure doesn't beat a pass", [(GL, 'Some((day, passed)) => r.day > day || (r.day == day && passed && !r.passed),', 'Some((day, _)) => r.day > day,')], GATES_TEST),
        case('L2b a same-day result always replaces the last', [(GL, 'Some((day, passed)) => r.day > day || (r.day == day && passed && !r.passed),', 'Some((day, _)) => r.day >= day,')], GATES_TEST),
        case('L2c a failed test counted as done', [(GL, '.filter(|n| !matches!(last[usize::from(n - 1)], Some((_, true))))', '.filter(|n| last[usize::from(n - 1)].is_none())')], GATES_TEST),
        case('L2d a first result counted only if it passed', [(GL, '                        None => true,\n', '                        None => r.passed,\n')], GATES_TEST),
        case('L2e on the same day a pass beats a failure', [(GL, 'Some((day, passed)) => r.day > day || (r.day == day && passed && !r.passed),', 'Some((day, passed)) => r.day > day || (r.day == day && !passed && r.passed),')], GATES_TEST),
        case('F1 the shown figures marked failed', [(GL, '            "F1",\n            true,\n', '            "F1",\n            false,\n')], GATES_TEST),
        case('F2 the Live bar figure ignores the net result', [(GL, '    let live_bar = m.net_cents > 0\n', '    let live_bar = true || m.net_cents > 0\n')], GATES_TEST),
        case('L3 the 14 days of Paper tests not required', [(GL, 'missing.is_empty() && span >= i64::from(PLAN_MIN_DAYS),', 'missing.is_empty(),')], GATES_TEST),
        case('L4 exactly 14 days refused', [(GL, 'missing.is_empty() && span >= i64::from(PLAN_MIN_DAYS),', 'missing.is_empty() && span > i64::from(PLAN_MIN_DAYS),')], GATES_TEST),
        case('L5 stopped entries counted without all entries', [(GL, 'paper.entries >= MIN_ENTRIES && paper.entries_stopped_in_10s == paper.entries,', 'paper.entries_stopped_in_10s >= MIN_ENTRIES,')], GATES_TEST),
        case('L6 kills checked without all clean', [(GL, 'paper.kills >= MIN_KILLS && paper.kills_clean == paper.kills,', 'paper.kills_clean >= MIN_KILLS,')], GATES_TEST),
        case('L7 a missing flatten time passes', [(GL, 'within(paper.flatten_ms, MAX_FLATTEN_MS),', 'paper.flatten_ms.is_none_or(|ms| ms <= MAX_FLATTEN_MS),')], GATES_TEST),
        case('L8 one PC check may fail', [(GL, 'paper.pc_checks_passed == PC_CHECKS,', 'paper.pc_checks_passed >= PC_CHECKS - 1,')], GATES_TEST),
        case('L9 Paper sessions held to the Virtual minimum', [(GL, 'ev.sessions_running >= th.pl_sessions && m.trips >= th.pl_trips,', 'ev.sessions_running >= th.vp_sessions && m.trips >= th.pl_trips,')], GATES_TEST),
        case('L10 a net result of zero passes', [(GL, '                m.net_cents > 0,\n', '                m.net_cents >= 0,\n')], GATES_TEST),
        case('L11 one tick worse not required positive', [(GL, '                m.one_tick_worse_cents > 0,\n', '                m.net_cents > 0,\n')], GATES_TEST),
        case('L12 loss halts ignored', [(GL, '                ev.loss_halts_last_10_sessions == 0,\n', '                true,\n')], GATES_TEST),
        case('L13 unconfirmed Paper facts not listed', [(GL, '.filter(|(ok, _)| !ok)', '.filter(|(ok, _)| !ok).take(0)')], GATES_TEST),
        case('L14 the Live profit factor fixed at 1.0', [(GL, 'profit_factor_at_least(&m, th.pl_profit_factor_milli),', 'profit_factor_at_least(&m, 1000),')], GATES_TEST),
    ],
    "sim": [
        # The spike's 78 (Doc 9, 9.12), with its ids. Three change no result; each says why.
        case('E01 volume from print size', [(SIME, 'Some(prev) if total >= prev => total - prev,', 'Some(prev) if total >= prev => size,')], SIM_TEST),
        case('E02 equal total uses size', [(SIME, 'Some(prev) if total >= prev => total - prev,', 'Some(prev) if total > prev => total - prev,')], SIM_TEST),
        case('E03 stop needs print below', [(SIME, 'if !w.fired && price <= stop {', 'if !w.fired && price < stop {')], SIM_TEST),
        case('E04 stop re-fire guard', [(SIME, 'if !w.fired && price <= stop {', 'if price <= stop {')], SIM_TEST, same='a second trigger finds the stop already a market order; run_due skips it once done, and the walk takes only displayed size not used yet'),
        case('E05 no stop delay', [(SIME, 'self.schedule(t + self.p.stop_ms, Cmd::Fire(id));', 'self.schedule(t, Cmd::Fire(id));')], SIM_TEST),
        case('E06 no arrival delay (single)', [(SIME, 'self.insert(order, None);\n        self.schedule(t + self.p.arrival_ms, Cmd::Arrive(id));', 'self.insert(order, None);\n        self.schedule(t, Cmd::Arrive(id));')], SIM_TEST),
        case('E07 no arrival delay (bracket)', [(SIME, 'for id in [b.entry, b.take_profit, b.stop] {\n            self.schedule(t + self.p.arrival_ms, Cmd::Arrive(id));', 'for id in [b.entry, b.take_profit, b.stop] {\n            self.schedule(t, Cmd::Arrive(id));')], SIM_TEST),
        case('E08 child not capped by position', [(SIME, 'own.min(self.position(b))', 'own')], SIM_TEST),
        case('E09 child active before entry fill', [(SIME, 'Some(entry) => self.orders[&entry].filled > Decimal::ZERO,', 'Some(_) => true,')], SIM_TEST),
        case('E10 arrival takes out of session', [(SIME, 'if self.in_session && self.active(id) && self.is_limit(id) {', 'if self.active(id) && self.is_limit(id) {')], SIM_TEST),
        case('E11 modify keeps queue place', [(SIME, '        w.queue_ahead = None;\n        w.checked = false;\n', '        w.checked = false;\n')], SIM_TEST),
        case('E13 modify keeps checked', [(SIME, 'w.queue_ahead = None;\n        w.checked = false;\n        out.push(Output::Modified {', 'w.queue_ahead = None;\n        out.push(Output::Modified {')], SIM_TEST),
        case('E14 modify keeps version', [(SIME, 'w.version += 1;', '')], SIM_TEST),
        case('E15 open does not re-check', [(SIME, 'for w in self.orders.values_mut() {\n                    w.checked = false;\n                    w.used = None;\n                }', 'for w in self.orders.values_mut() {\n                    w.used = None;\n                }')], SIM_TEST),
        case('E16 close expires GTC too', [(SIME, 'if !w.done && w.order.tif == Tif::Day {', 'if !w.done {')], SIM_TEST),
        case('E17 close expires only GTC', [(SIME, 'if !w.done && w.order.tif == Tif::Day {', 'if !w.done && w.order.tif != Tif::Day {')], SIM_TEST),
        case('E18 quotes fill out of session', [(SIME, 'self.quote = Some(q);\n        if !self.in_session {\n            return;\n        }', 'self.quote = Some(q);')], SIM_TEST),
        case('E19 prints fill out of session', [(SIME, 'self.last_total = Some(total);\n        if !self.in_session {\n            return;\n        }', 'self.last_total = Some(total);')], SIM_TEST),
        case('E20 stop sells out of session', [(SIME, '.market = true;\n        if !self.in_session {\n            return;\n        }', '.market = true;')], SIM_TEST),
        case('E21 displayed size reused', [(SIME, 'Some((p, s)) if p == price => (size - s).max(Decimal::ZERO),', 'Some((p, s)) if p == price => size,')], SIM_TEST),
        case('E22 buy at the ask not marketable', [(SIME, 'Side::Buy => limit >= touch,', 'Side::Buy => limit > touch,')], SIM_TEST),
        case('E23 sell at the bid not marketable', [(SIME, 'Side::Sell => limit <= touch,', 'Side::Sell => limit < touch,')], SIM_TEST),
        case('E24 no one-tick floor', [(SIME, 'Side::Sell => (touch - offset).max(self.p.tick),', 'Side::Sell => touch - offset,')], SIM_TEST),
        case('E25 buy walk stops before limit', [(SIME, '(Side::Buy, Some(l)) => price <= l,', '(Side::Buy, Some(l)) => price < l,')], SIM_TEST),
        case('E26 sell walk stops before limit', [(SIME, '(Side::Sell, Some(l)) => price >= l,', '(Side::Sell, Some(l)) => price > l,')], SIM_TEST),
        case('E27 buy walk ignores limit', [(SIME, '(Side::Buy, Some(l)) => price <= l,', '(Side::Buy, Some(_)) => true,')], SIM_TEST),
        case('E28 sell walk ignores limit', [(SIME, '(Side::Sell, Some(l)) => price >= l,', '(Side::Sell, Some(_)) => true,')], SIM_TEST),
        case('E29 last level not unlimited', [(SIME, 'let chunk = if level + 1 == MAX_LEVELS {', 'let chunk = if false {')], SIM_TEST),
        case('E30 walk ignores used marker', [(SIME, 'let first = self.available(id, touch, size);', 'let first = size;')], SIM_TEST),
        case('E31 walk does not mark used', [(SIME, 'let first = self.available(id, touch, size);\n        self.orders.get_mut(&id).expect("known order").used = Some((touch, size));', 'let first = self.available(id, touch, size);')], SIM_TEST),
        case('E32 price-came does not mark used', [(SIME, 'let f = self.remaining(id).min(self.available(id, touch, size));\n        self.orders.get_mut(&id).expect("known order").used = Some((touch, size));', 'let f = self.remaining(id).min(self.available(id, touch, size));')], SIM_TEST),
        case('E33 buy price-came needs better', [(SIME, 'Side::Buy => touch <= limit,', 'Side::Buy => touch < limit,')], SIM_TEST),
        case('E34 sell price-came needs better', [(SIME, 'Side::Sell => touch >= limit,', 'Side::Sell => touch > limit,')], SIM_TEST),
        case('E35 buy better than bid still queues', [(SIME, 'Side::Buy => (q.bid == limit, q.bid_size, q.bid < limit),', 'Side::Buy => (q.bid == limit, q.bid_size, false),')], SIM_TEST),
        case('E36 sell better than ask still queues', [(SIME, 'Side::Sell => (q.ask == limit, q.ask_size, q.ask > limit),', 'Side::Sell => (q.ask == limit, q.ask_size, false),')], SIM_TEST),
        case('E37 buy joining bid has no queue', [(SIME, 'Side::Buy => (q.bid == limit, q.bid_size, q.bid < limit),', 'Side::Buy => (false, q.bid_size, q.bid < limit),')], SIM_TEST),
        case('E38 queue ignores fraction', [(SIME, 'w.queue_ahead = Some(size * fraction);', 'w.queue_ahead = Some(size);')], SIM_TEST),
        case('E39 queue reset on every quote', [(SIME, '} else if same && w.queue_ahead.is_none() {', '} else if same {')], SIM_TEST),
        case('E40 buy print at limit is trade-through', [(SIME, 'Side::Buy => price < limit,', 'Side::Buy => price <= limit,')], SIM_TEST),
        case('E41 sell print at limit is trade-through', [(SIME, 'Side::Sell => price > limit,', 'Side::Sell => price >= limit,')], SIM_TEST),
        case('E42 trade-through not capped by volume', [(SIME, 'self.fill(t, id, left.min(vol), limit, Basis::TradeThrough, out);', 'self.fill(t, id, left, limit, Basis::TradeThrough, out);')], SIM_TEST),
        case('E43 queue fill ignores those ahead', [(SIME, 'self.fill(t, id, left.min(vol - ahead), limit, Basis::Queue, out);', 'self.fill(t, id, left.min(vol), limit, Basis::Queue, out);')], SIM_TEST),
        case('E44 queue fills when volume equals ahead', [(SIME, 'Some(ahead) if vol > ahead => {', 'Some(ahead) if vol >= ahead => {')], SIM_TEST),
        case('E45 queue never shrinks', [(SIME, 'Some(ahead) => w.queue_ahead = Some(ahead - vol),', 'Some(ahead) => w.queue_ahead = Some(ahead),')], SIM_TEST),
        case('E46 child done when full', [(SIME, 'if w.child_of.is_none() && w.filled >= w.order.qty {', 'if w.filled >= w.order.qty {')], SIM_TEST, same="a child can't fill more than the bracket holds, and settle marks it done when the bracket is flat"),
        case('E47 settle ignores position', [(SIME, 'if self.position(b) > Decimal::ZERO || !self.orders[&b.entry].done {', 'if !self.orders[&b.entry].done {')], SIM_TEST),
        case('E48 settle ignores entry done', [(SIME, 'if self.position(b) > Decimal::ZERO || !self.orders[&b.entry].done {', 'if self.position(b) > Decimal::ZERO {')], SIM_TEST),
        case('E49 settle reports filled children', [(SIME, 'if w.filled < w.order.qty {\n                out.push(Output::Cancelled {', 'if true {\n                out.push(Output::Cancelled {')], SIM_TEST),
        case('E50 fire after cancel', [(SIME, 'if !self.orders[&id].done {\n                        self.execute_market(due, id, out);', 'if true {\n                        self.execute_market(due, id, out);')], SIM_TEST, same='a cancelled stop is done, and the walk stops at once for a done order'),
        case('E51 due commands wait for later input', [(SIME, 'if key.0 > t {', 'if key.0 >= t {')], SIM_TEST),
        case('E52 locked quote unusable', [(SIME, '&& self.ask >= self.bid', '&& self.ask > self.bid')], SIM_TEST),
        case('E53 crossed quote usable', [(SIME, '&& self.ask >= self.bid', '')], SIM_TEST),
        case('E54 bracket target check removed', [(SIME, 'if !(stop < entry && entry < target) {', 'if !(stop < entry) {')], SIM_TEST),
        case('E55 bracket stop qty check removed', [(SIME, 'if tp.qty != e.qty || s.qty != e.qty {', 'if tp.qty != e.qty {')], SIM_TEST),
        case('E56 position ignores stop fills', [(SIME, '- self.orders[&b.take_profit].filled\n            - self.orders[&b.stop].filled', '- self.orders[&b.take_profit].filled')], SIM_TEST),
        case('E57 close keeps session open', [(SIME, 'self.in_session = false;', '')], SIM_TEST),
        case('E58 entry cancel keeps children', [(SIME, '&& id == b.entry\n        {\n            self.settle(t, b, out);', '&& id == b.entry\n        {')], SIM_TEST),
        case('C01 minimum beats the 1% cap', [(SIMC, '            .max(self.min)\n            .min(value * self.max_rate);', '            .min(value * self.max_rate)\n            .max(self.min);')], SIM_TEST),
        case('C02 no 1% cap', [(SIMC, '            .max(self.min)\n            .min(value * self.max_rate);', '            .max(self.min);')], SIM_TEST),
        case('C03 each execution pays the minimum', [(SIMC, 'let c = total - self.charged;', 'let c = total;')], SIM_TEST),
        case('C04 segment value not cumulative', [(SIMC, 'self.value += qty * price;', 'self.value = qty * price;')], SIM_TEST),
        case('C05 SEC fee on buys', [(SIMC, 'if side == Side::Sell {\n        fee += qty * price * r.sec_rate;', 'fee += qty * price * r.sec_rate;\n    if side == Side::Sell {')], SIM_TEST),
        case('C06 no CAT fee', [(SIMC, 'let mut fee = qty * r.cat_per_share;', 'let mut fee = Decimal::ZERO;')], SIM_TEST),
        case('C07 TAF uncapped', [(SIMC, 'fee += r.taf_max.map_or(taf, |m| taf.min(m));', 'fee += taf;')], SIM_TEST),
        case('C08 FX rounds to nearest', [(SIMC, 'RoundingStrategy::ToPositiveInfinity', 'RoundingStrategy::MidpointNearestEven')], SIM_TEST),
        case('B01 entry at open needs ask below limit', [(SIMB, 'let price = if ask_at_open <= self.entry {', 'let price = if ask_at_open < self.entry {')], SIM_TEST),
        case('B02 entry on a low at the limit', [(SIMB, '} else if bar.low < self.entry {', '} else if bar.low <= self.entry {')], SIM_TEST),
        case('B03 stop needs low below', [(SIMB, 'if held > Decimal::ZERO && bar.low <= self.stop {', 'if held > Decimal::ZERO && bar.low < self.stop {')], SIM_TEST),
        case('B04 gap below stop sells at stop', [(SIMB, 'let base = bar.open.min(self.stop);', 'let base = self.stop;')], SIM_TEST),
        case('B05 take-profit on a high at the target', [(SIMB, '} else if bar.high > self.take_profit {', '} else if bar.high >= self.take_profit {')], SIM_TEST),
        case('B06 same-bar shares can take profit', [(SIMB, 'let held_before = self.held();', 'let held_before = self.qty;')], SIM_TEST),
        case('B07 no participation cap', [(SIMB, 'let qty = (self.qty - self.bought).min(cap);', 'let qty = self.qty - self.bought;')], SIM_TEST),
        case('B08 no slip on entry at open', [(SIMB, 'Some((ask_at_open + slip).min(self.entry))', 'Some(ask_at_open.min(self.entry))')], SIM_TEST),
        case('B09 take-profit at open below target', [(SIMB, 'Some((bid_at_open - slip).max(self.take_profit))', 'Some(bid_at_open - slip)')], SIM_TEST),
        case('B10 no one-tick floor', [(SIMB, 'let price = (base - p.half_spread - slip).max(p.tick);', 'let price = base - p.half_spread - slip;')], SIM_TEST),
        case('B11 take-profit after the stop', [(SIMB, 'fills.push(BarFill::Stop { qty: held, price });\n            return fills;', 'fills.push(BarFill::Stop { qty: held, price });')], SIM_TEST),
        case('N01 modify forgets the size taken', [(SIME, 'w.queue_ahead = None;\n        w.checked = false;\n        out.push(Output::Modified {', 'w.queue_ahead = None;\n        w.used = None;\n        w.checked = false;\n        out.push(Output::Modified {')], SIM_TEST),
        case('N02 open keeps the size taken yesterday', [(SIME, 'w.checked = false;\n                    w.used = None;\n                }', 'w.checked = false;\n                }')], SIM_TEST),
        # Beyond the spike's list: the order checks, what a fill reports, and the defaults Doc 9 names.
        case('S1 a duplicate order id accepted', [(SIME, 'if self.orders.contains_key(&o.id) {\n            return Some("duplicate order id");', 'if false {\n            return Some("duplicate order id");')], SIM_TEST),
        case('S2 a fraction of a share accepted', [(SIME, ' || !o.qty.fract().is_zero()', '')], SIM_TEST),
        case('S3 a zero quantity accepted', [(SIME, 'if o.qty <= Decimal::ZERO ||', 'if o.qty < Decimal::ZERO ||')], SIM_TEST),
        case('S4 a zero price accepted', [(SIME, 'if price <= Decimal::ZERO {', 'if price < Decimal::ZERO {')], SIM_TEST),
        case('S5 a buy stop accepted', [(SIME, '&& o.side == Side::Buy {', '&& o.side == Side::Buy && false {')], SIM_TEST),
        case('S6 a bracket with a repeated leg id accepted', [(SIME, 'if e.id == tp.id || e.id == s.id || tp.id == s.id {', 'if e.id == tp.id {')], SIM_TEST),
        case('S7 only the entry of a refused bracket reported', [(SIME, 'for id in [entry.id, take_profit.id, stop.id] {\n                out.push(Output::Rejected { t, id, why });', 'for id in [entry.id] {\n                out.push(Output::Rejected { t, id, why });')], SIM_TEST),
        case('S8 a finished order modified', [(SIME, '        if w.done {\n            out.push(Output::Rejected {\n                t,\n                id,\n                why: "order is no longer working",\n            });\n            return;\n        }\n        if w.fired {', '        if w.fired {')], SIM_TEST),
        case('S9 a triggered stop modified', [(SIME, '        if w.fired {\n            out.push(Output::Rejected {', '        if false {\n            out.push(Output::Rejected {')], SIM_TEST),
        case('S10 cancelling a finished order not refused', [(SIME, '            if why == Why::Requested {\n', '            if false {\n')], SIM_TEST),
        case('S11 a fill records the bid and ask swapped', [(SIME, 'let (bid, ask) = (self.quote.map(|q| q.bid), self.quote.map(|q| q.ask));', 'let (bid, ask) = (self.quote.map(|q| q.ask), self.quote.map(|q| q.bid));')], SIM_TEST),
        case("S12 a fill doesn't name its order's version", [(SIME, '            version: w.version,\n            qty,', '            version: 0,\n            qty,')], SIM_TEST),
        case('S13 the 300 ms arrival', [(SIME, '            arrival_ms: 300,\n', '            arrival_ms: 200,\n')], SIM_TEST),
        case('S14 the 250 ms stop delay', [(SIME, '            stop_ms: 250,\n', '            stop_ms: 150,\n')], SIM_TEST),
        case('S15 the book walked one level further', [(SIME, 'const MAX_LEVELS: u32 = 20;', 'const MAX_LEVELS: u32 = 21;')], SIM_TEST),
    ],
    "strategy": [
        # What each strategy does (B23), with the hash pin skipped.
        case("G1 ORB's range one minute longer", [(SO, 'let range_minutes = whole(p.range_minutes);', 'let range_minutes = whole(p.range_minutes) + 1;')], STRAT_BEHAVIOUR),
        case('G2 ORB enters with a bar missing from the range', [(SO, 's.range_bars != range_minutes', 's.range_bars == 0')], STRAT_BEHAVIOUR),
        case('G3 ORB counts a close at the range high as a breakout', [(SO, 'if bar.close > high && bar.close > vwap', 'if bar.close >= high && bar.close > vwap')], STRAT_BEHAVIOUR),
        case('G4 ORB ignores VWAP', [(SO, 'bar.close > high && bar.close > vwap && rv', 'bar.close > high && (bar.close > vwap || true) && rv')], STRAT_BEHAVIOUR),
        case('G5 ORB ignores relative volume', [(SO, 'rv >= p.rel_volume {', '(rv >= p.rel_volume || true) {')], STRAT_BEHAVIOUR),
        case('G6 ORB enters at its deadline', [(SO, 'Decimal::from(f.minute) >= p.deadline_minute', 'Decimal::from(f.minute) > p.deadline_minute')], STRAT_BEHAVIOUR),
        case('G7 ORB ignores stop_at_mid', [(SO, 'let stop = if p.stop_at_mid.is_zero() {', 'let stop = if true || p.stop_at_mid.is_zero() {')], STRAT_BEHAVIOUR),
        case('G8 ORB ignores the maximum stop', [(SO, 'Some(p.max_stop_pct),', 'None,')], STRAT_BEHAVIOUR),
        case('G9 ORB enters more than once a day', [(SO, '                s.entered = true;\n', '')], STRAT_BEHAVIOUR),
        case('G10 ORB enters with a position open', [(SO, 'if position.is_some() || s.entered', 'if s.entered')], STRAT_BEHAVIOUR),
        case("G11 ORB carries yesterday's range into today", [(SO, 'let mut s = if f.minute <= state.last_minute {', 'let mut s = if false && f.minute <= state.last_minute {')], STRAT_BEHAVIOUR),
        case("G12 VWAP Reclaim's run one minute short", [(ST_VWAP, 'if Decimal::from(below) < p.min_minutes_below', 'if Decimal::from(below) + Decimal::ONE < p.min_minutes_below')], STRAT_BEHAVIOUR),
        case('G13 VWAP Reclaim counts a close at VWAP as below it', [(ST_VWAP, 'if bar.close < vwap {', 'if bar.close <= vwap {')], STRAT_BEHAVIOUR),
        case('G14 VWAP Reclaim enters on a close at VWAP', [(ST_VWAP, 'if bar.close == vwap || position.is_some()', 'if position.is_some()')], STRAT_BEHAVIOUR),
        case("G15 VWAP Reclaim ignores yesterday's close", [(ST_VWAP, '            || !f.prev_close.is_some_and(|pc| bar.close > pc)\n', '')], STRAT_BEHAVIOUR),
        case('G16 VWAP Reclaim enters at its deadline', [(ST_VWAP, '|| Decimal::from(f.minute) >= p.deadline_minute', '|| Decimal::from(f.minute) > p.deadline_minute')], STRAT_BEHAVIOUR),
        case('G17 VWAP Reclaim ignores relative volume', [(ST_VWAP, '            || !f.rel_volume.is_some_and(|rv| rv >= p.rel_volume)\n', '')], STRAT_BEHAVIOUR),
        case("G18 VWAP Reclaim's lookback one bar longer", [(ST_VWAP, 'let lookback = whole(p.lookback_bars) as usize;', 'let lookback = whole(p.lookback_bars) as usize + 1;')], STRAT_BEHAVIOUR),
        case("G19 VWAP Reclaim's lookback leaves out the entry bar", [(ST_VWAP, 's.lows[s.lows.len() - lookback..]', 's.lows[s.lows.len() - lookback..s.lows.len() - 1]')], STRAT_BEHAVIOUR),
        case('G20 VWAP Reclaim enters more than once a day', [(ST_VWAP, 'if bar.close == vwap || position.is_some() || s.entered {', 'if bar.close == vwap || position.is_some() {')], STRAT_BEHAVIOUR),
        case('G21 Trend Pullback enters at 10:00', [(ST, 'if s.entered || f.minute <= AFTER_MINUTE {', 'if s.entered || f.minute < AFTER_MINUTE {')], STRAT_BEHAVIOUR),
        case("G22 Trend Pullback ignores yesterday's close against the 50-day average", [(ST, 'let uptrend = prev > sma50 &&', 'let uptrend = (prev > sma50 || true) &&')], STRAT_BEHAVIOUR),
        case('G23 Trend Pullback ignores the 20-day average', [(ST, '&& sma20 > sma50 &&', '&& (sma20 > sma50 || true) &&')], STRAT_BEHAVIOUR),
        case('G24 Trend Pullback takes an RSI at its maximum', [(ST, 'rsi2 < p.rsi2_max', 'rsi2 <= p.rsi2_max')], STRAT_BEHAVIOUR),
        case('G25 Trend Pullback ignores VWAP', [(ST, '            && bar.close > vwap\n', '            && (bar.close > vwap || true)\n')], STRAT_BEHAVIOUR),
        case('G26 Trend Pullback ignores the ATR multiple', [(ST, 'bar.close - p.atr_mult * atr,', 'bar.close - atr,')], STRAT_BEHAVIOUR),
        case("G27 Trend Pullback's break-even needs more than 1R", [(ST, '>= p.breakeven_r * (pos.avg_cost - stop)', '> p.breakeven_r * (pos.avg_cost - stop)')], STRAT_BEHAVIOUR),
        case('G28 Trend Pullback moves to break-even with it turned off', [(ST, '                && !p.breakeven_r.is_zero()\n', '')], STRAT_BEHAVIOUR),
        case('G29 Trend Pullback moves a stop already at break-even again', [(ST, 'pos.stop.filter(|st| *st < pos.avg_cost)', 'pos.stop')], STRAT_BEHAVIOUR),
        case("G30 Trend Pullback's time stop a day late", [(ST, 'Decimal::from(pos.days_held) >= p.max_days', 'Decimal::from(pos.days_held) > p.max_days')], STRAT_BEHAVIOUR),
        case("G31 Trend Pullback's time stop at any time of day", [(ST, 'if f.hold_or_exit_due && Decimal::from(pos.days_held)', 'if Decimal::from(pos.days_held)')], STRAT_BEHAVIOUR),
        case('G32 Breakout Swing refuses yesterday exactly at the near-high limit', [(SB, 'prev * hundred >= high20 * (hundred - p.near_high_pct)', 'prev * hundred > high20 * (hundred - p.near_high_pct)')], STRAT_BEHAVIOUR),
        case('G33 Breakout Swing ignores the 50-day average', [(SB, 'near && prev > sma50 &&', 'near && (prev > sma50 || true) &&')], STRAT_BEHAVIOUR),
        case('G34 Breakout Swing counts a close at the 20-day high as a breakout', [(SB, 'bar.close > high20 &&', 'bar.close >= high20 &&')], STRAT_BEHAVIOUR),
        case('G35 Breakout Swing ignores relative volume', [(SB, 'rv >= p.rel_volume {', '(rv >= p.rel_volume || true) {')], STRAT_BEHAVIOUR),
        case('G36 Breakout Swing ignores the ATR multiple', [(SB, 'high20 - p.atr_mult * atr,', 'high20 - atr,')], STRAT_BEHAVIOUR),
        case('G37 Breakout Swing enters at its deadline', [(SB, 'Decimal::from(f.minute) >= p.deadline_minute', 'Decimal::from(f.minute) > p.deadline_minute')], STRAT_BEHAVIOUR),
        case('G38 Breakout Swing trails before 1R', [(SB, 'highest - pos.avg_cost >= risk', 'highest - pos.avg_cost >= risk / Decimal::TWO')], STRAT_BEHAVIOUR),
        case("G39 Breakout Swing's trail moves the stop down", [(SB, 'if trail > current {', 'if trail != current {')], STRAT_BEHAVIOUR),
        case('G40 Breakout Swing forgets the highest close overnight', [(SB, '        if f.minute <= s.last_minute {\n            s.entered = false;\n', '        if f.minute <= s.last_minute {\n            s.entered = false;\n            s.highest_close = None;\n')], STRAT_BEHAVIOUR),
        case('G41 Breakout Swing measures 1R from the trailed stop', [(SB, 'let initial = s.initial_stop.or(pos.stop);', 'let initial = pos.stop;')], STRAT_BEHAVIOUR),
        case("G42 Breakout Swing trails by the entry's ATR multiple", [(SB, 'floor_cent(highest - p.trail_atr * atr)', 'floor_cent(highest - p.atr_mult * atr)')], STRAT_BEHAVIOUR),
        case('G43 Breakout Swing sets a target with it turned off', [(SB, 'let target = (!p.target_r.is_zero()).then_some(p.target_r);', 'let target = Some(p.target_r);')], STRAT_BEHAVIOUR),
        case("G44 Breakout Swing's time stop a day late", [(SB, 'Decimal::from(pos.days_held) >= p.max_days', 'Decimal::from(pos.days_held) > p.max_days')], STRAT_BEHAVIOUR),
        case('G45 stops rounded to the nearest cent', [(SC, 'x.round_dp_with_strategy(2, RoundingStrategy::ToNegativeInfinity)', 'x.round_dp_with_strategy(2, RoundingStrategy::MidpointNearestEven)')], STRAT_BEHAVIOUR),
        case('G46 a break-even stop rounded down', [(SC, 'x.round_dp_with_strategy(2, RoundingStrategy::ToPositiveInfinity)', 'x.round_dp_with_strategy(2, RoundingStrategy::ToNegativeInfinity)')], STRAT_BEHAVIOUR),
        case('G47 a stop at the price accepted', [(SC, '|| stop >= close {', '|| stop > close {')], STRAT_BEHAVIOUR),
        case('G48 a stop of zero accepted', [(SC, 'if stop <= Decimal::ZERO ||', 'if stop < Decimal::ZERO ||')], STRAT_BEHAVIOUR),
        case('G49 a stop exactly at the maximum refused', [(SC, 'risk * Decimal::ONE_HUNDRED > m * close', 'risk * Decimal::ONE_HUNDRED >= m * close')], STRAT_BEHAVIOUR),
        case('G50 the target measured from the stop', [(SC, 'floor_cent(close + r * risk)', 'floor_cent(stop + r * risk)')], STRAT_BEHAVIOUR),
        case('G51 parameters not checked against the envelope', [(SC, 'range.check(*value)?;', 'let _ = range.check(*value);')], STRAT_BEHAVIOUR),
        case('G52 the moving average divides by n + 1', [(SI, 'Some(sum / Decimal::from(n))', 'Some(sum / Decimal::from(n + 1))')], STRAT_BEHAVIOUR),
        case("G53 RSI's gains averaged without Wilder's smoothing", [(SI, 'avg_gain = (avg_gain * (nd - Decimal::ONE) + gain(c)) / nd;', 'avg_gain = (avg_gain + gain(c)) / Decimal::TWO;')], STRAT_BEHAVIOUR),
        case('G54 a flat RSI is 100', [(SI, '            Decimal::from(50)\n', '            hundred\n')], STRAT_BEHAVIOUR),
        case('G55 the true range ignores gaps', [(SI, '    (bar.high - bar.low)\n        .max((bar.high - prev_close).abs())\n        .max((bar.low - prev_close).abs())', '    (bar.high - bar.low).max(prev_close - prev_close)')], STRAT_BEHAVIOUR),
        case('G56 ATR seeded from the first true range', [(SI, 'let mut a: Decimal = trs[..n].iter().sum::<Decimal>() / nd;', 'let mut a: Decimal = trs[0];')], STRAT_BEHAVIOUR),
        case('G57 VWAP from closes', [(SI, 'let typical = (bar.high + bar.low + bar.close) / Decimal::from(3);', 'let typical = bar.close;')], STRAT_BEHAVIOUR),
        case('G58 relative volume with fewer than 10 sessions', [(SI, 'if n < REL_VOLUME_SESSIONS || minute == 0 {', 'if n == 0 || minute == 0 {'), (SI, 'self.volume_history[n - REL_VOLUME_SESSIONS..]', 'self.volume_history[n.saturating_sub(REL_VOLUME_SESSIONS)..]'), (SI, 'sma(&same_minute?, REL_VOLUME_SESSIONS)', 'sma(&same_minute?, n.min(REL_VOLUME_SESSIONS))')], STRAT_BEHAVIOUR),
        case('G59 relative volume counts a missing minute as 0', [(SI, '.map(|s| s.get(i).copied())', '.map(|s| Some(s.get(i).copied().unwrap_or(Decimal::ZERO)))')], STRAT_BEHAVIOUR),
        case('G60 the 20-day high from closes', [(SI, 'bars[bars.len() - n..].iter().map(|b| b.high).max()', 'bars[bars.len() - n..].iter().map(|b| b.close).max()')], STRAT_BEHAVIOUR),
        case("G61 yesterday's close taken from the oldest day", [(SI, 'prev_close: closes.last().copied(),', 'prev_close: closes.first().copied(),')], STRAT_BEHAVIOUR),
        case('G62 the 2-period RSI over 3', [(SI, 'rsi2: rsi(&closes, 2),', 'rsi2: rsi(&closes, 3),')], STRAT_BEHAVIOUR),
        case('G63 the 14-day ATR over 13', [(SI, 'atr14: atr(daily, 14),', 'atr14: atr(daily, 13),')], STRAT_BEHAVIOUR),
        case('G64 a horizon written the wrong way round', [(ST_LIB, 'Horizon::Intraday => "INTRADAY",', 'Horizon::Intraday => "MULTIDAY",')], STRAT_BEHAVIOUR),
        # Any change to a strategy's code, even a comment, fails the pin.
        case('G65 a comment added to ORB', [(SO, 'pub struct Orb;', '// A comment, which changes the code all the same.\npub struct Orb;')], STRAT_PIN, PINNED),
        case('G66 a comment added to the shared indicators', [(SI, '/// The mean of the last `n` values.', '/// The mean of the last `n` values, the plain average.')], STRAT_PIN, PINNED),
        case('G67 the hash leaves out the shared code', [(ST_LIB, 'for part in std::iter::once(own).chain(SHARED) {', 'for part in std::iter::once(own).chain(SHARED.into_iter().take(0)) {')], STRAT_PIN, PINNED),
    ],
    "backtest": [
        # B65 (BT-1 to BT-3): the same trades as the Virtual replay, no look-ahead, AI off.
        # Not planted: the clock's work before a minute's prices instead of after. On the test's five sessions both
        # orders give the same trades, so no test pins the order within a minute.
        case("BT2 prices seen a minute early", [(EBT, "if at(e).is_some_and(|when| when > t) {", "if at(e).is_some_and(|when| when > t + Duration::minutes(1)) {")], BT_TEST),
        case("BT3 the day's USD.CAD not set", [(EBT, "        engine.set_fx(day.fx.0, day.fx.1);\n", "")], BT_TEST),
        case("BT4 a refused plan runs as if it traded nothing", [(EBT, 'find(|c| c.outcome != "OK")', 'find(|c| c.outcome == "NEVER")')], BT_TEST),
        case("BT5 the script's answers cost money", [(EBT, "        Ok(Answer::new(answer.to_string(), Decimal::ZERO))", "        Ok(Answer::new(answer.to_string(), Decimal::new(1, 2)))")], BT_TEST),
        case("BT6 a stock nobody named is traded", [(EBT, '"symbol": s, "strategy": "NO_TRADE", "params": [], "confidence": 1.0,', '"symbol": s, "strategy": "ORB_V1", "params": [], "confidence": 1.0,')], BT_TEST),
        case("BT7 the stock's own spread ignored", [(EBT, "            .unwrap_or(default_half_spread)\n", "            .map_or(default_half_spread, |_| default_half_spread)\n")], BT_TEST),
        case("BT8 a made-up quote at its bar's start", [(EBT, "            at: b.end(),", "            at: b.start,")], BT_TEST),
        case("BT9 the earlier sessions not given to the strategies", [(EBT, "    for (symbol, h) in history {\n        engine.seed_history(symbol, h.daily.clone(), h.volumes.clone());\n", "    for (symbol, h) in history {\n        let _ = (symbol, h);\n")], BT_TEST),
        case("BT10 sessions in any order", [(EBT, "        if pair[1].date <= pair[0].date {", "        if pair[1].date < pair[0].date - Duration::days(400) {")], BT_TEST),
        case("BT11 a made-up quote one cent wide whatever the spread", [(EBT, "            ask: (b.close + half).max(bid),", "            ask: bid + cent,")], BT_TEST),
        case("BT12 a made-up quote shows the whole bar's volume", [(EBT, "let size = (b.volume * QUOTE_SIZE_SHARE).floor().max(ROUND_LOT);", "let size = b.volume.floor().max(ROUND_LOT);")], BT_TEST),
        case("BT13 the run stops at the close, before the after-close work", [(EBT, "const AFTER_CLOSE_MIN: i64 = 70;", "const AFTER_CLOSE_MIN: i64 = 0;")], BT_TEST),
        # A run of many days: each morning's own history, and what the relative-volume check looks back on.
        case("BT14 a day's own history never given to the strategies", [(EBT, "        for (symbol, h) in &day.history {\n            engine.seed_history(symbol, h.daily.clone(), h.volumes.clone());\n        }\n", "")], BT_TEST),
        case("BT15 a session's volumes go on past a missing minute", [(EBT, "            if *start != next {\n                break;\n            }\n", "")], BT_TEST),
        case("BT16 a session's volumes take in what comes after its close", [(EBT, "day.range(s.open..s.close)", "day.range(s.open..)")], BT_TEST),
        # The route (BT-1 to BT-4): what it accepts, what each morning reads, and what the result says.
        case("AB1 today's unfinished session runs", [(ABT, "    if req.to >= today {", "    if req.to > today {")], ABT_TEST),
        case("AB2 sixty-one sessions run", [(ABT, "    if sessions.len() > MAX_SESSIONS {", "    if sessions.len() > MAX_SESSIONS + 1 {")], ABT_TEST),
        case("AB3 NO_TRADE accepted as a strategy", [(ABT, ".find(|i| i.code == wanted && can_run(i))", ".find(|i| i.code == wanted)")], ABT_TEST),
        case("AB4 a parameter outside its range accepted", [(ABT, "range.check(*value)", "range.check(range.default)")], ABT_TEST),
        case("AB5 a stock listed twice accepted", [(ABT, "if !seen.insert(symbol.clone()) {", "if !seen.insert(symbol.clone()) && symbol.as_str().is_empty() {")], ABT_TEST),
        case("AB6 a morning sees its own day's daily bar", [(ABT, ".filter(|b| b.start_utc.date_naive() < date)", ".filter(|b| b.start_utc.date_naive() <= date)")], ABT_TEST),
        case("AB7 a morning sees its own day's volumes", [(ABT, ".flat_map(|m| m.range(..date))", ".flat_map(|m| m.range(..=date))")], ABT_TEST),
        case("AB8 the minutes before the first session not read", [(ABT, "sessions_back(cal, first, VOLUME_SESSIONS)", "sessions_back(cal, first, 0)")], ABT_TEST),
        case("AB9 a session is given the later sessions' bars", [(ABT, ".filter(|b| b.start_utc >= open && b.start_utc < close)", ".filter(|b| b.start_utc >= open)")], ABT_TEST),
        case("AB10 the request's half spread ignored", [(ABT, "backtest::with_quotes(bars, &half, checked.half_spread)", "backtest::with_quotes(bars, &half, DEFAULT_HALF_SPREAD)")], ABT_TEST),
        case("AB11 the request's USD.CAD ignored", [(ABT, "fx: (checked.usd_cad, checked.usd_cad),", "fx: (Decimal::ONE, Decimal::ONE),")], ABT_TEST),
        case("AB12 open trades not counted", [(ABT, "            open = open.saturating_add(1);\n", "")], ABT_TEST),
        case("AB13 the comparison mixes a strategy's versions", [(ABT, "            && t.strategy_version.and_then(|v| u32::try_from(v).ok()) == Some(version)\n", "")], ABT_TEST),
        case("AB14 Paper's side reads Virtual's journal", [(ABT, "journal(&st, Env::Paper, code, version)", "journal(&st, Env::Virtual, code, version)")], ABT_TEST),
        case("AB15 the survivorship note dropped", [(ABT, '"Survivorship: only stocks', '"Only stocks')], ABT_TEST),
        case("AB16 sessions without bars not reported", [(ABT, "            if today.is_empty() {\n", "            if today.is_empty() && bars.len() > usize::MAX - 1 {\n")], ABT_TEST),
        case("AB17 a second run starts while one is going", [(ABT, "let Ok(_one) = st.backtest.try_lock() else {", "let Ok(_one) = std::sync::Arc::new(tokio::sync::Mutex::new(())).try_lock_owned() else {")], ABT_TEST),
        case("AB18 a run with no bars at all gives an empty result", [(ABT, "    if stocks.iter().all(|s| s.bars == 0) {", "    if stocks.is_empty() {")], ABT_TEST),
        case("AB19 a stock listed only in CAD runs", [(ABT, '.find(|l| l.currency == "USD")', ".find(|l| !l.currency.is_empty())")], ABT_TEST),
        case("AB20 the strategy asked for without its version", [(ABT, 'strategy: format!("{}_V{}", c.code, c.version),', "strategy: c.code.to_string(),")], ABT_TEST),
        case("AB21 the parameters you typed not used", [(ABT, "                        params: c.params.clone(),", "                        params: Vec::new(),")], ABT_TEST),
        case("AB22 the ending equity is the starting capital", [(ABT, "|d| d.equity_cad", "|_| review::cents(checked.starting_cad)")], ABT_TEST),
        case("AB23 more daily bars than the service reads", [(ABT, "let n = daily.len().saturating_sub(DAILY_SESSIONS);", "let n = daily.len().saturating_sub(DAILY_SESSIONS + 5);")], ABT_TEST),
        case("AB24 a tenth of the smallest capital accepted", [(ABT, "req.starting_capital_cad < d(1_000)", "req.starting_capital_cad < d(100)")], ABT_TEST),
        case("AB25 the list of strategies offers NO_TRADE", [(ABT, "        .into_iter()\n        .filter(can_run)\n        .map(|i| StrategyChoice {", "        .into_iter()\n        .map(|i| StrategyChoice {")], ABT_TEST),
        case("AB26 a trade's result in USD shown as CAD", [(ABT, "trading_pnl_cad: Some(c.trading_pnl_cad),", "trading_pnl_cad: Some(c.net_usd),")], ABT_TEST),
        case("AB27 the journals' trades of every strategy compared", [(ABT, "&& t.strategy.as_deref() == Some(code)", "&& t.strategy.is_some()")], ABT_TEST, same="the journal query itself asks for that strategy's trades, so the check after it only guards against a backend that ignores the filter"),
        case("AB28 the backtest's side counts every strategy's trades", [(ABT, "r.strategy.as_deref() == Some(code) && r.strategy_version == Some(version)", "r.strategy.is_some()")], ABT_TEST),
    ],
    "engine": [
        # The bot's triggers (Doc 5, 5.3).
        case('E1 the emergency stop clears by itself', [(EBOT, '                | Trigger::DailyLoss\n        )', '                | Trigger::DailyLoss\n                | Trigger::Halt\n        )')], ENGINE_TEST),
        case('E2 a resolved trigger comes back Running, not Paused', [(EBOT, '            self.back_paused = true;', '            self.back_paused = false;')], ENGINE_TEST),
        case('E3 a Paused bot not suspended by a trigger', [(EBOT, '            State::Running | State::Paused => {\n                self.target = self.state;', '            State::Running => {\n                self.target = self.state;')], ENGINE_TEST),
        case('E4 a bot ready with a trigger raised runs anyway', [(EBOT, '        if self.triggers.is_empty() {\n            self.go(target, why)', '        if true {\n            self.go(target, why)')], ENGINE_TEST),
        # The health checks behind them (Doc 10, 10.5).
        case('E5 the database trigger clears without a reconciliation', [(EMON, '                self.healthy_for(check, now, DATABASE_CLEAR_MS)\n                    && self.reconciled_after(env, latch.since, now)', '                self.healthy_for(check, now, DATABASE_CLEAR_MS)')], ENGINE_TEST),
        case('E6 the database trigger clears after 30 s', [(EMON, 'pub const DATABASE_CLEAR_MS: Millis = 60_000;', 'pub const DATABASE_CLEAR_MS: Millis = 30_000;')], ENGINE_TEST),
        case('E7 the clock trigger clears after a minute', [(EMON, 'pub const CLOCK_CLEAR_MS: Millis = 300_000;', 'pub const CLOCK_CLEAR_MS: Millis = 60_000;')], ENGINE_TEST),
        case("E8 a failure while recovering doesn't restart the count", [(EMON, '            self.recovered.insert(check, None);', '            self.recovered.entry(check).or_insert(None);')], ENGINE_TEST),
        case('E9 a reconciliation that differs clears by itself', [(EMON, '        (Check::Reconciled(_), Why::Down(_)) => Trigger::ReconMismatch,', '        (Check::Reconciled(_), Why::Down(_)) => Trigger::Unchecked,')], ENGINE_TEST),
        case('E10 the disk trigger clears at 5% free', [(EMON, 'pub const DISK_CLEAR_PCT: Decimal = Decimal::from_parts(10, 0, 0, false, 0);', 'pub const DISK_CLEAR_PCT: Decimal = Decimal::from_parts(5, 0, 0, false, 0);')], ENGINE_TEST),
        # The engine's own rules.
        case('E11 triggers latched before the bot was ever ready', [(EENG, '        if self.ready_once {\n            let now: BTreeSet<Trigger>', '        if true {\n            let now: BTreeSet<Trigger>')], ENGINE_TEST),
        case('E12 the daily loss limit never lifts', [(EENG, '            self.bot.clear(Trigger::DailyLoss);\n', '')], ENGINE_TEST),
        case('E13 the daily loss limit at twice its size', [(EENG, '        if -f.trading_pnl_cad >= loss_cap && ', '        if -f.trading_pnl_cad >= loss_cap * Decimal::TWO && ')], ENGINE_TEST),
        case('E14 no reconciliation while an outage trigger waits', [(EENG, '        .any(|t| self.bot.triggers().contains(t));\n        if !V::BROKER', '        .any(|_| false);\n        if !V::BROKER')], ENGINE_TEST),
        case('E15 a trigger that clears by itself may be resolved', [(EENG, '        if t.clears_by_itself() {\n            return Err(format!("{} clears by itself", t.code()));', '        if false {\n            return Err(format!("{} clears by itself", t.code()));')], ENGINE_TEST),
        case("E16 a trigger that isn't raised may be resolved", [(EENG, '        if !self.bot.triggers().contains(&t) {\n            return Err(format!("{} is not raised", t.code()));', '        if false {\n            return Err(format!("{} is not raised", t.code()));')], ENGINE_TEST),
        case('E17 the spend cap alerts at every skip', [(EENG, '                    first: true,\n                    cap_usd,', '                    first: _,\n                    cap_usd,')], ENGINE_TEST),
        case('E18 the hourly call every hour', [(EENG, '        if !why.is_empty() {\n            self.reevaluate(AiPurpose::Hourly', '        if true {\n            self.reevaluate(AiPurpose::Hourly')], ENGINE_TEST),
        case("E19 the retry doesn't say what was wrong", [(EENG, '                    fix.take(),\n                    attempt,\n                    trigger.clone(),', '                    None,\n                    attempt,\n                    trigger.clone(),')], ENGINE_TEST),
        case('E20 no retry for a bad answer', [(EENG, '                Err(r) => {\n                    self.outcome(attempt, r.outcome());\n                    fix = Some(correction(&r));\n                }\n            }\n        }\n        None\n    }\n\n    fn apply_assignments', '                Err(r) => {\n                    self.outcome(attempt, r.outcome());\n                    fix = None;\n                    let _ = correction(&r);\n                }\n            }\n        }\n        None\n    }\n\n    fn apply_assignments')], ENGINE_TEST),
        case('E21 a failed hold-or-exit call exits everything', [(EENG, '                        ranks.insert(s.clone(), i as u32 + 1);', '                        let _ = i;\n                        exits.push((s.clone(), ExitReason::Risk, "NO_VALID_ANSWER".into(), Actor::System));')], ENGINE_TEST),
        case('E22 the morning exits go at the open, not after the first bar', [(EENG, '            if let Some(t) = self.today.as_mut() {\n                t.exits_after_first_bar = exits;\n            }', '            let cx = self.context();\n            for s in exits {\n                self.desk.start_exit(&s, ExitReason::AiExit, Purpose::Exit, &cx).await;\n            }\n            self.after_desk();')], ENGINE_TEST),
        # The desk (Doc 5, 5.5).
        case('E23 prices rounded up to the cent', [(EDESK, '    x.round_dp_with_strategy(2, RoundingStrategy::ToNegativeInfinity)', '    x.round_dp_with_strategy(2, RoundingStrategy::ToPositiveInfinity)')], ENGINE_TEST),
        case('E24 the exit sells while the target still works', [(EDESK, '        let legs: Vec<IntentId> = [st.stop, st.target]', '        let legs: Vec<IntentId> = [st.stop]')], ENGINE_TEST),
        case("E25 the exit sells once one leg is gone, not both", [(EDESK, '        if !legs.is_empty() {\n            if !w.legs_cancelled {', '        if !legs.is_empty() && !w.legs_cancelled {\n            if !w.legs_cancelled {')], ENGINE_TEST,
             same="the simulator confirms the second cancel before any fill can follow the first, so selling after one confirmation sells once here too (desk test an_exit_racing_a_target_fill_still_sells_once); the wait matters with a broker whose cancels can come late, Paper and Live"),
        case('E26 the last exit try at the usual price', [(EDESK, '        cent_down(bid * Decimal::new(99, 2))', '        cent_down(bid - five_bp(bid))')], ENGINE_TEST),
        case('E27 the last exit try one try later', [(EDESK, 'pub const EXIT_LAST_TRY: u32 = 4;', 'pub const EXIT_LAST_TRY: u32 = 5;')], ENGINE_TEST),
        case('E28 an entry works for two minutes', [(EDESK, 'pub const ENTRY_TIMEOUT: TimeDelta = TimeDelta::seconds(60);', 'pub const ENTRY_TIMEOUT: TimeDelta = TimeDelta::seconds(120);')], ENGINE_TEST),
        case('E29 a stop moved down', [(EDESK, '        if to <= leg.price {', '        if to == leg.price {')], ENGINE_TEST),
        case('E30 a strategy panic takes the desk down', [(EDESK, '        let result = catch_unwind(AssertUnwindSafe(|| {\n            runner.step(bar, &f, view.as_ref(), &backdrop)\n        }));', '        let result = catch_unwind(AssertUnwindSafe(|| ()))\n            .map(|()| runner.step(bar, &f, view.as_ref(), &backdrop));')], ENGINE_TEST),
        case('E31 a signal acts on a quote from before the bar', [(EDESK, '            .is_some_and(|q| t - q.at <= age && q.at - t <= age)', '            .is_some_and(|q| q.at - t <= age)')], ENGINE_TEST),
        case("E32 the morning check doesn't place missing stops", [(EDESK, '            .filter(|(_, st)| st.stop.is_none() && st.exit.is_none())', '            .filter(|(_, st)| st.stop.is_none() && st.exit.is_none() && false)')], ENGINE_TEST),
        case('E33 an entry sent with entries closed', [(EENTRY, '    if !cx.entries_open {\n        // The risk check saw', '    if false {\n        // The risk check saw')], ENGINE_TEST,
             same="the risk check refuses first whenever entries are closed (R01 health, R03 the halt and the bot's status, R04 and R05 the latched limits), so the desk's own guard is defence in depth"),
        case('E34 the entry pays up to 1% over the close', [(EDESK, 'pub const MAX_ENTRY_SLIPPAGE_PCT: Decimal = Decimal::from_parts(25, 0, 0, false, 2);', 'pub const MAX_ENTRY_SLIPPAGE_PCT: Decimal = Decimal::from_parts(100, 0, 0, false, 2);')], ENGINE_TEST),
        # The day's schedule, the snapshot and the watchdog.
        case('E35 an event run after its time has gone', [(ESCH, '            out.push(if now < i.until {', '            out.push(if true {')], ENGINE_TEST),
        case('E36 trading P&L without the fees', [(ESNAP, '    let trading = realized_usd * r1 + (unr1 - unr0) * r1 - fees_cad;', '    let trading = realized_usd * r1 + (unr1 - unr0) * r1;')], ENGINE_TEST),
        case('E37 unrealized P&L valued at the old rate', [(ESNAP, '    let trading = realized_usd * r1 + (unr1 - unr0) * r1 - fees_cad;', '    let r0 = prev.map_or(r1, |p| p.usd_cad);\n    let trading = realized_usd * r1 + unr1 * r1 - unr0 * r0 - fees_cad;')], ENGINE_TEST),
        case('E38 the high-water mark forgets the peak', [(ESNAP, '        .max(te)\n        .max(Decimal::ZERO);', '        .min(te)\n        .max(Decimal::ZERO);')], ENGINE_TEST),
        case('E40 the first peak is the first close, not the capital', [(ESNAP, '    let hwm = (prev.map_or(Decimal::ZERO, |p| p.high_water_mark_cad) + flows)', '    let hwm = (prev.map_or(Decimal::ZERO, |p| p.high_water_mark_cad))')], ENGINE_TEST),
        case('E41 resolving the drawdown limit keeps the old peak', [(EENG, '            self.peak_base = Some(f.trading_equity_cad - f.flows_cad);', '            let _ = f.flows_cad;')], ENGINE_TEST),
        case("E42 the new drawdown period doesn't reach the day's snapshot", [(EENG, '        if let Some(base) = self.peak_base.take() {\n            snap = snapshot::with_peak_from(snap, base);\n        }', '        if let Some(base) = self.peak_base.take() {\n            let _ = base;\n        }')], ENGINE_TEST),
        case('E39 the watchdog still on during a shutdown', [(ESUP, '        self.stop_watchdog();\n        finish()', '        let r = finish();\n        self.stop_watchdog();\n        r')], ENGINE_TEST),
        # The loop that drives the engine in the service (B43 part 2): halts first, and the engine reads them itself.
        case("ED1 the engine doesn't read the halts itself", [(EENG, '            && !self.halted()\n            && self', '            && !self.halted\n            && self')], ENGINE_TEST, expect='the_engine_reads_the_halts_itself'),
        case('ED2 a resume not followed', [(EDRV, '        None if raised\n            && e.resolve(', '        None if false\n            && e.resolve(')], ENGINE_TEST, expect='its_resume_opens_them_again'),
        case('ED3 a halt from before the start waits', [(EDRV, '    follow(&mut engine, &first, &clock).await;\n', '    let _ = first;\n')], ENGINE_TEST, expect='a_halt_from_before_the_start_applies_first'),
        case("ED4 any environment's halt halts Virtual", [(EDRV, '    match set.why(Engine::<A, V>::HENV) {', '    match set.iter().next() {')], ENGINE_TEST, expect='another_environment_s_halt_leaves_virtual_trading'),
        case('ED5 the halts never followed after the start', [(EDRV, '                let set = halts.borrow_and_update().clone();\n                follow(&mut engine, &set, &clock).await;', '                let _ = halts.borrow_and_update().clone();')], ENGINE_TEST, expect='a_halt_closes_entries_at_once'),
        # The market data hub's events in front of the engine (B51).
        case("ED6 the hub's stale mark ignored", [(EDRV, '                    Input::Stale(s) => engine.stale(&s),', '                    Input::Stale(_) => {}')], ENGINE_TEST, expect='a_stale_feed_stops_entries'),
        case("ED7 a stale mark doesn't restart the count of fresh bars", [(EDESK, '            st.blocks.insert(Block::Stale);\n            st.fresh_bars = 0;', '            st.blocks.insert(Block::Stale);')], ENGINE_TEST, expect='two_fresh_bars_after_its_backfill'),
        # What the engine may trade and the dates it trades around (B52).
        case("UV1 a watched stock traded without Trade", [(EENG, "        let (watched, universe) = watched_and_traded(&self.approvals, self.trading_day());\n        Context {", "        let (watched, _) = watched_and_traded(&self.approvals, self.trading_day());\n        let universe = watched.clone();\n        Context {")], ENGINE_TEST, expect="a_stock_is_traded_only_on_an_approval_in_force_that_lets_it_trade"),
        case("UV2 a day's approval in force every day", [(EUNI, "        self.day.is_none_or(|d| d == day)", "        self.day.is_none_or(|_| true)")], ENGINE_TEST),
        case("UV3 a gap of exactly 30% taken as a split", [(EUNI, "    !recorded && gap_pct(last_close, open).is_some_and(|g| g > MISSED_SPLIT_GAP_PCT)", "    !recorded && gap_pct(last_close, open).is_some_and(|g| g >= MISSED_SPLIT_GAP_PCT)")], ENGINE_TEST),
        case("UV4 another stock's split covers the gap", [(EUNI, "        .any(|a| &a.symbol == symbol && a.ex_date == day);", "        .any(|a| a.ex_date == day);")], ENGINE_TEST),
        case("UV5 the earnings exit never asked", [(EENG, "                self.earnings_before_next_open(s),\n                h.horizon == Horizon::Intraday,", "                None,\n                h.horizon == Horizon::Intraday,")], ENGINE_TEST, expect="a_held_stock_reporting_before_the_next_open"),
        case("UV6 a held stock kept over its split", [(EENG, "                    && Some(a.ex_date) == next_session", "                    && Some(a.ex_date) == next_session\n                    && false")], ENGINE_TEST, expect="dividends_are_credited"),
        case("UV7 a dividend credited a day late", [(EENG, "            .filter(|(_, (pay, _))| *pay <= date)", "            .filter(|(_, (pay, _))| *pay < date)")], ENGINE_TEST, expect="dividends_are_credited"),
        case("UV8 a missed split doesn't pause the stock", [(EENG, "        if looks_like_missed_split(&self.actions, s, day, last, bar.open)\n            && self.desk.block(s, crate::desk::Block::Gap)", "        if looks_like_missed_split(&self.actions, s, day, last, bar.open)\n            && !self.desk.traded_today(s)")], ENGINE_TEST, expect="dividends_are_credited"),
        # The AI schedule and the Claude advisor (B53).
        case('EA1 event calls 5 minutes apart', [(EENG, 'pub const EVENT_GAP_SECS: i64 = 15 * 60;', 'pub const EVENT_GAP_SECS: i64 = 5 * 60;')], ENGINE_TEST),
        case('EA2 event calls after the hold-or-exit decision', [(EENG, '        if !t.morning_done || t.hold_exit_done {', '        if !t.morning_done {')], ENGINE_TEST),
        case('EA3 an event call before the morning call', [(EENG, '        if !t.morning_done || t.hold_exit_done {', '        if t.hold_exit_done {')], ENGINE_TEST),
        case('EA4 the approvals never cleared', [(EENG, '        if purpose != AiPurpose::HoldExit {\n            self.approved_since_last_call.clear();', '        if false {\n            self.approved_since_last_call.clear();')], ENGINE_TEST),
        case('EA5 a failure of unknown cost booked at nothing', [(EENG, '                        record.cost_usd = permit.worst_usd();\n                        self.spend.book_worst(permit, self.now)', '                        record.cost_usd = Decimal::ZERO;\n                        self.spend.book(permit, Decimal::ZERO, self.now)')], ENGINE_TEST),
        case('EA6 an unknown cost judged free', [(ECL, '        Billing::Unknown => None,', '        Billing::Unknown => Some(Decimal::ZERO),')], ENGINE_TEST),
        case('EA7 the worst case from half the tokens', [(EENG, '    body.to_text().len() as u64 + REQUEST_OVERHEAD_TOKENS\n', '    body.to_text().len() as u64 / 2 + REQUEST_OVERHEAD_TOKENS\n')], ENGINE_TEST),
        case('EA7b the worst case without the overhead allowance', [(EENG, '    body.to_text().len() as u64 + REQUEST_OVERHEAD_TOKENS\n', '    body.to_text().len() as u64\n')], ENGINE_TEST),
        case("EA8 the day's change without a live price", [(EPR, '        chg_pct: live.zip(prev_close)', '        chg_pct: last.zip(prev_close)')], ENGINE_TEST),
        case('EA9 relative volume over 9 sessions', [(EPR, 'f.volumes[n - REL_VOLUME_SESSIONS..]', 'f.volumes[n - REL_VOLUME_SESSIONS + 1..]')], ENGINE_TEST),
        case('EA10 a break-even trade counted as a win', [(EPR, '        let wins = trades.iter().filter(|t| t.net_usd > Decimal::ZERO).count();', '        let wins = trades.iter().filter(|t| t.net_usd >= Decimal::ZERO).count();')], ENGINE_TEST),
        case('EA11 the performance window one trade longer', [(EPR, '        if v.len() < PERFORMANCE_WINDOW {', '        if v.len() <= PERFORMANCE_WINDOW {')], ENGINE_TEST),
        case('EA12 NO_TRADE shown as NO_TRADE_V1', [(EENG, '            if code == ai::catalogue::NO_TRADE {\n                return code.to_string();', '            if false {\n                return code.to_string();')], ENGINE_TEST),
        case("EA13 a failure's attempts left out", [(ECL, '    let tries = if ex.tries > 1 {', '    let tries = if ex.tries > 100 {')], ENGINE_TEST),
    ],
    # A commission that arrives after its fill (the Paper desk stage, part 1).
    "paper-recon": [
        case("RC1 an order found never sent is forgotten", [(EDESK, '            .filter(|(_, o)| !o.ended || o.never_sent)', '            .filter(|(_, o)| !o.ended)')], PD_TEST),
        case("RC2 an order IBKR never confirmed counts as working", [(EDESK, '                    } else if o.acked {\n                        reconcile::Saved::Working', '                    } else if true {\n                        reconcile::Saved::Working')], PD_TEST),
        case("RC3 a child's entry isn't told to the check", [(EDESK, '                    parent: o.parent.map(|p| p.to_string()),', '                    parent: None,')], PD_TEST),
        case("RC4 no order counts as a protective stop", [(EDESK, '                    protective_stop: o.purpose == Purpose::Stop,', '                    protective_stop: false,')], PD_TEST),
        case("RC5 a sale counts as shares bought in the check's ledger", [(EDESK, '                    let signed = if f.side == Side::Buy { f.qty } else { -f.qty };', '                    let signed = f.qty;')], PD_TEST, same="the rules read only the ids of the ledger's executions; the shares held come from its positions"),
        case("RC6 an order never sent keeps its money and its place", [(EDESK, "                // What follows is what follows a cancel: an entry's money is released, a leg's place is free.\n                self.on_status(id, BrokerStatus::Cancelled).await;\n", "")], PD_TEST),
        case("RC7 an order never sent isn't marked", [(EDESK, '                o.never_sent = true;\n', '')], PD_TEST),
        case("RC8 an order IBKR filled is settled as cancelled", [(EDESK, '                    reconcile::Verdict::Filled { .. } => BrokerStatus::Filled,\n', '')], PD_TEST, same="its missed fills are booked first, so the order has ended as filled by the time it is settled, and what follows an order's end is the same for both"),
        case("RC9 a check books no commission", [(EDESK, '            if n == actions.iter().filter(is_fill).count() {\n                self.book_commissions(commissions);\n            }\n', ''), (EDESK, '        self.book_commissions(commissions);\n        failed', '        failed')], PD_TEST),
        case("RC10 an order is settled before its missed fills are booked", [(EDESK, '        for (n, action) in first.chain(then).enumerate() {', '        for (n, action) in then.chain(first).enumerate() {')], PD_TEST),
        case("RC11 a missing stop is not placed again", [(EDESK, '            Action::PlaceStop { symbol } => self.cover(&symbol_of(symbol)?).await,', '            Action::PlaceStop { .. } => {}')], PD_TEST),
        case("RC12 an oversized stop is left as it is", [(EDESK, '                } else if self.stocks.contains_key(&s) {\n                    self.resize(&s, left, None).await;', '                } else if false {\n                    self.resize(&s, left, None).await;')], PD_TEST),
        case("RC13 an order placed by hand blocks nothing", [(EDESK, '                self.block(&symbol_of(symbol)?, Block::ForeignOrder);', '                let _ = symbol_of(symbol)?;')], PD_TEST),
        case("RC14 what the desk couldn't do is not reported", [(EDESK, '            if let Err(e) = self.apply(action, fills, cx).await {\n                failed.push(e);\n            }', '            let _ = self.apply(action, fills, cx).await;')], PD_TEST),
        case("RC15 a stop placed again is not reported", [(EDESK, '                if self.place_leg(s, Purpose::Stop, qty, stop).await {\n                    self.notes.push(Note::StopPlacedAgain {\n                        symbol: s.clone(),\n                        stop,\n                    });\n                }\n            }\n            Some(leg) if leg.qty < qty', '                self.place_leg(s, Purpose::Stop, qty, stop).await;\n            }\n            Some(leg) if leg.qty < qty')], PD_TEST),
    ],
    "paper-log": [
        case("PL1 an intent takes a second order number without a word", [(SBORD, '        Some(1) => Ok(()),\n        _ => Err(SaveError::Taken),', '        _ => Ok(()),')], PB_TEST),
        case("PL2 a number another intent has isn't looked for", [(SBORD, "               AND NOT EXISTS (SELECT 1 FROM trd.BrokerOrder\n                               WHERE Env = @P2 AND BrokerAccountCode = @P3 AND ClientId = @P4\n                                 AND BrokerOrderId = @P5);", "             ;")], PB_TEST),
        case("PL3 the last number is taken from every client id", [(SBORD, "             WHERE Env = @P1 AND BrokerAccountCode = @P2 AND ClientId = @P3;", "             WHERE Env = @P1 AND BrokerAccountCode = @P2 AND @P3 = @P3;")], PB_TEST),
        case("PL4 the last number is the smallest saved", [(SBORD, '"SELECT MAX(BrokerOrderId) FROM trd.BrokerOrder', '"SELECT MIN(BrokerOrderId) FROM trd.BrokerOrder')], PB_TEST),
        case("PL5 an ended order still counts as one that may leave", [(SBORD, "                    OR s.Status IN ('PENDING_SUBMIT', 'SUBMITTED', 'WORKING', 'PARTIALLY_FILLED', 'UNKNOWN'))", "                    OR s.Status IS NOT NULL)")], PB_TEST),
        case("PL6 an order with a number and no event isn't one that may leave", [(SBORD, "               AND (s.Status IS NULL\n                    OR s.Status IN (", "               AND (s.Status IN (")], PB_TEST),
        case("PL7 the writer says saved and saves nothing", [(TLOG, '                    broker_order::save(c, &session, intent, order_id)\n                        .await\n                        .map_err(|e| e.to_string())', '                    let _ = (c, &session, intent, order_id);\n                    Ok(())')], PB_TEST),
        case("PL8 an order goes out though its number wasn't saved", [(TLOG, '                let _ = answer.send(saved);', '                let _ = answer.send(Ok(()));')], PB_TEST),
        case("PL9 an open difference is written again at every check", [(TLOG, '            if self.open.contains(&key) {\n                continue;\n            }', '            if false {\n                continue;\n            }')], PB_TEST),
        case("PL10 a new difference is forgotten by the next check", [(TLOG, '            self.open.push(key);\n', '')], PB_TEST),
        case("PL12 the open differences are not read at a start or after one is resolved", [(TLOG, '    pub fn seed(&mut self, open: &[OpenDiff]) {\n        self.open = open', '    pub fn seed(&mut self, open: &[OpenDiff]) {\n        let _unused: Vec<Key> = open')], PB_TEST),
        case("PL13 every check of a run of the service has one id", [(TLOG, '        self.count += 1;\n', '')], PB_TEST),
        case("PL14 a check is saved as a periodic one", [(TLOG, '            trigger: c.round.why.db_name().into(),', '            trigger: "PERIODIC".into(),')], PB_TEST),
        case("PL15 a check with a difference is saved as clean", [(TLOG, '            result: c.round.outcome.db_name().into(),', '            result: "OK".into(),')], PB_TEST),
        case("PL16 a check is saved at the service's start time", [(TLOG, '            started_utc: c.at,', '            started_utc: self.started,')], PB_TEST),
        case("PL17 the simulator's times are counted in seconds", [(TLOG, '    let at = |ms: i64| epoch + TimeDelta::milliseconds(ms);', '    let at = |ms: i64| epoch + TimeDelta::seconds(ms);')], PB_TEST),
        case("PL18 what IBKR did is left out of the simulator's row", [(TLOG, '            actual: r.actual.as_ref().map(filled),', '            actual: None,')], PB_TEST),
        case("PL19 the simulator's row names another simulator version", [(TLOG, '            version: rows::SIM_MODEL.into(),', '            version: "other".into(),')], PB_TEST),
        case("PL20 the simulator's prediction is left out of its row", [(TLOG, '                .map(|(p, b)| (filled(p), basis_name(b).to_string())),', '                .map(|(p, b)| (filled(p), basis_name(b).to_string()))\n                .filter(|_| false),')], PB_TEST),
        case("PL21 a check is reported a second late", [(EENG, '        self.rounds.push(Checked {\n            at: self.now,', '        self.rounds.push(Checked {\n            at: self.now + chrono::TimeDelta::seconds(1),')], PY_TEST),
    ],
    "paper-service": [
        case("PS1 Paper runs on delayed prices", [(TPAP, '    if deps.settings.hub.allow_delayed {', '    if false {')], PRUN_TEST),
        case("PS2 a Gateway away before the hours is reported down", [(TPAP, '                    Status::Degraded(format!("{text} (outside market hours)"))', '                    Status::Down(text)')], PRUN_TEST),
        case("PS3 the order session is tried again without backing off", [(TPAP, '        backoff = (backoff * 2).min(CONNECT_BACKOFF_MAX);', '        backoff = backoff.min(CONNECT_BACKOFF_MAX);')], PRUN_TEST),
        case("PS4 an account with books starts from empty ones", [(TPAP, '    let made = if loaded.saved.cash.is_empty() {', '    let made = if true {')], PRUN_TEST),
        case("PS5 a refusal leaves the account's check healthy", [(TPAP, '            Status::Down(format!("{what}: {detail}")),', '            Status::Healthy,')], PRUN_TEST),
        case("PS6 orders aren't written down before they leave", [(TPAP, '    let venue = BrokerVenue::new(settings.account, adapter.clone())\n        .with_journal(deps.store.journal(setup.account_id, setup.bot_id));', '    let venue = BrokerVenue::new(settings.account, adapter.clone());')], PRUN_TEST),
        case("PS7 a restart's books begin as new", [(TPAP, '                    let books = Books::resumed(setup.bot_id, started, ENGINE_VERSION, &e, &rebuilt);', '                    let books = Books::new(setup.bot_id, started, ENGINE_VERSION);')], PRUN_TEST),
        case("PS8 the checks are saved as Virtual's", [(TPAP, '        runs: RunLog::new(setup.account_id, rows::Env::Paper, started, &loaded.diffs),', '        runs: RunLog::new(setup.account_id, rows::Env::Virtual, started, &loaded.diffs),')], PRUN_TEST),
        case("PS9 the engine's own audit rows are left out", [(TPAP, '            .filter(|r| engines_own(r))', '            .filter(|r| !engines_own(r))')], PRUN_TEST),
        case("PS10 the reconciliation is reported under Virtual", [(TPAP, '            notify.health(Check::Reconciled(HealthEnv::Paper), status);', '            notify.health(Check::Reconciled(HealthEnv::Virtual), status);')], PRUN_TEST),
        case("PS11 the reconciliation is reported at every step", [(TPAP, '            && self.reconciled_at != Some(at)', '            && at != Millis::MAX')], PRUN_TEST),
        case("PS12 the AI's calls aren't saved", [(TPAP, '            let _ = out.send(Output::Call(c.clone()));', '            let _ = c;')], PRUN_TEST),
        case("PS13 the checks aren't saved", [(TPAP, '            let _ = out.send(Output::Run(Box::new(run)));', '            let _ = run;')], PRUN_TEST),
        case("PS14 the simulator's rows are saved as Virtual's", [(TPAP, '        for row in shadow_rows(rows::Env::Paper, epoch, &e.take_shadow(last)) {', '        for row in shadow_rows(rows::Env::Virtual, epoch, &e.take_shadow(last)) {')], PRUN_TEST),
        case("PS15 the bot's state is always saved as running", [(TPAP, '                    .bot_status(bot, s.db_name())', '                    .bot_status(bot, "RUNNING")')], PRUN_TEST),
        case("PS16 the stop saves the bot as running", [(TPAP, '            .bot_status(setup.bot_id, engine.bot().state().db_name()),', '            .bot_status(setup.bot_id, "RUNNING"),')], PRUN_TEST),
        case("PS17 Paper's alerts are raised under Virtual", [(TPAP, '    notify.event_for(HealthEnv::Paper, key, text);', '    notify.event_for(HealthEnv::Virtual, key, text);')], PRUN_TEST),
        case("PS18 the summary goes out under Virtual's key", [(TPAP, '            tell(notify, "summary.paper", &r.summary);', '            tell(notify, "summary.virtual", &r.summary);')], PRUN_TEST),
        case("PS19 every refused row raises an alert", [(TPAP, '                if !*refusal_told {', '                if true {')], PRUN_TEST),
        case("PS20 a row is dropped while the database is away", [(TPAP, '                        "the Paper day\'s rows wait for the database"\n                    );\n                }\n                return;', '                        "the Paper day\'s rows wait for the database"\n                    );\n                }\n                pending.pop_front();')], PRUN_TEST),
        case("PS21 a Gateway that can only exit is reported down", [(TPAP, '        Status::Degraded(why)', '        Status::Down(why)')], PRUN_TEST),
        case("PS22 the engine isn't told its Gateway's health", [(TPAP, '            .send(Input::Report(Check::Gateway(HealthEnv::Paper), status))', '            .send(Input::Report(Check::Gateway(HealthEnv::Virtual), status))')], PRUN_TEST),
        case("PS23 the account's check is never reported", [(TPAP, '            && at.elapsed() <= ACCOUNT_QUIET', '            && at.elapsed() > ACCOUNT_QUIET')], PRUN_TEST),
        case("PS24 the engine isn't shut down at the stop", [(TPAP, '    engine.shutdown(now());', '    let _ = now();')], PRUN_TEST),
        case("PS25 a delayed price is copied to Paper", [(TDD, '            if !delayed && let Err(mpsc::error::TrySendError::Full(_)) = also.try_send(i.clone()) {', '            if let Err(mpsc::error::TrySendError::Full(_)) = also.try_send(i.clone()) {')], PRUN_TEST),
        case("PS26 the inputs Paper didn't take aren't counted", [(TDD, '                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);', '                    .fetch_add(0, std::sync::atomic::Ordering::Relaxed);')], PRUN_TEST),
        case("PS27 Paper's stocks get no line", [(TDD, '        all.extend(b.borrow_and_update().iter().cloned());', '        let _ = b.borrow_and_update();')], PSHARE_TEST),
        case("PS28 the stop doesn't wait for the Paper day", [(TDD, '        && tokio::time::timeout(STOP_GRACE * 3, p).await.is_err()', '        && tokio::time::timeout(Duration::ZERO, p).await.is_err()')], PSHARE_TEST),
        case("PS29 the market data session isn't shared", [(TDD, '                feed: feed_rx.clone(),', '                feed: watch::channel(None).1,')], PSHARE_TEST),
        case("PS30 Paper's orders go to the data session", [(TD, '            client_id: config.ibkr.paper.order_client_id,', '            client_id: config.ibkr.paper.data_client_id.unwrap_or(0),')], PRUN_TEST),
        case("PS31 the Paper day is wired with its Gateway off", [(TD, '        paper: config.ibkr.paper.enabled.then(|| PaperWiring {', '        paper: true.then(|| PaperWiring {')], PRUN_TEST),
        case("PS32 the Paper store reads Virtual's limits", [(TPSQL, '        let snapshot = store::limits::snapshot(&mut c, ENV).await.map_err(text)?;', '        let snapshot = store::limits::snapshot(&mut c, "VIRTUAL").await.map_err(text)?;')], PSQL_TEST),
        case("PS33 a Paper account is given capital of its own", [(TPSQL, '            starting_cad: Decimal::ZERO,', '            starting_cad: Decimal::ONE,')], PSQL_TEST),
        case("PS34 a start reads Virtual's books", [(TPSQL, '        let saved = rows::load_in(&mut c, rows::Env::Paper, account)', '        let saved = rows::load_in(&mut c, rows::Env::Virtual, account)')], PSQL_TEST),
        case("PS35 a start reads Virtual's open orders", [(TPSQL, '        let open = rows::open_orders(&mut c, rows::Env::Paper, account)', '        let open = rows::open_orders(&mut c, rows::Env::Virtual, account)')], PSQL_TEST),
        case("PS36 a start reads Virtual's differences", [(TPSQL, '            .map_err(text)?;\n        let diffs = store::recon::open_diffs(&mut c, account, ENV)', '            .map_err(text)?;\n        let diffs = store::recon::open_diffs(&mut c, account, "VIRTUAL")')], PSQL_TEST),
        case("PS37 the books are saved as Virtual's", [(TPSQL, '        rows::save_in(&mut c, rows::Env::Paper, account, bot, step)', '        rows::save_in(&mut c, rows::Env::Virtual, account, bot, step)')], PSQL_TEST),
        case("PS38 the journal writes in Virtual's rows", [(TPSQL, '            env: rows::Env::Paper,\n            account,', '            env: rows::Env::Virtual,\n            account,')], PSQL_TEST),
        case("PS39 an AI call saved twice is an error", [(TPSQL, '            Err(e) if e.code().is_some_and(|n| DUPLICATE.contains(&n)) => Ok(()),', '            Err(e) if e.code().is_some_and(|n| DUPLICATE.contains(&n)) && false => Ok(()),')], PSQL_TEST, same="store::ai::save_call skips a call it has already, so a duplicate key can come only from two saves racing, which one writer never does"),
        case("PS40 Paper's events are saved without their environment", [(TPSQL, '        store::tables::record_event(&mut c, event, Some(ENV), Some(details))', '        store::tables::record_event(&mut c, event, None, Some(details))')], PSQL_TEST),
        case("PS41 a refused row is retried for ever", [(TPSQL, '        Some(_) => BookError::Refused(text(e)),', '        Some(_) => BookError::Away(text(e)),')], PSQL_TEST),
        case("PS42 the Paper store reads Virtual's approvals", [(TDS, '            env: crate::paper::ENV,', '            env: ENV,')], PSQL_TEST),
        case("PS43 any Paper account is taken for the one named", [(SACC, "             WHERE a.Env = 'PAPER' AND a.BrokerAccountCode = @P1", "             WHERE a.Env = 'PAPER' AND @P1 = @P1")], PSQL_TEST),
        case("PS45 an order session gone for good isn't noticed", [(TPAP, '        why = deps.orders.ended(&gw) => Some(why),', '        why = std::future::pending::<String>() => Some(why),')], PRUN_TEST),
        case("PS46 a lost order session is told under the summary's key", [(TPAP, '            "trading.paper",\n            "Paper: IB Gateway\'s order session ended', '            "summary.paper",\n            "Paper: IB Gateway\'s order session ended')], PRUN_TEST),
        case("PS47 the day ends with its first order session", [(TPAP, '            End::Lost(back) => inputs = back,', '            End::Lost(_) => return None,')], PRUN_TEST),
        case("PS44 the order numbers are saved for another account", [(TPSQL, '            account_code: self.account_code.clone(),\n            client_id: self.client_id,', '            account_code: "DU0000009".into(),\n            client_id: self.client_id,')], PSQL_TEST),
    ],
    "recon-screen": [
        # The engine's side (part 5, step 1).
        case("RS1 shares marked as yours ask for no check", [(EENG, '            self.yours = yours;\n            self.timetable.ask();', '            self.yours = yours;')], PY_TEST),
        case("RS2 shares marked as yours are not kept", [(EENG, '            self.record(e);\n            self.yours = yours;', '            self.record(e);\n            drop(yours);')], PY_TEST),
        case("RS3 taking IBKR's cash figure asks for no check", [(EENG, '        self.take_cash = Some(by.to_string());\n        self.timetable.ask();', '        self.take_cash = Some(by.to_string());')], PY_TEST),
        case("RS4 IBKR's cash figure is taken at every check from then on", [(EENG, '        if let Some(by) = self.take_cash.take() {', '        if let Some(by) = self.take_cash.clone() {')], PY_TEST),
        case("RS5 the gap is booked the wrong way round", [(EENG, '                    let change = cash.usd - books;', '                    let change = books - cash.usd;')], PY_TEST),
        case("RS6 taking IBKR's cash figure leaves no audit row", [(EENG, '                                "by": by,\n                            }));\n                        self.record(e);', '                                "by": by,\n                            }));\n                        drop(e);')], PY_TEST),
        case("RS7 a broker venue books no row for the cash taken", [(EVENUE, '        ledger.broker_sync(\n            domain::Currency::Usd,\n            change_usd,\n            "IBKR\'s USD balance, taken on the reconciliation screen",\n            at,\n        )', '        let _ = (ledger, change_usd, at);\n        Ok(())')], PY_TEST),
        case("RS8 a cleared order block asks for no check", [(EENG, '                .details(&json!({ "symbol": s.to_string(), "by": by }));\n            self.record(e);\n            self.timetable.ask();', '                .details(&json!({ "symbol": s.to_string(), "by": by }));\n            self.record(e);')], PY_TEST),
        case("RS9 a cleared order block stays", [(EDESK, '            .is_some_and(|st| st.blocks.remove(&b))', '            .is_some_and(|st| st.blocks.contains(&b))')], PY_TEST),
        case("RS10 every block counts as an order of yours", [(EDESK, '            .filter(|(_, st)| st.blocks.contains(&b))', '            .filter(|(_, st)| !st.blocks.is_empty() || st.blocks.contains(&b))')], PRUN_TEST, same="in these tests a stock is blocked by nothing but an order of yours, so the two lists are the same"),
        # The engine's loop.
        case("RS11 the loop drops a check you asked for", [(EDRV, '                    Input::AskCheck => engine.ask_for_check(),', '                    Input::AskCheck => {}')], PRUN_TEST),
        case("RS12 the loop drops your shares", [(EDRV, '                    Input::Yours(y) => engine.set_yours(y),', '                    Input::Yours(_) => {}')], PRUN_TEST),
        case("RS13 the loop drops the cash figure you took", [(EDRV, '                    Input::TakeCash(by) => engine.take_broker_cash(&by),', '                    Input::TakeCash(_) => {}')], PRUN_TEST),
        case("RS14 the loop drops a cleared order block", [(EDRV, '                        engine.clear_order_block(&s, &by);', '                        let _ = (&s, &by);')], PRUN_TEST),
        case("RS15 Resume leaves a difference's trigger raised", [(EDRV, '                        for t in [Trigger::ReconMismatch, Trigger::Unexpected] {', '                        for t in [Trigger::Unexpected] {')], PRUN_TEST),
        case("RS16 Resume leaves an unexplained position's trigger raised", [(EDRV, '                        for t in [Trigger::ReconMismatch, Trigger::Unexpected] {', '                        for t in [Trigger::ReconMismatch] {')], PRUN_TEST),
        case("RS17 Resume leaves the bot paused", [(EDRV, '                        let _ = engine.resume(now);\n                        engine.ask_for_check();', '                        engine.ask_for_check();')], PRUN_TEST),
        # The Paper day.
        case("RS18 the day never tells the screen how it stands", [(TPAP, '            desk.publish(desk_state(e));', '            let _ = desk_state(e);')], PRUN_TEST),
        case("RS19 a difference shows as an unexplained position", [(TPAP, '        mismatch: triggers.contains(&Trigger::ReconMismatch),\n        unexpected: triggers.contains(&Trigger::Unexpected),', '        mismatch: triggers.contains(&Trigger::Unexpected),\n        unexpected: triggers.contains(&Trigger::ReconMismatch),')], PRUN_TEST),
        case("RS20 the stocks blocked by your orders are not shown", [(TPAP, '        blocked_by_your_orders: e\n            .blocked_by_your_orders()\n            .iter()\n            .map(|s| s.to_string())\n            .collect(),', '        blocked_by_your_orders: Vec::new(),')], PRUN_TEST),
        case("RS21 a start doesn't read your shares", [(TPAP, '    engine.set_yours(symbols(&loaded.yours));', '    engine.set_yours(BTreeMap::new());')], PRUN_TEST),
        case("RS22 a resolved difference that comes back is taken for the old one", [(TPAP, '                    seen.lock().unwrap().runs.seed(&m.diffs);', '                    let _ = &m.diffs;')], PRUN_TEST),
        case("RS23 your shares aren't read again when the screen changes them", [(TPAP, '                    vec![Input::Yours(symbols(&m.yours)), Input::AskCheck]', '                    vec![Input::AskCheck]')], PRUN_TEST),
        case("RS24 no check follows what the screen changed", [(TPAP, '                    vec![Input::Yours(symbols(&m.yours)), Input::AskCheck]', '                    vec![Input::Yours(symbols(&m.yours))]')], PRUN_TEST, same="the engine asks for a check itself when your shares change, and a resolved difference alone is found again by the next check on the clock; the test's own Reload always changes the shares or is followed by a wait"),
        case("RS25 a database that is away costs the check too", [(TPAP, '                    vec![Input::AskCheck]\n                }\n            },', '                    vec![]\n                }\n            },')], PRUN_TEST),
        case("RS26 Check now reaches no engine", [(TPAP, '            Ask::Check => vec![Input::AskCheck],', '            Ask::Check => vec![],')], PRUN_TEST),
        case("RS27 Resume reaches no engine", [(TPAP, '                vec![Input::ResumeReconciled]', '                vec![]')], PRUN_TEST),
        case("RS28 the cash figure you took reaches no engine", [(TPAP, '            Ask::TakeCash { by } => vec![Input::TakeCash(by)],', '            Ask::TakeCash { by: _ } => vec![],')], PRUN_TEST),
        case("RS29 a start reads nobody's shares from the database", [(TPSQL, '        let yours = yours(&mut c, account).await?;\n        Ok(Loaded {', '        let yours = BTreeMap::new();\n        Ok(Loaded {')], PSQL_TEST),
        case("RS30 the screen's changes are read from Virtual's differences", [(TPSQL, '        let mut c = self.conn().await?;\n        let diffs = store::recon::open_diffs(&mut c, account, ENV)', '        let mut c = self.conn().await?;\n        let diffs = store::recon::open_diffs(&mut c, account, "VIRTUAL")')], PSQL_TEST),
        # The database.
        case("RS31 a difference is resolved from another environment's screen", [(S_RECON, '             WHERE d.DiffId = @P1 AND r.Env = @P2 AND d.ResolvedUtc IS NULL;', '             WHERE d.DiffId = @P1 AND d.ResolvedUtc IS NULL;')], RECON_SQL),
        case("RS32 a resolved difference is resolved again", [(S_RECON, '             WHERE d.DiffId = @P1 AND r.Env = @P2 AND d.ResolvedUtc IS NULL;', '             WHERE d.DiffId = @P1 AND r.Env = @P2;')], RECON_SQL),
        case("RS33 resolving a difference leaves no audit row", [(S_RECON, '             IF @n = 1\n             BEGIN', '             IF @n = 2\n             BEGIN')], RECON_SQL),
        case("RS34 shares you no longer hold are still listed", [(S_RECON, '             WHERE h.AccountId = @P1 AND h.Qty > 0', '             WHERE h.AccountId = @P1')], RECON_SQL),
        case("RS35 marking shares leaves no audit row", [(S_RECON, "                 EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'SHARES_MARKED_YOURS', @Env = @P2,\n                     @EntityType = 'ManualHolding', @EntityId = @h, @DetailsJson = @d;", "                 SET @d = @d;")], RECON_SQL),
        case("RS36 the checks are listed oldest first", [(S_RECON, '             ORDER BY StartedUtc DESC, RunId;', '             ORDER BY StartedUtc, RunId;')], RECON_SQL),
        case("RS37 every check is listed, however many are asked for", [(S_RECON, '            "SELECT TOP (@P3) RunId, TriggerType,', '            "SELECT TOP (@P3 + 1000) RunId, TriggerType,')], RECON_SQL),
        case("RS38 the screen's account is any environment's", [(S_RECON, '             WHERE a.Env = @P1\n             ORDER BY CASE', '             WHERE @P1 = @P1\n             ORDER BY CASE')], RECON_SQL),
        # The API.
        case("RS40 Virtual has a reconciliation screen", [(API_RECON, '            Env::Virtual => None,', '            Env::Virtual => Some(&self.paper),')], API_RECON_TEST),
        case("RS41 Live's screen is Paper's", [(API_RECON, '            Env::Live => Some(&self.live),', '            Env::Live => Some(&self.paper),')], API_RECON_TEST),
        case("RS42 a day that died without a word still counts as running", [(API_RECON, '        s.running = s.running && self.asks.receiver_count() > 0;', '        s.running = s.running || self.asks.receiver_count() > 1_000;')], API_RECON_TEST),
        case("RS43 a day that only listens counts as running", [(API_RECON, '        s.running = s.running && self.asks.receiver_count() > 0;', '        s.running = self.asks.receiver_count() > 0;')], API_RECON_TEST),
        case("RS44 an ask is taken with no day to carry it out", [(API_RECON, '        self.state().running && self.asks.send(a).is_ok()', '        self.asks.send(a).is_ok() || true')], API_RECON_TEST),
        case("RS45 the screen lists 200 checks", [(API_RECON, 'pub const CHECKS: i64 = 20;', 'pub const CHECKS: i64 = 200;')], API_RECON_TEST),
        case("RS46 a difference is resolved with an empty note", [(API_RECON, '    if note.is_empty() || note.chars().count() > MAX_NOTE {', '    if note.chars().count() > MAX_NOTE {')], API_RECON_TEST),
        case("RS47 a note longer than its column is taken", [(API_RECON, '    if note.is_empty() || note.chars().count() > MAX_NOTE {', '    if note.is_empty() {')], API_RECON_TEST),
        case("RS48 the note is kept untrimmed", [(API_RECON, '    let note = req.note.trim().to_string();', '    let note = req.note.to_string();')], API_RECON_TEST),
        case("RS49 a resolved difference isn't told to the day", [(API_RECON, '"a difference was resolved");\n    l.ask(Ask::Reload);', '"a difference was resolved");')], API_RECON_TEST),
        case("RS50 a difference that isn't open answers as resolved", [(API_RECON, '        return Err(ApiError::NotFound("open difference"));', '        return answer(&st, env, l).await;')], API_RECON_TEST),
        case("RS51 a symbol is kept as typed", [(API_RECON, '    let s = text.trim().to_uppercase();', '    let s = text.trim().to_string();')], API_RECON_TEST),
        case("RS52 a symbol of any length is taken", [(API_RECON, '    if s.is_empty() || s.chars().count() > MAX_SYMBOL {', '    if s.is_empty() {')], API_RECON_TEST),
        case("RS53 a negative number of shares is taken", [(API_RECON, '    if qty < Decimal::ZERO || qty.scale() > 4 || qty >= Decimal::from(1_000_000_000) {', '    if qty.scale() > 4 || qty >= Decimal::from(1_000_000_000) {')], API_RECON_TEST),
        case("RS54 shares with more decimals than the column are taken", [(API_RECON, '    if qty < Decimal::ZERO || qty.scale() > 4 || qty >= Decimal::from(1_000_000_000) {', '    if qty < Decimal::ZERO || qty >= Decimal::from(1_000_000_000) {')], API_RECON_TEST),
        case("RS55 a billion shares are taken", [(API_RECON, '    if qty < Decimal::ZERO || qty.scale() > 4 || qty >= Decimal::from(1_000_000_000) {', '    if qty < Decimal::ZERO || qty.scale() > 4 {')], API_RECON_TEST),
        case("RS56 a long note on your shares is taken", [(API_RECON, '    if note.as_ref().is_some_and(|n| n.chars().count() > MAX_NOTE) {', '    if note.as_ref().is_some_and(|n| n.is_empty()) {')], API_RECON_TEST),
        case("RS57 a blank note on your shares is kept", [(API_RECON, '        .map(str::trim)\n        .filter(|n| !n.is_empty())\n        .map(str::to_string);\n    if note', '        .map(str::to_string);\n    if note')], API_RECON_TEST),
        case("RS59 marked shares aren't told to the day", [(API_RECON, '"shares marked as yours");\n    l.ask(Ask::Reload);', '"shares marked as yours");')], API_RECON_TEST),
        case("RS60 taking the cash figure is audited as a resume", [(API_RECON, '        .recon_action(env, "RECON_CASH_TAKEN", &u.username, None)', '        .recon_action(env, "RECON_RESUMED", &u.username, None)')], API_RECON_TEST),
        case("RS61 Resume asks the day to take the cash figure", [(API_RECON, '    if !l.ask(Ask::Resume { by: u.username }) {', '    if !l.ask(Ask::TakeCash { by: u.username }) {')], API_RECON_TEST),
        case("RS62 a stock that isn't blocked is cleared", [(API_RECON, '    if !l.state().blocked_by_your_orders.contains(&symbol) {', '    if !l.state().running {')], API_RECON_TEST),
        case("RS63 a cleared order block is audited without its stock", [(API_RECON, '        .recon_action(env, "ORDER_BLOCK_CLEARED", &u.username, Some(&symbol))', '        .recon_action(env, "ORDER_BLOCK_CLEARED", &u.username, None)')], API_RECON_TEST),
        case("RS64 a check is asked of no day and answers as done", [(API_RECON, '    if !l.ask(Ask::Check) {\n        return Err(not_running(env));\n    }', '    l.ask(Ask::Check);')], API_RECON_TEST),
        case("RS65 the screen shows another environment's rows", [(API_RECON, '    let snap = st.backend.reconciliation(env, CHECKS).await?;', '    let snap = st.backend.reconciliation(Env::Paper, CHECKS).await?;')], API_RECON_TEST),
        case("RS66 the audit row of what the day carries out is Live's", [(API_SQL, '        with_conn!(self, c => recon::audit_action(c, env.domain().as_str(), action, &details))', '        with_conn!(self, c => recon::audit_action(c, "LIVE", action, &details))')], API_RECON_SQL),
        case("RS67 a stock not on file is reported as marked, on the database", [(API_SQL, '        Ok(if done {\n            HoldingMarked::Done\n        } else {\n            HoldingMarked::NoStock\n        })', '        let _ = done;\n        Ok(HoldingMarked::Done)')], API_RECON_SQL),
        case("RS68 the screen's differences are another environment's, on the database", [(API_SQL, '            open: recon::open_diffs(c, id, db).await.map_err(err)?,', '            open: recon::open_diffs(c, id, "LIVE").await.map_err(err)?,')], API_RECON_SQL),
        case("RS69 your shares are left off the screen, on the database", [(API_SQL, '            holdings: recon::holdings(c, id).await.map_err(err)?,', '            holdings: Vec::new(),')], API_RECON_SQL),
    ],
    "paper-restart": [
        case("PR1 a single order is sent without being written down", [(EDESK, '        let placed = match self.commit().await {', '        let placed = match Ok::<(), String>(()) {')], PD_TEST),
        case("PR2 a bracket is sent without being written down", [(EDESK, '            [Some(e), Some(t), Some(p)] => match self.commit().await {', '            [Some(e), Some(t), Some(p)] => match Ok::<(), String>(()) {')], PD_TEST),
        case("PR3 every row is written down again with each order", [(EDESK, '        self.committed = self.booked.len();\n        Ok(())', '        Ok(())')], PD_TEST),
        case("PR4 the venue's journal is never asked", [(EVENUE, '            Some(j) => j.commit(rows).await,', '            Some(_) => Ok(()),')], PD_TEST),
        case("PR5 a broker desk may spend before its first check", [(EDESK, '            entry_cash: V::BROKER.then_some(Decimal::ZERO),', '            entry_cash: None,')], PY_TEST),
        case("PR6 the actor isn't told the shares at a restart", [(EVENUE, '        self.actor.resume_with(positions, open, applied);', '        self.actor.resume_with(BTreeMap::new(), open, applied);')], PD_TEST),
        case("PR7 the actor isn't told the open orders at a restart", [(EVENUE, '        self.actor.resume_with(positions, open, applied);', '        self.actor.resume_with(positions, Vec::new(), applied);')], PD_TEST),
        case("PR8 the shares count as a baseline and as the actor's", [(EDESK, '        desk.baseline.clear();\n', '')], PD_TEST),
        case("PR9 a bracket's child is taken back as an order on its own", [(EDESK, '                        bracket: o.parent.is_some(),', '                        bracket: false,')], PD_TEST),
        case("PR10 what a working entry's position would be is not kept", [(EDESK, '            .filter(|_| V::BROKER)\n            .filter_map(|(s, st)| {\n                let e = st.entry.as_ref()?;', '            .filter(|_| false)\n            .filter_map(|(s, st)| {\n                let e = st.entry.as_ref()?;')], PD_TEST),
        case("PR11 what a working entry's position would be is not taken back", [(EDESK, '                        desk.pending_held.insert(\n                            id,\n                            Pending {\n                                held,\n                                regime,\n                                features,\n                            },\n                        );\n', '                        drop((held, regime, features));\n')], PD_TEST),
        case("PR12 a position short of an order gets none at a restart", [(EDESK, '            desk.cancel(id).await;\n        }\n        for (s, qty, stop, target) in protect {\n            desk.protect(&s, qty, stop, target).await;\n        }', '            desk.cancel(id).await;\n        }\n        drop(protect);')], PD_TEST),
        case("PR13 an entry nothing was kept about stays working", [(EDESK, '                            )));\n                            exits.push(id);\n                            continue;', '                            )));\n                            continue;')], PB_TEST),
        case("PR14 the shadow is asked about an earlier run's orders", [(EVENUE, '        self.earlier.extend(open.iter().map(|(i, _)| i.id));\n', '')], PB_TEST),
        case("PR15 an order with no event yet is not read back as open", [(SBOOK, "                   AND (s.Status IS NULL\n                        OR s.Status IN (", "                   AND (s.Status IN (")], PB_TEST),
        case("PR16 an order that ended is read back as open", [(SBOOK, "OR s.Status IN ('PENDING_SUBMIT', 'SUBMITTED', 'WORKING', 'PARTIALLY_FILLED', 'UNKNOWN'))", "OR s.Status IS NOT NULL)")], PB_TEST),
        case("PR17 an order is written down without its risk decision", [(TBOOK, '            Booked::Risk(r) => step.risks.push(risk_row(r, r.id, &version)),', '            Booked::Risk(_) => {}')], PB_TEST),
        case("PR18 the journal saves nothing", [(TBOOK, '            if step.is_empty() {\n                return Ok(());\n            }\n            let mut c = self.pool', '            if true {\n                return Ok(());\n            }\n            let mut c = self.pool')], PB_TEST),
        case("PR19 an order IBKR confirmed is read back as unconfirmed", [(TBOOK, '        acked: matches!(r.status.as_deref(), Some("WORKING" | "PARTIALLY_FILLED")),', '        acked: false,')], PB_TEST),
        case("PR20 a start forgets the fills still without a commission", [(TBOOK, '                .filter(|(_, x)| x.commission.is_zero())\n                .map(|(i, _)| i)\n                .collect();', '                .filter(|(_, x)| x.commission.is_zero())\n                .map(|(i, _)| i)\n                .take(0)\n                .collect();')], PB_TEST),
        case("PR21 the actor applies again a fill the books already have", [(EVENUE, '        self.actor.resume_with(positions, open, applied);', '        self.actor.resume_with(positions, open, Vec::new());')], PD_TEST, same="IBKR reports a fill once in these sessions; the desk itself drops an execution its ledger has, so the actor's own list is a second guard"),
    ],
    "paper-books": [
        case("PB1 a broker desk counts its order ids from 1 at every start", [(EDESK, '            next_id: if V::BROKER { run_ids(epoch) } else { 0 },', '            next_id: 0,')], PD_TEST),
        case("PB2 two runs a millisecond apart share their ids", [(EDESK, '    (ms << 80) | (0x7000 << 64) | (0x8000_0000_0000_0000)', '    ((ms >> 1) << 80) | (0x7000 << 64) | (0x8000_0000_0000_0000)')], PD_TEST),
        case("PB3 a bracket's children don't name their entry", [(EDESK, '                i.parent = Some(entry);', '                let _ = entry;')], PB_TEST),
        case("PB4 a Paper order is saved under an id made from the run", [(TBOOK, '        if self.broker {\n            return id;\n        }\n', '')], PB_TEST),
        case("PB5 a Paper fill is saved under a simulator's reference", [(TBOOK, '        if self.broker {\n            return exec_id.to_string();\n        }\n', '')], PB_TEST),
        case("PB6 IBKR's order events are saved as the simulator's", [(TBOOK, '                        } else if V::BROKER {', '                        } else if false {')], PB_TEST),
        case("PB7 a commission that comes later is never saved", [(TBOOK, '            if V::BROKER && x.commission.is_zero() {\n                self.unpaid.insert(n);\n            }', '            let _ = n;')], PB_TEST),
        case("PB8 a late commission is saved at every step", [(TBOOK, '            self.unpaid.remove(&i);\n', '')], PB_TEST),
        case("PB9 a late commission doesn't save the trade again", [(TBOOK, '            let now = (t.executions.len(), t.closed.is_some(), t.fees_usd);', '            let now = (t.executions.len(), t.closed.is_some(), Decimal::ZERO);')], PB_TEST),
        case("PB10 a late commission doesn't save the position again", [(TBOOK, '        if filled || !step.commissions.is_empty() {', '        if filled {')], PB_TEST),
        case("PB12 the replay gives a commission the wrong sign", [(TBOOK, '                    usd: -c.amount,', '                    usd: c.amount,')], PB_TEST),
        case("PB13 the replay loses a balance taken from the broker", [(XLED, '                } => l.broker_sync(currency, amount, &note, at)?,', '                } => {\n                    let _ = (currency, amount, &note, at);\n                }')], PB_TEST),
        case("PB14 the replay takes a commission twice without a word", [(XLED, '                    if !l.record_commission(&exec_id, usd, at)? {', '                    if false && !l.record_commission(&exec_id, usd, at)? {')], PB_TEST),
        case("PB15 a Paper row is saved as Virtual", [(SBOOK, '            Env::Paper => "PAPER",', '            Env::Paper => "VIRTUAL",')], PB_TEST),
        case("PB16 a Paper fill is saved as simulated", [(SBOOK, '            Env::Paper => ("BROKER", None),', '            Env::Paper => ("SIMULATED", Some(SIM_MODEL)),')], PB_TEST),
        case("PB17 a Paper fill gets a zero commission row at once", [(SBOOK, "             IF @P13 = 'SIMULATED' OR @P11 > 0\n", "")], PB_TEST),
        case("PB18 a late commission's row is not written", [(SBOOK, '        for k in &step.commissions {\n            commission(c, env, k).await?;\n        }\n', '')], PB_TEST),
        case("PB19 a closed trade never takes its late commission", [(SBOOK, '             WHERE TradeId = @P1 AND (ClosedUtc IS NULL OR NetPnlNative <> @P5);",', '             WHERE TradeId = @P1 AND ClosedUtc IS NULL;",')], PB_TEST),
        case("PB20 a late commission moves the trade's close time", [(SBOOK, '            "UPDATE trd.Trade SET ClosedUtc = ISNULL(ClosedUtc, @P2),', '            "UPDATE trd.Trade SET ClosedUtc = SYSUTCDATETIME(),')], PB_TEST),
        case("PB21 a child's entry is not saved with it", [(SBOOK, "(SELECT StrategyId FROM ref.Strategy WHERE Code = @P12 AND Version = @P13), @P1, @P14, @P15;", "(SELECT StrategyId FROM ref.Strategy WHERE Code = @P12 AND Version = @P13), @P1, @P14, NULL;")], PB_TEST),
        case("PB22 the reader of Paper books reads Virtual's", [(SBOOK, '    let since = env.sql(SINCE);', '    let since = SINCE.to_string();')], PB_TEST),
    ],
    "paper-day": [
        case("PY1 the engine never checks a broker account", [(EENG, '            self.broker_check().await;\n', '')], PY_TEST),
        case("PY2 a check runs while the link is down", [(EENG, '            link_up: standing.link_up,', '            link_up: true,')], PY_TEST),
        case("PY3 a check runs while the database is down", [(EENG, '            database_ok,\n            closed_session,', '            database_ok: true,\n            closed_session,')], PY_TEST),
        case("PY4 the session's close is never told to the timetable", [(EENG, '            database_ok,\n            closed_session,', '            database_ok,\n            closed_session: None,')], PY_TEST),
        case("PY5 IBKR's balance isn't booked into empty books", [(EENG, '            match self.desk.open_cash(cash.usd) {', '            match Ok::<bool, String>(false) {')], PY_TEST),
        case("PY6 the opening balance leaves no audit row", [(EENG, '                        .details(&json!({ "usd": cash.usd.to_string() }));\n                    self.record(e);', '                        .details(&json!({ "usd": cash.usd.to_string() }));\n                    drop(e);')], PY_TEST),
        case("PY7 the balance is booked at every check", [(EDESK, '        if !self.ledger.entries().is_empty() {\n            return Ok(false);\n        }\n        V::opening_cash', '        V::opening_cash')], PY_TEST),
        case("PY8 the timetable isn't told a check is done", [(EENG, '            self.timetable.done(self.mono, &facts, &round);', '            let _ = &facts;')], PY_TEST),
        case("PY9 a failed check is tried again at every turn", [(EENG, '            self.timetable.failed(self.mono);', '')], PY_TEST),
        case("PY10 a failed check counts as done", [(EENG, '            self.timetable.failed(self.mono);', '            self.timetable.done(self.mono, &facts, &round);')], PY_TEST),
        case("PY11 the check sets no cap on entries", [(EENG, '            .set_entry_cash(Some(round.cash.for_entries.unwrap_or(Decimal::ZERO)));', '            .set_entry_cash(None);')], PY_TEST),
        case("PY12 unknown cash at IBKR caps nothing", [(EENG, '            .set_entry_cash(Some(round.cash.for_entries.unwrap_or(Decimal::ZERO)));', '            .set_entry_cash(Some(round.cash.for_entries.unwrap_or(Decimal::MAX)));')], PY_TEST),
        case("PY13 what the check asks is not done", [(EENG, '            .apply_all(&round.actions, &look.fills, &look.commissions, &cx)', '            .apply_all(&[], &look.fills, &look.commissions, &cx)')], PY_TEST),
        case("PY14 the check's alerts are dropped", [(EENG, '        self.alerts.extend(round.alerts.iter().cloned());\n', '')], PY_TEST),
        case("PY15 the shares you marked as yours are ignored", [(EENG, '        let ledger = self.desk.reconcile_ledger(&self.yours);', '        let ledger = self.desk.reconcile_ledger(&BTreeMap::new());')], PY_TEST),
        case("PY16 an unexpected position raises nothing", [(EENG, '            self.bot.raise(Trigger::Unexpected);\n', '')], PY_TEST),
        case("PY17 a difference is not kept in the audit", [(EENG, '            || round.outcome != Outcome::Ok\n', '')], PY_TEST),
        case("PY18 the check after the close is not kept in the audit", [(EENG, '        if why == Why::Close\n            || round.outcome', '        if false\n            || round.outcome')], PY_TEST),
        case("PY19 every check is kept in the audit", [(EENG, '        if why == Why::Close\n            || round.outcome', '        if true\n            || round.outcome')], PY_TEST),
        case("PY27 the check for the close runs when the session opens", [(EENG, '            (Some(t), _) => self.last_session.filter(|d| *d < t.session.date),', '            (Some(_), _) => self.last_session,')], PY_TEST),
        case("PY28 a Paper engine's loop follows Virtual's halts", [(EDRV, '    match set.why(Engine::<A, V>::HENV) {', '    match set.why(ops::health::Env::Virtual) {')], PY_TEST),
        case("PY29 the simulator's rows are not handed on", [(EENG, '        self.desk.venue_mut().take_shadow_rows(all)\n', '        let _ = all;\n        Vec::new()\n')], PY_TEST),
        case("PY30 a check never knows the session is open", [(EENG, '            .is_some_and(|p| self.now >= p.open && self.now < p.close);', '            .is_some_and(|p| self.now >= p.open && self.now < p.close && false);')], PY_TEST),
        case("PY31 a check isn't told that cash moved since the last one", [(EENG, '                cash_moved_since: cash_moved,', '                cash_moved_since: cash_moved && false,')], PY_TEST),
        case("PY32 a check isn't told which stocks filled since the last one", [(EENG, '            filled.iter().map(|s| s.as_str().to_string()).collect();', '            filled.iter().map(|s| s.as_str().to_string()).take(0).collect();')], PY_TEST, same="two looks are compared figure for figure, and any one fill changes the books' figure, so the rule only decides when fills between two looks 5 s apart net to zero"),
        case("PY33 a broker account's first day measures its loss against the capital it was set up with", [(EENG, '            Some(e) => e.amount * self.usd_cad.0,', '            Some(_) => self.settings.starting_cad,')], PY_TEST),
        case("PY34 a broker account is taken back without the engine's notes", [(EENG, '        e.take_notes(notes);\n', '        drop(notes);\n')], PY_TEST),
        case("PY35 a broker account is taken back without its open orders", [(EENG, '            .restore_broker(kept.get("desk").ok_or("the kept state has no desk")?, open)', '            .restore_broker(kept.get("desk").ok_or("the kept state has no desk")?, open.into_iter().take(0).collect())')], PY_TEST),
        case("PY36 notes of another version are taken back", [(EENG, '    if kept.get("v").and_then(|v| v.as_u64()) != Some(KEPT_VERSION) {', '    if kept.get("v").is_none() {')], PY_TEST),
        case("PY20 the rounds are not handed on", [(EENG, '        self.rounds.push(Checked {\n            at: self.now,\n            round,\n        });', '        drop(round);')], PY_TEST),
        case("PY21 a round is handed on again and again", [(EENG, '        std::mem::take(&mut self.rounds)', '        self.rounds.clone()')], PY_TEST),
        case("PY22 asking for a check does nothing", [(EENG, '    pub fn ask_for_check(&mut self) {\n        self.timetable.ask();', '    pub fn ask_for_check(&mut self) {')], PY_TEST),
        case("PY23 the day's close reports a broker account reconciled on its books alone", [(EENG, '        let differences = if V::BROKER {\n            self.reconcile().await', '        let differences = if false {\n            self.reconcile().await')], PY_TEST),
        case("PY24 the check reports nothing to the health board", [(EENG, '                (_, false) => Status::Down(own.join("; ")),\n            };\n            self.monitor\n                .report(Check::Reconciled(Self::HENV), status, self.mono);', '                (_, false) => Status::Down(own.join("; ")),\n            };\n            drop(status);')], PY_TEST),
        case("PY25 the cap on entry cash is ignored by the desk", [(EDESK, '                self.entry_cash.map_or(own, |cap| own.min(cap))', '                own')], PD_TEST),
        case("PY26 a link that refuses orders still counts as up", [(EVENUE, '            link_up: h.exits_allowed(),', '            link_up: true,')], PY_TEST),
    ],
    "paper-shadow": [
        case("PS1 a bracket isn't given to the shadow", [(EVENUE, '        let r = self.shadow.bracket(entry, target, stop);\n        self.shadowed("a bracket", r);\n', '')], PD_TEST),
        case("PS2 the shadow isn't told of a fill", [(EVENUE, '        self.shadow.fill(intent, at_ms, qty, price);', '        let _ = (intent, at_ms, qty, price);')], PD_TEST),
        case("PS3 the shadow isn't told an order ended", [(EVENUE, '        self.shadow.ended(intent);', '        let _ = intent;')], PD_TEST),
        case("PS4 the shadow gets no market data", [(EVENUE, '        let r = self.shadow.market(symbol, input);', '        let r: Result<(), String> = Ok(());\n        let _ = (symbol, input);')], PD_TEST),
        case("PS5 a moved take-profit stays where it was in the shadow", [(EVENUE, '            let r = self.shadow.modify(intent, to);\n            self.shadowed("a take-profit\'s new price", r);\n', '            let _ = to;\n')], PD_TEST),
        case("PS6 the desk tells its venue of no fill", [(EDESK, '                self.venue.filled(x.intent, at_ms, x.qty, x.price);\n', '                let _ = at_ms;\n')], PD_TEST),
        case("PS7 the desk tells its venue of no order's end", [(EDESK, '        self.venue.ended(intent);\n', '')], PD_TEST),
        case("PS8 what the shadow refuses is dropped unseen", [(EVENUE, '            self.shadow_faults.push(format!("{what}: {e}"));', '            let _ = (what, e);')], PD_TEST, same="the shadow refuses nothing in these sessions: it takes every order the desk sends"),
    ],
    "paper-desk": [
        case('PD1 the entry goes to the broker alone', [(EDESK, "            Some(take) if V::BROKER => self.send_bracket(id, s, qty, limit, take, stop).await,\n", "")], PD_TEST),
        case('PD2 the far take-profit is 10 times the risk', [(EDESK, 'pub const FAR_TARGET_R: Decimal = Decimal::from_parts(20, 0, 0, false, 0);', 'pub const FAR_TARGET_R: Decimal = Decimal::from_parts(10, 0, 0, false, 0);')], PD_TEST),
        case("PD3 a broker's status is no acknowledgement", [(EDESK, '        if status != BrokerStatus::Cancelled {\n            self.ack(intent);\n        }\n', '')], PD_TEST),
        case("PD4 a broker's commission is dropped", [(EDESK, '            BrokerEvent::Commission(c) => self.on_commission(c),', '            BrokerEvent::Commission(_) => {}')], PD_TEST),
        case('PD5 a commission in another currency is booked as USD', [(EDESK, '        if c.currency != "USD" {', '        if false {')], PD_TEST),
        case("PD6 a moved take-profit's fill is booked as a target reached", [(EDESK, '            Purpose::Target => Why::Exit(walked.unwrap_or(ExitReason::Target)),', '            Purpose::Target => Why::Exit(ExitReason::Target),')], PD_TEST),
        case("PD7 a moved take-profit's close is reported as a target reached", [(EDESK, '                    Purpose::Target => walked.unwrap_or(ExitReason::Target),', '                    Purpose::Target => ExitReason::Target,')], PD_TEST),
        case("PD8 the desk cancels the child the broker cancels itself", [(EDESK, '                        .filter(|l| by_bracket && l.bracket && l.intent != x.intent)', '                        .filter(|l| false && l.bracket && l.intent != x.intent)')], PD_TEST),
        case('PD9 a leftover child waits 100 seconds', [(EDESK, 'pub const LEFTOVER_LEG: TimeDelta = TimeDelta::seconds(10);', 'pub const LEFTOVER_LEG: TimeDelta = TimeDelta::seconds(100);')], PD_TEST),
        case('PD10 a leftover child is never looked at again', [(EDESK, '                    if !theirs.is_empty() {\n                        st.leftover_since = Some(self.now);\n                    }\n', '')], PD_TEST),
        case('PD11 the order that sold part is made smaller too', [(EDESK, 'self.resize(&s, left, V::BROKER.then_some(x.intent)).await;', 'self.resize(&s, left, None).await;')], PD_TEST),
        case('PD12 a child is cancelled and placed again, not changed in place', [(EDESK, '            let in_place = if V::BROKER {\n                match self.venue.resize(intent, left).await {', '            let in_place = if false {\n                match self.venue.resize(intent, left).await {')], PD_TEST),
        case("PD13 a second stop is placed beside the bracket's", [(EDESK, '        if has_stop || self.place_leg(s, Purpose::Stop, qty, stop).await {', '        if self.place_leg(s, Purpose::Stop, qty, stop).await {')], PD_TEST),
        case("PD14 a second take-profit is placed beside the bracket's", [(EDESK, '        if !has_target && let Some(t) = target {', '        if let Some(t) = target {')], PD_TEST),
        case("PD15 the bracket's children keep the size of the whole entry", [(EDESK, '        if has_target || has_stop {\n            self.resize(s, qty, None).await;\n        }\n', '')], PD_TEST),
        case('PD16 a stop is cancelled and placed again to move it', [(EDESK, '        if V::BROKER {\n            // The same order, at the higher price', '        if false {\n            // The same order, at the higher price')], PD_TEST),
        case("PD17 the desk forgets where it moved the stop", [(EDESK, '                    if let Some(l) = &mut st.stop {\n                        l.price = to;\n                    }\n', '')], PD_TEST),
        case("PD18 the position's record keeps the old stop", [(EDESK, '                    if let Some(h) = &mut st.held {\n                        h.stop = to;\n                    }\n                    self.notes.push(Note::StopMoved {', '                    self.notes.push(Note::StopMoved {')], PD_TEST),
        case('PD19 the exit at a broker cancels and sells at once', [(EDESK, '        if V::BROKER && !w.no_walk && st.target.is_some() {', '        if false && !w.no_walk && st.target.is_some() {')], PD_TEST),
        case('PD20 a moved take-profit is cancelled after 15 seconds', [(EDESK, '            Some((_, sent)) if w.walking && !w.cancelling && now - sent >= EXIT_REPRICE => {', '            Some((_, sent)) if false && w.walking && !w.cancelling && now - sent >= EXIT_REPRICE => {')], PD_TEST),
        case("PD21 the moved take-profit's tries aren't counted", [(EDESK, '                w.tries = tries;\n', '')], PD_TEST),
        case("PD22 a take-profit that won't move is tried again for ever", [(EDESK, '                w.walking = false;\n                w.no_walk = true;\n                w.order = None;\n                self.notes.push', '                w.walking = false;\n                w.order = None;\n                self.notes.push')], PD_TEST),
        case('PD23 the exit never ends after its take-profit sold', [(EDESK, '                    w.cancelling = false;\n                    if left.is_zero() {\n                        st.exit = None;\n                    }\n', '                    w.cancelling = false;\n')], PD_TEST),
        case("PD24 the desk forgets the bracket's take-profit", [(EDESK, '        st.target = leg(target_id, take);\n', '        let _ = (target_id, take);\n')], PD_TEST),
        case("PD25 the desk forgets the bracket's stop", [(EDESK, '        st.stop = leg(stop_id, stop);\n', '')], PD_TEST),
        case("PD26 the broker venue books no commission", [(EVENUE, '        ledger.record_commission(exec_id, usd, at)', '        let _ = (ledger, exec_id, usd, at);\n        Ok(false)')], PD_TEST),
        case("PD27 the broker venue sets no money aside", [(EVENUE, '        ledger.reserve(intent, r, budget)', '        let _ = (ledger, intent, r, budget);\n        Ok(())')], PD_TEST),
        case("PD28 the broker venue moves the take-profit when asked to raise the stop", [(EVENUE, '        self.actor.adapter().raise_stop(intent, to).await', '        self.actor.adapter().reprice_target(intent, to).await')], PD_TEST),
        case("PD29 the broker venue says a fill cost a dollar at once", [(EVENUE, '    fn cost(&mut self, _intent: IntentId, _side: Side, _qty: Decimal, _price: Decimal) -> Decimal {\n        Decimal::ZERO', '    fn cost(&mut self, _intent: IntentId, _side: Side, _qty: Decimal, _price: Decimal) -> Decimal {\n        Decimal::ONE')], PD_TEST),
        case("PD30 the simulator's order is acknowledged by a status only", [(EDESK, '                if !V::BROKER {\n                    self.ack(id);\n                }\n', '')], ENGINE_TEST),
        case("PD31 a bracket goes while entries are halted", [(XACTOR, '        if self.halted {\n            return Err(PlaceError::Halted);\n        }\n        for leg in legs {', '        for leg in legs {')], XACTOR_TEST),
        case("PD32 a bracket for another account goes", [(XACTOR, '        if let Some(other) = legs.iter().find(|i| i.account != self.account) {', '        if let Some(other) = legs.iter().find(|i| false && i.account != self.account) {')], XACTOR_TEST),
        case("PD33 a refused bracket's legs stay saved as unsent", [(XACTOR, '                for leg in legs {\n                    let _ = self.set_state(leg.id, IntentState::Rejected).await;\n                }', '')], XACTOR_TEST),
        case("PD34 a bracket's legs aren't marked sent", [(XACTOR, '                for leg in legs {\n                    if self.set_state(leg.id, IntentState::Sent).await.is_err() {\n                        self.halted = true;\n                    }\n                }', '')], XACTOR_TEST),
    ],
    "entry": [
        case('EN1 the entry limit ignores the close', [(EENTRY, '        (quote.ask + five_bp(quote.ask))\n            .min(bar_close * (Decimal::ONE + MAX_ENTRY_SLIPPAGE_PCT / Decimal::ONE_HUNDRED)),', '        quote.ask + five_bp(quote.ask),')], ENGINE_TEST),
        case('EN2 the stop is not rounded down to the cent', [(EENTRY, '    let stop = cent_down(a.stop);', '    let stop = a.stop;')], ENGINE_TEST),
        case('EN3 the liquidity cap is a hundred times too wide', [(EENTRY, '        liquidity_cap_shares: (a.limits.max_participation_pct / Decimal::ONE_HUNDRED\n', '        liquidity_cap_shares: (a.limits.max_participation_pct\n')], ENGINE_TEST),
        case("EN4 the entry cutoff is the limits' own, not the day's", [(EENTRY, '    limits.entry_cutoff_minutes =\n        u32::try_from((cx.close - cx.entry_cutoff).num_minutes()).unwrap_or(15);\n', '    let _ = &mut limits;\n')], ENGINE_TEST),
        case('EN5 the target is not rounded down to the cent', [(EENTRY, '        target: a.target.map(cent_down),', '        target: a.target,')], ENGINE_TEST),
        case('EN6 a refusal by the risk check sends the entry', [(EENTRY, '            let why = checks.iter().find(|c| c.rule == rule);\n            return Outcome::Refused {\n                rule,\n                why: why.map(|c| c.detail.clone()).unwrap_or_default(),\n                requested,\n                checks_json,\n            };', '            let _ = (rule, checks);\n            requested')], ENGINE_TEST),
        case('EN7 sizing refusals are sent at one share', [(EENTRY, "        Sizing::Reject { rule, detail } => return Outcome::Unsized { rule, why: detail },", "        Sizing::Reject { .. } => Decimal::ONE,")], ENGINE_TEST),
    ],
    "resize": [
        case('RZ1 a buy can be resized', [(IBORD, '    if current.action != Action::Sell {\n        return Err(OrderError::NotASell);\n    }\n    let wire = shares(new_qty)?;', '    let wire = shares(new_qty)?;')], RZ_TEST),
        case('RZ2 a child can be made larger', [(IBORD, '    if new_qty > old {\n        return Err(OrderError::QuantityUp', '    if false {\n        return Err(OrderError::QuantityUp')], RZ_TEST),
        case('RZ3 the same size is refused', [(IBORD, '    if new_qty > old {\n        return Err(OrderError::QuantityUp', '    if new_qty >= old {\n        return Err(OrderError::QuantityUp')], RZ_TEST),
        case('RZ4 the size is not changed', [(IBORD, '    o.total_quantity = wire;\n', '')], RZ_TEST),
        case('RZ5 the resized order is held back', [(IBORD, '    o.total_quantity = wire;\n    o.transmit = true;', '    o.total_quantity = wire;\n    o.transmit = false;')], RZ_TEST),
        case('RZ6 the adapter sends a resize as a new stop price', [(IBADP, 'self.change(intent, |o| orders::resize(o, new_qty)).await', 'self.change(intent, |o| orders::raise_stop(o, new_qty)).await')], RZ_TEST),
        case('RZ7 a change is not remembered for the next one', [(IBADP, '        self.book\n            .lock()\n            .unwrap()\n            .standing\n            .insert(id, (contract, order));\n        Ok(())', '        let _ = (contract, order);\n        Ok(())')], RZ_TEST),
    ],
    "late-commission": [
        case('LC1 a late commission counted twice', [(XLED, '        if self.executions[i].commission > Decimal::ZERO || commission.is_zero() {', '        if commission.is_zero() {')], LC_TEST),
        case('LC2 a zero commission writes a row', [(XLED, '        if self.executions[i].commission > Decimal::ZERO || commission.is_zero() {', '        if self.executions[i].commission > Decimal::ZERO {')], LC_TEST),
        case('LC3 a late commission pays money in', [(XLED, '            -commission,\n            EntryKind::Commission,\n            Link::Execution(exec_id.to_string()),', '            commission,\n            EntryKind::Commission,\n            Link::Execution(exec_id.to_string()),')], LC_TEST),
        case('LC4 the execution keeps no commission', [(XLED, '        self.executions[i].commission = commission;\n', '')], LC_TEST),
        case("LC5 the trade's fees left as they were", [(XLED, '            t.fees_usd += commission;\n            if let Some(c) = &mut t.closed {', '            if let Some(c) = &mut t.closed {')], LC_TEST),
        case("LC6 a closed trade's result left as it was", [(XLED, '                c.net_usd -= commission;\n', '')], LC_TEST),
        case("LC7 a closed trade's CAD result left as it was", [(XLED, '                c.trading_pnl_cad = round4(c.net_usd * c.fx_at_close);\n            }\n        }\n        // The shares still held', '            }\n        }\n        // The shares still held')], LC_TEST),
        case('LC8 the shares held keep their old cost', [(XLED, '            p.avg_cost = avg;\n            p.acb_cad = acb;', '            p.acb_cad = acb;')], LC_TEST),
        case('LC9 the shares held keep their old cost base', [(XLED, '            p.avg_cost = avg;\n            p.acb_cad = acb;', '            p.avg_cost = avg;')], LC_TEST),
        case('LC10 a commission before its fill accepted', [(XLED, "            return Err(LedgerError::Rule(format!(\n                \"execution {exec_id} isn't recorded, so its commission can't be\"\n            )));", "            return Ok(false);")], LC_TEST),
        case('LC11 a negative commission accepted', [(XLED, '        if usd < Decimal::ZERO {\n            return Err(LedgerError::Rule(format!(\n                "execution {exec_id}: a commission is zero or more (CK_Commission_Amount)"', '        if usd < Decimal::MIN {\n            return Err(LedgerError::Rule(format!(\n                "execution {exec_id}: a commission is zero or more (CK_Commission_Amount)"')], LC_TEST),
        case('LC12 a late commission kept unrounded', [(XLED, '        let commission = round4(usd);\n        if self.executions[i].commission', '        let commission = usd;\n        if self.executions[i].commission')], LC_TEST),
        case("LC13 a closed trade's commission changes the next position", [(XLED, '        if self.positions.get(&symbol).map(|p| p.trade) == trade\n', '        if true\n')], LC_TEST, same="the position's numbers are read from the rows, and a closed trade's rows never count towards the next position"),
    ],
    # The shadow simulator and the calibration report (B64).
    "calibration": [
        case('SH1 a row taken after 6 seconds', [(E_SHADOW, 'pub const SETTLE_MS: Ms = 5_000;', 'pub const SETTLE_MS: Ms = 6_000;')], SHADOW_TEST),
        case('SH2 the average price not rounded to the column', [(E_SHADOW, 'avg_price: (self.value / self.qty).round_dp(6),', 'avg_price: self.value / self.qty,')], SHADOW_TEST),
        case('SH3 the last fill called the first', [(E_SHADOW, 'self.first_ms.map_or(t, |f| f.min(t))', 'self.first_ms.map_or(t, |f| f.max(t))')], SHADOW_TEST),
        case('SH4 a market sell priced as a buy', [(E_SHADOW, '                engine::Side::Sell => FAR_SELL,', '                engine::Side::Sell => FAR_BUY,')], SHADOW_TEST),
        case('SH5 market data out of order accepted', [(E_SHADOW, '        if t < self.now {', '        if false {')], SHADOW_TEST),
        case('SH6 an intent shadowed twice', [(E_SHADOW, '        if self.tracked.contains_key(&intent.id) {', '        if false {')], SHADOW_TEST),
        case("SH7 a bracket across two stocks", [(E_SHADOW, 'if take_profit.symbol != entry.symbol || stop.symbol != entry.symbol {', 'if false {')], SHADOW_TEST),
        case("SH8 the basis is the last fill's", [(E_SHADOW, 'tr.basis.get_or_insert(basis);', 'tr.basis = Some(basis);')], SHADOW_TEST),
        case('SH9 an end told twice moves the end', [(E_SHADOW, 't.ended_ms.get_or_insert(now);', 't.ended_ms = Some(now);')], SHADOW_TEST),
        case('SH10 a row taken the moment the order ends', [(E_SHADOW, 'now.saturating_sub(ended) >= SETTLE_MS', 'now.saturating_sub(ended) >= 0')], SHADOW_TEST),
        case('SH11 a row taken only after the settle time has passed', [(E_SHADOW, 'now.saturating_sub(ended) >= SETTLE_MS', 'now.saturating_sub(ended) > SETTLE_MS')], SHADOW_TEST),
        case('SH12 a stock met after the open is closed', [(E_SHADOW, '            if open {\n                s.step(Input::Open { t: now.max(0) });', '            if false {\n                s.step(Input::Open { t: now.max(0) });')], SHADOW_TEST),
        case("SH13 IBKR's fills not counted", [(E_SHADOW, '            t.actual.add(at_ms, qty, price);', '            drop((at_ms, qty, price));')], SHADOW_TEST),
        case('SH14 rows in no order', [(E_SHADOW, '        intents.sort();\n', '')], SHADOW_TEST),
        case('SH15 a refused single order followed', [(E_SHADOW, '        if refused.is_none() {\n            self.track(intent, id);', '        if true {\n            self.track(intent, id);')], SHADOW_TEST, same="the simulator refuses only a change or a cancel of an order it doesn't have, never a new order, so the check is a guard no input reaches"),
        case('SH16 a refused bracket followed', [(E_SHADOW, '        if refused.is_none() {\n            self.track(entry, ids[0]);', '        if true {\n            self.track(entry, ids[0]);')], SHADOW_TEST, same="the simulator refuses only a change or a cancel of an order it doesn't have, never a new bracket, so the check is a guard no input reaches"),
        case('SH17 a basis with no predicted fill', [(E_SHADOW, 'basis: t.predicted.seen().and(t.basis),', 'basis: t.basis.or(Some(Basis::Marketable)),')], SHADOW_TEST),
        case('SH18 the simulated order keeps working after its row is taken', [(E_SHADOW, '            if !t.sim_done && !whole {', '            if false {')], SHADOW_TEST),
        case('SH19 the open not passed to the other stocks', [(E_SHADOW, 'for sim in self.books.values_mut() {', 'for sim in self.books.values_mut().take(1) {')], SHADOW_TEST),
        case('SH20 a taken row handed back again', [(E_SHADOW, '            let Some(t) = self.tracked.remove(&intent) else {', '            let Some(t) = self.tracked.get(&intent).cloned() else {')], SHADOW_TEST),

        case('C1 a suggestion from 19 measurements', [(SIM_CAL, 'pub const MIN_SAMPLES: usize = 20;', 'pub const MIN_SAMPLES: usize = 19;')], SIM_CAL_TEST),
        case('C2 the upper of two middle values', [(SIM_CAL, '(v[mid - 1] + v[mid]) / Decimal::TWO', 'v[mid]')], SIM_CAL_TEST),
        case('C3 the middle of unsorted values', [(SIM_CAL, '    v.sort();\n', '')], SIM_CAL_TEST),
        case('C4 late and early swapped', [(SIM_CAL, 'Decimal::from(actual.first_fill_ms) - Decimal::from(predicted.first_fill_ms)', 'Decimal::from(predicted.first_fill_ms) - Decimal::from(actual.first_fill_ms)')], SIM_CAL_TEST),
        case('C5 a sell that got less called better', [(SIM_CAL, '        predicted.avg_price - actual.avg_price\n', '        actual.avg_price - predicted.avg_price\n')], SIM_CAL_TEST),
        case('C6 a buy that paid more called better', [(SIM_CAL, '    if buy {\n        actual.avg_price - predicted.avg_price', '    if buy {\n        predicted.avg_price - actual.avg_price')], SIM_CAL_TEST),
        case('C7 the cost over the predicted shares', [(SIM_CAL, 'v.worse_usd += worse(s.buy, p, a) * a.qty;', 'v.worse_usd += worse(s.buy, p, a) * p.qty;')], SIM_CAL_TEST),
        case('C8 an order only the simulator filled counted for IBKR', [(SIM_CAL, '(Some(_), None) => v.sim_only += 1,', '(Some(_), None) => v.broker_only += 1,')], SIM_CAL_TEST),
        case('C9 an order only IBKR filled counted for the simulator', [(SIM_CAL, '(None, Some(_)) => v.broker_only += 1,', '(None, Some(_)) => v.sim_only += 1,')], SIM_CAL_TEST),
        case('C10 an order neither filled counted nowhere', [(SIM_CAL, '(None, None) => v.neither += 1,', '(None, None) => {}')], SIM_CAL_TEST),
        case('C11 predicted shares only where IBKR filled', [(SIM_CAL, 'v.predicted_shares += s.predicted.map_or(', 'v.predicted_shares += s.predicted.filter(|_| s.actual.is_some()).map_or(')], SIM_CAL_TEST),
        case("C12 IBKR's shares only where a fill was predicted", [(SIM_CAL, 'v.actual_shares += s.actual.map_or(', 'v.actual_shares += s.actual.filter(|_| s.predicted.is_some()).map_or(')], SIM_CAL_TEST),
        case('C13 a rule that predicted nothing listed', [(SIM_CAL, '        if of.is_empty() {\n            continue;\n        }\n', '')], SIM_CAL_TEST),
        case('C14 every rule given every order', [(SIM_CAL, 'Some((p, b)) if *b == basis => Some((*s, p)),', 'Some((p, _)) => Some((*s, p)),')], SIM_CAL_TEST),
        case('C15 a suggestion rounded down', [(SIM_CAL, 'rust_decimal::RoundingStrategy::MidpointAwayFromZero', 'rust_decimal::RoundingStrategy::ToZero')], SIM_CAL_TEST),
        case('C16 a setting suggested below zero', [(SIM_CAL, '    Some(ms.max(0))', '    Some(ms)')], SIM_CAL_TEST),
        case('C17 an acknowledgement before the send counted', [(SIM_CAL, '.filter(|ms| **ms >= 0)', '.filter(|_| true)')], SIM_CAL_TEST),
        case('C18 an acknowledgement after 0 ms left out', [(SIM_CAL, '.filter(|ms| **ms >= 0)', '.filter(|ms| **ms > 0)')], SIM_CAL_TEST),
        case("C19 an older version's stops tune stop_ms", [(SIM_CAL, '        .filter(|v| v.version == current)\n', '')], SIM_CAL_TEST),
        case('C20 stop_ms suggested without the setting', [(SIM_CAL, 'suggested: suggest(stops, params.stop_ms),', 'suggested: suggest(stops, 0),')], SIM_CAL_TEST),
        case('C21 arrival_ms suggested on top of the setting', [(SIM_CAL, 'suggested: suggest(acks, 0),', 'suggested: suggest(acks, params.arrival_ms),')], SIM_CAL_TEST),
        case('C22 the version in force not first', [(SIM_CAL, 'by_version.remove(current)', 'by_version.remove("")')], SIM_CAL_TEST),
        case('C23 stop_ms tuned from marketable fills', [(SIM_CAL, 'l.basis == Basis::Stop', 'l.basis == Basis::Marketable')], SIM_CAL_TEST),
        case("C24 arrival_ms shows stop_ms's value", [(SIM_CAL, '            now: params.arrival_ms,', '            now: params.stop_ms,')], SIM_CAL_TEST),
        case('C25 a rule under another name', [(SIM_CAL, 'Basis::PriceCame => "PriceCame",', 'Basis::PriceCame => "Price",')], SIM_CAL_TEST),
        case('C26 the smallest and largest swapped', [(SIM_CAL, 'let (min, max) = (*v.first()?, *v.last()?);', 'let (max, min) = (*v.first()?, *v.last()?);')], SIM_CAL_TEST),

        case('A1 a week of eight days', [(API_CAL, 'to.checked_sub_days(Days::new(DAYS - 1))', 'to.checked_sub_days(Days::new(DAYS))')], API_CAL_TEST),
        case('A2 the last day left out', [(API_CAL, '(from, day_start(from), day_start(after))', '(from, day_start(from), day_start(to))')], API_CAL_TEST),
        case('A3 a report for Virtual', [(API_CAL, '    if env == Env::Virtual {', '    if false {')], API_CAL_TEST),
        case('A4 every version called the one in force', [(API_CAL, 'current: v.version == current,', 'current: true,')], API_CAL_TEST),
        case('A5 the cost without its cents', [(API_CAL, 'worse_usd: v.worse_usd.round_dp(2),', 'worse_usd: v.worse_usd.round_dp(0),')], API_CAL_TEST),
        case('A6 the two one-sided counts swapped', [(API_CAL, 'sim_only: count(v.sim_only),', 'sim_only: count(v.broker_only),'), (API_CAL, 'broker_only: count(v.broker_only),', 'broker_only: count(v.sim_only),')], API_CAL_TEST),
        case('A7 no number of measurements needed', [(API_CAL, 'needed: count(MIN_SAMPLES),', 'needed: 0,')], API_CAL_TEST),
        case('A8 the day asked for ignored', [(API_CAL, 'let s = st.backend.shadow(env, to).await?;', 'let s = st.backend.shadow(env, None).await?;')], API_CAL_TEST),
        case("A9 the week's first day from today", [(API_CAL, 'let (from, _, _) = week(s.to);', 'let (from, _, _) = week(s.today);')], API_CAL_TEST),
        case('A10 neither counted as both', [(API_CAL, 'neither: count(v.neither),', 'neither: count(v.both),')], API_CAL_TEST),
        case('A11 the predicted shares shown for IBKR', [(API_CAL, 'actual_shares: v.actual_shares.normalize(),', 'actual_shares: v.predicted_shares.normalize(),')], API_CAL_TEST),
        case("A12 the in-memory backend gives every environment's rows", [(API_BACKEND, '.filter(|r| r.env == env && r.ended_utc >= start && r.ended_utc < end)', '.filter(|r| r.ended_utc >= start && r.ended_utc < end)')], API_CAL_TEST),
        case("A13 the in-memory backend takes the week's end in", [(API_BACKEND, '.filter(|r| r.env == env && r.ended_utc >= start && r.ended_utc < end)', '.filter(|r| r.env == env && r.ended_utc >= start && r.ended_utc <= end)')], API_CAL_TEST),
        case("A14 the in-memory backend gives every environment's acknowledgements", [(API_BACKEND, '.filter(|a| a.env == env && a.sent_utc >= start && a.sent_utc < end)', '.filter(|a| a.sent_utc >= start && a.sent_utc < end)')], API_CAL_TEST),
        case("A15 the in-memory backend leaves the week's first moment out", [(API_BACKEND, '.filter(|r| r.env == env && r.ended_utc >= start && r.ended_utc < end)', '.filter(|r| r.env == env && r.ended_utc > start && r.ended_utc < end)')], API_CAL_TEST),

        case('SS1 a row saved twice is an error', [(S_SHADOW, '\n         WHERE NOT EXISTS (SELECT 1 FROM trd.SimShadow WHERE IntentId = @P1);', ';')], SHADOW_SQL),
        case("SS2 IBKR's shares saved as the predicted ones", [(S_SHADOW, '            &r.actual.map_or(Decimal::ZERO, |f| f.qty),', '            &p.map_or(Decimal::ZERO, |(f, _)| f.qty),')], SHADOW_SQL),
        case('SS3 a row dated when it was saved', [(S_SHADOW, '            &r.ended_utc.naive_utc(),', '            &Utc::now().naive_utc(),')], SHADOW_SQL),
        case("SS4 every environment's rows read", [(S_SHADOW, 'WHERE s.Env = @P1 AND s.CreatedUtc >= @P2', 'WHERE @P1 = @P1 AND s.CreatedUtc >= @P2')], SHADOW_SQL),
        case("SS5 the period's end taken in", [(S_SHADOW, 's.CreatedUtc < @P3', 's.CreatedUtc <= @P3')], SHADOW_SQL),
        case("SS6 the period's start left out", [(S_SHADOW, 's.CreatedUtc >= @P2', 's.CreatedUtc > @P2')], SHADOW_SQL),
        case('SS7 rows in the order they were saved', [(S_SHADOW, 'ORDER BY s.CreatedUtc, s.Seq;', 'ORDER BY s.Seq;')], SHADOW_SQL),
        case('SS8 a sell read as a buy', [(S_SHADOW, 'buy: r.get::<&str, _>(2) == Some("BUY"),', 'buy: r.get::<&str, _>(2) == Some("SELL"),')], SHADOW_SQL),
        case('SS9 the time taken from the later SUBMITTED row', [(S_SHADOW, "COALESCE(MIN(CASE WHEN e.EventType = 'SUBMIT_REQUESTED' THEN e.EventUtc END),", "COALESCE(MIN(CASE WHEN e.EventType = 'SUBMITTED' THEN e.EventUtc END),")], SHADOW_SQL),
        case("SS10 the system's own ACKNOWLEDGED row counted", [(S_SHADOW, " AND e.Source = 'BROKER' THEN", " THEN")], SHADOW_SQL),
        case("SS11 IBKR's last acknowledgement used", [(S_SHADOW, "MIN(CASE WHEN e.EventType = 'ACKNOWLEDGED'", "MAX(CASE WHEN e.EventType = 'ACKNOWLEDGED'")], SHADOW_SQL),
        case("SS12 every environment's acknowledgements read", [(S_SHADOW, '                 WHERE e.Env = @P1\n', '                 WHERE @P1 = @P1\n')], SHADOW_SQL),
        case('SS13 an order never acknowledged read', [(S_SHADOW, ' AND o.Acked IS NOT NULL', '')], SHADOW_SQL),
        case('SS14 the period by the acknowledgement', [(S_SHADOW, 'WHERE o.Sent >= @P2 AND o.Sent < @P3', 'WHERE o.Acked >= @P2 AND o.Acked < @P3')], SHADOW_SQL),
        case('SS15 no predicted fill read as one', [(S_SHADOW, '    if q <= Decimal::ZERO {', '    if q < Decimal::ZERO {')], SHADOW_SQL),
        case('SS16 a predicted price saved for no predicted fill', [(S_SHADOW, '            &p.map(|(f, _)| f.avg_price),', '            &Some(p.map_or(Decimal::ONE, |(f, _)| f.avg_price)),')], SHADOW_SQL),
        case('SS17 the SQL backend drops the milliseconds', [(API_SQL, 'first_fill_ms: f.first_fill_utc.timestamp_millis(),', 'first_fill_ms: f.first_fill_utc.timestamp() * 1000,')], SHADOW_SQL),
        case("SS18 the SQL backend reads Paper's rows for every environment", [(API_SQL, '        let rows = with_conn!(self, c => shadow::compared(c, scope, start, end))?;', '        let rows = with_conn!(self, c => shadow::compared(c, "PAPER", start, end))?;')], SHADOW_SQL),
        case("SS19 the acknowledgement period ends a day early", [(API_SQL, 'shadow::ack_ms(c, scope, start, end)', 'shadow::ack_ms(c, scope, start, end - chrono::Duration::days(3))')], SHADOW_SQL),
    ],
    # Reconciliation, stops and cash in the engine (B62). The Stage 4 rules' own 33 are M1 to M33 under broker-ibkr.
    "reconcile": [
        case('R1 a check every 6 minutes', [(E_RECONCILER, 'pub const PERIOD_MS: Millis = 300_000;', 'pub const PERIOD_MS: Millis = 360_000;')], RECON_TEST),
        case('R2 no check at startup', [(E_RECONCILER, '            return Some(Why::Startup);', '            return None;')], RECON_TEST),
        case('R3 a check due while the link is down', [(E_RECONCILER, '        if !f.link_up || !f.database_ok {', '        if !f.database_ok {')], RECON_TEST),
        case('R4 a check due while the database is down', [(E_RECONCILER, '        if !f.link_up || !f.database_ok {', '        if !f.link_up {')], RECON_TEST),
        case('R5 a database outage between two ticks forgotten', [(E_RECONCILER, '            self.database_was_down = true;', '            self.database_was_down = false;')], RECON_TEST),
        case('R6 a reconnect asks for no check', [(E_RECONCILER, 'f.reconcile_requests > self.requests_seen', 'f.reconcile_requests > u64::MAX - 1')], RECON_TEST),
        case('R7 a reconnect during the check lost', [(E_RECONCILER, 'self.requests_seen = self.requests_seen.max(f.reconcile_requests);', 'self.requests_seen = u64::MAX;')], RECON_TEST),
        case('R8 the close checked on every tick', [(E_RECONCILER, 'f.closed_session.is_some() && f.closed_session != self.closed', 'f.closed_session.is_some()')], RECON_TEST),
        case('R9 a check you asked for repeats', [(E_RECONCILER, '        self.asked = false;\n', '')], RECON_TEST),
        case('R10 the second look after 5 minutes', [(E_RECONCILER, '.then_some((now + SECOND_LOOK_MS, round.why));', '.then_some((now + PERIOD_MS, round.why));')], RECON_TEST),
        case('R11 a failed check tried again on every tick', [(E_RECONCILER, 'if self.wait_until.is_some_and(|t| now < t) {', 'if false {')], RECON_TEST),
        case('R13 an unreadable IBKR reported healthy', [(E_RECONCILER, '            Outcome::Failed(_) => None,', '            Outcome::Failed(_) => Some(Status::Healthy),')], RECON_TEST),
        case('R14 an unexpected position counted as a reconciliation difference', [(E_RECONCILER, '                    .filter(|d| !d.unexpected)\n', '')], RECON_TEST),
        case('R15 an unexpected position raises nothing', [(E_RECONCILER, '            .any(|d| d.unexpected)', '            .any(|d| d.unexpected && false)')], RECON_TEST),
        case('R16 the grace period used at startup', [(E_RECONCILER, 'if trading && why != Why::Startup {', 'if trading {')], RECON_TEST),
        case('R17 the grace period used outside the session', [(E_RECONCILER, 'if trading && why != Why::Startup {', 'if why != Why::Startup {')], RECON_TEST),
        case('R18 a working order IBKR lost is no difference', [(E_RECONCILER, 'Verdict::Missing => round.differences.push(open_order(', 'Verdict::Missing => drop(open_order(')], RECON_TEST),
        case('R19 an unreadable status is no difference', [(E_RECONCILER, 'Verdict::Unknown => round.differences.push(open_order(', 'Verdict::Unknown => drop(open_order(')], RECON_TEST),
        case('R20 a late entry not cancelled', [(E_RECONCILER, 'round.actions.push(Action::CancelLate { intent });', 'drop(intent);')], RECON_TEST),
        case('R21 a confirmed order confirmed again at every check', [(E_RECONCILER, '                Verdict::Working => {\n                    if i.state == Saved::Unconfirmed {', '                Verdict::Working => {\n                    if true {')], RECON_TEST),
        case('R22 an order placed by hand blocks nothing', [(E_RECONCILER, '            round.actions.push(Action::BlockStock {', '            drop(Action::BlockStock {')], RECON_TEST),
        case('R23 the second look not compared with the first', [(E_RECONCILER, 'confirmed_mismatches(&first, report, books.filled_since)', 'confirmed_mismatches(report, report, books.filled_since)')], RECON_TEST),
        case('R24 a fill between the two looks ignored', [(E_RECONCILER, 'confirmed_mismatches(&first, report, books.filled_since)', 'confirmed_mismatches(&first, report, &HashSet::new())')], RECON_TEST),
        case("R25 a first look kept after the position agreed", [(E_RECONCILER, '        if report.position_mismatches.is_empty() {\n            self.first = None;', '        if report.position_mismatches.is_empty() {')], RECON_TEST),
        case('R26 any larger position at IBKR called unexpected', [(E_RECONCILER, 'let unexpected = *ours == yours && *theirs > *ours;', 'let unexpected = *theirs > *ours;')], RECON_TEST),
        case("R27 a stop placed on shares the bot didn't open", [(E_RECONCILER, '                if missing && not_the_bots(s) {', '                if false {')], RECON_TEST),
        case('R28 a missing stop is a difference at once', [(E_RECONCILER, '                if self.asked_for.contains(&key) {', '                if true {')], RECON_TEST),
        case('R29 a stop that stays missing never suspends', [(E_RECONCILER, '                if self.asked_for.contains(&key) {', '                if false {')], RECON_TEST),
        case('R30 a stop asked for once is remembered for ever', [(E_RECONCILER, '        self.asked_for = asked;', '        self.asked_for.extend(asked);')], RECON_TEST),
        case('R31 the cash count survives a check without a figure', [(E_RECONCILER, '            self.last_cash = None;\n            return;', '            return;')], RECON_TEST),
        case('R32 a fill between the cash checks ignored', [(E_RECONCILER, 'cash_difference(before, now, books.cash_moved_since, CASH_TOLERANCE_USD)', 'cash_difference(before, now, false, CASH_TOLERANCE_USD)')], RECON_TEST),
        case('R33 a cash tolerance of USD 30', [(E_RECONCILER, 'Decimal::from_parts(25, 0, 0, false, 0)', 'Decimal::from_parts(30, 0, 0, false, 0)')], RECON_TEST),
        case('R34 IBKR cash trusted for 15 minutes', [(E_RECONCILER, 'pub const CASH_MAX_AGE_MS: i64 = 600_000;', 'pub const CASH_MAX_AGE_MS: i64 = 900_000;')], RECON_TEST),
        case('R35 a grace period of 2 minutes', [(E_RECONCILER, 'pub const GRACE_MS: i64 = 60_000;', 'pub const GRACE_MS: i64 = 120_000;')], RECON_TEST),
        case('R36 the close saved under a name the table refuses', [(E_RECONCILER, '            Why::Close => "EOD",', '            Why::Close => "CLOSE",')], RECON_TEST),
        case('R37 an order difference saved under a name the table refuses', [(E_RECONCILER, '            Kind::OpenOrder => "OPEN_ORDER",', '            Kind::OpenOrder => "ORDER",')], RECON_TEST),
        case('R38 a difference told to nobody', [(E_RECONCILER, '            round.outcome = Outcome::Mismatch;\n            for d in &round.differences {', '            round.outcome = Outcome::Mismatch;\n            for d in round.differences.iter().take(0) {')], RECON_TEST),
        case('R39 differences found but the run called OK', [(E_RECONCILER, '            round.outcome = Outcome::Mismatch;\n', '')], RECON_TEST),
        case('R40 a corrected fill recorded as a second fill', [(E_RECONCILER, '            round.actions.push(Action::ReplaceFill {\n                old: old.clone(),\n                new: new.clone(),\n            });', '            round.actions.push(Action::RecordFill {\n                exec_id: new.clone(),\n            });\n            let _ = old;')], RECON_TEST),
        # ORD-5: the stop watch.
        case('W1 a stop may take 11 seconds', [(BI_PROTECT, 'pub const STOP_CONFIRM_MS: Millis = 10_000;', 'pub const STOP_CONFIRM_MS: Millis = 11_000;')], RECON_TEST),
        case('W2 a confirmed stop is watched again at the next fill', [(BI_PROTECT, '        if !self.confirmed.contains(stop) {', '        if true {')], RECON_TEST),
        case('W3 a cancelled stop counts as confirmed', [(BI_PROTECT, 'if matches!(status, Status::Working | Status::Filled) {', 'if matches!(status, Status::Working | Status::Filled | Status::Cancelled) {')], RECON_TEST),
        case('W4 a stop that filled is still waited for', [(BI_PROTECT, 'if matches!(status, Status::Working | Status::Filled) {', 'if matches!(status, Status::Working) {')], RECON_TEST),
        case('W5 a stop that stopped working stays confirmed', [(BI_PROTECT, '            // A stop that was working and no longer is must be confirmed again.\n            self.confirmed.remove(stop);', '')], RECON_TEST),
        case('W6 an overdue stop reported on every tick', [(BI_PROTECT, '        for o in &late {\n            self.waiting.remove(&o.stop);\n        }\n', '')], RECON_TEST),
        case('W7 exactly 10 seconds is not yet overdue', [(BI_PROTECT, 'now.saturating_sub(*since) >= STOP_CONFIRM_MS', 'now.saturating_sub(*since) > STOP_CONFIRM_MS')], RECON_TEST),
        case('W8 a closed position is still waited for', [(BI_PROTECT, '        self.waiting.remove(stop);\n        self.confirmed.remove(stop);', '        self.confirmed.remove(stop);')], RECON_TEST),
        case('W9 the newest wait reported first', [(BI_PROTECT, 'b.waited_ms.cmp(&a.waited_ms)', 'a.waited_ms.cmp(&b.waited_ms)')], RECON_TEST),
        # CAP-4: IBKR's cash.
        case("CA1 another account's cash read", [(BI_ADAPTER, 'r.account == self.account && r.tag == CASH_TAG && r.currency == currency', 'r.tag == CASH_TAG && r.currency == currency')], BI_TEST),
        case('CA2 no USD row read as zero', [(BI_ADAPTER, '            .ok_or_else(|| GatewayError("IBKR sent no USD cash row for this account".into()))?;', '            .unwrap_or_default();')], BI_TEST),
        case('CA3 the total across currencies read as USD cash', [(BI_ADAPTER, 'pub const CASH_TAG: &str = "CashBalance";', 'pub const CASH_TAG: &str = "TotalCashBalance";')], BI_TEST),
        case('CA4 cash not asked for by currency', [(BI_LIVE_GATEWAY, 'const LEDGER_TAGS: &[&str] = &["$LEDGER:USD", "$LEDGER:CAD"];', 'const LEDGER_TAGS: &[&str] = &["$LEDGER"];')], BI_TEST),
        case('CA5 a cash reply cut short accepted', [(BI_LIVE_GATEWAY, '        if !matches!(items.last(), Some(AccountSummaryResult::End)) {', '        if false {')], BI_TEST),
        case('CA6 an unreadable figure read as zero', [(BI_ADAPTER, '                    r.value.trim().parse::<Decimal>().map_err(|_| {\n                        GatewayError(format!("unreadable {currency} cash {:?}", r.value))\n                    })', '                    Ok::<Decimal, GatewayError>(r.value.trim().parse::<Decimal>().unwrap_or_default())')], BI_TEST),
        case('CA7 the stand-in session sees cash of a wrong currency', [(BI_ADAPTER, 'r.account == self.account && r.tag == CASH_TAG && r.currency == currency', 'r.account == self.account && r.tag == CASH_TAG')], BI_TEST),
        # trd.ReconciliationRun and trd.ReconciliationDiff.
        case('SR1 a run saved twice fails or doubles', [(S_RECON, 'IF NOT EXISTS (SELECT 1 FROM trd.ReconciliationRun WHERE RunId = @P1)', 'IF 1 = 1')], RECON_SQL),
        case('SR2 resolved differences listed as open', [(S_RECON, ' AND d.ResolvedUtc IS NULL\n', '\n')], RECON_SQL),
        case("SR3 a run's differences saved outside its transaction", [(S_RECON, '             BEGIN TRANSACTION;\n', ''), (S_RECON, '             COMMIT;\n', ''), (S_RECON, '"SET NOCOUNT ON; SET XACT_ABORT ON;\n         IF NOT EXISTS', '"SET NOCOUNT ON;\n         IF NOT EXISTS')], RECON_SQL),
        case('SR4 a long text refused instead of cut', [(S_RECON, '    s.chars().take(400).collect()', '    s.to_string()')], RECON_SQL, same="SQL Server's OPENJSON cuts a longer text to its NVARCHAR(400) column the same way, as the test's 450 characters show; the cut in Rust only makes that explicit"),
        case("SR5 the difference's stock not looked up", [(S_RECON, 'WHERE i.Symbol = j.symbol),', 'WHERE i.Symbol = j.symbol AND 1 = 0),')], RECON_SQL),
    ],
    "broker-ibkr": [
        # The Stage 4 review's planted bugs, as the spike ran them (reconciliation, stops, cash).
        case('M1 PreSubmitted read as unknown', [(BI_SNAPSHOT, 'K::PreSubmitted | K::PendingSubmit | K::Submitted => Status::Working,', 'K::PendingSubmit | K::Submitted => Status::Working,\n        K::PreSubmitted => Status::Unknown,')], BI_TEST),
        case('M2 PendingCancel read as cancelled', [(BI_SNAPSHOT, 'K::PendingCancel => Status::Working,', 'K::PendingCancel => Status::Cancelled,')], BI_TEST),
        case('M3 ApiCancelled in the open list read as cancelled', [(BI_SNAPSHOT, 'List::Open => Status::Working,', 'List::Open => Status::Cancelled,')], BI_TEST),
        case('M4 an unreadable status read as working', [(BI_SNAPSHOT, 'K::ApiPending | K::Unknown(_) => Status::Unknown,', 'K::ApiPending | K::Unknown(_) => Status::Working,')], BI_TEST),
        case('M5 grace boundary off by one', [(BI_RECONCILE, 'snap.started_ms - i.saved_ms < grace_ms', 'snap.started_ms - i.saved_ms <= grace_ms')], RECON_TEST),
        case('M6 no grace in periodic checks', [(BI_RECONCILE, 'snap.started_ms - i.saved_ms < grace_ms', 'snap.started_ms - i.saved_ms < 0 * grace_ms')], RECON_TEST),
        case('M7 a late take-profit or stop is cancelled', [(BI_RECONCILE, 'let entry_unfilled = i.parent.is_none() && !has_fills(&i.intent_id);', 'let entry_unfilled = !has_fills(&i.intent_id);')], RECON_TEST),
        case('M8 a late entry with fills is cancelled', [(BI_RECONCILE, 'let entry_unfilled = i.parent.is_none() && !has_fills(&i.intent_id);', 'let entry_unfilled = i.parent.is_none();')], RECON_TEST),
        case('M9 fills seen only in executions are missed', [(BI_RECONCILE, '|| snap.executions.iter().any(|e| e.order_ref == id)', '|| false')], RECON_TEST),
        case('M10 a fill between snapshots is ignored', [(BI_RECONCILE, ' && !filled_between.contains(&m.0)', '')], RECON_TEST),
        case('M11 one snapshot is enough', [(BI_RECONCILE, 'first.position_mismatches.contains(m) && ', '')], RECON_TEST),
        case('M12 your shares not expected at IBKR', [(BI_RECONCILE, 'copied().unwrap_or_default() + yours;', 'copied().unwrap_or_default();')], RECON_TEST),
        case('M13 the bot stops may cover your shares', [(BI_RECONCILE, 'let bots = theirs - yours;', 'let bots = theirs;')], RECON_TEST),
        case('M14 no answer from IBKR is ignored', [(BI_PROTECT, 'if !f.snapshot_ok {', 'if false && !f.snapshot_ok {')], RECON_TEST),
        case('M15 an unreadable stop is replaced', [(BI_PROTECT, 'Some(Status::Unknown) => StopAction::CancelThenWait,', 'Some(Status::Unknown) => StopAction::PlaceNewStop,')], RECON_TEST),
        case('M16 exit at once outside regular hours', [(BI_PROTECT, 'if f.regular_hours && f.bid <= f.stop_price {', 'if f.bid <= f.stop_price {')], RECON_TEST),
        case('M17 bid exactly at the stop gets a new stop', [(BI_PROTECT, 'f.bid <= f.stop_price', 'f.bid < f.stop_price')], RECON_TEST),
        case('M18 unreadable sells not counted as live', [(BI_PROTECT, 'matches!(o.status, Status::Working | Status::Unknown)', 'matches!(o.status, Status::Working)')], RECON_TEST),
        case('M19 a bracket counted twice', [(BI_PROTECT, '*e = (*e).max(left);', '*e += left;')], RECON_TEST),
        case('M20 the last share may not be covered', [(BI_PROTECT, '+ new_shares <= bot_shares', '+ new_shares < bot_shares')], RECON_TEST),
        case('M21 an empty sell allowed', [(BI_PROTECT, 'new_shares > Decimal::ZERO\n        && ', '')], RECON_TEST),
        case('M22 the higher cash figure used', [(BI_CASH, 'ledger_usd.min(b.usd)', 'ledger_usd.max(b.usd)')], RECON_TEST),
        case('M23 stale boundary off by one', [(BI_CASH, '(0..=max_age_ms)', '(0..max_age_ms)')], RECON_TEST),
        case('M24 a figure from the future accepted', [(BI_CASH, '(0..=max_age_ms)', '(i64::MIN..=max_age_ms)')], RECON_TEST),
        case('M25 negative cash allowed', [(BI_CASH, '(ledger_usd.min(b.usd) - reserved_usd).max(Decimal::ZERO)', '(ledger_usd.min(b.usd) - reserved_usd)')], RECON_TEST),
        case('M26 tolerance boundary off by one', [(BI_CASH, 'a.abs() > tolerance && b.abs() > tolerance', 'a.abs() >= tolerance && b.abs() >= tolerance')], RECON_TEST),
        case('M27 one check is enough', [(BI_CASH, 'a.abs() > tolerance && b.abs() > tolerance', 'b.abs() > tolerance')], RECON_TEST),
        case('M28 cash movement between checks ignored', [(BI_CASH, '!cash_moved_between && ', '')], RECON_TEST),
        case('M29 a waiting bracket stop counted as excess', [(BI_RECONCILE, '} else if firm > bots {', '} else if firm + waiting > bots {')], RECON_TEST),
        case('M30 every stop treated as firm', [(BI_RECONCILE, 'if o.parent_id.is_some_and(|p| entry_live.contains(&p)) {', 'if false {')], RECON_TEST),
        case('M31 a waiting bracket stop not counted as cover', [(BI_RECONCILE, 'if firm + waiting < bots {', 'if firm < bots {')], RECON_TEST),
        case('M32 an unreadable entry treated as finished', [(BI_RECONCILE, 'matches!(o.status, Status::Working | Status::Unknown)', 'matches!(o.status, Status::Working)')], RECON_TEST),
        case('M33 a dead stop counted as cover', [(BI_RECONCILE, 'o.order_type == "STP" && live(o);', 'o.order_type == "STP";')], RECON_TEST),
        # The tick parser (8.4).
        case('T1 a line with extra fields accepted', [(BI_TICKS, 'if f.len() != 6 {', 'if f.len() < 6 {')], BI_TEST),
        case('T2 a zero price accepted', [(BI_TICKS, 'if price.is_some_and(|p| p.is_zero()) {', 'if false {')], BI_TEST),
        case('T3 time zero accepted', [(BI_TICKS, 'if time_ms <= 0 {', 'if time_ms < 0 {')], BI_TEST),
        case('T4 an unreadable flag read as false', [(BI_TICKS, '_ => return Err(TickError::Flag),', '_ => false,')], BI_TEST),
        case('T5 a negative number accepted', [(BI_TICKS, 'if d.is_sign_negative() && !d.is_zero() {', 'if false {')], BI_TEST),
        # Five-second and one-minute bars (8.4).
        case('B1 an unchanged total read as a reset', [(BI_BARS, 'Some(prev) if total >= prev =>', 'Some(prev) if total > prev =>')], BI_TEST),
        case('B2 a gap leaves the open bar complete', [(BI_BARS, '        self.last_total = None;\n        if let Some(o) = self.open.as_mut() {\n            o.complete = false;\n        }\n', '        self.last_total = None;\n')], BI_TEST),
        case('B3 a late trade loses its shares', [(BI_BARS, '                        o.volume += shares;\n                        if baseline {', '                        if baseline {')], BI_TEST),
        case('B4 bars closed without the grace period', [(BI_BARS, 'bucket(now_ms - GRACE_MS)', 'bucket(now_ms)')], BI_TEST),
        case('B5 a flat bar after a gap counted complete', [(BI_BARS, 'Some(c) => Bar::flat(ns, c, !self.gap),', 'Some(c) => Bar::flat(ns, c, true),')], BI_TEST),
        case('B6 a minute with a bar missing counted complete', [(BI_BARS, 'complete: bars.len() == BARS_PER_MINUTE', 'complete: bars.len() >= BARS_PER_MINUTE - 1')], BI_TEST),
        case("B7 the minute's high from its first bar", [(BI_BARS, 'high: bars.iter().map(|b| b.high).max()?,', 'high: first.high,')], BI_TEST),
        case("B8 the minute's volume from its last bar", [(BI_BARS, 'volume: bars.iter().map(|b| b.volume).sum(),', 'volume: last.volume,')], BI_TEST),
        # Historical-data pacing (8.5).
        case('PC1 large requests not spaced', [(BI_PACING, 'pub const LARGE_SPACING_MS: i64 = 500;', 'pub const LARGE_SPACING_MS: i64 = 0;')], BI_TEST),
        case('PC2 identical requests not held', [(BI_PACING, 'pub const IDENTICAL_MS: i64 = 15_000 + MARGIN_MS;', 'pub const IDENTICAL_MS: i64 = 0;')], BI_TEST),
        case('PC3 a sixth request in the burst allowed', [(BI_PACING, 'if burst.len() >= MAX_IN_BURST {', 'if burst.len() > MAX_IN_BURST {')], BI_TEST),
        case('PC4 the ten-minute window without its margin', [(BI_PACING, '.filter(|(t, _)| now_ms - t < WINDOW_MS)\n            .map(|(t, q)| (*t, q.weight()))', '.filter(|(t, _)| now_ms - t < WINDOW_MS - MARGIN_MS)\n            .map(|(t, q)| (*t, q.weight()))')], BI_TEST),
        case('PC5 BID_ASK counts once', [(BI_PACING, 'if self.what == What::BidAsk { 2 } else { 1 }', 'if self.what == What::BidAsk { 1 } else { 1 }')], BI_TEST),
        # Orders as IBKR receives them (8.6).
        case('O1 an off-tick price sent', [(BI_ORDERS, '    if round_to_tick(p, tick, Direction::Down) != p {', '    if false {')], BI_TEST),
        case('O2 part shares sent', [(BI_ORDERS, 'q.fract() != Decimal::ZERO || ', '')], BI_TEST),
        case('O3 an order without its intent id', [(BI_ORDERS, '        order_ref: intent.id.to_string(),\n', '')], BI_TEST),
        case('O4 an order without its account', [(BI_ORDERS, '        account: account.to_string(),\n        outside_rth: false,', '        outside_rth: false,')], BI_TEST),
        case('O5 GTC sent as a day order', [(BI_ORDERS, 'Tif::Gtc => TimeInForce::GoodTillCanceled,', 'Tif::Gtc => TimeInForce::Day,')], BI_TEST),
        case('O6 a stop-limit with the wrong type name', [(BI_ORDERS, '("STP LMT", Some(limit), Some(stop))', '("STPLMT", Some(limit), Some(stop))')], BI_TEST),
        case("O7 the bracket's entry left GTC", [(BI_ORDERS, '    legs[0].tif = TimeInForce::Day;\n', '')], BI_TEST),
        case('O8 a stop moved down', [(BI_ORDERS, '    if new_stop < old {', '    if false {')], BI_TEST),
        case('O9 a value that changes on the wire sent', [(BI_ORDERS, 'Ok(back) if back == d => Ok(f),', 'Ok(_) => Ok(f),')], BI_TEST),
        case('O10 an infinite number read from the wire', [(BI_ORDERS, '    if !f.is_finite() {\n        return None;\n    }\n', '')], BI_TEST,
             same="an infinite or NaN f64 prints as inf or NaN, which Decimal doesn't parse either, so from_wire gives None without the check (orders test wire_numbers_come_back_as_the_decimals_they_print_as); the check only says so in the code"),
        # Message codes (8.9).
        case('CD1 1101 read as data kept', [(BI_CODES, '        1101 => ResubscribeAll,\n        1102 => LinkRestored,', '        1101 | 1102 => LinkRestored,')], BI_TEST),
        case('CD2 2110 ignored', [(BI_CODES, '1100 | 2110 => LinkDown,', '1100 => LinkDown,')], BI_TEST),
        case("CD3 ibapi's reconnect ignored", [(BI_CODES, '1300 | IBAPI_TRANSPORT_RECONNECT => Reconnect,', '1300 => Reconnect,')], BI_TEST),
        case('CD4 pacing text matched case by case', [(BI_CODES, 'text.to_ascii_lowercase().contains("pacing violation")', 'text.contains("pacing violation")')], BI_TEST),
        case('CD5 every 399 a rejection', [(BI_CODES, '        399 if is_warning_text(text) => Warning,\n', '')], BI_TEST),
        case('CD6 110 not an order bug', [(BI_CODES, '103 | 105 | 110 | 404 => OrderBug,', '103 | 105 | 404 => OrderBug,')], BI_TEST),
        # The Gateway settings check (8.3).
        case('S1 trusted IPs allowed', [(BI_SETTINGS, '            if !others.is_empty() {', '            if false {')], BI_TEST),
        case("S1b any address taken as this PC's", [(BI_SETTINGS, '            .is_ok_and(|a| a.is_loopback())', '            .is_ok_and(|a| !a.is_unspecified())')], BI_TEST, expect='own_address_in_trusted_ips'),
        case('S2 the port not checked', [(BI_SETTINGS, 'Some(p) if p == want.port => {}', 'Some(_) => {}\n                Some(p) if p == want.port => {}')], BI_TEST),
        case('S3 the master client id not checked', [(BI_SETTINGS, 'Some(id) if id == want.order_client_id => {}', 'Some(_) => {}\n                Some(id) if id == want.order_client_id => {}')], BI_TEST),
        case('S4 an unreported read-only setting passes', [(BI_SETTINGS, '                None => out.push(NotReported("read-only API")),', '                None => {}')], BI_TEST),
        case('S5 unreported precautions pass', [(BI_SETTINGS, '        _ => out.push(NotReported("bypass order precautions")),', '        _ => {}')], BI_TEST),
        # Environments and the connection check (8.1 to 8.3).
        case('C10089 a missing data subscription not stale', [(BI_CODES, '354 | 10089 | 10090 | 10091 | 10167', '354 | 10090 | 10091 | 10167')], BI_TEST),
        case('E1 a paper Gateway takes a live account', [(BI_ENV, 'code.strip_prefix("DU").is_some_and(|rest| {', 'code.strip_prefix("DU").or(code.strip_prefix(\'U\')).is_some_and(|rest| {')], BI_TEST),
        case('E1b a paper account with a letter after DU refused', [(BI_ENV, '.unwrap_or(rest);', '.map(|_| "x").unwrap_or(rest);')], BI_TEST),
        case('E1c any letters after DU accepted', [(BI_ENV, '.strip_prefix(|c: char| c.is_ascii_uppercase())', '.strip_prefix(|c: char| c.is_ascii_alphabetic())')], BI_TEST),
        case("E2 paper on the live Gateway's port", [(BI_ENV, 'const PORT: u16 = 4002;', 'const PORT: u16 = 4001;')], BI_TEST),
        case("E3 live orders on paper's client id", [(BI_ENV, 'const ORDER_CLIENT_ID: i32 = 21;', 'const ORDER_CLIENT_ID: i32 = 11;')], BI_TEST),
        case('E4 an account code with no digits', [(BI_ENV, '!rest.is_empty() && rest', 'rest')], BI_TEST),
        case('CN1 version 219 refused', [(BI_CONNECT, 'if h.server_version < MIN_SERVER_VERSION {', 'if h.server_version <= MIN_SERVER_VERSION {')], BI_TEST),
        case('CN2 a Gateway not logged in to the account accepted', [(BI_CONNECT, '    if !h.accounts.iter().any(|a| a == account) {', '    if false {')], BI_TEST),
        case('CN3 a mixed login accepted', [(BI_CONNECT, '    if h.accounts.iter().any(|a| !E::account_matches(a)) {', '    if false {')], BI_TEST),
        case("CN4 the account's kind not checked", [(BI_CONNECT, '    if !E::account_matches(account) {', '    if false {')], BI_TEST),
        case('CN5 unreported settings pass', [(BI_CONNECT, 'None => vec![Problem::NotReported("settings")],', 'None => vec![],')], BI_TEST),
        # What the adapter allows (8.9).
        case("H1 1102 doesn't bring the link back", [(BI_HEALTH, '            ResubscribeAll | LinkRestored => {\n                self.link_up = true;', '            ResubscribeAll | LinkRestored => {\n                self.link_up = self.link_up;')], BI_TEST),
        case('H2 order bugs allow entries', [(BI_HEALTH, '        } else if !self.order_bugs.is_empty() {', '        } else if false {')], BI_TEST),
        case('H3 settings differences allow entries', [(BI_HEALTH, '        } else if !self.settings.is_empty() {', '        } else if false {')], BI_TEST),
        case('H4 a refused connection allows exits', [(BI_HEALTH, '        if let Some(r) = &self.refused {\n            Some(format!("the connection check failed: {r}"))\n        } else if !self.link_up {', '        if !self.link_up {')], BI_TEST),
        case("H5 a reconnect doesn't re-check", [(BI_HEALTH, '                Then::Recheck\n', '                Then::Reconcile\n')], BI_TEST),
        case('H6 a failed connect keeps the link up', [(BI_HEALTH, '            ConnectRetry => {\n                self.link_up = false;', '            ConnectRetry => {\n                self.link_up = true;')], BI_TEST),
        # The adapter (8.6 to 8.9).
        case('AD1 the saved order id ignored', [(BI_ADAPTER, 'next_id: hello.next_order_id.max(first),', 'next_id: hello.next_order_id.max(first * 0),')], BI_TEST),
        case('AD2 an intent sent twice', [(BI_ADAPTER, '            if book.at_ibkr.contains(&intent.id) {', '            if false {')], BI_TEST),
        case("AD3 the order sent when its id wasn't saved", [(BI_ADAPTER, '        (self.save_order_id)(intent.id, id).map_err(|e| {\n            AdapterError::Unavailable(format!(\n                "the order id wasn\'t saved, so the order wasn\'t sent: {e}"\n            ))\n        })?;', '        let _ = (self.save_order_id)(intent.id, id);')], BI_TEST),
        case('AD4 entries sent while suspended', [(BI_ADAPTER, '                if let Some(why) = h.why_no_entries() {', '                if let Some(why) = h.why_no_exits() {')], BI_TEST),
        case('AD5 exits sent with the link down', [(BI_ADAPTER, '            } else if let Some(why) = h.why_no_exits() {\n                return Err(AdapterError::Unavailable(why));', '            } else if let Some(why) = None::<String> {\n                return Err(AdapterError::Unavailable(why));')], BI_TEST),
        case('AD6 a fill reported twice', [(BI_ADAPTER, '        if !book.reported.insert(fill.exec_id.clone()) {\n            return Vec::new();\n        }\n        let base = exec_base(&fill.exec_id).to_string();\n        if book.bases.contains_key(&base) {', '        book.reported.insert(fill.exec_id.clone());\n        let base = exec_base(&fill.exec_id).to_string();\n        if false {')], BI_TEST),
        case("AD7 another account's orders taken as ours", [(BI_ADAPTER, '        if o.order.account != self.account {\n            return None;\n        }\n', '')], BI_TEST),
        case("AD8 another account's fills taken as ours", [(BI_ADAPTER, '        if e.execution.account_number != self.account {\n            return None;\n        }\n', '')], BI_TEST),
        case('AD9 a completed order wins over an open one', [(BI_ADAPTER, '[(List::Completed, completed), (List::Open, open)]', '[(List::Open, open), (List::Completed, completed)]')], BI_TEST),
        case('AD10 an inactive order reported as working', [(BI_ADAPTER, 'Status::Cancelled | Status::Inactive => BrokerStatus::Cancelled,', 'Status::Cancelled => BrokerStatus::Cancelled,\n        Status::Inactive => BrokerStatus::Working,')], BI_TEST),
        case("AD11 ibapi's -1 taken as an order id", [(BI_ADAPTER, '        .find(|&id| id > 0)', '        .find(|&id| id != 0)')], BI_TEST),
        case('AD12 an order known by its ref alone forgotten', [(BI_ADAPTER, '        self.at_ibkr.insert(intent);\n        if let Some(order_id) = order_id {', '        if let Some(order_id) = order_id {\n            self.at_ibkr.insert(intent);')], BI_TEST),
        case("AD13 a reconnect doesn't read the settings again", [(BI_ADAPTER, '            h.settings = problems;\n', '            let _ = problems;\n')], BI_TEST),
        case('AD14 a reconnect lowers the next order id', [(BI_ADAPTER, 'book.next_id = book.next_id.max(hello.next_order_id);', 'book.next_id = hello.next_order_id;')], BI_TEST),
        case("AD15 the day's fills reported again after a restart", [(BI_ADAPTER, '                book.reported.insert(id.clone());\n                book.bases\n                    .entry(exec_base(id).to_string())\n                    .or_insert_with(|| id.clone());', '                let _ = (id, &mut book);')], BI_TEST),
        case("AD16 another account's positions counted", [(BI_ADAPTER, 'for p in positions.iter().filter(|p| p.account == self.account) {', 'for p in positions.iter() {')], BI_TEST),
        case('AD17 a parent id of 0 kept', [(BI_ADAPTER, 'parent_id: (o.order.parent_id != 0).then_some(o.order.parent_id),', 'parent_id: Some(o.order.parent_id),')], BI_TEST),
        case("AD18 a refused reconnect doesn't stop orders", [(BI_ADAPTER, '            h.refused = refusal;\n', '            let _ = refusal;\n')], BI_TEST),
        # Paper orders (B61): the bracket, the account check, changes, commissions, catching up, order codes.
        case('PO1 no account check before a single order', [(BI_ADAPTER, 'Result<SubmitAck, AdapterError> {\n        self.check_account().await?;', 'Result<SubmitAck, AdapterError> {')], BI_ORDERS_TEST),
        case('PO2 no account check before a cancel', [(BI_ADAPTER, 'async fn cancel(&self, intent: IntentId) -> Result<(), AdapterError> {\n        self.check_account().await?;', 'async fn cancel(&self, intent: IntentId) -> Result<(), AdapterError> {')], BI_ORDERS_TEST),
        case('PO3 no account check before a change', [(BI_ADAPTER, '    ) -> Result<(), AdapterError> {\n        self.check_account().await?;\n        if let Some(why) = self.health.borrow().why_no_exits() {', '    ) -> Result<(), AdapterError> {\n        if let Some(why) = self.health.borrow().why_no_exits() {')], BI_ORDERS_TEST),
        case("PO4 no account check before a bracket's later legs", [(BI_ADAPTER, '            if k > 0\n', '            if k > 3\n')], BI_ORDERS_TEST),
        case('PO5 no account check before a bracket', [(BI_ADAPTER, 'Result<[SubmitAck; 3], AdapterError> {\n        self.check_account().await?;', 'Result<[SubmitAck; 3], AdapterError> {')], BI_ORDERS_TEST),
        case("PO6 a failed account check doesn't stop the rest", [(BI_ADAPTER, 'self.health.send_modify(|h| h.refused = Some(r));', 'let _ = r;')], BI_ORDERS_TEST),
        case("PO7 a passing account check doesn't let orders go again", [(BI_ADAPTER, 'self.health.send_if_modified(|h| h.refused.take().is_some());', 'self.health.send_if_modified(|_| false);')], BI_ORDERS_TEST),
        case('PO8 a bracket goes while entries are suspended', [(BI_ADAPTER, 'self.health.borrow().why_no_entries()', 'self.health.borrow().why_no_exits()')], BI_ORDERS_TEST),
        case("PO9 only a bracket's entry checked for an earlier send", [(BI_ADAPTER, 'intents.iter().find(|i| book.at_ibkr.contains(i))', 'intents.iter().take(1).find(|i| book.at_ibkr.contains(i))')], BI_ORDERS_TEST),
        case('PO10 a bracket uses up one order id', [(BI_ADAPTER, 'book.next_id = book.next_id.saturating_add(3);', 'book.next_id = book.next_id.saturating_add(1);')], BI_ORDERS_TEST),
        case("PO11 a bracket goes though an id wasn't saved", [(BI_ADAPTER, '            (self.save_order_id)(*intent, leg.order_id).map_err(|e| {\n                AdapterError::Unavailable(format!(\n                    "an order id wasn\'t saved, so no leg of the bracket was sent: {e}"\n                ))\n            })?;', '            let _ = (self.save_order_id)(*intent, leg.order_id);')], BI_ORDERS_TEST),
        case('PO12 a bracket cut short is not cancelled', [(BI_ADAPTER, 'for sent in &legs[..=k] {', 'for sent in &legs[..0] {')], BI_ORDERS_TEST),
        case('PO13 the failed leg itself is not cancelled', [(BI_ADAPTER, 'for sent in &legs[..=k] {', 'for sent in &legs[..k] {')], BI_ORDERS_TEST),
        case('PO14 a bracket cut short can still be changed', [(BI_ADAPTER, '            book.standing.remove(&leg.order_id);', '            let _ = book.standing.get(&leg.order_id);')], BI_ORDERS_TEST),
        case('PO15 an order whose send failed can still be changed', [(BI_ADAPTER, '        self.book.lock().unwrap().learn(intent.id, Some(id));\n        self.gw', '        {\n            let mut b = self.book.lock().unwrap();\n            b.learn(intent.id, Some(id));\n            b.standing.insert(id, (contract.clone(), order.clone()));\n        }\n        self.gw')], BI_ORDERS_TEST),
        case('PO16 a finished order is changed', [(BI_ADAPTER, 'Some(BrokerStatus::Filled | BrokerStatus::Cancelled)', 'Some(BrokerStatus::Unknown)')], BI_ORDERS_TEST),
        case("PO17 a change isn't remembered", [(BI_ADAPTER, '            .standing\n            .insert(id, (contract, order));\n        Ok(())', '            .standing\n            .len();\n        let _ = (contract, order);\n        Ok(())')], BI_ORDERS_TEST),
        case('PO18 a change that may not have left asks for nothing', [(BI_ADAPTER, '            // It may have left all the same: the next reconciliation says where the order stands.\n            self.health.send_modify(|h| h.reconcile_requests += 1);', '            // It may have left all the same: the next reconciliation says where the order stands.')], BI_ORDERS_TEST),
        case('PO19 any commission passed on', [(BI_ADAPTER, 'if book.bases.get(exec_base(id)) == Some(id) {', 'if true {')], BI_ORDERS_TEST),
        case('PO20 a commission passed on twice', [(BI_ADAPTER, 'if book.commissioned.contains(id) {', 'if false {')], BI_ORDERS_TEST),
        case('PO21 a commission before its fill dropped', [(BI_ADAPTER, 'if hold && !book.reported.contains(id) {', 'if false {')], BI_ORDERS_TEST),
        case('PO22 an early commission passed on again later', [(BI_ADAPTER, '        if early.is_some() {\n            book.commissioned.insert(fill.exec_id.clone());\n        }\n', '')], BI_ORDERS_TEST),
        case('PO23 a correction reported as a fill', [(BI_ADAPTER, 'if book.bases.contains_key(&base) {', 'if false {')], BI_ORDERS_TEST),
        case('PO24 a correction asks for no reconciliation', [(BI_ADAPTER, '            drop(book);\n            self.health.send_modify(|h| h.reconcile_requests += 1);', '            drop(book);')], BI_ORDERS_TEST),
        case('PO25 an unreadable commission dropped silently', [(BI_ADAPTER, 'let Some(amount) = from_wire(c.commission) else {\n            self.health.send_modify(|h| h.reconcile_requests += 1);', 'let Some(amount) = from_wire(c.commission) else {')], BI_ORDERS_TEST),
        case('PO26 catching up skips the fills', [(BI_ADAPTER, '        for e in &executions {\n            out.extend(self.take_fill(e));\n        }', '        let _ = &executions;')], BI_ORDERS_TEST),
        case('PO27 catching up skips the commissions', [(BI_ADAPTER, '        for c in &commissions {\n            out.extend(self.take_commission(c, false));\n        }', '        let _ = &commissions;')], BI_ORDERS_TEST),
        case('PO28 catching up reports no status', [(BI_ADAPTER, 'if before != Some(status) && !first_seen_working {', 'if false {')], BI_ORDERS_TEST),
        case('PO29 catching up reports every status again', [(BI_ADAPTER, 'if before != Some(status) && !first_seen_working {', 'if !first_seen_working {')], BI_ORDERS_TEST),
        case('PO30 an order first seen working reported', [(BI_ADAPTER, 'let first_seen_working = before.is_none() && status == BrokerStatus::Working;', 'let first_seen_working = false;')], BI_ORDERS_TEST),
        case('PO31 no catching up after the link is back', [(BI_ADAPTER, '(Then::Reconcile | Then::ReconcileOrder, _, _) => {\n                            self.catch_up().await.map(|(e, _)| e).unwrap_or_default()', '(Then::Reconcile | Then::ReconcileOrder, _, _) => {\n                            Vec::new()')], BI_ORDERS_TEST),
        case('PO32 no catching up after a reconnect', [(BI_ADAPTER, 'let events = self.catch_up().await.map(|(e, _)| e).unwrap_or_default();', 'let events = Vec::new();\n        let _ = self.learn().await;')], BI_ORDERS_TEST),
        case('PO33 a rejected order not looked up', [(BI_ADAPTER, '                            self.order_code(id, code, &text).await', '                            {\n                                let _ = id;\n                                Vec::new()\n                            }')], BI_ORDERS_TEST),
        case('PO34 an order bug code not looked up', [(BI_ADAPTER, 'Response::OrderRejected | Response::OrderBug, Some(id)', 'Response::OrderRejected, Some(id)')], BI_ORDERS_TEST),
        case('PO35 a refused change reported as a cancel', [(BI_ADAPTER, 'if !listed.contains(&intent) {', 'if true {')], BI_ORDERS_TEST),
        case('PO36 a rejection not recorded', [(BI_ADAPTER, '            h.reject(Rejection {\n                intent,\n                order_id,\n                code,\n                text: text.to_string(),\n            });\n', '')], BI_ORDERS_TEST),
        case('PO37 a rejected order reported cancelled each time', [(BI_ADAPTER, 'if self.book.lock().unwrap().last_status.insert(intent, status) != Some(status) {', 'if self.book.lock().unwrap().last_status.insert(intent, status) != None {')], BI_ORDERS_TEST),
        case('PO38 ids saved before a restart forgotten', [(BI_ADAPTER, 'at_ibkr: opts.sent_before.iter().copied().collect(),', 'at_ibkr: HashSet::new(),')], BI_ORDERS_TEST),
        case("PO39 a status on the stream isn't remembered", [(BI_ADAPTER, '                            book.last_status.insert(intent, status);\n', '')], BI_ORDERS_TEST),
        case("PO40 an order IBKR reports isn't kept as it stands", [(BI_ADAPTER, '                        if let Some(id) = id {\n                            book.standing', '                        if let Some(id) = id.filter(|_| false) {\n                            book.standing')], BI_ORDERS_TEST),
        case("PO41 an open order from before a restart can't be changed", [(BI_ADAPTER, 'if let (List::Open, Some(id)) = (list, id) {', 'if let (List::Completed, Some(id)) = (list, id) {')], BI_ORDERS_TEST),
        case("PO42 the day's executions include corrections", [(BI_ADAPTER, '            if first {\n                out.push', '            if first || true {\n                out.push')], BI_ORDERS_TEST),
        case("PO43 the day's commissions include other people's", [(BI_ADAPTER, 'if !ours.contains(&c.execution_id) || !seen.insert(c.execution_id.clone()) {', 'if !seen.insert(c.execution_id.clone()) {')], BI_ORDERS_TEST),
        case("PO44 the day's commissions repeat", [(BI_ADAPTER, 'if !ours.contains(&c.execution_id) || !seen.insert(c.execution_id.clone()) {', 'if !ours.contains(&c.execution_id) || {\n                seen.insert(c.execution_id.clone());\n                false\n            } {')], BI_ORDERS_TEST),
        case("PO45 the day's commissions come again on the stream", [(BI_ADAPTER, '                .commissioned\n                .insert(c.execution_id.clone());', '                .commissioned\n                .len();')], BI_ORDERS_TEST),
        case('PO46 a correction after a restart reported as a fill', [(BI_ADAPTER, '                book.bases\n                    .entry(exec_base(id).to_string())\n                    .or_insert_with(|| id.clone());', '                let _ = exec_base(id);')], BI_ORDERS_TEST),
        case('PO47 statuses from before a restart reported as news', [(BI_ADAPTER, '            self.book.lock().unwrap().last_status.insert(intent, status);\n        }\n        let mut book', '            let _ = (intent, status);\n        }\n        let mut book')], BI_ORDERS_TEST),
        case('PO48 every rejection kept for ever', [(BI_HEALTH, 'if self.rejections.len() >= REJECTIONS_KEPT {', 'if false {')], BI_ORDERS_TEST),
        case('PO49 a buy re-priced as a take-profit', [(BI_ORDERS, 'current.order_type != "LMT" || current.action != Action::Sell', 'current.order_type != "LMT"')], BI_ORDERS_TEST),
        case('PO50 a stop re-priced as a take-profit', [(BI_ORDERS, 'current.order_type != "LMT" || current.action != Action::Sell', 'current.action != Action::Sell')], BI_ORDERS_TEST),
        case("PO51 a re-priced take-profit doesn't transmit", [(BI_ORDERS, '    o.limit_price = Some(wire);\n    o.transmit = true;', '    o.limit_price = Some(wire);')], BI_ORDERS_TEST),
        case('PO52 a stop sent again with a limit price', [(BI_ORDERS, '.filter(|_| ty != "STP" && ty != "MKT"),', '.filter(|_| ty != "MKT"),')], BI_ORDERS_TEST),
        case("PO53 an order sent again with IBKR's own fields", [(BI_ORDERS, '        parent_id: listed.parent_id,\n        outside_rth: false,\n        transmit: true,\n        ..Order::default()', '        parent_id: listed.parent_id,\n        outside_rth: false,\n        transmit: true,\n        ..listed.clone()')], BI_ORDERS_TEST),
        case("PO54 no commissions from the day's executions", [(BI_LIVE_GATEWAY, 'Executions::CommissionReport(c) => Some(c),', 'Executions::CommissionReport(c) => Some(c).filter(|_| false),')], BI_ORDERS_TEST),
        # The ibapi calls, against the stand-in Gateway.
        case('LG1 API orders only in the completed list', [(BI_LIVE_GATEWAY, 'completed_orders(false)', 'completed_orders(true)')], BI_TEST),
        case('LG2 positions without their end marker used', [(BI_LIVE_GATEWAY, '        if !matches!(items.last(), Some(PositionUpdate::PositionEnd)) {', '        if false {')], BI_TEST),
        case('LG3 open orders of this client only', [(BI_LIVE_GATEWAY, 'self.client.all_open_orders()', 'self.client.open_orders()')], BI_TEST),
        case('LG4 notices lose their codes', [(BI_LIVE_GATEWAY, '                let u = Update::Code {\n                    code: n.code,', '                let u = Update::Code {\n                    code: 0,')], BI_TEST),
        # The market data feed and the Paper checks (B51).
        case('F1 the trade volume tick not asked for', [(BI_FEED, '                    Kind::Stock => b.generic_ticks(&[RT_TRADE_VOLUME]),', '                    Kind::Stock => b,')], BI_TEST, expect='one_stream_per_instrument'),
        case('F2 the pair asked for as a stock', [(BI_FEED, '        Kind::Fx => Contract::forex("USD", "CAD").build(),', '        Kind::Fx => Contract::stock("USD.CAD").build(),')], BI_TEST),
        case('F3 1101 read as data kept', [(BI_FEED, '        Response::ResubscribeAll => Some(Link::Resubscribe),', '        Response::ResubscribeAll => None,')], BI_TEST, expect='gateway_codes_reach_every_instrument'),
        case('F4 a lost link not seen', [(BI_FEED, '        Response::LinkDown => Some(Link::Lost(GapReason::LinkLost)),', '        Response::LinkDown => None,')], BI_TEST),
        case('F5 history outside the range kept', [(BI_FEED, '            if start < from || start >= to {', '            if start < from {')], BI_TEST, same="ibapi 5.8.0 already gives only the bars inside the range it asked for (the stand-in's bars outside it never arrive); the filter guards against an upgrade that doesn't"),
        case('F6 history requests not spaced', [(BI_FEED, '                    tokio::time::sleep(Duration::from_millis(ms)).await;', '                    let _ = ms;\n                    break;')], BI_TEST, expect='paces_itself'),
        case('F7 a lost link keeps the old quote', [(BI_STREAM, '        self.bid = None;\n        self.ask = None;\n        vec![MarketEvent::Stale {', '        vec![MarketEvent::Stale {')], BI_TEST),
        case('F8 a zero price taken as a price', [(BI_STREAM, '    decimal(x).filter(|d| *d > Decimal::ZERO)', '    decimal(x).filter(|d| *d >= Decimal::ZERO)')], BI_TEST),
        case('F9 no live data not marked delayed', [(BI_STREAM, '        self.label = PriceLabel::Delayed;\n        self.on_lost(GapReason::NoLiveData, now_ms)', '        self.on_lost(GapReason::NoLiveData, now_ms)')], BI_TEST, expect='delayed_prices_are_labelled_and_reported_stale'),
        case('P1 the volume check at 10%', [(BI_PAPER, '                    (o.volume - t.volume).abs() <= t.volume * VOLUME_TOLERANCE', '                    (o.volume - t.volume).abs() <= t.volume * VOLUME_TOLERANCE * Decimal::TEN')], BI_TEST, expect='within_one_percent'),
        case('P2 the price check at a dime', [(BI_PAPER, '            let near = |a: Decimal, b: Decimal| (a - b).abs() <= PRICE_TOLERANCE;', '            let near = |a: Decimal, b: Decimal| (a - b).abs() <= PRICE_TOLERANCE * Decimal::TEN;')], BI_TEST, expect='within_one_percent'),
        case('P3 98% passes', [(BI_PAPER, 'pub const PASS_PERCENT: u64 = 99;', 'pub const PASS_PERCENT: u64 = 98;')], BI_TEST, expect='ninety_eight_do_not'),
        case('P4 a repeated stock allowed', [(BI_PAPER, '        if out.contains(&sym) {', '        if out.contains(&sym) && false {')], BI_TEST, expect='45_stocks'),
        case('P5 any number of stocks', [(BI_PAPER, '    if out.len() != STOCKS {', '    if out.len() > STOCKS + 100 {')], BI_TEST, expect='45_stocks'),
        case('P6 history asked for the last minute only', [(BI_PAPER, '        let theirs = history.minute_bars(s, first.start, last.end()).await?;', '        let theirs = history.minute_bars(s, last.start, last.end()).await?;')], BI_TEST, expect='compares_our_minutes_with_ibkr_history'),
        case("P7 IBKR's 5-second bars outside regular hours", [(BI_PAPER, '        .trading_hours(TradingHours::Regular)', '        .trading_hours(TradingHours::Extended)')], BI_TEST, expect='read_in_regular_hours'),
        case('P8 the counts read after the lines are given back', [(BI_PAPER, '    rec.stats = stats().into_iter().collect();\n', ''), (BI_PAPER, '    for s in &rec.subscribed {\n        feed.unsubscribe(s).await;\n    }\n    rec', '    for s in &rec.subscribed {\n        feed.unsubscribe(s).await;\n    }\n    rec.stats = stats().into_iter().collect();\n    rec')], BI_TEST, expect='takes_48_lines'),
        # IBKR's scanner and daily bars (B52).
        case("SN1 a scan row in another currency kept", [(BI_SCAN, '        if c.security_type != SecurityType::Stock || c.currency != "USD" {', '        if c.security_type != SecurityType::Stock {')], BI_TEST),
        case("SN2 today's unfinished bar kept", [(BI_SCAN, "        if date >= today {\n            continue;", "        if date > today {\n            continue;")], BI_TEST),
    ],
    "audit": [
        # What each row hashes (Doc 10, 10.4), against the unit tests and against SQL Server itself.
        case('AU1 a missing entity id written as nothing', [(AUD, '        e.entity_id.map(guid_text).unwrap_or_else(no_entity_id),', '        e.entity_id.map(guid_text).unwrap_or_else(|| no_entity_id().trim().to_string()),')], OPS_TEST),
        case('AU2 a missing entity id written as nothing, SQL Server test only', [(AUD, '        e.entity_id.map(guid_text).unwrap_or_else(no_entity_id),', '        e.entity_id.map(guid_text).unwrap_or_else(|| no_entity_id().trim().to_string()),')], AUD_SQL),
        case('AU3 whole seconds written with .000', [(AUD, '    if ms == 0 {\n        whole', '    if false {\n        whole')], AUD_SQL),
        case('AU4 ids in lower case', [(AUD, '    let h = format!("{id:032X}");', '    let h = format!("{id:032x}");')], AUD_SQL),
        case('AU5 the previous hash in lower case', [(AUD, '    bytes.iter().map(|b| format!("{b:02X}")).collect()', '    bytes.iter().map(|b| format!("{b:02x}")).collect()')], AUD_SQL),
        case('AU6 the hash of UTF-8, not UTF-16', [(AUD, '    for unit in canonical.encode_utf16() {\n        h.update(unit.to_le_bytes());\n    }', '    h.update(canonical.as_bytes());')], AUD_SQL),
        case('AU7 UTF-16 big-endian', [(AUD, '        h.update(unit.to_le_bytes());', '        h.update(unit.to_be_bytes());')], OPS_TEST),
        case('AU8 the actor and action swapped', [(AUD, '        e.actor.db_name().to_string(),\n        e.action.clone(),', '        e.action.clone(),\n        e.actor.db_name().to_string(),')], AUD_SQL),
        case('AU9 times cut to the millisecond, not rounded', [(AUD, '    let ms = (nanos + 500_000) / 1_000_000;', '    let ms = nanos / 1_000_000;')], OPS_TEST),
        case("AU10 verify doesn't check the link to the row before", [(AUD, '        if first_bad.is_none() && (r.prev_hash != expected_prev || r.row_hash != r.expected_hash())', '        if first_bad.is_none() && (r.row_hash != r.expected_hash())')], OPS_TEST),
        case("AU11 verify doesn't check a row's own hash", [(AUD, '        if first_bad.is_none() && (r.prev_hash != expected_prev || r.row_hash != r.expected_hash())', '        if first_bad.is_none() && (r.prev_hash != expected_prev)')], OPS_TEST),
        case("AU12 verify doesn't check a row's own hash, SQL Server test only", [(AUD, '        if first_bad.is_none() && (r.prev_hash != expected_prev || r.row_hash != r.expected_hash())', '        if first_bad.is_none() && (r.prev_hash != expected_prev)')], AUD_SQL),
        case('AU13 a | allowed in the action', [(AUD, "        if self.action.contains('|') {", '        if false {')], OPS_TEST),
        case('AU14 an id used twice', [(AUD, '        if self.ids.contains(&id) {', '        if false {')], OPS_TEST),
        case('AU15 the details not JSON', [(AUD, '            && serde_json::from_str::<serde_json::Value>(j).is_err()', '            && j.is_empty()')], OPS_TEST),
    ],
    "fx": [
        # Alpha Vantage's earnings calendar (B52): the key never in an error, and a refusal is a failed fetch.
        case("FX1 the key left in an answer's text", [(FXAV, '        text.replace(self.key.expose(), "***")', '        text.to_string()')], FX_TEST),
        case("FX2 an HTTP error read as a calendar", [(FXAV, "        if !status.is_success() {", "        if false {")], FX_TEST),
        case("FX3 a network error keeps the URL and its key", [(FXAV, "    let e = e.without_url();", "    let e = e;")], FX_TEST),
        case("FX4 a blank key makes a client", [(FXAV, "        if key.expose().trim().is_empty() {", "        if key.expose().is_empty() {")], FX_TEST),
        case("FX5 the key sent unencoded", [(FXAV, "            encode(self.key.expose())\n", "            self.key.expose()\n")], FX_TEST),
    ],
    "cash-plan": [
        case("CP1 the bare prefix taken for a conversion", [(CP_FX, " && order_ref.len() > REF_PREFIX.len()", "")], CP_BI_TEST),
        case("CP2 the limit rounded down", [(CP_FX, "Direction::Up).normalize()", "Direction::Down).normalize()")], CP_BI_TEST),
        case("CP3 the estimate has no floor", [(CP_FX, "(usd * COMMISSION_RATE).max(COMMISSION_MIN_USD)", "usd * COMMISSION_RATE")], CP_BI_TEST),
        case("CP4 a cancelled order never ends", [(CP_FX, "BrokerStatus::Filled | BrokerStatus::Cancelled", "BrokerStatus::Filled")], CP_BI_TEST),
        case("CP5 a conversion sent twice", [(BI_ADAPTER, "            if book.fx.contains_key(reference) {", "            if false {")], CP_BI_TEST),
        case("CP6 a conversion sent while entries are suspended", [(BI_ADAPTER, "        self.check_account().await?;\n        if let Some(why) = self.health.borrow().why_no_entries() {\n            return Err(AdapterError::Unavailable(format!(\n                \"entries suspended: {why}\"\n            )));\n        }\n        let (id, contract, order) = {\n            let mut book = self.book.lock().unwrap();\n            if book.fx", "        self.check_account().await?;\n        let (id, contract, order) = {\n            let mut book = self.book.lock().unwrap();\n            if book.fx")], CP_BI_TEST),
        case("CP7 the currency counted as a stock position", [(BI_ADAPTER, ".filter(|p| p.account == self.account && !is_currency(&p.contract))", ".filter(|p| p.account == self.account)")], CP_BI_TEST),
        case("CP8 a commission report not given to its fill", [(BI_ADAPTER, ".find(|f| f.exec_id == c.execution_id)", ".find(|f| f.exec_id == c.execution_id && f.usd.is_zero())")], CP_BI_TEST),
        case("CP9 a commission that came before its fill lost", [(BI_ADAPTER, "        let early = book.early.remove(&x.execution_id).map(|c| FxCommission {", "        let early = book.early.remove(&x.execution_id).filter(|_| false).map(|c| FxCommission {")], CP_BI_TEST),
        case("CP10 IBKR's rejection not kept", [(BI_ADAPTER, '            o.rejected = Some(format!("{code}: {text}"));', "            let _ = (o, code, text);")], CP_BI_TEST),
        case("CE1 a gap under USD 1,000 bought", [(CP_PLAN, "    if gap < MIN_GAP_USD {\n        return Size::Enough;", "    if gap <= Decimal::ZERO {\n        return Size::Enough;")], CP_ENGINE_TEST),
        case("CE2 a small gap not raised to IDEALPRO's 25,000", [(CP_PLAN, "            IDEALPRO_MIN_USD\n        } else {\n            gap", "            gap\n        } else {\n            gap")], CP_ENGINE_TEST),
        case("CE3 the CAD margin left out", [(CP_PLAN, "((cad - CAD_MARGIN_FLAT) / (limit * CAD_MARGIN_RATE))", "(cad / limit)")], CP_ENGINE_TEST),
        case("CE4 raised above the amount in Settings", [(CP_PLAN, "if gap < IDEALPRO_MIN_USD && amount >= IDEALPRO_MIN_USD && affordable", "if gap < IDEALPRO_MIN_USD && affordable")], CP_ENGINE_TEST),
        case("CE5 the window opens at 8:00", [(CP_PLAN, "        from: open - TimeDelta::minutes(60),", "        from: open - TimeDelta::minutes(90),")], CP_ENGINE_TEST),
        case("CE6 no cancel at 9:00", [(CP_ENGINE, "        if self.now >= w.end || self.now - since >= cashplan::CANCEL_AFTER {", "        if self.now - since >= cashplan::CANCEL_AFTER {")], CP_ENGINE_TEST),
        case("CE7 never re-priced", [(CP_ENGINE, "        if !self.morning.repriced && self.now - since >= cashplan::REPRICE_AFTER {", "        if false && !self.morning.repriced && self.now - since >= cashplan::REPRICE_AFTER {")], CP_ENGINE_TEST),
        case("CE8 a day's conversion booked again after a restart", [(CP_ENGINE, "    async fn fx_settle(&mut self, date: NaiveDate, reference: &str, mut o: FxOrder) {\n        if self.converted_on(date) {", "    async fn fx_settle(&mut self, date: NaiveDate, reference: &str, mut o: FxOrder) {\n        if false && self.converted_on(date) {")], CP_ENGINE_TEST),
        case("CE9 booked before the commission came", [(CP_ENGINE, "        if !o.commissions_in() && self.now - ended_at < cashplan::COMMISSION_WAIT {", "        if false && self.now - ended_at < cashplan::COMMISSION_WAIT {")], CP_ENGINE_TEST),
        case("CE10 commissions in two currencies added up", [(CP_PLAN, "        if currency.is_some_and(|c| c != this) || c.amount < Decimal::ZERO {", "        if c.amount < Decimal::ZERO {")], CP_ENGINE_TEST),
        case("CE11 an order sent while the account is halted", [(CP_ENGINE, "        let blocked = if self.halted() {", "        let blocked = if false {")], CP_ENGINE_TEST),
        case("CE12 an order sent after 8:55", [(CP_ENGINE, "        let late = self.now > w.last_start;", "        let late = self.now > w.end;")], CP_ENGINE_TEST),
        case("CE13 a stale quote used for the limit", [(CP_ENGINE, "                .is_some_and(|t| self.now - t <= cashplan::MAX_QUOTE_AGE))", "                .is_some_and(|t| self.now - t <= cashplan::MAX_QUOTE_AGE * 60))")], CP_ENGINE_TEST),
        case("CE14 USD held taken from IBKR alone", [(CP_ENGINE, "        let held = self.desk.ledger().cash(domain::Currency::Usd).min(cash.usd);", "        let held = cash.usd;")], CP_ENGINE_TEST),
        case("CE15 the cancel alert sent twice", [(CP_ENGINE, "        if self.morning.cancel_asked || o.cancel_asked {", "        if o.cancel_asked {")], CP_ENGINE_TEST, same="the adapter marks the order whenever a cancel goes and keeps the mark through every read of IBKR's lists, so the engine's own mark only repeats it"),
        case("CL1 a CAD commission left out of the CAD spent", [(CP_LEDGER, "            cad + fee_cad,\n", "            cad,\n")], CP_LEDGER_TEST),
        case("CL2 the conversion's rate inverted", [(CP_LEDGER, "        let rate = (usd / cad).round_dp(8);", "        let rate = (cad / usd).round_dp(8);")], CP_LEDGER_TEST),
        case("CL3 a negative commission accepted", [(CP_LEDGER, "        if usd <= Decimal::ZERO || cad <= Decimal::ZERO || fee < Decimal::ZERO {\n            return Err(LedgerError::Rule(\n                \"a conversion buys", "        if usd <= Decimal::ZERO || cad <= Decimal::ZERO {\n            return Err(LedgerError::Rule(\n                \"a conversion buys")], CP_LEDGER_TEST),
        case("CS1 cents accepted", [(CP_STORE, "    } else if usd.fract() != Decimal::ZERO {", "    } else if false {")], CP_STORE_TEST),
        case("CS2 an amount that isn't a number read as off", [(CP_STORE, """            .map_err(|_| format!("the cash plan's amount {s:?} is not a number"))?,""", "            .unwrap_or_default(),")], CP_STORE_TEST),
        case("CS3 more than ten million accepted", [(CP_STORE, "    } else if usd > Decimal::from(MAX_USD) {", "    } else if false {")], CP_STORE_TEST),
        case("CA1 Virtual given Paper's cash plan", [(CP_API, "        Env::Virtual => Err(", "        Env::Virtual if false => Err("), (CP_API, '        Env::Paper => Ok((Env::Paper, "PAPER")),', '        Env::Paper | Env::Virtual => Ok((Env::Paper, "PAPER")),')], CP_API_TEST),
        case("CA2 an amount Settings refuses saved", [(CP_API, "    if let Some(p) = problem(req.usd_amount) {", "    if let Some(p) = problem(req.usd_amount).filter(|_| false) {")], CP_API_TEST),
        case("CA3 an unchanged amount saved and audited again", [(CP_API, "    if was != new {", "    if true {")], CP_API_TEST),
        case("CA4 Live's amount saved as Paper's", [(CP_API, '        Env::Live => Ok((Env::Live, "LIVE")),', '        Env::Live => Ok((Env::Live, "PAPER")),')], CP_API_TEST),
        case("CU1 cents accepted on the page", [(CP_UI, "  if (!/^\\d+$/.test(t))", "  if (!/^\\d+(\\.\\d+)?$/.test(t))")], CP_UI_TEST),
        case("CU2 more than ten million accepted on the page", [(CP_UI, "  if (Number(t) > MAX_USD)", "  if (Number(t) > MAX_USD * 10)")], CP_UI_TEST),
    ],
    "stop-confirm": [
        case("SC1 the clock never starts at the fill", [(SC_DESK, "                if V::BROKER\n                    && let Some(leg) = st.stop\n                {", "                if false\n                    && let Some(leg) = st.stop\n                {")], SC_TEST),
        case("SC2 a new stop never watched", [(SC_DESK, "                if V::BROKER && self.ledger.position(s).is_some() {", "                if false && self.ledger.position(s).is_some() {")], SC_TEST),
        case("SC3 a working report never confirms", [(SC_DESK, "            BrokerStatus::Working => self.stop_watch.status(&key, reconcile::Status::Working),", "            BrokerStatus::Working => {}")], SC_TEST),
        case("SC4 the desk's own cancels still waited for", [(SC_DESK, "            BrokerStatus::Cancelled if self.cancels.contains(&intent) => {", "            BrokerStatus::Cancelled if false => {")], SC_TEST),
        case("SC5 the desk's cancels never remembered", [(SC_DESK, "        self.cancels.insert(id);", "        let _ = &self.cancels;")], SC_TEST),
        case("SC6 IBKR's own cancel taken as the desk's", [(SC_DESK, "            BrokerStatus::Cancelled if self.cancels.contains(&intent) => {", "            BrokerStatus::Cancelled if true => {")], SC_TEST),
        case("SC7 the stops never looked at", [(SC_ENGINE, "            self.desk.watch_stops(&cx).await;", "            let _ = &cx;")], SC_TEST),
        case("SC8 an unreadable answer taken as readable", [(SC_DESK, "            snapshot_ok: snapshot.is_some(),", "            snapshot_ok: true,")], SC_TEST),
        case("SC9 a late report checked again and again", [(SC_DESK, "                self.stop_watch.status(&key, reconcile::Status::Working);\n                StopCheck::AlreadyProtected", "                self.stop_watch.entry_filled(&key, s.as_str(), 0);\n                StopCheck::AlreadyProtected")], SC_TEST),
        case("SC10 the take-profit counted as a second sell", [(SC_DESK, "                            .filter(|b| Some(&b.order_ref) != target.as_ref() && b.order_ref != key)", "                            .filter(|b| b.order_ref != key)")], SC_TEST),
        case("SC11 a new stop beside another sell", [(SC_DESK, "                if !crate::protect::may_sell(held, &others, s.as_str(), held) {", "                if false && !crate::protect::may_sell(held, &others, s.as_str(), held) {")], SC_TEST),
        case("SC12 a lost stop with the bid at it gets a new stop", [(SC_DESK, "        let regular_hours = cx.now >= cx.open && cx.now < cx.close;", "        let regular_hours = false && cx.now >= cx.open;")], SC_TEST),
        case("SC13 the replacement after a cancel never goes", [(SC_DESK, "                    leg.replace = Some((leg.qty, leg.price));", "                    let _ = leg;")], SC_TEST),
        case("SC14 the account keeps trading", [(SC_ENGINE, "                        self.bot.raise(Trigger::StopUnconfirmed);", "                        let _ = Trigger::StopUnconfirmed;")], SC_TEST),
        case("SC15 no audit row", [(SC_ENGINE, "                    let e = Event::new(Actor::System, \"STOP_UNCONFIRMED\")", "                    let e = Event::new(Actor::System, \"STOP_CHECKED\")")], SC_TEST),
    ],
    "costs-market": [
        case("CM1 the exchange's fee left out of Tiered", [(SIMC, "            + qty * self.exchange_per_share\n", "")], SIM_TEST),
        case("CM2 the clearing fee without its cap", [(SIMC, "(qty * self.clearing_per_share).min(value * self.clearing_max_rate)", "qty * self.clearing_per_share")], SIM_TEST),
        case("CM3 the plan left out of the version", [(SIM_MODEL, "                Plan::Tiered => \";plan=TIERED\",", "                Plan::Tiered => \"\",")], SIM_UNIT_TEST),
        case("CM4 a saved plan not read back", [(SIM_STORE, "            m.plan = v.as_str()", "            let _ = v.as_str()")], SIM_STORE_TEST),
        case("CM5 Virtual charges Tiered whatever the plan", [(SIM_VENUE, "        self.schedule = Schedule::of(model.plan);\n", "")], SIM_ENGINE_TEST),
        case("CM6 the cost check counts on Fixed whatever the plan", [(EENTRY, "    let costs = commission(a.plan);", "    let costs = commission(PricePlan::Fixed);")], CM_LIB_TEST),
        case("CM7 a fill charged above the plan goes unnoticed", [(EDESK, "        self.check_plan(&c);\n", "")], CM_DESK_TEST),
        case("CM8 the smallest target rounded down", [(RS, "            .round_dp_with_strategy(1, RoundingStrategy::ToPositiveInfinity),", "            .round_dp_with_strategy(1, RoundingStrategy::ToZero),")], RISK_TEST),
        case("CM9 a pre-market spread counted as a cost", [(EDESK, "                .filter(|_| open)\n                .map_or(Decimal::ZERO, Quote::spread);", "                .map_or(Decimal::ZERO, Quote::spread);")], CM_MARKET_TEST),
        case("CM10 the smallest target left out of the message", [(CM_PROMPT, "                    num(st.room.map(|r| r.min_target_pct), 1)", "                    String::new()")], CM_LIB_TEST),
        case("CM11 a refused entry not counted", [(EENG, "                        self.refused.add(t.session.date, rule);", "                        let _ = (t, rule);")], CM_DAYS_TEST),
        case("CM12 a start after the close takes the day's balance again", [(EENG, "        if self.snapshots.last().is_some_and(|s| s.as_of >= date) {\n            return;", "        if self.snapshots.last().is_some_and(|s| s.as_of > date) {\n            return;")], CM_DAYS_TEST),
        case("CM13 the summary's rate not used for a balance", [(CM_BALANCES, "                .filter(|r| (*r - near).abs() * Decimal::ONE_HUNDRED <= near * RATE_WITHIN_PCT)", "                .filter(|_| false)")], CM_BALANCES_TEST),
        case("CM14 a summary's rate used however wrong", [(CM_BALANCES, "                .filter(|r| (*r - near).abs() * Decimal::ONE_HUNDRED <= near * RATE_WITHIN_PCT)", "                .filter(|_| true)")], CM_BALANCES_TEST),
        case("CM15 the balances put right never saved", [(TDD, "                b.correct(corrected.into_iter().map(|(_, is)| is));", "                let _ = &b;")], DAY_TEST),
        case("CM16 the next day worked out from the wrong balance", [(TDD, "        kept[\"snapshot\"] = engine::snapshot::to_kept(now);\n", "")], CM_BALANCES_SQL_TEST),
        case("CM17 earlier trades filed under no strategy", [(CM_STRATEGIES, "    for (reason, code, version) in reasons {", "    for (reason, code, version) in reasons.iter().take(0) {")], CM_BALANCES_SQL_TEST),
        case("CM18 a wild market told before risk off", [(CM_REGIME, "    if falling_hard && few_up {\n        Regime::RiskOff\n    } else if at_least(spy.vol30_pct, 30) || at_least(spy.range_x, 2) {\n        Regime::HighVol\n", "    if at_least(spy.vol30_pct, 30) || at_least(spy.range_x, 2) {\n        Regime::HighVol\n    } else if falling_hard && few_up {\n        Regime::RiskOff\n")], CM_LIB_TEST),
        case("CM19 the label told from old prices", [(CM_REGIME, "            (open && !fresh(f)).then(|| match f.seen {", "            (open && f.seen.is_none()).then(|| match f.seen {")], CM_LIB_TEST),
        case("CM20 the label told from daily bars that end early", [(CM_REGIME, "                && have < want\n", "                && have < want\n                && false\n")], CM_LIB_TEST),
        case("CM21 the call's row without the market", [(SAI, "CASE WHEN @P24 IS NULL THEN NULL ELSE @P1 END, @P6,", "NULL, @P6,")], STORE_AI),
        case("CM22 a trade saved without the label", [(EDESK, "                regime: Some(market.regime.code().to_string()),", "                regime: None,")], CM_MARKET_TEST),
        case("CM23 the feed's state waits for the funds", [(MD_HUB, "            .filter(|(s, _)| !self.aside.contains(*s))\n", "")], CM_FEED_TEST),
        case("CM24 the funds followed like any stock", [(MD_RUN, "        self.hub.set_aside(aside);\n", "        drop(aside);\n")], CM_FEED_TEST),
        case("CM25 the funds' history as short as a stock's", [(TDD, "            sessions: FUND_SESSIONS,", "            sessions: DAILY_SESSIONS,")], DAY_TEST),
        case("CM26 a start asks before the prices are in", [(EENG, "        if self.mono < s.until {\n            let cx", "        if self.mono < s.until && false {\n            let cx")], CM_MARKET_TEST),
        case("CM27 a start waits for prices for ever", [(EENG, "        if self.mono < s.until {\n            let cx", "        if self.mono < s.until || true {\n            let cx")], CM_MARKET_TEST),
        case("CM28 a bar from before the open counts", [(EDESK, "        if bar.start < cx.open || bar.end() > cx.close {", "        if bar.end() > cx.close {")], CM_MARKET_TEST),
    ],
    "held-prices": [
        case("HP1 a stock held without an approval isn't followed", [(TDD, "        .chain(held.iter().map(|(s, id)| (s.clone(), *id)))\n", "        .chain(held.iter().take(0).map(|(s, id)| (s.clone(), *id)))\n")], HP_TEST, expect="a_held_stock_is_followed_until_it_is_sold"),
        case("HP2 a stock sold keeps its line", [(TDD, "                if held.as_ref() != Some(&h) {\n                    changed = true;\n", "                if held.as_ref() != Some(&h) {\n")], HP_TEST, expect="a_held_stock_keeps_its_line_until_it_is_sold"),
        case("HP3 the stocks of any bot followed", [(SBOOK, "             WHERE p.AccountId = @P1 AND p.OwnerBotId = @P2 ORDER BY i.Symbol;", "             WHERE p.AccountId = @P1 AND @P2 IS NOT NULL ORDER BY i.Symbol;")], DAY_SQL_TEST),
    ],
    "longer-hold": [
        # Trend Pullback version 2: what it does (the hash pin skipped), who is offered it, and the engine around it.
        case("LH1 bought while the S&P 500 is under its average", [(ST2, "Some(false) => {\n                return Err(\"the S&P 500 last closed under its 200-day average\".into());\n            }", "Some(false) => {}")], STRAT_BEHAVIOUR),
        case("LH2 bought when the average isn't known", [(ST2, "None => return Err(\"the S&P 500's 200-day average isn't known\".into()),", "None => {}")], STRAT_BEHAVIOUR),
        case("LH3 a strength at the least one is enough", [(ST2, "Some(s) if s > p.strength_min => Ok(()),", "Some(s) if s >= p.strength_min => Ok(()),")], STRAT_BEHAVIOUR),
        case("LH4 a stock whose strength isn't known is bought", [(ST2, "None => Err(\"its strength isn't known today\".into()),", "None => Ok(()),")], STRAT_BEHAVIOUR),
        case("LH5 it enters at 10:00", [(ST2, "if s.entered || f.minute <= AFTER_MINUTE {", "if s.entered || f.minute < AFTER_MINUTE {")], STRAT_BEHAVIOUR),
        case("LH6 it enters more than once a day", [(ST2, "            s.entered = true;\n", "")], STRAT_BEHAVIOUR),
        case("LH7 it ignores yesterday's close against the 50-day average", [(ST2, "let uptrend = prev > sma50 &&", "let uptrend = (prev > sma50 || true) &&")], STRAT_BEHAVIOUR),
        case("LH8 it ignores the 20-day average", [(ST2, "&& sma20 > sma50 &&", "&& (sma20 > sma50 || true) &&")], STRAT_BEHAVIOUR),
        case("LH9 it takes an RSI at its maximum", [(ST2, "rsi2 < p.rsi2_max;", "rsi2 <= p.rsi2_max;")], STRAT_BEHAVIOUR),
        case("LH10 it ignores VWAP", [(ST2, "            && bar.close > vwap\n", "            && (bar.close > vwap || true)\n")], STRAT_BEHAVIOUR),
        case("LH11 its stop ignores the ATR multiple", [(ST2, "bar.close - p.atr_mult * atr,", "bar.close - atr,")], STRAT_BEHAVIOUR),
        case("LH12 its last day a day late", [(ST2, "Decimal::from(pos.days_held) >= p.max_days", "Decimal::from(pos.days_held) > p.max_days")], STRAT_BEHAVIOUR),
        case("LH13 its last day ends at any time of day", [(ST2, "if f.hold_or_exit_due && Decimal::from(pos.days_held)", "if Decimal::from(pos.days_held)")], STRAT_BEHAVIOUR),
        case("LH14 its stop trails before 1R", [(ST2, "highest - pos.avg_cost >= pos.risk)", "highest - pos.avg_cost >= pos.risk / Decimal::TWO)")], STRAT_BEHAVIOUR),
        case("LH15 its stop trails only past 1R", [(ST2, "highest - pos.avg_cost >= pos.risk)", "highest - pos.avg_cost > pos.risk)")], STRAT_BEHAVIOUR),
        case("LH16 its trail moves the stop down", [(ST2, "if trail > stop =>", "if trail != stop =>")], STRAT_BEHAVIOUR),
        case("LH17 it trails by the entry's ATR multiple", [(ST2, "floor_cent(highest - self.trail_atr * atr)", "floor_cent(highest - self.atr_mult * atr)")], STRAT_BEHAVIOUR),
        case("LH18 a price at the trail isn't sold", [(ST2, "vec![if bar.close <= trail {", "vec![if bar.close < trail {")], STRAT_BEHAVIOUR),
        case("LH19 a comment added to it", [(ST2, "pub struct TrendPullbackV2;", "// A comment, which changes the code all the same.\npub struct TrendPullbackV2;")], STRAT_PIN, PINNED),
        case("LH20 Virtual offers the first version too", [(ST_LIB, "        (TrendPullback::CODE, TrendPullback::VERSION),\n        (BreakoutSwing::CODE", "        (BreakoutSwing::CODE")], LH_LISTS),
        case("LH21 Live offers it", [(ST_LIB, "Env::Live => &not_in_live,", "Env::Live => &not_in_live[..0],")], LH_LISTS),
        case("LH22 a version found by its code alone", [(ST_LIB, "        .find(|i| i.code == code && i.version == version)", "        .find(|i| i.code == code && version > 0)")], LH_LISTS),
        case("LH23 the AI isn't told that code does the selling", [(ACAT, "            let exits = if st.own_exits {", "            let exits = if false && st.own_exits {")], LH_LISTS),
        case("LH24 an entry held back uses up the day", [(ERUN, "        let entry = signals.iter().find(|g| matches!(g, Signal::Enter { .. }));", "        self.state = state.clone();\n        let entry = signals.iter().find(|g| matches!(g, Signal::Enter { .. }));")], LH_TEST),
        case("LH25 an old day's ranking still counts", [(EDESK, ".filter(|_| *day == session)", ".filter(|_| *day <= session)")], LH_TEST),
        case("LH26 the highest close from before the entry", [(EDESK, ".filter(|b| b.start.date_naive() >= h.entry_session)", ".filter(|b| b.start.date_naive() >= h.entry_session || true)")], LH_TEST),
        case("LH27 what was risked taken from the stop as it stands", [(EDESK, "            risk: h.one_r,\n", "            risk: st.stop.map_or(h.one_r, |l| p.avg_cost - l.price),\n")], LH_TEST),
        case("LH28 a position kept without a version is the second's", [(EDESK, "        None => 1,\n        Some(v) => v\n            .as_u64()", "        None => 2,\n        Some(v) => v\n            .as_u64()")], LH_TEST),
        case("LH29 a kept position's version ignored", [(EDESK, "        .find(|i| i.code == code && i.version == version)", "        .find(|i| i.code == code && version > 0)")], LH_TEST),
        case("LH30 an entry held back noted every minute", [(EDESK, "        st.held_back = true;\n", "")], LH_TEST),
        case("LH31 an entry held back noted on its first day only", [(EDESK, "            st.held_back = false;\n", "")], LH_TEST),
        case("LH32 the account's limit on days not noted", [(EDESK, "            self.notes.push(note);\n            return;\n        }\n        let stock = risk::Stock {", "            let _ = note;\n            return;\n        }\n        let stock = risk::Stock {")], LH_TEST),
        case("LH33 the AI asked to decide on it", [(EENG, ".filter(|s| !own.contains(s.as_str()))", ".filter(|s| !own.contains(s.as_str()) || true)")], LH_TEST),
        case("LH34 the AI asked at the hold-or-exit time", [(EENG, ".partition(|(_, h)| h.own_exits);", ".partition(|(_, h)| h.own_exits && false);")], LH_TEST),
        case("LH35 it goes last under the overnight limit", [(EENG, "            ranks.insert(s.clone(), 0);\n", "            ranks.insert(s.clone(), u32::MAX);\n")], LH_TEST),
        case("LH36 the hourly call made for it", [(EENG, "            .filter(|(_, h)| !h.own_exits)\n", "")], LH_TEST),
        case("LH37 a limit too short for it never told", [(EENG, "            if least > Decimal::from(most) {", "            if false && least > Decimal::from(most) {")], LH_TEST),
        case("LH38 the market's average over 50 days", [(CM_REGIME, "    sma(&closes, 200).map(|average| last.close > average)", "    sma(&closes, 50).map(|average| last.close > average)")], LH_TEST),
        case("LH39 the market told from old prices", [(CM_REGIME, "    if last_session.is_some_and(|d| last.start.date_naive() < d) {", "    if last_session.is_some_and(|d| last.start.date_naive() < d) && false {")], LH_TEST),
        case("LH40 the strength left out of the message", [(EPR, "                num(r.strength, 1),\n", "                String::new(),\n")], LH_TEST),
        case("LH41 the message says that the AI sells it", [(EPR, "                if p.own_exits {\n", "                if p.own_exits && false {\n")], LH_TEST),
        case("LH42 its results told as the first version's", [(EENG, "                let version = t.context.strategy_version.unwrap_or(1);", "                let version = t.context.strategy_version.map_or(1, |_| 1);")], LH_TEST),
        case("LH43 the ledger forgets the version", [(EDESK, "                    strategy_version: h.map(|h| h.version),", "                    strategy_version: None,")], LH_TEST),
        case("LH44 a trade written as the first version's", [(TBOOK, "                let version = t.context.strategy_version.unwrap_or(1);", "                let version = t.context.strategy_version.map_or(1, |_| 1);")], WS_DAY_TEST),
        case("LH45 a trade read back without its version", [(TBOOK, "        strategy_version: strategy.as_ref().and_then(|(_, v)| u32::try_from(*v).ok()),", "        strategy_version: None,")], CM_BALANCES_SQL_TEST),
        case("LH46 a trade filed under the latest version", [(SBOOK, "(SELECT StrategyId FROM ref.Strategy WHERE Code = @P5 AND Version = @P12)", "(SELECT TOP (1) StrategyId FROM ref.Strategy WHERE Code = @P5 AND @P12 IS NOT NULL ORDER BY Version DESC)")], CM_BALANCES_SQL_TEST),
        case("LH47 an earlier trade filed under the latest version", [(CM_STRATEGIES, "\"SELECT StrategyId FROM ref.Strategy WHERE Code = @P1 AND Version = @P2;\"", "\"SELECT TOP (1) StrategyId FROM ref.Strategy WHERE Code = @P1 AND @P2 > 0 ORDER BY Version DESC;\"")], CM_BALANCES_SQL_TEST),
        case("LH48 a backtest of it offered", [(ABT, "    !i.envelope.is_empty() && !i.needs_backdrop\n", "    !i.envelope.is_empty()\n")], ABT_TEST),
        case("LH49 a new Virtual account may not hold that long", [(RL, "            max_holding_days: 60,\n", "            max_holding_days: 5,\n")], RISK_TEST),
        case("LH50 strengths that come in after the morning call never told", [(EENG, "                .retain(|s| strengths.contains_key(s));\n", "                .retain(|_| false);\n")], LH_TEST),
        case("LH51 asked about the same strengths again and again", [(EENG, "            self.ranked_since_last_call.clear();\n", "")], LH_TEST),
        case("LH52 Paper doesn't offer it", [(ST_LIB, "        Env::Virtual | Env::Paper => &only_in_live,\n", "        Env::Virtual => &only_in_live,\n        Env::Paper => &not_in_live,\n")], LH_LISTS),
        case("LH53 Paper's take-profit near enough to fill", [(EDESK, "cent_down(limit + FAR_TARGET_R * (limit - stop))", "cent_down(limit + Decimal::TWO * (limit - stop))")], LH_PAPER_TEST),
        case("LH54 the raised stop told to the desk and not to IBKR", [(EDESK, "match self.venue.raise_stop(leg.intent, to).await {", "match self.venue.raise_stop(leg.intent, leg.price).await {")], LH_PAPER_TEST),
    ],
    "wide-search": [
        # The morning's search for the most traded stocks, their strength, and the strong ones in a pullback.
        case("WS1 the top of a range never sent to IBKR", [(BI_SCAN, "        (\"avgUsdVolumeBelow\", r.below_usd_volume),\n", "        (\"avgUsdVolumeBelow\", r.below_usd_volume.filter(|_| false)),\n")], WS_WIRE_TEST),
        case("WS2 a scan sent without its filters", [(BI_SCAN, ".scanner_subscription(&sub, &filters_for(request))", ".scanner_subscription(&sub, &filters_for(request)[..0])")], WS_WIRE_TEST),
        case("WS3 a full range not split", [(MD_STRONG, "if rows.len() >= FULL && high - low > low / 50 {", "if rows.len() >= FULL && high - low > low / 50 && false {")], WS_TEST),
        case("WS4 the lower half of a full range left out", [(MD_STRONG, "ranges.extend([(low, middle), (middle, high)]);", "ranges.extend([(middle, high)]);")], WS_TEST),
        case("WS5 the scans go on past what is needed", [(MD_STRONG, "if self.hits.len() >= WANTED || self.scans >= MOST_SCANS {", "if self.scans >= MOST_SCANS {")], WS_TEST),
        case("WS6 no scans by price where dollars find too few", [(MD_STRONG, "    if by_price {\n        found.by_price", "    if by_price && false {\n        found.by_price")], WS_TEST),
        case("WS7 a scan that failed isn't tried again", [(MD_STRONG, "                tokio::time::sleep(SCAN_AGAIN).await;\n                source.scan(request).await\n", "                tokio::time::sleep(SCAN_AGAIN).await;\n                first\n")], WS_TEST),
        case("WS8 IBKR asked on though it answers no scan", [(MD_STRONG, "if self.failed >= SCANS_GIVE_UP || Instant::now() >= until {", "if Instant::now() >= until {")], WS_TEST),
        case("WS9 scans past the deadline", [(MD_STRONG, "if self.failed >= SCANS_GIVE_UP || Instant::now() >= until {", "if self.failed >= SCANS_GIVE_UP {")], WS_TEST),
        case("WS10 bars asked for past the deadline", [(MD_STRONG, "            ready(Instant::now() < until && failed.load(Ordering::Relaxed) < BARS_GIVE_UP)", "            ready(failed.load(Ordering::Relaxed) < BARS_GIVE_UP)")], WS_TEST),
        case("WS11 bars asked for though none come", [(MD_STRONG, "            ready(Instant::now() < until && failed.load(Ordering::Relaxed) < BARS_GIVE_UP)", "            ready(Instant::now() < until)")], WS_TEST),
        case("WS12 stocks without bars counted though others had some between", [(MD_STRONG, "                Ok(_) => failed.store(0, Ordering::Relaxed),\n", "                Ok(_) => {}\n")], WS_TEST),
        case("WS13 a stock found twice kept twice", [(MD_STRONG, "            if self.seen.insert(hit.symbol.clone()) {", "            if self.seen.insert(hit.symbol.clone()) || true {")], WS_TEST),
        case("WS14 a place given among a few stocks", [(MD_STRONG, "    if stocks.len() >= LEAST_RANKED {", "    if !stocks.is_empty() {")], WS_TEST),
        case("WS15 more than 500 ranked", [(MD_STRONG, "    stocks.truncate(RANKED);\n", "")], WS_TEST),
        case("WS16 the gain over 125 sessions", [(MD_STRONG, ".checked_sub(GAIN_SESSIONS + 1)", ".checked_sub(GAIN_SESSIONS)")], WS_TEST),
        case("WS17 a stock ranked by old bars", [(MD_STRONG, "    if metrics.last_session != last_session {", "    if metrics.last_session != last_session && false {")], WS_TEST),
        case("WS18 a stock under USD 5 ranked", [(MD_STRONG, "    if metrics.last_close < Decimal::from(PRICES[0]) {", "    if metrics.last_close < Decimal::ONE {")], WS_TEST),
        case("WS19 a stock that trades too little ranked", [(MD_STRONG, "    if metrics.avg_dollar_volume_usd < Decimal::from(USD_A_DAY.0) {", "    if metrics.avg_dollar_volume_usd < Decimal::ONE {")], WS_TEST),
        case("WS20 a stock that hardly moves ranked", [(MD_STRONG, "    if metrics.atr_pct < Decimal::new(15, 1) || metrics.atr_pct > Decimal::TEN {", "    if metrics.atr_pct > Decimal::TEN {")], WS_TEST),
        case("WS21 stocks that gained the same all share the best place", [(MD_STRONG, "let place = Decimal::from(first + last) / Decimal::TWO;", "let place = Decimal::from(first.max(last));")], WS_TEST),
        case("WS22 the weakest first", [(MD_STRONG, "std::cmp::Reverse(r.strength)", "r.strength")], WS_TEST),
        case("WS23 a stock suggested that the strategy may not buy", [(MD_STRONG, "TrendPullbackV2::may_enter(&params, &backdrop).is_ok()", "TrendPullbackV2::may_enter(&params, &backdrop).is_ok() || true")], WS_TEST),
        case("WS24 a stock suggested out of a pullback", [(MD_STRONG, "    daily.rsi2.filter(|_| !signals.is_empty())", "    daily.rsi2.filter(|_| !signals.is_empty() || true)")], WS_TEST),
        case("WS25 a stock approved already suggested again", [(MD_STRONG, "                .filter(|(c, ..)| !taken.contains(c.symbol.as_str()))\n", "                .filter(|(c, ..)| !taken.contains(c.symbol.as_str()) || true)\n")], WS_TEST),
        case("WS26 more than twenty suggested", [(MD_STRONG, "                .take(MOST_SUGGESTED)\n", "")], WS_TEST),
        case("WS27 a stock suggested days before its report", [(MD_STRONG, "l.settings.skip_earnings_within_days.max(REPORT_AWAY - 1)", "l.settings.skip_earnings_within_days")], WS_TEST),
        case("WS28 the environment's own filters ignored", [(MD_STRONG, "            match scanner::dropped(c, &settings) {", "            match scanner::dropped(c, &settings).filter(|_| false) {")], WS_TEST),
        case("WS29 a suggested stock's bars not kept", [(MD_STRONG, "store.keep_daily(id, &r.stock.bars).await", "store.keep_daily(id, &r.stock.bars[..0]).await")], WS_TEST),
        case("WS30 a suggestion filed as one of IBKR's scans", [(MD_STRONG, "        scan_code: CODE.into(),", "        scan_code: \"MOST_ACTIVE\".into(),")], WS_TEST),
        case("WS31 the strong stocks listed among the 8:30 list's", [(SSCAN, "THEN 0 ELSE 1 END, s.ScanRank", "THEN 0 ELSE 0 END, s.ScanRank")], STORE_SCAN_TEST),
        case("WS32 the ranking never handed to the engine", [(TDD, "    let _ = engine.send(Input::Strengths(day, found.strengths())).await;\n", "    let _ = (engine, found.strengths());\n")], WS_DAY_TEST),
        case("WS33 the loop drops the ranking", [(EDRV, "                    Input::Strengths(day, s) => engine.set_strengths(day, s),", "                    Input::Strengths(..) => {}")], WS_DAY_TEST),
        case("WS34 a search begun as the list falls due", [(TDD, "            && (t + SEARCH_BEFORE_SCANNER <= p.scanner", "            && (t <= p.scanner")], WS_DAY_TEST),
        case("WS35 a search that worked run again", [(TDD, "        self.next = (!worked && self.tries < SEARCH_TRIES).then(|| t + SEARCH_AGAIN);", "        self.next = (self.tries < SEARCH_TRIES).then(|| t + SEARCH_AGAIN);")], WS_DAY_TEST),
        case("WS36 a search that fails tried all day", [(TDD, "        self.next = (!worked && self.tries < SEARCH_TRIES).then(|| t + SEARCH_AGAIN);", "        self.next = (!worked).then(|| t + SEARCH_AGAIN);")], WS_DAY_TEST),
        case("WS37 told of each try that failed", [(TDD, "        !worked && self.next.is_none()\n", "        !worked\n")], WS_DAY_TEST),
        case("WS38 no search the next day", [(TDD, "        if self.day != Some(day) {\n            *self = WideSearch {", "        if self.day.is_none() {\n            *self = WideSearch {")], WS_DAY_TEST),
        case("WS39 the market's trend read the wrong way round", [(TDD, "    engine::regime::long_run_up(&daily, Some(last_session))\n", "    engine::regime::long_run_up(&daily, Some(last_session)).map(|up| !up)\n")], WS_DAY_TEST),
        case("WS40 the list waits for the search on a late start", [(TDD, "            if scanned != Some(day) && t >= p.scanner && t < p.hold_or_exit {\n", "            if scanned != Some(day) && wide.tries > 0 && t >= p.scanner && t < p.hold_or_exit {\n")], WS_DAY_TEST),
        case("WS41 the ranking never handed to Paper", [(TDD, "    ranking.send_replace(Some((day, found.strengths())));\n", "    let _ = ranking;\n")], HOLD_DAY_TEST),
        case("WS42 an engine made after the search never told the ranking", [(TPAP, "            ranking: ranking.clone(),\n", "            ranking: {\n                let mut seen = ranking.clone();\n                seen.borrow_and_update();\n                seen\n            },\n")], PRUN_TEST),
        case("WS43 Live given the ranking too", [(TPAP, "marketdata::strength::envs().contains(&E::DB)", "true")], PRUN_TEST),
        case("WS44 a stock IBKR renumbered loses the whole list", [(SSCAN, "         IF @id IS NULL AND NOT EXISTS (SELECT 1 FROM ref.Instrument WITH (UPDLOCK, HOLDLOCK)\n             WHERE Symbol = @P1 AND PrimaryExchange = @P2 AND Currency = 'USD' AND SecType = 'STK')\n", "         IF @id IS NULL\n")], STORE_SCAN_TEST),
        case("WS45 a list the database didn't take never tried again", [(MD_SCAN, "        report.unsaved = true;\n", "")], MD_TEST),
        case("WS46 a stock left out without a word", [(MD_SCAN, ".filter(|(_, id)| id.is_none()) {", ".filter(|_| false) {")], MD_TEST),
    ],
    "sim-settings": [
        case("SM1 every set of values is the built-in one", [(SIM_MODEL, "        if self.params == built_in.params && self.reg == built_in.reg {", "        if self.params == built_in.params || self.reg == built_in.reg {")], SIM_UNIT_TEST),
        case("SM2 the TAF left out of the version", [(SIM_MODEL, "            r.taf_per_share.normalize(),\n            r.taf_max", "            Decimal::ZERO,\n            r.taf_max")], SIM_UNIT_TEST),
        case("SM3 the queue's range never checked", [(SIM_MODEL, "        if p.queue_fraction < Decimal::ZERO || p.queue_fraction > Decimal::ONE {", "        if p.queue_fraction < Decimal::ZERO {")], SIM_API_TEST),
        case("SS1 no TAF cap read back as the default", [(SIM_STORE, "    if part.contains_key(\"tafMax\") {", "    if false {")], SIM_API_TEST),
        case("SS2 a value out of range used anyway", [(SIM_STORE, "    match m.problems().first() {\n        Some((name, why))", "    match m.problems().first().filter(|_| false) {\n        Some((name, why))")], SIM_STORE_TEST),
        case("SE1 a change mid-session used at once", [(SIM_ENGINE, "        if !in_session || self.desk.booked().is_empty() {", "        if true {")], SIM_ENGINE_TEST),
        case("SE2 a change outside a session waits anyway", [(SIM_ENGINE, "        if !in_session || self.desk.booked().is_empty() {", "        if self.desk.booked().is_empty() {")], SIM_ENGINE_TEST),
        case("SE3 the waiting settings never used at the open", [(SIM_ENGINE, "        if let Some(m) = self.next_sim.take() {\n            self.use_sim_model(m, \"the session opened\");", "        if let Some(m) = self.next_sim.clone().filter(|_| false) {\n            self.use_sim_model(m, \"the session opened\");")], SIM_ENGINE_TEST),
        case("SE4 the simulator itself never told", [(SIM_DESK, "        self.venue.set_model(&model);\n", "")], SIM_ENGINE_TEST),
        case("SE5 Virtual's fee rates never changed", [(SIM_VENUE, "        self.reg = model.reg.clone();", "        let _ = &model.reg;")], SIM_ENGINE_TEST),
        case("SE6 dropping the waiting settings not audited", [(SIM_ENGINE, "                    .details(&json!({ \"version\": w.version(), \"in_force\": self.sim_version() }));\n                self.record(e);", "                    .details(&json!({ \"version\": w.version(), \"in_force\": self.sim_version() }));\n                let _ = e;")], SIM_ENGINE_TEST),
        case("SE7 the shadow's rows always sim-1", [(SIM_SHADOW, "                version: self.version.clone(),", "                version: sim::model::DEFAULT_VERSION.to_string(),")], ["cargo", "test", "-q", "-p", "engine", "--lib", "shadow"]),
        case("SE8 the shadow keeps its old version", [(SIM_SHADOW, "        self.version = version;", "        let _ = version;")], ["cargo", "test", "-q", "-p", "engine", "--lib", "shadow"]),
        case("SE9 a broker's shadow never told", [(SIM_VENUE, "        self.shadow\n            .set_params(model.params.clone(), model.version());", "        let _ = (&self.shadow, model);")], SIM_SQL_TEST),
        case("SD1 the loop drops the settings", [(SIM_DRIVER, "                    Input::SimModel(m) => engine.set_sim_model(m),", "                    Input::SimModel(_) => {}")], SIM_DAY_TEST),
        case("SD2 the day never sends them", [(SIM_DAY, "            Ok(m) if sim.as_ref() != Some(&m) => {", "            Ok(m) if false && sim.as_ref() != Some(&m) => {")], SIM_DAY_TEST),
        case("SD3 Virtual's fills written as sim-1", [(SIM_BOOKS, "            step.sim_model = Some(e.sim_version());", "            let _ = e.sim_version();")], SIM_DAY_TEST),
        case("SD4 the service's store reads the defaults", [(SIM_DAY_SQL, "        store::simulator::model(&mut c).await.map_err(text)", "        let _ = &mut c;\n        Ok(sim::model::Model::default())")], SIM_SQL_TEST),
        case("SD5 the Paper store reads the defaults", [(SIM_PAPER_SQL, "        Reads::sim_model(&self.reads)", "        async { Ok(sim::model::Model::default()) }")], SIM_SQL_TEST),
        case("SD6 a broker's shadow rows written as sim-1", [(SIM_LOG, "            version: r.version.clone(),", "            version: rows::SIM_MODEL.into(),")], SIM_SQL_TEST),
        case("SB1 the execution's version ignored", [(SIM_BOOK, "Some(model.unwrap_or(SIM_MODEL))", "Some(model.map_or(SIM_MODEL, |_| SIM_MODEL))")], SIM_SQL_TEST),
        case("SA1 the same values saved again", [(SIM_API, "    if was != new {", "    if true {")], SIM_API_TEST),
        case("SA2 a setting out of range sent on", [(SIM_API, "    if let Some((name, why)) = problems.first() {", "    if let Some((name, why)) = problems.first().filter(|_| false) {")], SIM_API_TEST),
        case("SA3 the report starts from the defaults", [(API_CAL, "calibration::report(&s.samples, &s.acks_ms, &current, &model.params)", "calibration::report(&s.samples, &s.acks_ms, &current, &sim::engine::Params::default())")], SIM_API_TEST),
        case("SA4 the report's version always sim-1", [(API_CAL, "    let current = model.version();", "    let current = sim::model::DEFAULT_VERSION.to_string();")], SIM_API_TEST),
    ],
    "holds": [
        case("HE1 the panel owns the halt too", [(HOLD_BOT, "            Trigger::Drawdown | Trigger::StopUnconfirmed | Trigger::ActorFault", "            Trigger::Drawdown | Trigger::StopUnconfirmed | Trigger::ActorFault | Trigger::Halt")], HOLD_ENGINE_TEST),
        case("HE2 a code read in any case", [(HOLD_BOT, "        Trigger::ALL.into_iter().find(|t| t.code() == code)", "        Trigger::ALL.into_iter().find(|t| t.code().eq_ignore_ascii_case(code))")], HOLD_ENGINE_TEST),
        case("HE3 the engine clears what has its own screen", [(HOLD_ENGINE, "        let done = if t.cleared_on_dashboard() {", "        let done = if true {")], HOLD_ENGINE_TEST),
        case("HE4 a cleared hold leaves the bot paused", [(HOLD_ENGINE, "                if self.bot.state() == State::Paused {\n                    let _ = self.resume(now);", "                if false {\n                    let _ = self.resume(now);")], HOLD_ENGINE_TEST),
        case("HE5 a refusal not audited", [(HOLD_ENGINE, "                    .details(&json!({ \"trigger\": t.code(), \"by\": by, \"why\": why }));\n                self.record(e);", "                    .details(&json!({ \"trigger\": t.code(), \"by\": by, \"why\": why }));\n                let _ = e;")], HOLD_ENGINE_TEST),
        case("HE6 a refusal not told", [(HOLD_ENGINE, "                self.alerts\n                    .push(format!(\"{} couldn't be cleared: {why}\", t.code()));", "                let _ = &self.alerts;")], HOLD_ENGINE_TEST),
        case("HD1 the loop drops the panel's clear", [(HOLD_DRIVER, "                        let _ = engine.clear_hold(t, &by, now, mono).await;", "                        let _ = (t, by);")], HOLD_DAY_TEST),
        case("HT1 Virtual shows no holds", [(HOLD_DAY, "                holds: holds(e.bot().triggers()),", "                holds: vec![],")], HOLD_DAY_TEST),
        case("HT2 Virtual drops the panel's asks", [(HOLD_DAY, "        if let Ask::ClearHold { trigger, by } = ask {", "        if let Ask::ClearHold { trigger, by } = ask\n            && false\n        {")], HOLD_DAY_TEST),
        case("HT3 Paper shows no holds", [(HOLD_PAPER, "        holds: crate::day::holds(triggers),", "        holds: vec![],")], HOLD_DAY_TEST),
        case("HT4 Paper drops the panel's asks", [(HOLD_PAPER, "                crate::day::hold_input(&trigger, by).into_iter().collect()", "                {\n                    let _ = (trigger, by);\n                    vec![]\n                }")], HOLD_DAY_TEST),
        case("HT5 every hold shown, the ones that clear themselves too", [(HOLD_DAY, "        .filter(|t| t.cleared_on_dashboard())\n        .map(|t| t.code().to_string())", "        .filter(|t| !t.clears_by_itself() || true)\n        .map(|t| t.code().to_string())")], HOLD_DAY_TEST),
        case("HA1 a halt cleared on the panel", [(HOLD_API, "        Some(t) if t.cleared_on_dashboard() => {}", "        Some(t) if t.cleared_on_dashboard() || t == Trigger::Halt => {}")], HOLD_API_TEST),
        case("HA2 the code not trimmed", [(HOLD_API, "    let hold = req.hold.trim().to_string();", "    let hold = req.hold.to_string();")], HOLD_API_TEST),
        case("HA3 a hold that isn't raised sent on", [(HOLD_API, "    if !s.holds.contains(&hold) {", "    if false {")], HOLD_API_TEST),
        case("HA4 no audit row", [(HOLD_API, "    st.backend.hold_cleared(env, &u.username, &hold).await?;", "    let _ = &u.username;")], HOLD_API_TEST),
        case("HA5 every clear sent to Paper's day", [(HOLD_API, "    let l = st.desks.day(env);", "    let l = &st.desks.paper;")], HOLD_API_TEST),
        case("HA6 Virtual's panel on Paper's day", [(HOLD_RECON, "            Env::Virtual => &self.simulated,", "            Env::Virtual => &self.paper,")], HOLD_API_TEST),
        case("HS1 the audit row filed against the reconciliation", [(HOLD_STORE, "@Action = 'HOLD_CLEARED', @Env = @P1, @EntityType = 'Bot',", "@Action = 'HOLD_CLEARED', @Env = @P1, @EntityType = 'Reconciliation',")], HOLD_SQL_TEST),
    ],
    "live-day": [
        case("LD1 Live always taken as armed", [(LD_DESK, "            live_armed: self.live_armed(),", "            live_armed: true,")], LD_ENGINE_TEST),
        case("LD2 a Live desk without an arming taken as armed", [(LD_DESK, "                .is_some_and(|a| a.borrow().is_armed(self.now))", "                .is_none_or(|a| a.borrow().is_armed(self.now))")], LD_ENGINE_TEST),
        case("LD3 an arming past its 5 PM still arms", [(LD_DESK, "                .is_some_and(|a| a.borrow().is_armed(self.now))", "                .is_some_and(|a| a.borrow().is_armed(self.now) || a.borrow().expired(self.now).is_some())")], LD_ENGINE_TEST),
        case("LD4 every order needs the arming, exits too", [(LD_DESK, "        let placed = if purpose == Purpose::Entry && !self.live_armed() {", "        let placed = if !self.live_armed() {")], LD_ENGINE_TEST),
        case("LD5 no second read of the arming as the entry goes", [(LD_DESK, "        let placed = if purpose == Purpose::Entry && !self.live_armed() {", "        let placed = if false && !self.live_armed() {")], LD_ENGINE_TEST, same="the desk's clock and the arming are read in one step, so the risk check's read and this one always agree in a test; it guards a change between them"),
        case("LD6 the cap overrides a lower limit in Settings", [(LD_DESK, "            l.max_open_positions = l.max_open_positions.min(FIRST_SESSIONS_POSITIONS);", "            l.max_open_positions = FIRST_SESSIONS_POSITIONS;")], LD_ENGINE_TEST),
        case("LD7 the cap lifted after nine sessions", [(LD_DESK, "        self.first_sessions = V::ENV == Env::Live && sessions_behind < FIRST_SESSIONS;", "        self.first_sessions = V::ENV == Env::Live && sessions_behind + 1 < FIRST_SESSIONS;")], LD_ENGINE_TEST),
        case("LD8 the risk check ignores the cap", [(LD_DESK, "            limits: &limits,\n            settings: &self.settings,", "            limits: &self.limits,\n            settings: &self.settings,")], LD_ENGINE_TEST),
        case("LD9 the AI told Virtual", [(LD_ENGINE, "            environment: V::ENV.as_str(),", "            environment: \"VIRTUAL\",")], LD_ENGINE_TEST),
        case("LD10 the cap never said in the audit", [(LD_ENGINE, "        if self.desk.first_sessions() && !was {", "        if false && !was {")], LD_ENGINE_TEST),
        case("LT1 the Live day never given the arming", [(LD_PAPER, "    if let Some(a) = &deps.arming {\n        engine.set_arming(a.clone());\n    }", "    let _ = &deps.arming;")], LD_DAY_TEST),
        case("LT2 today counted as a session behind", [(LD_PAPER, "        .filter(|d| *d < today && cal.day(*d)", "        .filter(|d| *d <= today && cal.day(*d)")], LD_DAY_TEST),
        case("LT3 a weekend start counted as a session", [(LD_PAPER, "        .filter(|d| *d < today && cal.day(*d).is_ok_and(|x| x.session().is_some()))", "        .filter(|d| *d < today)")], LD_DAY_TEST),
        case("LT4 the sessions behind never read", [(LD_PAPER, "            Ok(starts) => sessions_behind(&cal, &starts, started),", "            Ok(_) => 0,")], LD_DAY_TEST),
        case("LT5 Live's rows saved as Paper's", [(LD_PAPER, "    const ROWS: rows::Env = rows::Env::Live;", "    const ROWS: rows::Env = rows::Env::Paper;")], LD_DAY_TEST),
        case("LT6 Live's alerts filed under Paper", [(LD_PAPER, "    const HEALTH: HealthEnv = HealthEnv::Live;", "    const HEALTH: HealthEnv = HealthEnv::Paper;")], LD_DAY_TEST),
        case("LT7 the Live day on Paper's order client id", [(LD_LIB, "            client_id: config.ibkr.live.order_client_id,", "            client_id: config.ibkr.paper.order_client_id,")], LD_DAY_TEST),
        case("LT8 the shared inputs reach only the first broker day", [(LD_DAY, "        for also in &self.also {", "        for also in self.also.iter().take(1) {")], LD_DAY_TEST),
        case("LT9 a delayed price reaches a broker day", [(LD_DAY, "            if !delayed && let Err(mpsc::error::TrySendError::Full(_)) = also.try_send(i.clone()) {", "            if let Err(mpsc::error::TrySendError::Full(_)) = also.try_send(i.clone()) {")], LD_DAY_TEST),
        case("LC1 add-live takes a paper code", [(LD_CTL, "    let digits = code.strip_prefix('U').unwrap_or(\"\");", "    let digits = code.trim_start_matches(['D', 'U']);")], LD_CTL_TEST),
        case("LS1 the Live store finds a Paper account", [(LD_ACCOUNTS, "             WHERE a.Env = @P2 AND a.BrokerAccountCode = @P1", "             WHERE @P2 = @P2 AND a.BrokerAccountCode = @P1")], LD_SQL_TEST),
        case("LS2 another account's starts counted", [(LD_TABLES, "             WHERE EventType = @P1 AND Env = @P2 AND JSON_VALUE(DetailsJson, '$.account') = @P3", "             WHERE EventType = @P1 AND Env = @P2 AND @P3 = @P3")], LD_SQL_TEST),
    ],
    "marketdata": [
        case('H1 the line budget at 100', [(MD_HUB, 'pub const MAX_LINES: usize = 90;', 'pub const MAX_LINES: usize = 100;')], MD_TEST, expect='91st_instrument'),
        case('H2 staleness out of regular hours', [(MD_HUB, '        if in_session {', '        if in_session || true {')], MD_TEST),
        case('H3 a stock stale after 5 seconds', [(MD_HUB, 'pub const STALE_AFTER_MS: i64 = 10_000;', 'pub const STALE_AFTER_MS: i64 = 5_000;')], MD_TEST),
        case('H4 delayed prices taken as live', [(MD_HUB, '        } else {\n            self.delayed = true;\n        }', '        } else {\n            self.delayed = false;\n        }')], MD_TEST, expect='delayed_prices_keep_a_stock_blocked'),
        case('H5 an open gap does not block', [(MD_HUB, '        self.stale || self.delayed || !self.gaps.is_empty()', '        self.stale || self.delayed')], MD_TEST),
        case('H6 the stale mark before the bar', [(MD_HUB, '                out.push(Out::Event(HubEvent::Bar(b)));\n                if let Some(s) = blocked {\n                    out.push(Out::Event(HubEvent::Stale(s)));\n                }', '                if let Some(s) = blocked {\n                    out.push(Out::Event(HubEvent::Stale(s)));\n                }\n                out.push(Out::Event(HubEvent::Bar(b)));')], MD_TEST, expect='stale_after_each_bar'),
        case('H7 a failed backfill never retried', [(MD_HUB, '            g.retry_at = Some(now_ms + self.settings.backfill_retry_ms);', '            g.retry_at = None;')], MD_TEST),
        case('H8 a backfill clears the gap without closing it', [(MD_HUB, '                st.gaps.remove(&key);', '                let _ = key;')], MD_TEST),
        case("H9 the outage over before the outage's gaps are backfilled", [(MD_HUB, '        bars && self.gaps.range(o.first_gap..).next().is_none()', '        bars')], MD_TEST, expect='whole_feed_outage_is_down_until'),
        case('H10 a stock still stale on its own holds the feed', [(MD_HUB, '            .filter(|(_, st)| !st.stale)\n            .all(|(_, st)| st.bar_since_outage);', '            .all(|(_, st)| st.bar_since_outage);')], MD_TEST, expect='does_not_hold_the_feed'),
        case('H11 a delayed bar counts as back after an outage', [(MD_HUB, '                if b.label == PriceLabel::Live {\n                    st.bar_since_outage = true;\n                }', '                st.bar_since_outage = true;')], MD_TEST, expect='only_a_live_bar_counts_as_back'),
        case('R1 the backfill before its gap row is stored', [(MD_RUN, '        if self.pending.gaps.is_empty() {', '        if true {')], MD_TEST, expect='waits_for_its_row'),
        case('R2 a failed write dropped', [(MD_RUN, '                let mut excess = self.pending.len().saturating_sub(MAX_PENDING);', '                self.pending = Batch::default();\n                let mut excess = 0;')], MD_TEST, expect='loses_nothing'),
        case('R3 the newest bars dropped first', [(MD_RUN, '                    bars.drain(..n);', '                    bars.truncate(bars.len() - n);')], MD_TEST, expect='drops_the_oldest'),
        case('R4 lines kept after a smaller universe', [(MD_RUN, '            self.feed.unsubscribe(&s).await;\n            f.removed.push(s);', '            f.removed.push(s);')], MD_TEST, expect='prices_reach_the_engines'),
        case('S1 a new gap id for each write', [(MD_SINK, '            .or_insert_with(|| uuid::Uuid::new_v4().as_u128())', '            .or_insert_with(|| uuid::Uuid::new_v4().as_u128());\n        uuid::Uuid::new_v4().as_u128()')], MD_TEST, expect='once_each_as_the_service'),
        case('S2 live bars stored as delayed', [(MD_SINK, '            PriceLabel::Live => "LIVE",', '            PriceLabel::Live => "DELAYED",')], MD_TEST, expect='once_each_as_the_service'),
        # The 8:30 scanner list and the earnings feed (B52).
        case("SM1 a stock above the price cap kept", [(MD_SCAN, "    if m.last_close > s.max_price_usd {", "    if m.last_close > s.max_price_usd * Decimal::TEN {")], MD_TEST),
        case("SM2 a stock reporting on the cut-off day kept", [(MD_SCAN, "        && d <= s.skip_earnings_within_days", "        && d < s.skip_earnings_within_days")], MD_TEST),
        case("SM3 one bot's stocks suggested again to another", [(MD_SCAN, "        if taken.contains(c.symbol.as_str()) {\n            continue;", "        if taken.contains(c.symbol.as_str()) && false {\n            continue;")], MD_TEST),
        case("SM4 more suggestions than the setting", [(MD_SCAN, "        .take(s.max_suggestions as usize)", "        .take(usize::MAX)")], MD_TEST),
        case("SM5 the earnings alert after one failed day", [(MD_EARN, "    days.len() >= 2", "    !days.is_empty()")], MD_TEST),
    ],
}

# Crates whose cases run tests against SQL Server, and the variable those tests need.
NEEDS_ENV = {"longer-hold": "TRADING_TEST_SQL_LOGIN", "wide-search": "TRADING_TEST_SQL_LOGIN", "costs-market": "TRADING_TEST_SQL_LOGIN", "sim-settings": "TRADING_TEST_SQL_LOGIN", "holds": "TRADING_TEST_SQL_LOGIN", "live-day": "TRADING_TEST_SQL_LOGIN", "recon-screen": "TRADING_TEST_SQL_LOGIN", "marketdata": "TRADING_TEST_SQL_LOGIN", "api": "TRADING_TEST_SQL_LOGIN", "store": "TRADING_TEST_SQL_LOGIN", "audit": "TRADING_TEST_SQL_LOGIN", "tradingd": "TRADING_TEST_SQL_LOGIN", "tradingctl": "TRADING_TEST_SQL_LOGIN", "promotion": "TRADING_TEST_SQL_LOGIN"}


# A planted bug fails proptest's checks on purpose; don't let proptest save those cases as regressions.
QUIET_PROPTEST = {"PROPTEST_DISABLE_FAILURE_PERSISTENCE": "1"}


# A plant that makes a test wait forever should fail that test by its own timeout; this is the backstop, and a run
# that reaches it counts as missed, so the test gets its timeout.
RUN_LIMIT_S = 1800


def run(cmd, env=None):
    p = subprocess.Popen(cmd, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                         env={**os.environ, **QUIET_PROPTEST, **(env or {})}, start_new_session=True)
    try:
        out, err = p.communicate(timeout=RUN_LIMIT_S)
    except subprocess.TimeoutExpired:
        if hasattr(os, "killpg"):
            os.killpg(p.pid, signal.SIGKILL)  # cargo and the test binary it started
        else:
            p.kill()
        out, err = p.communicate()
        return None, out + err + f"\nstopped after {RUN_LIMIT_S} s"
    return p.returncode, out + err


def main():
    args = sys.argv[1:]
    if not args or args[0] == "--list":
        print("crates:", ", ".join(sorted(CASES)))
        return 0
    crate = args[0]
    if crate not in CASES:
        sys.exit(f"no cases for {crate!r}; known: {', '.join(sorted(CASES))}")
    need = NEEDS_ENV.get(crate)
    if need and not os.environ.get(need):
        sys.exit(f"{crate}'s tests need SQL Server: set {need} (see crates/store/tests/sqlserver.rs)")
    code, out = run(["git", "status", "--porcelain"])
    if code != 0 or out.strip():
        sys.exit("the working tree has changes; commit or stash them first, so a restore can't lose work\n" + out)
    only = set(args[1:])
    cases = [c for c in CASES[crate] if not only or c["name"].split()[0] in only]
    if only and len(cases) != len(only):
        sys.exit(f"unknown case ids: {sorted(only - {c['name'].split()[0] for c in cases})}")
    caught = 0
    same = 0
    missed = []
    lock = ROOT / "Cargo.lock"
    for c in cases:
        originals = {}
        try:
            for f, old, new in c["edits"]:
                p = ROOT / f
                # Byte for byte, with no newline translation: on Windows, text mode would write the LF files
                # back as CRLF (the repository keeps every file as committed, see .gitattributes).
                originals.setdefault(p, p.read_bytes())
                current = p.read_bytes().decode("utf-8")
                n = current.count(old)
                if n != 1:
                    sys.exit(f"{c['name']}: expected the text once in {f}, found it {n} times")
                p.write_bytes(current.replace(old, new).encode("utf-8"))
            originals.setdefault(lock, lock.read_bytes())
            if any(f.endswith("Cargo.toml") for f, _, _ in c["edits"]):
                # Let cargo record the planted dependency, so `--locked` in the test doesn't fail first.
                code, out = run(["cargo", "metadata", "--format-version", "1", "-q"])
                if code != 0:
                    sys.exit(f"{c['name']}: cargo couldn't resolve the planted dependency:\n{out}")
            code, out = run(c["test"], c["env"])
            if code is None:
                verdict = "HUNG"
            elif code == 0:
                verdict = "SAME" if c["same"] else "MISSED"
            elif c["expect"]:
                verdict = "CAUGHT" if c["expect"] in out else "FAILED FOR ANOTHER REASON"
            elif "could not compile" in out:
                verdict = "DIDN'T COMPILE"
            else:
                verdict = "CAUGHT"
        finally:
            for p, data in originals.items():
                p.write_bytes(data)
        print(f"{verdict:8} {c['name']}", flush=True)
        if verdict == "SAME":
            print(f"    changes no result: {c['same']}")
            same += 1
        elif verdict == "CAUGHT":
            caught += 1
        else:
            missed.append(c["name"])
            if verdict != "MISSED":
                print("\n".join("    " + line for line in out.splitlines()[-15:]))
    code, out = run(["git", "status", "--porcelain"])
    if out.strip():
        sys.exit("files were not restored:\n" + out)
    if crate == "browser":
        # Each browser case builds ui/dist with its bug in it. ui/dist isn't tracked, so build it again from the
        # restored files: `cargo run -p api --example e2e` serves whatever is there.
        code, out = run([NPM, "--prefix", "ui", "run", "-s", "build"])
        if code != 0:
            sys.exit("ui/dist still holds the last case's bug; the build from the restored files failed:\n" + out)
        print("ui/dist built again from the restored files", flush=True)
    alike = f", {same} change no result" if same else ""
    print(f"{caught} of {len(cases)} caught{alike}; working tree restored")
    return 1 if missed else 0


if __name__ == "__main__":
    sys.exit(main())
