//! A client for healthchecks.io's pinging API (NOT-2; Doc 10, 10.9): a ping says the service is running, and a ping
//! to `/fail` says it is running but failing, which healthchecks.io emails at once.
//!
//! * The ping URL is a secret: anyone holding it can hide an outage or fake one (Doc 10, 10.3). So [`Pinger`] never
//!   keeps it, and every error drops the URL that reqwest would otherwise print.
//! * What healthchecks.io answers: `200 OK` for a ping it counted, `404` for a check it doesn't know, `429` when
//!   pings come too fast, and `400` for a URL it can't read. The request body, up to 100 kB, shows in the check's
//!   log, so a `/fail` ping says why. [healthchecks.io's pinging API documentation]

use std::time::Duration;

/// The longest body healthchecks.io keeps, and so the longest this client sends.
pub const MAX_BODY: usize = 10_000;

/// Why a ping didn't count, in words that never hold the URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PingError {
    /// 404: healthchecks.io has no check with this URL: it was deleted, or the URL was copied wrong.
    UnknownCheck,
    /// 429: pinged too often.
    RateLimited,
    /// Another answer, such as 400 for a URL it can't read.
    Refused(u16),
    /// No answer: the internet, DNS, a timeout.
    Network(String),
}

impl std::fmt::Display for PingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PingError::UnknownCheck => f.write_str(
                "healthchecks.io doesn't know this check (404): the check was deleted, or the URL was copied wrong",
            ),
            PingError::RateLimited => f.write_str("healthchecks.io asked for fewer pings (429)"),
            PingError::Refused(c) => write!(f, "healthchecks.io refused the ping ({c})"),
            PingError::Network(m) => write!(f, "healthchecks.io didn't answer: {m}"),
        }
    }
}

/// One client for every ping. It holds no URL: each ping is given its own.
#[derive(Clone)]
pub struct Pinger {
    http: reqwest::Client,
}

impl std::fmt::Debug for Pinger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pinger")
    }
}

/// Drops the URL, which is the secret, and keeps what went wrong.
fn network(e: reqwest::Error) -> PingError {
    let e = e.without_url();
    PingError::Network(if e.is_timeout() {
        "no answer in time".into()
    } else if e.is_connect() {
        "couldn't connect".into()
    } else {
        e.to_string()
    })
}

/// `url` for a ping that says the service is running, or `url/fail` for one that says it is failing.
pub fn target(url: &str, fail: bool) -> String {
    let url = url.trim_end_matches('/');
    if fail {
        format!("{url}/fail")
    } else {
        url.to_string()
    }
}

impl Pinger {
    /// A client that waits `timeout` for each answer. `loopback_only` skips any proxy, for the tests' own server.
    pub fn new(timeout: Duration, loopback_only: bool) -> Result<Pinger, PingError> {
        let mut b = reqwest::Client::builder()
            .connect_timeout(timeout)
            .timeout(timeout)
            .user_agent(concat!("tradingd/", env!("CARGO_PKG_VERSION")));
        if loopback_only {
            b = b.no_proxy();
        }
        Ok(Pinger {
            http: b.build().map_err(network)?,
        })
    }

    /// Sends one ping to `url` with `body` (cut to [`MAX_BODY`]) as plain text.
    pub async fn ping(&self, url: &str, body: &str) -> Result<(), PingError> {
        let body: String = body.chars().take(MAX_BODY).collect();
        let r = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(body)
            .send()
            .await
            .map_err(network)?;
        match r.status().as_u16() {
            200..=299 => Ok(()),
            404 => Err(PingError::UnknownCheck),
            429 => Err(PingError::RateLimited),
            c => Err(PingError::Refused(c)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn a_failure_goes_to_the_same_url_with_fail_after_it() {
        assert_eq!(
            target("https://hc-ping.com/abc", false),
            "https://hc-ping.com/abc"
        );
        assert_eq!(
            target("https://hc-ping.com/abc", true),
            "https://hc-ping.com/abc/fail"
        );
        assert_eq!(
            target("https://hc-ping.com/abc/", true),
            "https://hc-ping.com/abc/fail"
        );
    }

    /// A server that answers each request with `status`, and keeps what it was sent.
    async fn server(status: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let got = Arc::new(Mutex::new(Vec::new()));
        let keep = got.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = vec![0u8; 16_384];
                let mut n = 0;
                // Read the head and as much body as Content-Length says.
                loop {
                    let k = s.read(&mut buf[n..]).await.unwrap_or(0);
                    if k == 0 {
                        break;
                    }
                    n += k;
                    let text = String::from_utf8_lossy(&buf[..n]).to_string();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let len = text[..head_end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if n >= head_end + 4 + len {
                            break;
                        }
                    }
                }
                keep.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).to_string());
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: 2\r\nconnection: close\r\n\r\nOK"
                );
                let _ = s.write_all(reply.as_bytes()).await;
            }
        });
        (format!("http://127.0.0.1:{port}"), got)
    }

    #[tokio::test]
    async fn a_ping_posts_its_body_and_each_answer_has_its_words() {
        let (base, got) = server("200 OK").await;
        let p = Pinger::new(Duration::from_secs(5), true).unwrap();
        p.ping(
            &target(&format!("{base}/uuid-1"), true),
            "Virtual: entries suspended",
        )
        .await
        .unwrap();
        let req = got.lock().unwrap()[0].clone();
        assert!(req.starts_with("POST /uuid-1/fail HTTP/1.1"), "{req}");
        assert!(req.ends_with("Virtual: entries suspended"), "{req}");
        for (status, want) in [
            ("404 Not Found", PingError::UnknownCheck),
            ("429 Too Many Requests", PingError::RateLimited),
            ("400 Bad Request", PingError::Refused(400)),
        ] {
            let (base, _) = server(status).await;
            assert_eq!(p.ping(&format!("{base}/x"), "").await, Err(want));
        }
    }

    #[tokio::test]
    async fn an_error_never_holds_the_url() {
        let p = Pinger::new(Duration::from_secs(5), true).unwrap();
        // Nothing listens on port 9: a connect error, whose words the client replaces.
        let e = p
            .ping("http://127.0.0.1:9/secret-uuid", "")
            .await
            .unwrap_err();
        assert!(!format!("{e} {e:?}").contains("secret-uuid"), "{e:?}");
        // A server that hangs up before answering: reqwest's own words, which name the URL unless it is dropped.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                drop(s);
            }
        });
        let e = p
            .ping(&format!("http://127.0.0.1:{port}/secret-uuid"), "")
            .await
            .unwrap_err();
        let PingError::Network(m) = &e else {
            panic!("{e:?}")
        };
        assert_ne!(m, "couldn't connect");
        assert!(!format!("{e} {e:?}").contains("secret-uuid"), "{e:?}");
        assert!(!format!("{p:?}").contains("secret"));
    }

    #[tokio::test]
    async fn a_long_body_is_cut() {
        let (base, got) = server("200 OK").await;
        let p = Pinger::new(Duration::from_secs(5), true).unwrap();
        p.ping(&format!("{base}/x"), &"a".repeat(MAX_BODY + 50))
            .await
            .unwrap();
        let req = got.lock().unwrap()[0].clone();
        assert!(req.ends_with(&"a".repeat(MAX_BODY)), "{}", req.len());
        assert!(!req.ends_with(&"a".repeat(MAX_BODY + 1)));
    }
}
