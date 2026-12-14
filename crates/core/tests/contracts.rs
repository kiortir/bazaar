//! Контракты от 13 декабря 2026. В примере публикации подписи и шифротекст
//! иллюстративны. Здесь проверяются только структура и связи тестовых данных.
#![expect(clippy::unwrap_used, reason = "разбор известных тестовых примеров")]

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

macro_rules! pair {
    ($name:literal) => {{
        let schema: Value = serde_json::from_str(include_str!(concat!(
            "fixtures/transcription/schemas/",
            $name,
            ".schema.json"
        )))
        .unwrap();
        let example: Value = serde_json::from_str(include_str!(concat!(
            "fixtures/transcription/examples/",
            $name,
            ".json"
        )))
        .unwrap();
        let validator = jsonschema::options()
            .should_validate_formats(true)
            .build(&schema)
            .unwrap();
        (validator, example)
    }};
}

#[test]
fn every_example_matches_its_schema_and_rejects_extra_and_missing_fields() {
    for (schema, mut example) in [
        pair!("manifest-v2"),
        pair!("input-bundle"),
        pair!("worker-request"),
        pair!("worker-result"),
        pair!("job"),
        pair!("transcript"),
        pair!("publication"),
        pair!("agent-response"),
    ] {
        schema.validate(&example).unwrap();
        for key in example.as_object().unwrap().keys() {
            let mut missing = example.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(!schema.is_valid(&missing), "отсутствует {key}");
        }
        example["audio_payload"] = json!("лишнее поле");
        assert!(!schema.is_valid(&example));
    }
}

#[test]
fn versions_paths_dates_and_invalid_terminal_states_are_rejected() {
    let (schema, mut manifest) = pair!("manifest-v2");
    manifest["started_at"] = json!("2026-12-42T01:02:03Z");
    assert!(!schema.is_valid(&manifest));
    let (schema, mut request) = pair!("worker-request");
    request["protocol"] = json!(2);
    assert!(!schema.is_valid(&request));
    request["protocol"] = json!(1);
    request["input"] = json!("../audio.wav");
    assert!(!schema.is_valid(&request));
    let (schema, mut publication) = pair!("publication");
    publication["audio"] = json!("AA==");
    assert!(!schema.is_valid(&publication));
    let (schema, mut result) = pair!("worker-result");
    result["parts"] = json!(1);
    assert!(!schema.is_valid(&result));
    let (schema, mut transcript) = pair!("transcript");
    transcript["segments"] = json!([]);
    assert!(!schema.is_valid(&transcript));
    transcript["status"] = json!("no_speech");
    assert!(schema.is_valid(&transcript));
}

// В этих двух примерах ключи ASCII, все числа целые. Для произвольного
// подписываемого объекта потребуется самостоятельная канонизация RFC 8785.
fn fixture_hash(value: &Value) -> String {
    format!("{:x}", Sha256::digest(serde_json::to_vec(value).unwrap()))
}

fn matches_job(input: &Value, job: &Value, publication: &Value) -> bool {
    let header = &publication["header"];
    let tracks = input["tracks"].as_array().unwrap();
    let boxes = publication["boxes"].as_array().unwrap();
    job["input_hash"] == fixture_hash(input)
        && job["bytes"] == tracks.iter().map(|t| t["bytes"].as_u64().unwrap()).sum::<u64>()
        && [
            "meeting_id",
            "revision",
            "input_hash",
            "job_id",
            "fence",
            "device_id",
            "server_id",
            "recording_id",
        ]
        .iter()
        .all(|key| job[key] == header[key])
        && boxes.len() == tracks.len()
        && boxes.iter().zip(tracks).all(|(recipient, track)| {
            recipient["account_id"] == track["account_id"] && recipient["header_hash"] == fixture_hash(header)
        })
}

#[test]
fn altered_blocks_attempts_and_recipients_break_the_links_between_examples() {
    let (_, input) = pair!("input-bundle");
    let (_, job) = pair!("job");
    let (_, publication) = pair!("publication");
    assert!(matches_job(&input, &job, &publication));
    let mut stale = job.clone();
    stale["fence"] = json!(3);
    assert!(!matches_job(&input, &stale, &publication));
    let mut wrong = publication.clone();
    wrong["boxes"][0]["account_id"] = json!("outsider");
    assert!(!matches_job(&input, &job, &wrong));
    let mut damaged = input;
    damaged["tracks"][0]["block_hashes"][0] = json!("c".repeat(64));
    assert!(!matches_job(&damaged, &job, &publication));
    assert_eq!(pair!("agent-response").1["segments"], pair!("transcript").1["segments"]);
}
