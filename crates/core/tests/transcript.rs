//! Сборка стенограммы по примеру двух говорящих из комплекта контрактов.
#![expect(clippy::unwrap_used, reason = "синтетические данные приёмки")]

use kiotalk_core::{
    recording::manifest::Manifest,
    transcript::{Backend, Engine, Language, Revision, Status, TranscriptError, assemble, worker::TrackResult},
};
use serde_json::{Value, json};

const RESULT: &[u8] = include_bytes!("fixtures/transcription/examples/worker-result.json");

fn manifest() -> Manifest {
    serde_json::from_str(include_str!("fixtures/transcription/examples/manifest-v2.json")).unwrap()
}

fn revision() -> Revision {
    Revision {
        server_id: "team-a".into(),
        meeting_id: "meeting-1".into(),
        revision: 1,
        input_hash: "5c4da5e1ed02215a8d013a79c78f783954fe66607f9fd9eb8484455b93aca9e4".into(),
        author_id: "person-a".into(),
        performer_id: "person-b".into(),
        engine: Engine {
            build: "example-1".into(),
            model: "small".into(),
            backend: Backend::Vulkan,
            language: Language::Ru,
        },
    }
}

fn reply(track: &str, segments: &Value) -> TrackResult {
    let bytes = serde_json::to_vec(
        &json!({"protocol":1,"type":"result","request_id":track,"track_id":track,
        "parts":0,"language":"ru","segments":segments}),
    )
    .unwrap();
    TrackResult::read(track, track, [bytes.as_slice()]).unwrap()
}

fn anna() -> TrackResult {
    reply("track-a", &json!([{"start_ms":900,"end_ms":1800,"text":"Начинаем?"}]))
}

fn boris() -> TrackResult {
    TrackResult::read("request-2", "track-b", [RESULT]).unwrap()
}

#[test]
fn overlapping_replies_match_the_contract_in_either_order() {
    let expected: Value =
        serde_json::from_str(include_str!("fixtures/transcription/examples/transcript.json")).unwrap();
    for replies in [vec![boris(), anna()], vec![anna(), boris()]] {
        let text = assemble(&manifest(), revision(), replies).unwrap();
        assert_eq!((text.segments[1].start_ms, text.segments[1].end_ms), (1463, 2763));
        assert_eq!(serde_json::to_value(text).unwrap(), expected);
    }
}

#[test]
fn ties_keep_both_accounts_and_preserve_order_on_each_track() {
    let mut recording = manifest();
    recording.participants[1].name = "Анна".into();
    let first = reply(
        "track-a",
        &json!([
            {"start_ms":1463,"end_ms":1800,"text":"Один"},
            {"start_ms":1463,"end_ms":1801,"text":"Два"}
        ]),
    );
    let text = assemble(&recording, revision(), vec![boris(), first]).unwrap();
    assert_eq!(text.segments[0].text, "Один");
    assert_eq!(text.segments[1].text, "Два");
    assert_eq!(text.segments[2].account_id, "person-b");
    assert_eq!(text.segments[2].name, "Анна");
}

#[test]
fn only_explicit_success_on_all_tracks_can_mean_silence() {
    let silence = || reply("track-a", &json!([]));
    let silent = assemble(&manifest(), revision(), vec![silence(), reply("track-b", &json!([]))]).unwrap();
    assert_eq!(silent.status, Status::NoSpeech);
    assert!(silent.segments.is_empty());
    assert_eq!(
        assemble(&manifest(), revision(), vec![silence()]).unwrap_err(),
        TranscriptError::Incomplete
    );
    assert_eq!(
        assemble(&manifest(), revision(), vec![silence(), silence()]).unwrap_err(),
        TranscriptError::WrongRequest
    );
    assert!(TrackResult::read("stale", "track-b", [RESULT]).is_err());
    assert!(TrackResult::read("request-2", "track-c", [RESULT]).is_err());
    assert!(TrackResult::read("request-2", "track-b", [RESULT, RESULT]).is_err());
    assert!(TrackResult::read("request-2", "track-b", []).is_err());
}

#[test]
fn out_of_range_or_reversed_segments_cannot_be_published() {
    for (start, end) in [(100, 100), (200, 199), (0, 5002), (0, u64::MAX)] {
        let invalid = reply("track-b", &json!([{"start_ms":start,"end_ms":end,"text":"тест"}]));
        assert_eq!(
            assemble(&manifest(), revision(), vec![anna(), invalid]).unwrap_err(),
            TranscriptError::OutOfBounds
        );
    }
}

#[test]
fn numbered_parts_must_be_confirmed_once_and_in_full() {
    let part=br#"{"type":"segments","protocol":1,"request_id":"r","track_id":"track-b","part":0,"segments":[{"start_ms":0,"end_ms":10,"text":"test"}]}"#.as_slice();
    let end=br#"{"type":"result","protocol":1,"request_id":"r","track_id":"track-b","parts":1,"language":"ru","segments":[]}"#.as_slice();
    let read = |messages: Vec<&[u8]>| TrackResult::read("r", "track-b", messages);
    assert!(read(vec![end]).is_err());
    assert!(read(vec![part]).is_err());
    assert!(read(vec![part, part, end]).is_err());
    let text = assemble(&manifest(), revision(), vec![anna(), read(vec![part, end]).unwrap()]).unwrap();
    assert_eq!(text.segments[1].start_ms, 1263);
    let duplicate=br#"{"type":"result","protocol":1,"protocol":1,"request_id":"r","track_id":"track-b","parts":0,"language":"ru","segments":[]}"#;
    assert!(read(vec![duplicate]).is_err());
}
