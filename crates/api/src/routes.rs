//! The handlers. Each checks its own session, and where Doc 4, 4.3 asks, the PIN, before it does anything.

use crate::auth::{COOKIE, PIN_LOCK_AFTER, PIN_LOCK_MINUTES};
use crate::backend::{
    Backend, BackendError, COOLING_OFF, IdKind, LimitsWrite, StoredSet, TradeQuery, UserRecord,
};
use crate::limits;
use crate::problem::ApiError;
use crate::review;
use crate::server::Api;
use crate::types::{
    Account, AccountLimits, Activity, AuditPage, AuditVerdict, ChangePassword, ChangePin, Env,
    EquityCurve, GroupBy, Health, Journal, LimitSet, LimitValues, LimitsChange, LimitsSaved,
    LimitsView, LoginRequest, Me, Order, Review, StatusReport, TradeFilters, TradeRow,
};
use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request, State, WebSocketUpgrade};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use chrono::NaiveDate;
use ops::passwords;
use ops::secrets::Secret;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

impl From<BackendError> for ApiError {
    fn from(e: BackendError) -> Self {
        match e {
            BackendError::Unavailable(m) => {
                tracing::warn!(event = "API_DB_UNAVAILABLE", detail = %m, "the database didn't answer");
                ApiError::DbUnavailable
            }
            BackendError::Failed(m) => ApiError::internal(m),
        }
    }
}

/// A JSON body: 415 when it isn't JSON, 400 when it doesn't parse, 422 for unknown or missing fields, 413 when
/// too large, each as problem details.
pub struct Body<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Body<T> {
    type Rejection = ApiError;
    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(Body(v)),
            Err(r) => Err(json_refusal(&r)),
        }
    }
}

fn json_refusal(r: &JsonRejection) -> ApiError {
    ApiError::validation(r.status(), r.body_text())
}

/// A request with a live session: the username and the session's cookie value.
pub struct Authed {
    pub username: String,
    pub session: String,
}

fn session_cookie(headers: &HeaderMap) -> Option<String> {
    CookieJar::from_headers(headers)
        .get(COOKIE)
        .map(|c| c.value().to_string())
}

impl<B: Backend> FromRequestParts<Api<B>> for Authed {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, st: &Api<B>) -> Result<Self, ApiError> {
        let session = session_cookie(&parts.headers).ok_or(ApiError::AuthRequired)?;
        let username = st.sessions.touch(&session).ok_or(ApiError::AuthRequired)?;
        Ok(Authed { username, session })
    }
}

/// A request with a live session that isn't activity. Every page's header asks for the alerts every few seconds,
/// and that mustn't keep a dashboard left open signed in past its 2 idle hours (Doc 10, 10.6), the same as the
/// WebSocket's pings.
pub struct Watching {
    pub username: String,
}

impl<B: Backend> FromRequestParts<Api<B>> for Watching {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, st: &Api<B>) -> Result<Self, ApiError> {
        let session = session_cookie(&parts.headers).ok_or(ApiError::AuthRequired)?;
        let username = st.sessions.peek(&session).ok_or(ApiError::AuthRequired)?;
        Ok(Watching { username })
    }
}

pub(crate) fn env_of(text: &str) -> Result<Env, ApiError> {
    Env::parse(text).ok_or_else(|| {
        ApiError::validation(
            StatusCode::BAD_REQUEST,
            format!("unknown environment {text:?}: use virtual, paper or live"),
        )
    })
}

pub(crate) fn id_of(text: &str) -> Result<Uuid, ApiError> {
    match Uuid::try_parse(text) {
        Ok(id) if text.len() == 36 => Ok(id),
        _ => Err(ApiError::validation(
            StatusCode::BAD_REQUEST,
            format!("{text:?} is not an id: expected 8-4-4-4-12 hexadecimal digits"),
        )),
    }
}

/// Argon2id takes about a fifth of a second, so it runs on Tokio's blocking pool (Doc 2).
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(ApiError::internal)
}

async fn verify(secret: String, phc: String) -> Result<bool, ApiError> {
    blocking(move || passwords::verify(&Secret::new(secret), &phc)).await
}

pub async fn health() -> Json<Health> {
    Json(Health {
        status: "up".into(),
    })
}

/// Checks the username and password and sets the session cookie. Sign-ins slowed by too many wrong ones are refused
/// before the password is checked (Doc 4, 4.8).
pub async fn login<B: Backend>(
    State(st): State<Api<B>>,
    jar: CookieJar,
    Body(req): Body<LoginRequest>,
) -> Result<Response, ApiError> {
    let now = tokio::time::Instant::now();
    if let Err(wait) = st.sign_ins.lock().unwrap().check(now) {
        return Err(ApiError::RateLimited {
            retry_after_secs: wait.as_secs().max(1),
        });
    }
    let user = st.backend.user().await?;
    let typed = req.username.trim().to_string();
    let (known, right) = match &user {
        // The password is checked even for a wrong username, so the answer takes as long either way.
        Some(u) => {
            let ok = verify(req.password, u.password_hash.clone()).await?;
            let known = u.username == typed;
            (known, known && ok)
        }
        None => (false, false),
    };
    if !right {
        let slowed = st.sign_ins.lock().unwrap().failed(now);
        let who = user.as_ref().filter(|_| known).map(|u| u.username.as_str());
        st.backend.sign_in_failed(who, slowed).await?;
        if slowed {
            tracing::warn!(
                event = "SIGN_IN_SLOWED",
                "too many wrong sign-ins: sign-ins are slowed"
            );
            st.alerts.event(
                "security.sign_in_slowed",
                None,
                "Too many wrong sign-ins in a row, so sign-ins are slowed down for a while.",
            );
        }
        return Err(ApiError::LoginFailed);
    }
    let u = user.expect("a right password has a user");
    st.sign_ins.lock().unwrap().succeeded();
    st.backend.sign_in_succeeded(&u.username).await?;
    let session = st.sessions.create(&u.username);
    let cookie = Cookie::build((COOKIE, session))
        .http_only(true)
        .same_site(SameSite::Strict)
        .path("/")
        .build();
    let me = Me {
        username: u.username.clone(),
        pin_locked_until_utc: u.pin_locked(),
    };
    Ok((jar.add(cookie), Json(me)).into_response())
}

pub async fn logout<B: Backend>(State(st): State<Api<B>>, jar: CookieJar, a: Authed) -> Response {
    st.sessions.end(&a.session);
    (
        jar.remove(Cookie::build(COOKIE).path("/")),
        StatusCode::NO_CONTENT,
    )
        .into_response()
}

pub async fn me<B: Backend>(State(st): State<Api<B>>, a: Authed) -> Result<Json<Me>, ApiError> {
    let u = current_user(&st, &a).await?;
    Ok(Json(Me {
        username: u.username.clone(),
        pin_locked_until_utc: u.pin_locked(),
    }))
}

/// The user as the database has it now. A session whose user is gone ends.
async fn current_user<B: Backend>(st: &Api<B>, a: &Authed) -> Result<UserRecord, ApiError> {
    match st.backend.user().await? {
        Some(u) if u.username == a.username => Ok(u),
        _ => {
            st.sessions.end(&a.session);
            Err(ApiError::AuthRequired)
        }
    }
}

/// The PIN step-up (Doc 4, 4.3): locked PIN actions are refused before the PIN is looked at; a wrong PIN counts
/// towards the lockout, and the fifth in a row starts it.
pub async fn require_pin<B: Backend>(
    st: &Api<B>,
    a: &Authed,
    pin: Option<String>,
) -> Result<UserRecord, ApiError> {
    let u = current_user(st, a).await?;
    if let Some(until) = u.pin_locked() {
        return Err(ApiError::PinLocked { until });
    }
    let pin = pin.ok_or(ApiError::PinRequired)?;
    if verify(pin, u.pin_hash.clone()).await? {
        st.backend.pin_right(&u.username).await?;
        return Ok(u);
    }
    match st
        .backend
        .pin_wrong(&u.username, PIN_LOCK_AFTER, PIN_LOCK_MINUTES)
        .await?
    {
        Some(until) => {
            tracing::warn!(event = "PIN_LOCKED", until = %until, "5 wrong PINs: PIN actions locked");
            st.alerts.event(
                "security.pin_locked",
                None,
                &format!(
                    "{PIN_LOCK_AFTER} wrong PINs in a row, so PIN actions are locked for {PIN_LOCK_MINUTES} minutes."
                ),
            );
            Err(ApiError::PinLocked { until })
        }
        None => Err(ApiError::PinInvalid),
    }
}

fn rule(e: passwords::PasswordError) -> ApiError {
    match e {
        passwords::PasswordError::Rule(m) => {
            ApiError::validation(StatusCode::UNPROCESSABLE_ENTITY, m)
        }
        passwords::PasswordError::Hash(m) => ApiError::internal(m),
    }
}

/// A new password, with the PIN. Every other session ends; this one stays.
pub async fn change_password<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<ChangePassword>,
) -> Result<StatusCode, ApiError> {
    let u = require_pin(&st, &a, req.pin).await?;
    let pin_hash = u.pin_hash.clone();
    let hash = blocking(move || {
        let p = Secret::new(req.new_password);
        passwords::check_password(&p)?;
        // The PIN must still differ from the password, checked against the PIN's hash.
        if passwords::verify(&p, &pin_hash) {
            return Err(passwords::PasswordError::Rule(
                "The password must be different from the PIN.".into(),
            ));
        }
        passwords::hash(&p)
    })
    .await?
    .map_err(rule)?;
    st.backend.change_password(&u.username, &hash).await?;
    st.sessions.end_others(&a.session);
    Ok(StatusCode::NO_CONTENT)
}

/// A new PIN, with the current one.
pub async fn change_pin<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<ChangePin>,
) -> Result<StatusCode, ApiError> {
    let u = require_pin(&st, &a, req.pin).await?;
    let password_hash = u.password_hash.clone();
    let hash = blocking(move || {
        let p = Secret::new(req.new_pin);
        passwords::check_pin(&p)?;
        passwords::check_pin_differs_from_hash(&p, &password_hash)?;
        passwords::hash(&p)
    })
    .await?
    .map_err(rule)?;
    st.backend.change_pin(&u.username, &hash).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The answer for an id the route's environment doesn't have: `ENV_MISMATCH` when another environment has it
/// (ENV-2), else `NOT_FOUND`.
pub(crate) async fn missing<B: Backend>(
    st: &Api<B>,
    env: Env,
    kind: IdKind,
    id: Uuid,
    what: &'static str,
) -> ApiError {
    match st.backend.owner(kind, id).await {
        Ok(Some(owner)) if owner != env => {
            tracing::warn!(event = "ENV_MISMATCH", env = env.as_path(), owner = owner.as_path(), what, id = %id,
                "a request named another environment's id");
            ApiError::EnvMismatch { what, owner }
        }
        Ok(_) => ApiError::NotFound(what),
        Err(e) => e.into(),
    }
}

pub async fn accounts<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
) -> Result<Json<Vec<Account>>, ApiError> {
    let env = env_of(&env)?;
    Ok(Json(st.backend.accounts(env).await?))
}

pub async fn account<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path((env, id)): Path<(String, String)>,
) -> Result<Json<Account>, ApiError> {
    let (env, id) = (env_of(&env)?, id_of(&id)?);
    match st.backend.account(env, id).await? {
        Some(a) if a.env == env => Ok(Json(a)),
        Some(_) => Err(ApiError::internal(
            "the backend returned another environment's account",
        )),
        None => Err(missing(&st, env, IdKind::Account, id, "account").await),
    }
}

pub async fn order<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path((env, id)): Path<(String, String)>,
) -> Result<Json<Order>, ApiError> {
    let (env, id) = (env_of(&env)?, id_of(&id)?);
    match st.backend.order(env, id).await? {
        Some(o) if o.env == env => Ok(Json(o)),
        Some(_) => Err(ApiError::internal(
            "the backend returned another environment's order",
        )),
        None => Err(missing(&st, env, IdKind::Intent, id, "order").await),
    }
}

/// Upgrades are GETs, which the CSRF layer always lets through, so the handler checks the Origin itself.
pub async fn ws<B: Backend>(
    State(st): State<Api<B>>,
    headers: HeaderMap,
    a: Authed,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|o| o.to_str().ok())
        .unwrap_or("");
    if !st.config.allowed_origins().iter().any(|o| o == origin) {
        return Err(ApiError::OriginRejected);
    }
    let (hub, sessions) = (st.hub.clone(), st.sessions.clone());
    Ok(upgrade
        .max_message_size(crate::ws::MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| crate::ws::run(socket, hub, sessions, a.session)))
}

/// `GET /api/v1/status`: the health board as of now. It reads only the service's memory, so it still answers, and
/// shows the database as down, while the database is away.
pub async fn status<B: Backend>(State(st): State<Api<B>>, _a: Authed) -> Json<StatusReport> {
    let mut r = st.monitor.status();
    crate::halts::close_gates(&mut r, &st.halts.current());
    crate::arming::close_gate(&mut r, st.arming.is_armed(st.arming.now()));
    r.heartbeat = st.heartbeat.view();
    r.backup_copy = st.backups.view();
    r.backup_monitor = st.backups.monitor_view();
    Json(r)
}

/// How many audit rows a page holds when the request doesn't say, and at most.
pub const AUDIT_PAGE: i64 = 100;
pub const AUDIT_PAGE_MAX: i64 = 500;

/// `?limit=&before=`. Other parameters are ignored.
#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    limit: Option<String>,
    before: Option<String>,
}

fn positive(name: &str, text: &str, max: i64) -> Result<i64, ApiError> {
    match text.parse::<i64>() {
        Ok(n) if (1..=max).contains(&n) => Ok(n),
        _ => Err(ApiError::validation(
            StatusCode::BAD_REQUEST,
            format!("{name} must be a whole number from 1 to {max}, not {text:?}"),
        )),
    }
}

/// `GET /api/v1/audit`: the newest rows first, a page at a time (Doc 4, 4.1's cursor pagination on `Seq`).
pub async fn audit<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    q: Result<Query<AuditQuery>, QueryRejection>,
) -> Result<Json<AuditPage>, ApiError> {
    let Query(q) = q.map_err(|e| ApiError::validation(StatusCode::BAD_REQUEST, e.body_text()))?;
    let limit = match q.limit.as_deref() {
        None => AUDIT_PAGE,
        Some(t) => positive("limit", t, AUDIT_PAGE_MAX)?,
    };
    let before = q
        .before
        .as_deref()
        .map(|t| positive("before", t, i64::MAX))
        .transpose()?;
    // One more than asked, to know whether an older page exists.
    let mut rows = st.backend.audit_page(before, limit + 1).await?;
    let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let next_cursor = if more {
        rows.last().map(|r| r.seq.to_string())
    } else {
        None
    };
    Ok(Json(AuditPage { rows, next_cursor }))
}

/// `POST /api/v1/audit/verify`: runs `ops.usp_VerifyAuditChain` now (Doc 10, 10.4). It changes nothing.
pub async fn audit_verify<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
) -> Result<Json<AuditVerdict>, ApiError> {
    let c = st.backend.audit_check().await?;
    if let Some(seq) = c.first_bad {
        tracing::error!(
            event = "AUDIT_CHAIN_BROKEN",
            first_bad_seq = seq,
            rows_checked = c.rows_checked,
            "the audit chain check found a row whose hashes don't match"
        );
    }
    Ok(Json(AuditVerdict {
        first_bad_seq: c.first_bad,
        rows_checked: c.rows_checked,
        last_hash: c.last_hash.map(|h| ops::audit::hex(&h)),
        checked_utc: chrono::Utc::now(),
    }))
}

fn limit_set(s: &StoredSet) -> LimitSet {
    LimitSet {
        limit_set_id: s.limit_set_id,
        values: LimitValues::from(&s.limits),
        effective_from_utc: s.effective_from_utc,
        created_utc: s.created_utc,
        created_by: s.created_by.clone(),
        reason: s.reason.clone(),
    }
}

/// `GET /api/v1/env/{env}/limits`: each account's limits in effect, and any set waiting to start (Doc 4, 4.4).
pub async fn limits<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
) -> Result<Json<LimitsView>, ApiError> {
    let env = env_of(&env)?;
    let accounts = st.backend.accounts(env).await?;
    let snap = st.backend.limits(env).await?;
    if let Some(s) = snap.sets.iter().find(|s| s.env != env) {
        return Err(ApiError::internal(format!(
            "the backend returned limit set {} of another environment",
            s.limit_set_id
        )));
    }
    let accounts = accounts
        .iter()
        .map(|a| {
            let (effective, waiting) = snap.of(a.account_id);
            AccountLimits {
                account_id: a.account_id,
                account_name: a.name.clone(),
                effective: effective.map(limit_set),
                pending: waiting.into_iter().map(limit_set).collect(),
                defaults: match effective {
                    None => limits::defaults(env, a.starting_capital),
                    Some(_) => None,
                },
            }
        })
        .collect();
    Ok(Json(LimitsView {
        env,
        db_now_utc: snap.db_now,
        cooling_off_ms: match env {
            Env::Virtual => 0,
            Env::Paper | Env::Live => COOLING_OFF.num_milliseconds(),
        },
        fields: limits::fields(),
        accounts,
    }))
}

/// The longest reason a change keeps (`trd.RiskLimitSet.Reason`).
pub const REASON_MAX: usize = 400;
/// How many times a change is worked out again when the limits move while it is saved.
const SAVE_ATTEMPTS: usize = 3;

/// `POST /api/v1/env/{env}/limits`: 200 when the change applies now, 202 when some of it waits for the cooling-off
/// (Doc 4, 4.4; Doc 7, 7.7). The PIN is asked only when the change raises a Paper or Live limit, or is an account's
/// first set there; lowering needs none, so it still works while PIN actions are locked.
pub async fn change_limits<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Path(env): Path<String>,
    Body(req): Body<LimitsChange>,
) -> Result<Response, ApiError> {
    let env = env_of(&env)?;
    let account = match st.backend.account(env, req.account_id).await? {
        Some(acc) if acc.env == env => acc,
        Some(_) => {
            return Err(ApiError::internal(
                "the backend returned another environment's account",
            ));
        }
        None => return Err(missing(&st, env, IdKind::Account, req.account_id, "account").await),
    };
    let reason = req
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_string);
    if reason
        .as_ref()
        .is_some_and(|r| r.chars().count() > REASON_MAX)
    {
        return Err(ApiError::fields(
            format!("The reason can be at most {REASON_MAX} characters."),
            vec!["reason".into()],
        ));
    }
    let mut pin = req.pin;
    let mut pin_checked = false;
    for _ in 0..SAVE_ATTEMPTS {
        let snap = st.backend.limits(env).await?;
        let (effective, waiting) = snap.of(account.account_id);
        let base = effective.map(|s| &s.limits);
        let new = limits::apply(base, &req.changes)
            .map_err(|r| ApiError::fields(format!("{}.", r.problems.join(". ")), r.fields))?;
        if let Err(problems) = new.validate() {
            return Err(ApiError::internal(format!(
                "the limits table let through what risk::Limits::validate refuses: {problems:?}"
            )));
        }
        let plan = limits::plan(env, base, new, !waiting.is_empty()).map_err(|_| {
            ApiError::fields(
                "Nothing to change: these are the limits in effect already.",
                Vec::new(),
            )
        })?;
        if plan.needs_pin && !pin_checked {
            require_pin(&st, &a, pin.take()).await?;
            pin_checked = true;
        }
        let changes: serde_json::Map<String, serde_json::Value> = plan
            .changes
            .iter()
            .map(|(key, was, is)| {
                (
                    (*key).to_string(),
                    serde_json::json!({ "from": was.json(), "to": is.json() }),
                )
            })
            .collect();
        let details = serde_json::json!({
            "username": a.username,
            "via": "dashboard",
            "accountId": account.account_id,
            "first": plan.first,
            "changes": changes,
            "tightened": plan.tightened,
            "loosened": plan.loosened,
            "coolingOff": plan.later.is_some(),
            "replacedPending": !waiting.is_empty(),
            "reason": reason,
        });
        let serde_json::Value::Object(details) = details else {
            unreachable!("json! of an object is an object")
        };
        let write = LimitsWrite {
            username: a.username.clone(),
            env,
            account_id: account.account_id,
            expected_effective: effective.map(|s| s.seq),
            expected_latest: effective.iter().chain(&waiting).map(|s| s.seq).max(),
            now: plan.now.clone(),
            later: plan.later.clone(),
            reason: reason.clone(),
            details,
        };
        let Some(written) = st.backend.save_limits(&write).await? else {
            continue;
        };
        let sets: Vec<LimitSet> = written
            .iter()
            .map(|w| {
                let l = if w.waits { &plan.later } else { &plan.now };
                l.as_ref().map(|l| LimitSet {
                    limit_set_id: w.limit_set_id,
                    values: LimitValues::from(l),
                    effective_from_utc: w.effective_from_utc,
                    created_utc: w.created_utc,
                    created_by: a.username.clone(),
                    reason: reason.clone(),
                })
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| ApiError::internal("the backend wrote a set the change didn't have"))?;
        let cooling_off = written.iter().any(|w| w.waits);
        let effective_from_utc = written
            .iter()
            .map(|w| w.effective_from_utc)
            .max()
            .ok_or_else(|| ApiError::internal("the backend wrote no set"))?;
        tracing::info!(event = "LIMITS_CHANGED", env = env.as_path(), account = %account.account_id,
            tightened = ?plan.tightened, loosened = ?plan.loosened, cooling_off, effective_from = %effective_from_utc,
            "risk limits changed");
        let status = if cooling_off {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        };
        let saved = LimitsSaved {
            account_id: account.account_id,
            sets,
            tightened: plan.tightened.iter().map(|k| (*k).to_string()).collect(),
            loosened: plan.loosened.iter().map(|k| (*k).to_string()).collect(),
            cooling_off,
            effective_from_utc,
            replaced_pending: !waiting.is_empty(),
        };
        return Ok((status, Json(saved)).into_response());
    }
    Err(ApiError::internal(
        "the limits kept changing while this change was saved",
    ))
}

/// The most closed trades one answer covers. Totals are never worked out on part of what matches: more than this
/// is refused, and the page asks for a shorter range of dates.
pub const MAX_TRADES: usize = 20_000;

/// `?from=&to=&strategy=&symbol=` for the journal, the review and the export, and `groupBy` for the review. Empty
/// values count as left out, as a form sends them; other parameters are ignored.
#[derive(Debug, Default, Deserialize)]
pub struct TradesQuery {
    from: Option<String>,
    to: Option<String>,
    strategy: Option<String>,
    symbol: Option<String>,
    #[serde(rename = "groupBy")]
    group_by: Option<String>,
}

pub(crate) fn bad_query(name: &str, detail: String) -> ApiError {
    ApiError::Validation {
        status: StatusCode::BAD_REQUEST,
        detail,
        fields: vec![name.to_string()],
    }
}

pub(crate) fn given(v: Option<&String>) -> Option<&str> {
    v.map(|s| s.trim()).filter(|s| !s.is_empty())
}

pub(crate) fn date_of(name: &str, v: Option<&String>) -> Result<Option<NaiveDate>, ApiError> {
    let Some(text) = given(v) else {
        return Ok(None);
    };
    match NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        Ok(d) if text.len() == 10 => Ok(Some(d)),
        _ => Err(bad_query(
            name,
            format!("{name} must be a date such as 2026-11-27, not {text:?}"),
        )),
    }
}

/// A strategy's code or a symbol: capitals, digits and `_`, `.`, `-`, as `ref.Strategy` and `ref.Instrument` keep
/// them. Lower case is taken and raised.
pub(crate) fn code_of(
    name: &str,
    v: Option<&String>,
    max: usize,
) -> Result<Option<String>, ApiError> {
    let Some(text) = given(v) else {
        return Ok(None);
    };
    let up = text.to_ascii_uppercase();
    let ok = up.len() <= max
        && up
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'));
    if ok {
        Ok(Some(up))
    } else {
        Err(bad_query(
            name,
            format!("{name} must be up to {max} letters, digits, '_', '.' or '-', not {text:?}"),
        ))
    }
}

/// `from` and `to`, both included; `from` may not come after `to`.
fn date_range(q: &TradesQuery) -> Result<(Option<NaiveDate>, Option<NaiveDate>), ApiError> {
    let (from, to) = (
        date_of("from", q.from.as_ref())?,
        date_of("to", q.to.as_ref())?,
    );
    if let (Some(f), Some(t)) = (from, to)
        && f > t
    {
        return Err(ApiError::Validation {
            status: StatusCode::BAD_REQUEST,
            detail: format!("from ({f}) is after to ({t})"),
            fields: vec!["from".into(), "to".into()],
        });
    }
    Ok((from, to))
}

fn trade_filters(q: &TradesQuery) -> Result<TradeFilters, ApiError> {
    let (from, to) = date_range(q)?;
    Ok(TradeFilters {
        from,
        to,
        strategy: code_of("strategy", q.strategy.as_ref(), 32)?,
        symbol: code_of("symbol", q.symbol.as_ref(), 16)?,
    })
}

fn query_of(q: Result<Query<TradesQuery>, QueryRejection>) -> Result<TradesQuery, ApiError> {
    q.map(|Query(q)| q)
        .map_err(|e| ApiError::validation(StatusCode::BAD_REQUEST, e.body_text()))
}

/// The environment's closed trades the filters keep, in the journal's order, as the journal shows them.
async fn journal_rows<B: Backend>(
    st: &Api<B>,
    env: Env,
    f: &TradeFilters,
) -> Result<Vec<TradeRow>, ApiError> {
    let (closed_from, closed_before) = review::bounds(f.from, f.to);
    let q = TradeQuery {
        closed_from,
        closed_before,
        strategy: f.strategy.clone(),
        symbol: f.symbol.clone(),
        limit: i64::try_from(MAX_TRADES + 1).unwrap_or(i64::MAX),
    };
    let mut trades = st.backend.trades(env, &q).await?;
    if let Some(t) = trades.iter().find(|t| t.env != env) {
        return Err(ApiError::internal(format!(
            "the backend returned trade {} of another environment",
            t.trade_id
        )));
    }
    if trades.len() > MAX_TRADES {
        return Err(ApiError::Validation {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            detail: format!(
                "More than {MAX_TRADES} trades match. Choose a shorter range of dates."
            ),
            fields: vec!["from".into(), "to".into()],
        });
    }
    review::sort(&mut trades);
    Ok(trades.iter().map(review::row).collect())
}

/// `GET /api/v1/env/{env}/trades`: the journal (JRN-1), every closed trade the filters keep with their totals.
pub async fn trades<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
    q: Result<Query<TradesQuery>, QueryRejection>,
) -> Result<Json<Journal>, ApiError> {
    let env = env_of(&env)?;
    let filters = trade_filters(&query_of(q)?)?;
    let rows = journal_rows(&st, env, &filters).await?;
    Ok(Json(Journal {
        env,
        totals: review::totals(&rows),
        filters,
        trades: rows,
    }))
}

/// How far back the overview looks for a stock's newest assignment: a week covers a long weekend, and a stock
/// nobody has assigned since then isn't one the engine still holds an assignment for.
pub const ASSIGNMENT_DAYS: i64 = 7;

/// The assignment that leaves a stock alone, as the engine's audit rows spell it.
pub const NO_TRADE: &str = "NO_TRADE";

/// `GET /api/v1/env/{env}/activity`: what the bot is doing now, the trades still open and each stock's newest
/// assignment. The stocks with a strategy come first, then the ones left alone.
pub async fn activity<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
) -> Result<Json<Activity>, ApiError> {
    let env = env_of(&env)?;
    let since_utc = chrono::Utc::now() - chrono::Duration::days(ASSIGNMENT_DAYS);
    let open_trades = st.backend.open_trades(env).await?;
    let mut assignments = st.backend.assignments(env, since_utc).await?;
    assignments.sort_by(|a, b| {
        (a.strategy == NO_TRADE, &a.symbol).cmp(&(b.strategy == NO_TRADE, &b.symbol))
    });
    Ok(Json(Activity {
        env,
        open_trades,
        since_utc,
        assignments,
    }))
}

fn group_by_of(v: Option<&String>) -> Result<GroupBy, ApiError> {
    match given(v) {
        None | Some("strategy") => Ok(GroupBy::Strategy),
        Some("stock") => Ok(GroupBy::Stock),
        Some("regime") => Ok(GroupBy::Regime),
        Some("weekday") => Ok(GroupBy::Weekday),
        Some("overnight") => Ok(GroupBy::Overnight),
        Some(other) => Err(bad_query(
            "groupBy",
            format!("groupBy must be strategy, stock, regime, weekday or overnight, not {other:?}"),
        )),
    }
}

/// `GET /api/v1/env/{env}/performance`: the review (JRN-2, JRN-3) of the same trades the journal shows for the same
/// filters, grouped by strategy unless `groupBy` says otherwise. Its totals are the journal's (criterion 10).
pub async fn performance<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
    q: Result<Query<TradesQuery>, QueryRejection>,
) -> Result<Json<Review>, ApiError> {
    let env = env_of(&env)?;
    let q = query_of(q)?;
    let filters = trade_filters(&q)?;
    let group_by = group_by_of(q.group_by.as_ref())?;
    let rows = journal_rows(&st, env, &filters).await?;
    let (total, groups, daily) = review::review(&rows, group_by);
    Ok(Json(Review {
        env,
        filters,
        group_by,
        total,
        groups,
        daily,
    }))
}

/// `GET /api/v1/env/{env}/equity-curve?from=&to=`: each account's daily equity, trading P&L and FX P&L in CAD. It
/// is the whole account's, so the strategy and symbol filters don't apply to it.
pub async fn equity_curve<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
    q: Result<Query<TradesQuery>, QueryRejection>,
) -> Result<Json<EquityCurve>, ApiError> {
    let env = env_of(&env)?;
    let (from, to) = date_range(&query_of(q)?)?;
    let days = st.backend.days(env, from, to).await?;
    if let Some(d) = days.iter().find(|d| d.env != env) {
        return Err(ApiError::internal(format!(
            "the backend returned a day of account {} of another environment",
            d.account_id
        )));
    }
    Ok(Json(EquityCurve {
        env,
        from,
        to,
        simulated: env == Env::Virtual,
        accounts: review::equity(&days),
    }))
}

/// `GET /api/v1/env/{env}/trades.csv`: the journal's trades for the same filters, for your own analysis or your
/// accountant (JRN-4). Its totals are the journal's.
pub async fn trades_csv<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
    q: Result<Query<TradesQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let env = env_of(&env)?;
    let filters = trade_filters(&query_of(q)?)?;
    let rows = journal_rows(&st, env, &filters).await?;
    let span =
        |d: Option<NaiveDate>, open: &str| d.map_or_else(|| open.to_string(), |d| d.to_string());
    let name = format!(
        "trades-{}-{}-to-{}.csv",
        env.as_path(),
        span(filters.from, "start"),
        span(filters.to, "now")
    );
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        review::csv(env, &rows),
    )
        .into_response())
}
