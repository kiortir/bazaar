use super::*;
use crate::recording::Recording;
use std::{fs, time::SystemTime};

fn sample(parent: &Path) -> PathBuf {
    let mut r = Recording::start(parent, "Зал", "team-room", SystemTime::UNIX_EPOCH).unwrap();
    r.participant_joined("boris", "Борис", Duration::from_secs(2)).unwrap();
    r.write("boris", &[567; 480], Duration::from_secs(2)).unwrap();
    let folder = r.folder().to_owned();
    r.finish(Duration::from_millis(2010), Status::Complete, None).unwrap();
    folder
}

#[test]
fn missing_seal_and_stale_length_recover_only_to_new_copy() {
    let root = tempfile::tempdir().unwrap();
    let src = sample(root.path());
    let old = seal::open(&src).unwrap();
    fs::remove_file(src.join("sealed.json")).unwrap();
    let path = src.join(&old.participants[0].file);
    let mut data = fs::read(&path).unwrap();
    data[..44].copy_from_slice(&wav_header(SAMPLE_RATE, 0));
    fs::write(&path, &data).unwrap();
    let plan = Import::open(&src).unwrap();
    assert_eq!(plan.kind(), Kind::Incomplete);
    assert!(Import::open(&src).unwrap().into_tracks().is_err());
    let copy = tempfile::tempdir().unwrap();
    assert!(plan.restore(&src, &false.into()).is_err());
    let inside = tempfile::tempdir_in(&src).unwrap();
    assert!(plan.restore(inside.path(), &false.into()).is_err());
    assert!(Import::registered(&src, "other", "team-room").is_err());
    assert!(Import::registered(&src, &old.recording_id, "other-room").is_err());
    plan.restore(copy.path(), &false.into()).unwrap();
    let m = seal::open(copy.path()).unwrap();
    assert_ne!(m.recording_id, old.recording_id);
    assert_eq!(m.participants[0].offset_samples, 96000);
    assert_eq!(m.participants[0].sample_count, 480);
    assert_eq!(fs::read(&path).unwrap(), data);
    assert!(!src.join("sealed.json").exists());
    let (_, files) = Import::open(copy.path()).unwrap().into_tracks().unwrap();
    assert_eq!(files.len(), 1);
    data.pop();
    fs::write(&path, &data).unwrap();
    assert!(Import::open(&src).is_err());
}

#[test]
fn old_room_has_approximate_offsets_and_never_receives_a_seal() {
    let root = tempfile::tempdir().unwrap();
    let src = sample(root.path());
    let m = seal::open(&src).unwrap();
    fs::remove_file(src.join("sealed.json")).unwrap();
    let path = src.join("manifest.json");
    let bytes = serde_json::to_vec(&serde_json::json!({
        "format_version":1,"room":"old-room","status":"complete","interrupted_reason":null,
        "started_at":"2021-07-02T10:00:00Z","ended_at":"2021-07-02T10:00:03Z","audio":m.audio,
        "participants":[{"file":m.participants[0].file,"identity":"boris","name":"Борис",
        "joined_at":"2021-07-02T10:00:02Z","left_at":null}]
    }))
    .unwrap();
    fs::write(&path, &bytes).unwrap();
    let import = Import::open(&src).unwrap();
    assert_eq!(import.kind(), Kind::Legacy);
    assert!(
        import
            .restore(tempfile::tempdir().unwrap().path(), &false.into())
            .is_err()
    );
    let (m, tracks) = import.into_tracks().unwrap();
    assert_eq!(m.participants[0].offset_samples, 96000);
    assert_eq!(tracks.len(), 1);
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert!(!src.join("sealed.json").exists());
}
