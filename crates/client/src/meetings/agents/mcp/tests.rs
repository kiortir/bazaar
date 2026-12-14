use super::*;

#[test]
fn no_audio_actions_files_or_query_injection() {
    assert_eq!(tools::list().len(), 4);
    assert!(tools::path("get_audio", None).is_none());
    assert!(tools::path("get_transcript", Some(&json!({"meeting_id":"../other"}))).is_none());
    assert!(tools::path("export_transcript", Some(&json!({"meeting_id":"test","path":"a"}))).is_none());
    assert_eq!(
        tools::path("search_transcripts", Some(&json!({"q":"a&server_id=b"}))).unwrap(),
        "/v1/search?q=a%26server_id%3Db"
    );
}

#[test]
fn protocol_is_line_delimited_notifications_are_silent_and_missing_client_is_explicit() {
    let root = tempfile::tempdir().unwrap();
    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":"list","method":"tools/list"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_meetings","arguments":{}}}"#,
        "\n"
    );
    let mut output = Vec::new();
    run(root.path(), "none", input.as_bytes(), &mut output).unwrap();
    let values = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(values.len(), 3);
    assert_eq!(values[0]["result"]["protocolVersion"], PROTOCOL);
    assert_eq!(values[1]["result"]["tools"].as_array().unwrap().len(), 4);
    assert_eq!(values[2]["result"]["structuredContent"]["error"], "client_unavailable");
    assert_eq!(values[2]["result"]["isError"], true);
}
