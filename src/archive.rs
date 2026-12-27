use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use futures::StreamExt;

use crate::discord::{ApiError, Channel, Discord, Guild};
use crate::html;
use crate::model::{
    AttachmentData, Category, ChannelData, MessageData, ServerData, merge_messages,
};

/// Max attachment downloads in flight at once.
const DOWNLOAD_CONCURRENCY: usize = 8;
/// Longest sanitized name in bytes, leaving room for id prefixes and suffixes
/// within the 255-byte limit most filesystems have.
const MAX_NAME_BYTES: usize = 120;

/// Where a guild's archive was written, plus how the run went.
#[derive(Debug)]
pub struct GuildReport {
    pub path: PathBuf,
    pub messages: usize,
    pub channels: usize,
    /// Channels the bot isn't allowed to read. Usually deliberate, so these
    /// don't count as problems.
    pub skipped: usize,
    /// Things that should have been archived but weren't.
    pub problems: usize,
    /// Some private archived threads couldn't be listed (needs Manage Threads).
    pub private_threads_limited: bool,
}

/// Archives everything readable in one guild, merging it into the archive left
/// by earlier runs, and writes `data.json` and a browsable `archive.html`.
pub async fn archive_guild(
    discord: &Discord,
    out_root: &Path,
    guild: &Guild,
) -> Result<GuildReport> {
    let base = guild_dir(out_root, guild).await?;
    let images = base.join("images");
    tokio::fs::create_dir_all(&images)
        .await
        .with_context(|| format!("creating {}", images.display()))?;

    let mut server = load_existing(&base.join("data.json")).await?;
    server.name.clone_from(&guild.name);
    server.guild_id.clone_from(&guild.id);

    let mut run = GuildRun {
        discord,
        images,
        server,
        categories: HashMap::new(),
        visited: HashSet::new(),
        report: GuildReport {
            path: base.clone(),
            messages: 0,
            channels: 0,
            skipped: 0,
            problems: 0,
            private_threads_limited: false,
        },
    };
    run.archive_all(&guild.id).await?;

    let json = serde_json::to_vec_pretty(&run.server)?;
    write_atomic(&base.join("data.json"), &json).await?;
    let document = html::render(&run.server)?;
    write_atomic(&base.join("archive.html"), document.as_bytes()).await?;

    let mut report = run.report;
    report.channels = run.server.channels.len();
    report.messages = run.server.channels.values().map(|c| c.messages.len()).sum();
    Ok(report)
}

struct GuildRun<'a> {
    discord: &'a Discord,
    images: PathBuf,
    server: ServerData,
    categories: HashMap<String, Category>,
    /// Ids of the channels and threads handled so far in this run.
    visited: HashSet<String>,
    report: GuildReport,
}

impl GuildRun<'_> {
    async fn archive_all(&mut self, guild_id: &str) -> Result<()> {
        let mut channels = self.discord.channels(guild_id).await?;
        channels.sort_by_key(|c| c.position);
        for channel in &channels {
            let name = channel.display_name().to_string();
            if channel.is_category() {
                let category = Category {
                    name,
                    position: channel.position,
                };
                self.categories.insert(channel.id.clone(), category);
            } else {
                self.server.channel_names.insert(channel.id.clone(), name);
            }
        }

        // Role names only prettify mentions, so failing to get them isn't fatal.
        match self.discord.roles(guild_id).await {
            Ok(roles) => self
                .server
                .roles
                .extend(roles.into_iter().map(|r| (r.id, r.name))),
            Err(e) => self.problem(&format!("could not fetch role names: {e}")),
        }

        let mut active: HashMap<String, Vec<Channel>> = HashMap::new();
        match self.discord.active_threads(guild_id).await {
            Ok(threads) => {
                for thread in threads {
                    let parent = thread.parent_id.clone().unwrap_or_default();
                    active.entry(parent).or_default().push(thread);
                }
            }
            Err(e) => self.problem(&format!("could not list active threads: {e}")),
        }

        for channel in channels.iter().filter(|c| c.is_archivable()) {
            let readable = self.archive_channel(channel).await?;
            let mut threads = active.remove(&channel.id).unwrap_or_default();
            if readable {
                threads.extend(self.archived_threads(channel).await);
            }
            for thread in &threads {
                self.archive_channel(thread).await?;
            }
        }
        // Threads in channels we don't archive themselves, such as voice channels.
        for thread in active.values().flatten() {
            self.archive_channel(thread).await?;
        }

        self.revisit_missing().await
    }

    async fn archived_threads(&mut self, channel: &Channel) -> Vec<Channel> {
        match self.discord.archived_threads(channel).await {
            Ok(found) => {
                self.report.private_threads_limited |= found.private_limited;
                found.threads
            }
            Err(e) => {
                let note = if e.is_forbidden() {
                    "the bot isn't allowed to list this channel's archived threads".to_string()
                } else {
                    format!("could not list archived threads: {e}")
                };
                if e.is_forbidden() {
                    println!("      note: {note}");
                } else {
                    self.problem(&note);
                }
                if let Some(data) = self.server.channels.get_mut(&channel.id) {
                    data.note.get_or_insert(note);
                }
                Vec::new()
            }
        }
    }

    /// Archives one channel or thread. Returns whether the bot can read it.
    ///
    /// Only a rejected token is an error; anything else is noted on the channel
    /// so that one bad channel can't cost us the rest of the server.
    async fn archive_channel(&mut self, channel: &Channel) -> Result<bool> {
        // A thread archived mid-run can be listed as both active and archived.
        if !self.visited.insert(channel.id.clone()) {
            return Ok(true);
        }
        let name = channel.display_name().to_string();
        if channel.is_thread() {
            print!("      > {name} ... ");
        } else {
            print!("    #{name} ... ");
        }
        std::io::stdout().flush().ok();

        let (fetched, error) = if channel.holds_messages() {
            self.discord.all_messages(&channel.id).await
        } else {
            (Vec::new(), None)
        };
        let error = match error {
            Some(e) if e.is_unauthorized() => return Err(e.into()),
            other => other,
        };
        for message in &fetched {
            self.server.remember_users(message);
        }

        let mut fresh: Vec<MessageData> = fetched.into_iter().map(Into::into).collect();
        let failed_downloads = self.download_attachments(&mut fresh).await;

        let old = self.server.channels.remove(&channel.id).unwrap_or_default();
        let forbidden = error.as_ref().is_some_and(ApiError::is_forbidden);
        // Without Read Message History, Discord reports success with no messages.
        // Don't mistake that for everything having been deleted.
        let suspiciously_empty = error.is_none()
            && fresh.is_empty()
            && channel.holds_messages()
            && (channel.last_message_id.is_some() || old.messages.iter().any(|m| !m.deleted));
        let note = match &error {
            Some(_) if forbidden => Some("the bot doesn't have access to this channel".to_string()),
            Some(e) => Some(format!("incomplete: {e}")),
            None if suspiciously_empty => Some(
                "Discord returned no messages; the bot may lack Read Message History".to_string(),
            ),
            None => None,
        };

        let fetched_count = fresh.len();
        let complete = error.is_none() && !suspiciously_empty;
        let messages = merge_messages(old.messages, fresh, complete);
        let kept = messages.iter().filter(|m| m.deleted).count();

        if forbidden {
            println!("skipped");
            self.report.skipped += 1;
        } else if channel.holds_messages() {
            print!("{fetched_count} message(s)");
            if kept > 0 {
                print!(", plus {kept} kept that were deleted on Discord");
            }
            println!();
        } else {
            println!("forum");
        }
        if let Some(note) = &note {
            if error.is_some() && !forbidden {
                self.problem(note);
            } else {
                println!("      note: {note}");
            }
        }
        for failure in failed_downloads {
            self.problem(&format!("attachment not saved: {failure}"));
        }

        self.server
            .channel_names
            .insert(channel.id.clone(), name.clone());
        let category = channel
            .parent_id
            .as_ref()
            .and_then(|id| self.categories.get(id));
        self.server.channels.insert(
            channel.id.clone(),
            ChannelData {
                name,
                kind: channel.kind,
                position: channel.position,
                category: category.cloned(),
                parent_id: channel.parent_id.clone().filter(|_| channel.is_thread()),
                topic: channel.topic.clone().filter(|t| !t.is_empty()),
                deleted: false,
                note,
                messages,
            },
        );
        Ok(!forbidden)
    }

    /// Handles channels that are in the archive but weren't listed this time.
    /// Asking for each one tells a deletion apart from a thread that merely
    /// wasn't listed or a channel the bot lost access to.
    async fn revisit_missing(&mut self) -> Result<()> {
        let missing: Vec<String> = self
            .server
            .channels
            .iter()
            .filter(|(id, data)| !data.deleted && !self.visited.contains(*id))
            .map(|(id, _)| id.clone())
            .collect();

        for id in missing {
            let result = self.discord.channel(&id).await;
            let Some(data) = self.server.channels.get_mut(&id) else {
                continue;
            };
            match result {
                Ok(channel) if channel.is_thread() || channel.is_archivable() => {
                    self.archive_channel(&channel).await?;
                }
                // Turned into a kind of channel we don't archive.
                Ok(_) => {}
                Err(e) if e.is_unauthorized() => return Err(e.into()),
                Err(e) if e.is_not_found() => {
                    println!(
                        "    #{} was deleted on Discord; keeping the archived copy",
                        data.name
                    );
                    data.deleted = true;
                    data.note = None;
                }
                Err(e) if e.is_forbidden() => {
                    println!(
                        "    #{} is no longer accessible; keeping the archived copy",
                        data.name
                    );
                    data.note = Some("the bot no longer has access to this channel".to_string());
                    self.report.skipped += 1;
                }
                Err(e) => {
                    let note = format!("not updated: {e}");
                    let problem = format!("#{} {note}", data.name);
                    data.note = Some(note);
                    self.problem(&problem);
                }
            }
        }
        Ok(())
    }

    /// Downloads every attachment of the given messages, several at a time, and
    /// fills in where each one ended up. Returns a description of each failure.
    async fn download_attachments(&self, messages: &mut [MessageData]) -> Vec<String> {
        let mut jobs: Vec<(String, &mut AttachmentData)> = Vec::new();
        for message in messages {
            let forwarded = message
                .forwarded
                .iter_mut()
                .flat_map(|f| &mut f.attachments);
            for attachment in message.attachments.iter_mut().chain(forwarded) {
                jobs.push((message.id.clone(), attachment));
            }
        }

        futures::stream::iter(jobs)
            .map(|(message_id, attachment)| self.save_attachment(message_id, attachment))
            .buffer_unordered(DOWNLOAD_CONCURRENCY)
            .filter_map(std::future::ready)
            .collect()
            .await
    }

    /// Downloads a single attachment, skipping the network if we already have
    /// it. A failure is recorded on the attachment and returned.
    async fn save_attachment(
        &self,
        message_id: String,
        attachment: &mut AttachmentData,
    ) -> Option<String> {
        // Several files in a message often share a name (pasted screenshots are
        // all "image.png"), so the attachment id is needed to keep them apart.
        let safe = sanitize(&attachment.filename);
        let filename = format!("{message_id}_{}_{safe}", attachment.id);
        let dest = self.images.join(&filename);

        if !dest.exists() {
            let result = self.discord.download(&attachment.source_url, &dest).await;
            if let Err(e) = result {
                attachment.error = Some(e.to_string());
                return Some(format!("{}: {e}", attachment.filename));
            }
        }
        attachment.url = Some(format!("images/{filename}"));
        None
    }

    /// Reports something that should have been archived but wasn't.
    fn problem(&mut self, message: &str) {
        self.report.problems += 1;
        eprintln!("      warning: {message}");
    }
}

/// Finds or chooses the folder for a guild. Names aren't unique and can change,
/// so folders end in the guild id and an existing one is always reused.
async fn guild_dir(out_root: &Path, guild: &Guild) -> Result<PathBuf> {
    let suffix = format!("_{}", guild.id);
    let mut entries = tokio::fs::read_dir(out_root)
        .await
        .with_context(|| format!("reading {}", out_root.display()))?;
    while let Some(entry) = entries.next_entry().await? {
        if entry.file_name().to_string_lossy().ends_with(&suffix) && entry.path().is_dir() {
            return Ok(entry.path());
        }
    }

    let target = out_root.join(format!("{}{suffix}", sanitize(&guild.name)));

    // The first release named folders after the server alone. Adopt such a folder
    // if it really is this guild's, so its history carries over.
    let old = out_root.join(v0_1_dir_name(guild));
    let old_data = old.join("data.json");
    if load_existing(&old_data)
        .await
        .is_ok_and(|data| data.guild_id == guild.id)
    {
        tokio::fs::rename(&old, &target)
            .await
            .with_context(|| format!("renaming {} to {}", old.display(), target.display()))?;
    }
    Ok(target)
}

/// Loads the archive a previous run left behind, or an empty one if there is
/// none. An unreadable archive is an error: carrying on would overwrite it.
async fn load_existing(path: &Path) -> Result<ServerData> {
    match tokio::fs::read(path).await {
        Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "{} is damaged, and archiving now would overwrite it; move it elsewhere to start afresh",
                path.display()
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ServerData::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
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

/// Turns a string into a safe part of a single path component: no separators,
/// traversal or reserved characters, and not overly long. Letters and digits of
/// every script are kept. Long names lose their middle, preserving extensions.
fn sanitize(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches(['.', ' ']);
    if cleaned.is_empty() {
        return "unnamed".to_string();
    }
    if cleaned.len() <= MAX_NAME_BYTES {
        return cleaned.to_string();
    }
    let extension = cleaned.rfind('.').map_or("", |dot| &cleaned[dot..]);
    let extension = if extension.len() <= 16 { extension } else { "" };
    let mut end = MAX_NAME_BYTES - extension.len();
    while !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{extension}", &cleaned[..end])
}

/// The folder name version 0.1 gave a guild.
fn v0_1_dir_name(guild: &Guild) -> String {
    let cleaned: String = guild
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches(['.', ' ']);
    if cleaned.is_empty() {
        guild.id.clone()
    } else {
        cleaned.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_yields_safe_names() {
        assert_eq!(sanitize("report v2.pdf"), "report v2.pdf");
        assert_eq!(sanitize("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize("a:b*c?#%.png"), "a_b_c___.png");
        assert_eq!(sanitize("日本"), "日本");
        assert_eq!(sanitize("..."), "unnamed");
    }

    #[test]
    fn sanitize_shortens_long_names_but_keeps_the_extension() {
        for name in ["x".repeat(400) + ".png", "日".repeat(200) + ".png"] {
            let short = sanitize(&name);
            assert!(short.len() <= MAX_NAME_BYTES);
            assert!(short.ends_with(".png"));
        }
    }
}
