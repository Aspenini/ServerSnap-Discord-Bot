use serde_json::Value;

/// Builds the full `archive.html` document for a guild.
///
/// The message data is embedded as a JSON blob and rendered client-side. Unlike
/// the original bot, the renderer builds DOM nodes with `textContent`, so
/// message content can never inject HTML/script into the archive (no XSS).
pub fn render(server_data: &Value) -> String {
    // Escaping `</` keeps a `</script>` inside message content from prematurely
    // closing the embedded data script tag.
    let data = serde_json::to_string(server_data)
        .unwrap_or_else(|_| "{}".to_string())
        .replace("</", "<\\/");

    TEMPLATE.replace("/*__SERVER_DATA__*/null", &data)
}

const TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Discord Archive</title>
<style>
  :root {
    --bg: #313338; --sidebar: #2b2d31; --sidebar-2: #1e1f22;
    --text: #dbdee1; --muted: #949ba4; --accent: #5865f2; --hover: #3f4147;
    --header: #f2f3f5;
  }
  * { box-sizing: border-box; }
  body { margin: 0; font-family: "gg sans", "Helvetica Neue", Helvetica, Arial, sans-serif;
    background: var(--bg); color: var(--text); height: 100vh; overflow: hidden; }
  .app { display: flex; height: 100vh; }
  .sidebar { width: 260px; background: var(--sidebar); display: flex; flex-direction: column;
    border-right: 1px solid var(--sidebar-2); }
  .server-name { padding: 16px; font-weight: 700; font-size: 16px; color: var(--header);
    border-bottom: 1px solid var(--sidebar-2); box-shadow: 0 1px 0 rgba(0,0,0,.2); }
  .search { padding: 8px 10px; }
  .search input { width: 100%; padding: 7px 9px; border-radius: 4px; border: none;
    background: var(--sidebar-2); color: var(--text); font-size: 14px; }
  .channels { flex: 1; overflow-y: auto; padding: 4px 8px; }
  .channel { display: flex; justify-content: space-between; align-items: center;
    cursor: pointer; padding: 7px 8px; margin: 1px 0; border-radius: 4px; color: var(--muted);
    font-size: 15px; }
  .channel:hover { background: var(--hover); color: var(--text); }
  .channel.active { background: var(--hover); color: #fff; }
  .channel .count { font-size: 11px; background: var(--sidebar-2); padding: 1px 6px;
    border-radius: 8px; color: var(--muted); }
  .main { flex: 1; display: flex; flex-direction: column; min-width: 0; }
  .topbar { padding: 14px 18px; font-weight: 700; color: var(--header);
    border-bottom: 1px solid var(--sidebar-2); box-shadow: 0 1px 0 rgba(0,0,0,.2); }
  .messages { flex: 1; overflow-y: auto; padding: 16px 18px; }
  .msg { display: flex; gap: 14px; padding: 6px 0; }
  .avatar { width: 40px; height: 40px; border-radius: 50%; background: var(--accent);
    display: flex; align-items: center; justify-content: center; color: #fff; font-weight: 600;
    flex-shrink: 0; text-transform: uppercase; }
  .msg-body { min-width: 0; }
  .msg-head { display: flex; align-items: baseline; gap: 8px; }
  .author { color: var(--header); font-weight: 600; }
  .timestamp { color: var(--muted); font-size: 12px; }
  .content { white-space: pre-wrap; word-wrap: break-word; line-height: 1.375; margin-top: 2px; }
  .attachments { margin-top: 6px; display: flex; flex-wrap: wrap; gap: 8px; }
  .attachments img { max-width: 420px; max-height: 320px; border-radius: 8px; display: block; }
  .attachments a { color: var(--accent); text-decoration: none; }
  .empty { color: var(--muted); padding: 40px; text-align: center; }
  .messages::-webkit-scrollbar, .channels::-webkit-scrollbar { width: 8px; }
  .messages::-webkit-scrollbar-thumb, .channels::-webkit-scrollbar-thumb {
    background: var(--sidebar-2); border-radius: 4px; }
</style>
</head>
<body>
<div class="app">
  <div class="sidebar">
    <div class="server-name" id="server-name"></div>
    <div class="search"><input id="search" type="text" placeholder="Filter channels"></div>
    <div class="channels" id="channels"></div>
  </div>
  <div class="main">
    <div class="topbar" id="topbar">Select a channel</div>
    <div class="messages" id="messages">
      <div class="empty">Select a channel to view its messages.</div>
    </div>
  </div>
</div>
<script>
const SERVER_DATA = /*__SERVER_DATA__*/null;

function el(tag, className, text) {
  const n = document.createElement(tag);
  if (className) n.className = className;
  if (text != null) n.textContent = text;
  return n;
}

function fmtTime(iso) {
  const d = new Date(iso);
  return isNaN(d) ? iso : d.toLocaleString();
}

function sortedChannels() {
  return Object.entries(SERVER_DATA.channels || {})
    .sort((a, b) => (a[1].name || "").localeCompare(b[1].name || ""));
}

let activeId = null;

function renderMessages(channelId) {
  activeId = channelId;
  const channel = SERVER_DATA.channels[channelId];
  document.querySelectorAll(".channel").forEach(c =>
    c.classList.toggle("active", c.dataset.id === channelId));
  document.getElementById("topbar").textContent = "# " + (channel.name || channelId);

  const container = document.getElementById("messages");
  container.innerHTML = "";
  const msgs = channel.messages || [];
  if (!msgs.length) {
    container.appendChild(el("div", "empty", "No messages archived in this channel yet."));
    return;
  }

  for (const m of msgs) {
    const row = el("div", "msg");
    const initial = (m.author || "?").trim().charAt(0) || "?";
    row.appendChild(el("div", "avatar", initial));

    const body = el("div", "msg-body");
    const head = el("div", "msg-head");
    head.appendChild(el("span", "author", m.author || "Unknown"));
    head.appendChild(el("span", "timestamp", fmtTime(m.timestamp)));
    body.appendChild(head);

    if (m.content) body.appendChild(el("div", "content", m.content));

    if (m.attachments && m.attachments.length) {
      const box = el("div", "attachments");
      for (const a of m.attachments) {
        if (/\.(png|jpe?g|gif|webp)$/i.test(a.filename)) {
          const img = el("img");
          img.src = a.url;
          img.alt = a.filename;
          img.loading = "lazy";
          box.appendChild(img);
        } else {
          const link = el("a", null, a.filename);
          link.href = a.url;
          box.appendChild(link);
        }
      }
      body.appendChild(box);
    }
    row.appendChild(body);
    container.appendChild(row);
  }
  container.scrollTop = container.scrollHeight;
}

function renderChannels(filter) {
  const list = document.getElementById("channels");
  list.innerHTML = "";
  const q = (filter || "").toLowerCase();
  for (const [id, channel] of sortedChannels()) {
    const name = channel.name || id;
    if (q && !name.toLowerCase().includes(q)) continue;
    const item = el("div", "channel");
    item.dataset.id = id;
    if (id === activeId) item.classList.add("active");
    item.appendChild(el("span", null, "# " + name));
    item.appendChild(el("span", "count", String((channel.messages || []).length)));
    item.addEventListener("click", () => renderMessages(id));
    list.appendChild(item);
  }
}

function init() {
  document.getElementById("server-name").textContent = SERVER_DATA.name || "Discord Archive";
  document.title = (SERVER_DATA.name || "Discord") + " - Archive";
  renderChannels("");
  document.getElementById("search").addEventListener("input", e => renderChannels(e.target.value));
  const first = sortedChannels()[0];
  if (first) renderMessages(first[0]);
}

init();
</script>
</body>
</html>
"##;
