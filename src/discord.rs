use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, RETRY_AFTER};
use serde::Deserialize;
use serde::de::DeserializeOwned;

const API_BASE: &str = "https://discord.com/api/v10";
const USER_AGENT: &str = concat!(
    "DiscordBot (https://github.com/ServerSnap-Discord-Bot, ",
    env!("CARGO_PKG_VERSION"),
    ")"
);

/// Discord channel type ids we archive: standard text + announcement channels.
const CHANNEL_TEXT: u8 = 0;
const CHANNEL_ANNOUNCEMENT: u8 = 5;

/// A minimal, blocking-free Discord REST client. Only the handful of read
/// endpoints we need are implemented, which keeps the dependency surface tiny.
pub struct Discord {
    client: reqwest::Client,
    token: String,
}

#[derive(Debug, Deserialize)]
pub struct CurrentUser {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
}

impl CurrentUser {
    /// Best display name: the account's global display name, else the username.
    pub fn display_name(&self) -> &str {
        self.global_name.as_deref().unwrap_or(&self.username)
    }
}

#[derive(Debug, Deserialize)]
pub struct Guild {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct Channel {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub kind: u8,
}

impl Channel {
    pub fn is_archivable(&self) -> bool {
        matches!(self.kind, CHANNEL_TEXT | CHANNEL_ANNOUNCEMENT)
    }
}

#[derive(Debug, Deserialize)]
pub struct Author {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
}

impl Author {
    pub fn display_name(&self) -> &str {
        self.global_name.as_deref().unwrap_or(&self.username)
    }
}

#[derive(Debug, Deserialize)]
pub struct Attachment {
    pub filename: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
pub struct Message {
    pub id: String,
    #[serde(default)]
    pub content: String,
    pub timestamp: String,
    pub author: Author,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}

impl Discord {
    pub fn new(token: impl Into<String>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(60))
            .build()
            .context("building HTTP client")?;
        Ok(Self { client, token: token.into() })
    }

    /// Performs an authenticated GET and decodes the JSON body, transparently
    /// waiting out `429 Too Many Requests` responses.
    async fn get<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        loop {
            let response = self
                .client
                .get(url)
                .header(AUTHORIZATION, format!("Bot {}", self.token))
                .send()
                .await
                .with_context(|| format!("requesting {url}"))?;

            let status = response.status();
            if status == StatusCode::TOO_MANY_REQUESTS {
                let wait = retry_after(&response);
                tokio::time::sleep(wait).await;
                continue;
            }
            if status == StatusCode::UNAUTHORIZED {
                bail!("unauthorized (401) — the bot token is invalid");
            }
            if !status.is_success() {
                let body = response.text().await.unwrap_or_default();
                bail!("{url} returned {status}: {}", body.trim());
            }
            return response
                .json::<T>()
                .await
                .with_context(|| format!("decoding response from {url}"));
        }
    }

    pub async fn current_user(&self) -> Result<CurrentUser> {
        self.get(&format!("{API_BASE}/users/@me")).await
    }

    pub async fn guilds(&self) -> Result<Vec<Guild>> {
        self.get(&format!("{API_BASE}/users/@me/guilds")).await
    }

    pub async fn channels(&self, guild_id: &str) -> Result<Vec<Channel>> {
        self.get(&format!("{API_BASE}/guilds/{guild_id}/channels")).await
    }

    /// Fetches up to 100 messages in a channel, optionally before a given id.
    /// Discord returns them newest-first.
    pub async fn messages_before(
        &self,
        channel_id: &str,
        before: Option<&str>,
    ) -> Result<Vec<Message>> {
        let mut url = format!("{API_BASE}/channels/{channel_id}/messages?limit=100");
        if let Some(before) = before {
            url.push_str("&before=");
            url.push_str(before);
        }
        self.get(&url).await
    }

    /// Downloads a CDN URL to `dest`. CDN links need no auth and aren't part of
    /// the API rate limit, so this is a plain GET.
    pub async fn download(&self, url: &str, dest: &Path) -> Result<()> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .with_context(|| format!("downloading {url}"))?;
        if !response.status().is_success() {
            bail!("{url} returned {}", response.status());
        }
        let bytes = response.bytes().await?;
        tokio::fs::write(dest, &bytes)
            .await
            .with_context(|| format!("writing {}", dest.display()))?;
        Ok(())
    }
}

fn retry_after(response: &reqwest::Response) -> Duration {
    let secs = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(1.0);
    // Add a small cushion so we don't immediately re-trip the limit.
    Duration::from_secs_f64(secs.max(0.0) + 0.25)
}
