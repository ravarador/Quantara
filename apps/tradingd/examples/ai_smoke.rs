//! The AI smoke test (Stage 5, B53; Doc 6, 6.13), on your PC with your Anthropic key. It builds the morning request
//! the engine makes for a Virtual account with 45 approved stocks and 60 sessions of history (made up here, since
//! the account has no live prices yet), then:
//!
//! ```text
//! set ANTHROPIC_API_KEY=sk-ant-...
//! cargo run --release --locked -p tradingd --example ai_smoke -- count [--show]
//! cargo run --release --locked -p tradingd --example ai_smoke -- send [--record]
//! ```
//!
//! * `count`: one `count_tokens` call on the morning request. Free. It also checks that the engine's worst-case
//!   estimate (a token for every byte of the request, plus an allowance) is above the count, so the spend counter
//!   errs high.
//! * `send`: the same `count_tokens`, then the morning request once, at medium effort, with its output schema and
//!   without streaming: Doc 6 estimates about USD 0.20. It passes when the answer passes the validator as it came
//!   back, and the call record holds its tokens, cost and request id. It prints the time taken and an estimate of
//!   the thinking tokens (the output tokens less the answer's own, counted with `count_tokens`).
//! * `--show`: prints the request's user message, the part built from the account.
//! * `--record`: also saves the call as an `ai.[Call]` row for the Virtual bot, through your Windows login and the
//!   database in `C:\ProgramData\Trading\tradingd.toml`, and reads it back. `--db 127.0.0.1:1433/Trading` names
//!   the database instead, for an account that can't read tradingd.toml.
//!
//! The key is read from ANTHROPIC_API_KEY and never printed. Exits with 0 when the test passes and 1 when it
//! doesn't.

use ai::client::{Claude as Client, Ended};
use ai::request::CallSettings;
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, Bar, BotId, PriceLabel, Symbol};
use engine::claude::Claude;
use engine::engine::{Advisor, Answer, Call, Engine, Failure, Settings};
use ops::Millis;
use ops::health::{Check, Status};
use ops::secrets::Secret;
use rust_decimal::Decimal;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const STOCKS: [&str; 45] = [
    "AAPL", "MSFT", "NVDA", "AMZN", "GOOGL", "META", "TSLA", "AVGO", "JPM", "V", "MA", "UNH",
    "XOM", "JNJ", "PG", "HD", "COST", "ABBV", "MRK", "CVX", "PEP", "KO", "ADBE", "CRM", "AMD",
    "NFLX", "INTC", "CSCO", "ORCL", "WMT", "BAC", "WFC", "DIS", "MCD", "QCOM", "TXN", "AMAT", "MU",
    "IBM", "GE", "CAT", "BA", "NKE", "PFE", "T",
];

fn settings() -> Settings {
    Settings {
        account: AccountId::from_u128(0x5A10_0001),
        bot: BotId::from_u128(0x5A10_0002),
        starting_cad: Decimal::from(25_000),
        limits: risk::Limits::virtual_defaults(Decimal::from(25_000)),
        times: calendar::Schedule::default(),
        budget: ai::budget::BudgetPolicy::default(),
        call: CallSettings::doc6(),
        spent_this_month_usd: Decimal::ZERO,
        strategies: ai::catalogue::Catalogue::offered(domain::Env::Virtual),
    }
}

/// The session the request is for: today in New York if it is one and it isn't past 9:00 there yet, else the next.
fn session_day() -> NaiveDate {
    let cal = calendar::Calendar::nyse();
    let now = Utc::now();
    let today = cal.exchange_date(now);
    match cal.day(today).ok().and_then(|d| d.session().cloned()) {
        Some(s) if now < et(s.date, 9, 0) => s.date,
        _ => cal.next_session(today).expect("a next session").date,
    }
}

fn et(date: NaiveDate, h: u32, m: u32) -> DateTime<Utc> {
    New_York
        .from_local_datetime(&date.and_hms_opt(h, m, 0).unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

/// 60 daily bars and 12 sessions of minute volumes, a made-up walk for each stock, the same on every run.
fn history(i: usize, before: NaiveDate) -> (Vec<Bar>, Vec<Vec<Decimal>>) {
    let sym = Symbol::new(STOCKS[i]).unwrap();
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15 ^ (i as u64 * 7919 + 1);
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % 2001) as i64 - 1000
    };
    let mut close = Decimal::from(40 + (i as i64 * 37) % 400);
    let drift = Decimal::new(((i as i64 % 7) - 3) * 4, 4);
    let cal = calendar::Calendar::nyse();
    let mut days = Vec::new();
    let mut d = before;
    while days.len() < 60 {
        d -= Duration::days(1);
        if cal.day(d).ok().and_then(|x| x.session().cloned()).is_some() {
            days.push(d);
        }
    }
    days.reverse();
    let mut bars = Vec::new();
    for day in days {
        let move_pct = Decimal::new(next(), 5) * Decimal::from(2) + drift;
        let open = close;
        close = (close * (Decimal::ONE + move_pct)).round_dp(2);
        let range = (open.max(close) * Decimal::new(8 + (next().abs() % 12), 3)).round_dp(2);
        bars.push(Bar {
            symbol: sym.clone(),
            start: et(day, 9, 30),
            seconds: 23_400,
            open,
            high: open.max(close) + range / Decimal::TWO,
            low: open.min(close) - range / Decimal::TWO,
            close,
            volume: Decimal::from(2_000_000 + next().abs() * 3_000),
            label: PriceLabel::Historical,
        });
    }
    let volumes = (0..12)
        .map(|_| {
            (0..390)
                .map(|m| Decimal::from(4_000 + (390 - m) * 20 + next().abs()))
                .collect()
        })
        .collect();
    (bars, volumes)
}

fn healthy<A: Advisor>(e: &mut Engine<A>, mono: Millis) {
    e.report(Check::Database, Status::Healthy, mono);
    e.report(Check::MarketData, Status::Healthy, mono);
    e.report_skew(15, mono);
    e.report_disk(Decimal::from(50), mono);
}

/// An engine for `day` at 8:00 ET, 45 stocks approved with their history, run to 9:01: its morning call goes to
/// `advisor`.
async fn morning<A: Advisor>(day: NaiveDate, advisor: A) -> Engine<A> {
    let t0 = et(day, 8, 0);
    let mut e = Engine::new(settings(), advisor, t0, 0).expect("a new Virtual engine");
    e.set_fx(Decimal::new(140, 2), Decimal::new(1401, 3));
    let syms: Vec<Symbol> = STOCKS.iter().map(|s| Symbol::new(s).unwrap()).collect();
    for (i, s) in syms.iter().enumerate() {
        let (bars, volumes) = history(i, day);
        e.seed_history(s, bars, volumes);
    }
    e.approve(&syms, t0);
    let mut t = t0;
    while t <= et(day, 9, 1) {
        let mono = (t - t0).num_milliseconds() as Millis;
        healthy(&mut e, mono);
        e.tick(t, mono).await;
        t += Duration::minutes(1);
    }
    e
}

type Capture = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;

/// The morning call exactly as the engine would send it.
async fn morning_call(day: NaiveDate) -> Call {
    let got: Arc<Mutex<Option<Call>>> = Arc::default();
    let keep = got.clone();
    let capture: Capture = Box::new(move |c: &Call| {
        keep.lock().unwrap().get_or_insert_with(|| c.clone());
        Err(Failure::timeout("captured, not sent"))
    });
    morning(day, capture).await;
    let c = got.lock().unwrap().take();
    c.expect("the engine made a morning call")
}

fn fail(m: impl std::fmt::Display) -> ExitCode {
    println!("FAIL: {m}");
    ExitCode::from(1)
}

/// `--db HOST:PORT/DATABASE`, such as `127.0.0.1:1433/Trading`.
fn parse_db(s: &str) -> Result<(String, u16, String), String> {
    let bad =
        || format!("--db takes HOST:PORT/DATABASE, such as 127.0.0.1:1433/Trading, not {s:?}");
    let (server, database) = s.split_once('/').ok_or_else(bad)?;
    let (host, port) = server.rsplit_once(':').ok_or_else(bad)?;
    let port: u16 = port.parse().map_err(|_| bad())?;
    if host.is_empty() || database.is_empty() || database.contains(['/', ';', ']', '[']) {
        return Err(bad());
    }
    Ok((host.to_string(), port, database.to_string()))
}

/// The database to record in: `--db` when given, else the one in tradingd.toml.
fn database(db: Option<&(String, u16, String)>) -> Result<(String, u16, String), String> {
    if let Some(d) = db {
        return Ok(d.clone());
    }
    let config =
        ops::config::load(std::path::Path::new(ops::config::DEFAULT_PATH)).map_err(|e| {
            format!(
                "tradingd.toml: {e}; give the database with --db 127.0.0.1:1433/Trading instead"
            )
        })?;
    Ok((
        config.database.host.clone(),
        config.database.port,
        config.database.database.clone(),
    ))
}

async fn record(
    rec: &engine::engine::CallRecord,
    db: Option<&(String, u16, String)>,
) -> Result<(), String> {
    let (host, port, database) = database(db)?;
    println!("Recording in {host}:{port}/{database} with your Windows login.");
    let s = store::Settings {
        host,
        port,
        database,
        login: store::Login::Windows,
        application_name: "ai_smoke".into(),
    };
    let mut c = store::connect(&s).await.map_err(|e| e.to_string())?;
    let u = store::stocks::universe(&mut c, "VIRTUAL", None)
        .await
        .map_err(|e| e.to_string())?;
    let Some(bot) = u.bots.first() else {
        return Err("there is no Virtual bot in the database to record the call for".into());
    };
    let id = uuid::Uuid::new_v4().as_u128();
    let row = tradingd::ai_calls::call_row(rec, id, bot.bot_id, "VIRTUAL");
    store::ai::save_call(&mut c, &row)
        .await
        .map_err(|e| e.to_string())?;
    let back = store::ai::calls_between(
        &mut c,
        rec.at - Duration::minutes(1),
        rec.at + Duration::minutes(1),
    )
    .await
    .map_err(|e| e.to_string())?;
    let Some(saved) = back.iter().find(|r| r.call_id == id) else {
        return Err("the row isn't there after saving it".into());
    };
    println!(
        "ai.[Call] row {} for bot {:?}: {} {}, {:?} in, {:?} out, USD {}, request id {:?}",
        uuid::Uuid::from_u128(id),
        bot.name,
        saved.purpose,
        saved.outcome,
        saved.input_tokens,
        saved.output_tokens,
        saved.cost_usd,
        saved.provider_request_id
    );
    if saved.input_tokens.is_none() || saved.provider_request_id.is_none() {
        return Err("the saved row has no tokens or no request id".into());
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let send = match args.first().map(String::as_str) {
        Some("count") => false,
        Some("send") => true,
        _ => {
            println!("usage: ai_smoke count [--show] | send [--record [--db HOST:PORT/DATABASE]]");
            return ExitCode::from(2);
        }
    };
    let save = args.iter().any(|a| a == "--record");
    let show = args.iter().any(|a| a == "--show");
    // Checked before the call, so a mistyped --db doesn't cost one.
    let db = match args.iter().position(|a| a == "--db") {
        None => None,
        Some(i) => match args.get(i + 1).map(|v| parse_db(v)) {
            Some(Ok(d)) => Some(d),
            Some(Err(m)) => return fail(m),
            None => return fail("--db needs HOST:PORT/DATABASE, such as 127.0.0.1:1433/Trading"),
        },
    };
    let key = match std::env::var("ANTHROPIC_API_KEY") {
        Ok(k) if !k.trim().is_empty() => Secret::new(k.trim().to_string()),
        _ => return fail("set ANTHROPIC_API_KEY to the smoke test's key first"),
    };
    // A stand-in API on this PC, for checking this program without spending: loopback only, so the key can't be
    // sent anywhere else.
    let client = match std::env::var("AI_SMOKE_STAND_IN") {
        Ok(base) if base.starts_with("http://127.0.0.1:") => Client::at(
            &base,
            key,
            ai::client::TIMEOUT,
            ai::client::Retry::default(),
        ),
        Ok(base) => {
            return fail(format!(
                "AI_SMOKE_STAND_IN must be http://127.0.0.1:PORT, not {base:?}"
            ));
        }
        Err(_) => Client::new(key),
    };
    let client = match client {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let s = CallSettings::doc6();
    let day = session_day();
    let call = morning_call(day).await;
    let text = call.body.to_text();
    let estimate = engine::engine::input_tokens_at_most(&call.body);
    println!(
        "Morning request for {day}: {} stocks, {} characters ({} in the user message), request hash {}",
        STOCKS.len(),
        text.len(),
        call.user.len(),
        hex(&ai::request::request_hash(&call.body))
    );
    if show {
        println!("{}", call.user);
    }
    let counted = match client.count_tokens(&s, &call.body).await {
        Ok(n) => n,
        Err(e) => return fail(e),
    };
    println!("count_tokens: {counted} input tokens; the engine's estimate is {estimate}");
    if estimate < counted {
        return fail(format!(
            "the engine's estimate of {estimate} tokens is under the count of {counted}: the worst case would be low"
        ));
    }
    println!("The estimate is above the count, so the spend counter errs high.");
    if !send {
        println!("PASS");
        return ExitCode::SUCCESS;
    }

    let started = Instant::now();
    let e = morning(day, Claude::new(client.clone(), s.clone())).await;
    let took = started.elapsed();
    let Some(rec) = e
        .calls()
        .iter()
        .find(|c| c.purpose == ai::Purpose::Morning)
        .cloned()
    else {
        return fail("the engine made no morning call");
    };
    if rec.request_hash != ai::request::request_hash(&call.body) {
        println!(
            "Note: the request sent differs from the one counted (the clock moved on a minute)."
        );
    }
    println!("Outcome: {} (attempt {})", rec.outcome, rec.attempt);
    if let Some(n) = &rec.note {
        println!("Note: {n}");
    }
    let Some(ex) = rec.exchange.as_ref() else {
        return fail("no exchange with the API was recorded");
    };
    println!(
        "HTTP {:?}, stop_reason {:?}, model {:?}, request id {:?}, {} attempt(s), {:.1} s",
        ex.http_status,
        ex.stop_reason,
        ex.model_returned,
        ex.request_id,
        ex.tries,
        ex.elapsed.as_secs_f64()
    );
    println!(
        "Tokens: {:?} input, {:?} cache read, {:?} cache write, {:?} output. Cost USD {} (Doc 6 estimates about 0.20).",
        ex.input_tokens(),
        ex.cache_read_tokens(),
        ex.cache_write_tokens(),
        ex.output_tokens(),
        rec.cost_usd
    );
    if let (Ended::Answer { text, .. }, Some(out)) = (&ex.ended, ex.output_tokens()) {
        let answer_body = ai::json::Json::object([
            ("model", ai::json::Json::from(s.model.as_str())),
            (
                "messages",
                ai::json::Json::Array(vec![ai::json::Json::object([
                    ("role", ai::json::Json::from("user")),
                    ("content", ai::json::Json::from(text.as_str())),
                ])]),
            ),
        ]);
        match client.count_tokens(&s, &answer_body).await {
            Ok(n) => println!(
                "The answer is {} characters, about {n} tokens, so about {} output tokens were thinking.",
                text.len(),
                out.saturating_sub(n)
            ),
            Err(e) => println!("Couldn't count the answer's tokens: {e}"),
        }
        println!(
            "The engine's whole run, with the call, took {:.1} s.",
            took.as_secs_f64()
        );
    }
    if matches!(ex.ended, Ended::Truncated) {
        println!(
            "The answer stopped at max_tokens: shorten the explanations or split the morning call before raising the limit (Doc 6's open question)."
        );
    }
    let assigned = e.calls().len();
    if rec.outcome != "OK" {
        return fail(format!(
            "the answer didn't pass the validator as it came back ({}); {assigned} call record(s)",
            rec.outcome
        ));
    }
    if ex.input_tokens().is_none() || ex.request_id.is_none() || rec.cost_usd <= Decimal::ZERO {
        return fail("the call record lacks its tokens, cost or request id");
    }
    let applied = STOCKS
        .iter()
        .filter(|s| {
            e.desk()
                .assignment(&Symbol::new(s).unwrap())
                .is_some_and(|(code, _)| code != ai::catalogue::NO_TRADE)
        })
        .count();
    println!(
        "The answer passed the validator: {applied} of {} stocks got a strategy, the rest NO_TRADE.",
        STOCKS.len()
    );
    if save && let Err(m) = record(&rec, db.as_ref()).await {
        return fail(m);
    }
    println!("PASS");
    ExitCode::SUCCESS
}

fn hex(b: &[u8]) -> String {
    b.iter().take(8).map(|x| format!("{x:02x}")).collect()
}
