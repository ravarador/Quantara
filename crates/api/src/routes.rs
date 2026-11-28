//! The handlers. Each checks its own session, and where Doc 4, 4.3 asks, the PIN, before it does anything.

use crate::auth::{COOKIE, PIN_LOCK_AFTER, PIN_LOCK_MINUTES};
use crate::backend::{Backend, BackendError, IdKind, UserRecord};
use crate::problem::ApiError;
use crate::server::Api;
use crate::types::{
    Account, AuditPage, AuditVerdict, ChangePassword, ChangePin, Env, Health, LoginRequest, Me,
    Order, StatusReport,
};
use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request, State, WebSocketUpgrade};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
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

fn env_of(text: &str) -> Result<Env, ApiError> {
    Env::parse(text).ok_or_else(|| {
        ApiError::validation(
            StatusCode::BAD_REQUEST,
            format!("unknown environment {text:?}: use virtual, paper or live"),
        )
    })
}

fn id_of(text: &str) -> Result<Uuid, ApiError> {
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
async fn missing<B: Backend>(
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
    Json(st.monitor.status())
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
