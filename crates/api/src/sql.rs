//! The backend on the database, through the service's own login (`app_engine`).

use crate::backend::{
    Backend, BackendError, ChainCheck, IdKind, LimitsSnapshot, LimitsWrite, Res, StoredSet,
    UserRecord, WrittenSet,
};
use crate::types::{Account, AuditEntry, Env, Order};
use chrono::{DateTime, Utc};
use store::{Pool, StoreError, limits, tables, views};
use uuid::Uuid;

pub struct SqlBackend {
    pool: Pool,
}

impl SqlBackend {
    pub fn new(pool: Pool) -> SqlBackend {
        SqlBackend { pool }
    }
}

/// A connection or a timeout is the database being away; anything SQL Server itself refused is a bug.
fn err(e: StoreError) -> BackendError {
    match e {
        StoreError::Db(ref d) if d.code().is_some() => BackendError::Failed(e.to_string()),
        StoreError::Db(_) | StoreError::Io(_) | StoreError::Timeout(_) => {
            BackendError::Unavailable(e.to_string())
        }
        _ => BackendError::Failed(e.to_string()),
    }
}

fn env_from_db(text: &str) -> Res<Env> {
    domain::Env::from_db(text)
        .map(Env::from_domain)
        .ok_or_else(|| {
            BackendError::Failed(format!("unknown environment {text:?} in the database"))
        })
}

fn account_from(a: views::Account) -> Res<Account> {
    Ok(Account {
        account_id: Uuid::from_u128(a.account_id),
        env: env_from_db(&a.env)?,
        name: a.name,
        base_currency: a.base_currency,
        broker_account_code: a.broker_account_code,
        starting_capital: a.starting_capital,
        status: a.status,
        created_utc: a.created_utc,
    })
}

macro_rules! with_conn {
    ($self:ident, $c:ident => $body:expr) => {{
        let mut conn = $self.pool.get().await.map_err(|e| err(e.into()))?;
        let $c: &mut store::Client = &mut conn;
        $body.await.map_err(err)
    }};
}

impl Backend for SqlBackend {
    async fn user(&self) -> Res<Option<UserRecord>> {
        let u = with_conn!(self, c => tables::service_user(c))?;
        Ok(u.map(|u| UserRecord {
            username: u.username,
            password_hash: u.password_hash,
            pin_hash: u.pin_hash,
            pin_locked_until: u.pin_locked_until,
            db_now: u.db_now,
        }))
    }

    async fn sign_in_succeeded(&self, username: &str) -> Res<()> {
        with_conn!(self, c => tables::sign_in_succeeded(c, username))
    }

    async fn sign_in_failed(&self, username: Option<&str>, slowed: bool) -> Res<()> {
        match username {
            Some(u) => with_conn!(self, c => tables::sign_in_failed(c, u, slowed)),
            None => with_conn!(self, c => tables::sign_in_unknown(c, slowed)),
        }
    }

    async fn pin_wrong(
        &self,
        username: &str,
        lock_after: i32,
        lock_minutes: i32,
    ) -> Res<Option<DateTime<Utc>>> {
        with_conn!(self, c => tables::pin_wrong(c, username, lock_after, lock_minutes))
    }

    async fn pin_right(&self, username: &str) -> Res<()> {
        with_conn!(self, c => tables::pin_right(c, username))
    }

    async fn change_password(&self, username: &str, hash: &str) -> Res<()> {
        with_conn!(self, c => tables::change_password(c, username, hash))
    }

    async fn change_pin(&self, username: &str, hash: &str) -> Res<()> {
        with_conn!(self, c => tables::change_pin(c, username, hash))
    }

    async fn latest_reset(&self) -> Res<Option<i64>> {
        with_conn!(self, c => tables::latest_audit_seq(c, "USER_RESET"))
    }

    async fn accounts(&self, env: Env) -> Res<Vec<Account>> {
        let rows = with_conn!(self, c => views::accounts(c, env.domain().as_str()))?;
        rows.into_iter().map(account_from).collect()
    }

    async fn account(&self, env: Env, id: Uuid) -> Res<Option<Account>> {
        let row = with_conn!(self, c => views::account(c, env.domain().as_str(), id.as_u128()))?;
        row.map(account_from).transpose()
    }

    async fn order(&self, env: Env, id: Uuid) -> Res<Option<Order>> {
        let row = with_conn!(self, c => views::intent(c, env.domain().as_str(), id.as_u128()))?;
        row.map(|i| {
            Ok(Order {
                intent_id: Uuid::from_u128(i.intent_id),
                account_id: Uuid::from_u128(i.account_id),
                env: env_from_db(&i.env)?,
                symbol: i.symbol,
                purpose: i.purpose,
                side: i.side,
                qty: i.qty,
                order_type: i.order_type,
                limit_price: i.limit_price,
                stop_price: i.stop_price,
                time_in_force: i.time_in_force,
                reason: i.reason,
                created_utc: i.created_utc,
            })
        })
        .transpose()
    }

    async fn owner(&self, kind: IdKind, id: Uuid) -> Res<Option<Env>> {
        let k = match kind {
            IdKind::Account => views::Kind::Account,
            IdKind::Intent => views::Kind::Intent,
        };
        let env = with_conn!(self, c => views::owner(c, k, id.as_u128()))?;
        env.as_deref().map(env_from_db).transpose()
    }

    async fn audit_page(&self, before: Option<i64>, limit: i64) -> Res<Vec<AuditEntry>> {
        let rows = with_conn!(self, c => views::audit_page(c, before, limit))?;
        rows.into_iter()
            .map(|r| {
                Ok(AuditEntry {
                    seq: r.seq,
                    audit_id: Uuid::from_u128(r.audit_id),
                    occurred_utc: r.occurred_utc,
                    actor: r.actor,
                    action: r.action,
                    env: r.env.as_deref().map(env_from_db).transpose()?,
                    entity_type: r.entity_type,
                    entity_id: r.entity_id.map(Uuid::from_u128),
                    details: r.details_json,
                    row_hash: ops::audit::hex(&r.row_hash),
                })
            })
            .collect()
    }

    async fn limits(&self, env: Env) -> Res<LimitsSnapshot> {
        let snap = with_conn!(self, c => limits::snapshot(c, env.domain().as_str()))?;
        let sets = snap
            .sets
            .into_iter()
            .map(|s| {
                Ok(StoredSet {
                    seq: s.seq,
                    limit_set_id: Uuid::from_u128(s.limit_set_id),
                    account_id: Uuid::from_u128(s.account_id),
                    env: env_from_db(&s.env)?,
                    limits: s.limits,
                    effective_from_utc: s.effective_from_utc,
                    created_utc: s.created_utc,
                    created_by: s.created_by,
                    reason: s.reason,
                })
            })
            .collect::<Res<Vec<_>>>()?;
        Ok(LimitsSnapshot {
            db_now: snap.db_now,
            sets,
        })
    }

    async fn save_limits(&self, w: &LimitsWrite) -> Res<Option<Vec<WrittenSet>>> {
        let details = serde_json::Value::Object(w.details.clone()).to_string();
        let change = limits::Change {
            username: &w.username,
            account_id: w.account_id.as_u128(),
            env: w.env.domain().as_str(),
            expected_effective: w.expected_effective,
            expected_latest: w.expected_latest,
            now: w.now.as_ref(),
            later: w.later.as_ref(),
            reason: w.reason.as_deref(),
            details_json: &details,
        };
        let saved = with_conn!(self, c => limits::save(c, &change))?;
        Ok(saved.map(|rows| {
            rows.into_iter()
                .map(|r| WrittenSet {
                    seq: r.seq,
                    limit_set_id: Uuid::from_u128(r.limit_set_id),
                    effective_from_utc: r.effective_from_utc,
                    created_utc: r.created_utc,
                    waits: r.waits,
                })
                .collect()
        }))
    }

    async fn audit_check(&self) -> Res<ChainCheck> {
        let (first_bad, rows_checked, last_hash) = with_conn!(self, c => tables::audit_check(c))?;
        Ok(ChainCheck {
            first_bad,
            rows_checked,
            last_hash,
        })
    }
}
