use std::fmt;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::header::{AUTHORIZATION, HeaderValue, RETRY_AFTER};
use reqwest::{Response, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::AsyncWriteExt;

const API_BASE: &str = "https://discord.com/api/v10";
const USER_AGENT: &str = concat!(
    "DiscordBot (https://github.com/ServerSnap-Discord-Bot, ",
    env!("CARGO_PKG_VERSION"),
    ")"
);

/// Largest page Discord allows for messages and archived threads.
const PAGE_SIZE: usize = 100;
/// Largest page Discord allows when listing the bot's servers.
const GUILD_PAGE_SIZE: usize = 200;

/// How often a request is retried after a network error or a 5xx response.
const MAX_RETRIES: u32 = 4;
/// Consecutive `429`s tolerated for one request before giving up on it.
const MAX_RATE_LIMITS: u32 = 20;
/// Rate-limit waits at least this long are announced, so the tool doesn't look hung.
const ANNOUNCE_WAIT: Duration = Duration::from_secs(10);

const CHANNEL_TEXT: u8 = 0;
const CHANNEL_CATEGORY: u8 = 4;
const CHANNEL_ANNOUNCEMENT: u8 = 5;
const THREAD_ANNOUNCEMENT: u8 = 10;
const THREAD_PUBLIC: u8 = 11;
const THREAD_PRIVATE: u8 = 12;
const CHANNEL_FORUM: u8 = 15;
const CHANNEL_MEDIA: u8 = 16;

/// `message_reference.type` of a forwarded message (as opposed to a reply).
const REFERENCE_FORWARD: u8 = 1;

/// Application flags showing that the Message Content Intent is enabled (the
/// second is the variant for bots in fewer than 100 servers).
const FLAG_MESSAGE_CONTENT: u64 = 1 << 18;
const FLAG_MESSAGE_CONTENT_LIMITED: u64 = 1 << 19;

/// Why a request failed. Callers need to tell "no access" and "gone" apart from
/// temporary trouble, so this is an enum rather than an opaque error.
#[derive(Debug)]
pub enum ApiError {
    /// The bot token was rejected.
    Unauthorized,
    /// `429`; carries how long Discord asked us to wait.
    RateLimited(Duration),
    Status {
        url: String,
        status: StatusCode,
        body: String,
    },
    /// Connection failures, timeouts and responses cut off part-way.
    Network { url: String, reason: String },
    /// Discord answered with something we couldn't parse.
    Decode { url: String, reason: String },
    /// Writing a download to disk failed.
    Io(std::io::Error),
}

impl ApiError {
    fn network(url: &str, error: &reqwest::Error) -> Self {
        // reqwest's own message omits the underlying cause, which is the useful part.
        let mut reason = error.to_string();
        let mut source = std::error::Error::source(error);
        while let Some(cause) = source {
            reason = cause.to_string();
            source = cause.source();
        }
        Self::Network {
            url: url.to_string(),
            reason,
        }
    }

    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Unauthorized)
    }

    pub fn is_forbidden(&self) -> bool {
        matches!(self, Self::Status { status, .. } if *status == StatusCode::FORBIDDEN)
    }

    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Status { status, .. } if *status == StatusCode::NOT_FOUND)
    }

    fn is_transient(&self) -> bool {
        match self {
            Self::Network { .. } => true,
            Self::Status { status, .. } => status.is_server_error(),
            _ => false,
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Query strings hold paging noise or CDN signatures; neither helps a reader.
        let bare = |url: &str| url.split('?').next().unwrap_or_default().to_string();
        match self {
            Self::Unauthorized => write!(f, "Discord rejected the bot token (401)"),
            Self::RateLimited(_) => write!(f, "still rate limited after many attempts"),
            Self::Status { url, status, body } if body.is_empty() => {
                write!(f, "{} returned {status}", bare(url))
            }
            Self::Status { url, status, body } => {
                write!(f, "{} returned {status}: {body}", bare(url))
            }
            Self::Network { url, reason } => write!(f, "could not reach {}: {reason}", bare(url)),
            Self::Decode { url, reason } => {
                write!(f, "unexpected response from {}: {reason}", bare(url))
            }
            Self::Io(e) => write!(f, "could not write the file: {e}"),
        }
    }
}

impl std::error::Error for ApiError {}

/// A minimal Discord REST client. Only the handful of read endpoints we need
/// are implemented, which keeps the dependency surface tiny.
pub struct Discord {
    client: reqwest::Client,
    authorization: HeaderValue,
    api_base: String,
    /// Delay before the first retry; doubles on each further one.
    backoff: Duration,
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
struct Application {
    #[serde(default)]
    flags: u64,
}

#[derive(Debug, Deserialize)]
pub struct Guild {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct Role {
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
    #[serde(default)]
    pub position: i64,
    /// The category for a channel, or the containing channel for a thread.
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub last_message_id: Option<String>,
    #[serde(default)]
    thread_metadata: Option<ThreadMetadata>,
}

#[derive(Debug, Deserialize)]
struct ThreadMetadata {
    archive_timestamp: String,
}

impl Channel {
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }

    pub fn is_category(&self) -> bool {
        self.kind == CHANNEL_CATEGORY
    }

    pub fn is_thread(&self) -> bool {
        matches!(
            self.kind,
            THREAD_ANNOUNCEMENT | THREAD_PUBLIC | THREAD_PRIVATE
        )
    }

    /// Channels (not threads) worth archiving, either for their own messages or
    /// for the threads they contain.
    pub fn is_archivable(&self) -> bool {
        matches!(self.kind, CHANNEL_TEXT | CHANNEL_ANNOUNCEMENT) || self.is_forum()
    }

    /// Forums only contain threads; asking for their messages is an error.
    pub fn holds_messages(&self) -> bool {
        matches!(self.kind, CHANNEL_TEXT | CHANNEL_ANNOUNCEMENT) || self.is_thread()
    }

    /// Only plain text channels can contain private threads.
    fn allows_private_threads(&self) -> bool {
        self.kind == CHANNEL_TEXT
    }

    fn is_forum(&self) -> bool {
        matches!(self.kind, CHANNEL_FORUM | CHANNEL_MEDIA)
    }
}

#[derive(Debug, Deserialize)]
struct ThreadList {
    #[serde(default)]
    threads: Vec<Channel>,
    #[serde(default)]
    has_more: bool,
}

/// The archived threads of one channel.
pub struct ArchivedThreads {
    pub threads: Vec<Channel>,
    /// The bot lacks Manage Threads, so private threads it isn't a member of
    /// could not be listed.
    pub private_limited: bool,
}

#[derive(Debug, Deserialize)]
pub struct User {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
}

impl User {
    pub fn display_name(&self) -> &str {
        self.global_name.as_deref().unwrap_or(&self.username)
    }
}

#[derive(Debug, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub filename: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
pub struct Reaction {
    pub count: u64,
    pub emoji: Emoji,
}

#[derive(Debug, Deserialize)]
pub struct Emoji {
    /// Set for custom emoji only.
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Sticker {
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct MessageReference {
    #[serde(rename = "type", default)]
    kind: u8,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub channel_id: Option<String>,
}

impl MessageReference {
    pub fn is_forward(&self) -> bool {
        self.kind == REFERENCE_FORWARD
    }
}

#[derive(Debug, Deserialize)]
pub struct MessageSnapshot {
    pub message: SnapshotMessage,
}

/// The copy of the original message carried by a forward.
#[derive(Debug, Deserialize)]
pub struct SnapshotMessage {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub timestamp: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub embeds: Vec<Value>,
}

#[derive(Debug, Deserialize)]
pub struct Message {
    pub id: String,
    #[serde(rename = "type", default)]
    pub kind: u8,
    #[serde(default)]
    pub content: String,
    pub timestamp: String,
    #[serde(default)]
    pub edited_timestamp: Option<String>,
    pub author: User,
    #[serde(default)]
    pub mentions: Vec<User>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub embeds: Vec<Value>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    #[serde(default)]
    pub sticker_items: Vec<Sticker>,
    #[serde(default)]
    pub message_reference: Option<MessageReference>,
    #[serde(default)]
    pub message_snapshots: Vec<MessageSnapshot>,
    #[serde(default)]
    pub poll: Option<Value>,
}

impl Discord {
    pub fn new(token: &str) -> Result<Self> {
        Self::with_base(token, API_BASE, Duration::from_secs(1))
    }

    /// Like [`Discord::new`], but against another server (used by the tests).
    pub fn with_base(token: &str, api_base: &str, backoff: Duration) -> Result<Self> {
        let mut authorization = HeaderValue::from_str(&format!("Bot {token}"))
            .context("the token contains characters that can't be part of a bot token")?;
        authorization.set_sensitive(true);

        // No overall timeout: a large attachment may legitimately take minutes.
        // The read timeout still catches connections that stall.
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(60))
            .build()
            .context("building HTTP client")?;
        Ok(Self {
            client,
            authorization,
            api_base: api_base.to_string(),
            backoff,
        })
    }

    /// Runs `op`, waiting out rate limits and retrying temporary failures.
    async fn with_retries<T>(
        &self,
        op: impl AsyncFn() -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let mut retries = 0;
        let mut rate_limits = 0;
        loop {
            match op().await {
                Err(ApiError::RateLimited(wait)) if rate_limits < MAX_RATE_LIMITS => {
                    rate_limits += 1;
                    if wait >= ANNOUNCE_WAIT {
                        eprintln!("(rate limited, waiting {}s)", wait.as_secs());
                    }
                    tokio::time::sleep(wait).await;
                }
                Err(e) if e.is_transient() && retries < MAX_RETRIES => {
                    tokio::time::sleep(self.backoff * 2u32.pow(retries)).await;
                    retries += 1;
                }
                result => return result,
            }
        }
    }

    /// Sends one GET and turns any unsuccessful status into an [`ApiError`].
    async fn send(&self, url: &str, authenticated: bool) -> Result<Response, ApiError> {
        let mut request = self.client.get(url);
        if authenticated {
            request = request.header(AUTHORIZATION, self.authorization.clone());
        }
        let response = request
            .send()
            .await
            .map_err(|e| ApiError::network(url, &e))?;

        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(ApiError::RateLimited(retry_after(&response)));
        }
        if status == StatusCode::UNAUTHORIZED && authenticated {
            return Err(ApiError::Unauthorized);
        }
        let body = response.text().await.unwrap_or_default();
        // Proxies answer with whole HTML pages; only the start is worth showing.
        let body = body.trim().chars().take(200).collect();
        Err(ApiError::Status {
            url: url.to_string(),
            status,
            body,
        })
    }

    /// Performs an authenticated API GET and decodes the JSON body.
    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, ApiError> {
        let url = format!("{}{path}", self.api_base);
        let body = self
            .with_retries(async || {
                let response = self.send(&url, true).await?;
                response
                    .bytes()
                    .await
                    .map_err(|e| ApiError::network(&url, &e))
            })
            .await?;
        serde_json::from_slice(&body).map_err(|e| ApiError::Decode {
            url,
            reason: e.to_string(),
        })
    }

    pub async fn current_user(&self) -> Result<CurrentUser, ApiError> {
        self.get("/users/@me").await
    }

    /// Whether the Message Content Intent is on. Without it Discord blanks out
    /// the text, embeds and attachments of nearly every message.
    pub async fn has_message_content(&self) -> Result<bool, ApiError> {
        let app: Application = self.get("/applications/@me").await?;
        Ok(app.flags & (FLAG_MESSAGE_CONTENT | FLAG_MESSAGE_CONTENT_LIMITED) != 0)
    }

    pub async fn guilds(&self) -> Result<Vec<Guild>, ApiError> {
        let mut all: Vec<Guild> = Vec::new();
        loop {
            let after = all
                .last()
                .map(|g| format!("&after={}", g.id))
                .unwrap_or_default();
            let page: Vec<Guild> = self
                .get(&format!("/users/@me/guilds?limit={GUILD_PAGE_SIZE}{after}"))
                .await?;
            let full = page.len() == GUILD_PAGE_SIZE;
            all.extend(page);
            if !full {
                return Ok(all);
            }
        }
    }

    pub async fn channels(&self, guild_id: &str) -> Result<Vec<Channel>, ApiError> {
        self.get(&format!("/guilds/{guild_id}/channels")).await
    }

    pub async fn channel(&self, channel_id: &str) -> Result<Channel, ApiError> {
        self.get(&format!("/channels/{channel_id}")).await
    }

    pub async fn roles(&self, guild_id: &str) -> Result<Vec<Role>, ApiError> {
        self.get(&format!("/guilds/{guild_id}/roles")).await
    }

    /// Every thread in the server that isn't archived and that the bot can see.
    pub async fn active_threads(&self, guild_id: &str) -> Result<Vec<Channel>, ApiError> {
        let list: ThreadList = self
            .get(&format!("/guilds/{guild_id}/threads/active"))
            .await?;
        Ok(list.threads)
    }

    /// Every archived thread in a channel that the bot is allowed to list.
    pub async fn archived_threads(&self, channel: &Channel) -> Result<ArchivedThreads, ApiError> {
        let id = &channel.id;
        let by_time = |t: &Channel| {
            // The timestamp's "+00:00" would otherwise be decoded as a space.
            t.thread_metadata
                .as_ref()
                .map(|m| m.archive_timestamp.replace('+', "%2B"))
        };
        let public = format!("/channels/{id}/threads/archived/public");
        let mut threads = self.paged_threads(&public, by_time).await?;
        let mut private_limited = false;

        if channel.allows_private_threads() {
            let private = format!("/channels/{id}/threads/archived/private");
            match self.paged_threads(&private, by_time).await {
                Ok(more) => threads.extend(more),
                Err(e) if e.is_forbidden() => {
                    private_limited = true;
                    let joined = format!("/channels/{id}/users/@me/threads/archived/private");
                    // Unlike the other two, this endpoint pages by thread id.
                    threads.extend(self.paged_threads(&joined, |t| Some(t.id.clone())).await?);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(ArchivedThreads {
            threads,
            private_limited,
        })
    }

    async fn paged_threads(
        &self,
        path: &str,
        cursor: impl Fn(&Channel) -> Option<String>,
    ) -> Result<Vec<Channel>, ApiError> {
        let mut all = Vec::new();
        let mut before: Option<String> = None;
        loop {
            let query = before
                .as_ref()
                .map(|b| format!("&before={b}"))
                .unwrap_or_default();
            let page: ThreadList = self
                .get(&format!("{path}?limit={PAGE_SIZE}{query}"))
                .await?;
            let next = page.threads.last().and_then(&cursor);
            all.extend(page.threads);
            // An unchanged cursor would fetch the same page forever.
            if !page.has_more || next.is_none() || next == before {
                return Ok(all);
            }
            before = next;
        }
    }

    /// Pages through a channel's entire history. If a page fails, the messages
    /// fetched up to that point are still returned alongside the error.
    pub async fn all_messages(&self, channel_id: &str) -> (Vec<Message>, Option<ApiError>) {
        let mut all: Vec<Message> = Vec::new();
        loop {
            let before = all
                .last()
                .map(|m| format!("&before={}", m.id))
                .unwrap_or_default();
            let path = format!("/channels/{channel_id}/messages?limit={PAGE_SIZE}{before}");
            let page: Vec<Message> = match self.get(&path).await {
                Ok(page) => page,
                Err(e) => return (all, Some(e)),
            };
            let full = page.len() == PAGE_SIZE;
            all.extend(page);
            if !full {
                return (all, None);
            }
        }
    }

    /// Streams a CDN URL to `dest`. The data goes to a `.part` file that is only
    /// renamed once complete, so `dest` existing means the download succeeded.
    /// CDN links are pre-signed: the bot token must not be sent to them.
    pub async fn download(&self, url: &str, dest: &Path) -> Result<(), ApiError> {
        let mut part = dest.as_os_str().to_owned();
        part.push(".part");

        let result = self
            .with_retries(async || {
                let mut response = self.send(url, false).await?;
                let mut file = tokio::fs::File::create(&part).await.map_err(ApiError::Io)?;
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(|e| ApiError::network(url, &e))?
                {
                    file.write_all(&chunk).await.map_err(ApiError::Io)?;
                }
                file.flush().await.map_err(ApiError::Io)
            })
            .await;

        match result {
            Ok(()) => tokio::fs::rename(&part, dest).await.map_err(ApiError::Io),
            Err(e) => {
                tokio::fs::remove_file(&part).await.ok();
                Err(e)
            }
        }
    }
}

fn retry_after(response: &Response) -> Duration {
    let wait = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<f64>().ok())
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
        .unwrap_or(Duration::from_secs(1));
    // Add a small cushion so we don't immediately re-trip the limit.
    wait.saturating_add(Duration::from_millis(250))
}
