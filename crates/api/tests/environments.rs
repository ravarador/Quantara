//! Criterion 1's API part (Doc 1; ENV-2): each route under `/api/v1/env/{env}/` reads its own environment only, an
//! unknown environment is a 400, and an account or order of another environment is refused as `ENV_MISMATCH`,
//! never returned.

mod common;
use api::types::{Account, Env, Order};
use axum::http::StatusCode;
use common::*;
use rust_decimal::Decimal;
use uuid::Uuid;

fn account(n: u128, env: Env) -> Account {
    Account {
        account_id: Uuid::from_u128(n),
        env,
        name: format!("{} account", env.as_path()),
        base_currency: "CAD".into(),
        broker_account_code: match env {
            Env::Virtual => None,
            Env::Paper => Some("DU1234567".into()),
            Env::Live => Some("U7654321".into()),
        },
        starting_capital: (env == Env::Virtual).then(|| Decimal::new(2_500_000, 2)),
        status: "ACTIVE".into(),
        created_utc: "2026-11-27T14:30:00Z".parse().unwrap(),
    }
}

fn order(n: u128, account: &Account) -> Order {
    Order {
        intent_id: Uuid::from_u128(n),
        account_id: account.account_id,
        env: account.env,
        symbol: "AAPL".into(),
        purpose: "ENTRY".into(),
        side: "BUY".into(),
        qty: Decimal::new(10, 0),
        order_type: "LMT".into(),
        limit_price: Some(Decimal::new(23_145, 2)),
        stop_price: None,
        time_in_force: "DAY".into(),
        reason: None,
        created_utc: "2026-11-27T14:35:00Z".parse().unwrap(),
    }
}

const V: u128 = 0x1111_1111_1111_4111_8111_1111_1111_1111;
const P: u128 = 0x2222_2222_2222_4222_8222_2222_2222_2222;
const L: u128 = 0x3333_3333_3333_4333_8333_3333_3333_3333;

fn with_accounts() -> (api::Api<api::MemoryBackend>, axum::Router) {
    let (st, b) = setup();
    {
        let mut m = b.0.lock().unwrap();
        for (n, env) in [(V, Env::Virtual), (P, Env::Paper), (L, Env::Live)] {
            let a = account(n, env);
            m.orders.insert(Uuid::from_u128(n + 1), order(n + 1, &a));
            m.accounts.insert(a.account_id, a);
        }
    }
    let app = app(&st);
    (st, app)
}

#[tokio::test]
async fn each_environment_lists_only_its_own_accounts() {
    let (_, app) = with_accounts();
    let c = signed_in(&app).await;
    for (env, id) in [("virtual", V), ("paper", P), ("live", L)] {
        let a = send(
            &app,
            browser("GET", &format!("/api/v1/env/{env}/accounts"), Some(&c), ""),
        )
        .await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        let list: Vec<Account> = serde_json::from_value(a.json.clone()).unwrap();
        assert_eq!(
            list.iter()
                .map(|x| x.account_id.as_u128())
                .collect::<Vec<_>>(),
            [id],
            "{env}"
        );
        assert_eq!(a.json[0]["env"], env);
    }
    let a = send(
        &app,
        browser("GET", "/api/v1/env/virtual/accounts", Some(&c), ""),
    )
    .await;
    assert_eq!(
        a.json[0]["startingCapital"], "25000.00",
        "money is a string: {}",
        a.text
    );
    assert_eq!(
        a.json[0]["accountId"],
        "11111111-1111-4111-8111-111111111111"
    );
}

#[tokio::test]
async fn an_account_or_order_of_another_environment_is_refused_and_never_returned() {
    let (_, app) = with_accounts();
    let c = signed_in(&app).await;
    let ids = [(Env::Virtual, V), (Env::Paper, P), (Env::Live, L)];
    for (route_env, _) in ids {
        for (owner, id) in ids {
            for (what, path_id) in [("accounts", id), ("orders", id + 1)] {
                let path = format!(
                    "/api/v1/env/{}/{what}/{}",
                    route_env.as_path(),
                    Uuid::from_u128(path_id)
                );
                let a = send(&app, browser("GET", &path, Some(&c), "")).await;
                if route_env == owner {
                    assert_eq!(a.status, StatusCode::OK, "{path}: {}", a.text);
                    assert_eq!(a.json["env"], owner.as_path(), "{path}");
                } else {
                    assert!(
                        a.is(StatusCode::CONFLICT, "ENV_MISMATCH"),
                        "{path}: {}",
                        a.text
                    );
                    assert_eq!(
                        a.json["detail"],
                        format!("It belongs to {}", owner.as_path()),
                        "{path}"
                    );
                    assert!(
                        a.json.get("accountId").is_none()
                            && !a.text.contains("DU1234567")
                            && !a.text.contains("U7654321"),
                        "{path} leaked the row: {}",
                        a.text
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn unknown_ids_and_bad_paths() {
    let (_, app) = with_accounts();
    let c = signed_in(&app).await;
    let nobody = Uuid::from_u128(0x4444_4444_4444_4444_8444_4444_4444_4444);
    for path in [
        format!("/api/v1/env/paper/accounts/{nobody}"),
        format!("/api/v1/env/live/orders/{nobody}"),
    ] {
        let a = send(&app, browser("GET", &path, Some(&c), "")).await;
        assert!(
            a.is(StatusCode::NOT_FOUND, "NOT_FOUND"),
            "{path}: {}",
            a.text
        );
    }
    for path in [
        "/api/v1/env/paper/accounts/not-an-id".to_string(),
        "/api/v1/env/paper/accounts/2222222222224222822222222222222".to_string(),
        format!("/api/v1/env/paper/accounts/{{{}}}", Uuid::from_u128(P)),
        format!("/api/v1/env/sandbox/accounts/{}", Uuid::from_u128(P)),
        format!("/api/v1/env/PAPER/orders/{}", Uuid::from_u128(P + 1)),
    ] {
        let a = send(&app, browser("GET", &path, Some(&c), "")).await;
        assert!(
            a.is(StatusCode::BAD_REQUEST, "VALIDATION"),
            "{path}: {}",
            a.text
        );
    }
    // Capital letters in the id are the same id.
    let upper = Uuid::from_u128(P).to_string().to_uppercase();
    let a = send(
        &app,
        browser(
            "GET",
            &format!("/api/v1/env/paper/accounts/{upper}"),
            Some(&c),
            "",
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
}

#[tokio::test]
async fn environment_routes_need_a_session() {
    let (_, app) = with_accounts();
    for path in [
        "/api/v1/env/live/accounts".to_string(),
        format!("/api/v1/env/live/accounts/{}", Uuid::from_u128(L)),
        format!("/api/v1/env/live/orders/{}", Uuid::from_u128(L + 1)),
    ] {
        let a = send(&app, req("GET", &path, HOST, None, None, None, "")).await;
        assert!(a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"), "{path}");
        assert!(!a.text.contains("U7654321"));
    }
}
