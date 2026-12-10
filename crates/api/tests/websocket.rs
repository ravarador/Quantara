//! The WebSocket (Doc 4, 4.5) over a real socket: the hello, increasing seq, quotes only for subscribed symbols and
//! at most 4 a second each with the newest kept, ping and pong, a connection that falls behind closed with 1013,
//! and signing out closing the socket with 1008.

mod common;
use api::types::{Env, WsType};
use api::ws::Event;
use common::*;
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio_tungstenite::tungstenite::{
    Message, client::IntoClientRequest, http::HeaderValue, protocol::frame::coding::CloseCode,
};

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn open(st: &api::Api<api::MemoryBackend>) -> (Socket, String, axum::Router) {
    let app = app(st);
    let c = signed_in(&app).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, app.clone()).into_future());
    let mut r = format!("ws://{addr}/api/v1/ws")
        .into_client_request()
        .unwrap();
    r.headers_mut()
        .insert("host", HeaderValue::from_static(HOST));
    r.headers_mut()
        .insert("origin", HeaderValue::from_static(ORIGIN));
    r.headers_mut()
        .insert("cookie", HeaderValue::from_str(&c).unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(r).await.unwrap();
    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"], "hello");
    (ws, c, app)
}

async fn next_json(ws: &mut Socket) -> serde_json::Value {
    loop {
        let m = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("a message")
            .unwrap()
            .unwrap();
        match m {
            Message::Text(t) => return serde_json::from_str(t.as_str()).unwrap(),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("expected text, got {other:?}"),
        }
    }
}

/// Waits until the server has seen and acted on everything sent so far, by a ping round trip.
async fn sync(ws: &mut Socket) -> serde_json::Value {
    ws.send(Message::Text(r#"{"op":"ping"}"#.into()))
        .await
        .unwrap();
    let pong = next_json(ws).await;
    assert_eq!(pong["type"], "pong", "{pong}");
    pong
}

fn quote(sym: &str, bid: &str) -> Event {
    Event {
        kind: WsType::Quote,
        env: None,
        symbol: Some(sym.into()),
        data: serde_json::json!({ "symbol": sym, "bid": bid }),
    }
}

#[tokio::test]
async fn events_arrive_in_order_and_quotes_only_for_subscribed_symbols() {
    let (st, _) = setup();
    let (mut ws, _, _) = open(&st).await;
    ws.send(Message::Text(
        r#"{"op":"subscribe","symbols":["AAPL","MSFT"]}"#.into(),
    ))
    .await
    .unwrap();
    assert_eq!(sync(&mut ws).await["seq"], 1);
    st.hub.publish(quote("NVDA", "180.00"));
    st.hub.publish(quote("AAPL", "231.40"));
    st.hub.publish(Event {
        kind: WsType::Fill,
        env: Some(Env::Virtual),
        symbol: Some("NVDA".into()),
        data: serde_json::json!({ "qty": "5" }),
    });
    let q = next_json(&mut ws).await;
    assert_eq!(
        (
            q["type"].as_str(),
            q["seq"].as_u64(),
            q["data"]["symbol"].as_str()
        ),
        (Some("quote"), Some(2), Some("AAPL")),
        "{q}"
    );
    let f = next_json(&mut ws).await;
    assert_eq!(
        (f["type"].as_str(), f["seq"].as_u64(), f["env"].as_str()),
        (Some("fill"), Some(3), Some("virtual")),
        "fills go to everyone: {f}"
    );
    assert!(f["ts"].as_str().unwrap().ends_with('Z'));

    ws.send(Message::Text(
        r#"{"op":"unsubscribe","symbols":["AAPL"]}"#.into(),
    ))
    .await
    .unwrap();
    sync(&mut ws).await;
    st.hub.publish(quote("AAPL", "231.50"));
    st.hub.publish(quote("MSFT", "420.10"));
    let q = next_json(&mut ws).await;
    assert_eq!(q["data"]["symbol"], "MSFT", "{q}");
}

#[tokio::test]
async fn quotes_go_at_most_4_a_second_per_symbol_and_the_newest_one_wins() {
    let (st, _) = setup();
    let (mut ws, _, _) = open(&st).await;
    ws.send(Message::Text(
        r#"{"op":"subscribe","symbols":["AAPL"]}"#.into(),
    ))
    .await
    .unwrap();
    sync(&mut ws).await;
    let t0 = tokio::time::Instant::now();
    for i in 0..20 {
        st.hub.publish(quote("AAPL", &format!("231.{i:02}")));
    }
    let first = next_json(&mut ws).await;
    assert_eq!(first["data"]["bid"], "231.00");
    let second = next_json(&mut ws).await;
    assert_eq!(
        second["data"]["bid"], "231.19",
        "only the newest waiting quote goes: {second}"
    );
    assert!(
        t0.elapsed() >= Duration::from_millis(240),
        "{:?}",
        t0.elapsed()
    );
    assert_eq!(second["seq"].as_u64(), first["seq"].as_u64().map(|s| s + 1));
    // Nothing else was queued.
    let pong = sync(&mut ws).await;
    assert_eq!(pong["seq"].as_u64(), second["seq"].as_u64().map(|s| s + 1));
}

#[tokio::test]
async fn a_connection_that_falls_256_messages_behind_is_closed_with_1013() {
    let (st, _) = setup();
    let (mut ws, _, _) = open(&st).await;
    sync(&mut ws).await;
    // The connection's task can't read while this test publishes without yielding.
    for i in 0..1000 {
        st.hub.publish(Event {
            kind: WsType::Alert,
            env: None,
            symbol: None,
            data: serde_json::json!({ "n": i }),
        });
    }
    let mut seen = 0;
    loop {
        match tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("a message or a close")
        {
            Some(Ok(Message::Text(_))) => seen += 1,
            Some(Ok(Message::Close(Some(f)))) => {
                assert_eq!(f.code, CloseCode::Again, "1013");
                break;
            }
            other => panic!("expected a 1013 close, got {other:?}"),
        }
    }
    assert!(seen < 1000, "{seen}");
}

#[tokio::test]
async fn bad_client_messages_get_an_error_and_the_socket_stays_open() {
    let (st, _) = setup();
    let (mut ws, _, _) = open(&st).await;
    for bad in [
        r#"{"op":"buy","symbol":"AAPL"}"#,
        "not json",
        r#"{"op":"subscribe"}"#,
    ] {
        ws.send(Message::Text(bad.into())).await.unwrap();
        let e = next_json(&mut ws).await;
        assert_eq!(e["type"], "error", "{bad}: {e}");
    }
    sync(&mut ws).await;
}

#[tokio::test]
async fn signing_out_closes_the_socket_with_1008() {
    let (st, _) = setup();
    let (mut ws, c, app) = open(&st).await;
    let a = send(&app, browser("POST", "/api/v1/auth/logout", Some(&c), "")).await;
    assert_eq!(a.status, axum::http::StatusCode::NO_CONTENT);
    match tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
    {
        Some(Ok(Message::Close(Some(f)))) => assert_eq!(f.code, CloseCode::Policy),
        other => panic!("expected a 1008 close, got {other:?}"),
    }
}

#[tokio::test]
async fn another_session_signing_out_leaves_this_socket_open() {
    let (st, _) = setup();
    let (mut ws, _, app) = open(&st).await;
    let other = signed_in(&app).await;
    send(
        &app,
        browser("POST", "/api/v1/auth/logout", Some(&other), ""),
    )
    .await;
    sync(&mut ws).await;
}

#[tokio::test]
async fn a_price_and_a_bar_from_the_market_data_reach_only_the_pages_following_the_symbol() {
    let (st, _) = setup();
    let (mut ws, _, _) = open(&st).await;
    ws.send(Message::Text(
        r#"{"op":"subscribe","symbols":["AAPL"]}"#.into(),
    ))
    .await
    .unwrap();
    sync(&mut ws).await;
    let price = |symbol: &str| api::types::LivePrice {
        symbol: symbol.into(),
        bid: "297.28".parse().unwrap(),
        ask: "297.30".parse().unwrap(),
        last: None,
        at_utc: "2026-11-27T15:00:05Z".parse().unwrap(),
        label: "LIVE".into(),
    };
    st.hub.price(price("NVDA"));
    st.hub.price(price("AAPL"));
    st.hub.bar(api::types::LiveBar {
        symbol: "NVDA".into(),
        start_utc: "2026-11-27T15:00:00Z".parse().unwrap(),
        label: "LIVE".into(),
    });
    st.hub.bar(api::types::LiveBar {
        symbol: "AAPL".into(),
        start_utc: "2026-11-27T15:00:00Z".parse().unwrap(),
        label: "DELAYED".into(),
    });
    let q = next_json(&mut ws).await;
    assert_eq!(q["type"], "quote", "{q}");
    assert_eq!(
        q["data"],
        serde_json::json!({ "symbol": "AAPL", "bid": "297.28", "ask": "297.30", "last": null, "atUtc": "2026-11-27T15:00:05Z", "label": "LIVE" })
    );
    let b = next_json(&mut ws).await;
    assert_eq!(b["type"], "bar", "{b}");
    assert_eq!(
        b["data"],
        serde_json::json!({ "symbol": "AAPL", "startUtc": "2026-11-27T15:00:00Z", "label": "DELAYED" })
    );
    // The route keeps the newest price of every symbol, followed or not.
    assert_eq!(st.hub.last_price("NVDA").unwrap().bid.to_string(), "297.28");
    assert!(st.hub.last_price("MSFT").is_none());
}
