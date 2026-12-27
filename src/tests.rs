//! End-to-end tests of archiving against a small in-process mock of Discord.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::archive::{GuildReport, archive_guild};
use crate::discord::{Discord, Guild};

const GUILD: &str = "10";

#[derive(Default)]
struct State {
    /// Responses per path (including the query). They are served in order, and
    /// the last one repeats.
    routes: HashMap<String, Vec<(u16, String)>>,
    requests: Vec<String>,
    downloads_in_flight: usize,
    max_downloads_in_flight: usize,
}

struct Mock {
    base: String,
    state: Arc<Mutex<State>>,
    out: TempDir,
}

impl Mock {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, shared.clone()));
            }
        });
        Self {
            base,
            state,
            out: tempfile::tempdir().unwrap(),
        }
    }

    /// Sets the responses for a path, replacing any earlier ones.
    fn on(&self, path: &str, responses: &[(u16, Value)]) {
        let responses = responses.iter().map(|(s, b)| (*s, b.to_string())).collect();
        self.state
            .lock()
            .unwrap()
            .routes
            .insert(path.to_string(), responses);
    }

    fn channels(&self, channels: Value) {
        self.on(&format!("/guilds/{GUILD}/channels"), &[(200, channels)]);
    }

    fn messages(&self, channel: &str, messages: Value) {
        self.on(&messages_path(channel), &[(200, messages)]);
    }

    fn requests(&self, path: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|r| *r == path)
            .count()
    }

    fn discord(&self) -> Discord {
        Discord::with_base("token", &self.base, Duration::from_millis(1)).unwrap()
    }

    async fn try_archive(&self, id: &str, name: &str) -> anyhow::Result<GuildReport> {
        let guild = Guild {
            id: id.to_string(),
            name: name.to_string(),
        };
        archive_guild(&self.discord(), self.out.path(), &guild).await
    }

    async fn archive(&self) -> (GuildReport, Value) {
        let report = self.try_archive(GUILD, "Srv").await.unwrap();
        let data = read_data(&report.path);
        (report, data)
    }
}

async fn serve(mut stream: TcpStream, state: Arc<Mutex<State>>) {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        match stream.read_u8().await {
            Ok(byte) => request.push(byte),
            Err(_) => return,
        }
    }
    let request = String::from_utf8(request).unwrap();
    let path = request.split(' ').nth(1).unwrap().to_string();
    let is_download = path.starts_with("/cdn/");
    let authorized = request.to_lowercase().contains("\r\nauthorization:");
    // The token belongs in API calls, and must never leak to the CDN.
    assert_eq!(authorized, !is_download, "wrong authorization for {path}");

    let (status, body) = {
        let mut state = state.lock().unwrap();
        state.requests.push(path.clone());
        if is_download {
            state.downloads_in_flight += 1;
            state.max_downloads_in_flight =
                state.max_downloads_in_flight.max(state.downloads_in_flight);
        }
        match state.routes.get_mut(&path) {
            Some(responses) if responses.len() > 1 => responses.remove(0),
            Some(responses) => responses[0].clone(),
            None if is_download => (200, path.clone()),
            None if path.contains("/threads/") => {
                (200, json!({"threads": [], "has_more": false}).to_string())
            }
            None if path.ends_with("/roles") => (200, "[]".to_string()),
            None => (404, json!({"message": "Unknown"}).to_string()),
        }
    };
    if is_download {
        tokio::time::sleep(Duration::from_millis(50)).await;
        state.lock().unwrap().downloads_in_flight -= 1;
    }
    let response = format!(
        "HTTP/1.1 {status} X\r\nretry-after: 0\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.ok();
}

fn messages_path(channel: &str) -> String {
    format!("/channels/{channel}/messages?limit=100")
}

fn channel(id: &str, name: &str) -> Value {
    json!({"id": id, "name": name, "type": 0})
}

fn thread(id: &str, name: &str, parent: &str) -> Value {
    json!({"id": id, "name": name, "type": 11, "parent_id": parent,
           "thread_metadata": {"archive_timestamp": format!("2026-01-01T00:00:{id}+00:00")}})
}

fn message(id: u64, content: &str) -> Value {
    json!({"id": id.to_string(), "content": content, "timestamp": "2026-01-01T00:00:00Z",
           "author": {"id": "1", "username": "ann"}})
}

fn with_files(mut message: Value, base: &str, files: &[(&str, &str)]) -> Value {
    message["attachments"] = files
        .iter()
        .map(|(id, name)| json!({"id": id, "filename": name, "url": format!("{base}/cdn/{id}")}))
        .collect();
    message
}

fn read_data(dir: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join("data.json")).unwrap()).unwrap()
}

/// The contents of a channel's messages, with `-` in front of deleted ones.
fn contents(data: &Value, channel: &str) -> Vec<String> {
    let messages = data["channels"][channel]["messages"].as_array().unwrap();
    messages
        .iter()
        .map(|m| {
            let mark = if m["deleted"] == json!(true) { "-" } else { "" };
            format!("{mark}{}", m["content"].as_str().unwrap())
        })
        .collect()
}

#[tokio::test]
async fn a_forbidden_channel_does_not_stop_the_rest() {
    let mock = Mock::start().await;
    mock.channels(json!([channel("1", "staff"), channel("2", "general")]));
    mock.on(
        &messages_path("1"),
        &[(403, json!({"message": "Missing Access"}))],
    );
    mock.messages("2", json!([message(5, "hi")]));

    let (report, data) = mock.archive().await;
    assert_eq!(contents(&data, "2"), ["hi"]);
    assert!(
        data["channels"]["1"]["note"]
            .as_str()
            .unwrap()
            .contains("access")
    );
    assert_eq!((report.skipped, report.problems), (1, 0));
}

#[tokio::test]
async fn temporary_errors_and_rate_limits_are_retried() {
    let mock = Mock::start().await;
    mock.channels(json!([channel("1", "general")]));
    let page: Vec<Value> = (101..=200).rev().map(|i| message(i, "new")).collect();
    mock.messages("1", json!(page));
    mock.on(
        "/channels/1/messages?limit=100&before=101",
        &[
            (502, json!({})),
            (429, json!({})),
            (503, json!({})),
            (200, json!([message(7, "first")])),
        ],
    );

    let (report, data) = mock.archive().await;
    let contents = contents(&data, "1");
    assert_eq!((contents.len(), contents[0].as_str()), (101, "first"));
    assert_eq!(report.problems, 0);
}

#[tokio::test]
async fn deleted_messages_and_channels_are_kept_and_marked() {
    let mock = Mock::start().await;
    mock.channels(json!([channel("1", "general"), channel("2", "old")]));
    mock.messages("1", json!([message(6, "stays"), message(5, "goes")]));
    mock.messages("2", json!([message(9, "precious")]));
    mock.archive().await;

    mock.channels(json!([channel("1", "general")]));
    mock.messages("1", json!([message(10, "newer"), message(6, "edited")]));
    for _ in 0..2 {
        let (report, data) = mock.archive().await;
        assert_eq!(contents(&data, "1"), ["-goes", "edited", "newer"]);
        assert_eq!(contents(&data, "2"), ["precious"]);
        assert_eq!(data["channels"]["2"]["deleted"], json!(true));
        assert_eq!(report.problems, 0);
    }
}

#[tokio::test]
async fn a_failed_fetch_does_not_mark_messages_deleted() {
    let mock = Mock::start().await;
    mock.channels(json!([channel("1", "general")]));
    mock.messages("1", json!([message(5, "hi")]));
    mock.archive().await;

    // 200 with no messages is what a missing Read Message History looks like.
    for (response, problems) in [(500, 1), (403, 0), (200, 0)] {
        mock.on(&messages_path("1"), &[(response, json!([]))]);
        let (report, data) = mock.archive().await;
        assert_eq!(contents(&data, "1"), ["hi"], "after a {response}");
        assert!(data["channels"]["1"]["note"].is_string());
        assert_eq!(report.problems, problems);
    }
}

#[tokio::test]
async fn losing_the_content_intent_does_not_blank_the_archive() {
    let mock = Mock::start().await;
    mock.channels(json!([channel("1", "general")]));
    mock.messages("1", json!([message(5, "hi")]));
    mock.archive().await;

    mock.messages("1", json!([message(6, ""), message(5, "")]));
    let (_, data) = mock.archive().await;
    assert_eq!(contents(&data, "1"), ["hi", ""]);
}

#[tokio::test]
async fn servers_with_the_same_name_get_their_own_folders() {
    let mock = Mock::start().await;
    for id in ["1", "2"] {
        mock.on(&format!("/guilds/{id}/channels"), &[(200, json!([]))]);
    }
    let first = mock.try_archive("1", "日本").await.unwrap();
    let second = mock.try_archive("2", "日本").await.unwrap();
    assert_ne!(first.path, second.path);

    let renamed = mock.try_archive("1", "New name").await.unwrap();
    assert_eq!(renamed.path, first.path);
}

#[tokio::test]
async fn archives_from_the_first_release_are_carried_over() {
    let mock = Mock::start().await;
    let old: PathBuf = mock.out.path().join("Srv");
    std::fs::create_dir_all(&old).unwrap();
    let data = json!({"name": "Srv", "guild_id": GUILD, "channels": {"1": {"name": "general",
        "messages": [{"id": "5", "author": "ann", "author_id": "1", "content": "ancient",
            "timestamp": "2026-01-01T00:00:00Z", "attachments": [{"filename": "5_a.png",
                "url": "images/5_a.png", "source_url": "https://cdn.example/a.png"}]}]}}});
    std::fs::write(old.join("data.json"), data.to_string()).unwrap();

    mock.channels(json!([channel("1", "general")]));
    mock.messages("1", json!([message(6, "new")]));
    let (_, data) = mock.archive().await;
    assert_eq!(contents(&data, "1"), ["-ancient", "new"]);
    assert_eq!(
        data["channels"]["1"]["messages"][0]["attachments"][0]["url"],
        "images/5_a.png"
    );
    assert!(!old.exists());
}

#[tokio::test]
async fn a_damaged_archive_is_not_overwritten() {
    let mock = Mock::start().await;
    mock.channels(json!([]));
    let (report, _) = mock.archive().await;
    let path = report.path.join("data.json");
    std::fs::write(&path, "{ truncated").unwrap();

    assert!(mock.try_archive(GUILD, "Srv").await.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ truncated");
}

#[tokio::test]
async fn attachments_with_the_same_name_are_kept_apart_and_fetched_once() {
    let mock = Mock::start().await;
    mock.channels(json!([channel("1", "general")]));
    let files = [("71", "image.png"), ("72", "image.png")];
    mock.messages("1", json!([with_files(message(5, ""), &mock.base, &files)]));

    for _ in 0..2 {
        let (report, data) = mock.archive().await;
        for (i, (id, _)) in files.iter().enumerate() {
            let url = &data["channels"]["1"]["messages"][0]["attachments"][i]["url"];
            let saved = std::fs::read_to_string(report.path.join(url.as_str().unwrap())).unwrap();
            assert_eq!(saved, format!("/cdn/{id}"));
        }
    }
    assert_eq!(mock.requests("/cdn/71"), 1);
}

#[tokio::test]
async fn a_failed_download_is_recorded() {
    let mock = Mock::start().await;
    mock.channels(json!([channel("1", "general")]));
    mock.messages(
        "1",
        json!([with_files(
            message(5, ""),
            &mock.base,
            &[("71", "report.pdf")]
        )]),
    );
    mock.on("/cdn/71", &[(404, json!({}))]);

    let (report, data) = mock.archive().await;
    let attachment = &data["channels"]["1"]["messages"][0]["attachments"][0];
    assert_eq!(attachment["filename"], "report.pdf");
    assert_eq!(attachment["url"], Value::Null);
    assert!(attachment["error"].as_str().unwrap().contains("404"));
    assert_eq!(report.problems, 1);
    assert_eq!(
        std::fs::read_dir(report.path.join("images"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn downloads_run_in_parallel_across_messages_but_bounded() {
    let mock = Mock::start().await;
    mock.channels(json!([channel("1", "general")]));
    let messages: Vec<Value> = (100..124)
        .rev()
        .map(|i| with_files(message(i, ""), &mock.base, &[(&i.to_string(), "a.png")]))
        .collect();
    mock.messages("1", json!(messages));

    mock.archive().await;
    let max = mock.state.lock().unwrap().max_downloads_in_flight;
    assert!((2..=8).contains(&max), "{max} at once");
}

#[tokio::test]
async fn threads_and_forum_posts_are_archived() {
    let mock = Mock::start().await;
    mock.channels(json!([
        channel("1", "general"),
        {"id": "2", "name": "help", "type": 15},
    ]));
    mock.messages("1", json!([message(5, "hi")]));
    let active = json!({"threads": [thread("30", "active", "1")]});
    mock.on(&format!("/guilds/{GUILD}/threads/active"), &[(200, active)]);
    // Archived threads come in pages, and "+" in the cursor must be escaped.
    let archived = "/channels/2/threads/archived/public?limit=100";
    let first = json!({"threads": [thread("41", "post one", "2")], "has_more": true});
    let second = json!({"threads": [thread("40", "post two", "2")], "has_more": false});
    mock.on(archived, &[(200, first)]);
    mock.on(
        &format!("{archived}&before=2026-01-01T00:00:41%2B00:00"),
        &[(200, second)],
    );
    // Without Manage Threads, only private threads the bot has joined are listed.
    mock.on(
        "/channels/1/threads/archived/private?limit=100",
        &[(403, json!({}))],
    );
    let joined = json!({"threads": [thread("50", "secret", "1")], "has_more": false});
    mock.on(
        "/channels/1/users/@me/threads/archived/private?limit=100",
        &[(200, joined)],
    );
    for id in ["30", "40", "41", "50"] {
        mock.messages(id, json!([message(9, &format!("in {id}"))]));
    }

    let (report, data) = mock.archive().await;
    for (id, parent) in [("30", "1"), ("40", "2"), ("41", "2"), ("50", "1")] {
        assert_eq!(contents(&data, id), [format!("in {id}")]);
        assert_eq!(data["channels"][id]["parent_id"], parent);
    }
    assert!(report.private_threads_limited);
    assert_eq!(report.problems, 0);
    // Asking a forum for messages is an error on Discord.
    assert_eq!(mock.requests(&messages_path("2")), 0);
}

#[tokio::test]
async fn everything_in_a_message_is_archived() {
    let mock = Mock::start().await;
    mock.channels(json!([
        {"id": "9", "name": "Info", "type": 4, "position": 3},
        {"id": "1", "name": "general", "type": 0, "parent_id": "9", "topic": "Welcome"},
    ]));
    mock.on(
        &format!("/guilds/{GUILD}/roles"),
        &[(200, json!([{"id": "8", "name": "Mods"}]))],
    );
    let mut reply = message(6, "<@2> <@&8>");
    reply["type"] = json!(19);
    reply["edited_timestamp"] = json!("2026-01-02T00:00:00Z");
    reply["mentions"] = json!([{"id": "2", "username": "bob", "global_name": "Bob"}]);
    reply["message_reference"] = json!({"type": 0, "message_id": "5", "channel_id": "1"});
    reply["embeds"] = json!([{"title": "An embed"}]);
    reply["reactions"] = json!([{"count": 2, "emoji": {"id": null, "name": "👍"}},
                                {"count": 1, "emoji": {"id": "3", "name": "blob"}}]);
    reply["sticker_items"] = json!([{"id": "4", "name": "Wave", "format_type": 1}]);
    let mut forward = message(7, "");
    forward["message_reference"] = json!({"type": 1, "message_id": "1", "channel_id": "99"});
    forward["message_snapshots"] = json!([{"message":
        with_files(json!({"content": "original"}), &mock.base, &[("71", "f.txt")])}]);
    mock.messages("1", json!([forward, reply]));

    let (_, data) = mock.archive().await;
    let channel = &data["channels"]["1"];
    assert_eq!(channel["category"], json!({"name": "Info", "position": 3}));
    assert_eq!(channel["topic"], "Welcome");
    assert_eq!(
        (&data["users"]["2"], &data["roles"]["8"]),
        (&json!("Bob"), &json!("Mods"))
    );
    let reply = &channel["messages"][0];
    assert_eq!(reply["reply_to"]["message_id"], "5");
    assert_eq!(reply["edited"], "2026-01-02T00:00:00Z");
    assert_eq!(reply["embeds"][0]["title"], "An embed");
    assert_eq!(
        reply["reactions"][1],
        json!({"emoji": ":blob:", "count": 1})
    );
    assert_eq!(reply["stickers"], json!(["Wave"]));
    let forward = &channel["messages"][1];
    assert_eq!(forward["reply_to"], Value::Null);
    assert_eq!(forward["forwarded"][0]["content"], "original");
    assert!(forward["forwarded"][0]["attachments"][0]["url"].is_string());
}

#[tokio::test]
async fn only_a_401_means_the_token_is_bad() {
    let mock = Mock::start().await;
    mock.on("/users/@me", &[(503, json!({}))]);
    assert!(
        !mock
            .discord()
            .current_user()
            .await
            .unwrap_err()
            .is_unauthorized()
    );
    mock.on("/users/@me", &[(401, json!({}))]);
    assert!(
        mock.discord()
            .current_user()
            .await
            .unwrap_err()
            .is_unauthorized()
    );
}

#[tokio::test]
async fn servers_are_listed_beyond_the_first_page() {
    let mock = Mock::start().await;
    let page = |ids: std::ops::Range<u32>| -> Value {
        ids.map(|i| json!({"id": i.to_string(), "name": "s"}))
            .collect()
    };
    mock.on("/users/@me/guilds?limit=200", &[(200, page(100..300))]);
    mock.on(
        "/users/@me/guilds?limit=200&after=299",
        &[(200, page(300..305))],
    );
    assert_eq!(mock.discord().guilds().await.unwrap().len(), 205);
}

#[tokio::test]
async fn the_content_intent_is_detected() {
    let mock = Mock::start().await;
    for (flags, expected) in [(0, false), (1 << 18, true), (1 << 19, true)] {
        mock.on("/applications/@me", &[(200, json!({"flags": flags}))]);
        assert_eq!(
            mock.discord().has_message_content().await.unwrap(),
            expected
        );
    }
}
