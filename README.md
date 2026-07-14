# ServerSnap

A small, zero-argument **CLI tool** that archives Discord servers into
self-contained, browsable HTML snapshots. Run it whenever you want a fresh
snapshot — it is not a bot that sits running in the background.

Written in Rust (2024 edition), it talks to the Discord REST API directly, so
it has a tiny dependency footprint and no gateway/websocket connection.

## What it does

- On launch it finds (or asks for) your bot token and authenticates.
- It archives every text/announcement channel in every server the bot is in.
- For each server it writes:
  - `archive.html` — a browsable, Discord-styled viewer (channel filter,
    per-channel message counts, inline images).
  - `data.json` — the full structured export.
  - `images/` — every downloaded attachment (skipped if already present, so
    re-running is fast and incremental).
- Then it exits.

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
wherever you like — the token file and `servers/` output are created relative to
where you run it.

## Getting a bot token

1. Open the [Discord Developer Portal](https://discord.com/developers/applications)
   and create (or pick) an application.
2. Under **Bot**, reveal/reset the token and copy it.
3. Enable the **Message Content Intent** so message text can be archived.
4. Invite the bot to your server(s). If the bot isn't in any servers yet,
   ServerSnap prints a ready-to-use invite link (needs *View Channels* and
   *Read Message History*).

## Usage

```bash
serversnap
```

That's it — no flags, no config files. Archives land in a `servers/` folder in
the current directory:

```
servers/
  └── <server name>/
      ├── images/       downloaded attachments
      ├── data.json     full structured export
      └── archive.html  browsable archive (open in any browser)
```

## Notes

- Message history is fetched oldest-first and paginated 100 at a time; `429`
  rate limits are waited out automatically.
- Attachments download concurrently (bounded) and are de-duplicated on disk.
- `serversnap.token` contains a secret — it is git-ignored; don't share it.

## License

MIT License
