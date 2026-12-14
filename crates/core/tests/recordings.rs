//! Детерминированные WAV и сбои закрытия. UUID новых записей и дорожек независимы от сигнала.
#![expect(clippy::unwrap_used, reason = "тестовые файлы в одноразовой папке")]

use kiotalk_core::recording::{
    Recording, legacy,
    manifest::{InterruptReason, Manifest, Status},
    seal,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use tempfile::tempdir;

fn start(parent: &Path) -> Recording {
    let mut rec = Recording::start(
        parent,
        "тест",
        "Встреча",
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_152_400),
    )
    .unwrap();
    rec.participant_joined("person-a", "Анна", Duration::ZERO).unwrap();
    rec
}

fn tone(start_ms: usize, end_ms: usize) -> Vec<i16> {
    let mut samples = vec![0; end_ms * 48];
    for (i, value) in samples[start_ms * 48..].iter_mut().enumerate() {
        *value = if i % 96 < 48 { 8000 } else { -8000 };
    }
    samples
}

fn overlap(parent: &Path) -> PathBuf {
    let mut rec = start(parent);
    let folder = rec.folder().to_path_buf();
    rec.write("person-a", &tone(900, 1800), Duration::ZERO).unwrap();
    let joined = Duration::from_micros(1_262_500);
    rec.participant_joined("person-b", "Борис", joined).unwrap();
    rec.write("person-b", &tone(200, 1500), joined).unwrap();
    rec.participant_left("person-b", joined + Duration::from_secs(5))
        .unwrap();
    rec.participant_joined("person-b", "Борис", Duration::from_secs(7))
        .unwrap();
    rec.participant_joined("person-c", "Борис", Duration::from_secs(8))
        .unwrap();
    assert!(seal::open(&folder).is_err());
    rec.finish(Duration::from_secs(10), Status::Complete, None).unwrap();
    folder
}

#[test]
fn overlap_silence_reentry_and_identical_names_keep_independent_sample_clocks() {
    let temp = tempdir().unwrap();
    let folder = overlap(temp.path());
    let manifest = seal::open(&folder).unwrap();
    let schema: Value =
        serde_json::from_str(include_str!("fixtures/transcription/schemas/manifest-v2.schema.json")).unwrap();
    jsonschema::options()
        .should_validate_formats(true)
        .build(&schema)
        .unwrap()
        .validate(&serde_json::to_value(&manifest).unwrap())
        .unwrap();
    let tracks = &manifest.participants;
    assert_eq!(manifest.duration_ms, 10_000);
    assert_eq!(tracks.len(), 4);
    assert_eq!((tracks[1].offset_samples, tracks[1].sample_count), (60_600, 240_000));
    assert_ne!(tracks[1].track_id, tracks[2].track_id);
    assert_eq!(tracks[1].identity, tracks[2].identity);
    assert_ne!(tracks[2].identity, tracks[3].identity);
    assert_eq!(tracks[2].name, tracks[3].name);
    for (index, track) in tracks.iter().enumerate() {
        let bytes = fs::read(folder.join(&track.file)).unwrap();
        let mut audio = bytes[44..].chunks_exact(2);
        let first = audio.position(|sample| sample != [0, 0]);
        assert_eq!(first, [Some(900 * 48), Some(200 * 48), None, None][index]);
    }
}

#[test]
fn legacy_wav_is_read_only_and_does_not_authorize_publication() {
    let temp = tempdir().unwrap();
    let folder = temp.path();
    let mut rec = start(folder);
    let file = rec.folder().join(&rec.manifest().participants[0].file);
    rec.write("person-a", &tone(100, 1000), Duration::ZERO).unwrap();
    rec.finish(Duration::from_secs(1), Status::Complete, None).unwrap();
    fs::copy(file, folder.join("01_Я.wav")).unwrap();
    let bytes = serde_json::to_vec(&json!({
        "format_version":1,"room":"тест","status":"complete","interrupted_reason":null,
        "started_at":"2026-12-13T09:00:00Z","ended_at":"2026-12-13T09:00:03Z",
        "audio":{"format":"wav","sample_rate":48000,"channels":1,"bits":16},
        "participants":[{"name":"Я","identity":"a","file":"01_Я.wav","joined_at":"2026-12-13T09:00:02Z","left_at":null}]
    }))
    .unwrap();
    fs::write(folder.join("manifest.json"), &bytes).unwrap();
    let old = legacy::open(folder).unwrap();
    assert_eq!(old.participants[0].approximate_offset_samples, 96_000);
    assert_eq!(old.participants[0].sample_count, 48_000);
    assert_eq!(fs::read(folder.join("manifest.json")).unwrap(), bytes);
    assert!(seal::open(folder).is_err());
}

#[test]
fn bad_versions_paths_track_ids_and_duplicate_keys_are_rejected() {
    let example = include_str!("fixtures/transcription/examples/manifest-v2.json");
    let duplicate = example.replacen('{', r#"{"format_version":2,"#, 1);
    assert!(serde_json::from_str::<Manifest>(&duplicate).is_err());
    for corrupted in [
        example.replace("track-a", "track-b"),
        example.replace("a.wav", "B.wav"),
        example.replace("a.wav", "../a.wav"),
        example.replace("a.wav", "NUL.wav"),
        example.replace("60600", "9007199254740991"),
        example.replace("\"format_version\": 2", "\"format_version\": 3"),
    ] {
        let manifest: Manifest = serde_json::from_str(&corrupted).unwrap();
        assert!(manifest.validate().is_err());
    }
}

#[test]
fn changed_manifest_and_missing_or_damaged_tracks_invalidate_the_seal() {
    let temp = tempdir().unwrap();
    let folder = overlap(temp.path());
    let path = folder.join("manifest.json");
    let original = fs::read(&path).unwrap();
    let mut changed = original.clone();
    changed.push(b' ');
    fs::write(&path, changed).unwrap();
    assert!(seal::open(&folder).is_err());
    fs::write(path, original).unwrap();
    let track = folder.join(&seal::open(&folder).unwrap().participants[0].file);
    let mut bytes = fs::read(&track).unwrap();
    bytes[40] ^= 1;
    fs::write(&track, &bytes).unwrap();
    assert!(seal::open(&folder).is_err());
    fs::remove_file(track).unwrap();
    assert!(seal::open(&folder).is_err());
}

#[test]
fn interruption_or_failed_rename_never_creates_a_valid_seal() {
    let temp = tempdir().unwrap();
    let rec = start(temp.path());
    let folder = rec.folder().to_path_buf();
    rec.interrupt(Duration::from_secs(2), InterruptReason::DiskFull)
        .unwrap();
    assert!(seal::open(&folder).is_err());
    for blocked in [".manifest.json.tmp", ".sealed.json.tmp"] {
        let rec = start(temp.path());
        let folder = rec.folder().to_path_buf();
        fs::create_dir(folder.join(blocked)).unwrap();
        assert!(rec.finish(Duration::from_secs(1), Status::Complete, None).is_err());
        assert!(!folder.join("sealed.json").exists());
        assert!(seal::open(&folder).is_err());
    }
}
