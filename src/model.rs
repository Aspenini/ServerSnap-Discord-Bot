//! The archive format: what `data.json` holds and the viewer renders.
//!
//! Archives are read back on the next run and merged with what Discord returns,
//! so every field added after the first release needs `#[serde(default)]`.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::discord::{Attachment, Message, Reaction, User};

#[derive(Default, Serialize, Deserialize)]
pub struct ServerData {
    pub name: String,
    pub guild_id: String,
    /// Names for the ids in `<@id>`, `<@&id>` and `<#id>` mentions.
    #[serde(default)]
    pub users: BTreeMap<String, String>,
    #[serde(default)]
    pub roles: BTreeMap<String, String>,
    #[serde(default)]
    pub channel_names: BTreeMap<String, String>,
    /// Channels and threads, keyed by id; `BTreeMap` keeps the output deterministic.
    pub channels: BTreeMap<String, ChannelData>,
}

impl ServerData {
    /// Records the names of everyone a message was written by or mentions.
    pub fn remember_users(&mut self, message: &Message) {
        for user in std::iter::once(&message.author).chain(&message.mentions) {
            self.remember_user(user);
        }
    }

    fn remember_user(&mut self, user: &User) {
        self.users
            .insert(user.id.clone(), user.display_name().to_string());
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct ChannelData {
    pub name: String,
    /// Discord's channel type id.
    #[serde(rename = "type", default)]
    pub kind: u8,
    #[serde(default)]
    pub position: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<Category>,
    /// For threads: the channel the thread belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// No longer exists on Discord; kept from an earlier run.
    #[serde(default, skip_serializing_if = "is_false")]
    pub deleted: bool,
    /// Why the last run couldn't fully archive this channel, if it couldn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub messages: Vec<MessageData>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Category {
    pub name: String,
    pub position: i64,
}

#[derive(Default, Serialize, Deserialize)]
pub struct MessageData {
    pub id: String,
    /// Discord's message type id: 0 is a normal message, 19 a reply, and most
    /// others are system messages such as "joined the server".
    #[serde(rename = "type", default, skip_serializing_if = "is_zero")]
    pub kind: u8,
    pub author: String,
    pub author_id: String,
    pub content: String,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited: Option<String>,
    /// No longer exists on Discord; kept from an earlier run.
    #[serde(default, skip_serializing_if = "is_false")]
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ReplyData>,
    #[serde(default)]
    pub attachments: Vec<AttachmentData>,
    /// Embeds exactly as Discord returned them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embeds: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<ReactionData>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stickers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forwarded: Vec<ForwardData>,
    /// The poll exactly as Discord returned it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll: Option<Value>,
}

impl MessageData {
    /// True if everything the Message Content Intent controls is missing.
    fn is_blank(&self) -> bool {
        self.content.is_empty()
            && self.attachments.is_empty()
            && self.embeds.is_empty()
            && self.forwarded.is_empty()
            && self.poll.is_none()
    }
}

#[derive(Serialize, Deserialize)]
pub struct ReplyData {
    pub message_id: String,
    #[serde(default)]
    pub channel_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct ReactionData {
    pub emoji: String,
    pub count: u64,
}

#[derive(Serialize, Deserialize)]
pub struct ForwardData {
    pub content: String,
    #[serde(default)]
    pub timestamp: Option<String>,
    #[serde(default)]
    pub attachments: Vec<AttachmentData>,
    #[serde(default)]
    pub embeds: Vec<Value>,
}

#[derive(Serialize, Deserialize)]
pub struct AttachmentData {
    #[serde(default)]
    pub id: String,
    pub filename: String,
    /// Path relative to `archive.html`, or `None` if the download failed.
    pub url: Option<String>,
    /// Original CDN URL. Discord's links expire, so this is mostly a reference.
    pub source_url: String,
    /// Why the download failed, if it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<Attachment> for AttachmentData {
    fn from(a: Attachment) -> Self {
        Self {
            id: a.id,
            filename: a.filename,
            url: None,
            source_url: a.url,
            error: None,
        }
    }
}

impl From<Reaction> for ReactionData {
    fn from(r: Reaction) -> Self {
        let name = r.emoji.name.unwrap_or_else(|| "?".to_string());
        let emoji = if r.emoji.id.is_some() {
            format!(":{name}:")
        } else {
            name
        };
        Self {
            emoji,
            count: r.count,
        }
    }
}

impl From<Message> for MessageData {
    fn from(m: Message) -> Self {
        let reply_to = m
            .message_reference
            .filter(|r| !r.is_forward())
            .and_then(|r| {
                Some(ReplyData {
                    message_id: r.message_id?,
                    channel_id: r.channel_id,
                })
            });
        let forwarded = m
            .message_snapshots
            .into_iter()
            .map(|s| ForwardData {
                content: s.message.content,
                timestamp: s.message.timestamp,
                attachments: s.message.attachments.into_iter().map(Into::into).collect(),
                embeds: s.message.embeds,
            })
            .collect();
        Self {
            id: m.id,
            kind: m.kind,
            author: m.author.display_name().to_string(),
            author_id: m.author.id,
            content: m.content,
            timestamp: m.timestamp,
            edited: m.edited_timestamp,
            deleted: false,
            reply_to,
            attachments: m.attachments.into_iter().map(Into::into).collect(),
            embeds: m.embeds,
            reactions: m.reactions.into_iter().map(Into::into).collect(),
            stickers: m.sticker_items.into_iter().map(|s| s.name).collect(),
            forwarded,
            poll: m.poll,
        }
    }
}

/// Combines a channel's previously archived messages with freshly fetched ones,
/// returning them oldest-first. Nothing already archived is ever dropped.
///
/// `complete` says whether `fresh` is the channel's whole history; only then
/// does a message being absent from it mean that it was deleted.
pub fn merge_messages(
    old: Vec<MessageData>,
    fresh: Vec<MessageData>,
    complete: bool,
) -> Vec<MessageData> {
    let mut merged: HashMap<String, MessageData> =
        old.into_iter().map(|m| (m.id.clone(), m)).collect();
    if complete {
        for message in merged.values_mut() {
            message.deleted = true;
        }
    }
    for message in fresh {
        match merged.get_mut(&message.id) {
            // Discord doesn't allow editing a message to nothing, so a message
            // that turned blank means the Message Content Intent was switched
            // off. Keep the text we already have.
            Some(existing) if message.is_blank() && !existing.is_blank() => {
                existing.deleted = false;
            }
            _ => {
                merged.insert(message.id.clone(), message);
            }
        }
    }

    let mut messages: Vec<_> = merged.into_values().collect();
    // Ids are snowflakes: numerically increasing with creation time.
    messages.sort_by_cached_key(|m| (m.id.parse::<u64>().unwrap_or(0), m.id.clone()));
    messages
}

#[allow(clippy::trivially_copy_pass_by_ref)] // signature required by serde
fn is_false(value: &bool) -> bool {
    !value
}

#[allow(clippy::trivially_copy_pass_by_ref)] // signature required by serde
fn is_zero(value: &u8) -> bool {
    *value == 0
}
