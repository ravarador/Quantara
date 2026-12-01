//! Alpha Vantage's EARNINGS_CALENDAR (Doc 8, 8.11): the next three months of US earnings dates as CSV, one request a
//! trading day.
//!
//! * The key is in the URL, so it is never printed: [`AlphaVantage`]'s `Debug` hides it, every error drops the URL
//!   before it becomes text, and any text that comes back has the key blanked out before it goes anywhere.
//! * The answer goes back as it came. Alpha Vantage answers a bad key or the daily limit with a JSON note and HTTP 200,
//!   and it is `marketdata::earnings::parse` that tells the calendar from a note.

use ops::secrets::Secret;
use ports::{EarningsSource, FeedError};
use std::sync::Arc;
use std::time::Duration;

/// Where Alpha Vantage lives. The tests point a client at their own server instead.
pub const API: &str = "https://www.alphavantage.co";
/// The calendar's horizon: Alpha Vantage offers 3, 6 or 12 months.
pub const HORIZON: &str = "3month";
/// How long one request may take, from connecting to the last byte.
pub const TIMEOUT: Duration = Duration::from_secs(60);
/// The largest answer kept. The 3-month calendar is about 1 MB; anything far past that isn't it.
pub const MAX_BYTES: usize = 16 * 1024 * 1024;

/// One key's client.
#[derive(Clone)]
pub struct AlphaVantage {
    http: reqwest::Client,
    base: String,
    key: Arc<Secret>,
}

impl std::fmt::Debug for AlphaVantage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AlphaVantage {{ base: {:?}, key: *** }}", self.base)
    }
}

fn err(m: impl Into<String>) -> FeedError {
    FeedError(format!("Alpha Vantage: {}", m.into()))
}

/// Drops the URL, which holds the key, and keeps what went wrong.
fn network(e: reqwest::Error) -> FeedError {
    let e = e.without_url();
    err(if e.is_timeout() {
        "no answer in time".to_string()
    } else if e.is_connect() {
        "couldn't connect".to_string()
    } else {
        e.to_string()
    })
}

/// `s` percent-encoded for a query string: letters, digits and `-._~` as they are, every other byte as `%XX`.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl AlphaVantage {
    /// A client for `key` at the real Alpha Vantage.
    pub fn new(key: Secret) -> Result<AlphaVantage, FeedError> {
        AlphaVantage::at(API, key)
    }

    /// A client for `key` at `base`. A loopback `base` (the tests' own server) never goes through a proxy.
    pub fn at(base: &str, key: Secret) -> Result<AlphaVantage, FeedError> {
        if key.expose().trim().is_empty() {
            return Err(err("no API key is set"));
        }
        let mut b = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(TIMEOUT)
            .user_agent(concat!("tradingd/", env!("CARGO_PKG_VERSION")));
        if base.starts_with("http://127.0.0.1") || base.starts_with("http://localhost") {
            b = b.no_proxy();
        }
        let http = b.build().map_err(network)?;
        Ok(AlphaVantage {
            http,
            base: base.trim_end_matches('/').to_string(),
            key: Arc::new(key),
        })
    }

    /// `text` with the key blanked out, in case an answer ever echoes it.
    fn blank(&self, text: &str) -> String {
        text.replace(self.key.expose(), "***")
    }

    /// The 3-month calendar's CSV, as it came.
    pub async fn earnings_calendar(&self) -> Result<String, FeedError> {
        let url = format!(
            "{}/query?function=EARNINGS_CALENDAR&horizon={HORIZON}&apikey={}",
            self.base,
            encode(self.key.expose())
        );
        let mut r = self.http.get(url).send().await.map_err(network)?;
        let status = r.status();
        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(network)? {
            if body.len() + chunk.len() > MAX_BYTES {
                return Err(err(format!("the answer is over {MAX_BYTES} bytes")));
            }
            body.extend_from_slice(&chunk);
        }
        let text = self.blank(&String::from_utf8_lossy(&body));
        if !status.is_success() {
            let start: String = text.chars().take(200).collect();
            return Err(err(format!("HTTP {}: {}", status.as_u16(), start.trim())));
        }
        Ok(text)
    }
}

impl EarningsSource for AlphaVantage {
    fn calendar(&self) -> impl std::future::Future<Output = Result<String, FeedError>> + Send {
        self.earnings_calendar()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    const KEY: &str = "AV-secret-key-for-the-test-0000";

    /// A one-shot HTTP server: sends each request line it gets, and answers every request with `status` and `body`.
    async fn server(status: u16, body: &'static str) -> (String, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = vec![0u8; 8192];
                let mut got = Vec::new();
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..n]);
                }
                let text = String::from_utf8_lossy(&got).to_string();
                tx.send(text.lines().next().unwrap_or_default().to_string())
                    .unwrap();
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: text/csv\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                s.write_all(reply.as_bytes()).await.unwrap();
                s.shutdown().await.ok();
            }
        });
        (format!("http://127.0.0.1:{port}"), rx)
    }

    #[tokio::test]
    async fn asks_for_the_three_month_calendar_and_hands_back_the_csv() {
        let csv = "symbol,name,reportDate,fiscalDateEnding,estimate,currency\r\nAAPL,Apple Inc,2027-01-28,2026-12-31,2.35,USD\r\n";
        let (base, mut lines) = server(200, csv).await;
        let av = AlphaVantage::at(&base, Secret::new(KEY.into())).unwrap();
        let got = av.calendar().await.unwrap();
        assert_eq!(got, csv);
        let line = lines.recv().await.unwrap();
        assert!(line.starts_with("GET /query?"), "{line}");
        assert!(line.contains("function=EARNINGS_CALENDAR"), "{line}");
        assert!(line.contains("horizon=3month"), "{line}");
        assert!(line.contains(&format!("apikey={KEY}")), "{line}");
        // A key with characters a query string gives a meaning to goes encoded, so it can't end the key early.
        let (base, mut lines) = server(200, csv).await;
        let av = AlphaVantage::at(&base, Secret::new("a b&c=d".into())).unwrap();
        av.calendar().await.unwrap();
        let line = lines.recv().await.unwrap();
        assert!(line.contains("&apikey=a%20b%26c%3Dd "), "{line}");
    }

    #[tokio::test]
    async fn a_note_comes_back_as_it_came_without_the_key() {
        // Alpha Vantage's daily-limit answer is a JSON note with HTTP 200; parse() is what calls it a failure.
        let (base, _lines) = server(
            200,
            "{\"Information\": \"Thank you for using Alpha Vantage! key AV-secret-key-for-the-test-0000 is over the limit\"}",
        )
        .await;
        let av = AlphaVantage::at(&base, Secret::new(KEY.into())).unwrap();
        let got = av.calendar().await.unwrap();
        assert!(got.contains("Thank you"), "{got}");
        assert!(!got.contains(KEY), "{got}");
    }

    #[tokio::test]
    async fn an_http_error_is_a_failed_fetch_without_the_key() {
        let (base, _lines) = server(503, "down for AV-secret-key-for-the-test-0000").await;
        let av = AlphaVantage::at(&base, Secret::new(KEY.into())).unwrap();
        let e = av.calendar().await.unwrap_err();
        assert!(e.0.contains("HTTP 503"), "{e}");
        assert!(!e.to_string().contains(KEY), "{e}");
    }

    #[tokio::test]
    async fn an_error_never_holds_the_key() {
        // Nothing listens on port 9: the call fails at once, with the URL that holds the key.
        let av = AlphaVantage::at("http://127.0.0.1:9", Secret::new(KEY.into())).unwrap();
        let e = av.calendar().await.unwrap_err();
        assert!(!e.to_string().contains(KEY), "{e}");
        assert!(!format!("{e:?}").contains(KEY), "{e:?}");
        // A server that hangs up before answering: reqwest's own words, which name the URL unless it is dropped.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                drop(s);
            }
        });
        let av =
            AlphaVantage::at(&format!("http://127.0.0.1:{port}"), Secret::new(KEY.into())).unwrap();
        let e = av.calendar().await.unwrap_err();
        assert!(!e.to_string().contains(KEY), "{e}");
        assert!(!format!("{e:?}").contains(KEY), "{e:?}");
        assert!(!format!("{av:?}").contains(KEY));
    }

    #[test]
    fn a_key_is_encoded_for_the_query() {
        assert_eq!(encode("AB12-._~"), "AB12-._~");
        assert_eq!(encode("a b&c=d"), "a%20b%26c%3Dd");
    }

    #[test]
    fn no_key_no_client() {
        assert!(AlphaVantage::at(API, Secret::new("  ".into())).is_err());
    }
}
