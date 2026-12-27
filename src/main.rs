mod archive;
mod discord;
mod html;
mod model;
#[cfg(test)]
mod tests;
mod token;

use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};

use crate::discord::{CurrentUser, Discord, Guild};

/// Permissions the bot needs when invited: View Channels + Read Message History.
const INVITE_PERMISSIONS: u64 = 66_560;
/// How many times to ask for a token before giving up.
const TOKEN_ATTEMPTS: usize = 5;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("\nError: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Returns whether everything the bot can access was archived.
async fn run() -> Result<bool> {
    println!("ServerSnap {}\n", env!("CARGO_PKG_VERSION"));

    let (discord, me) = authenticate().await?;
    println!();

    let guilds = discord.guilds().await.context("fetching your servers")?;
    if guilds.is_empty() {
        print_no_guilds(&me);
        return Ok(true);
    }

    match discord.has_message_content().await {
        Ok(true) => {}
        Ok(false) => print_intent_warning(),
        Err(e) => eprintln!("Couldn't check whether the Message Content Intent is on: {e}\n"),
    }

    let out_root = std::env::current_dir()?.join("servers");
    println!(
        "Found {} server(s). Archiving into {}\n",
        guilds.len(),
        out_root.display()
    );
    archive_guilds(&discord, &guilds, &out_root).await
}

/// Archives each guild in turn and prints a summary. Returns whether everything
/// the bot can access was archived.
async fn archive_guilds(discord: &Discord, guilds: &[Guild], out_root: &Path) -> Result<bool> {
    tokio::fs::create_dir_all(out_root)
        .await
        .with_context(|| format!("creating {}", out_root.display()))?;

    let mut messages = 0;
    let mut skipped = 0;
    let mut problems = 0;
    let mut failed: Vec<&str> = Vec::new();
    let mut private_threads_limited = false;

    for guild in guilds {
        println!("  {}", guild.name);
        match archive::archive_guild(discord, out_root, guild).await {
            Ok(report) => {
                messages += report.messages;
                skipped += report.skipped;
                problems += report.problems;
                private_threads_limited |= report.private_threads_limited;
                println!(
                    "  -> {} message(s) across {} channel(s) and thread(s): {}\n",
                    report.messages,
                    report.channels,
                    report.path.display()
                );
            }
            Err(e) => {
                failed.push(&guild.name);
                println!();
                eprintln!("  -> failed: {e:#}\n");
            }
        }
    }

    println!(
        "Done. {} of {} server(s) archived, holding {messages} message(s).",
        guilds.len() - failed.len(),
        guilds.len()
    );
    if skipped > 0 {
        println!("{skipped} channel(s) were skipped because the bot has no access to them.");
    }
    if private_threads_limited {
        println!(
            "Archived private threads the bot isn't a member of were not included; \
             listing those needs the Manage Threads permission."
        );
    }
    if problems > 0 {
        eprintln!("{problems} problem(s) left the archive incomplete — see the warnings above.");
    }
    if !failed.is_empty() {
        eprintln!("Failed server(s): {}", failed.join(", "));
    }
    Ok(failed.is_empty() && problems == 0)
}

/// Resolves a working token: try the saved one first, otherwise prompt (and
/// offer to save it once it's verified against Discord).
async fn authenticate() -> Result<(Discord, CurrentUser)> {
    if let Some(saved) = token::read_saved()? {
        if let Some((discord, user)) = try_token(&saved).await? {
            println!(
                "Authenticated as {} (using saved token).",
                user.display_name()
            );
            return Ok((discord, user));
        }
        println!("The saved token no longer works. Let's set it up again.\n");
    } else {
        print_first_run_help()?;
    }

    for _ in 0..TOKEN_ATTEMPTS {
        let token = token::prompt_token()?;
        if token.is_empty() {
            println!("No token entered — try again.\n");
        } else if let Some((discord, user)) = try_token(&token).await? {
            println!("Authenticated as {}.", user.display_name());
            offer_to_save(&token);
            return Ok((discord, user));
        } else {
            println!("Discord rejected that token. Please try again.\n");
        }
    }
    bail!("no working token after {TOKEN_ATTEMPTS} attempts");
}

/// Checks a token with Discord. `None` means that the token is bad; failing to
/// find out (no connection, Discord outage) is an error instead.
async fn try_token(token: &str) -> Result<Option<(Discord, CurrentUser)>> {
    let Ok(discord) = Discord::new(token) else {
        return Ok(None);
    };
    match discord.current_user().await {
        Ok(user) => Ok(Some((discord, user))),
        Err(e) if e.is_unauthorized() => Ok(None),
        Err(e) => Err(e).context("couldn't check the token with Discord, try again later"),
    }
}

fn offer_to_save(token: &str) {
    match token::confirm("Save this token next to the app for next time?") {
        Ok(true) => match token::save_token(token) {
            Ok(path) => println!("Saved to {} — keep this file private.", path.display()),
            Err(e) => eprintln!("Could not save token: {e:#}"),
        },
        Ok(false) => {}
        Err(e) => eprintln!("Could not read your answer: {e:#}"),
    }
}

fn print_first_run_help() -> Result<()> {
    let path = token::token_path()?;
    println!("No saved token found (looked for {}).", path.display());
    println!("You'll need a Discord *bot token*:");
    println!(
        "  1. Open https://discord.com/developers/applications and pick (or create) your app."
    );
    println!("  2. Under 'Bot', reveal/reset the token and copy it.");
    println!("  3. Enable the 'Message Content Intent' so message text can be archived.\n");
    Ok(())
}

fn print_intent_warning() {
    eprintln!("WARNING: the Message Content Intent is off for this bot.");
    eprintln!("Discord will withhold message text and attachments, so new messages will be");
    eprintln!("archived blank. Turn it on under 'Bot' at");
    eprintln!("https://discord.com/developers/applications and run ServerSnap again.\n");
}

fn print_no_guilds(me: &CurrentUser) {
    println!("This bot isn't in any servers yet.");
    println!(
        "Invite it (the bot's user id doubles as its client id), then run ServerSnap again:\n"
    );
    println!(
        "  https://discord.com/oauth2/authorize?client_id={}&scope=bot&permissions={}",
        me.id, INVITE_PERMISSIONS
    );
}
