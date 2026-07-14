use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use futures::future::join_all;
use serde::Serialize;
use tokio::sync::Semaphore;

use crate::discord::{Attachment, Discord, Message};
use crate::html;

/// Outputs, serialized both to `data.json` and (via `serde_json::Value`) into
/// the embedded blob the HTML archive renders client-side.
#[derive(Serialize)]
struct ServerData {
    name: String,
    guild_id: String,
    /// Keyed by channel id; `BTreeMap` keeps the output deterministic.
    channels: BTreeMap<String, ChannelData>,
}

#[derive(Serialize)]
struct ChannelData {
    name: String,
    messages: Vec<MessageData>,
}

#[derive(Serialize)]
struct MessageData {
    id: String,
    author: String,
    author_id: String,
    content: String,
    timestamp: String,
    attachments: Vec<AttachmentData>,
}

#[derive(Serialize)]
struct AttachmentData {
    filename: String,
    /// Path relative to `archive.html`.
    url: String,
    /// Original CDN URL.
    source_url: String,
}

/// Where a guild's archive was written, plus how much was archived.
pub struct ArchiveResult {
    pub path: PathBuf,
    pub messages: usize,
    pub channels: usize,
}

/// Archives every text/announcement channel in one guild and writes both a
/// `data.json` dump and a browsable `archive.html`.
pub async fn archive_guild(
    discord: &Discord,
    out_root: &Path,
    guild_id: &str,
    guild_name: &str,
    downloads: &Arc<Semaphore>,
) -> Result<ArchiveResult> {
    let base = out_root.join(dir_name(guild_name, guild_id));
    let images = base.join("images");
    tokio::fs::create_dir_all(&images)
        .await
        .with_context(|| format!("creating {}", images.display()))?;

    let mut channels = discord.channels(guild_id).await?;
    channels.retain(|c| c.is_archivable());

    let mut server = ServerData {
        name: guild_name.to_string(),
        guild_id: guild_id.to_string(),
        channels: BTreeMap::new(),
    };
    let mut total_messages = 0usize;

    for channel in &channels {
        let channel_name = channel.name.clone().unwrap_or_else(|| channel.id.clone());
        print!("    #{channel_name} ... ");
        std::io::Write::flush(&mut std::io::stdout()).ok();

        let messages = fetch_all_messages(discord, &channel.id).await?;
        let mut out = Vec::with_capacity(messages.len());
        for message in &messages {
            out.push(convert_message(discord, &images, message, downloads).await);
        }
        println!("{} message(s)", out.len());

        total_messages += out.len();
        server.channels.insert(
            channel.id.clone(),
            ChannelData { name: channel_name, messages: out },
        );
    }

    let json = serde_json::to_vec_pretty(&server)?;
    write_atomic(&base.join("data.json"), &json).await?;

    let value = serde_json::to_value(&server)?;
    let document = html::render(&value);
    write_atomic(&base.join("archive.html"), document.as_bytes()).await?;

    Ok(ArchiveResult {
        path: base,
        messages: total_messages,
        channels: server.channels.len(),
    })
}

/// Pages through a channel's entire history and returns it oldest-first.
async fn fetch_all_messages(discord: &Discord, channel_id: &str) -> Result<Vec<Message>> {
    let mut all = Vec::new();
    let mut before: Option<String> = None;

    loop {
        let batch = discord.messages_before(channel_id, before.as_deref()).await?;
        if batch.is_empty() {
            break;
        }
        let full = batch.len() == 100;
        before = batch.last().map(|m| m.id.clone());
        all.extend(batch);
        if !full {
            break;
        }
    }

    all.reverse();
    Ok(all)
}

/// Converts an API message into an archive record, downloading its attachments
/// concurrently (bounded by the shared semaphore).
async fn convert_message(
    discord: &Discord,
    images_dir: &Path,
    message: &Message,
    downloads: &Arc<Semaphore>,
) -> MessageData {
    let jobs = message
        .attachments
        .iter()
        .map(|a| save_attachment(discord, images_dir, &message.id, a, downloads));
    let attachments = join_all(jobs).await.into_iter().flatten().collect();

    MessageData {
        id: message.id.clone(),
        author: message.author.display_name().to_string(),
        author_id: message.author.id.clone(),
        content: message.content.clone(),
        timestamp: message.timestamp.clone(),
        attachments,
    }
}

/// Downloads a single attachment (skipping the network if it already exists) and
/// returns its archive record, or `None` if the download failed.
async fn save_attachment(
    discord: &Discord,
    images_dir: &Path,
    message_id: &str,
    attachment: &Attachment,
    downloads: &Arc<Semaphore>,
) -> Option<AttachmentData> {
    let mut safe = sanitize(&attachment.filename);
    if safe.is_empty() {
        safe = "file".to_string();
    }
    let filename = format!("{message_id}_{safe}");
    let dest = images_dir.join(&filename);

    if !dest.exists() {
        let _permit = downloads.acquire().await.ok()?;
        if let Err(e) = discord.download(&attachment.url, &dest).await {
            eprintln!("      warning: {e:#}");
            return None;
        }
    }

    Some(AttachmentData {
        url: format!("images/{filename}"),
        source_url: attachment.url.clone(),
        filename,
    })
}

/// Writes bytes via a temp file + rename so an interrupted run can't leave a
/// half-written file behind.
async fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    tokio::fs::write(&tmp, bytes)
        .await
        .with_context(|| format!("writing {}", tmp.display()))?;
    tokio::fs::rename(&tmp, path)
        .await
        .with_context(|| format!("finalizing {}", path.display()))?;
    Ok(())
}

/// Builds a filesystem-safe directory name for a guild, falling back to the id.
fn dir_name(guild_name: &str, guild_id: &str) -> String {
    let cleaned = sanitize(guild_name);
    if cleaned.is_empty() { guild_id.to_string() } else { cleaned }
}

/// Sanitizes a string into a safe single path component (no traversal, no
/// reserved characters).
fn sanitize(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | ' ' | '-' | '_' | '.' => c,
            _ => '_',
        })
        .collect();
    cleaned.trim_matches(|c| c == '.' || c == ' ').to_string()
}
