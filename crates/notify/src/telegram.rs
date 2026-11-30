//! The Telegram Bot API, as far as the service uses it (Doc 10, 10.9): `getMe`, `getUpdates` by long polling, and
//! `sendMessage`.
//!
//! * The token is in every URL, so it is never printed: [`Bot`]'s `Debug` hides it, and every error drops the URL
//!   before it becomes text (reqwest puts it in its messages otherwise).
//! * A command is handled once: "An update is considered confirmed as soon as getUpdates is called with an offset
//!   higher than its update_id", and the caller always asks from the update after the last one it handled. Only a
//!   stop between handling one and the next call brings it back after a restart.
//! * `409 Conflict` means another program polls with the same token, or set a webhook on the bot: [`TgError::Conflict`],
//!   a security alert for the caller. `401` means Telegram refused the token.

use ops::secrets::Secret;
use serde::Deserialize;
use std::time::Duration;

/// Where the Bot API lives. The tests point a [`Bot`] at their own server instead.
pub const API: &str = "https://api.telegram.org";
/// How long `getUpdates` waits for a message before it answers with none.
pub const POLL_SECS: u64 = 25;
/// Telegram's longest message, in characters.
pub const MAX_TEXT: usize = 4096;

/// Why a call failed, in words that never hold the token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TgError {
    /// 401: the token is wrong or was revoked in BotFather.
    Unauthorized,
    /// 409: another program polls with this token, or a webhook is set.
    Conflict(String),
    /// 429: wait this many seconds.
    RetryAfter(u64),
    /// No answer: the internet, DNS, a timeout.
    Network(String),
    /// Telegram answered with another error, such as 400 for a chat that doesn't exist.
    Api { code: u16, description: String },
}

impl std::fmt::Display for TgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TgError::Unauthorized => f.write_str("Telegram refused the bot token (401)"),
            TgError::Conflict(d) => write!(f, "Telegram answered 409 Conflict: {d}"),
            TgError::RetryAfter(s) => write!(f, "Telegram asked to wait {s} s (429)"),
            TgError::Network(m) => write!(f, "Telegram didn't answer: {m}"),
            TgError::Api { code, description } => {
                write!(f, "Telegram answered {code}: {description}")
            }
        }
    }
}

/// The bot, from `getMe`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Me {
    pub id: i64,
    #[serde(default)]
    pub username: Option<String>,
    pub first_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Update {
    pub update_id: i64,
    #[serde(default)]
    pub message: Option<Message>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Message {
    pub chat: Chat,
    #[serde(default)]
    pub from: Option<User>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Chat {
    pub id: i64,
    /// `private`, `group`, `supergroup` or `channel`.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub first_name: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

impl Chat {
    /// How the dashboard names the chat: `@username`, else the first name or the title.
    pub fn name(&self) -> String {
        match (&self.username, &self.first_name, &self.title) {
            (Some(u), _, _) => format!("@{u}"),
            (None, Some(n), _) => n.clone(),
            (None, None, Some(t)) => t.clone(),
            _ => format!("chat {}", self.id),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub is_bot: bool,
}

#[derive(Deserialize)]
struct Reply<T> {
    ok: bool,
    #[serde(default = "none")]
    result: Option<T>,
    #[serde(default)]
    error_code: Option<u16>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    parameters: Option<Parameters>,
}

fn none<T>() -> Option<T> {
    None
}

#[derive(Deserialize)]
struct Parameters {
    #[serde(default)]
    retry_after: Option<u64>,
}

/// One bot token's client.
#[derive(Clone)]
pub struct Bot {
    http: reqwest::Client,
    base: String,
    token: std::sync::Arc<Secret>,
}

impl std::fmt::Debug for Bot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bot {{ base: {:?}, token: *** }}", self.base)
    }
}

/// Drops the URL, which holds the token, and keeps what went wrong.
fn network(e: reqwest::Error) -> TgError {
    let e = e.without_url();
    TgError::Network(if e.is_timeout() {
        "no answer in time".into()
    } else if e.is_connect() {
        "couldn't connect".into()
    } else {
        e.to_string()
    })
}

impl Bot {
    /// A client for `token` at the real Bot API.
    pub fn new(token: Secret) -> Result<Bot, TgError> {
        Bot::at(API, token)
    }

    /// A client for `token` at `base`. A loopback `base` (the tests' own server) never goes through a proxy.
    pub fn at(base: &str, token: Secret) -> Result<Bot, TgError> {
        let mut b = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("tradingd/", env!("CARGO_PKG_VERSION")));
        if base.starts_with("http://127.0.0.1") || base.starts_with("http://localhost") {
            b = b.no_proxy();
        }
        let http = b.build().map_err(network)?;
        Ok(Bot {
            http,
            base: base.trim_end_matches('/').to_string(),
            token: std::sync::Arc::new(token),
        })
    }

    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        body: serde_json::Value,
        timeout: Duration,
    ) -> Result<T, TgError> {
        let url = format!("{}/bot{}/{method}", self.base, self.token.expose());
        let r = self
            .http
            .post(url)
            .json(&body)
            .timeout(timeout)
            .send()
            .await
            .map_err(network)?;
        let status = r.status().as_u16();
        let reply: Reply<T> = r.json().await.map_err(network)?;
        if reply.ok {
            return reply.result.ok_or_else(|| TgError::Api {
                code: status,
                description: "an answer without a result".into(),
            });
        }
        let code = reply.error_code.unwrap_or(status);
        let description = reply.description.unwrap_or_default();
        Err(match code {
            401 => TgError::Unauthorized,
            409 => TgError::Conflict(description),
            429 => TgError::RetryAfter(reply.parameters.and_then(|p| p.retry_after).unwrap_or(5)),
            _ => TgError::Api { code, description },
        })
    }

    /// The bot itself: its username, for the link that connects your chat. Also checks the token.
    pub async fn me(&self) -> Result<Me, TgError> {
        self.call("getMe", serde_json::json!({}), Duration::from_secs(15))
            .await
    }

    /// Messages since `offset`, waiting up to `wait_secs` for one. Calling it with an offset confirms every update
    /// before it, so Telegram never sends those again.
    pub async fn updates(&self, offset: i64, wait_secs: u64) -> Result<Vec<Update>, TgError> {
        self.call(
            "getUpdates",
            serde_json::json!({ "offset": offset, "timeout": wait_secs, "allowed_updates": ["message"] }),
            Duration::from_secs(wait_secs + 15),
        )
        .await
    }

    /// Sends `text` as plain text, cut to Telegram's longest message.
    pub async fn send(&self, chat_id: i64, text: &str) -> Result<(), TgError> {
        let text: String = text.chars().take(MAX_TEXT).collect();
        let _: serde_json::Value = self
            .call(
                "sendMessage",
                serde_json::json!({ "chat_id": chat_id, "text": text, "link_preview_options": { "is_disabled": true } }),
                Duration::from_secs(15),
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_is_named_by_its_username_then_its_first_name() {
        let mut c = Chat {
            id: 42,
            kind: "private".into(),
            username: Some("trader".into()),
            first_name: Some("Sam".into()),
            title: None,
        };
        assert_eq!(c.name(), "@trader");
        c.username = None;
        assert_eq!(c.name(), "Sam");
        c.first_name = None;
        assert_eq!(c.name(), "chat 42");
    }

    #[test]
    fn the_token_never_prints() {
        let token = "123456789:AAH-secret-token-for-the-test_0000000";
        let bot = Bot::at("http://127.0.0.1:9", Secret::new(token.into())).unwrap();
        assert!(!format!("{bot:?}").contains("secret-token"));
    }

    #[tokio::test]
    async fn an_error_never_holds_the_token() {
        // Nothing listens on port 9, so the call fails at once, with the URL that holds the token.
        let token = "123456789:AAH-secret-token-for-the-test_0000000";
        let bot = Bot::at("http://127.0.0.1:9", Secret::new(token.into())).unwrap();
        let e = bot.me().await.unwrap_err();
        assert!(matches!(e, TgError::Network(_)), "{e:?}");
        assert!(!e.to_string().contains("secret-token"), "{e}");
        assert!(!format!("{e:?}").contains("secret-token"), "{e:?}");
    }

    #[tokio::test]
    async fn an_error_after_connecting_never_holds_the_token_either() {
        // Something listens and hangs up before answering: not a connect error or a timeout, so the error's own
        // words are kept, and reqwest puts the URL in them.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                drop(s);
            }
        });
        let token = "123456789:AAH-secret-token-for-the-test_0000000";
        let bot = Bot::at(
            &format!("http://127.0.0.1:{port}"),
            Secret::new(token.into()),
        )
        .unwrap();
        let e = bot.me().await.unwrap_err();
        let TgError::Network(m) = &e else {
            panic!("{e:?}")
        };
        assert_ne!(m, "couldn't connect");
        assert_ne!(m, "no answer in time");
        assert!(!e.to_string().contains("secret-token"), "{e}");
        assert!(!format!("{e:?}").contains("secret-token"), "{e:?}");
    }
}
