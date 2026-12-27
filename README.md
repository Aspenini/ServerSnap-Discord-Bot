# ServerSnap

A small, zero-argument **CLI tool** that archives Discord servers into
self-contained, browsable HTML snapshots. Run it whenever you want a fresh
snapshot — it is not a bot that sits running in the background.

Written in Rust (2024 edition), it talks to the Discord REST API directly, so
it has a tiny dependency footprint and no gateway/websocket connection.

## What it does

- On launch it finds (or asks for) your bot token and authenticates.
- It archives every text and announcement channel, forum post and thread the bot
  can read, in every server the bot is in. That includes replies, forwards,
  embeds, reactions, polls, sticker names and edit times.
- For each server it writes:
  - `archive.html` — a browsable, Discord-styled viewer with message search, a
    channel filter and inline images. It works offline and loads nothing from
    the internet.
  - `data.json` — the full structured export.
  - `images/` — every downloaded attachment.
- Then it exits.

## Running it again

Each run updates the existing archive instead of replacing it:

- Messages, channels and threads that were deleted on Discord since the last run
  stay in the archive, marked as deleted.
- Edited messages are updated to their latest text; earlier versions aren't kept.
- Message history is read in full every time, because that's the only way to
  notice edits and deletions. Attachments are downloaded only once.
- If a channel can't be read, what was archived before is left as it was.

## Token handling (no config editing)

- On first run, if there's no token saved next to the executable, ServerSnap
  prompts you to paste your bot token (input is hidden).
- The token is verified against Discord before anything else happens.
- Once verified, it asks whether to save the token to `serversnap.token` next to
  the executable (permissions restricted to your user on Unix). On later runs the
  saved token is used automatically.
- If the saved token ever stops working, ServerSnap simply asks for a new one.

## Setup

1. Install [Rust](https://rustup.rs/) (1.85+ for the 2024 edition).
2. Build the release binary:

```bash
cargo build --release
```

The executable is at `target/release/serversnap` (`.exe` on Windows). Copy it
wherever you like: the token file is stored next to the executable, while the
`servers/` output is created in the directory you run it from.

On Windows it's fully self-contained: a single file that needs no installer and
no Visual C++ Redistributable.

### Packaging a release

```bash
cargo xtask dist
```

This builds the release and puts two things in `target/dist/`: the executable, and
a portable zip of it with this README and the license, named like
`serversnap-0.1.0-windows-x86_64.zip`. It packages for the system it runs on and
needs Rust 1.89+.

### Tests

Run the tests with `cargo test`; they use a local mock and never contact Discord.

## Getting a bot token

1. Open the [Discord Developer Portal](https://discord.com/developers/applications)
   and create (or pick) an application.
2. Under **Bot**, reveal/reset the token and copy it.
3. Enable the **Message Content Intent** so message text can be archived.
   ServerSnap warns you if it's off.
4. Invite the bot to your server(s). If the bot isn't in any servers yet,
   ServerSnap prints a ready-to-use invite link (needs *View Channels* and
   *Read Message History*). Archived private threads the bot isn't a member of
   can only be listed with *Manage Threads*, which the link doesn't ask for.

## Usage

```bash
serversnap
```

That's it — no flags, no config files. Archives land in a `servers/` folder in
the current directory:

```
servers/
  └── <server name>_<server id>/
      ├── images/       downloaded attachments
      ├── data.json     full structured export
      └── archive.html  browsable archive (open in any browser)
```

The folder keeps its name if the server is renamed later. Folders made by the
first version, named after the server only, are renamed and carried over.

The exit code is `0` if everything the bot has access to was archived, and `1` if
anything went wrong, so scheduled runs can be monitored. Channels the bot isn't
allowed to read are listed as skipped and don't count as a failure.

## Notes

- `429` rate limits are waited out automatically, and network errors and Discord
  outages are retried a few times.
- Up to 8 attachments download at once. One that can't be saved is recorded in the
  archive with the reason, and tried again on the next run.
- Images inside embeds are linked, not downloaded.
- The text chat of voice and stage channels isn't archived.
- `serversnap.token` contains a secret — it is git-ignored; don't share it.

## License

[MIT License](LICENSE)
