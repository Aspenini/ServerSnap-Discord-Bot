mod archive;
mod discord;
mod html;
mod token;

use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::Semaphore;

use crate::discord::{CurrentUser, Discord};

/// Max attachment downloads in flight at once.
const DOWNLOAD_CONCURRENCY: usize = 8;
/// Permissions the bot needs when invited: View Channels + Read Message History.
const INVITE_PERMISSIONS: u64 = 66_560;

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("\nError: {e:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    println!("ServerSnap {}\n", env!("CARGO_PKG_VERSION"));

    let (discord, me) = authenticate().await?;
    println!();

    let guilds = discord.guilds().await.context("fetching your servers")?;
    if guilds.is_empty() {
        print_no_guilds(&me);
        return Ok(());
    }

    let out_root = std::env::current_dir()?.join("servers");
    tokio::fs::create_dir_all(&out_root)
        .await
        .with_context(|| format!("creating {}", out_root.display()))?;

    println!(
        "Found {} server(s). Archiving into {}\n",
        guilds.len(),
        out_root.display()
    );

    let downloads = Arc::new(Semaphore::new(DOWNLOAD_CONCURRENCY));
    let mut grand_total = 0usize;
    let mut failures = 0usize;

    for guild in &guilds {
        println!("  {}", guild.name);
        match archive::archive_guild(&discord, &out_root, &guild.id, &guild.name, &downloads).await
        {
            Ok(result) => {
                grand_total += result.messages;
                println!(
                    "  -> {} message(s) across {} channel(s): {}\n",
                    result.messages,
                    result.channels,
                    result.path.display()
                );
            }
            Err(e) => {
                failures += 1;
                eprintln!("  -> failed: {e:#}\n");
            }
        }
    }

    println!("Done. Archived {grand_total} message(s) from {} server(s).", guilds.len());
    if failures > 0 {
        println!("{failures} server(s) failed — see the messages above.");
    }
    Ok(())
}

/// Resolves a working token: try the saved one first, otherwise prompt (and
/// offer to save it once it's verified against Discord).
async fn authenticate() -> Result<(Discord, CurrentUser)> {
    if let Some(saved) = token::read_saved()? {
        let discord = Discord::new(saved)?;
        match discord.current_user().await {
            Ok(user) => {
                println!("Authenticated as {} (using saved token).", user.display_name());
                return Ok((discord, user));
            }
            Err(_) => println!("The saved token no longer works. Let's set it up again.\n"),
        }
    } else {
        print_first_run_help()?;
    }

    loop {
        let token = token::prompt_token()?;
        if token.is_empty() {
            println!("No token entered — try again.\n");
            continue;
        }

        let discord = Discord::new(token.clone())?;
        match discord.current_user().await {
            Ok(user) => {
                println!("Authenticated as {}.", user.display_name());
                offer_to_save(&token);
                return Ok((discord, user));
            }
            Err(e) => println!("That token didn't work ({e}). Please try again.\n"),
        }
    }
}

fn offer_to_save(token: &str) {
    match token::ask_yes_no("Save this token next to the app for next time?", true) {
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
    println!("  1. Open https://discord.com/developers/applications and pick (or create) your app.");
    println!("  2. Under 'Bot', reveal/reset the token and copy it.");
    println!("  3. Enable the 'Message Content Intent' so message text can be archived.\n");
    Ok(())
}

fn print_no_guilds(me: &CurrentUser) {
    println!("This bot isn't in any servers yet.");
    println!("Invite it (the bot's user id doubles as its client id), then run ServerSnap again:\n");
    println!(
        "  https://discord.com/oauth2/authorize?client_id={}&scope=bot&permissions={}",
        me.id, INVITE_PERMISSIONS
    );
}
