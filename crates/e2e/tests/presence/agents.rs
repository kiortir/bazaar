//! Сравнение MCP, локального HTTP и опубликованной участнику версии.
use kiotalk_client::{
    api::devices::jobs::history::History,
    meetings::agents::{Rights, Scope, Server, mcp},
};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};

pub(super) fn tool(root: &Path, key: &str, name: &str, args: &Value) -> Value {
    let mut input = Vec::new();
    for msg in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25",
            "clientInfo":{"name":"test","version":"1"},"capabilities":{}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":args}}),
    ] {
        serde_json::to_writer(&mut input, &msg).unwrap();
        input.push(b'\n');
    }
    let mut out = Vec::new();
    mcp::run(root, key, input.as_slice(), &mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    assert_eq!(out.lines().count(), 2);
    let reply: Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
    let data = reply["result"]["structuredContent"].clone();
    assert_eq!(
        serde_json::from_str::<Value>(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap(),
        data
    );
    data
}

pub(super) fn check(
    root: &Path,
    history: Arc<History>,
    session: &str,
    team: &str,
    meeting: &str,
    expected: &str,
    remove: impl FnOnce(),
) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(1)
        .build()
        .unwrap();
    let api = Server::start(history, session.into(), runtime.handle()).unwrap();
    let key = api
        .issue(Scope {
            name: "Проверка".into(),
            servers: [team.to_owned()].into_iter().collect(),
            lifetime: Duration::from_secs(120),
            rights: Rights {
                list: true,
                read: true,
                export: true,
                search: true,
            },
        })
        .unwrap();
    assert!(key.address.ip().is_loopback());
    api.connect_mcp(root, &key).unwrap();
    let file = root.join("agents").read_dir().unwrap().next().unwrap().unwrap().path();
    let encrypted = std::fs::read(&file).unwrap();
    assert!(!encrypted.windows(key.secret.len()).any(|w| w == key.secret.as_bytes()));
    let call = |name: &str, args: Value| tool(root, &key.id, name, &args);
    let list = call("list_meetings", json!({"server_id":team}));
    assert_eq!(list["items"][0]["meeting_id"], meeting, "{list}");
    let data: Value = serde_json::from_str(expected).unwrap();
    let text = call("get_transcript", json!({"meeting_id":meeting}));
    assert_eq!(text["segments"], data["segments"]);
    assert_eq!(text["revision"], data["revision"]);
    assert_eq!(text["status"], data["status"]);
    let query = text["segments"][0]["text"]
        .as_str()
        .unwrap_or("проверка")
        .chars()
        .take(20)
        .collect::<String>();
    let search = call("search_transcripts", json!({"server_id":team,"q":query}));
    assert!(search["items"].is_array(), "{search}");
    if text["segments"][0]["text"].is_string() {
        assert_eq!(search["items"][0]["meeting_id"], meeting);
    }
    let export = call("export_transcript", json!({"meeting_id":meeting,"format":"json"}));
    assert_eq!(export["content"], expected);
    assert!(api.active()[0].last_call.is_some());
    remove();
    assert_eq!(
        call("get_transcript", json!({"meeting_id":meeting}))["error"],
        "not_found"
    );
    assert_eq!(call("list_meetings", json!({}))["items"], json!([]));
    api.revoke(&key.id);
    assert!(!file.exists());
    assert_eq!(call("list_meetings", json!({}))["error"], "client_unavailable");
}
